//! Hours of random use on real disks, with everything that is read compared with what was written:
//! `soak <image of a drive> <file of the cache> <notes> <seconds> [threads]`.
//!
//! It can be killed at any time and started again: the notes say what every block should contain,
//! and survive the program. The image needs one NTFS partition, that will be ruined except for its
//! first GiB and its log. See `scripts/soak.sh`.

use std::{
    fs::{File, OpenOptions},
    io,
    os::unix::fs::{FileExt, OpenOptionsExt},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};
use tyrewarmer::{
    buf::Buf,
    cache::{Cache, Memory},
    disk::Disk,
    ntfs::Volume,
};

const BLOCK: u64 = 4096;
const SKIP: u64 = 1 << 30;
/// Left alone where the log is: it is never larger than half of this.
const LOG: u64 = 128 << 20;
/// What is locked together, so that the order of the writes is known.
const ZONE: u64 = 1 << 20;
const DIRECT: i32 = 0x4000;

struct Raw(File, u64);
impl Raw {
    fn open(path: &str) -> Arc<Self> {
        let f = OpenOptions::new().read(true).write(true).custom_flags(DIRECT).open(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let len = f.metadata().unwrap().len();
        Arc::new(Self(f, len))
    }
}
impl Disk for Raw {
    fn len(&self) -> u64 {
        self.1
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(buf, offset)
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write_all_at(data, offset)
    }
    fn flush(&self) -> io::Result<()> {
        self.0.sync_data()
    }
}

struct Never;
impl Memory for Never {
    fn failed(&self) -> bool {
        false
    }
    fn set_failed(&self, _: bool) -> io::Result<()> {
        panic!("the file of the cache cannot be read or written")
    }
}

/// How many times each block was written: before starting, and after the end.
struct Notes {
    file: File,
    started: Vec<AtomicU32>,
    done: Vec<AtomicU32>,
}
impl Notes {
    fn open(path: &str, blocks: usize) -> Self {
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path).unwrap();
        file.set_len(blocks as u64 * 8).unwrap();
        let mut b = vec![0; blocks * 8];
        file.read_exact_at(&mut b, 0).unwrap();
        let half = |b: &[u8]| b.as_chunks::<4>().0.iter().map(|n| u32::from_le_bytes(*n).into()).collect();
        let (started, done) = b.split_at(blocks * 4);
        Self { file, started: half(started), done: half(done) }
    }
    fn set(&self, done: bool, first: usize, versions: &[u32]) {
        let (all, base) = if done { (&self.done, self.done.len() * 4) } else { (&self.started, 0) };
        versions.iter().zip(&all[first..]).for_each(|(v, n)| n.store(*v, SeqCst));
        let bytes: Vec<u8> = versions.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.file.write_all_at(&bytes, (base + first * 4) as u64).unwrap();
    }
}

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Its number and version are readable, to tell what is there instead of the right content.
fn fill(block: u64, version: u32, out: &mut [u8]) {
    let mut s = block << 32 | u64::from(version);
    for w in out.as_chunks_mut::<8>().0 {
        *w = next(&mut s).to_le_bytes();
    }
    out[..8].copy_from_slice(&block.to_le_bytes());
    out[8..12].copy_from_slice(&version.to_le_bytes());
}

struct Test {
    cache: Arc<Cache>,
    notes: Notes,
    zones: Vec<RwLock<()>>,
    blocks: u64,
    /// The first block after the log.
    log: u64,
    bad: AtomicU64,
    reads: AtomicU64,
    writes: AtomicU64,
    slowest: AtomicU64,
}

impl Test {
    fn place(&self, block: u64) -> u64 {
        SKIP + block * BLOCK + if block < self.log { 0 } else { LOG }
    }

    fn read(&self, first: u64, n: u64) {
        let mut b = Buf::new((n * BLOCK) as usize);
        let mut want = vec![0; BLOCK as usize];
        let _held: Vec<_> = (first * BLOCK / ZONE..=((first + n) * BLOCK - 1) / ZONE).map(|z| self.zones[z as usize].read().unwrap()).collect();
        let begin = Instant::now();
        if let Err(e) = self.cache.read(self.place(first), &mut b) {
            return self.problem(format!("block {first}+{n}: {e}"));
        }
        self.slowest.fetch_max(begin.elapsed().as_millis() as u64, SeqCst);
        self.reads.fetch_add(n * BLOCK, SeqCst);
        for (i, got) in b.chunks(BLOCK as usize).enumerate() {
            let at = first as usize + i;
            let (done, started) = (self.notes.done[at].load(SeqCst), self.notes.started[at].load(SeqCst));
            // Never written: zeros. Written while the program was killed: any of the two.
            let good = (done..=started).find(|v| {
                if *v == 0 { want.fill(0) } else { fill(at as u64, *v, &mut want) }
                got == want
            });
            match good {
                Some(v) if done != started => {
                    self.notes.set(false, at, &[v]);
                    self.notes.set(true, at, &[v]);
                }
                Some(_) => {}
                None => self.problem(format!("block {at}: expected version {done}..={started}, found block {} version {}", u64::from_le_bytes(got[..8].try_into().unwrap()), u32::from_le_bytes(got[8..12].try_into().unwrap()))),
            }
        }
    }

