//! With writes that wait on the SSD, what was flushed is never lost to a power failure, and the hard
//! drive alone is always as a drive whose power went some time ago.

use std::{
    collections::HashMap,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tyrewarmer::{
    behind::{Behind, Found},
    cache::{last_part, Cache, Start},
    disk::{Disk, Part},
};

mod common;
use common::*;

/// What waits takes this much of the SSD: a few times what the tests write in a moment, so that it
/// goes around the ring and gets full.
const AREA: usize = 24 * MB;
const SSD: usize = 8 * MB + AREA;

struct Pc {
    hdd: Arc<Sim>,
    ssd: Arc<Sim>,
    behind: Arc<Behind>,
    cache: Arc<Cache>,
    start: Start,
    found: Found,
    failed: Arc<AtomicBool>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

/// What stays when it is turned off. `fast` is in the configuration.
#[derive(Clone)]
struct Left {
    hdd: Vec<u8>,
    ssd: Vec<u8>,
    fast: bool,
    failed: bool,
}

fn area(ssd: &Arc<Sim>, hdd: &Arc<Sim>) -> (u64, Arc<dyn Disk>) {
    let from = last_part(ssd.len(), hdd.len(), AREA as u64).unwrap();
    (from, Arc::new(Part { disk: ssd.clone(), from, len: AREA as u64 }))
}

impl Pc {
    fn boot(left: Left, requests: i64) -> Result<Self, Left> {
        let power = Arc::new(Power(requests.into()));
        let (hdd, ssd) = (Sim::new(left.hdd, &power), Sim::new(left.ssd, &power));
        let failed = Arc::new(AtomicBool::new(left.failed));
        let note = || Note { failed: failed.clone(), power: Some(power.clone()), ..Note::default() };
        let (from, part) = area(&ssd, &hdd);
        let open = || {
            let (behind, found) = if left.fast { Behind::resume(hdd.clone(), part, "S1", Arc::new(note()))? } else { (Behind::new(hdd.clone(), Arc::new(note())), Found::Nothing) };
            let opened = Cache::open(behind.clone(), ssd.clone(), "S1", Box::new(note())).inspect_err(|_| drop(behind.close()))?;
            Ok::<_, io::Error>((behind, found, opened))
        };
        match open() {
            Ok((behind, found, (cache, start))) => {
                cache.lend(left.fast.then_some(from));
                let workers = cache.start_workers();
                Ok(Self { hdd, ssd, behind, cache, start, found, failed, workers })
            }
            Err(_) => {
                let mut rng = Rng(requests as u64);
                Err(Left { hdd: hdd.after_crash(&mut rng), ssd: ssd.after_crash(&mut rng), fast: left.fast, failed: failed.load(SeqCst) })
            }
        }
    }

    fn turn_on(&self) -> io::Result<()> {
        let (from, part) = area(&self.ssd, &self.hdd);
        self.cache.lend(Some(from));
        self.behind.start(part, "S1", &self.cache.encrypted())
    }

    fn turn_off(&self) -> io::Result<()> {
        self.behind.stop()?;
        self.cache.lend(None);
        Ok(())
    }

    fn close(self, fast: bool, hurry: Duration) -> Left {
        self.cache.close().unwrap();
        self.behind.hurry(hurry);
        self.behind.close().unwrap();
        self.workers.into_iter().for_each(|w| w.join().unwrap());
        Left { hdd: self.hdd.content(), ssd: self.ssd.content(), fast, failed: self.failed.load(SeqCst) }
    }

    fn crash(self, fast: bool, rng: &mut Rng) -> Left {
        self.hdd.power.0.store(0, SeqCst);
        let left = Left { hdd: self.hdd.after_crash(rng), ssd: self.ssd.after_crash(rng), fast, failed: self.failed.load(SeqCst) };
        let _ = self.cache.close();
        let _ = self.behind.close();
        self.workers.into_iter().for_each(|w| w.join().unwrap());
        left
    }

    fn all(&self) -> Vec<u8> {
        let mut seen = vec![0; HDD];
        seen.chunks_mut(MB).enumerate().for_each(|(n, b)| self.cache.read((n * MB) as u64, b).unwrap());
        seen
    }
}

fn mark(sector: &[u8]) -> u64 {
    sector.chunks(8).fold(7, |h, w| (h ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(0x9fb2_1c65_1e98_df25).rotate_left(23))
}

/// What each sector can have after a power failure: what it had at the last flush, or anything
/// written since.
struct Allowed {
    durable: Vec<u64>,
    later: HashMap<usize, Vec<u64>>,
}

impl Allowed {
    fn new(data: &[u8]) -> Self {
        Self { durable: data.chunks(512).map(mark).collect(), later: HashMap::new() }
    }
    fn wrote(&mut self, at: u64, data: &[u8]) {
        for (n, s) in data.chunks(512).enumerate() {
            self.later.entry(at as usize / 512 + n).or_default().push(mark(s));
        }
    }
    fn flushed(&mut self) {
        for (n, all) in self.later.drain() {
            self.durable[n] = *all.last().unwrap();
        }
    }
    fn check(&self, data: &[u8], what: &str) {
        for (n, s) in data.chunks(512).enumerate() {
            let m = mark(s);
            assert!(m == self.durable[n] || self.later.get(&n).is_some_and(|l| l.contains(&m)), "{what}: sector {n} has something that was not there, or lost what was flushed");
        }
    }
}

#[test]
fn random_use_with_power_failures() {
    let (mut waited, mut kept, mut toggles) = (0, 0, 0);
    for seed in seeds() {
        let mut rng = Rng(seed ^ 0xbe41);
        let mut left = Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: rng.below(3) > 0, failed: false };
        let mut allowed = Allowed::new(&left.hdd);
        for life in 0..8 {
            let what = format!("seed {seed} life {life}");
            let requests = if rng.below(4) == 0 { i64::MAX } else { 60 + rng.below(3000) as i64 };
            let mut fast = left.fast;
            let pc = match Pc::boot(left, requests) {
                Ok(pc) => pc,
                Err(l) => {
                    left = l;
                    continue;
                }
            };
            assert!(!matches!(pc.found, Found::Dropped(_)), "{what}: writes were dropped");
            waited += u32::from(matches!(pc.found, Found::Waiting(_)));
            kept += u32::from(matches!(pc.start, Start::Kept { .. }));
            // From here on, what is there now is what there was. With the power about to go it is
            // read from a copy of everything.
            let mut model = {
                let copy = Left { hdd: pc.hdd.content(), ssd: pc.ssd.content(), fast, failed: false };
                match Pc::boot(copy, i64::MAX) {
                    Ok(p) => {
                        let all = p.all();
                        drop(p.close(fast, Duration::ZERO));
                        all
                    }
                    Err(_) => unreachable!(),
                }
            };
            allowed.check(&model, &what);
            allowed = Allowed::new(&model);
            for op in 0..1200 {
                let (at, len) = place(&mut rng);
                match rng.below(24) {
                    0..=8 => {
                        let mut b = vec![0; len];
                        if pc.cache.read(at, &mut b).is_ok() {
                            assert!(b == model[at as usize..][..len], "{what} op {op}: read {at:#x}+{len:#x}");
                        }
                    }
                    9..=17 => {
                        let data: Vec<u8> = rng.next().to_le_bytes().repeat(len / 8);
                        allowed.wrote(at, &data);
                        if pc.cache.write(at, &data).is_ok() {
                            model[at as usize..][..len].copy_from_slice(&data);
                        }
                    }
                    18 => {
                        let (data, at) = (restart(rng.next(), true), LOG + 4096 * rng.below(2) as u64);
                        allowed.wrote(at, &data);
                        if pc.cache.write(at, &data).is_ok() {
                            model[at as usize..][..4096].copy_from_slice(&data);
                        }
                    }
                    19 | 20 => {
                        if pc.cache.flush().is_ok() {
                            allowed.flushed();
                        }
                    }
                    21 => drop(pc.cache.maintain(Duration::ZERO)),
                    22 if rng.below(4) == 0 => std::thread::sleep(Duration::from_millis(40)),
                    23 if rng.below(16) == 0 => {
                        toggles += 1;
                        // As the service does: written down before it is used, and after it is not.
                        if fast {
                            fast = pc.turn_off().is_err();
                        } else {
                            fast = true;
                            let _ = pc.turn_on();
                        }
                    }
                    _ => {}
                }
                if pc.hdd.power.0.load(SeqCst) <= 0 {
                    break;
                }
            }
            left = if requests == i64::MAX && rng.below(2) == 0 {
                assert!(pc.all() == model, "{what}: at the end");
                allowed = Allowed::new(&model);
                pc.close(fast, Duration::from_millis([0, 0, 100, 10_000][rng.below(4)]))
            } else {
                pc.crash(fast, &mut rng)
            };
        }
    }
    println!("writes were waiting in {waited} starts, copies kept in {kept}, {toggles} changes");
    assert!(waited > 0 && kept > 0 && toggles > 0, "the test never exercised what it is for");
}

/// Sectors where the test below writes: not those that tell what the drive is.
const FREE: usize = PART + 5 * MB;

/// Without the SSD, all the writes before some flush are there, and none that came after the next.
fn check_order(hdd: &[u8], log: &[(u64, usize, usize, u32)], what: &str) -> u32 {
    let version = |s: usize| u64::from_le_bytes(hdd[s * 512..][..8].try_into().unwrap());
    let epoch: HashMap<u64, u32> = log.iter().map(|w| (w.0, w.3)).collect();
    let last = (FREE / 512..HDD / 512).filter_map(|s| epoch.get(&version(s))).max().copied().unwrap_or(0);
    let mut needed = vec![0; HDD / 512];
    for (v, at, count, _) in log.iter().filter(|w| w.3 < last) {
        needed[*at..at + count].fill(*v);
    }
    for (s, needed) in needed.iter().enumerate().skip(FREE / 512) {
        assert!(version(s) >= *needed, "{what}: sector {s} has version {}, of before {needed}, but something of flush {last} is there", version(s));
    }
    last
}

#[test]
fn a_ssd_can_die_at_any_time() {
    let mut partial = 0;
    for seed in seeds() {
        let mut rng = Rng(seed ^ 0xdead);
        let mut hdd = drive(&mut rng);
        hdd[FREE..].fill(0);
        let pc = Pc::boot(Left { hdd, ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
        pc.hdd.slow.store(true, SeqCst);
        let (mut log, mut flushes, mut version) = (vec![], 0, 0u64);
        for op in 0..1500 {
            let count = [1, 8, 8, 16, 128, 400][rng.below(6)];
            let zone = [4096, HDD / 512 - FREE / 512 - count][rng.below(2)];
            let at = FREE / 512 + rng.below(zone);
            version += 1;
            // Before: from when it begins it can be on the drive.
            log.push((version, at, count, flushes));
            pc.cache.write(at as u64 * 512, &version.to_le_bytes().repeat(count * 64)).unwrap();
            if rng.below(12) == 0 {
                pc.cache.flush().unwrap();
                flushes += 1;
            }
            if op % 25 == 0 {
                let last = check_order(&pc.hdd.content(), &log, &format!("seed {seed} op {op}"));
                partial += u32::from(last + 1 < flushes && last > 0);
            }
            if rng.below(100) == 0 {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        let left = pc.close(true, Duration::ZERO);
        check_order(&left.hdd, &log, "at the end");
    }
    assert!(partial > 0, "the drive was never found behind");
}

#[test]
fn concurrent_use_with_power_failures() {
    for seed in seeds() {
        let mut rng = Rng(seed ^ 0xc0c1);
        const SPAN: usize = 8192; // sectors
        let base = PART + 15 * MB;
        let mut hdd = drive(&mut rng);
        hdd[base..][..SPAN * 512].fill(0);
        let mut left = Left { hdd, ssd: vec![0; SSD], fast: true, failed: false };
        for life in 0..4u64 {
            let pc = Pc::boot(left, i64::MAX).ok().unwrap();
            assert!(!matches!(pc.found, Found::Dropped(_)));
            let first = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().unwrap());
            let start: Vec<u32> = pc.all()[base..][..SPAN * 512].chunks(512).map(first).collect();
            let done: Vec<AtomicU32> = start.iter().map(|v| AtomicU32::new(*v)).collect();
            let durable: Vec<AtomicU32> = start.iter().map(|v| AtomicU32::new(*v)).collect();
            let next = AtomicU32::new(start.iter().max().unwrap() + 1);
            pc.hdd.slow.store(true, SeqCst);
            pc.ssd.slow.store(true, SeqCst);
            let locks: Vec<Mutex<()>> = (0..SPAN / 8).map(|_| Mutex::new(())).collect();
            pc.hdd.power.0.store(if life % 2 == 0 { 200 + rng.below(6000) as i64 } else { i64::MAX }, SeqCst);
            let fast = AtomicBool::new(true);
            std::thread::scope(|scope| {
                for t in 0..8u64 {
                    let (pc, done, durable, next, locks, fast) = (&pc, &done, &durable, &next, &locks, &fast);
                    let mut rng = Rng(seed * 100 + life * 10 + t);
                    scope.spawn(move || {
                        for _ in 0..400 {
                            let count = [1, 8, 8, 40, 128, 512][rng.below(6)];
                            let at = rng.below(SPAN - count);
                            match t {
                                0..=3 => {
                                    let _turn: Vec<_> = (at / 8..=(at + count - 1) / 8).map(|l| locks[l].lock().unwrap()).collect();
                                    let version = next.fetch_add(1, SeqCst);
                                    if pc.cache.write((base + at * 512) as u64, &version.to_le_bytes().repeat(count * 128)).is_ok() {
                                        done[at..at + count].iter().for_each(|d| d.store(version, SeqCst));
                                    }
                                }
                                7 if rng.below(8) == 0 => {
                                    let before: Vec<u32> = done.iter().map(|d| d.load(SeqCst)).collect();
                                    if pc.cache.flush().is_ok() {
                                        durable.iter().zip(before).for_each(|(d, b)| _ = d.fetch_max(b, SeqCst));
                                    }
                                }
                                6 if rng.below(100) == 0 => {
                                    if fast.load(SeqCst) {
                                        fast.store(pc.turn_off().is_err(), SeqCst);
                                    } else {
                                        fast.store(true, SeqCst);
                                        let _ = pc.turn_on();
                                    }
                                }
                                _ => {
                                    let before: Vec<u32> = done[at..at + count].iter().map(|d| d.load(SeqCst)).collect();
                                    let mut b = vec![0; count * 512];
                                    if pc.cache.read((base + at * 512) as u64, &mut b).is_ok() {
                                        for (i, s) in b.chunks(512).enumerate() {
                                            assert!(first(s) >= before[i], "seed {seed}: sector {} is version {} but {} was written", at + i, first(s), before[i]);
                                            assert!(s.chunks(4).all(|w| w == &s[..4]), "seed {seed}: torn sector");
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
            });
            let fast = fast.load(SeqCst);
            let least = if life % 2 == 0 { &durable } else { &done };
            left = if life % 2 == 0 { pc.crash(fast, &mut rng) } else { pc.close(fast, Duration::from_millis(rng.below(2) as u64 * 20)) };
            let pc = Pc::boot(left, i64::MAX).ok().unwrap();
            for (n, s) in pc.all()[base..][..SPAN * 512].chunks(512).enumerate() {
                let least = least[n].load(SeqCst);
                assert!(first(s) >= least, "seed {seed} life {life}: after the restart sector {n} is version {}, but {least} was flushed", first(s));
            }
            left = pc.close(fast, Duration::ZERO);
        }
    }
}

/// A drive in use, with writes that wait and are not transferred, and what they are.
fn with_waiting(rng: &mut Rng) -> (Pc, Vec<(u64, Vec<u8>)>) {
    let pc = Pc::boot(Left { hdd: drive(rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    pc.hdd.fail.store(true, SeqCst);
    let writes: Vec<_> = (0..40).map(|n| ((PART + 8 * MB + n * 100_352) as u64, rng.next().to_le_bytes().repeat(8192))).collect();
    writes.iter().for_each(|(at, data)| pc.behind.write(*at, data).unwrap());
    pc.behind.flush().unwrap();
    (pc, writes)
}

fn has(disk: &dyn Disk, writes: &[(u64, Vec<u8>)]) -> usize {
    let same = |(at, data): &&(u64, Vec<u8>)| {
        let mut b = vec![0; data.len()];
        disk.read(*at, &mut b).is_ok_and(|()| b == *data)
    };
    writes.iter().filter(same).count()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let begin = Instant::now();
    while !done() {
        assert!(begin.elapsed() < Duration::from_secs(20), "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn an_unplugged_drive_gets_its_writes_later() {
    let mut rng = Rng(1);
    let (pc, writes) = with_waiting(&mut rng);
    assert_eq!(has(&*pc.behind, &writes), 40, "they are read from the SSD");
    until("noticing", || pc.behind.waiting().unwrap().stuck);
    pc.hdd.fail.store(false, SeqCst);
    until("transferring", || pc.behind.waiting().unwrap().bytes == 0);
    assert!(!pc.behind.waiting().unwrap().stuck);
    assert_eq!(has(&*pc.hdd, &writes), 40);
    pc.close(true, Duration::ZERO);

    // Unplugged for good, and found again at the next start.
    let (pc, writes) = with_waiting(&mut rng);
    let _ = pc.behind.close();
    pc.hdd.fail.store(false, SeqCst);
    let left = Left { hdd: pc.hdd.content(), ssd: pc.ssd.content(), fast: true, failed: false };
    assert_eq!(has(&*pc.hdd, &writes), 0);
    drop(pc);
    let pc = Pc::boot(left, i64::MAX).ok().unwrap();
    assert!(matches!(pc.found, Found::Waiting(_)));
    assert_eq!(has(&*pc.behind, &writes), 40);
    pc.behind.hurry(Duration::from_secs(10));
    assert_eq!(has(&*pc.hdd, &writes), 40);
}

#[test]
fn what_waits_is_dropped_if_the_drive_was_used_elsewhere() {
    let mut rng = Rng(2);
    for how in 0..3 {
        let (pc, writes) = with_waiting(&mut rng);
        pc.hdd.fail.store(false, SeqCst);
        let mut left = pc.crash(true, &mut Rng(3));
        let mut expected = Found::Dropped(0);
        match how {
            // Nobody touched it.
            0 => expected = Found::Waiting(0),
            // Another system mounted it.
            1 => left.hdd[LOG as usize..][..4096].copy_from_slice(&restart(77, true)),
            // The SSD had failed, and the drive went on without it.
            _ => left.failed = true,
        }
        let before = left.hdd.clone();
        let pc = Pc::boot(left, i64::MAX).ok().unwrap();
        assert_eq!(std::mem::discriminant(&pc.found), std::mem::discriminant(&expected), "case {how}");
        if how == 0 {
            assert_eq!(has(&*pc.behind, &writes), 40);
        } else {
            assert_eq!(pc.start, Start::Failed, "the copies are newer than the drive");
            assert!(pc.all() == before);
            pc.behind.hurry(Duration::from_secs(1));
            assert!(pc.hdd.content() == before, "nothing old was written over the new");
        }
        pc.close(true, Duration::ZERO);
    }
}

#[test]
fn a_drive_used_elsewhere_after_a_clean_stop_is_noticed_by_its_seal() {
    let mut rng = Rng(4);
    let (pc, writes) = with_waiting(&mut rng);
    let mut hdd = pc.hdd.content();
    pc.hdd.fail.store(false, SeqCst);
    // The volume was left in good order: the log says nothing.
    drop(pc);
    hdd[LOG as usize..][..4096].copy_from_slice(&restart(3, false));
    hdd[LOG as usize + 4096..][..4096].copy_from_slice(&restart(4, false));
    for touched in [false, true] {
        let pc = Pc::boot(Left { hdd: hdd.clone(), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
        pc.hdd.fail.store(true, SeqCst);
        writes.iter().for_each(|(at, data)| pc.behind.write(*at, data).unwrap());
        pc.behind.flush().unwrap();
        pc.hdd.fail.store(false, SeqCst);
        // Stopped before anything could be transferred.
        let mut left = Left { hdd: hdd.clone(), ssd: pc.ssd.content(), fast: true, failed: false };
        if touched {
            // As some drivers do: only the record of a file.
            left.hdd[LAST_RECORD + 100] ^= 1;
        }
        let pc = Pc::boot(left, i64::MAX).ok().unwrap();
        assert_eq!(matches!(pc.found, Found::Dropped(_)), touched);
    }
}

#[test]
fn a_ssd_that_takes_no_more_writes_is_emptied_and_left() {
    let mut rng = Rng(5);
    let (pc, writes) = with_waiting(&mut rng);
    pc.hdd.fail.store(false, SeqCst);
    pc.hdd.pause.store(0, SeqCst);
    pc.ssd.read_only.store(true, SeqCst);
    // It cannot be added to the log, so it waits until everything before it is on the drive.
    let new = (writes[3].0 + 512, vec![9u8; 4096]);
    pc.behind.write(new.0, &new.1).unwrap();
    assert!(pc.failed.load(SeqCst), "the SSD must not be believed any more");
    assert!(pc.behind.waiting().is_none(), "from now on writes go straight to the drive");
    let hdd = pc.hdd.content();
    assert!(hdd[new.0 as usize..][..4096] == new.1);
    assert_eq!(has(&*pc.hdd, &writes), 39, "all but the one that was partly replaced");
    assert_eq!(has(&*pc.behind, &writes), 39);
    pc.behind.flush().unwrap();
}

#[test]
fn a_ssd_that_cannot_be_read_takes_the_drive_away() {
    let mut rng = Rng(6);
    let (pc, _) = with_waiting(&mut rng);
    // More than what is kept in memory is not needed: here it is dropped as in a restart.
    let left = Left { hdd: pc.hdd.content(), ssd: pc.ssd.content(), fast: true, failed: false };
    let before = left.hdd.clone();
    drop(pc);
    let pc = Pc::boot(left, i64::MAX).ok().unwrap();
    pc.hdd.fail.store(true, SeqCst);
    until("trying", || pc.behind.waiting().unwrap().stuck);
    pc.ssd.fail.store(true, SeqCst);
    pc.hdd.fail.store(false, SeqCst);
    until("noticing", || pc.behind.is_lost());
    assert!(pc.failed.load(SeqCst));
    assert!(pc.behind.write(PART as u64 + 9 * MB as u64, &[0; 512]).is_err());
    assert!(pc.behind.read(PART as u64 + 9 * MB as u64, &mut [0; 512]).is_err());
    assert!(pc.behind.stop().is_err());
    // Something may have been transferred before, but in order.
    let after = pc.hdd.content();
    assert!(before.len() == after.len());
}

#[test]
fn a_full_log_slows_down_but_loses_nothing() {
    let mut rng = Rng(7);
    let pc = Pc::boot(Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    let base = (PART + 6 * MB) as u64;
    let mut expected = vec![0; 8 * MB];
    std::thread::scope(|s| {
        for (t, part) in expected.chunks_mut(2 * MB).enumerate() {
            let pc = &pc;
            s.spawn(move || {
                // 60 MB each: much more than the log can hold.
                for round in 0..30u8 {
                    for (n, b) in part.chunks_mut(512 << 10).enumerate() {
                        b.fill(round ^ (t * 4 + n) as u8);
                        pc.cache.write(base + (t * 2 * MB + n * (512 << 10)) as u64, b).unwrap();
                    }
                }
            });
        }
    });
    let mut seen = vec![0; 8 * MB];
    pc.cache.read(base, &mut seen).unwrap();
    assert!(seen == expected);
    pc.turn_off().unwrap();
    assert!(pc.hdd.content()[base as usize..][..8 * MB] == expected);
}

/// More than what is kept in memory, and little enough for the log.
fn some_writes() -> Vec<(u64, Vec<u8>)> {
    (0..40).map(|n| ((PART + 6 * MB + n * (MB >> 2)) as u64, vec![n as u8 + 1; MB >> 2])).collect()
}

#[test]
fn a_busy_ssd_does_not_have_to_read_while_more_is_written() {
    let mut rng = Rng(8);
    let pc = Pc::boot(Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    pc.hdd.write_pause.store(20, SeqCst);
    // It is never still, as with a program that writes faster than it can.
    pc.ssd.write_pause.store(60, SeqCst);
    let (writes, before) = (some_writes(), pc.ssd.reads.load(SeqCst));
    writes.iter().for_each(|(at, data)| pc.behind.write(*at, data).unwrap());
    assert_eq!(pc.ssd.reads.load(SeqCst), before, "it was read to transfer something");
    assert!(pc.behind.waiting().unwrap().bytes > 0);
    until("everything is transferred, now that nobody writes", || pc.behind.waiting().unwrap().bytes == 0);
    assert!(pc.ssd.reads.load(SeqCst) > before && has(&*pc.hdd, &writes) == writes.len());
    pc.close(true, Duration::ZERO);
}

#[test]
fn what_waits_needs_no_pause_if_the_ssd_has_time() {
    let mut rng = Rng(8);
    let pc = Pc::boot(Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    let writes = some_writes();
    writes.iter().for_each(|(at, data)| pc.behind.write(*at, data).unwrap());
    // As with a download: something more comes all the time, but the SSD is hardly used.
    let begin = Instant::now();
    while has(&*pc.hdd, &writes) < writes.len() {
        assert!(begin.elapsed() < Duration::from_secs(5), "only {} of {} were transferred", has(&*pc.hdd, &writes), writes.len());
        pc.behind.write((PART + 30 * MB) as u64, &[9; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    pc.close(true, Duration::ZERO);
}

#[test]
fn it_can_be_turned_off_while_the_system_writes() {
    let mut rng = Rng(8);
    let pc = Pc::boot(Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    let (off, base) = (AtomicBool::new(false), PART + 8 * MB);
    std::thread::scope(|s| {
        for t in 0..4usize {
            let (pc, off) = (&pc, &off);
            s.spawn(move || {
                let mut n = 0;
                while !off.load(SeqCst) {
                    pc.cache.write((base + (t * 64 + n % 64) * 65536) as u64, &[n as u8; 65536]).unwrap();
                    n += 1;
                }
            });
        }
        std::thread::sleep(Duration::from_millis(100));
        let begin = Instant::now();
        pc.turn_off().unwrap();
        off.store(true, SeqCst);
        assert!(begin.elapsed() < Duration::from_secs(5), "it took {:?}", begin.elapsed());
    });
    assert!(pc.behind.waiting().is_none());
    // And on again.
    pc.turn_on().unwrap();
    pc.cache.write(base as u64, &[7; 65536]).unwrap();
    pc.turn_off().unwrap();
    assert!(pc.hdd.content()[base..][..65536] == [7; 65536]);
}

#[test]
fn stopping_does_not_wait_for_a_slow_drive() {
    let mut rng = Rng(9);
    let (pc, writes) = with_waiting(&mut rng);
    // Each write takes long: all of them would take 8 seconds.
    pc.hdd.write_pause.store(200, SeqCst);
    pc.hdd.fail.store(false, SeqCst);
    until("transferring", || pc.hdd.content()[writes[0].0 as usize..][..65536] == writes[0].1);
    let begin = Instant::now();
    pc.behind.hurry(Duration::from_millis(300));
    let left = pc.close(true, Duration::ZERO);
    assert!(begin.elapsed() < Duration::from_secs(2), "it took {:?}", begin.elapsed());
    let pc = Pc::boot(left, i64::MAX).ok().unwrap();
    assert!(matches!(pc.found, Found::Waiting(_)));
    assert_eq!(has(&*pc.behind, &writes), 40);
    pc.close(true, Duration::from_secs(5));
}

#[test]
fn turning_off_can_be_called_off() {
    let mut rng = Rng(10);
    let (pc, writes) = with_waiting(&mut rng);
    pc.behind.leave_now();
    until("trying", || pc.behind.waiting().unwrap().stuck);
    assert!(pc.behind.waiting().unwrap().leaving);
    // Even with the drive that refuses everything, the system can go on for a while.
    pc.cache.write(writes[0].0, &writes[0].1).unwrap();
    assert!(pc.behind.stay());
    assert!(!pc.behind.waiting().unwrap().leaving);
    pc.behind.leave_now();
    pc.hdd.fail.store(false, SeqCst);
    until("leaving", || pc.behind.waiting().is_none());
    assert_eq!(has(&*pc.hdd, &writes), 40);
    assert!(!pc.behind.stay());
}

#[test]
fn what_an_older_cache_left_there_is_not_found() {
    let mut rng = Rng(11);
    let (pc, _) = with_waiting(&mut rng);
    pc.hdd.fail.store(false, SeqCst);
    let mut left = pc.crash(true, &mut rng);
    let before = left.hdd.clone();
    // A new cache was made in the same place of the SSD, and the drive has the same name.
    let power = Arc::new(Power(i64::MAX.into()));
    let (hdd, ssd) = (Sim::new(left.hdd.clone(), &power), Sim::new(left.ssd.clone(), &power));
    let part = area(&ssd, &hdd).1;
    // Even if someone made it look newer than anything that will be written.
    for at in [0, 32768] {
        let mut state = vec![0; 4096];
        part.read(at, &mut state).unwrap();
        state[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
        let sum = xxhash_rust::xxh3::xxh3_64(&state[8..]);
        state[..8].copy_from_slice(&sum.to_le_bytes());
        part.write(at, &state).unwrap();
    }
    Behind::clear(&*part).unwrap();
    left.ssd = ssd.content();
    let pc = Pc::boot(left, i64::MAX).ok().unwrap();
    assert_eq!(pc.found, Found::Nothing);
    pc.behind.hurry(Duration::from_secs(5));
    assert!(pc.hdd.content() == before);
    pc.behind.write((PART + 9 * MB) as u64, &[5; 512]).unwrap();
    let pc = Pc::boot(pc.close(true, Duration::ZERO), i64::MAX).ok().unwrap();
    assert!(matches!(pc.found, Found::Waiting(_)), "what was written after must be found");
}

#[test]
fn a_slow_reader_never_finds_something_else() {
    let mut rng = Rng(12);
    let pc = Pc::boot(Left { hdd: drive(&mut rng), ssd: vec![0; SSD], fast: true, failed: false }, i64::MAX).ok().unwrap();
    let (base, over) = ((PART + 8 * MB) as u64, AtomicBool::new(false));
    (0..4).for_each(|t| pc.behind.write(base + t * 65536, &[0; 65536]).unwrap());
    std::thread::scope(|s| {
        for t in 0..4u64 {
            let (pc, over) = (&pc, &over);
            s.spawn(move || {
                let mut b = vec![0; 65536];
                while !over.load(SeqCst) {
                    // Straight from there: the cache would have it.
                    pc.behind.read(base + t * 65536, &mut b).unwrap();
                    assert!(b.iter().all(|x| *x == b[0]));
                }
            });
        }
        pc.ssd.pause.store(25, SeqCst);
        // Many times around the ring.
        for n in 0..1200u32 {
            pc.behind.write(base + u64::from(n % 160) * 65536, &[(n / 160) as u8; 65536]).unwrap();
        }
        over.store(true, SeqCst);
    });
    assert!(!pc.behind.is_lost());
}
