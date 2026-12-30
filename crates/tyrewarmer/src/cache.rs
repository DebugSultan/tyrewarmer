//! The cache: a [`Disk`] that is the hard drive, with the lines read before copied on an SSD.
//!
//! The rule everything here serves: a read never returns anything but what is on the hard drive.
//!
//! * Writes reach the hard drive before they are acknowledged. The SSD only holds copies.
//! * A copy may only be stored while its line is registered in `State::fetches`. A write removes
//!   the line from there, and from the index, before it starts.
//! * Before the first write to a region of the drive, a mark is made durable on the SSD. After a
//!   crash the copies in marked regions are dropped: they may be older or newer than the drive.
//!   The mark goes away once drive, index and copies are all durable.
//! * Every copy has a checksum, verified on first use after a restart, so the index can be saved
//!   lazily and in any order.
//! * [`Witness`] tells whether the drive was changed by someone else in the meantime.

use crate::{
    buf::{Buf, PAGE},
    disk::Disk,
    index::Index,
    ntfs::{self, Run, Volume},
    turns::Turns,
    witness::{self, Encrypted, Seal, Witness},
};
use rustc_hash::FxHashMap;
use std::{
    collections::BTreeMap,
    io,
    sync::{
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Relaxed, SeqCst},
        },
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
    },
    time::{Duration, Instant, SystemTime},
};
use xxhash_rust::xxh3::{xxh3_64, xxh3_64_with_seed};

const MAGIC: &[u8; 8] = b"TYREWRM3";
/// The index stays under ~100 MB of memory: larger caches use larger lines.
const MAX_SLOTS: u64 = 2 << 20;
const MIN_LINE: u64 = 64 << 10;
/// One bit for each region of the drive.
const MARKS: usize = PAGE;
const MIN_REGION: u64 = 1 << 20;
/// How many more to mark when they are being written one after the other. Each mark waits for the
/// SSD, that is slow to answer while it is also taking the new copies.
const AHEAD: u32 = 7;
/// Offsets on the SSD.
const MARKS_AT: u64 = PAGE as u64;
const WITNESS_AT: u64 = MARKS_AT + MARKS as u64;
const SEALS_AT: u64 = WITNESS_AT + witness::AREA as u64;
const INDEX_AT: u64 = SEALS_AT + witness::SEALS as u64;
/// Copies waiting to be written to the SSD. Beyond this, data is not cached.
const MAX_WAITING: u64 = 256 << 20;
/// How long a region must be quiet before its mark is removed.
const QUIET: Duration = Duration::from_secs(20);

const FILLERS: usize = 4;
/// Threads that read from the drive, so that it can choose the shortest way between distant places.
const READERS: usize = 16;
/// What is closer than this to a batch being read waits for it to end: the two would be cut in
/// pieces and mixed, and the drive would jump back and forth.
const CLOSE: u64 = 1 << 20;
/// Sequential reading that is recognised at the same time.
const STREAMS: usize = 64;
/// How far from the expected place a request can be: the system sends them slightly out of order.
const SLACK: u64 = 512 << 10;
/// Reading ahead starts after this much, and gets as far as what was read already, up to a limit.
const AHEAD_AFTER: u64 = 128 << 10;
const MIN_AHEAD: u64 = 1 << 20;
const MAX_AHEAD: u64 = 4 << 20;
/// The same where it is not known where the file ends: what is read beyond that is wasted, and with
/// many small files that is a good part of the time.
const MIN_GUESS: u64 = 256 << 10;
const MAX_GUESS: u64 = 1 << 20;
/// A file up to this size is read whole as soon as its beginning is.
const WHOLE: u64 = 1 << 20;
/// Most pieces of files that are remembered.
const MOST_FILES: usize = 1 << 20;
/// The part of the SSD that the file tables can take: one in this many.
const TABLES: u64 = 16;
/// Read from the drive in one go, before looking again at what is more urgent.
const CHUNK: u64 = 1 << 20;
/// Who has been waiting for this long goes before everything else: a long copy must not keep the
/// heads for itself.
const TOO_LONG: Duration = Duration::from_millis(60);
/// Most that can be queued to be read ahead, by all streams.
const MAX_AHEAD_QUEUE: u64 = 16 << 20;

/// Remembers, somewhere that is not the SSD, that it failed: it could come back with old copies.
pub trait Memory: Send + Sync {
    fn failed(&self) -> bool;
    /// Durable when it returns.
    fn set_failed(&self, failed: bool) -> io::Result<()>;
}

pub struct Cache {
    hdd: Arc<dyn Disk>,
    ssd: Arc<dyn Disk>,
    id: u64,
    line: u64,
    region: u64,
    lost_at: u64,
    data_at: u64,
    state: Mutex<State>,
    fill_ready: Condvar,
    filled: Condvar,
    read_ready: Condvar,
    marks: Mutex<Marks>,
    witness: Mutex<Witness>,
    /// Set when the SSD fails: from then on only the hard drive is used.
    broken: AtomicBool,
    /// Until when only the hard drive is used, because someone asked: see [`Cache::rest`].
    rest: Mutex<Option<Instant>>,
    turns: Turns,
    /// Where the content of the files is, in order. Only a hint: it gets old.
    files: OnceLock<Vec<Run>>,
    memory: Box<dyn Memory>,
    /// Held while the failure is being written down: until then no write may go on. True once
    /// that is done, in one place or the other.
    failing: Mutex<bool>,
    stats: Counters,
}

struct State {
    index: Index,
    /// Lines being read from the drive, or in memory on their way to the SSD.
    fetches: FxHashMap<u32, Arc<Fetch>>,
    writers: FxHashMap<u32, Writers>,
    queue: std::collections::VecDeque<Arc<Fetch>>,
    waiting: u64,
    filling: usize,
    /// To be read from the drive, by position. The second part of the key tells apart two reads
    /// of the same line, when it was written in between.
    pending: BTreeMap<(u32, u64), Pending>,
    requests: u64,
    /// Where the heads of the drive should be, as a line.
    head: u32,
    /// Batches being read, as first and last line.
    reading: Vec<(u32, u32)>,
    /// Bytes to be read ahead, waiting or being read.
    ahead_bytes: u64,
    streams: [Stream; STREAMS],
    closing: bool,
}

struct Pending {
    fetch: Arc<Fetch>,
    lines: u32,
    /// Someone is waiting for it.
    urgent: bool,
    since: Instant,
    ahead: bool,
}

/// Something being read in order.
#[derive(Clone, Copy, Default)]
struct Stream {
    /// Where the next request should start.
    next: u64,
    /// Read so far.
    run: u64,
    /// Where reading ahead got to.
    ahead: u64,
    used: u64,
}

#[derive(Default)]
struct Writers {
    count: u32,
    /// What they write, or wrote since there was nobody.
    parts: Vec<(usize, usize)>,
    /// What the line has at the end is not known.
    spoiled: bool,
    around: Around,
}

/// What a line had before those writing only parts of it, with what they wrote.
#[derive(Default)]
enum Around {
    /// There was no copy.
    #[default]
    Unknown,
    /// Being read by the first of them. The others leave here what they wrote.
    Coming(Vec<(usize, Vec<u8>)>),
    Here(Buf),
}

