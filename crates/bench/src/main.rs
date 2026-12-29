//! Generates a fake Assetto Corsa library and checks or times reads of it.
//!
//! The content of every 4 KiB block is a function of the file path and the block number, so a
//! wrong, stale or zeroed block is detected without trusting any other copy of the data.

mod library;
mod os;

use library::{fill, seed, Entry, BLOCK};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    time::Instant,
};

const USAGE: &str = "twbench gen <dir> <cars> <tracks> <big MiB>
twbench verify <dir> [threads] [filter]    read every file, check every block
twbench mmap <dir> [filter]                same, through memory mapped files
twbench random <dir> <reads> [filter]      random 4K-256K reads, checked
twbench load <dir> <car,...> <track> [threads]   time to read some cars and one track, cold
twbench game <dir> <part> <parts> <MiB> [threads]   time to read one part of an installed game, cold
twbench same <dir> <dir> [threads]         compare two folders byte by byte, cold
twbench purge                              drop the Windows file cache";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let num = |i: usize, default: u64| arg(i).map_or(default, |s| s.parse().unwrap_or_else(|_| fail(&format!("not a number: {s}"))));
    let dir = || Path::new(arg(1).unwrap_or_else(|| fail(USAGE)));
    let bad = match arg(0) {
        Some("gen") => return generate(dir(), num(2, 40) as u32, num(3, 8) as u32, num(4, 2048)),
        Some("verify") => check(dir(), num(2, 4) as usize, arg(3), false),
        Some("mmap") => check(dir(), 2, arg(2), true),
        Some("random") => random(dir(), num(2, 1000), arg(3)),
        Some("load") => {
            let cars = arg(2).unwrap_or("0").split(',').map(|c| c.parse().unwrap_or_else(|_| fail(&format!("not a number: {c}"))));
            load(dir(), &cars.collect::<Vec<u32>>(), num(3, 0) as u32, num(4, 1) as usize)
        }
        Some("game") => game(dir(), num(2, 0) as usize, num(3, 1) as usize, num(4, 1024) << 20, num(5, 1) as usize),
        Some("same") => same(dir(), Path::new(arg(2).unwrap_or_else(|| fail(USAGE))), num(3, 4) as usize),
        Some("purge") => return os::purge_file_cache().unwrap_or_else(|e| fail(&e)),
        _ => fail(USAGE),
    };
    if bad > 0 {
        fail(&format!("FAILED: {bad} problems"));
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1)
}

fn generate(dir: &Path, cars: u32, tracks: u32, big_mb: u64) {
    let mut files = library::entries(cars, tracks, big_mb);
    fs::create_dir_all(dir).unwrap_or_else(|e| fail(&format!("{}: {e}", dir.display())));
    // Shuffled, so that the files of one car are scattered on the platter like in a real library.
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..files.len()).rev() {
        files.swap(i, (library::next(&mut rng) % (i as u64 + 1)) as usize);
    }
    let (start, mut total, mut buf) = (Instant::now(), 0u64, vec![0u8; 1 << 20]);
    for e in &files {
        let path = dir.join(e.native());
        total += e.size;
        // Even if it is there already: after a crash the length can be right and the content not.
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut f = File::create(&path).unwrap();
        let (s, mut off) = (seed(&e.path), 0);
        while off < e.size {
            let n = (e.size - off).min(buf.len() as u64) as usize;
            fill(s, off, &mut buf[..n]);
            f.write_all(&buf[..n]).unwrap_or_else(|err| fail(&format!("{}: {err}", path.display())));
            off += n as u64;
        }
    }
    fs::write(dir.join("library.txt"), format!("{cars} {tracks} {big_mb}")).unwrap();
    println!("{} files, {} MiB in {:.0} s", files.len(), total >> 20, start.elapsed().as_secs_f64());
}

fn read_library(dir: &Path, filter: Option<&str>) -> Vec<Entry> {
    let text = fs::read_to_string(dir.join("library.txt")).unwrap_or_else(|e| fail(&format!("library.txt: {e}")));
    let n: Vec<u64> = text.split_whitespace().map(|x| x.parse().unwrap()).collect();
    let mut v = library::entries(n[0] as u32, n[1] as u32, n[2]);
    v.retain(|e| filter.is_none_or(|f| e.path.contains(f)));
    v
}