    fn write(&self, first: u64, n: u64) {
        let mut b = Buf::new((n * BLOCK) as usize);
        let _held: Vec<_> = (first * BLOCK / ZONE..=((first + n) * BLOCK - 1) / ZONE).map(|z| self.zones[z as usize].write().unwrap()).collect();
        let versions: Vec<u32> = (first..first + n).map(|i| self.notes.started[i as usize].load(SeqCst) + 1).collect();
        for (i, out) in b.chunks_mut(BLOCK as usize).enumerate() {
            fill(first + i as u64, versions[i], out);
        }
        self.notes.set(false, first as usize, &versions);
        let begin = Instant::now();
        if let Err(e) = self.cache.write(self.place(first), &b) {
            return self.problem(format!("writing block {first}+{n}: {e}"));
        }
        self.slowest.fetch_max(begin.elapsed().as_millis() as u64, SeqCst);
        self.writes.fetch_add(n * BLOCK, SeqCst);
        self.notes.set(true, first as usize, &versions);
    }

    fn problem(&self, what: String) {
        if self.bad.fetch_add(1, SeqCst) < 10 {
            println!("WRONG: {what}");
        }
    }

    fn work(&self, mut rng: u64, over: &AtomicBool) {
        let mut below = |n: u64| next(&mut rng) % n;
        while !over.load(SeqCst) {
            // Most of the time in a few places, that move slowly.
            let places = self.blocks / 25600; // 100 MiB each
            let hot = |r: u64| (r * r / 1000 * places / 1000) * 25600;
            let at = if below(10) == 0 { below(self.blocks) } else { hot(below(1000)) + below(25600) };
            let len = [1, 1, 4, 16, 32, 64, 256][below(7) as usize];
            // Never across the log.
            let across = |at: u64, len: u64| at < self.log && at + len > self.log;
            let at = if across(at, len) { self.log } else { at.min(self.blocks - len) };
            match below(100) {
                0 => (0..40).map(|i| at + i * 256).take_while(|i| i + 256 <= self.blocks && !across(*i, 256)).for_each(|i| self.read(i, 256)),
                1..=69 => self.read(at, len),
                98 => drop(self.cache.flush()),
                99 => std::thread::sleep(Duration::from_millis(below(200))),
                _ => self.write(at, len),
            }
        }
    }
}

/// What Windows writes in the log when it starts and when it stops using a volume.
fn mark_log(cache: &Cache, log: &[(u64, usize)], in_use: bool) {
    let age = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    for (at, len) in log {
        let mut p = Buf::new(*len);
        p[..4].copy_from_slice(b"RSTR");
        p[24] = 48;
        p[48..56].copy_from_slice(&age.to_le_bytes());
        p[62] = if in_use { 0 } else { 2 };
        cache.write(*at, &p).unwrap();
    }
    cache.flush().unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (seconds, threads) = (args[4].parse().unwrap(), args.get(5).map_or(8, |t| t.parse().unwrap()));
    let hdd = Raw::open(&args[1]);
    let mut table = Buf::new(4096);
    hdd.read(0, &mut table).unwrap();
    let sector = |at: usize| u64::from(u32::from_le_bytes(table[at..at + 4].try_into().unwrap())) * 512;
    let (start, end) = (sector(454), sector(454) + sector(458));
    let log = Volume::open(&*hdd, start, end).and_then(|v| v.places()).expect("no NTFS partition")[3..].to_vec();
    // At the end there is a copy of the boot sector.
    let blocks = (end - SKIP - LOG) / BLOCK - 1;

    let begin = Instant::now();
    let (cache, opened) = Cache::open(hdd, Raw::open(&args[2]), "soak", Box::new(Never)).unwrap();
    println!("{opened:?} after {} ms", begin.elapsed().as_millis());
    let workers = cache.start_workers();
    mark_log(&cache, &log, true);
    let test = Test { zones: (0..=blocks * BLOCK / ZONE).map(|_| RwLock::new(())).collect(), notes: Notes::open(&args[3], blocks as usize), cache, blocks, log: (log[0].0 / ZONE * ZONE - SKIP) / BLOCK, bad: 0.into(), reads: 0.into(), writes: 0.into(), slowest: 0.into() };
    let over = AtomicBool::new(false);
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    std::thread::scope(|scope| {
        for t in 0..threads {
            let (test, over) = (&test, &over);
            scope.spawn(move || test.work(seed ^ (t << 56), over));
        }
        let begin = Instant::now();
        while begin.elapsed() < Duration::from_secs(seconds) && test.bad.load(SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(200));
        }
        over.store(true, SeqCst);
    });
    let (compared, different) = test.cache.check().unwrap();
    let s = test.cache.stats();
    let (mb, bad) = (|n: u64| n >> 20, test.bad.load(SeqCst));
    mark_log(&test.cache, &log, false);
    test.cache.close().unwrap();
    workers.into_iter().for_each(|w| w.join().unwrap());
    println!("read {} MB ({}% from the SSD), written {} MB, slowest request {} ms, {compared} copies compared, {different} different, {} damaged, {bad} WRONG", mb(test.reads.load(SeqCst)), s.ssd_read * 100 / (s.ssd_read + s.hdd_read).max(1), mb(test.writes.load(SeqCst)), test.slowest.load(SeqCst), s.damaged);
    if bad + different as u64 > 0 || s.broken {
        std::process::exit(1);
    }
}