impl Around {
    fn put(&mut self, at: usize, part: &[u8]) {
        match self {
            Self::Unknown => {}
            Self::Coming(parts) => parts.push((at, part.to_vec())),
            Self::Here(line) => line[at..][..part.len()].copy_from_slice(part),
        }
    }
    fn come(&mut self, line: Option<Buf>) {
        let Self::Coming(parts) = std::mem::replace(self, line.map_or(Self::Unknown, Self::Here)) else { return };
        parts.iter().for_each(|(at, part)| self.put(*at, part));
    }
}

/// Consecutive lines read together.
struct Fetch {
    first: u32,
    data: Mutex<Option<Result<Arc<Buf>, ()>>>,
    ready: Condvar,
}

struct Marks {
    bits: Vec<u8>,
    regions: FxHashMap<u32, Region>,
}

struct Region {
    active: u32,
    last: Instant,
}

impl Marks {
    /// Whether it was not marked yet.
    fn set(&mut self, r: u32) -> bool {
        self.regions.entry(r).or_insert(Region { active: 0, last: Instant::now() });
        let (byte, bit) = (r as usize / 8, 1 << (r % 8));
        let new = self.bits[byte] & bit == 0;
        self.bits[byte] |= bit;
        new
    }
}

#[derive(Default)]
struct Counters {
    ssd_read: AtomicU64,
    hdd_read: AtomicU64,
    written: AtomicU64,
    stored: AtomicU64,
    skipped: AtomicU64,
    damaged: AtomicU64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stats {
    /// Bytes delivered from the SSD, and from the hard drive.
    pub ssd_read: u64,
    pub hdd_read: u64,
    pub written: u64,
    /// Bytes copied to the SSD, and not copied because it could not keep up.
    pub stored: u64,
    pub skipped: u64,
    /// Copies that failed verification and were read again from the drive.
    pub damaged: u64,
    pub used: u64,
    pub capacity: u64,
    pub line: u64,
    pub broken: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    /// First use, or a different drive or size.
    New,
    /// The copies of the last time are good.
    Kept { lines: usize, clean: bool },
    /// The SSD failed while it was being used: what it has is old.
    Failed,
    /// The drive was changed by someone else: everything was dropped.
    Changed,
}

impl Fetch {
    fn new(first: u32) -> Arc<Self> {
        Arc::new(Self { first, data: Mutex::new(None), ready: Condvar::new() })
    }
    fn publish(&self, data: Result<Arc<Buf>, ()>) {
        *self.data.lock().unwrap() = Some(data);
        self.ready.notify_all();
    }
    fn wait(&self) -> Result<Arc<Buf>, ()> {
        let mut data = self.data.lock().unwrap();
        loop {
            match &*data {
                Some(d) => return d.clone(),
                None => data = self.ready.wait(data).unwrap(),
            }
        }
    }
    fn peek(&self) -> Option<Arc<Buf>> {
        self.data.lock().unwrap().as_ref()?.as_ref().ok().cloned()
    }
}

fn now() -> u32 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32)
}

/// Reads any range from a disk that wants aligned memory and whole pages.
pub(crate) fn read_pages(disk: &dyn Disk, offset: u64, out: &mut [u8]) -> io::Result<()> {
    let page = PAGE as u64;
    if offset.is_multiple_of(page) && out.len().is_multiple_of(PAGE) && (out.as_ptr() as usize).is_multiple_of(PAGE) {
        return disk.read(offset, out);
    }
    let start = offset / page * page;
    let len = (offset + out.len() as u64 - start).next_multiple_of(page).min(disk.len() - start);
    let mut b = Buf::any(len as usize);
    disk.read(start, &mut b)?;
    out.copy_from_slice(&b[(offset - start) as usize..][..out.len()]);
    Ok(())
}

struct Layout {
    line: u64,
    region: u64,
    slots: u32,
    lost_at: u64,
    data_at: u64,
}

fn layout(ssd: u64, hdd: u64) -> io::Result<Layout> {
    let mut line = MIN_LINE;
    while ssd / line > MAX_SLOTS {
        line *= 2;
    }
    let slots = (ssd / line) as u32;
    let index = (slots as u64).div_ceil(crate::index::PER_PAGE as u64) * PAGE as u64;
    let lost_at = INDEX_AT + index;
    let data_at = (lost_at + Index::lost_len(slots) as u64).next_multiple_of(1 << 20);
    let slots = (ssd.saturating_sub(data_at) / line).min(u64::from(slots)) as u32;
    let region = hdd.div_ceil(MARKS as u64 * 8).next_power_of_two().max(MIN_REGION);
    if slots < 16 || hdd / line >= u64::from(crate::index::MOST_LINES) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "cache too small or drive too large"));
    }
    Ok(Layout { line, region, slots, lost_at, data_at })
}

/// Where, on an SSD that holds the cache of a drive, its last `bytes` or a little more begin, at a
/// slot: see [`Cache::lend`].
pub fn last_part(ssd: u64, hdd: u64, bytes: u64) -> io::Result<u64> {
    let l = layout(ssd, hdd)?;
    let taken = bytes.div_ceil(l.line);
    if taken + 16 > u64::from(l.slots) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the cache is too small for that"));
    }
    Ok(l.data_at + (u64::from(l.slots) - taken) * l.line)
}

