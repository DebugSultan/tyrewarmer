//! The service: keeps the drives attached, from the start of Windows to its shutdown.

use super::{
    drive::{self, Drive, Raw, Volume},
    error, initiator, install, pipe, port, secure,
};
use crate::{
    behind::{Behind, Found},
    cache::{last_part, Cache, Memory, Start},
    config::{self, Answer, Config, DiskStatus, Entry, Request},
    disk::{Disk, Part},
    iscsi::Target,
    scsi::Unit,
    sizing::{self, human},
};
use std::{
    fs, io,
    net::{SocketAddr, TcpListener},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc, Arc, Condvar, Mutex,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Until then nothing is written there, not even the log.
static FOLDER_IS_OURS: AtomicBool = AtomicBool::new(false);
const FIRST_PORT: u16 = 32600;
/// After this long a login that nobody waits for any more has ended.
const LOGIN_ENDS: Duration = Duration::from_secs(120);
/// How long to wait for the SSD after the service starts.
const EARLY: Duration = Duration::from_secs(20);
/// The same if writes may be waiting there: without it the drive is older than it should be.
const EARLY_FAST: Duration = Duration::from_secs(60);
/// How long what waits can go on being transferred while the computer shuts down.
const LAST_WRITES: Duration = Duration::from_secs(15);
/// Room for the writes that wait: a quarter of the cache, within these limits.
/// Who measures the hard drive alone has to ask again before these seconds.
const MOST_REST: u64 = 60;
const MIN_FAST: u64 = 256 << 20;
const MOST_FAST: u64 = 32 << 30;
/// How long after a drive is served its letters are still put right.
const LETTERS: Duration = Duration::from_secs(10);
/// Times that serving a drive is tried, until it is connected again or the service restarts.
const ATTEMPTS: u32 = 3;
/// How long to wait for the programs that look at the disk while it goes away.
const PATIENT: Duration = Duration::from_secs(30);
const MIN_CACHE: u64 = 1 << 30;

pub fn data_folder() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into())).join("TyreWarmer")
}

pub fn log(what: impl AsRef<str>) {
    if !FOLDER_IS_OURS.load(SeqCst) {
        return;
    }
    static LOCK: Mutex<()> = Mutex::new(());
    let _one = LOCK.lock();
    let path = data_folder().join("log.txt");
    if fs::metadata(&path).is_ok_and(|m| m.len() > 1 << 20) {
        let _ = fs::rename(&path, path.with_extension("old.txt"));
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = io::Write::write_all(&mut f, format!("{} {}\r\n", super::now(), what.as_ref()).as_bytes());
        // What was written just before a power cut is what one wants to read.
        let _ = f.sync_all();
    }
}

/// A drive being served from the cache.
struct Served {
    entry: Entry,
    hdd: Arc<Raw>,
    behind: Arc<Behind>,
    cache: Arc<Cache>,
    target: Arc<Target>,
    addr: SocketAddr,
    session: initiator::Session,
    /// The one Windows gave to the drive we serve, the last time it was asked.
    number: AtomicU32,
    adapter: Option<u8>,
    server: JoinHandle<()>,
    helpers: Vec<JoinHandle<()>>,
    since: Instant,
}

fn target_name(e: &Entry) -> String {
    format!("iqn.2026-12.tyrewarmer:{}", e.id)
}

/// Whether Windows let go of the drive we served, for example before a crash. Until then the original
/// must stay offline: what Windows still has in memory for one would be written over the other.
fn alone(e: &Entry) -> bool {
    if !Drive::is_served(e) {
        return true;
    }
    initiator::end(&target_name(e), Duration::from_secs(10));
    !Drive::is_served(e)
}

/// Gives the hard drive back to Windows, so that it works on its own. If `persist`, after the next
/// restart too.
fn give_back(e: &Entry, d: &Drive, persist: bool) -> io::Result<()> {
    if !alone(e) {
        return Err(error(format!("Windows is still using the drive {} through TyreWarmer: wait a minute and try again, or restart the computer", e.letters())));
    }
    Drive::set_offline(d.number, false, persist)
}

fn note(e: &Entry) -> FailureNote {
    FailureNote { path: data_folder().join(format!("{}.failed", e.id)), told: AtomicBool::new(false) }
}

/// Where writes wait: the last part of the file with the copies, and where it begins.
fn waiting_room(ssd: &Arc<dyn Disk>, hdd: &dyn Disk, size: u64) -> io::Result<(u64, Arc<dyn Disk>)> {
    let from = last_part(ssd.len(), hdd.len(), size)?;
    Ok((from, Arc::new(Part { disk: ssd.clone(), from, len: ssd.len() - from })))
}

