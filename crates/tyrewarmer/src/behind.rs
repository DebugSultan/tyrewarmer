//! Writes that go to the SSD first, and to the hard drive when it has time.
//!
//! This is off unless the user wants it: until they are transferred, the last writes are only on the
//! SSD, and if it dies they are lost. What must not happen is that they take the rest with them:
//!
//! * Writes are added to a log on the SSD, and transferred in the same order. Two writes can change
//!   places only if the system did not ask for a flush in between, which is what every drive with a
//!   write cache does. So at any moment the hard drive alone is as if the power had gone some time
//!   ago: file systems are made to survive that.
//! * A flush makes the log durable. After a power failure what was in it is transferred again.
//! * If the drive was used without us, what waits is thrown away: written over the changes of
//!   someone else, it would destroy the volume.
//!
//! The log is a ring of batches. Each has a header with a checksum of everything in it, and the
//! checksum of the header before: an old batch cannot be taken for the next one.

use crate::{
    buf::{Buf, PAGE},
    cache::{read_pages, Memory},
    disk::Disk,
    witness::{self, Encrypted, Witness},
};
use std::{
    collections::{hash_map::RandomState, BTreeMap, VecDeque},
    hash::BuildHasher,
    io,
    ops::Range,
    sync::{
        atomic::{
            AtomicBool,
            Ordering::SeqCst,
        },
        mpsc::sync_channel,
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use rustc_hash::FxHashMap;
use xxhash_rust::xxh3::xxh3_64;

const MAGIC: &[u8; 8] = b"TYREWRB1";
/// In the area there are first two states, written in turns, each in this many bytes: a page that
/// says where the oldest batch is, and how the hard drive is without any batch from there on.
const STATE: usize = 8 * PAGE;
const SEALS_AT: u64 = 2 * STATE as u64;
const RING_AT: u64 = (SEALS_AT + witness::SEALS as u64).next_multiple_of(1 << 20);

/// Largest batch, with its header.
const BATCH: usize = 4 << 20;
/// Each part of a write with a checksum of its own.
const CHUNK: usize = 64 << 10;
const HEADER: usize = 64;
const ENTRY: usize = 24;
const MOST_CHUNKS: usize = (PAGE - HEADER) / ENTRY;
/// The smallest area that works.
const LEAST: u64 = RING_AT + 5 * BATCH as u64;
/// Batches kept in memory until they are transferred, so that the SSD does not have to read them.
const IN_MEMORY: usize = 64 << 20;
/// Most pieces that can wait: each takes about 100 bytes of memory.
const MOST_PIECES: usize = 1 << 20;
/// Transferred in one go, before looking again at what is more urgent; and the same in a hurry.
const TURN: u64 = 16 << 20;
const LONG_TURN: u64 = 64 << 20;
/// Sorted together, and written to the hard drive in one request.
const GROUP: usize = 32 << 20;
const RUN: usize = 4 << 20;
/// A program reading from the hard drive goes first, but only for so long.
const QUIET: Duration = Duration::from_millis(30);
const OLD: Duration = Duration::from_secs(300);
/// While the SSD is busy with what comes, only what is still in memory is transferred: a cheap one that
/// has to read at the same time writes slower than a hard drive. It is busy if in about the last second
/// it was writing for more than this part of the time.
const BUSY: f64 = 0.5;
const LATELY: Duration = Duration::from_secs(1);
/// What was just written stays on the SSD for a moment: more may come for the same place, or near.
const SETTLE: Duration = Duration::from_secs(1);
/// How often the room of what was transferred is given back, if nobody is waiting for it.
const REST: Duration = Duration::from_secs(2);
/// With less than this left, those who write can wait for the end.
const ALMOST: u64 = BATCH as u64;

/// Where a batch goes. Places only grow: the one in the ring is the rest of a division.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Point {
    place: u64,
    number: u64,
    /// Checksum of the header before this one.
    chain: u64,
}

struct Chunk {
    offset: u64,
    len: u32,
    /// In its batch.
    at: u32,
    sum: u64,
}

struct Batch {
    start: Point,
    end: Point,
    /// Flushes that ended before it.
    epoch: u64,
    since: Instant,
    chunks: Vec<Chunk>,
    memory: Mutex<Option<Arc<Buf>>>,
}

impl Batch {
    fn in_memory(&self) -> bool {
        self.memory.lock().unwrap().is_some()
    }
    fn size(&self) -> u64 {
        self.end.place - self.start.place
    }
    fn good(&self, data: &[u8]) -> bool {
        self.chunks.iter().all(|c| c.sum == xxh3_64(&data[c.at as usize..][..c.len as usize]))
    }
}

/// Parts of the drive, each with the batch that has its last content. They never overlap.
#[derive(Default)]
struct Pieces(BTreeMap<u64, Piece>);

#[derive(Clone)]
struct Piece {
    len: u32,
    batch: Arc<Batch>,
    chunk: u16,
}

impl Pieces {
    fn insert(&mut self, batch: &Arc<Batch>, chunk: u16) {
        let c = &batch.chunks[chunk as usize];
        let (start, end) = (c.offset, c.offset + u64::from(c.len));
        if let Some((s, p)) = self.0.range_mut(..start).next_back() {
            let e = s + u64::from(p.len);
            if e > start {
                p.len = (start - s) as u32;
                if e > end {
                    let rest = Piece { len: (e - end) as u32, ..p.clone() };
                    self.0.insert(end, rest);
                }
            }
        }
        while let Some(s) = self.0.range(start..end).next().map(|(s, _)| *s) {
            let p = self.0.remove(&s).unwrap();
            let e = s + u64::from(p.len);
            if e > end {
                self.0.insert(end, Piece { len: (e - end) as u32, ..p });
            }
        }
        self.0.insert(start, Piece { len: c.len, batch: batch.clone(), chunk });
    }

    /// What is known of a part of the drive, in order.
    fn within(&self, start: u64, end: u64) -> Vec<(Range<u64>, Piece)> {
        let before = self.0.range(..start).next_back().filter(|(s, p)| *s + u64::from(p.len) > start);
        let all = before.into_iter().chain(self.0.range(start..end));
        all.map(|(s, p)| ((*s).max(start)..(s + u64::from(p.len)).min(end), p.clone())).collect()
    }

    /// Forgets what still has its last content in this batch.
    fn remove(&mut self, batch: &Arc<Batch>) {
        for c in &batch.chunks {
            let mine = self.0.range(c.offset..c.offset + u64::from(c.len)).filter(|(_, p)| Arc::ptr_eq(&p.batch, batch));
            for s in mine.map(|(s, _)| *s).collect::<Vec<_>>() {
                self.0.remove(&s);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Writes go to the hard drive.
    Off,
    /// Changing: writes wait.
    Shut,
    On,
    /// As `On`, but what waits is transferred as fast as possible.
    Leaving,
    /// Something that was waiting cannot be read any more. The drive must be taken away from the
    /// system, which knows of writes that the hard drive will never see.
    Lost,
}

/// A write to be added to the log.
struct Request {
    offset: u64,
    data: Buf,
    taken: Mutex<usize>,
    /// Whether it went well, once it is known.
    done: OnceLock<bool>,
}

struct State {
    mode: Mode,
    area: Option<Arc<Area>>,
    /// Writes on their way to the hard drive.
    direct: usize,
    queue: VecDeque<Arc<Request>>,
    /// Someone is adding a batch, for everyone.
    leading: bool,
    /// Where the next batch goes, and where the oldest is that must not be written over.
    head: Point,
    tail: Point,
    epoch: u64,
    /// The first batch that may not be durable.
    unsafe_from: u64,
    syncing: bool,
    pieces: Pieces,
    waiting: VecDeque<Arc<Batch>>,
    /// Transferred, but their room cannot be used yet.
    moved: VecDeque<Arc<Batch>>,
    bytes: u64,
    in_memory: usize,
    /// Someone needs room.
    full: bool,
    /// Most bytes that can wait. While leaving it gets lower, so that it ends even if the system
    /// never stops writing.
    limit: u64,
    hurry: bool,
    /// The SSD refused something: nothing more is added to the log.
    broken: bool,
    /// Why nothing gets transferred, if that is so.
    stuck: Option<io::ErrorKind>,
    reading: usize,
    last_read: Instant,
    load: Load,
    closing: bool,
}

/// How much of the time the SSD spends writing the log. What happened long ago counts less.
struct Load {
    share: f64,
    until: Instant,
}

impl Load {
    fn new() -> Self {
        Self { share: 0.0, until: Instant::now() }
    }

    fn now(&self) -> f64 {
        self.share * left_after(self.until.elapsed())
    }

    /// It was writing from `begin` until now.
    fn wrote(&mut self, begin: Instant) {
        self.share = self.now() + 1.0 - left_after(begin.elapsed());
        self.until = Instant::now();
    }
}

/// How much something still counts after some time.
fn left_after(time: Duration) -> f64 {
    (-time.as_secs_f64() / LATELY.as_secs_f64()).exp()
}

/// The part of the SSD where writes wait.
struct Area {
    ssd: Arc<dyn Disk>,
    ring: u64,
    /// Which drive it is for.
    owner: u64,
    session: u64,
    saved: Mutex<u64>,
    drive: Mutex<Prints>,
}

/// What tells whether the hard drive is as we left it.
#[derive(Default)]
struct Prints {
    /// Of the sectors that almost every system changes when it mounts a volume, by their offset.
    /// Each must have what it had when the oldest batch began to wait, or what a batch has for it.
    sectors: BTreeMap<u64, u64>,
    encrypted: Vec<Encrypted>,
    /// There may be seals on the volumes, made before the first transfer.
    sealed: bool,
}

const SECTOR: usize = crate::disk::SECTOR as usize;

impl Prints {
    /// Adds what is not known yet.
    fn learn(&mut self, w: &Witness) {
        for (at, data) in w.contents() {
            for (n, sector) in data.chunks(SECTOR).enumerate() {
                self.sectors.entry(at + (n * SECTOR) as u64).or_insert_with(|| xxh3_64(sector));
            }
        }
        self.encrypted = w.encrypted().to_vec();
    }

    fn wrote(&mut self, offset: u64, data: &[u8]) {
        for (at, print) in self.sectors.range_mut(offset..offset + data.len() as u64) {
            *print = xxh3_64(&data[(at - offset) as usize..][..SECTOR]);
        }
    }

    fn save(&self, out: &mut [u8]) -> io::Result<()> {
        let mut all = vec![self.sectors.len() as u64];
        all.extend(self.sectors.iter().flat_map(|(at, print)| [*at, *print]));
        for e in &self.encrypted {
            let (start, places) = e.known();
            all.extend([start, places.len() as u64]);
            all.extend(places.iter().flat_map(|(at, len)| [*at, *len as u64]));
        }
        if (all.len() + 1) * 8 > out.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "there are too many volumes on the drive"));
        }
        out.fill(0);
        all.iter().zip(out.as_chunks_mut::<8>().0).for_each(|(n, out)| *out = n.to_le_bytes());
        Ok(())
    }

    fn load(from: &[u8]) -> Self {
        let mut all = from.as_chunks::<8>().0.iter().map(|n| u64::from_le_bytes(*n));
        let mut next = || all.next().unwrap_or(0);
        let mut p = Self::default();
        for _ in 0..next() {
            p.sectors.insert(next(), next());
        }
        loop {
            // No partition begins at 0, where the table is.
            let (start, count) = (next(), next());
            if start == 0 {
                return p;
            }
            p.encrypted.extend(Encrypted::again(start, (0..count).map(|_| (next(), next() as usize)).collect()));
        }
    }
}

pub struct Behind {
    hdd: Arc<dyn Disk>,
    note: Arc<dyn Memory>,
    state: Mutex<State>,
    changed: Condvar,
    /// Whether to look for pieces at all.
    used: AtomicBool,
    /// Whatever is being transferred, it can be done again.
    interrupt: AtomicBool,
    mover: Mutex<Option<JoinHandle<()>>>,
}

/// What was found at the start.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// Bytes that were waiting, and will be transferred.
    Waiting(u64),
    /// Bytes that cannot be transferred any more: the drive was used without us, or the SSD failed.
    Dropped(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Waiting {
    /// Bytes that only the SSD has, and most that there can be.
    pub bytes: u64,
    pub room: u64,
    /// It is being turned off.
    pub leaving: bool,
    pub stuck: bool,
}

fn lost() -> io::Error {
    io::Error::other("some writes were only on the SSD, and it cannot read them any more")
}

fn word(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

impl Area {
    fn new(ssd: Arc<dyn Disk>, hdd: &dyn Disk, serial: &str) -> io::Result<Self> {
        if ssd.len() < LEAST {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "too little room for the writes that wait"));
        }
        let ring = (ssd.len() - RING_AT) / PAGE as u64 * PAGE as u64;
        let owner = xxh3_64(format!("{serial} {} {ring}", hdd.len()).as_bytes());
        // Nobody can know it before: the first batch must have it.
        let session = RandomState::new().hash_one(owner);
        Ok(Self { ssd, ring, owner, session, saved: Mutex::new(0), drive: Mutex::default() })
    }

    /// Where a batch written at `p` really begins: it is never split at the end of the ring.
    fn fit(&self, place: u64) -> u64 {
        let left = self.ring - place % self.ring;
        if left < BATCH as u64 { place + left } else { place }
    }

    fn at(&self, place: u64) -> u64 {
        RING_AT + place % self.ring
    }

    /// Says where the oldest batch is, durably, and how the drive is now, that must have everything
    /// that came before it. `None` if there is nothing, and nothing will follow.
    fn save(&self, tail: Option<Point>) -> io::Result<()> {
        let mut saved = self.saved.lock().unwrap();
        let mut b = Buf::new(STATE);
        let (head, prints) = b.split_at_mut(PAGE);
        self.drive.lock().unwrap().save(prints)?;
        *saved = saved.checked_add(1).ok_or(io::ErrorKind::InvalidData)?;
        let p = tail.unwrap_or_default();
        head[8..16].copy_from_slice(MAGIC);
        for (n, v) in [*saved, self.owner, u64::from(tail.is_some()), p.place, p.number, p.chain, xxh3_64(prints)].iter().enumerate() {
            head[16 + n * 8..24 + n * 8].copy_from_slice(&v.to_le_bytes());
        }
        let sum = xxh3_64(&head[8..]);
        head[..8].copy_from_slice(&sum.to_le_bytes());
        self.ssd.write(*saved % 2 * STATE as u64, &b)?;
        self.ssd.flush()
    }

    /// The oldest batch according to the last state saved, if the log was in use for this drive.
    fn load(&self) -> io::Result<Option<Point>> {
        let mut b = Buf::new(2 * STATE);
        self.ssd.read(0, &mut b)?;
        let good = b.chunks(STATE).filter(|s| word(s, 0) == xxh3_64(&s[8..PAGE]) && &s[8..16] == MAGIC && word(s, 64) == xxh3_64(&s[PAGE..]));
        let Some(s) = good.max_by_key(|s| word(s, 16)) else { return Ok(None) };
        *self.saved.lock().unwrap() = word(s, 16);
        if word(s, 24) != self.owner || word(s, 32) != 1 {
            return Ok(None);
        }
        *self.drive.lock().unwrap() = Prints::load(&s[PAGE..]);
        Ok(Some(Point { place: word(s, 40), number: word(s, 48), chain: word(s, 56) }))
    }

    /// Whether nobody else wrote to the drive since the last time.
    fn recognises(&self, hdd: &dyn Disk, waiting: &VecDeque<Arc<Batch>>) -> io::Result<bool> {
        let drive = self.drive.lock().unwrap();
        for (at, print) in &drive.sectors {
            let mut sector = Buf::new(PAGE);
            read_pages(hdd, *at, &mut sector[..SECTOR])?;
            let now = xxh3_64(&sector[..SECTOR]);
            if now == *print {
                continue;
            }
            // A transfer was interrupted, perhaps.
            let mut known = false;
            for b in waiting.iter() {
                let covers = |c: &&Chunk| (c.offset..c.offset + u64::from(c.len)).contains(at);
                for c in b.chunks.iter().filter(covers) {
                    let mut data = Buf::any((c.len as usize).next_multiple_of(PAGE));
                    self.ssd.read(self.at(b.start.place) + u64::from(c.at), &mut data)?;
                    known |= xxh3_64(&data[(at - c.offset) as usize..][..SECTOR]) == now;
                }
            }
            if !known {
                return Ok(false);
            }
        }
        let mut seals = Buf::new(witness::SEALS);
        self.ssd.read(SEALS_AT, &mut seals)?;
        let seals = witness::load_seals(&seals);
        let encrypted: Vec<_> = drive.encrypted.iter().map(|e| e.clone().with_table(&seals)).collect();
        Ok(seals.is_empty() || Witness::observe(hdd, &encrypted)?.seals_hold(hdd, &seals))
    }

    /// The batches from `tail` on, up to the first that did not get entirely on the SSD, and where
    /// the next one goes.
    fn scan(&self, tail: Point, hdd: u64) -> io::Result<(VecDeque<Arc<Batch>>, Point)> {
        let (mut next, mut found, mut durable) = (tail, VecDeque::new(), 0);
        let mut h = Buf::new(PAGE);
        loop {
            let place = self.fit(next.place);
            if place + PAGE as u64 > tail.place + self.ring {
                break;
            }
            self.ssd.read(self.at(place), &mut h)?;
            let sum = xxh3_64(&h[8..]);
            if word(&h, 0) != sum || &h[8..16] != MAGIC || word(&h, 16) != next.number || word(&h, 24) != next.chain {
                break;
            }
            let mut at = PAGE;
            let chunks: Vec<Chunk> = h[HEADER..]
                .as_chunks::<ENTRY>()
                .0
                .iter()
                .take(word(&h, 56) as usize)
                .map(|e| {
                    let c = Chunk { offset: word(e, 0), len: word(e, 8) as u32, at: at as u32, sum: word(e, 16) };
                    at += (c.len as usize).next_multiple_of(PAGE);
                    c
                })
                .collect();
            if at > BATCH || place + at as u64 > tail.place + self.ring || chunks.iter().any(|c| c.offset.saturating_add(c.len.into()) > hdd) {
                break;
            }
            durable = word(&h, 40);
            let end = Point { place: place + at as u64, number: next.number + 1, chain: sum };
            found.push_back(Arc::new(Batch { start: Point { place, ..next }, end, epoch: word(&h, 48), since: Instant::now(), chunks, memory: Mutex::new(None) }));
            next = end;
        }
        // Of the last ones, after a power failure, only the header may have been written.
        let first = found.iter().position(|b| b.start.number >= durable).unwrap_or(found.len());
        for n in first..found.len() {
            if !found[n].good(&self.read(&found[n])?) {
                next = found[n].start;
                found.truncate(n);
                break;
            }
        }
        Ok((found, next))
    }

    fn read(&self, b: &Batch) -> io::Result<Buf> {
        let mut data = Buf::any(b.size() as usize);
        self.ssd.read(self.at(b.start.place), &mut data)?;
        Ok(data)
    }

    fn save_seals(&self, seals: &[witness::Seal]) -> io::Result<()> {
        let mut b = Buf::new(witness::SEALS);
        witness::save_seals(seals, &mut b);
        self.ssd.write(SEALS_AT, &b)
    }

    /// To be called before anything is written to the hard drive: its seals do not hold any more.
    fn break_seals(&self) -> io::Result<()> {
        let mut drive = self.drive.lock().unwrap();
        if drive.sealed {
            self.save_seals(&[])?;
            self.ssd.flush()?;
            drive.sealed = false;
        }
        Ok(())
    }
}

/// Why a transfer stopped.
enum Failure {
    Hdd(io::Error),
    Ssd,
    Interrupted,
}

impl Behind {
    /// With writes that go straight to the hard drive. `note` remembers, not on the SSD, that what
    /// is there must not be used.
    pub fn new(hdd: Arc<dyn Disk>, note: Arc<dyn Memory>) -> Arc<Self> {
        let state = State {
            mode: Mode::Off,
            area: None,
            direct: 0,
            queue: VecDeque::new(),
            leading: false,
            head: Point::default(),
            tail: Point::default(),
            epoch: 0,
            unsafe_from: 0,
            syncing: false,
            pieces: Pieces::default(),
            waiting: VecDeque::new(),
            moved: VecDeque::new(),
            bytes: 0,
            in_memory: 0,
            full: false,
            limit: u64::MAX,
            hurry: false,
            broken: false,
            stuck: None,
            reading: 0,
            last_read: Instant::now(),
            load: Load::new(),
            closing: false,
        };
        Arc::new(Self { hdd, note, state: Mutex::new(state), changed: Condvar::new(), used: AtomicBool::new(false), interrupt: AtomicBool::new(false), mover: Mutex::new(None) })
    }

    /// Goes on from the last time, with the writes that were waiting in `ssd`.
    ///
    /// If they must be dropped the hard drive is older than the copies in the cache: `note` is set,
    /// so that the cache, opened after this, starts from empty.
    pub fn resume(hdd: Arc<dyn Disk>, ssd: Arc<dyn Disk>, serial: &str, note: Arc<dyn Memory>) -> io::Result<(Arc<Self>, Found)> {
        let area = Area::new(ssd, &*hdd, serial)?;
        let me = Self::new(hdd, note);
        let Some(tail) = area.load()? else {
            me.begin(area, &[], true)?;
            return Ok((me, Found::Nothing));
        };
        let (waiting, head) = area.scan(tail, me.hdd.len())?;
        let bytes = waiting.iter().map(|b| b.size()).sum();
        if !waiting.is_empty() && (me.note.failed() || !area.recognises(&*me.hdd, &waiting)?) {
            me.note.set_failed(true)?;
            area.save(None)?;
            me.begin(area, &[], true)?;
            return Ok((me, Found::Dropped(bytes)));
        }
        // What was found may still be in the memory of the SSD.
        area.ssd.flush()?;
        {
            // What was known is kept: the drive gets there when everything is transferred again.
            let mut drive = area.drive.lock().unwrap();
            if waiting.is_empty() {
                drive.sectors.clear();
            }
            let w = Witness::observe(&*me.hdd, &drive.encrypted)?;
            drive.learn(&w);
            drive.sealed = true;
        }
        me.used.store(true, SeqCst);
        {
            let mut st = me.lock();
            st.epoch = waiting.back().map_or(0, |b| b.epoch) + 1;
            for b in &waiting {
                (0..b.chunks.len() as u16).for_each(|c| st.pieces.insert(b, c));
            }
            (st.tail, st.head, st.unsafe_from, st.bytes, st.waiting) = (tail, head, head.number, bytes, waiting);
            (st.mode, st.area) = (Mode::On, Some(Arc::new(area)));
        }
        me.start_mover();
        Ok((me, if bytes > 0 { Found::Waiting(bytes) } else { Found::Nothing }))
    }

    /// Makes sure that nothing is found in `ssd`. There could be anything, even something made on
    /// purpose by a program that had that part of the SSD before, so it is not even read. To be
    /// called before it is written anywhere that [`Behind::resume`] should look there.
    pub fn clear(ssd: &dyn Disk) -> io::Result<()> {
        ssd.write(0, &Buf::new(SEALS_AT as usize + witness::SEALS))?;
        ssd.flush()
    }

    /// From now on writes wait in `ssd`. What is known of the encrypted partitions must be told.
    pub fn start(self: &Arc<Self>, ssd: Arc<dyn Disk>, serial: &str, known: &[Encrypted]) -> io::Result<()> {
        let area = Area::new(ssd, &*self.hdd, serial)?;
        {
            let mut st = self.lock();
            if st.mode != Mode::Off {
                return Err(io::Error::other("it is on already"));
            }
            st.mode = Mode::Shut;
            while st.direct > 0 {
                st = self.wait(st);
            }
        }
        // What is written there now does not come after what will wait here.
        let begun = self.hdd.flush().and_then(|()| self.begin(area, known, false));
        if begun.is_err() {
            self.lock().mode = Mode::Off;
            self.changed.notify_all();
        }
        begun
    }

    /// Volumes in use do not need a seal, that takes a while: see [`Witness`].
    fn begin(self: &Arc<Self>, area: Area, known: &[Encrypted], seal: bool) -> io::Result<()> {
        area.load()?;
        let w = Witness::observe(&*self.hdd, known)?;
        area.save_seals(&if seal { w.seal(&*self.hdd, &*self.hdd) } else { vec![] })?;
        {
            let mut drive = area.drive.lock().unwrap();
            *drive = Prints { sealed: true, ..Prints::default() };
            drive.learn(&w);
        }
        let first = Point { place: 0, number: 1, chain: area.session };
        area.ssd.flush()?;
        area.save(Some(first))?;
        // Before there is anything to be found.
        self.used.store(true, SeqCst);
        {
            let mut st = self.lock();
            (st.broken, st.limit) = (false, u64::MAX);
            (st.head, st.tail, st.unsafe_from, st.epoch) = (first, first, 1, 1);
            (st.mode, st.area) = (Mode::On, Some(Arc::new(area)));
        }
        self.start_mover();
        self.changed.notify_all();
        Ok(())
    }

    fn start_mover(self: &Arc<Self>) {
        let me = self.clone();
        let old = self.mover.lock().unwrap().replace(std::thread::spawn(move || me.run_mover()));
        old.map(JoinHandle::join);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn wait<'a>(&self, st: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(st).unwrap()
    }

    /// `None` if writes go straight to the hard drive.
    pub fn waiting(&self) -> Option<Waiting> {
        let st = self.lock();
        let area = st.area.as_ref()?;
        Some(Waiting { bytes: st.bytes, room: area.ring, leaving: st.mode != Mode::On, stuck: st.stuck.is_some() })
    }

    /// Whether the drive must be taken away from the system: see [`Mode::Lost`].
    pub fn is_lost(&self) -> bool {
        self.lock().mode == Mode::Lost
    }

    /// Begins to do what [`Behind::stop`] does, without waiting for the end: that is when
    /// [`Behind::waiting`] says `None`.
    pub fn leave_now(&self) {
        let mut st = self.lock();
        if st.mode == Mode::On {
            (st.mode, st.limit) = (Mode::Leaving, st.bytes);
            self.changed.notify_all();
        }
    }

    /// Changes idea after [`Behind::leave_now`]. Returns whether it was in time.
    pub fn stay(&self) -> bool {
        let mut st = self.lock();
        if st.mode == Mode::Leaving && !st.broken {
            (st.mode, st.limit) = (Mode::On, u64::MAX);
            self.changed.notify_all();
        }
        st.mode == Mode::On
    }

    /// Transfers everything, and from then on writes go to the hard drive. It can take minutes, and
    /// meanwhile the drive can be used.
    pub fn stop(&self) -> io::Result<()> {
        self.leave_now();
        let mut st = self.lock();
        loop {
            match st.mode {
                Mode::Off => break,
                Mode::Lost => return Err(lost()),
                _ => {}
            }
            if let Some(e) = st.stuck {
                if !st.broken {
                    (st.mode, st.limit) = (Mode::On, u64::MAX);
                    self.changed.notify_all();
                }
                return Err(io::Error::new(e, "the hard drive refuses the writes that were waiting"));
            }
            if st.closing {
                return Err(io::Error::other("interrupted"));
            }
            st = self.wait(st);
        }
        drop(st);
        let mover = self.mover.lock().unwrap().take();
        mover.map(JoinHandle::join);
        Ok(())
    }

    /// Transfers what waits, for some time at most. Returns how much is left.
    pub fn hurry(&self, most: Duration) -> u64 {
        let begin = Instant::now();
        let mut st = self.lock();
        st.hurry = true;
        self.changed.notify_all();
        while !st.waiting.is_empty() && st.stuck.is_none() && st.mode != Mode::Lost && begin.elapsed() < most {
            st = self.changed.wait_timeout(st, most.saturating_sub(begin.elapsed()).min(Duration::from_millis(200))).unwrap().0;
        }
        st.hurry = false;
        st.bytes
    }

    /// Leaves everything durable, also what still waits. No reads or writes may follow.
    pub fn close(&self) -> io::Result<()> {
        self.lock().closing = true;
        self.interrupt.store(true, SeqCst);
        self.changed.notify_all();
        let mover = self.mover.lock().unwrap().take();
        mover.map(JoinHandle::join);
        let (area, mode) = {
            let st = self.lock();
            (st.area.clone(), st.mode)
        };
        let Some(area) = area.filter(|_| !matches!(mode, Mode::Off | Mode::Lost)) else { return self.hdd.flush() };
        area.ssd.flush()?;
        self.free(&area).map_err(|e| match e { Failure::Hdd(e) => e, _ => lost() })?;
        if self.lock().waiting.is_empty() {
            return Ok(());
        }
        // The drive as it is now, without what waits: so it will be found if nobody else uses it.
        let w = Witness::observe(&*self.hdd, &area.drive.lock().unwrap().encrypted)?;
        area.save_seals(&w.seal(&*self.hdd, &*self.hdd))?;
        area.ssd.flush()
    }

    /// The SSD does not take writes any more. What waits can perhaps still be read.
    fn leave(&self, st: &mut State) {
        st.broken = true;
        if self.note.set_failed(true).is_err() {
            return self.lose(st);
        }
        if st.mode == Mode::On {
            (st.mode, st.limit) = (Mode::Leaving, st.bytes);
        }
        self.changed.notify_all();
    }

    fn lose(&self, st: &mut State) {
        if st.mode != Mode::Lost {
            // If neither can be written, at the next start the hard drive will look used by others.
            let _ = self.note.set_failed(true).or_else(|_| st.area.as_ref().map_or(Ok(()), |a| a.save(None)));
            st.mode = Mode::Lost;
        }
        self.changed.notify_all();
    }

    /// Adds to the log as many of the queued writes as fit in a batch.
    fn lead<'a>(&'a self, mut st: MutexGuard<'a, State>, area: &Area) -> MutexGuard<'a, State> {
        st.leading = true;
        let (mut parts, mut ended, mut size) = (Vec::<(Arc<Request>, Range<usize>)>::new(), vec![], PAGE);
        while let Some(r) = st.queue.front().cloned() {
            let mut taken = r.taken.lock().unwrap();
            while *taken < r.data.len() && parts.len() < MOST_CHUNKS {
                let n = CHUNK.min(r.data.len() - *taken);
                if size + n.next_multiple_of(PAGE) > BATCH {
                    break;
                }
                parts.push((r.clone(), *taken..*taken + n));
                size += n.next_multiple_of(PAGE);
                *taken += n;
            }
            if *taken < r.data.len() {
                break;
            }
            drop(taken);
            st.queue.pop_front();
            ended.push(r);
        }
        let start = Point { place: area.fit(st.head.place), ..st.head };
        let full = |st: &State| start.place + size as u64 > st.tail.place + area.ring || st.pieces.0.len() > MOST_PIECES;
        // If nothing gets transferred, waiting for that is of no use.
        let limited = |st: &State| st.bytes > 0 && st.bytes + size as u64 > st.limit && st.stuck.is_none();
        while full(&st) || limited(&st) {
            if st.mode == Mode::Lost || st.closing || st.stuck.is_some() || st.broken {
                if !st.broken {
                    let failed = parts.iter().map(|p| &p.0);
                    failed.for_each(|r| _ = r.done.set(false));
                    st.queue.retain(|q| q.done.get().is_none());
                }
                st.leading = false;
                self.changed.notify_all();
                return st;
            }
            st.full |= full(&st);
            self.changed.notify_all();
            st = self.wait(st);
        }
        let (epoch, durable) = (st.epoch, st.unsafe_from);
        drop(st);
        let mut b = Buf::any(size);
        b[..PAGE].fill(0);
        let (mut chunks, mut at) = (Vec::with_capacity(parts.len()), PAGE);
        for (n, (r, range)) in parts.iter().enumerate() {
            let data = &r.data[range.clone()];
            let c = Chunk { offset: r.offset + range.start as u64, len: data.len() as u32, at: at as u32, sum: xxh3_64(data) };
            b[at..at + data.len()].copy_from_slice(data);
            let end = at + data.len().next_multiple_of(PAGE);
            b[at + data.len()..end].fill(0);
            at = end;
            for (k, v) in [c.offset, u64::from(c.len), c.sum].iter().enumerate() {
                b[HEADER + n * ENTRY + k * 8..][..8].copy_from_slice(&v.to_le_bytes());
            }
            chunks.push(c);
        }
        b[8..16].copy_from_slice(MAGIC);
        for (n, v) in [start.number, start.chain, area.session, durable, epoch, chunks.len() as u64].iter().enumerate() {
            b[16 + n * 8..24 + n * 8].copy_from_slice(&v.to_le_bytes());
        }
        let sum = xxh3_64(&b[8..PAGE]);
        b[..8].copy_from_slice(&sum.to_le_bytes());
        let begin = Instant::now();
        let written = area.ssd.write(area.at(start.place), &b);

        let mut st = self.lock();
        st.leading = false;
        st.load.wrote(begin);
        if written.is_err() {
            // They stay without an answer until they can go to the hard drive.
            for r in ended.into_iter().rev() {
                st.queue.push_front(r);
            }
            st.queue.iter().for_each(|r| *r.taken.lock().unwrap() = 0);
            self.leave(&mut st);
            return st;
        }
        let end = Point { place: start.place + size as u64, number: start.number + 1, chain: sum };
        let keep = st.in_memory + size <= IN_MEMORY.min(area.ring as usize / 8);
        st.in_memory += if keep { size } else { 0 };
        let batch = Arc::new(Batch { start, end, epoch, since: Instant::now(), chunks, memory: Mutex::new(keep.then(|| Arc::new(b))) });
        (0..batch.chunks.len() as u16).for_each(|c| st.pieces.insert(&batch, c));
        st.bytes += size as u64;
        st.head = end;
        st.waiting.push_back(batch);
        ended.iter().for_each(|r| _ = r.done.set(true));
        self.changed.notify_all();
        st
    }

    /// Reads from the log what is there of `pieces` into `buf`, that begins at `offset`.
    fn read_pieces(&self, area: &Area, pieces: &[(Range<u64>, Piece)], offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let mut copy = |(range, p): &(Range<u64>, Piece), chunk: &[u8]| {
            let from = (range.start - p.batch.chunks[p.chunk as usize].offset) as usize;
            let len = (range.end - range.start) as usize;
            buf[(range.start - offset) as usize..][..len].copy_from_slice(&chunk[from..from + len]);
        };
        let mut i = 0;
        while i < pieces.len() {
            let b = &pieces[i].1.batch;
            let memory = b.memory.lock().unwrap().clone();
            let chunk = |n: u16| &b.chunks[n as usize];
            if let Some(m) = memory {
                let c = chunk(pieces[i].1.chunk);
                copy(&pieces[i], &m[c.at as usize..][..c.len as usize]);
                i += 1;
                continue;
            }
            // Those that follow each other also there are read together.
            let next = |w: &[(Range<u64>, Piece)]| Arc::ptr_eq(&w[1].1.batch, b) && (w[0].1.chunk..=w[0].1.chunk + 1).contains(&w[1].1.chunk);
            let n = pieces[i..].windows(2).take_while(|w| next(w)).count() + 1;
            let (first, last) = (chunk(pieces[i].1.chunk), chunk(pieces[i + n - 1].1.chunk));
            let end = last.at as usize + (last.len as usize).next_multiple_of(PAGE);
            let mut data = Buf::any(end - first.at as usize);
            area.ssd.read(area.at(b.start.place) + u64::from(first.at), &mut data)?;
            for p in &pieces[i..i + n] {
                let c = chunk(p.1.chunk);
                let d = &data[(c.at - first.at) as usize..][..c.len as usize];
                if xxh3_64(d) != c.sum {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                copy(p, d);
            }
            i += n;
        }
        Ok(())
    }

    /// Whether now is a good time to use the hard drive for what waits.
    fn may_move(&self, st: &State, area: &Area) -> bool {
        let Some(age) = st.waiting.front().map(|b| b.since.elapsed()) else { return false };
        let settled = age > SETTLE || st.bytes > TURN;
        let cheap = self.may_read(st, area) || st.waiting.front().is_some_and(|b| b.in_memory());
        self.pressed(st, area) || age > OLD || settled && cheap && st.reading == 0 && st.last_read.elapsed() > QUIET
    }

    /// Whether what waits can also be read from the SSD to transfer it.
    fn may_read(&self, st: &State, area: &Area) -> bool {
        self.pressed(st, area) || st.load.now() < BUSY || st.waiting.front().is_some_and(|b| b.since.elapsed() > OLD)
    }

    fn pressed(&self, st: &State, area: &Area) -> bool {
        st.full || st.hurry || matches!(st.mode, Mode::Leaving | Mode::Shut) || st.bytes > area.ring / 4 * 3
    }

    fn run_mover(&self) {
        let mut st = self.lock();
        let Some(area) = st.area.clone() else { return };
        let mut freed = Instant::now();
        while !st.closing && st.mode != Mode::Lost {
            if self.may_move(&st, &area) {
                let most = if self.pressed(&st, &area) { LONG_TURN } else { TURN };
                let (mut size, all) = (0, self.may_read(&st, &area));
                let some: Vec<_> = st.waiting.iter().take_while(|b| { size += b.size(); size <= most.max(b.size()) && (all || b.in_memory()) }).cloned().collect();
                drop(st);
                let moved = self.transfer(&area, some);
                st = self.lock();
                match moved {
                    Ok(()) | Err(Failure::Interrupted) => {}
                    Err(Failure::Ssd) => self.lose(&mut st),
                    Err(Failure::Hdd(e)) => {
                        // It may only be unplugged: what waits is not lost.
                        st.stuck = Some(e.kind());
                        if st.mode == Mode::Shut {
                            // Nobody must wait for something that may never come.
                            st.mode = Mode::Leaving;
                        }
                        self.changed.notify_all();
                        st = self.changed.wait_timeout(st, Duration::from_secs(1)).unwrap().0;
                    }
                }
            }
            let rest = freed.elapsed() > REST || st.full || st.waiting.is_empty() && self.pressed(&st, &area);
            if !st.moved.is_empty() && rest && st.mode != Mode::Lost {
                drop(st);
                let done = self.free(&area);
                st = self.lock();
                freed = Instant::now();
                match done {
                    Ok(()) | Err(Failure::Interrupted) => {}
                    Err(Failure::Hdd(e)) => {
                        st.stuck = Some(e.kind());
                        self.changed.notify_all();
                        st = self.changed.wait_timeout(st, Duration::from_secs(1)).unwrap().0;
                    }
                    Err(Failure::Ssd) => {
                        self.leave(&mut st);
                        if st.waiting.is_empty() {
                            st.moved.clear();
                        }
                    }
                }
                continue;
            }
            if st.mode == Mode::Leaving && st.bytes <= ALMOST && st.stuck.is_none() {
                st.mode = Mode::Shut;
            }
            if st.mode == Mode::Shut && st.waiting.is_empty() && st.moved.is_empty() && !st.leading && (st.queue.is_empty() || st.broken) {
                // If it cannot be written that nothing waits, the note was made already or is now.
                if area.save(None).is_err() && self.note.set_failed(true).is_err() {
                    self.lose(&mut st);
                    break;
                }
                st.mode = Mode::Off;
                st.area = None;
                self.used.store(false, SeqCst);
                self.changed.notify_all();
                return;
            }
            if self.may_move(&st, &area) {
                continue;
            }
            let pause = if !st.waiting.is_empty() { QUIET } else if !st.moved.is_empty() { REST } else { Duration::from_secs(60) };
            st = self.changed.wait_timeout(st, pause).unwrap().0;
        }
    }

    /// Writes some batches to the hard drive, the oldest first.
    fn transfer(&self, area: &Area, some: Vec<Arc<Batch>>) -> Result<(), Failure> {
        std::thread::scope(|s| {
            let (send, receive) = sync_channel::<Result<(Arc<Batch>, Arc<Buf>), ()>>(8);
            // The SSD goes on reading while the hard drive writes.
            s.spawn(move || {
                for b in some {
                    let memory = b.memory.lock().unwrap().clone();
                    let data = memory.map_or_else(|| area.read(&b).ok().filter(|d| b.good(d)).map(Arc::new).ok_or(()), Ok);
                    let failed = data.is_err();
                    if send.send(data.map(|d| (b, d))).is_err() || failed {
                        return;
                    }
                }
            });
            let (mut group, mut size) = (Vec::<(Arc<Batch>, Arc<Buf>)>::new(), 0);
            for next in receive {
                let Ok(next) = next else { return Err(Failure::Ssd) };
                // Only between two flushes the order can change.
                if group.last().is_some_and(|(b, _)| b.epoch != next.0.epoch) || size > GROUP {
                    self.write_group(area, &std::mem::take(&mut group))?;
                    size = 0;
                }
                size += next.1.len();
                group.push(next);
            }
            self.write_group(area, &group)
        })
    }

    fn write_group(&self, area: &Area, group: &[(Arc<Batch>, Arc<Buf>)]) -> Result<(), Failure> {
        let mut last = Pieces::default();
        for (b, _) in group {
            (0..b.chunks.len() as u16).for_each(|c| last.insert(b, c));
        }
        let mut run: (u64, usize) = (0, 0);
        let mut out = Buf::any(RUN);
        let write = |(at, len): (u64, usize), out: &[u8]| {
            if len == 0 {
                return Ok(());
            }
            if self.interrupt.load(SeqCst) {
                return Err(Failure::Interrupted);
            }
            // If the SSD refuses this, at the next start the drive could look used by others.
            if area.break_seals().is_err() {
                let mut st = self.lock();
                self.leave(&mut st);
                if st.mode == Mode::Lost {
                    return Err(Failure::Ssd);
                }
            }
            self.hdd.write(at, &out[..len]).map_err(Failure::Hdd)?;
            area.drive.lock().unwrap().wrote(at, &out[..len]);
            Ok(())
        };
        let data: FxHashMap<*const Batch, &Arc<Buf>> = group.iter().map(|(b, d)| (Arc::as_ptr(b), d)).collect();
        let mut near: Option<(&Arc<Batch>, &Arc<Buf>)> = None;
        for (start, p) in &last.0 {
            let c = &p.batch.chunks[p.chunk as usize];
            let from = c.at as usize + (start - c.offset) as usize;
            let whole = match near {
                Some((b, d)) if Arc::ptr_eq(b, &p.batch) => d,
                _ => data[&Arc::as_ptr(&p.batch)],
            };
            near = Some((&p.batch, whole));
            if run.0 + run.1 as u64 != *start || run.1 + p.len as usize > RUN {
                write(run, &out)?;
                run = (*start, 0);
            }
            out[run.1..run.1 + p.len as usize].copy_from_slice(&whole[from..from + p.len as usize]);
            run.1 += p.len as usize;
        }
        write(run, &out)?;
        let mut st = self.lock();
        st.stuck = None;
        for (b, _) in group {
            st.pieces.remove(b);
            if b.memory.lock().unwrap().take().is_some() {
                st.in_memory -= b.size() as usize;
            }
            st.bytes -= b.size();
            if st.mode == Mode::Leaving {
                // Half of the time of the hard drive for what waits, half for what comes.
                st.limit = st.limit.saturating_sub(b.size() / 2).max(ALMOST);
            }
            let first = st.waiting.pop_front().expect("it was waiting");
            debug_assert!(Arc::ptr_eq(&first, b));
            st.moved.push_back(first);
        }
        self.changed.notify_all();
        Ok(())
    }

    /// Gives back the room of what was transferred, once the hard drive has it for good.
    fn free(&self, area: &Area) -> Result<(), Failure> {
        let Some(tail) = self.lock().moved.back().map(|b| b.end) else { return Ok(()) };
        self.hdd.flush().map_err(Failure::Hdd)?;
        area.save(Some(tail)).map_err(|_| Failure::Ssd)?;
        let mut st = self.lock();
        st.stuck = None;
        while let Some(b) = st.moved.front().filter(|b| b.start.number < tail.number) {
            // Someone may still be reading it.
            if Arc::strong_count(b) > 1 {
                drop(st);
                std::thread::sleep(Duration::from_millis(1));
                st = self.lock();
                continue;
            }
            st.moved.pop_front();
        }
        st.tail = tail;
        st.full = false;
        self.changed.notify_all();
        Ok(())
    }

}

impl Disk for Behind {
    fn len(&self) -> u64 {
        self.hdd.len()
    }

    fn sorts(&self) -> bool {
        self.used.load(SeqCst)
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if !self.used.load(SeqCst) || buf.is_empty() {
            return self.hdd.read(offset, buf);
        }
        let end = offset + buf.len() as u64;
        let (pieces, area) = {
            let mut st = self.lock();
            if st.mode == Mode::Lost {
                return Err(lost());
            }
            let pieces = st.pieces.within(offset, end);
            let known: u64 = pieces.iter().map(|(r, _)| r.end - r.start).sum();
            if known < buf.len() as u64 {
                st.reading += 1;
            }
            (pieces, st.area.clone())
        };
        let mut gaps: Vec<Range<u64>> = Vec::new();
        let mut at = offset;
        for (start, next) in pieces.iter().map(|p| (p.0.start, p.0.end)).chain([(end, end)]) {
            if start > at {
                gaps.push(at..start);
            }
            at = next;
        }
        if let (Some(first), Some(last)) = (gaps.first(), gaps.last()) {
            let mut part = |r: Range<u64>| read_pages(&*self.hdd, r.start, &mut buf[(r.start - offset) as usize..(r.end - offset) as usize]);
            // Together, unless a sector is damaged: it may be one that a write is about to repair.
            let read = part(first.start..last.end).or_else(|e| if gaps.len() > 1 || !pieces.is_empty() { gaps.iter().cloned().try_for_each(&mut part) } else { Err(e) });
            {
                let mut st = self.lock();
                st.reading -= 1;
                st.last_read = Instant::now();
            }
            read?;
        }
        let Some(area) = area.filter(|_| !pieces.is_empty()) else { return Ok(()) };
        self.read_pieces(&area, &pieces, offset, buf).map_err(|_| {
            self.lose(&mut self.lock());
            lost()
        })
    }

    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut mine: Option<Arc<Request>> = None;
        let mut st = self.lock();
        loop {
            match mine.as_ref().and_then(|r| r.done.get()) {
                Some(true) => return Ok(()),
                Some(false) => return Err(io::Error::other("the hard drive refuses the writes that were waiting")),
                None => {}
            }
            match st.mode {
                Mode::Off => {
                    // Perhaps it was left without an answer, by a log that could not go on.
                    if let Some(r) = mine {
                        st.queue.retain(|q| !Arc::ptr_eq(q, &r));
                    }
                    st.direct += 1;
                    drop(st);
                    let written = self.hdd.write(offset, data);
                    self.lock().direct -= 1;
                    self.changed.notify_all();
                    return written;
                }
                Mode::Lost => return Err(lost()),
                _ if st.stuck.is_some() && (st.full || st.broken) => return Err(io::Error::other("the hard drive refuses the writes that were waiting")),
                Mode::On | Mode::Leaving => {
                    if mine.is_none() {
                        drop(st);
                        let mut copy = Buf::any(data.len());
                        copy.copy_from_slice(data);
                        let r = Arc::new(Request { offset, data: copy, taken: Mutex::new(0), done: OnceLock::new() });
                        mine = Some(r.clone());
                        st = self.lock();
                        if matches!(st.mode, Mode::On | Mode::Leaving) {
                            st.queue.push_back(r);
                        } else {
                            mine = None;
                        }
                        continue;
                    }
                }
                Mode::Shut => {}
            }
            let area = st.area.clone().filter(|_| mine.is_some() && !st.leading && !st.broken && !st.queue.is_empty());
            st = match area {
                Some(area) => self.lead(st, &area),
                None => self.wait(st),
            };
        }
    }

    fn flush(&self) -> io::Result<()> {
        let mut st = self.lock();
        let Some(area) = st.area.clone() else {
            drop(st);
            return self.hdd.flush();
        };
        let wanted = st.head.number;
        loop {
            if st.mode == Mode::Lost {
                return Err(lost());
            }
            if st.unsafe_from >= wanted {
                return Ok(());
            }
            if st.syncing {
                st = self.wait(st);
                continue;
            }
            st.syncing = true;
            let upto = st.head.number;
            drop(st);
            let done = area.ssd.flush();
            st = self.lock();
            st.syncing = false;
            if done.is_err() {
                self.leave(&mut st);
                // What waits is durable only once the hard drive has it.
                while !matches!(st.mode, Mode::Off | Mode::Lost) && st.stuck.is_none() {
                    st = self.wait(st);
                }
                return if st.mode == Mode::Off { drop(st); self.hdd.flush() } else { Err(lost()) };
            }
            st.unsafe_from = st.unsafe_from.max(upto);
            // Whatever comes from now on comes after.
            st.epoch += 1;
            self.changed.notify_all();
        }
    }
}