impl Cache {
    /// Opens the cache for `hdd` stored on `ssd`, keeping the copies that can be trusted.
    pub fn open(hdd: Arc<dyn Disk>, ssd: Arc<dyn Disk>, serial: &str, memory: Box<dyn Memory>) -> io::Result<(Arc<Self>, Start)> {
        let l = layout(ssd.len(), hdd.len())?;
        let mut head = Buf::new(PAGE);
        ssd.read(0, &mut head)?;
        let field = |n: usize| u64::from_le_bytes(head[8 + n * 8..16 + n * 8].try_into().unwrap());
        let valid = head[..8] == *MAGIC && field(6) == xxh3_64(&head[..56]);
        let same = valid && [field(1), field(2), field(3), field(4)] == [hdd.len(), l.line, u64::from(l.slots), xxh3_64(serial.as_bytes())];
        let (mut start, mut id, mut index, mut encrypted) = (Start::New, field(0), None, vec![]);
        let mut marks = vec![0; MARKS];
        if memory.failed() {
            start = Start::Failed;
        } else if same {
            let mut saved = Buf::new(witness::AREA);
            ssd.read(WITNESS_AT, &mut saved)?;
            start = Start::Changed;
            let mut seals = Buf::new(witness::SEALS);
            ssd.read(SEALS_AT, &mut seals)?;
            if let Some((covered, known)) = Witness::verify(&*hdd, &saved, &witness::load_seals(&seals)) {
                encrypted = known;
                let mut m = Buf::new(MARKS);
                ssd.read(MARKS_AT, &mut m)?;
                marks.copy_from_slice(&m);
                let mut pages = Buf::new((l.slots as usize).div_ceil(crate::index::PER_PAGE) * PAGE);
                ssd.read(INDEX_AT, &mut pages)?;
                let good = |line: u32| {
                    let (a, b) = (u64::from(line) * l.line, (u64::from(line) + 1) * l.line);
                    let marked = (a / l.region..b.div_ceil(l.region)).any(|r| marks.get(r as usize / 8).is_none_or(|m| m >> (r % 8) & 1 == 1));
                    !marked && covered.iter().any(|(from, to)| a >= *from && b <= *to)
                };
                let mut i = Index::load(l.slots, &pages, good);
                let mut lost = Buf::new(Index::lost_len(l.slots));
                ssd.read(l.lost_at, &mut lost)?;
                i.load_lost(&lost);
                start = Start::Kept { lines: i.len(), clean: marks.iter().all(|m| *m == 0) };
                index = Some(i);
            }
        }
        let index = index.unwrap_or_else(|| {
            // A new identity makes every copy on the SSD fail its checksum, even if the old index
            // were to be read back.
            id = xxh3_64(&SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos().to_le_bytes()) ^ id.rotate_left(1);
            marks.fill(0);
            let mut i = Index::new(l.slots);
            i.mark_all_dirty();
            i
        });
        let keeping = matches!(start, Start::Kept { .. });
        if !keeping {
            // First of all, or a crash while the rest is replaced could revive the old copies.
            ssd.write(0, &Buf::new(PAGE))?;
            ssd.flush()?;
        }
        if start == Start::Failed {
            // Only now that the old copies are gone for good.
            memory.set_failed(false)?;
        }
        let witness = Witness::observe(&*hdd, &encrypted)?;
        let regions = (0..MARKS as u32 * 8).filter(|r| marks[*r as usize / 8] >> (r % 8) & 1 == 1);
        let regions = regions.map(|r| (r, Region { active: 0, last: Instant::now() })).collect();
        let cache = Arc::new(Self {
            state: Mutex::new(State { index, fetches: FxHashMap::default(), writers: FxHashMap::default(), queue: Default::default(), waiting: 0, filling: 0, pending: BTreeMap::new(), requests: 0, head: 0, reading: Vec::new(), ahead_bytes: 0, streams: std::array::from_fn(|_| Stream::default()), closing: false }),
            fill_ready: Condvar::new(),
            read_ready: Condvar::new(),
            filled: Condvar::new(),
            marks: Mutex::new(Marks { bits: marks, regions }),
            witness: Mutex::new(witness),
            broken: AtomicBool::new(false),
            rest: Mutex::default(),
            turns: Turns::default(),
            files: OnceLock::new(),
            memory,
            failing: Mutex::new(false),
            stats: Counters::default(),
            id,
            line: l.line,
            region: l.region,
            lost_at: l.lost_at,
            data_at: l.data_at,
            hdd,
            ssd,
        });
        if !keeping {
            cache.save_index()?;
            cache.save_marks(&cache.marks.lock().unwrap())?;
        }
        cache.save_witness(&cache.witness.lock().unwrap())?;
        // Broken from the first write on. If this is lost, the old seals do not match any more.
        cache.save_seals(&[])?;
        if !keeping {
            // Last, once everything it vouches for is durable.
            cache.ssd.flush()?;
            let fields = [id, cache.hdd.len(), l.line, u64::from(l.slots), xxh3_64(serial.as_bytes()), 0];
            head.fill(0);
            head[..8].copy_from_slice(MAGIC);
            for (n, f) in fields.iter().enumerate() {
                head[8 + n * 8..16 + n * 8].copy_from_slice(&f.to_le_bytes());
            }
            let sum = xxh3_64(&head[..56]);
            head[56..64].copy_from_slice(&sum.to_le_bytes());
            cache.ssd.write(0, &head)?;
            cache.ssd.flush()?;
        }
        Ok((cache, start))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn working(&self) -> bool {
        !self.broken.load(Relaxed)
    }

    /// The SSD failed. Its copies can no longer be kept right, so they are not used any more.
    fn fail(&self) {
        {
            let mut noted = self.failing.lock().unwrap();
            if self.broken.swap(true, SeqCst) {
                return;
            }
            *noted = self.note_failure();
        }
        let mut st = self.state();
        st.index.retain(|_| false);
        st.fetches.clear();
    }

    /// If the fault is only a passing one, the copies must not come back at the next start, because
    /// from now on they grow old. The SSD itself is the second choice: when it is dying every
    /// request can take seconds.
    fn note_failure(&self) -> bool {
        self.memory.set_failed(true).is_ok() || self.void().is_ok()
    }

    /// Makes the content of the SSD worth nothing.
    fn void(&self) -> io::Result<()> {
        self.ssd.write(0, &Buf::new(PAGE))?;
        self.ssd.flush()
    }

    /// Whether the drive may be written: with the SSD at work, or with its failure noted.
    fn safe(&self) -> bool {
        if self.working() {
            return true;
        }
        let mut noted = self.failing.lock().unwrap();
        *noted = *noted || self.note_failure();
        *noted
    }

    /// Starts the threads the cache needs. They end after [`Cache::close`].
    pub fn start_workers(self: &Arc<Self>) -> Vec<std::thread::JoinHandle<()>> {
        let spawn = |work: fn(&Self)| {
            let me = self.clone();
            std::thread::spawn(move || work(&me))
        };
        let mut all: Vec<_> = (0..FILLERS).map(|_| spawn(Self::run_filler)).collect();
        all.extend((0..READERS).map(|_| spawn(Self::run_reader)));
        all.push(spawn(Self::run_maintenance));
        all.push(spawn(Self::find_files));
        all
    }

    pub fn stats(&self) -> Stats {
        let c = &self.stats;
        let (used, usable) = {
            let st = self.state();
            (st.index.len() as u64, st.index.usable())
        };
        Stats {
            ssd_read: c.ssd_read.load(Relaxed),
            hdd_read: c.hdd_read.load(Relaxed),
            written: c.written.load(Relaxed),
            stored: c.stored.load(Relaxed),
            skipped: c.skipped.load(Relaxed),
            damaged: c.damaged.load(Relaxed),
            used: used * self.line,
            capacity: u64::from(usable) * self.line,
            line: self.line,
            broken: !self.working(),
        }
    }

    /// Lends the SSD from `offset` on, where a slot begins, to something else: copies stay out of
    /// there. When it returns nobody uses that part any more. `None` takes it back.
    pub fn lend(&self, offset: Option<u64>) {
        let mut st = self.state();
        let usable = offset.map_or(u32::MAX, |o| ((o - self.data_at) / self.line) as u32);
        st.index.lend(usable);
        while st.index.lent_in_use() {
            drop(st);
            std::thread::sleep(Duration::from_millis(1));
            st = self.state();
        }
    }

    /// Forgets every copy and starts counting again, as on the first day. The drive can be in use.
    pub fn empty(&self) {
        let mut st = self.state();
        // Also those on their way to the SSD: whoever reads them gets them anyway.
        st.fetches.clear();
        st.index.clear();
        // Seen by nobody in between, or some would count what is not there any more.
        let c = &self.stats;
        [&c.ssd_read, &c.hdd_read, &c.written, &c.stored, &c.skipped, &c.damaged].iter().for_each(|n| n.store(0, Relaxed));
    }

    /// For this long the drive is read as if there was no cache, to see how it does alone. The copies
    /// are kept, and stay right. It ends by itself, in case nobody asks for that.
    pub fn rest(&self, time: Duration) {
        *self.rest.lock().unwrap() = Some(Instant::now() + time).filter(|_| !time.is_zero());
    }

    fn at_rest(&self) -> bool {
        let mut rest = self.rest.lock().unwrap();
        *rest = rest.filter(|end| Instant::now() < *end);
        rest.is_some()
    }

    /// Where the copies are.
    pub fn ssd(&self) -> Arc<dyn Disk> {
        self.ssd.clone()
    }

    /// What is known of the encrypted partitions.
    pub fn encrypted(&self) -> Vec<Encrypted> {
        self.witness.lock().unwrap().encrypted().to_vec()
    }

    fn slot_at(&self, slot: u32) -> u64 {
        self.data_at + u64::from(slot) * self.line
    }

    fn sum(&self, line: u32, data: &[u8]) -> u64 {
        xxh3_64_with_seed(data, self.id ^ u64::from(line))
    }

    /// Length of a line: the last one of the drive may be shorter.
    fn line_len(&self, line: u32) -> usize {
        self.line.min(self.hdd.len() - u64::from(line) * self.line) as usize
    }

    /// Reads parts of copies into `buf`, all at once. Returns, for each, whether it is good. The
    /// slots must be pinned.
    fn read_copies(&self, copies: &[Copy], buf: &mut [u8]) -> Vec<bool> {
        let line = self.line as usize;
        // Neighbours on the SSD are read together. Copies never checked since the start must be
        // read whole, to verify them.
        let mut runs: Vec<(&[Copy], Option<Buf>)> = Vec::new();
        let mut left = copies;
        while let Some(c) = left.first() {
            let whole = !c.verified || !c.aligned();
            let n = left.windows(2).take_while(|w| w[1].slot == w[0].slot + 1 && w[1].range.start == w[0].range.end && (!w[1].verified || !w[1].aligned()) == whole).count() + 1;
            let (run, rest) = left.split_at(n);
            runs.push((run, whole.then(|| Buf::any(n * line))));
            left = rest;
        }
        let mut parts: Vec<(u64, &mut [u8])> = Vec::with_capacity(runs.len());
        let (mut rest, mut done) = (&mut *buf, 0);
        for (run, whole) in &mut runs {
            let (start, end) = (run[0].range.start, run[run.len() - 1].range.end);
            let (_, tail) = std::mem::take(&mut rest).split_at_mut(start - done);
            let (out, tail) = tail.split_at_mut(end - start);
            (rest, done) = (tail, end);
            match whole {
                Some(b) => parts.push((self.slot_at(run[0].slot), &mut b[..])),
                None => parts.push((self.slot_at(run[0].slot) + run[0].at, out)),
            }
        }
        if self.ssd.read_many(&mut parts).is_err() {
            self.fail();
            return vec![false; copies.len()];
        }
        let mut good = Vec::with_capacity(copies.len());
        let mut verified = Vec::new();
        for (run, whole) in &runs {
            for (i, c) in run.iter().enumerate() {
                let Some(b) = whole else {
                    good.push(true);
                    continue;
                };
                let data = &b[i * line..][..line];
                let ok = c.verified || self.sum(c.line, data) == c.sum;
                if ok {
                    let len = c.range.len();
                    buf[c.range.clone()].copy_from_slice(&data[c.at as usize..][..len]);
                    verified.push((c.slot, c.line));
                } else {
                    self.stats.damaged.fetch_add(1, Relaxed);
                }
                good.push(ok);
            }
        }
        if !verified.is_empty() {
            let mut st = self.state();
            verified.into_iter().for_each(|(slot, line)| st.index.set_verified(slot, line));
        }
        good
    }

    /// Learns where the files are from the file tables. Read like this they also get on the SSD, and
    /// opening a file does not have to wait for the heads to go there.
    fn find_files(&self) {
        const STEP: u64 = 1 << 20;
        let (mut files, mut room, unseen) = (Vec::new(), self.stats().capacity / TABLES, Counters::default());
        for (start, end) in self.covered() {
            let Some(volume) = Volume::open(&*self.hdd, start, end) else { continue };
            let Some(table) = volume.table().filter(|t| ntfs::total(t) <= room) else { continue };
            room -= ntfs::total(&table);
            for (start, len) in table {
                for at in (0..len).step_by(STEP as usize) {
                    if files.len() > MOST_FILES || self.state().closing {
                        return;
                    }
                    let mut part = Buf::any(STEP.min(len - at) as usize);
                    if self.serve(start + at, &mut part, &unseen).is_ok() {
                        volume.files(&mut part, self.line, &mut files);
                    }
                }
            }
        }
        files.sort_unstable();
        let _ = self.files.set(files);
    }

    /// The piece of a file that has this byte.
    fn file_at(&self, offset: u64) -> Option<Run> {
        let files = self.files.get()?;
        let last = files.partition_point(|f| f.0 <= offset).checked_sub(1)?;
        Some(files[last]).filter(|(start, len)| offset < start + len)
    }

    /// Follows sequential reading, and queues what comes next if it is not on the SSD.
    fn read_ahead(&self, st: &mut State, offset: u64, end: u64, missed: bool) {
        let clock = st.streams.iter().map(|s| s.used).max().unwrap_or(0) + 1;
        let near = |s: &Stream| s.run > 0 && offset <= s.next + SLACK && end + SLACK >= s.next;
        let i = st.streams.iter().position(near).unwrap_or_else(|| {
            let oldest = (0..STREAMS).min_by_key(|i| st.streams[*i].used).unwrap_or(0);
            st.streams[oldest] = Stream { next: offset, ..Stream::default() };
            oldest
        });
        let s = &mut st.streams[i];
        s.used = clock;
        s.run += end - offset;
        s.next = s.next.max(end);
        s.ahead = s.ahead.max(s.next);
        let file = self.file_at(s.next - 1);
        let whole = file.is_some_and(|(start, len)| len <= WHOLE && start >= offset);
        let (window, limit) = match file {
            Some((start, len)) => (s.run.clamp(MIN_AHEAD, MAX_AHEAD), start + len),
            None => (s.run.clamp(MIN_GUESS, MAX_GUESS), self.hdd.len()),
        };
        // It starts when the SSD does not have the data. Then it goes on even if what was read ahead
        // got there already: otherwise the drive would stop until the end of it. In large steps, not
        // a bit at a time.
        let going = s.ahead > s.next;
        if !(missed || going) || st.closing || s.run < AHEAD_AFTER && !whole || s.ahead >= (s.next + window / 2).min(limit) {
            return;
        }
        let (from, to) = (s.ahead, (s.next + window).min(limit));
        s.ahead = to;
        let mut open: Option<(Arc<Fetch>, u32)> = None;
        for line in (from / self.line) as u32..to.div_ceil(self.line) as u32 {
            let wanted = !st.index.contains(line) && !st.fetches.contains_key(&line) && !st.writers.contains_key(&line) && st.ahead_bytes < MAX_AHEAD_QUEUE;
            if !wanted || open.as_ref().is_some_and(|(_, n)| u64::from(*n) * self.line >= CHUNK) {
                self.request(st, open.take(), true);
            }
            if wanted {
                let (fetch, n) = open.get_or_insert_with(|| (Fetch::new(line), 0));
                *n += 1;
                st.fetches.insert(line, fetch.clone());
                st.ahead_bytes += self.line;
            }
        }
        self.request(st, open, true);
    }

    /// Queues consecutive lines to be read from the drive.
    fn request(&self, st: &mut State, lines: Option<(Arc<Fetch>, u32)>, ahead: bool) {
        let Some((fetch, lines)) = lines else { return };
        st.requests += 1;
        st.pending.insert((fetch.first, st.requests), Pending { fetch, lines, urgent: !ahead, since: Instant::now(), ahead });
        self.read_ready.notify_one();
    }

    /// Reads from the drive what was requested, until [`Cache::close`].
    ///
    /// The heads move in one direction as far as possible, like an elevator: on a hard drive each
    /// jump costs as much as reading a MiB. What someone is waiting for goes first.
    fn run_reader(&self) {
        let mut st = self.state();
        loop {
            let onwards = |st: &State, urgent: bool| {
                let good = |p: &(&(u32, u64), &Pending)| p.1.urgent || !urgent;
                let next = st.pending.range((st.head, 0)..).find(good).or_else(|| st.pending.iter().find(good));
                next.map(|(k, _)| *k)
            };
            let late = |st: &State| {
                let oldest = st.pending.iter().filter(|(_, p)| p.urgent).min_by_key(|(_, p)| p.since)?;
                (oldest.1.since.elapsed() > TOO_LONG).then_some(*oldest.0)
            };
            let Some(key) = late(&st).or_else(|| onwards(&st, true)).or_else(|| onwards(&st, false)) else {
                if st.closing {
                    return;
                }
                st = self.read_ready.wait(st).unwrap();
                continue;
            };
            let close = (CLOSE / self.line) as u32;
            if st.reading.iter().any(|(a, b)| key.0 + close > *a && key.0 < b + close) {
                st = self.read_ready.wait(st).unwrap();
                continue;
            }
            // With what follows it on the drive, urgent or not.
            let (mut batch, mut end, mut next) = (Vec::new(), key.0, Some(key));
            while let Some(p) = next.and_then(|k| st.pending.remove(&k)) {
                end = p.fetch.first + p.lines;
                batch.push(p);
                next = if u64::from(end - key.0) * self.line < CHUNK { st.pending.range((end, 0)..=(end, u64::MAX)).next().map(|(k, _)| *k) } else { None };
            }
            st.head = end;
            st.reading.push((key.0, end));
            drop(st);
            self.fetch(&batch);
            st = self.state();
            st.reading.retain(|b| *b != (key.0, end));
            // One for whoever was too close, one for us.
            self.read_ready.notify_all();
            st.ahead_bytes -= batch.iter().filter(|p| p.ahead).map(|p| u64::from(p.lines) * self.line).sum::<u64>();
            self.filled.notify_all();
        }
    }

    /// Reads from the drive for everyone who waits, and queues the lines for the SSD.
    fn fetch(&self, batch: &[Pending]) {
        let at = |p: &Pending| u64::from(p.fetch.first) * self.line;
        let mut data: Vec<Buf> = batch.iter().map(|p| Buf::any((p.fetch.first..p.fetch.first + p.lines).map(|l| self.line_len(l)).sum())).collect();
        let mut parts: Vec<(u64, &mut [u8])> = batch.iter().zip(&mut data).map(|(p, d)| (at(p), &mut d[..])).collect();
        let together = self.hdd.read_many(&mut parts).is_ok();
        for (p, mut d) in batch.iter().zip(data) {
            if together || self.hdd.read(at(p), &mut d).is_ok() {
                let bytes = d.len() as u64;
                p.fetch.publish(Ok(Arc::new(d)));
                self.store(p.fetch.clone(), bytes);
            } else {
                p.fetch.publish(Err(()));
                self.state().forget(&p.fetch, p.lines);
            }
        }
    }

    /// Queues lines in memory to be written to the SSD, or gives up on them.
    fn store(&self, fetch: Arc<Fetch>, bytes: u64) {
        let mut st = self.state();
        if !self.working() || st.closing || st.waiting + bytes > MAX_WAITING {
            self.stats.skipped.fetch_add(bytes, Relaxed);
            st.forget(&fetch, bytes.div_ceil(self.line) as u32);
            return;
        }
        st.waiting += bytes;
        st.queue.push_back(fetch);
        self.fill_ready.notify_one();
    }

    /// Writes to the SSD what [`Cache::store`] queued, until [`Cache::close`].
    fn run_filler(&self) {
        let mut st = self.state();
        loop {
            let Some(fetch) = st.queue.pop_front() else {
                if st.closing {
                    return;
                }
                st = self.fill_ready.wait(st).unwrap();
                continue;
            };
            st.filling += 1;
            drop(st);
            let data = fetch.peek().expect("only complete fetches are queued");
            self.fill(&fetch, &data);
            st = self.state();
            st.filling -= 1;
            st.waiting -= data.len() as u64;
            self.filled.notify_all();
        }
    }

    fn fill(&self, fetch: &Arc<Fetch>, data: &Buf) {
        let line = self.line as usize;
        let lines = data.len().div_ceil(line);
        let mut slots: Vec<Option<u32>> = {
            let mut st = self.state();
            (0..lines as u32).map(|i| if st.owns(fetch, fetch.first + i) { st.index.allocate() } else { None }).collect()
        };
        let mut sums = vec![0; lines];
        let mut i = 0;
        while i < lines {
            let Some(slot) = slots[i] else {
                i += 1;
                continue;
            };
            // Neighbouring lines in neighbouring slots go in one write.
            let mut n = 1;
            while i + n < lines && slots[i + n] == Some(slot + n as u32) {
                n += 1;
            }
            let part = &data[i * line..data.len().min((i + n) * line)];
            let padded;
            let part = if part.len().is_multiple_of(line) {
                part
            } else {
                let mut b = Buf::new(n * line);
                b[..part.len()].copy_from_slice(part);
                padded = b;
                &padded[..]
            };
            for k in 0..n {
                sums[i + k] = self.sum(fetch.first + (i + k) as u32, &part[k * line..][..line]);
            }
            if self.ssd.write(self.slot_at(slot), part).is_err() {
                self.fail();
            }
            i += n;
        }
        let mut st = self.state();
        for (i, slot) in slots.iter_mut().enumerate() {
            let n = fetch.first + i as u32;
            let owned = st.owns(fetch, n);
            match slot.take() {
                // Only if no write happened since the data was read.
                Some(slot) if owned && self.working() && slot < st.index.usable() => {
                    st.index.commit(slot, n, sums[i], now());
                    self.stats.stored.fetch_add(self.line, Relaxed);
                }
                Some(slot) => st.index.unpin(slot),
                None => {}
            }
            if owned {
                st.fetches.remove(&n);
            }
        }
    }

    /// Compares every copy with the drive, while it is being used. Returns how many were compared
    /// and how many were different, which should never happen; those are dropped.
    pub fn check(&self) -> io::Result<(usize, usize)> {
        const RUN: usize = 16;
        let (mut compared, mut different) = (0, 0);
        let lines = self.state().index.lines();
        let mut left = &lines[..];
        while let Some(first) = left.first() {
            let n = left.iter().take(RUN).enumerate().take_while(|(i, l)| **l == first + *i as u32).count();
            let (run, rest) = left.split_at(n);
            left = rest;
            let held: Vec<Option<crate::index::Hit>> = {
                let mut st = self.state();
                run.iter().map(|l| st.index.peek(*l)).collect()
            };
            let size = self.line as usize;
            let mut real = Buf::any(run.iter().map(|l| self.line_len(*l)).sum());
            let mut copies = Buf::any(n * size);
            let mut parts: Vec<(u64, &mut [u8])> = held.iter().zip(copies.chunks_mut(size)).filter_map(|(h, b)| Some((self.slot_at(h.as_ref()?.slot), b))).collect();
            let read = self.ssd.read_many(&mut parts).and_then(|()| self.hdd.read(u64::from(*first) * self.line, &mut real));
            let mut st = self.state();
            for (i, (line, hit)) in run.iter().zip(&held).enumerate() {
                let Some(h) = hit else { continue };
                // If it was written meanwhile, the copy was already given up.
                if read.is_ok() && st.index.holds(*line, h.slot) {
                    let real = &real[i * size..][..self.line_len(*line)];
                    compared += 1;
                    if real != &copies[i * size..][..real.len()] {
                        // One that was not verified yet could be damaged: it would be noticed.
                        let silent = h.verified || self.sum(*line, &copies[i * size..][..size]) == h.sum;
                        different += usize::from(silent);
                        st.index.remove(*line);
                    }
                }
                st.index.unpin(h.slot);
            }
            drop(st);
            read?;
        }
        Ok((compared, different))
    }

    /// Waits until everything queued is on the SSD.
    pub fn settle(&self) {
        let mut st = self.state();
        while !st.queue.is_empty() || st.filling > 0 || !st.pending.is_empty() || !st.reading.is_empty() {
            st = self.filled.wait(st).unwrap();
        }
    }

    fn save_index(&self) -> io::Result<()> {
        const RUN: usize = 64;
        let mut from = 0;
        loop {
            let mut pages = Buf::new(RUN * PAGE);
            let (mut first, mut n) = (0, 0);
            {
                let mut st = self.state();
                while n < RUN {
                    let page = &mut pages[n * PAGE..][..PAGE];
                    let next = if n == 0 { from } else { first + n };
                    match st.index.take_dirty(next, page) {
                        Some(p) if n == 0 => first = p,
                        Some(p) if p == first + n => {}
                        // Not adjacent: it goes in the next run.
                        Some(p) => {
                            st.index.mark_dirty(p);
                            break;
                        }
                        None => break,
                    }
                    n += 1;
                }
            }
            if n == 0 {
                return Ok(());
            }
            self.ssd.write(INDEX_AT + (first * PAGE) as u64, &pages[..n * PAGE])?;
            from = first + n;
        }
    }

    fn save_marks(&self, marks: &Marks) -> io::Result<()> {
        let mut b = Buf::new(MARKS);
        b.copy_from_slice(&marks.bits);
        self.ssd.write(MARKS_AT, &b)
    }

    /// Encrypted partitions, in bytes, whose copies do not survive a restart until they are unlocked
    /// and [`Cache::learn`] is called.
    pub fn locked(&self) -> Vec<(u64, u64)> {
        self.witness.lock().unwrap().locked.clone()
    }

    /// Partitions, in bytes, whose copies survive a restart.
    pub fn covered(&self) -> Vec<(u64, u64)> {
        self.witness.lock().unwrap().covered.clone()
    }

    /// Encrypted partitions, by their start, for which [`Cache::learn`] should be called as soon as
    /// they are unlocked: the locked ones, and those whose file table grew.
    pub fn unlearned(&self) -> Vec<u64> {
        self.witness.lock().unwrap().unlearned()
    }

    /// Learns how to tell whether the encrypted partition that begins at `start` was used elsewhere,
    /// from its volume, unlocked.
    pub fn learn(&self, start: u64, volume: &dyn Disk) -> io::Result<()> {
        // The first time tells where to look for changes made while looking.
        for _ in 0..2 {
            let before = self.witness.lock().unwrap().table_record(&*self.hdd, start);
            // Before anything is locked: to read a volume of ours Windows may have to write to it.
            let found = Encrypted::find(start, volume)?;
            // A write to those places that is under way now is not noted: at worst the drive looks
            // changed at the next start, and the cache is emptied.
            let mut witness = self.witness.lock().unwrap();
            *witness = witness.learn(&*self.hdd, found)?;
            let steady = before.is_some() && witness.table_record(&*self.hdd, start) == before;
            if !steady {
                witness.forget_table(start);
            }
            if self.working() {
                self.save_witness(&witness)?;
                self.ssd.flush()?;
            }
            if steady {
                break;
            }
        }
        Ok(())
    }

    fn save_seals(&self, seals: &[Seal]) -> io::Result<()> {
        let mut b = Buf::new(witness::SEALS);
        witness::save_seals(seals, &mut b);
        self.ssd.write(SEALS_AT, &b)
    }

    fn save_witness(&self, witness: &Witness) -> io::Result<()> {
        let mut b = Buf::new(witness::AREA);
        witness.save(&mut b);
        self.ssd.write(WITNESS_AT, &b)
    }

    fn regions(&self, offset: u64, len: u64) -> std::ops::Range<u32> {
        (offset / self.region) as u32..(offset + len).div_ceil(self.region) as u32
    }

    /// Makes sure that a crash during this write is noticed.
    fn begin_write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        let mut marks = self.marks.lock().unwrap();
        let mut new = false;
        let written = self.regions(offset, data.len() as u64);
        for r in written.clone() {
            new |= marks.set(r);
            marks.regions.get_mut(&r).expect("just marked").active += 1;
        }
        if new && written.start > 0 && marks.regions.contains_key(&(written.start - 1)) {
            let end = self.regions(0, self.hdd.len()).end;
            for r in written.end..end.min(written.end + AHEAD) {
                marks.set(r);
            }
        }
        if new && self.working() {
            self.save_marks(&marks)?;
            self.ssd.flush()?;
        }
        drop(marks);
        let mut witness = self.witness.lock().unwrap();
        if witness.touches(offset, data.len() as u64) {
            witness.note(offset, data);
            if self.working() {
                self.save_witness(&witness)?;
                self.ssd.flush()?;
            }
        }
        Ok(())
    }