/// Compares `data`, read at `off`, with what the generator would have written there.
fn matches(seed: u64, off: u64, data: &[u8]) -> bool {
    let first = off / BLOCK * BLOCK;
    let skip = (off - first) as usize;
    let mut want = vec![0u8; skip + data.len()];
    fill(seed, first, &mut want);
    want[skip..] == *data
}

struct Tally {
    bytes: AtomicU64,
    bad: AtomicU64,
}

impl Tally {
    fn problem(&self, what: std::fmt::Arguments) {
        if self.bad.fetch_add(1, Relaxed) < 10 {
            eprintln!("  {what}");
        }
    }
    fn report(&self, name: &str, files: usize, start: Instant) -> u64 {
        let (s, mb, bad) = (start.elapsed().as_secs_f64(), self.bytes.load(Relaxed) as f64 / 1048576.0, self.bad.load(Relaxed));
        println!("{name}: {files} files, {mb:.0} MiB, {:.0} ms, {:.0} MiB/s, {bad} bad", s * 1e3, mb / s);
        bad
    }
}

fn parallel<T: Sync>(items: &[T], threads: usize, work: impl Fn(&T, &mut Vec<u8>) + Sync) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                let mut buf = vec![0u8; 1 << 20];
                while let Some(item) = items.get(next.fetch_add(1, Relaxed)) {
                    work(item, &mut buf);
                }
            });
        }
    });
}

fn check(dir: &Path, threads: usize, filter: Option<&str>, mapped: bool) -> u64 {
    let files = read_library(dir, filter);
    let (start, tally) = (Instant::now(), Tally { bytes: 0.into(), bad: 0.into() });
    parallel(&files, threads, |e, buf| {
        let (path, s) = (dir.join(e.native()), seed(&e.path));
        let mut each = |off: u64, data: &[u8]| {
            tally.bytes.fetch_add(data.len() as u64, Relaxed);
            if !matches(s, off, data) {
                tally.problem(format_args!("{} @{off}: wrong content", e.path));
            }
        };
        let done = if mapped { os::read_mapped(&path, &mut each) } else { read_all(&path, buf, &mut each) };
        match done {
            Ok(n) if n == e.size => {}
            Ok(n) => tally.problem(format_args!("{}: {n} bytes instead of {}", e.path, e.size)),
            Err(err) => tally.problem(format_args!("{}: {err}", e.path)),
        }
    });
    tally.report(if mapped { "mmap" } else { "verify" }, files.len(), start)
}

fn read_all(path: &Path, buf: &mut [u8], each: &mut dyn FnMut(u64, &[u8])) -> std::io::Result<u64> {
    let mut f = File::open(path)?;
    let mut off = 0;
    loop {
        // Whole blocks only, except at the end of the file.
        let mut n = 0;
        while n < buf.len() {
            match f.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            return Ok(off);
        }
        each(off, &buf[..n]);
        off += n as u64;
    }
}

fn random(dir: &Path, reads: u64, filter: Option<&str>) -> u64 {
    let files: Vec<Entry> = read_library(dir, filter).into_iter().filter(|e| e.size > 4096).collect();
    let (start, tally, mut rng, mut worst) = (Instant::now(), Tally { bytes: 0.into(), bad: 0.into() }, 42u64, 0f64);
    for _ in 0..reads {
        let e = &files[(library::next(&mut rng) % files.len() as u64) as usize];
        let len = (4096u64 << (library::next(&mut rng) % 7)).min(e.size);
        let off = library::next(&mut rng) % (e.size - len + 1);
        let mut data = vec![0u8; len as usize];
        let t = Instant::now();
        let r = File::open(dir.join(e.native())).and_then(|mut f| f.seek(SeekFrom::Start(off)).and_then(|_| f.read_exact(&mut data)));
        worst = worst.max(t.elapsed().as_secs_f64() * 1e3);
        match r {
            Ok(()) if matches(seed(&e.path), off, &data) => {
                tally.bytes.fetch_add(len, Relaxed);
            }
            Ok(()) => tally.problem(format_args!("{} @{off}+{len}: wrong content", e.path)),
            Err(err) => tally.problem(format_args!("{} @{off}+{len}: {err}", e.path)),
        }
    }
    println!("slowest read: {worst:.0} ms");
    tally.report("random", files.len(), start)
}

