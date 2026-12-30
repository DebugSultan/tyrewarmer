//! A simulated computer: disks that lose what was not flushed, sector by sector, when the power goes.
#![allow(dead_code)]

use std::{
    io,
    sync::{
        atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::Duration,
};
use tyrewarmer::{
    cache::Memory,
    disk::{Disk, DAMAGED},
};

pub const MB: usize = 1 << 20;
pub const HDD: usize = 40 * MB;
pub const PART: usize = MB; // where the partition starts

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Requests left before the power goes, for all the disks of a computer.
pub struct Power(pub AtomicI64);
impl Power {
    pub fn use_one(&self) -> io::Result<()> {
        if self.0.fetch_sub(1, SeqCst) > 0 {
            Ok(())
        } else {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
}

pub struct Sim {
    pub inner: Mutex<Inner>,
    pub power: Arc<Power>,
    pub fail: AtomicBool,
    /// Writes are refused.
    pub read_only: AtomicBool,
    /// Requests received while failing: on a real drive each one can take seconds.
    pub refused: AtomicU32,
    /// Sector that cannot be read.
    pub bad: AtomicU32,
    /// Whether requests take a random time, so that they overlap in every possible way.
    pub slow: AtomicBool,
    /// Milliseconds that every read takes.
    pub pause: AtomicU32,
    /// And every write.
    pub write_pause: AtomicU32,
    pub flushes: AtomicU32,
    pub reads: AtomicU32,
}
pub struct Inner {
    pub now: Vec<u8>,
    pub safe: Vec<u8>,
    pub pending: Vec<(usize, usize)>,
}

impl Sim {
    pub fn new(data: Vec<u8>, power: &Arc<Power>) -> Arc<Self> {
        Arc::new(Self { inner: Mutex::new(Inner { safe: data.clone(), now: data, pending: vec![] }), power: power.clone(), fail: false.into(), read_only: false.into(), refused: 0.into(), bad: u32::MAX.into(), slow: false.into(), pause: 0.into(), write_pause: 0.into(), flushes: 0.into(), reads: 0.into() })
    }
    /// What is left after the power went.
    pub fn after_crash(&self, rng: &mut Rng) -> Vec<u8> {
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
    pub fn content(&self) -> Vec<u8> {
        self.inner.lock().unwrap().now.clone()
    }
    pub fn delay(&self) {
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
        self.reads.fetch_add(1, SeqCst);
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
        if self.fail.load(SeqCst) || self.read_only.load(SeqCst) {
            self.refused.fetch_add(1, SeqCst);
            return Err(io::ErrorKind::Other.into());
        }
        assert!(offset.is_multiple_of(512) && data.len().is_multiple_of(512));
        std::thread::sleep(Duration::from_millis(self.write_pause.load(SeqCst).into()));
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
        self.flushes.fetch_add(1, SeqCst);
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
pub fn record(attributes: &[Vec<u8>]) -> [u8; 1024] {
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
pub fn content(piece: u64, size: u64, runs: &[(u8, i16)]) -> Vec<u8> {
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
pub fn restart(age: u64, in_use: bool) -> Vec<u8> {
    let mut p = vec![0; 4096];
    p[..4].copy_from_slice(b"RSTR");
    p[24] = 48;
    p[48..56].copy_from_slice(&age.to_le_bytes());
    p[62] = if in_use { 0 } else { 2 };
    p
}

/// A drive with one NTFS volume, as far as `Witness` can tell, that Windows is using. The file table
/// is in three pieces, and only the first is written in its own record.
pub fn drive(rng: &mut Rng) -> Vec<u8> {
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
pub fn set_table(d: &mut [u8], size: u64) {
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
pub const LOG: u64 = (PART + 2 * MB) as u64;
pub const TABLE_SIZE: u64 = 15 * 4096;
/// The last record of the table, in its last piece, and the first after it.
pub const LAST_RECORD: usize = PART + 800 * 4096 + 3 * 4096 - 1024;

/// What is written on the system disk.
#[derive(Default)]
pub struct Note {
    pub failed: Arc<AtomicBool>,
    /// The system disk cannot be written.
    pub refuse: Arc<AtomicBool>,
    /// It goes off with the others.
    pub power: Option<Arc<Power>>,
}
impl Memory for Note {
    fn failed(&self) -> bool {
        self.failed.load(SeqCst)
    }
    fn set_failed(&self, failed: bool) -> io::Result<()> {
        if self.refuse.load(SeqCst) || self.power.as_ref().is_some_and(|p| p.0.load(SeqCst) <= 0) {
            return Err(io::ErrorKind::Other.into());
        }
        self.failed.store(failed, SeqCst);
        Ok(())
    }
}

pub fn seeds() -> std::ops::Range<u64> {
    let n = std::env::var("SEEDS").map_or(4, |s| s.parse().unwrap());
    let from = std::env::var("FROM").map_or(0, |s| s.parse().unwrap());
    from..from + n
}

/// Most requests go to a few places, so that they hit the same lines.
pub fn place(rng: &mut Rng) -> (u64, usize) {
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