    fn end_write(&self, offset: u64, len: u64) {
        let mut marks = self.marks.lock().unwrap();
        for r in self.regions(offset, len) {
            let region = marks.regions.get_mut(&r).expect("marked by begin_write");
            region.active -= 1;
            region.last = Instant::now();
        }
    }

    /// Saves the index and removes the marks of the regions quiet for `quiet`. To be called every
    /// few seconds.
    pub fn maintain(&self, quiet: Duration) -> io::Result<()> {
        if !self.working() {
            self.safe();
            return Ok(());
        }
        let done = self.try_maintain(quiet);
        if done.is_err() {
            self.fail();
        }
        done
    }

    fn try_maintain(&self, quiet: Duration) -> io::Result<()> {
        let is_quiet = |r: &Region| r.active == 0 && r.last.elapsed() >= quiet;
        let candidates: Vec<(u32, Instant)> = self.marks.lock().unwrap().regions.iter().filter(|(_, r)| is_quiet(r)).map(|(n, r)| (*n, r.last)).collect();
        if candidates.is_empty() {
            return self.save_index();
        }
        // The order matters: the drive, then the index without the old copies, then the marks.
        if self.hdd.flush().is_err() {
            return Ok(());
        }
        self.save_index()?;
        self.ssd.flush()?;
        let mut marks = self.marks.lock().unwrap();
        for (n, last) in candidates {
            if marks.regions.get(&n).is_some_and(|r| r.active == 0 && r.last == last) {
                marks.regions.remove(&n);
                marks.bits[n as usize / 8] &= !(1 << (n % 8));
            }
        }
        self.save_marks(&marks)
    }