/// Reads what the game reads to start a session: the cars and the track, model files first.
fn load(dir: &Path, cars: &[u32], track: u32, threads: usize) -> u64 {
    let (cars, track) = (cars.iter().map(|c| library::car(*c)).collect::<Vec<_>>(), library::track(track));
    let mut files = read_library(dir, None);
    files.retain(|e| (cars.iter().any(|c| e.path.starts_with(c)) || e.path.starts_with(&track)) && !e.path.contains("\\ui\\"));
    files.sort_by_key(|e| (!e.path.starts_with(&track), !e.path.ends_with(".kn5"), e.path.clone()));
    if let Err(e) = os::purge_file_cache() {
        eprintln!("warning: file cache not purged, times are not cold ({e})");
    }
    let (start, tally) = (Instant::now(), Tally { bytes: 0.into(), bad: 0.into() });
    parallel(&files, threads, |e, buf| {
        let s = seed(&e.path);
        let r = read_all(&dir.join(e.native()), &mut buf[..65536], &mut |off, data| {
            tally.bytes.fetch_add(data.len() as u64, Relaxed);
            // One block per read: enough to notice bad data without timing the generator.
            if !matches(s, off, &data[..data.len().min(BLOCK as usize)]) {
                tally.problem(format_args!("{} @{off}: wrong content", e.path));
            }
        });
        if let Err(err) = r {
            tally.problem(format_args!("{}: {err}", e.path));
        }
    });
    tally.report("load", files.len(), start)
}

/// Whether two folders have the same files, with the same content.
fn same(one: &Path, other: &Path, threads: usize) -> u64 {
    let list = |dir: &Path| {
        let mut files = Vec::new();
        walk(dir, &mut files).unwrap_or_else(|e| fail(&format!("{}: {e}", dir.display())));
        files.into_iter().map(|(path, len)| (path.strip_prefix(dir).unwrap().to_path_buf(), len)).collect::<Vec<_>>()
    };
    let files = list(one);
    let tally = Tally { bytes: 0.into(), bad: 0.into() };
    if files != list(other) {
        tally.problem(format_args!("the files are not the same, or not as long"));
        return tally.report("same", files.len(), Instant::now());
    }
    if let Err(e) = os::purge_file_cache() {
        eprintln!("warning: file cache not purged, it could have hidden a difference ({e})");
    }
    let start = Instant::now();
    parallel(&files, threads, |(name, len), buf| {
        let compared = File::open(one.join(name)).and_then(|mut a| {
            let (mut b, mut left, (x, y)) = (File::open(other.join(name))?, *len, buf.split_at_mut(512 << 10));
            while left > 0 {
                let n = left.min(x.len() as u64) as usize;
                a.read_exact(&mut x[..n])?;
                b.read_exact(&mut y[..n])?;
                if x[..n] != y[..n] {
                    return Err(std::io::Error::other(format!("different in the {n} bytes at {}", len - left)));
                }
                tally.bytes.fetch_add(n as u64, Relaxed);
                left -= n as u64;
            }
            Ok(())
        });
        if let Err(e) = compared {
            tally.problem(format_args!("{}: {e}", name.display()));
        }
    });
    tally.report("same", files.len(), start)
}

/// At most this much of each file: games read a piece of their largest archives, not all of them.
const PIECE: u64 = 256 << 20;

/// Every file under `dir`, folder by folder, always in the same order.
fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>) -> std::io::Result<()> {
    let mut entries = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    let mut folders = Vec::new();
    for e in entries {
        let kind = e.file_type()?;
        if kind.is_dir() {
            folders.push(e.path());
        } else if kind.is_file() {
            out.push((e.path(), e.metadata()?.len()));
        }
    }
    folders.iter().try_for_each(|f| walk(f, out))
}

