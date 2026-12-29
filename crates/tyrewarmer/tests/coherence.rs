//! The cache must be indistinguishable from the hard drive, whatever happens.
//!
//! The disks are simulated: what was not flushed when the power goes is lost sector by sector, at
//! random, as on real hardware.

use std::{
    io,
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};
use tyrewarmer::{
    cache::{Cache, Memory, Start},
    disk::{Disk, DAMAGED},
};

const MB: usize = 1 << 20;
const HDD: usize = 40 * MB;
const PART: usize = MB; // where the partition starts

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Requests left before the power goes, for all the disks of a computer.
struct Power(AtomicI64);
impl Power {
    fn use_one(&self) -> io::Result<()> {
        if self.0.fetch_sub(1, SeqCst) > 0 {
            Ok(())
        } else {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
}

struct Sim {
    inner: Mutex<Inner>,
    power: Arc<Power>,
    fail: AtomicBool,
    /// Requests received while failing: on a real drive each one can take seconds.
    refused: AtomicU32,
    /// Sector that cannot be read.
    bad: AtomicU32,
    /// Whether requests take a random time, so that they overlap in every possible way.
    slow: AtomicBool,
    /// Milliseconds that every read takes.
    pause: AtomicU32,
}
struct Inner {
    now: Vec<u8>,
    safe: Vec<u8>,
    pending: Vec<(usize, usize)>,
}

impl Sim {
    fn new(data: Vec<u8>, power: &Arc<Power>) -> Arc<Self> {
        Arc::new(Self { inner: Mutex::new(Inner { safe: data.clone(), now: data, pending: vec![] }), power: power.clone(), fail: false.into(), refused: 0.into(), bad: u32::MAX.into(), slow: false.into(), pause: 0.into() })
    }
    /// What is left after the power went.
    fn after_crash(&self, rng: &mut Rng) -> Vec<u8> {
        let i = self.inner.lock().unwrap();
        let mut left = i.safe.clone();
        for (at, len) in &i.pending {
            // Each request made it entirely, not at all, or in part.
            let chance = [0, 2, 4][rng.below(3)];
            for s in (*at..at + len).step_by(512) {
                if rng.below(4) < chance {
                    left[s..s + 512].copy_from_slice(&i.now[s..s + 512]);
                }
            }
        }
        left
    }
    fn content(&self) -> Vec<u8> {
        self.inner.lock().unwrap().now.clone()
    }
    fn delay(&self) {
        static N: AtomicU32 = AtomicU32::new(0);
        if self.slow.load(SeqCst) {
            let r = Rng(N.fetch_add(1, SeqCst).into()).below(8);
            if r < 3 {
                std::thread::sleep(Duration::from_micros(40 << r));
            }
        }
    }
}

impl Disk for Sim {
    fn len(&self) -> u64 {
        self.inner.lock().unwrap().now.len() as u64
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.power.use_one()?;
        let bad = u64::from(self.bad.load(SeqCst)) * 512;
        if self.fail.load(SeqCst) {
            self.refused.fetch_add(1, SeqCst);
            return Err(io::ErrorKind::Other.into());
        }
        if offset <= bad && bad < offset + buf.len() as u64 {
            self.refused.fetch_add(1, SeqCst);
            return Err(DAMAGED.into());
        }
        assert!(offset.is_multiple_of(512) && buf.len().is_multiple_of(512));
        std::thread::sleep(Duration::from_millis(self.pause.load(SeqCst).into()));
        self.delay();
        buf.copy_from_slice(&self.inner.lock().unwrap().now[offset as usize..][..buf.len()]);
        self.delay();
        Ok(())
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.power.use_one()?;
        if self.fail.load(SeqCst) {
            self.refused.fetch_add(1, SeqCst);
            return Err(io::ErrorKind::Other.into());
        }
        assert!(offset.is_multiple_of(512) && data.len().is_multiple_of(512));
        self.delay();
        {
            let mut i = self.inner.lock().unwrap();
            i.now[offset as usize..][..data.len()].copy_from_slice(data);
            i.pending.push((offset as usize, data.len()));
        }
        self.delay();
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        self.power.use_one()?;
        if self.fail.load(SeqCst) {
            self.refused.fetch_add(1, SeqCst);
            return Err(io::ErrorKind::Other.into());
        }
        let i = &mut *self.inner.lock().unwrap();
        for (at, len) in i.pending.drain(..) {
            i.safe[at..at + len].copy_from_slice(&i.now[at..at + len]);
        }
        Ok(())
    }
}

/// A record of the file table, with these attributes.
fn record(attributes: &[Vec<u8>]) -> [u8; 1024] {
    let mut r = [0; 1024];
    r[..4].copy_from_slice(b"FILE");
    (r[4], r[6], r[20], r[22]) = (48, 3, 56, 1);
    let mut at = 56;
    for a in attributes {
        r[at..at + a.len()].copy_from_slice(a);
        at += a.len();
    }
    r[at..at + 4].fill(0xff);
    // The end of each sector is kept in the header, to notice what was written in part.
    r[48..50].copy_from_slice(&[9, 9]);
    for (n, last) in [510, 1022].into_iter().enumerate() {
        r.copy_within(last..last + 2, 50 + n * 2);
        r[last..last + 2].copy_from_slice(&[9, 9]);
    }
    r
}

/// The part of the content of a file that begins at `piece`, in clusters. Runs are pairs of length
/// and distance from the one before.
fn content(piece: u64, size: u64, runs: &[(u8, i16)]) -> Vec<u8> {
    let mut a = vec![0; 64];
    (a[0], a[8], a[32]) = (0x80, 1, 64);
    a[16..24].copy_from_slice(&piece.to_le_bytes());
    a[48..56].copy_from_slice(&size.to_le_bytes());
    for (len, jump) in runs {
        a.extend([0x21, *len]);
        a.extend(jump.to_le_bytes());
    }
    a.push(0);
    a.resize(a.len().next_multiple_of(8), 0);
    a[4] = a.len() as u8;
    a
}

/// One of the two restart pages of the log.
fn restart(age: u64, in_use: bool) -> Vec<u8> {
    let mut p = vec![0; 4096];
    p[..4].copy_from_slice(b"RSTR");
    p[24] = 48;
    p[48..56].copy_from_slice(&age.to_le_bytes());
    p[62] = if in_use { 0 } else { 2 };
    p
}

/// A drive with one NTFS volume, as far as `Witness` can tell, that Windows is using. The file table
/// is in three pieces, and only the first is written in its own record.
fn drive(rng: &mut Rng) -> Vec<u8> {
    let mut d = vec![0u8; HDD];
    for c in d.chunks_mut(8) {
        c.copy_from_slice(&rng.next().to_le_bytes());
    }
    d[..512].fill(0);
    d[446 + 4] = 7;
    d[446 + 8..446 + 12].copy_from_slice(&((PART / 512) as u32).to_le_bytes());
    d[446 + 12..446 + 16].copy_from_slice(&(((HDD - PART) / 512) as u32).to_le_bytes());
    d[510..512].copy_from_slice(&[0x55, 0xaa]);
    let boot = &mut d[PART..PART + 512];
    boot[3..11].copy_from_slice(b"NTFS    ");
    boot[11..13].copy_from_slice(&512u16.to_le_bytes());
    boot[13] = 8;
    boot[48..56].copy_from_slice(&256u64.to_le_bytes()); // file table 1 MiB into the volume
    boot[64] = -10i8 as u8; // records of 1 KiB
    set_table(&mut d, TABLE_SIZE);
    d[LOG as usize..][..4096].copy_from_slice(&restart(1, true));
    d[LOG as usize + 4096..][..4096].copy_from_slice(&restart(2, true));
    d
}
/// Writes the records that say where the file table is.
fn set_table(d: &mut [u8], size: u64) {
    let mut list = vec![0; 24];
    (list[0], list[4], list[16], list[20]) = (0x20, 88, 64, 24);
    for (piece, record) in [(0u64, 0), (8, 15)] {
        let mut e = [0; 32];
        (e[0], e[4], e[16]) = (0x80, 32, record);
        e[8..16].copy_from_slice(&piece.to_le_bytes());
        list.extend(e);
    }
    let put = |d: &mut [u8], n: usize, r: [u8; 1024]| d[PART + MB + n * 1024..][..1024].copy_from_slice(&r);
    put(d, 0, record(&[list, content(0, size, &[(8, 256)])]));
    put(d, 2, record(&[content(0, 2 * MB as u64, &[(2, 512)])])); // the log, 2 MiB into the volume
    put(d, 15, record(&[content(8, 0, &[(4, 900), (4, -100)])]));
}
const LOG: u64 = (PART + 2 * MB) as u64;
const TABLE_SIZE: u64 = 15 * 4096;
/// The last record of the table, in its last piece, and the first after it.
const LAST_RECORD: usize = PART + 800 * 4096 + 3 * 4096 - 1024;

/// What is written on the system disk.
#[derive(Default)]
struct Note {
    failed: Arc<AtomicBool>,
    /// The system disk cannot be written.
    refuse: Arc<AtomicBool>,
}
impl Memory for Note {
    fn failed(&self) -> bool {
        self.failed.load(SeqCst)
    }
    fn set_failed(&self, failed: bool) -> io::Result<()> {
        if self.refuse.load(SeqCst) {
            return Err(io::ErrorKind::Other.into());
        }
        self.failed.store(failed, SeqCst);
        Ok(())
    }
}

struct Machine {
    hdd: Arc<Sim>,
    ssd: Arc<Sim>,
    cache: Arc<Cache>,
    start: Start,
    distrust: Arc<AtomicBool>,
    refuse: Arc<AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Machine {
    fn boot(hdd: Vec<u8>, ssd: Vec<u8>, requests: i64) -> io::Result<Self> {
        Self::boot_with(hdd, ssd, requests, Arc::default())
    }
    /// `distrust` is the note on the system disk that the SSD failed.
    fn boot_with(hdd: Vec<u8>, ssd: Vec<u8>, requests: i64, distrust: Arc<AtomicBool>) -> io::Result<Self> {
        let power = Arc::new(Power(i64::MAX.into()));
        let (hdd, ssd) = (Sim::new(hdd, &power), Sim::new(ssd, &power));
        power.0.store(requests, SeqCst);
        let refuse = Arc::<AtomicBool>::default();
        let (cache, start) = Cache::open(hdd.clone(), ssd.clone(), "S1", Box::new(Note { failed: distrust.clone(), refuse: refuse.clone() }))?;
        let workers = cache.start_workers();
        Ok(Self { hdd, ssd, cache, start, distrust, refuse, workers })
    }
    fn close(self) -> (Vec<u8>, Vec<u8>) {
        self.cache.close().unwrap();
        self.workers.into_iter().for_each(|w| w.join().unwrap());
        (self.hdd.content(), self.ssd.content())
    }
    fn crash(self, rng: &mut Rng) -> (Vec<u8>, Vec<u8>) {
        self.hdd.power.0.store(0, SeqCst);
        let left = (self.hdd.after_crash(rng), self.ssd.after_crash(rng));
        let _ = self.cache.close();
        self.workers.into_iter().for_each(|w| w.join().unwrap());
        left
    }
    /// Reads the whole drive through the cache and compares it with the drive itself.
    fn compare(&self, what: &str) {
        let mut seen = vec![0; MB];
        for start in (0..HDD).step_by(MB) {
            self.cache.read(start as u64, &mut seen).unwrap();
            let real = &self.hdd.inner.lock().unwrap().now[start..start + MB];
            if let Some(i) = (0..MB).find(|i| real[*i] != seen[*i]) {
                panic!("{what}: wrong data at {:#x}, line {}", start + i, (start + i) / 65536);
            }
        }
    }
}

/// Most requests go to a few places, so that they hit the same lines.
fn place(rng: &mut Rng) -> (u64, usize) {
    let sectors = [1, 8, 8, 16, 128, 200, 1024][rng.below(7)];
    let zone = [0, 9 * MB, 18 * MB, 30 * MB][rng.below(4)] + PART + 4 * MB;
    let at = if rng.below(4) == 0 { rng.below(HDD / 512) } else { zone / 512 + rng.below(2048) };
    let (at, len) = (at.min(HDD / 512 - sectors) * 512, sectors * 512);
    // Without a volume that can be recognised, nothing would be kept at the next start.
    let needed = [(0, 512), (PART, 512), (PART + MB, 16 << 10), (LOG as usize, 8192)];
    if needed.iter().any(|(from, n)| at < from + n && *from < at + len) {
        return place(rng);
    }
    (at as u64, len)
}

fn sometimes_log(rng: &mut Rng, cache: &Cache, model: Option<&mut Vec<u8>>) {
    let data = restart(rng.next(), true);
    let at = LOG + 4096 * rng.below(2) as u64;
    if cache.write(at, &data).is_ok() {
        if let Some(m) = model {
            m[at as usize..][..4096].copy_from_slice(&data);
        }
    }
}

fn seeds() -> std::ops::Range<u64> {
    let n = std::env::var("SEEDS").map_or(4, |s| s.parse().unwrap());
    let from = std::env::var("FROM").map_or(0, |s| s.parse().unwrap());
    from..from + n
}

#[test]
fn random_use_with_power_failures() {
    let (mut kept, mut lines_kept) = (0, 0);
    for seed in seeds() {
        let mut rng = Rng(seed);
        let (mut hdd, mut ssd) = (drive(&mut rng), vec![0u8; 8 * MB]);
        for life in 0..6 {
            let requests = if rng.below(4) == 0 { i64::MAX } else { 20 + rng.below(3000) as i64 };
            let mut model = hdd.clone();
            let m = match Machine::boot(hdd.clone(), ssd.clone(), requests) {
                Ok(m) => m,
                Err(_) => {
                    // The power went during the start. Nothing is known about the SSD: take it as
                    // it would be if everything had been written, and go on.
                    let power = Arc::new(Power(requests.into()));
                    let (h, s) = (Sim::new(hdd.clone(), &power), Sim::new(ssd.clone(), &power));
                    let _ = Cache::open(h, s.clone(), "S1", Box::<Note>::default());
                    ssd = s.after_crash(&mut rng);
                    continue;
                }
            };
            if let Start::Kept { lines, .. } = m.start {
                kept += 1;
                lines_kept += lines;
            }
            for op in 0..1500 {
                let (at, len) = place(&mut rng);
                match rng.below(20) {
                    0..=10 => {
                        let mut b = vec![0; len];
                        if m.cache.read(at, &mut b).is_ok() {
                            assert!(b == model[at as usize..][..len], "seed {seed} life {life} op {op}: read {at:#x}+{len:#x}");
                        }
                    }
                    11..=16 => {
                        let data: Vec<u8> = rng.next().to_le_bytes().repeat(len / 8);
                        if m.cache.write(at, &data).is_ok() {
                            model[at as usize..][..len].copy_from_slice(&data);
                        }
                    }
                    17 => sometimes_log(&mut rng, &m.cache, Some(&mut model)),
                    18 => drop(m.cache.maintain(Duration::ZERO)),
                    _ => drop(m.cache.flush()),
                }
                if m.hdd.power.0.load(SeqCst) <= 0 {
                    break;
                }
            }
            (hdd, ssd) = if requests == i64::MAX && rng.below(2) == 0 {
                m.compare(&format!("seed {seed} life {life}"));
                m.close()
            } else {
                m.crash(&mut rng)
            };
            let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
            m.compare(&format!("seed {seed} life {life}, after restart ({:?})", m.start));
            assert!(!m.cache.stats().broken);
            // Continue from the state before the comparison, which is the harder one.
            drop(m.close());
        }
    }
    println!("copies kept in {kept} starts, {lines_kept} lines");
    assert!(kept > 0 && lines_kept > 0, "the test never exercised a warm start");
}

#[test]
fn concurrent_use_with_power_failures() {
    // Each sector holds a version. A read must never see an older one than the last write that
    // was complete when the read began.
    for seed in seeds() {
        let mut rng = Rng(seed ^ 0xc0c0);
        const SPAN: usize = 2048; // sectors, 1 MiB
        let base = (PART + 15 * MB) as u64;
        let mut hdd = drive(&mut rng);
        hdd[base as usize..][..SPAN * 512].fill(0);
        let mut ssd = vec![0u8; 8 * MB];
        for life in 0..4 {
            let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
            let first = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
            let start: Vec<u32> = m.hdd.content()[base as usize..][..SPAN * 512].chunks(512).map(first).collect();
            let done: Vec<AtomicU32> = start.iter().map(|v| AtomicU32::new(*v)).collect();
            let next = AtomicU32::new(start.iter().max().unwrap() + 1);
            m.hdd.slow.store(true, SeqCst);
            let locks: Vec<Mutex<()>> = (0..SPAN / 8).map(|_| Mutex::new(())).collect();
            let limit = 200 + rng.below(3000) as i64;
            m.hdd.power.0.store(if life % 2 == 0 { limit } else { i64::MAX }, SeqCst);
            std::thread::scope(|scope| {
                for t in 0..6u64 {
                    let (m, done, next, locks) = (&m, &done, &next, &locks);
                    let mut rng = Rng(seed * 100 + life * 10 + t);
                    scope.spawn(move || {
                        for _ in 0..400 {
                            let count = [1, 8, 8, 40, 128, 256][rng.below(6)];
                            let at = rng.below(SPAN - count);
                            if t < 3 {
                                // Writers of the same sectors take turns, as in a file system; of
                                // the same line they do not.
                                let _turn: Vec<_> = (at / 8..=(at + count - 1) / 8).map(|l| locks[l].lock().unwrap()).collect();
                                let version = next.fetch_add(1, SeqCst);
                                let data = version.to_le_bytes().repeat(count * 128);
                                if m.cache.write(base + at as u64 * 512, &data).is_ok() {
                                    done[at..at + count].iter().for_each(|d| d.store(version, SeqCst));
                                }
                            } else if rng.below(40) == 0 {
                                let _ = m.cache.maintain(Duration::ZERO);
                            } else {
                                let before: Vec<u32> = done[at..at + count].iter().map(|d| d.load(SeqCst)).collect();
                                let mut b = vec![0; count * 512];
                                if m.cache.read(base + at as u64 * 512, &mut b).is_ok() {
                                    for (i, s) in b.chunks(512).enumerate() {
                                        assert!(first(s) >= before[i], "seed {seed}: sector {} is version {} but {} was written", at + i, first(s), before[i]);
                                        assert!(s.chunks(4).all(|w| w == &s[..4]), "seed {seed}: torn sector");
                                    }
                                }
                            }
                        }
                    });
                }
            });
            (hdd, ssd) = if life % 2 == 0 {
                m.crash(&mut rng)
            } else {
                m.cache.settle();
                m.compare(&format!("seed {seed} life {life}"));
                m.close()
            };
            let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
            m.compare(&format!("seed {seed} life {life}, after restart"));
            (hdd, ssd) = m.close();
        }
    }
}

fn warm(rng: &mut Rng) -> (Vec<u8>, Vec<u8>) {
    let m = Machine::boot(drive(rng), vec![0; 48 * MB], i64::MAX).unwrap();
    assert_eq!(m.start, Start::New);
    m.compare("cold");
    m.cache.settle();
    let before = m.cache.stats();
    m.compare("warm");
    let after = m.cache.stats();
    assert_eq!(after.hdd_read, before.hdd_read, "the second read must not touch the drive");
    m.close()
}

#[test]
fn a_clean_restart_keeps_the_copies_and_verifies_them() {
    let (hdd, mut ssd) = warm(&mut Rng(1));
    let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
    let Start::Kept { lines, clean: true } = m.start else { panic!("{:?}", m.start) };
    assert_eq!(lines, (HDD - PART) / 65536);
    m.compare("warm start");
    assert!(m.cache.stats().hdd_read <= PART as u64);
    drop(m.close());
    // Damage on the SSD is found and repaired from the drive.
    let mut rng = Rng(2);
    for _ in 0..200 {
        let at = 2 * MB + rng.below(38 * MB);
        ssd[at] ^= 1;
    }
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.compare("damaged SSD");
    assert!(m.cache.stats().damaged > 100);
}

#[test]
fn a_drive_used_elsewhere_empties_the_cache() {
    let (hdd, ssd) = warm(&mut Rng(3));
    // Another system mounts the volume: the log or the volume record change, and also some data.
    for at in [LOG as usize + 48, LOG as usize + 4096, PART + MB + 3 * 1024 + 48, PART + 100, 440] {
        let mut hdd = hdd.clone();
        hdd[at] ^= 0x10;
        hdd[20 * MB..21 * MB].fill(0xee);
        let m = Machine::boot(hdd, ssd.clone(), i64::MAX).unwrap();
        assert_eq!(m.start, Start::Changed, "{at:#x}");
        m.compare("changed drive");
        // And once emptied it works again as usual.
        let (hdd, ssd) = m.close();
        let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
        assert!(matches!(m.start, Start::Kept { clean: true, .. }));
        m.compare("changed drive, next start");
        drop(m.close());
    }
    // A different drive of the same size.
    let power = Arc::new(Power(i64::MAX.into()));
    let (_, start) = Cache::open(Sim::new(hdd, &power), Sim::new(ssd, &power), "S2", Box::<Note>::default()).unwrap();
    assert_eq!(start, Start::New);
}

/// What BitLocker does, as far as `Witness` can tell: every sector changes in a way that depends only
/// on where it is, and the first one says that the volume is encrypted.
fn scramble(volume: &mut [u8]) {
    for (n, sector) in volume.chunks_mut(512).enumerate() {
        let mut rng = Rng(n as u64);
        sector.chunks_mut(8).for_each(|c| c.iter_mut().zip(rng.next().to_le_bytes()).for_each(|(b, k)| *b ^= k));
    }
}

/// A volume of the drive that is served: before it is read, Windows can write to it what it had in
/// memory.
struct Mounted(Arc<Cache>, Arc<Sim>);
impl Disk for Mounted {
    fn len(&self) -> u64 {
        self.1.len()
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.write((HDD - MB) as u64, &[0; 512])?;
        self.1.read(offset, buf)
    }
    fn write(&self, _: u64, _: &[u8]) -> io::Result<()> {
        unreachable!()
    }
    fn flush(&self) -> io::Result<()> {
        unreachable!()
    }
}

#[test]
fn learning_from_a_volume_does_not_stop_its_writes() {
    let hdd = drive(&mut Rng(12));
    let m = Machine::boot(hdd.clone(), vec![0; 48 * MB], i64::MAX).unwrap();
    let volume = Mounted(m.cache.clone(), Sim::new(hdd[PART..].to_vec(), &Arc::new(Power(i64::MAX.into()))));
    let (tell, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || tell.send(volume.0.learn(PART as u64, &volume)));
    done.recv_timeout(Duration::from_secs(5)).expect("stuck").unwrap();
    drop(m.close());
}

#[test]
fn an_encrypted_volume_is_kept_once_it_was_unlocked() {
    let plain = drive(&mut Rng(11));
    let mut hdd = plain.clone();
    scramble(&mut hdd[PART..]);
    hdd[PART..PART + 512].fill(0);
    hdd[PART + 3..PART + 11].copy_from_slice(b"-FVE-FS-");
    let unlocked = Sim::new(plain[PART..].to_vec(), &Arc::new(Power(i64::MAX.into())));
    let all = (HDD - PART) / 65536;
    let use_it = |hdd: Vec<u8>, ssd: Vec<u8>| {
        let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
        m.compare("encrypted");
        m.cache.settle();
        m
    };

    // Never unlocked: nothing tells whether it was used elsewhere.
    let (hdd, ssd) = use_it(hdd, vec![0; 48 * MB]).close();
    let m = use_it(hdd, ssd);
    assert!(matches!(m.start, Start::Kept { lines: 0, .. }), "{:?}", m.start);
    assert_eq!(m.cache.locked(), [(PART as u64, HDD as u64)]);
    m.cache.learn(PART as u64, &*unlocked).unwrap();
    assert_eq!(m.cache.locked(), []);

    // Then it is, even at the next start, before it is unlocked again.
    let (hdd, ssd) = m.close();
    let (hdd, ssd) = use_it(hdd, ssd).close();
    let m = use_it(hdd.clone(), ssd);
    assert!(matches!(m.start, Start::Kept { lines, clean: true } if lines == all), "{:?}", m.start);
    assert_eq!(m.cache.locked(), []);

    // Used elsewhere, where the log is written too, or only the record of the file.
    let (hdd, ssd) = m.close();
    for trace in [LOG as usize + 100, LAST_RECORD + 500] {
        let mut hdd = hdd.clone();
        hdd[trace] ^= 1;
        hdd[20 * MB] ^= 1;
        let m = use_it(hdd, ssd.clone());
        assert_eq!(m.start, Start::Changed);
        drop(m.close());
    }

    // Nothing tells whether Windows had let go of it before a power failure.
    let m = use_it(hdd, ssd);
    m.cache.write(LOG, &[7; 4096]).unwrap();
    let (hdd, ssd) = m.crash(&mut Rng(3));
    let m = use_it(hdd, ssd);
    assert!(matches!(m.start, Start::Kept { lines: 0, .. }), "{:?}", m.start);
    assert_eq!(m.cache.locked(), [(PART as u64, HDD as u64)]);
    drop(m.close());
}

#[test]
fn the_file_table_of_an_encrypted_volume_is_looked_for_again_when_it_grows() {
    let mut plain = drive(&mut Rng(15));
    let all = (HDD - PART) / 65536;
    // As if it were encrypted by turning over every bit.
    let encrypt = |plain: &[u8]| {
        let mut hdd = plain.to_vec();
        scramble(&mut hdd[PART..]);
        hdd[PART..PART + 512].fill(0);
        hdd[PART + 3..PART + 11].copy_from_slice(b"-FVE-FS-");
        hdd
    };
    let unlocked = |plain: &[u8]| Sim::new(plain[PART..].to_vec(), &Arc::new(Power(i64::MAX.into())));
    let table = PART + MB;
    for again in [true, false] {
        let m = Machine::boot(encrypt(&plain), vec![0; 48 * MB], i64::MAX).unwrap();
        m.cache.learn(PART as u64, &*unlocked(&plain)).unwrap();
        assert!(m.cache.unlearned().is_empty());
        let size = TABLE_SIZE + if again { 4096 } else { 0 };
        set_table(&mut plain, size);
        m.cache.write(table as u64, &encrypt(&plain)[table..table + 4096]).unwrap();
        assert_eq!(m.cache.unlearned(), [PART as u64]);
        if again {
            m.cache.learn(PART as u64, &*unlocked(&plain)).unwrap();
            assert!(m.cache.unlearned().is_empty());
        }
        m.compare("encrypted");
        let (mut hdd, ssd) = m.close();
        let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
        let expected = if again { all } else { 0 };
        assert!(matches!(m.start, Start::Kept { lines, .. } if lines == expected), "{again} {:?}", m.start);
        drop(m.close());
        // In the part that was added.
        hdd[LAST_RECORD + 4096] ^= 1;
        let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
        assert!(!matches!(m.start, Start::Kept { lines: 1.., .. }), "{again} {:?}", m.start);
        drop(m.close());
    }
}

/// Like ntfs-3g on Linux, which leaves no other trace.
#[test]
fn a_file_changed_elsewhere_is_noticed_by_its_record() {
    let (hdd, ssd) = warm(&mut Rng(16));
    let table = PART + MB;
    for record in [table + 20 * 1024, PART + 900 * 4096, PART + 800 * 4096, LAST_RECORD] {
        let mut hdd = hdd.clone();
        hdd[record + 300] ^= 1;
        hdd[25 * MB] ^= 1;
        let m = Machine::boot(hdd, ssd.clone(), i64::MAX).unwrap();
        assert_eq!(m.start, Start::Changed, "record at {record:#x}");
        m.compare("used elsewhere");
        drop(m.close());
    }
    // Written by us, it is as it should be.
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.cache.write(LAST_RECORD as u64, &[5; 1024]).unwrap();
    let (hdd, ssd) = m.close();
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    assert!(matches!(m.start, Start::Kept { lines, clean: true } if lines > 600), "{:?}", m.start);
    drop(m.close());
}

/// The drivers that leave no trace write only to a volume whose log says that nobody uses it.
#[test]
fn after_a_power_failure_only_a_volume_in_use_is_trusted() {
    let mut rng = Rng(17);
    let (hdd, ssd) = warm(&mut rng);
    for (pages, trusted) in [([(5, true), (4, false)], true), ([(4, true), (5, false)], false), ([(5, false), (5, true)], false), ([(6, false), (7, false)], false)] {
        let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
        for (n, (age, in_use)) in pages.into_iter().enumerate() {
            m.cache.write(LOG + n as u64 * 4096, &restart(age, in_use)).unwrap();
        }
        m.hdd.flush().unwrap();
        let (hdd, ssd) = m.crash(&mut rng);
        let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
        let Start::Kept { lines, clean: false } = m.start else { panic!("{:?}", m.start) };
        assert_eq!(lines > 500, trusted, "{pages:?}: {lines}");
        m.compare("after the power failure");
        drop(m.close());
    }
}

#[test]
fn a_power_failure_does_not_empty_the_cache() {
    let mut rng = Rng(6);
    let (hdd, ssd) = warm(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    for _ in 0..40 {
        sometimes_log(&mut rng, &m.cache, None);
    }
    m.cache.write(25 * MB as u64, &vec![1; 65536]).unwrap();
    m.hdd.flush().unwrap(); // whole sectors: what is torn is rightly not recognised
    let (hdd, ssd) = m.crash(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    let Start::Kept { lines, clean: false } = m.start else { panic!("{:?}", m.start) };
    assert!(lines > 500, "only the regions being written are dropped: {lines}");
    m.compare("after the power failure");
    drop(m.close());
}

#[test]
fn a_mark_is_removed_only_after_everything_it_protects_is_durable() {
    let mut rng = Rng(8);
    let (hdd, ssd) = warm(&mut rng);
    for round in 0..15 {
        let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
        for line in 0..4 {
            m.cache.write(25 * MB as u64 + line * 65536, &vec![round as u8 + 1; 65536]).unwrap();
        }
        m.cache.settle();
        m.cache.maintain(Duration::ZERO).unwrap();
        let (hdd, ssd) = m.crash(&mut rng);
        let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
        m.compare(&format!("round {round} {:?}", m.start));
        drop(m.close());
    }
}

#[test]
fn a_power_failure_while_emptying_does_not_revive_old_copies() {
    let mut rng = Rng(7);
    let (mut hdd, ssd) = warm(&mut rng);
    hdd[LOG as usize + 48] ^= 0x10;
    hdd[20 * MB..21 * MB].fill(0xee);
    for requests in 0..60 {
        let power = Arc::new(Power(requests.into()));
        let (h, s) = (Sim::new(hdd.clone(), &power), Sim::new(ssd.clone(), &power));
        let opened = Cache::open(h, s.clone(), "S1", Box::<Note>::default()).is_ok();
        for _ in 0..10 {
            let calm = Arc::new(Power(i64::MAX.into()));
            let (_, start) = Cache::open(Sim::new(hdd.clone(), &calm), Sim::new(s.after_crash(&mut rng), &calm), "S1", Box::<Note>::default()).unwrap();
            assert!(!matches!(start, Start::Kept { lines: 1.., .. }), "power lost after {requests} requests: {start:?}");
        }
        if opened {
            return;
        }
    }
    panic!("never opened");
}

#[test]
fn a_failing_ssd_is_put_aside() {
    let mut rng = Rng(4);
    let (hdd, ssd) = warm(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.ssd.fail.store(true, SeqCst);
    m.compare("failed SSD");
    assert!(m.cache.stats().broken);
    let data = vec![0x77; 8192];
    m.cache.write(25 * MB as u64, &data).unwrap();
    m.compare("failed SSD, after a write");
    // The SSD comes back at the next start, with copies that are now old.
    m.ssd.fail.store(false, SeqCst);
    let (hdd, ssd) = m.close();
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.compare("SSD back");
    drop(m.close());
}

#[test]
fn a_bad_sector_does_not_spread() {
    let mut rng = Rng(5);
    let m = Machine::boot(drive(&mut rng), vec![0; 8 * MB], i64::MAX).unwrap();
    let bad = (30 * MB / 512 + 20) as u32;
    m.hdd.bad.store(bad, SeqCst);
    let mut b = vec![0; 4096];
    let line = 30 * MB as u64;
    let e = m.cache.read(line + 8192, &mut b).expect_err("sectors 16 to 23");
    assert_eq!(e.kind(), DAMAGED, "Windows has to know that it is only that sector");
    for at in [0, 4096, 12288, 65536 - 4096] {
        m.cache.read(line + at, &mut b).unwrap();
        assert!(b == m.hdd.content()[(line + at) as usize..][..4096]);
    }
    drop(m.close());
}

#[test]
fn a_check_finds_copies_that_differ() {
    let mut rng = Rng(10);
    let (hdd, ssd) = warm(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    let (compared, different) = m.cache.check().unwrap();
    assert_eq!((compared, different), ((HDD - PART) / 65536, 0));
    // Behind its back.
    m.hdd.inner.lock().unwrap().now[25 * MB] ^= 1;
    assert_eq!(m.cache.check().unwrap(), (compared, 1));
    assert_eq!(m.cache.check().unwrap(), (compared - 1, 0));
    // Together with writes there must be no false alarm.
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut rng = Rng(11);
            while !over.load(SeqCst) {
                let data = rng.next().to_le_bytes().repeat(1024);
                m.cache.write((10 * MB + rng.below(1000) * 8192) as u64, &data).unwrap();
            }
        });
        for _ in 0..10 {
            assert_eq!(m.cache.check().unwrap().1, 0);
        }
        over.store(true, SeqCst);
    });
    drop(m.close());
}

#[test]
fn a_long_copy_does_not_starve_the_others() {
    let mut rng = Rng(9);
    let m = Machine::boot(drive(&mut rng), vec![0; 8 * MB], i64::MAX).unwrap();
    m.hdd.pause.store(40, SeqCst);
    let (over, next) = (AtomicBool::new(false), AtomicU32::new(0));
    let mut waits = std::thread::scope(|scope| {
        // Always onwards, from the middle to the end and again, which takes 0.8 seconds. There is
        // always someone waiting, too far from the one before to be read together, and never twice
        // the same place.
        for _ in 0..8 {
            scope.spawn(|| {
                while !over.load(SeqCst) {
                    let n = next.fetch_add(1, SeqCst) as usize;
                    let at = (20 + n % 20) * MB + (n / 20 % 16) * 65536;
                    m.cache.read(at as u64, &mut [0; 512]).unwrap();
                }
            });
        }
        // The others are behind: without a limit they would wait until it starts again.
        let wait = |i: usize| {
            let begin = std::time::Instant::now();
            m.cache.read(((2 + i) * MB) as u64, &mut [0; 512]).unwrap();
            begin.elapsed()
        };
        std::thread::sleep(Duration::from_millis(100));
        let waits: Vec<Duration> = (0..11).map(wait).collect();
        over.store(true, SeqCst);
        waits
    });
    drop(m.close());
    waits.sort();
    assert!(waits[5] < Duration::from_millis(500), "waited {waits:?}");
}

#[test]
fn reading_ahead_does_not_stop_when_it_is_early() {
    let mut rng = Rng(10);
    let m = Machine::boot(drive(&mut rng), vec![0; 32 * MB], i64::MAX).unwrap();
    let mut late = Vec::new();
    for at in (20 * MB..32 * MB).step_by(128 << 10) {
        let before = m.cache.stats().hdd_read;
        m.cache.read(at as u64, &mut [0; 128 << 10]).unwrap();
        if m.cache.stats().hdd_read > before {
            late.push(at / 1024 - 20 * 1024);
        }
        // Slower than the drive: what was read ahead is always on the SSD already.
        m.cache.settle();
    }
    drop(m.close());
    assert!(late.iter().all(|at| *at < 1024), "waited for the drive at {late:?} KiB");
}

#[test]
fn reading_ahead_stops_where_the_file_ends() {
    const K64: usize = 64 << 10;
    let mut d = drive(&mut Rng(11));
    // One of 512 KiB, one of 2 MiB in three pieces, and one that was deleted. In clusters of 4 KiB.
    let mut deleted = record(&[content(0, 512 << 10, &[(128, 6400)])]);
    deleted[22] = 0;
    let files = [record(&[content(0, 512 << 10, &[(128, 5120)])]), record(&[content(0, 2 * MB as u64, &[(240, 5632), (240, 240), (32, 240)])]), deleted];
    for (n, r) in files.iter().enumerate() {
        d[PART + MB + (20 + n) * 1024..][..1024].copy_from_slice(r);
    }
    let m = Machine::boot(d, vec![0; 32 * MB], i64::MAX).unwrap();
    while !m.workers.last().unwrap().is_finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(m.cache.stats().hdd_read, 0, "what we read for ourselves is not counted");
    let from_drive = |at: usize| {
        let before = m.cache.stats().hdd_read;
        m.cache.read(at as u64, &mut [0; K64]).unwrap();
        m.cache.settle();
        m.cache.stats().hdd_read > before
    };
    // The beginning of a small file brings the rest, and nothing more.
    let small = PART + 20 * MB;
    assert!(from_drive(small));
    assert!((1..8).all(|n| !from_drive(small + n * K64)));
    assert!(from_drive(small + 8 * K64));
    // Of the first piece of the large one, up to its end.
    let large = PART + 22 * MB;
    assert!((0..15).filter(|n| from_drive(large + n * K64)).count() <= 1);
    assert!(from_drive(large + 960 * 1024));
    // Of the deleted one, only what is read.
    let gone = PART + 25 * MB;
    assert!(from_drive(gone) && from_drive(gone + K64));
    drop(m.close());
}

#[test]
fn a_ssd_that_comes_back_after_a_power_failure_is_not_trusted() {
    let mut rng = Rng(12);
    let (hdd, ssd) = warm(&mut rng);
    for round in 0..6 {
        let m = Machine::boot(hdd.clone(), ssd.clone(), i64::MAX).unwrap();
        m.ssd.fail.store(true, SeqCst);
        for i in 0..20 {
            m.cache.write((22 * MB + i * 65536) as u64, &[round as u8 + 1; 65536]).unwrap();
        }
        m.hdd.flush().unwrap();
        let distrust = m.distrust.clone();
        let (hdd, ssd) = m.crash(&mut rng);
        let m = Machine::boot_with(hdd, ssd, i64::MAX, distrust).unwrap();
        m.compare("SSD back after a power failure");
        drop(m.close());
    }
}

#[test]
fn a_dead_ssd_is_left_alone() {
    let mut rng = Rng(13);
    let (hdd, ssd) = warm(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.ssd.fail.store(true, SeqCst);
    m.cache.write(22 * MB as u64, &[1; 65536]).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let before = m.ssd.refused.load(SeqCst);
    for i in 0..50 {
        m.cache.write((22 * MB + i * 65536) as u64, &[2; 65536]).unwrap();
    }
    m.compare("dead SSD");
    assert_eq!(m.ssd.refused.load(SeqCst), before);
    drop(m.close());
}

#[test]
fn a_write_fails_if_old_copies_could_come_back() {
    let mut rng = Rng(14);
    let (hdd, ssd) = warm(&mut rng);
    let m = Machine::boot(hdd, ssd, i64::MAX).unwrap();
    m.ssd.fail.store(true, SeqCst);
    m.refuse.store(true, SeqCst);
    assert!(m.cache.write(22 * MB as u64, &[1; 65536]).is_err());
    assert!(m.cache.write(23 * MB as u64, &[1; 65536]).is_err());
    m.refuse.store(false, SeqCst);
    for i in 0..20 {
        m.cache.write((22 * MB + i * 65536) as u64, &[2; 65536]).unwrap();
    }
    m.hdd.flush().unwrap();
    let distrust = m.distrust.clone();
    let (hdd, ssd) = m.crash(&mut rng);
    let m = Machine::boot_with(hdd, ssd, i64::MAX, distrust).unwrap();
    m.compare("failure noted late");
    drop(m.close());
}