    /// Stops the fillers and leaves everything durable. No reads or writes may follow.
    pub fn close(&self) -> io::Result<()> {
        // As the drive is now, also for partitions created in the meantime. The file tables are read
        // through the cache, which has most of them and can still store the rest.
        let left = self.working().then(|| {
            let known = self.witness.lock().unwrap().encrypted().to_vec();
            let witness = Witness::observe(&*self.hdd, &known)?;
            let seals = witness.seal(&*self.hdd, self);
            Ok::<_, io::Error>((witness, seals))
        });
        self.settle();
        self.state().closing = true;
        self.fill_ready.notify_all();
        self.read_ready.notify_all();
        self.hdd.flush()?;
        let Some(left) = left.filter(|_| self.working()) else {
            self.safe();
            // Both, if possible: the note could get lost, for example if the system disk is
            // brought back to how it was.
            let _ = self.void();
            return Ok(());
        };
        let (witness, seals) = left?;
        self.save_witness(&witness)?;
        self.save_seals(&seals)?;
        self.state().index.mark_all_dirty();
        self.maintain(Duration::ZERO)?;
        let mut lost = Buf::new(Index::lost_len(self.state().index.slots()));
        self.state().index.save_lost(&mut lost);
        self.ssd.write(self.lost_at, &lost)?;
        self.ssd.flush()
    }