/// The files of one part: groups of neighbours, as a game reads the folder of a car or of a map,
/// picked here and there. Two parts never share a file, so each can be read "for the first time".
fn part_of(files: &[(PathBuf, u64)], part: usize, parts: usize, limit: u64) -> Vec<&(PathBuf, u64)> {
    let mut groups: Vec<_> = files.chunks(16).collect();
    // Few files, all large: one at a time, or some parts would stay empty.
    if groups.len() < parts * 8 {
        groups = files.chunks(1).collect();
    }
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..groups.len()).rev() {
        groups.swap(i, (library::next(&mut rng) % (i as u64 + 1)) as usize);
    }
    let (mut out, mut total) = (Vec::new(), 0);
    for f in groups.into_iter().skip(part).step_by(parts.max(1)).flatten() {
        if total >= limit {
            break;
        }
        total += f.1.min(PIECE);
        out.push(f);
    }
    out
}

/// Reads a part of a real game. The digest printed at the end depends on every byte and on the
/// names, not on the order: equal digests mean that the same data came back.
fn game(dir: &Path, part: usize, parts: usize, limit: u64, threads: usize) -> u64 {
    let mut files = Vec::new();
    walk(dir, &mut files).unwrap_or_else(|e| fail(&format!("{}: {e}", dir.display())));
    let files = part_of(&files, part, parts, limit);
    if let Err(e) = os::purge_file_cache() {
        eprintln!("warning: file cache not purged, times are not cold ({e})");
    }
    let (start, tally, digest) = (Instant::now(), Tally { bytes: 0.into(), bad: 0.into() }, AtomicU64::new(0));
    parallel(&files, threads, |(path, _), buf| {
        let r = File::open(path).and_then(|f| {
            let (mut f, mut h) = (f.take(PIECE), seed(&path.to_string_lossy()));
            loop {
                let n = f.read(&mut buf[..65536])?;
                if n == 0 {
                    return Ok(h);
                }
                tally.bytes.fetch_add(n as u64, Relaxed);
                h = hash(h, &buf[..n]);
            }
        });
        match r {
            Ok(h) => drop(digest.fetch_add(h, Relaxed)),
            Err(e) => tally.problem(format_args!("{}: {e}", path.display())),
        }
    });
    let bad = tally.report("game", files.len(), start);
    println!("digest {:016x}", digest.load(Relaxed));
    bad
}

fn hash(h: u64, data: &[u8]) -> u64 {
    let mix = |h: u64, w: u64| (h ^ w).wrapping_mul(0x9fb2_1c65_1e98_df25).rotate_left(29);
    let (words, rest) = data.as_chunks::<8>();
    let rest = rest.iter().fold(data.len() as u64, |r, b| r << 8 | u64::from(*b));
    mix(words.iter().fold(h, |h, w| mix(h, u64::from_le_bytes(*w))), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_share_nothing_and_leave_nothing_out() {
        for count in [40, 5000] {
            let files: Vec<_> = (0..count).map(|i| (PathBuf::from(i.to_string()), 1 << 20)).collect();
            let mut seen: Vec<_> = (0..6).flat_map(|p| part_of(&files, p, 6, u64::MAX)).map(|f| f.0.clone()).collect();
            assert!((0..6).all(|p| !part_of(&files, p, 6, 1 << 20).is_empty()));
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), count);
            let some = part_of(&files, 1, 6, 3 << 20).len();
            assert!(some == 3, "{some} files for 3 MiB");
        }
    }

    #[test]
    fn hash_sees_every_byte() {
        let data: Vec<u8> = (0..1003u32).map(|i| (i * 7) as u8).collect();
        let whole = hash(1, &data);
        for i in 0..data.len() {
            let mut other = data.clone();
            other[i] ^= 0x10;
            assert_ne!(hash(1, &other), whole, "byte {i}");
        }
    }
}