/// Transfers what waits for a drive that is not being served, before anyone else uses it.
fn settle(e: &Entry, d: &Drive) -> io::Result<()> {
    // If it is online it was used already: what waits is not good any more.
    let Some(size) = e.fast.filter(|_| d.offline) else { return Ok(()) };
    let failed = |e: io::Error| error(format!("the last writes are only on the SSD, and cannot be transferred: {e}"));
    let transfer = || {
        let (ssd, hdd): (Arc<dyn Disk>, _) = (Arc::new(Raw::file(Path::new(&e.cache))?), Arc::new(Raw::drive(d)?));
        let (_, room) = waiting_room(&ssd, &*hdd, size)?;
        let (behind, found) = Behind::resume(hdd, room, &e.id, Arc::new(note(e)))?;
        tell(e, &found);
        // The service has nobody reading this. Whoever waits for the command does.
        let done = std::thread::scope(|s| {
            let (over, wait) = mpsc::channel::<()>();
            let behind = &behind;
            s.spawn(move || {
                let mut told = String::new();
                while let Some(w) = behind.waiting().filter(|w| w.bytes > 0) {
                    let now = human(w.bytes);
                    if now != told {
                        println!("{} {now} to go", e.letters());
                        told = now;
                    }
                    if wait.recv_timeout(Duration::from_secs(2)) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            });
            let done = behind.stop();
            drop(over);
            done
        });
        behind.close().and(done)
    };
    transfer().map_err(failed)
}

fn tell(e: &Entry, found: &Found) {
    match found {
        Found::Nothing => {}
        Found::Waiting(n) => log(format!("{}: {} were waiting on the SSD, and will be transferred", e.model, human(*n))),
        Found::Dropped(n) => log(format!("{}: {} that were waiting on the SSD were dropped, because it had failed or the drive was used without TyreWarmer: the last writes are lost", e.model, human(*n))),
    }
}

impl Served {
    /// Takes the drive from Windows and serves it. `taken` counts how many times that was tried.
    /// If it is `early`, what is missing may still come.
    fn start(entry: &Entry, taken: &mut u32, early: bool, force: bool) -> io::Result<Self> {
        let Some(d) = Drive::find(entry) else {
            *taken = 0;
            return Err(error("the hard drive is not connected"));
        };
        let slow = |e: io::Error| {
            // Better a slow drive than none.
            if let Err(lost) = settle(entry, &d) {
                log(format!("{}: {lost}", entry.model));
            }
            if let Err(back) = give_back(entry, &d, false) {
                return error(format!("{e}\n  {back}"));
            }
            let letters = entry.letters();
            let letter = letters.split(' ').next_back().unwrap_or_default();
            error(format!("{e}\n  The drive works without a cache. If this does not go away: tyrewarmer detach {letter} and then attach it again"))
        };
        // What it takes first: without it there is no reason to take the drive from who uses it.
        let ssd = || Raw::file(Path::new(&entry.cache)).map_err(|e| error(format!("cannot open {}: {e}", entry.cache)));
        let (ssd, listener) = match install::start_initiator().and_then(|()| Ok((ssd()?, port::listen_on(entry.port)?))) {
            Ok(x) => x,
            // Given back now, the drive would be used, and the copies would not be good any more.
            Err(e) if early && d.offline => return Err(e),
            Err(e) => return Err(slow(e)),
        };
        if !d.offline {
            if !alone(entry) {
                return Err(error("Windows has both the drive and the one that was served: restart the computer"));
            }
            // Kept across restarts, so that at the next one Windows does not touch it before us.
            Drive::release(d.number, force, true)?;
        }
        *taken += 1;
        Self::serve(entry, &d, ssd, listener).map_err(slow)
    }

    fn serve(entry: &Entry, d: &Drive, ssd: Raw, listener: TcpListener) -> io::Result<Self> {
        let begin = Instant::now();
        let hdd = Arc::new(Raw::drive(d)?);
        let ssd: Arc<dyn Disk> = Arc::new(ssd);
        let room = entry.fast.map(|size| waiting_room(&ssd, &*hdd, size)).transpose()?;
        let (behind, found) = match &room {
            Some((_, room)) => Behind::resume(hdd.clone(), room.clone(), &entry.id, Arc::new(note(entry)))?,
            None => (Behind::new(hdd.clone(), Arc::new(note(entry))), Found::Nothing),
        };
        tell(entry, &found);
        let (cache, start) = Cache::open(behind.clone(), ssd, &entry.id, Box::new(note(entry))).inspect_err(|_| drop(behind.close()))?;
        cache.lend(room.map(|r| r.0));
        log(match start {
            Start::New => format!("{}: new cache", entry.model),
            Start::Kept { lines, clean } => format!("{}: {lines} copies kept{}", entry.model, if clean { "" } else { ", after an interruption" }),
            Start::Failed => format!("{}: the SSD had failed, starting again from an empty cache", entry.model),
            Start::Changed => format!("{}: the drive was used without TyreWarmer, starting again from an empty cache", entry.model),
        });
        let name = target_name(entry);
        let unit = Unit::new(Box::new(Shared(cache.clone())), d.model.clone(), entry.id.clone());
        let addr = listener.local_addr()?;
        let target = Target::new(name.clone(), unit, secure::is_initiator);
        let server = {
            let target = target.clone();
            std::thread::spawn(move || drop(target.serve(listener)))
        };
        let helpers = cache.start_workers();
        let connect = || {
            // After a crash of the service the session is still there.
            let session = match initiator::recover(&name, entry.port, Duration::from_secs(20))? {
                Some(s) => s,
                None => initiator::login(&name, entry.port)?,
            };
            let number = initiator::drive_of(session, Duration::from_secs(20)).inspect_err(|_| drop(initiator::logout(&name, session, Duration::from_secs(5))))?;
            Ok::<_, io::Error>((session, number))
        };
        let (session, number) = match connect() {
            Ok(x) => x,
            Err(e) => {
                target.stop(addr);
                let _ = server.join();
                let _ = cache.close();
                helpers.into_iter().for_each(|h| drop(h.join()));
                let _ = behind.close();
                return Err(e);
            }
        };
        let served = Self { entry: entry.clone(), hdd, behind, cache, target, addr, session, number: AtomicU32::new(number), adapter: Drive::adapter(number).ok(), server, helpers, since: Instant::now() };
        if Drive::get(number).is_ok_and(|d| d.offline) {
            if let Err(e) = Drive::set_offline(number, false, false) {
                served.stop(true, PATIENT)?;
                return Err(e);
            }
        }
        log(format!("{}: served as drive {number} after {} ms", entry.model, begin.elapsed().as_millis()));
        Ok(served)
    }

    fn number(&self) -> io::Result<u32> {
        let known = self.number.load(SeqCst);
        if Drive::serves(known, &self.entry) {
            return Ok(known);
        }
        // Not every time: to answer, Windows reads the partition table again from the drive.
        let number = initiator::drive_of(self.session, Duration::ZERO)?;
        self.number.store(number, SeqCst);
        Ok(number)
    }

    /// Volumes that can be reached by a letter, with whether their copies survive a restart.
    fn volumes(&self) -> Vec<(Volume, bool)> {
        let (Ok(number), covered) = (self.number(), self.cache.covered()) else { return vec![] };
        let mine = Volume::list().into_iter().filter(|v| v.drives == [number] && !v.letter.is_empty());
        mine.map(|v| { let kept = covered.iter().any(|c| c.0 == v.place.0); (v, kept) }).collect()
    }

    /// An encrypted volume can be watched only from when it is unlocked.
    fn learn(&self) {
        let (unlearned, locked) = (self.cache.unlearned(), self.cache.locked());
        if unlearned.is_empty() {
            return;
        }
        for (v, _) in self.volumes().iter().filter(|(v, _)| unlearned.contains(&v.place.0)) {
            if v.content().and_then(|c| self.cache.learn(v.place.0, &c)).is_ok() && locked.iter().any(|l| l.0 == v.place.0) {
                log(format!("{}: {} was unlocked, its copies are kept from now on", self.entry.model, v.letter));
            }
        }
    }

    /// The drive we serve comes after all the others, and at every start Windows may have given its
    /// letters to a new one. At first it gets them back, later the changes of the user are written
    /// down in `entry`. Returns whether there were any.
    fn keep_letters(&self, entry: &mut Entry) -> bool {
        let Ok(number) = self.number() else { return false };
        if self.since.elapsed() < LETTERS {
            let fixed = system_drives();
            for m in drive::restore_letters(number, &entry.volumes, fixed.is_ok() && !entry.away, &fixed.unwrap_or_default()) {
                log(format!("{}: {m}", entry.model));
            }
            return false;
        }
        let Some(volumes) = drive::lettered(number).filter(|v| *v != entry.volumes || entry.away) else { return false };
        (entry.volumes, entry.away) = (volumes, false);
        true
    }

    /// Waits for Windows to show the volumes of a drive that was just connected.
    fn wait_volumes(&self, entry: &Entry) {
        let Ok(number) = self.number() else { return };
        let there = || {
            let all = Volume::list();
            entry.volumes.iter().all(|(place, _)| all.iter().any(|v| v.drives == [number] && v.place.0 == *place))
        };
        while !there() && self.since.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Unmounts the volumes. Until this succeeds nothing else is touched.
    fn unmount(&self, force: bool) -> io::Result<()> {
        match self.number() {
            Ok(n) => Drive::release(n, force, false),
            // Already gone.
            Err(_) => Ok(()),
        }
    }

    /// Makes the drive we serve disappear, as if it had been unplugged.
    fn vanish(&self) {
        self.target.remove_disk();
        if let Some(Err(e)) = self.adapter.map(Drive::rescan) {
            log(format!("{}: Windows does not look again at the drives: {e}", self.entry.model));
        }
    }

    /// To be called after `unmount`, unless the hard drive is gone.
    fn stop(self, hdd_present: bool, patience: Duration) -> io::Result<()> {
        let name = target_name(&self.entry);
        let logout = |patience| initiator::logout(&name, self.session, patience);
        // If a program does not let go, it loses the drive: everything was written already. With the
        // session left open, Windows would hold every request for a minute, waiting for us.
        let left = if hdd_present { logout(patience) } else { Err(error("")) }.or_else(|_| {
            self.vanish();
            logout(PATIENT)
        });
        if let Err(e) = left {
            log(format!("{}: {e}", self.entry.model));
        }
        self.target.stop(self.addr);
        let _ = self.server.join();
        let closed = self.cache.close();
        self.helpers.into_iter().for_each(|h| drop(h.join()));
        let left = if hdd_present { self.behind.hurry(LAST_WRITES) } else { 0 };
        let closed = closed.and(self.behind.close());
        if left > 0 {
            log(format!("{}: {} wait on the SSD for the next start", self.entry.model, human(left)));
        }
        if hdd_present { closed } else { Ok(()) }
    }
}

/// A file that exists if the SSD failed.
struct FailureNote {
    path: PathBuf,
    told: AtomicBool,
}
impl Memory for FailureNote {
    fn failed(&self) -> bool {
        // If in doubt, it did.
        self.path.try_exists().unwrap_or(true)
    }
    fn set_failed(&self, failed: bool) -> io::Result<()> {
        if failed {
            if !self.told.swap(true, SeqCst) {
                log(format!("the copies on the SSD cannot be trusted any more, and will not be used ({})", self.path.display()));
            }
            fs::File::create(&self.path)?.sync_all()
        } else {
            fs::remove_file(&self.path)
        }
    }
}

struct Shared(Arc<Cache>);
impl Disk for Shared {
    fn len(&self) -> u64 {
        self.0.len()
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read(offset, buf)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write(offset, data)
    }
    fn flush(&self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Gives the hard drives back to Windows without the service, which cannot start. The files with the
/// copies are left where they are: who can say if their names are still the ones we wrote.
pub fn give_all_back() -> io::Result<()> {
    if install::check_folder().is_err() {
        // What is written there may come from anyone: the user has to say which ones.
        println!("These drives are offline. If you gave one of them to TyreWarmer, bring it online in Disk Management:");
        Drive::list().iter().filter(|d| d.offline).for_each(|d| println!("  disk {}  {}  {}", d.number, human(d.size), d.model));
        return Ok(());
    }
    let config = config::load(&Service::config_path()).map_err(|e| error(format!("cannot read which drives are attached ({e}): bring them online in Disk Management, then try again without config.json in {}", data_folder().display())))?;
    // It is needed to end the sessions left, but not to have the drives back.
    let _ = install::start_initiator();
    for e in config.disks {
        match Drive::find(&e) {
            Some(d) => {
                if alone(&e) {
                    let _ = settle(&e, &d).inspect_err(|e| println!("{e}"));
                }
                give_back(&e, &d, true)?;
            }
            None => println!("{} is not connected: when it is, bring it online in Disk Management", e.model),
        }
        println!("{} works on its own again. This file can be deleted: {}", e.letters(), e.cache);
    }
    Ok(())
}

/// When the program is removed. A port that Windows may still connect to stays reserved, which
/// harms nobody.
pub fn release_all_ports() {
    for (target, port) in config::load(&Service::config_path()).map(|c| c.leftover).unwrap_or_default() {
        if initiator::sessions(&target).is_ok_and(|s| s.is_empty()) {
            port::release(port);
        }
    }
}

struct Slot {
    entry: Entry,
    served: Option<Served>,
    /// How many times in a row the drive was taken from Windows and could not be served.
    taken: u32,
    problem: String,
}

pub struct Service {
    slots: Mutex<Vec<Slot>>,
    leftover: Mutex<Vec<(String, u16)>>,
    since: Instant,
    /// The answer while something is being done with the slots: see [`Service::look`].
    seen: Mutex<Vec<DiskStatus>>,
    stopping: Mutex<bool>,
    wake: Condvar,
}

impl Service {
    pub fn new() -> io::Result<Arc<Self>> {
        install::check_folder()?;
        FOLDER_IS_OURS.store(true, SeqCst);
        let config = config::load(&Self::config_path())?;
        let slots: Vec<_> = config.disks.into_iter().map(|entry| Slot { entry, served: None, taken: 0, problem: "starting".into() }).collect();
        // The first drive may take a while: until then, this is the answer.
        let seen = Mutex::new(slots.iter().map(Slot::status).collect());
        Ok(Arc::new(Self { slots: Mutex::new(slots), leftover: Mutex::new(config.leftover), since: Instant::now(), seen, stopping: Mutex::new(false), wake: Condvar::new() }))
    }

    fn config_path() -> PathBuf {
        data_folder().join("config.json")
    }

    /// Remembers how things are, for who asks while the slots are busy.
    fn look(&self, slots: &[Slot]) {
        *self.seen.lock().unwrap() = slots.iter().map(Slot::status).collect();
    }

    fn save(&self, slots: &[Slot]) -> io::Result<()> {
        config::save(&Self::config_path(), &Config { disks: slots.iter().map(|s| s.entry.clone()).collect(), leftover: self.leftover.lock().unwrap().clone() })
    }

    /// Gives back the ports Windows will not connect to any more. The others are kept.
    fn release_ports(&self, slots: &[Slot]) {
        let mut leftover = self.leftover.lock().unwrap();
        // A login may still be under way: one of ours, or of the service before it was killed.
        if leftover.is_empty() || self.since.elapsed() < LOGIN_ENDS || !initiator::idle() {
            return;
        }
        let before = leftover.len();
        leftover.retain(|(target, port)| {
            let used = slots.iter().any(|s| s.entry.port == *port);
            let gone = !used && initiator::sessions(target).is_ok_and(|s| !s.iter().any(|f| f.may_reach(*port)));
            if gone {
                port::release(*port);
            }
            !gone
        });
        let changed = leftover.len() != before;
        drop(leftover);
        if changed {
            let _ = self.save(slots).inspect_err(|e| log(format!("cannot save the configuration: {e}")));
        }
    }

    /// Reserves again the ports that are not any more.
    fn renew_ports(&self, slots: &mut [Slot]) {
        let mut changed = false;
        for s in slots.iter_mut().filter(|s| s.served.is_none() && !port::reserved(s.entry.port)) {
            // If it cannot, the drive will not start either, and will say why.
            let Ok(port) = port::reserve(s.entry.port) else { continue };
            // An old session would go on looking for us at the old one, where now anyone may answer.
            if port != s.entry.port && !initiator::end(&target_name(&s.entry), Duration::from_secs(10)) {
                port::release(port);
                continue;
            }
            log(format!("{}: port {} was not reserved any more, now it is {port}", s.entry.model, s.entry.port));
            s.entry.port = port;
            changed = true;
        }
        for (target, port) in self.leftover.lock().unwrap().iter().filter(|(_, port)| !port::reserved(*port)) {
            if port::reserve_only(*port).is_err() {
                // Someone else is there: nothing of ours must go on talking to them. What does not
                // work now is done at the next check. The drive being served has its own port.
                let served = slots.iter().any(|s| s.served.is_some() && target_name(&s.entry) == *target);
                for f in initiator::sessions(target).unwrap_or_default().iter().filter(|f| f.reaches(*port) || !served && f.may_reach(*port)) {
                    let _ = initiator::logout(target, f.session, Duration::ZERO);
                }
            }
        }
        if changed {
            let _ = self.save(slots).inspect_err(|e| log(format!("cannot save the configuration: {e}")));
        }
    }

    /// Whether the computer may still be starting: an external or encrypted SSD can come after us.
    fn early(&self) -> bool {
        self.since.elapsed() < EARLY
    }

    /// Turns fast writes off if the user asked for it, or if the SSD failed. Returns whether that
    /// ended now.
    fn leave_fast(s: &mut Slot) -> bool {
        let Some(served) = s.served.as_ref().filter(|_| s.entry.fast.is_some()) else { return false };
        if s.entry.leaving || served.cache.stats().broken {
            served.behind.leave_now();
        }
        if !s.entry.leaving || served.behind.waiting().is_some() {
            return false;
        }
        served.cache.lend(None);
        (s.entry.fast, s.entry.leaving) = (None, false);
        log(format!("{}: writes go straight to the hard drive again", s.entry.model));
        true
    }

    /// Serves until [`Service::stop`], then gives everything back in order.
    pub fn run(self: &Arc<Self>) {
        let me = self.clone();
        // Not joined: it waits for a client that may never come.
        std::thread::spawn(move || {
            if let Err(e) = pipe::serve(|r| me.answer(r)) {
                log(format!("commands are not available: {e}"));
            }
        });
        let me = self.clone();
        std::thread::spawn(move || {
            if let Err(e) = pipe::serve_window(|r| me.answer(r)) {
                log(format!("the window will not work: {e}"));
            }
        });
        let mut stopping = self.stopping.lock().unwrap();
        while !*stopping {
            drop(stopping);
            self.check();
            let pause = Duration::from_millis(if self.early() { 500 } else { 3000 });
            stopping = self.wake.wait_timeout(self.stopping.lock().unwrap(), pause).unwrap().0;
        }
        drop(stopping);
        for s in self.slots.lock().unwrap().iter_mut() {
            if let Some(served) = s.served.take() {
                // Programs are gone by now, or the user asked to stop the service.
                let r = served.unmount(true).and_then(|()| served.stop(true, Duration::from_secs(10)));
                log(format!("{}: closed{}", s.entry.model, r.err().map_or(String::new(), |e| format!(" with a problem: {e}"))));
            }
        }
    }

    pub fn stop(&self) {
        *self.stopping.lock().unwrap() = true;
        self.wake.notify_all();
    }

    /// Starts what is not served yet, looks at the volumes unlocked in the meantime, and notices the
    /// drives that went away.
    fn check(&self) {
        let mut slots = self.slots.lock().unwrap();
        self.release_ports(&slots);
        self.renew_ports(&mut slots);
        let (mut changed, mut news) = (false, false);
        for s in slots.iter_mut() {
            let lost = s.served.as_ref().is_some_and(|x| x.behind.is_lost());
            if lost || s.served.as_ref().is_some_and(|x| !x.hdd.present()) {
                let served = s.served.take().unwrap();
                log(format!("{}: {}", s.entry.model, if lost { "taken away, because the SSD cannot read the last writes any more" } else { "disconnected" }));
                let _ = served.stop(false, Duration::ZERO);
                news = true;
            }
            if let Some(served) = &s.served {
                served.learn();
                changed |= served.keep_letters(&mut s.entry);
            }
            changed |= Self::leave_fast(s);
            // Every attempt takes the drive away for a moment: not forever, if it never works.
            let enough = s.taken >= ATTEMPTS && Drive::find(&s.entry).is_some_and(|d| !d.offline);
            if s.served.is_none() && !enough {
                let early = self.early() || s.entry.fast.is_some() && self.since.elapsed() < EARLY_FAST;
                match Served::start(&s.entry, &mut s.taken, early, false) {
                    Ok(served) => {
                        served.wait_volumes(&s.entry);
                        served.keep_letters(&mut s.entry);
                        s.served = Some(served);
                        s.taken = 0;
                        s.problem.clear();
                        news = true;
                    }
                    Err(e) => {
                        let e = e.to_string();
                        if e != s.problem {
                            // Not at every attempt.
                            log(format!("{}: {e}", s.entry.model));
                            s.problem = e;
                            news = true;
                        }
                        if !s.entry.away && !self.early() && Drive::find(&s.entry).is_none() {
                            s.entry.away = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            let _ = self.save(&slots).inspect_err(|e| log(format!("cannot save the configuration: {e}")));
        }
        if changed || news {
            self.look(&slots);
        }
    }

    fn answer(&self, r: Request) -> Answer {
        let done = match r {
            Request::Status => {
                if let Ok(slots) = self.slots.try_lock() {
                    self.look(&slots);
                }
                return Answer::Status(self.seen.lock().unwrap().clone());
            }
            Request::Attach { letter, cache, size, force } => self.attach(&letter, &cache, size, force),
            Request::Detach { letter, force } => self.detach(Some(&letter), force),
            Request::DetachAll { force } => self.detach(None, force),
            Request::Check => self.check_copies(),
            Request::Fast { letter, on, size } => self.fast(&letter, on, size),
            Request::Empty { letter } => self.empty(&letter),
            Request::Rest { letter, seconds } => self.rest(&letter, seconds),
            Request::Resize { letter, size, force } => self.resize(&letter, size, force),
        };
        match done {
            Ok(m) => Answer::Done(m),
            Err(e) => Answer::Failed(e.to_string()),
        }
    }

    fn attach(&self, letter: &str, cache: &str, size: Option<u64>, force: bool) -> io::Result<String> {
        let mut slots = self.slots.lock().unwrap();
        let number = one_drive(&Volume::with_letter(letter)?)?;
        let d = Drive::get(number)?;
        if d.ours {
            return Err(error(format!("{letter} already uses TyreWarmer")));
        }
        let refuse = |why: &str| Err(error(format!("{letter} cannot be used: {why}")));
        if let Some(why) = unfit(&d, &system_drives()?) {
            return refuse(why);
        }
        if slots.iter().any(|s| s.entry.id == d.id) || Drive::list().iter().filter(|x| x.id == d.id).count() > 1 {
            return refuse("another drive has the same identity, like a clone would");
        }
        let Place { folder, size, better } = place_cache(number, d.size, cache, size, 0)?;
        let path = folder.join(format!("{}.cache", d.id));
        secure::create_cache_file(&path, size)?;
        let port = port::reserve(FIRST_PORT).inspect_err(|_| drop(fs::remove_file(&path)))?;
        let entry = Entry { id: d.id, size: d.size, model: d.model, number, volumes: drive::lettered(number).unwrap_or_default(), away: false, cache: path.display().to_string(), port, fast: None, leaving: false };
        let undo = |e: io::Error| {
            let _ = fs::remove_file(&path);
            e
        };
        // Written before touching the drive: if the power goes now, the next start takes over.
        slots.push(Slot { entry: entry.clone(), served: None, taken: 0, problem: String::new() });
        let started = self.save(&slots).and_then(|()| Served::start(&entry, &mut 0, false, force));
        match started {
            Ok(served) => slots.last_mut().unwrap().served = Some(served),
            Err(e) => {
                slots.pop();
                self.leftover.lock().unwrap().push((target_name(&entry), port));
                let _ = self.save(&slots);
                if let Some(d) = Drive::find(&entry) {
                    let _ = give_back(&entry, &d, true);
                }
                return Err(undo(e));
            }
        }
        self.look(&slots);
        let least = sizing::advice(entry.size).least;
        let small = if size < least << 30 { format!("\nThat is little for this drive: with less than {least} GB, what one game reads may not fit") } else { String::new() };
        let much = better.map_or(String::new(), |b| format!("\nThat is a lot for the SSD Windows runs from: {} would leave it more room, and wear it less", human(b)));
        Ok(format!("{} now uses {} of {} as a cache{small}{much}", entry.letters(), human(size), cache))
    }

    fn rest(&self, letter: &str, seconds: u64) -> io::Result<String> {
        let slots = self.slots.lock().unwrap();
        let s = slots.iter().find(|s| s.has(letter)).ok_or_else(|| error(format!("{letter} does not use TyreWarmer")))?;
        let Some(served) = &s.served else { return Err(error(format!("{letter} is not working now: {}", s.problem))) };
        served.cache.rest(Duration::from_secs(seconds.min(MOST_REST)));
        Ok(String::new())
    }

    fn empty(&self, letter: &str) -> io::Result<String> {
        let slots = self.slots.lock().unwrap();
        let s = slots.iter().find(|s| s.has(letter)).ok_or_else(|| error(format!("{letter} does not use TyreWarmer")))?;
        let Some(served) = &s.served else { return Err(error(format!("{letter} is not working now: {}", s.problem))) };
        served.cache.empty();
        log(format!("{}: emptied on request", s.entry.model));
        self.look(&slots);
        Ok(format!("{letter} the cache is empty. What you use from now on is copied again"))
    }

    fn resize(&self, letter: &str, size: u64, force: bool) -> io::Result<String> {
        let (cache, hdd, old) = {
            let slots = self.slots.lock().unwrap();
            let s = slots.iter().find(|s| s.has(letter)).ok_or_else(|| error(format!("{letter} does not use TyreWarmer")))?;
            (s.entry.cache[..2].to_string(), (s.entry.number, s.entry.size), fs::metadata(&s.entry.cache).map_or(0, |m| m.len()))
        };
        // Known before the drive is touched. The room of the old one comes back.
        place_cache(hdd.0, hdd.1, &cache, Some(size), old)?;
        self.detach(Some(letter), force)?;
        self.attach(letter, &cache, Some(size), force).map_err(|e| error(format!("{letter} works on its own now, without a cache: {e}")))
    }

    fn check_copies(&self) -> io::Result<String> {
        // Without keeping the slots busy: it takes minutes.
        let caches: Vec<_> = self.slots.lock().unwrap().iter().filter_map(|s| Some((s.letters(), s.served.as_ref()?.cache.clone()))).collect();
        let mut out = Vec::new();
        for (letters, cache) in caches {
            let (compared, different) = cache.check()?;
            log(format!("{letters} {compared} copies compared with the drive, {different} different"));
            if different > 0 {
                return Err(error(format!("{letters} {different} copies of {compared} were different from the hard drive. They were dropped, but this should never happen: stop using TyreWarmer and report it")));
            }
            out.push(format!("{letters} all the {compared} copies are identical to the hard drive"));
        }
        Ok(if out.is_empty() { "nothing is being served".into() } else { out.join("\n") })
    }

    fn fast(&self, letter: &str, on: bool, size: Option<u64>) -> io::Result<String> {
        let mut slots = self.slots.lock().unwrap();
        let i = slots.iter().position(|s| s.has(letter)).ok_or_else(|| error(format!("{letter} does not use TyreWarmer")))?;
        let s = &mut slots[i];
        let Some(served) = &s.served else { return Err(error(format!("{letter} is not working now: {}", s.problem))) };
        if !on {
            if s.entry.fast.is_none() {
                return Ok(format!("{letter} writes go straight to the hard drive already"));
            }
            s.entry.leaving = true;
            Self::leave_fast(s);
            self.save(&slots)?;
            return Ok(format!("{letter} what is waiting goes to the hard drive now, and what is written from then on goes straight there"));
        }
        if s.entry.fast.is_some() {
            if !served.behind.stay() {
                return Err(error(format!("{letter} fast writes are being turned off: try again in a moment")));
            }
            s.entry.leaving = false;
            self.save(&slots)?;
            return Ok(format!("{letter} fast writes are on. To change how much of the SSD they use, turn them off first"));
        }
        if served.cache.stats().broken {
            return Err(error("the SSD failed: nothing should be written there"));
        }
        let forgotten: Vec<String> = served.volumes().into_iter().filter(|(_, kept)| !kept).map(|(v, _)| v.letter).collect();
        if !forgotten.is_empty() {
            // Nothing would tell that it was used by others, and what waits would be written over
            // their changes.
            return Err(error(format!("fast writes need NTFS volumes, unlocked if they are encrypted: {} is not", forgotten.join(" "))));
        }
        let capacity = served.cache.stats().capacity;
        let size = size.unwrap_or((capacity / 4).clamp(MIN_FAST, MOST_FAST));
        if size < MIN_FAST || size > capacity / 2 {
            return Err(error(format!("fast writes can use from {} to {}, half of the cache", human(MIN_FAST), human(capacity / 2))));
        }
        let (cache, behind, hdd) = (served.cache.clone(), served.behind.clone(), served.hdd.clone());
        let (from, room) = waiting_room(&cache.ssd(), &*hdd, size)?;
        cache.lend(Some(from));
        // Written before the first write waits there: if the power goes now, the next start looks.
        let id = s.entry.id.clone();
        let started = Behind::clear(&*room).and_then(|()| {
            slots[i].entry.fast = Some(size);
            self.save(&slots)?;
            behind.start(room, &id, &cache.encrypted())
        });
        if let Err(e) = started {
            slots[i].entry.fast = None;
            cache.lend(None);
            let _ = self.save(&slots);
            return Err(e);
        }
        self.look(&slots);
        log(format!("{}: writes go to the SSD first, up to {}", slots[i].entry.model, human(size)));
        Ok(format!("{letter} writes go to the SSD first now, up to {}, and to the hard drive as soon as it has time.\nUntil then they are only on the SSD: if it dies, the last ones are lost. Before you copy something that you cannot get again: tyrewarmer fast {letter} off", human(size)))
    }

    fn detach(&self, letter: Option<&str>, force: bool) -> io::Result<String> {
        let mut slots = self.slots.lock().unwrap();
        // To end the sessions. If it does not start, the drives are taken away in another manner.
        let _ = install::start_initiator();
        let mut done = Vec::new();
        while let Some(i) = slots.iter().position(|s| letter.is_none_or(|l| s.has(l))) {
            let s = &mut slots[i];
            let letters = s.letters();
            if !force && Drive::find(&s.entry).is_none() {
                return Err(error(format!("the hard drive {letters} is not connected, and would stay offline. Connect it first or, if it is lost, add --force")));
            }
            if let Some(served) = s.served.take() {
                // While the drive can still be used: it may take minutes.
                match served.behind.stop() {
                    Ok(()) => {
                        served.cache.lend(None);
                        (s.entry.fast, s.entry.leaving) = (None, false);
                    }
                    Err(e) if !force => {
                        s.served = Some(served);
                        return Err(error(format!("{letters} {e}. With --force they are lost, and the drive goes back to how it was before them")));
                    }
                    Err(e) => log(format!("{}: {e}", s.entry.model)),
                }
                if let Err(e) = served.unmount(force) {
                    s.served = Some(served);
                    return Err(e);
                }
                served.stop(true, PATIENT)?;
            }
            if let Some(d) = Drive::find(&s.entry) {
                if alone(&s.entry) {
                    match settle(&s.entry, &d) {
                        Err(e) if !force => return Err(error(format!("{letters} {e}. With --force they are lost, and the drive goes back to how it was before them"))),
                        Err(e) => log(format!("{}: {e}", s.entry.model)),
                        Ok(()) => {}
                    }
                }
                give_back(&s.entry, &d, true)?;
            }
            self.leftover.lock().unwrap().push((target_name(&s.entry), s.entry.port));
            if let Err(e) = fs::remove_file(&s.entry.cache) {
                log(format!("{}: {} was not deleted: {e}", s.entry.model, s.entry.cache));
            }
            if let Some(folder) = Path::new(&s.entry.cache).parent() {
                let _ = fs::remove_dir(folder); // only if empty
            }
            log(format!("{}: detached", s.entry.model));
            slots.remove(i);
            self.look(&slots);
            self.save(&slots)?;
            done.push(letters);
        }
        match (done.is_empty(), letter) {
            (true, Some(l)) => Err(error(format!("{l} does not use TyreWarmer"))),
            (true, None) => Ok("nothing was attached".into()),
            _ => Ok(format!("{} works on its own again", done.join(" "))),
        }
    }
}

impl Slot {
    fn has(&self, letter: &str) -> bool {
        self.letters().split(' ').any(|x| x.trim_end_matches(':').eq_ignore_ascii_case(letter.trim_end_matches(['\\', ':'])))
    }
    fn letters(&self) -> String {
        let now = self.served.as_ref().and_then(|s| s.number().ok()).map(drive::letters).unwrap_or_default();
        if now.is_empty() { self.entry.letters() } else { now }
    }
    fn status(&self) -> DiskStatus {
        let forgotten: Vec<String> = self.served.iter().flat_map(|s| s.volumes()).filter(|(_, kept)| !kept).map(|(v, _)| v.letter).collect();
        DiskStatus { model: self.entry.model.clone(), size: self.entry.size, letters: self.letters(), cache: self.entry.cache.clone(), cache_size: self.served.as_ref().map_or(0, |s| s.cache.ssd().len()), problem: self.problem.clone(), forgotten: forgotten.join(" "), stats: self.served.as_ref().map(|s| s.cache.stats()), waiting: self.served.as_ref().and_then(|s| s.behind.waiting()) }
    }
}

fn one_drive(v: &Volume) -> io::Result<u32> {
    match v.drives[..] {
        [n] => Ok(n),
        _ => Err(error(format!("{} spans several drives", v.letter))),
    }
}

/// Why a drive cannot be made quicker, if so. `system` are the drives of Windows.
pub fn unfit(d: &Drive, system: &[u32]) -> Option<&'static str> {
    Some(match d {
        _ if system.contains(&d.number) => "Windows starts from that drive or keeps its paging file there",
        d if d.iscsi => "it is a network disk",
        d if d.id.is_empty() => "it has no partition table",
        d if d.pooled => "it is a dynamic disk or part of a storage pool",
        d if d.sector != 512 => "its sectors are not of 512 bytes",
        d if d.rotates == Some(false) => "it is already an SSD",
        _ => return None,
    })
}

/// Drives Windows cannot do without.
pub fn system_drives() -> io::Result<Vec<u32>> {
    let volumes = Volume::list();
    let mut letters = vec![std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())];
    letters.extend(super::paging_files().iter().filter_map(|p| p.trim_start_matches(r"\??\").get(..2).map(str::to_string)));
    let boot = super::boot_device();
    let found: Vec<u32> = volumes.iter().filter(|v| letters.iter().any(|l| l.eq_ignore_ascii_case(&v.letter)) || boot.is_some() && v.device() == boot).flat_map(|v| v.drives.clone()).collect();
    if found.is_empty() {
        return Err(error("cannot tell which drive Windows runs from"));
    }
    Ok(found)
}

struct Place {
    folder: PathBuf,
    size: u64,
    /// The suggested one, if this takes more than that from the SSD of Windows.
    better: Option<u64>,
}

/// Checks where the copies would go, and how much room they get. `back` is what the cache that is
/// there now gives back.
fn place_cache(hdd: u32, hdd_size: u64, letter: &str, size: Option<u64>, back: u64) -> io::Result<Place> {
    let v = Volume::with_letter(letter)?;
    let ssd = Drive::get(one_drive(&v)?)?;
    let refuse = |why: String| Err(error(format!("{} cannot hold the cache: {why}", v.letter)));
    if ssd.number == hdd {
        return refuse("it is on the hard drive itself".into());
    }
    if ssd.ours || ssd.iscsi {
        return refuse("it is not on an SSD of this computer".into());
    }
    if ssd.rotates == Some(true) {
        return refuse("it is on a hard drive, not on an SSD".into());
    }
    let root = format!(r"{}\", v.letter);
    if drive::about(&root).1 != "NTFS" {
        return refuse("it is not formatted as NTFS".into());
    }
    // Perhaps a cache was deleted just now.
    let _ = v.flush();
    let (free, _) = drive::space(&root)?;
    let system = system_drives()?.contains(&ssd.number);
    let room = sizing::room(hdd_size, ssd.size, free + back, system);
    let wanted = size.unwrap_or(room.good) >> 20 << 20;
    let why = || format!("{} are free{}", human(free + back), if system { ", and Windows needs some of them" } else { "" });
    if wanted > room.most {
        return refuse(format!("{} are too many: {}", human(wanted), why()));
    }
    if wanted < MIN_CACHE {
        return refuse(format!("{} are too few: {}", human(wanted), why()));
    }
    Ok(Place { folder: PathBuf::from(root).join("TyreWarmer"), size: wanted, better: (system && wanted > room.good).then_some(room.good) })
}