    fn run_maintenance(&self) {
        let mut last = Instant::now();
        while !self.state().closing {
            std::thread::sleep(Duration::from_millis(100));
            if last.elapsed() > Duration::from_secs(5) {
                let _ = self.maintain(QUIET);
                last = Instant::now();
            }
        }
    }
}

/// Part of a copy on the SSD to be read into `range` of a buffer.
struct Copy {
    line: u32,
    slot: u32,
    sum: u64,
    verified: bool,
    /// Where the part starts inside of the line.
    at: u64,
    range: std::ops::Range<usize>,
}

impl Copy {
    /// Whether it can be read straight into the buffer.
    fn aligned(&self) -> bool {
        (self.at as usize).is_multiple_of(PAGE) && self.range.len().is_multiple_of(PAGE) && self.range.start.is_multiple_of(PAGE)
    }
}

impl State {
    /// Whether the data of `fetch` for this line is still what is on the drive.
    fn owns(&self, fetch: &Arc<Fetch>, line: u32) -> bool {
        self.fetches.get(&line).is_some_and(|f| Arc::ptr_eq(f, fetch))
    }
    fn forget(&mut self, fetch: &Arc<Fetch>, lines: u32) {
        for line in fetch.first..fetch.first + lines {
            if self.owns(fetch, line) {
                self.fetches.remove(&line);
            }
        }
    }
}

enum Step {
    /// Copy on the SSD, pinned.
    Copy { slot: u32, sum: u64, verified: bool },
    /// Being read from the drive, or in memory.
    Fetched(Arc<Fetch>),
    /// Being written: to be read directly and not kept.
    Direct,
}

impl Disk for Cache {
    fn len(&self) -> u64 {
        self.hdd.len()
    }

    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.serve(offset, buf, &self.stats)
    }

    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        if self.begin_write(offset, data).is_err() {
            self.fail();
        }
        if !self.safe() {
            // Perhaps nothing tells of this write: after a restart an old copy could be taken for good.
            self.end_write(offset, data.len() as u64);
            return Err(io::Error::other("neither the SSD nor the system disk can be written"));
        }
        let end = offset + data.len() as u64;
        let (first, last) = ((offset / self.line) as u32, ((end - 1) / self.line) as u32);
        // Which bytes of a line are written.
        let part = |line: u32| {
            let start = u64::from(line) * self.line;
            ((offset.max(start) - start) as usize, (end.min(start + self.line_len(line) as u64) - start) as usize)
        };
        // The old content of the lines written only in part, if there is a copy to keep up to date.
        let mut old: Vec<(u32, Old)> = Vec::new();
        let mut cached = Vec::with_capacity((last - first + 1) as usize);
        {
            let mut st = self.state();
            for line in first..=last {
                let (from, to) = part(line);
                let partial = to - from < self.line_len(line);
                let memory = st.fetches.remove(&line).and_then(|f| Some((f.peek()?, f.first)));
                let copy = if partial && memory.is_none() { st.index.lookup(line, now()) } else { None };
                cached.push(memory.is_some() || st.index.contains(line));
                st.index.remove(line);
                if partial {
                    if let Some((data, first)) = memory {
                        old.push((line, Old::Memory(data, (line - first) as usize * self.line as usize)));
                    } else if let Some(hit) = copy {
                        old.push((line, Old::Copy(hit.slot, hit.sum, hit.verified)));
                    }
                }
                let w = st.writers.entry(line).or_default();
                w.count += 1;
                // Two writes at the same time to the same place: either can be the last.
                w.spoiled |= w.parts.iter().any(|p| from < p.1 && p.0 < to);
                if !w.spoiled {
                    w.parts.push((from, to));
                }
                if old.last().is_some_and(|o| o.0 == line) {
                    w.around = Around::Coming(Vec::new());
                }
            }
        }
        let result = if self.hdd.sorts() { self.hdd.write(offset, data) } else { self.turns.wait(offset, data.len(), || self.hdd.write(offset, data)) };
        self.stats.written.fetch_add(data.len() as u64, Relaxed);
        // Only now: the hard drive must not wait for the SSD.
        for (line, old) in old {
            let mut b = Buf::any(self.line_len(line));
            // Nothing of it is needed if all of it is being written, or if it is not known what is.
            let useless = {
                let w = &self.state().writers[&line];
                result.is_err() || w.spoiled || w.parts.iter().map(|p| p.1 - p.0).sum::<usize>() == b.len()
            };
            let ok = match old {
                Old::Copy(slot, ..) if useless => {
                    self.state().index.unpin(slot);
                    true
                }
                Old::Memory(data, at) => {
                    b.copy_from_slice(&data[at..][..self.line_len(line)]);
                    true
                }
                Old::Copy(slot, sum, verified) => {
                    let mut whole = Buf::any(self.line as usize);
                    let ok = self.read_copies(&[Copy { line, slot, sum, verified, at: 0, range: 0..whole.len() }], &mut whole)[0];
                    self.state().index.unpin(slot);
                    let len = b.len();
                    b.copy_from_slice(&whole[..len]);
                    ok
                }
            };
            self.state().writers.get_mut(&line).expect("just registered").around.come(ok.then_some(b));
        }
        let mut fresh = Vec::new();
        {
            let mut st = self.state();
            // Lines to copy again, and what they had around the new data. Neighbours stay together,
            // to be read again in one go.
            let mut runs: Vec<Vec<(u32, Option<Buf>)>> = Vec::new();
            for line in first..=last {
                let (from, to) = part(line);
                let partial = to - from < self.line_len(line);
                let w = st.writers.get_mut(&line).expect("registered above");
                if result.is_err() {
                    w.spoiled = true;
                } else if partial {
                    let at = (u64::from(line) * self.line + from as u64 - offset) as usize;
                    w.around.put(from, &data[at..][..to - from]);
                }
                w.count -= 1;
                if w.count > 0 {
                    continue;
                }
                let w = st.writers.remove(&line).expect("just seen");
                let around = if let Around::Here(b) = w.around { Some(b) } else { None };
                let known = if partial { around.is_some() } else { cached[(line - first) as usize] };
                if w.spoiled || !known || !self.working() {
                    continue;
                }
                match runs.last_mut().filter(|r| r[r.len() - 1].0 + 1 == line) {
                    Some(run) => run.push((line, around)),
                    None => runs.push(vec![(line, around)]),
                }
            }
            for run in runs {
                let start = u64::from(run[0].0) * self.line;
                let mut b = Buf::any(run.iter().map(|(l, _)| self.line_len(*l)).sum());
                for (line, around) in &run {
                    if let Some(around) = around {
                        b[(line - run[0].0) as usize * self.line as usize..][..around.len()].copy_from_slice(around);
                    }
                }
                let (from, to) = (start.max(offset), (start + b.len() as u64).min(end));
                b[(from - start) as usize..(to - start) as usize].copy_from_slice(&data[(from - offset) as usize..(to - offset) as usize]);
                let fetch = Fetch::new(run[0].0);
                let bytes = b.len() as u64;
                fetch.publish(Ok(Arc::new(b)));
                for (line, _) in &run {
                    st.fetches.insert(*line, fetch.clone());
                }
                fresh.push((fetch, bytes));
            }
        }
        for (fetch, bytes) in fresh {
            self.store(fetch, bytes);
        }
        self.end_write(offset, data.len() as u64);
        result
    }

    fn flush(&self) -> io::Result<()> {
        self.hdd.flush()
    }
}

enum Old {
    Memory(Arc<Buf>, usize),
    Copy(u32, u64, bool),
}

impl Cache {
    /// Reads for a program, or for us: that is not to be counted.
    fn serve(&self, offset: u64, buf: &mut [u8], stats: &Counters) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        if !self.working() || self.at_rest() {
            stats.hdd_read.fetch_add(buf.len() as u64, Relaxed);
            return self.hdd.read(offset, buf);
        }
        let end = offset + buf.len() as u64;
        let (first, last) = ((offset / self.line) as u32, ((end - 1) / self.line) as u32);
        let mut steps = Vec::with_capacity((last - first + 1) as usize);
        {
            let (mut st, now) = (self.state(), now());
            let mut new: Option<(Arc<Fetch>, u32)> = None;
            for line in first..=last {
                let known = st.index.contains(line) || st.fetches.contains_key(&line) || st.writers.contains_key(&line) || st.closing;
                if known {
                    self.request(&mut st, new.take(), false);
                }
                steps.push(if let Some(hit) = st.index.lookup(line, now) {
                    Step::Copy { slot: hit.slot, sum: hit.sum, verified: hit.verified }
                } else if let Some(f) = st.fetches.get(&line).cloned() {
                    // If it was only being read ahead, now it is urgent.
                    st.pending.range_mut((f.first, 0)..=(f.first, u64::MAX)).filter(|(_, p)| Arc::ptr_eq(&p.fetch, &f)).for_each(|(_, p)| p.urgent = true);
                    Step::Fetched(f)
                } else if known {
                    Step::Direct
                } else {
                    let (f, n) = new.get_or_insert_with(|| (Fetch::new(line), 0));
                    *n += 1;
                    let f = f.clone();
                    st.fetches.insert(line, f.clone());
                    Step::Fetched(f)
                });
            }
            self.request(&mut st, new, false);
            let missed = steps.iter().any(|s| !matches!(s, Step::Copy { .. }));
            self.read_ahead(&mut st, offset, end, missed);
        }
        // The part of the request, relative to its start, that falls in lines a..b.
        let part = |a: usize, b: usize| {
            let from = (u64::from(first) + a as u64) * self.line;
            let to = (u64::from(first) + b as u64) * self.line;
            (from.max(offset) - offset) as usize..(to.min(end) - offset) as usize
        };
        let mut failed: Option<io::Error> = None;
        let copies: Vec<Copy> = steps
            .iter()
            .enumerate()
            .filter_map(|(i, step)| {
                let Step::Copy { slot, sum, verified } = *step else { return None };
                let (line, range) = (first + i as u32, part(i, i + 1));
                Some(Copy { line, slot, sum, verified, at: offset + range.start as u64 - u64::from(line) * self.line, range })
            })
            .collect();
        if !copies.is_empty() {
            let good = self.read_copies(&copies, buf);
            let mut st = self.state();
            for (c, good) in copies.iter().zip(&good) {
                st.index.unpin(c.slot);
                if !good {
                    st.index.remove(c.line);
                }
            }
            drop(st);
            for (c, good) in copies.into_iter().zip(good) {
                if good {
                    stats.ssd_read.fetch_add(c.range.len() as u64, Relaxed);
                } else {
                    failed = self.direct(stats, offset, c.range, buf).err().or(failed);
                }
            }
        }
        for (i, step) in steps.iter().enumerate() {
            let range = part(i, i + 1);
            match step {
                Step::Copy { .. } => {}
                Step::Fetched(fetch) => match fetch.wait() {
                    Ok(data) => {
                        let skip = offset + range.start as u64 - u64::from(fetch.first) * self.line;
                        stats.hdd_read.fetch_add(range.len() as u64, Relaxed);
                        let len = range.len();
                        buf[range].copy_from_slice(&data[skip as usize..][..len]);
                    }
                    // A bad sector nearby must not make the good ones unreadable.
                    Err(()) => failed = self.direct(stats, offset, range, buf).err().or(failed),
                },
                Step::Direct => failed = self.direct(stats, offset, range, buf).err().or(failed),
            }
        }
        failed.map_or(Ok(()), Err)
    }

    fn direct(&self, stats: &Counters, offset: u64, range: std::ops::Range<usize>, buf: &mut [u8]) -> io::Result<()> {
        stats.hdd_read.fetch_add(range.len() as u64, Relaxed);
        read_pages(&*self.hdd, offset + range.start as u64, &mut buf[range])
    }
}
