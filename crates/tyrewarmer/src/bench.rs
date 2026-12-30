//! How much quicker a hard drive became, measured on the files of a real game: the drive alone, then
//! with the cache. What is written about it can be shown to everyone.

use crate::sizing::human;
use serde::Serialize;
use std::{
    fmt::Write as _,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        Mutex,
    },
    time::Instant,
};

/// The files are read in so many parts, one after the other, and the middle one counts.
pub const PARTS: usize = 3;
pub const PART: u64 = 512 << 20;
/// Files read at the same time, as games do.
const AT_ONCE: usize = 4;
/// Read at most of one file.
pub const PIECE: u64 = 256 << 20;
const GB: f64 = (1u64 << 30) as f64;
/// The form for the numbers.
pub const NUMBERS: &str = "https://github.com/DebugSultan/tyrewarmer/issues/new?template=numbers.yml";

/// A file and its size.
pub type File = (PathBuf, u64);

#[derive(Debug, Clone, Serialize)]
pub struct Game {
    pub name: String,
    pub folder: PathBuf,
    /// Put there by a store: its name says nothing about who has it.
    pub known: bool,
}

/// Folders of the stores, from the root of a drive or from a folder there.
const STORES: [&str; 6] = ["steamapps/common", "XboxGames", "EA Games", "Epic Games", "GOG Games", "GOG Galaxy/Games"];

/// What can be a game on a drive: first what comes from a store, then the other folders.
pub fn games(root: &Path) -> Vec<Game> {
    let folders = |dir: &Path| {
        let all = fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
        let mut all: Vec<(String, PathBuf)> = all.map(|e| (e.file_name().to_string_lossy().into_owned(), e.path())).collect();
        all.sort();
        all
    };
    let system = |name: &str| name.starts_with(['$', '.']) || ["system volume information", "windows", "windowsapps", "users", "programdata", "recovery"].contains(&name.to_lowercase().as_str());
    let first: Vec<_> = folders(root).into_iter().filter(|f| !system(&f.0)).collect();
    let (mut out, mut others) = (Vec::new(), Vec::new());
    for store in STORES {
        out.extend(folders(&root.join(store)));
    }
    for (name, folder) in first {
        let before = out.len();
        for store in STORES {
            out.extend(folders(&folder.join(store)));
        }
        if out.len() == before && !STORES.iter().any(|s| s.split('/').next().is_some_and(|s| s.eq_ignore_ascii_case(&name))) {
            others.push((name, folder));
        }
    }
    out.sort_by_key(|g| g.0.to_lowercase());
    let game = |known| move |(name, folder)| Game { name, folder, known };
    out.into_iter().map(game(true)).chain(others.into_iter().map(game(false))).collect()
}

/// Every file under `dir`, folder by folder, always in the same order.
pub fn walk(dir: &Path, out: &mut Vec<File>) -> io::Result<()> {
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

/// Groups of files that are near each other, from all over the game: about `limit` bytes.
pub fn part_of(files: &[File], part: usize, parts: usize, limit: u64) -> Vec<&File> {
    let mut groups: Vec<_> = files.chunks(16).collect();
    // Few files, all large: one at a time, or some parts would stay empty.
    if groups.len() < parts * 8 {
        groups = files.chunks(1).collect();
    }
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    for i in (1..groups.len()).rev() {
        groups.swap(i, (next(&mut rng) % (i as u64 + 1)) as usize);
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

/// splitmix64
fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Reads the files of a part as a game does. Gives the bytes and the seconds.
pub fn read(part: &[&File], seen: &(dyn Fn(u64) + Sync), stop: &(dyn Fn() -> bool + Sync)) -> io::Result<(u64, f64)> {
    let (at, bytes, wrong, start) = (AtomicUsize::new(0), AtomicU64::new(0), Mutex::new(None), Instant::now());
    let one = |path: &Path, buf: &mut [u8]| -> io::Result<()> {
        let mut f = fs::File::open(path)?.take(PIECE);
        loop {
            if stop() {
                return Err(io::Error::other("stopped"));
            }
            match f.read(buf)? {
                0 => return Ok(()),
                n => {
                    bytes.fetch_add(n as u64, Relaxed);
                    seen(n as u64);
                }
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 0..AT_ONCE {
            s.spawn(|| {
                let mut buf = vec![0; 64 << 10];
                while let Some((path, _)) = part.get(at.fetch_add(1, Relaxed)) {
                    if let Err(e) = one(path, &mut buf) {
                        wrong.lock().unwrap().get_or_insert(e);
                        return;
                    }
                }
            });
        }
    });
    match wrong.into_inner().unwrap() {
        Some(e) => Err(e),
        None => Ok((bytes.into_inner(), start.elapsed().as_secs_f64())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The hard drive without the cache.
    Alone,
    /// With the cache, that did not have these files yet.
    First,
    After,
}

#[derive(Debug, Clone)]
pub struct Round {
    pub kind: Kind,
    /// Bytes and seconds.
    pub parts: Vec<(u64, f64)>,
    /// Hundredths of what was read, if there is a cache.
    pub from_ssd: Option<u64>,
}

impl Round {
    /// For one GB, in the part that is neither the quickest nor the slowest.
    pub fn seconds(&self) -> f64 {
        let mut all: Vec<f64> = self.parts.iter().map(|(bytes, s)| s * GB / (*bytes).max(1) as f64).collect();
        all.sort_by(f64::total_cmp);
        all.get(all.len() / 2).copied().unwrap_or_default()
    }
}

/// The computer, without anything that tells it from others of the same kind.
#[derive(Debug, Clone, Default)]
pub struct Machine {
    pub cpu: String,
    pub memory: u64,
    pub windows: String,
    pub hdd: String,
    pub hdd_size: u64,
    /// Hundredths of the volume that are taken.
    pub full: u64,
    pub ssd: String,
    /// Zero without a cache.
    pub cache: u64,
    pub used: u64,
    pub fast: bool,
}

#[derive(Debug, Clone)]
pub struct Report {
    pub game: Game,
    pub rounds: Vec<Round>,
    pub machine: Machine,
}

impl Report {
    fn seconds(&self, kind: Kind) -> Option<f64> {
        self.rounds.iter().find(|r| r.kind == kind).map(Round::seconds)
    }

    /// How many times quicker the drive is with the cache.
    pub fn gain(&self) -> Option<f64> {
        Some(self.seconds(Kind::Alone)? / self.seconds(Kind::After)?.max(1e-9))
    }

    pub fn title(&self) -> String {
        match self.gain() {
            Some(gain) => format!("{} with {}: {gain:.1} times quicker", self.machine.hdd.trim(), self.machine.ssd.trim()),
            None => format!("{} alone", self.machine.hdd.trim()),
        }
    }

    /// For the page of the window.
    pub fn json(&self) -> serde_json::Value {
        let all: Vec<_> = self.rounds.iter().map(|r| serde_json::json!({ "kind": r.kind, "seconds": r.seconds(), "ssd": r.from_ssd })).collect();
        serde_json::json!({ "type": "report", "game": self.game.name, "gain": self.gain(), "rounds": all, "text": self.markdown() })
    }

    /// To be shown to everyone: no paths, no serial numbers, and names only of games.
    pub fn markdown(&self) -> String {
        let (m, mut t) = (&self.machine, String::from("| reading 1 GB of a game | time | speed |\n|---|---|---|\n"));
        for r in &self.rounds {
            let name = match r.kind {
                Kind::Alone => "hard drive alone",
                Kind::First => "first time with TyreWarmer",
                Kind::After => "from the second time on",
            };
            let s = r.seconds();
            let _ = writeln!(t, "| {name} | {s:.1} s | {:.0} MB/s |", 1024.0 / s.max(1e-9));
        }
        let game = if self.game.known { &self.game.name } else { "not from a store" };
        let _ = write!(t, "\n- game: {game}, {PARTS} parts of {} MB, {AT_ONCE} files at a time\n", self.rounds.first().and_then(|r| r.parts.first()).map_or(0, |p| (p.0 as f64 / GB * 8.0).round() as u64 * 128));
        if let (Some(gain), Some(ssd)) = (self.gain(), self.rounds.last().and_then(|r| r.from_ssd)) {
            let _ = writeln!(t, "- {gain:.1} times quicker, with {ssd}% from the SSD");
        }
        let _ = writeln!(t, "- hard drive: {}, {}, {}% full", m.hdd.trim(), human(m.hdd_size), m.full);
        if m.cache > 0 {
            let _ = writeln!(t, "- cache: {}, {} of cache, {} used, fast writes {}", m.ssd.trim(), human(m.cache), human(m.used), if m.fast { "on" } else { "off" });
        }
        let _ = write!(t, "- PC: {}, {:.0} GB of memory\n- {}, TyreWarmer {}\n", m.cpu.trim(), m.memory as f64 / GB, m.windows, env!("CARGO_PKG_VERSION"));
        t
    }
}

/// Where the numbers of everybody are, with a form that is filled in already. Nothing is sent until
/// its button is pressed there.
pub fn link(title: &str, report: &str) -> String {
    let encoded = |text: &str| {
        text.bytes().fold(String::new(), |mut out, b| {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b.into()),
                _ => drop(write!(out, "%{b:02X}")),
            }
            out
        })
    };
    format!("{NUMBERS}&title={}&report={}", encoded(title), encoded(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn round(kind: Kind, seconds: [f64; 3], from_ssd: Option<u64>) -> Round {
        Round { kind, parts: seconds.map(|s| (GB / 2, s)).to_vec(), from_ssd }
    }

    fn report() -> Report {
        Report {
            game: Game { name: "assettocorsa".into(), folder: r"D:\Mario\steamapps\common\assettocorsa".into(), known: true },
            rounds: vec![round(Kind::Alone, [12.0, 11.0, 30.0], Some(0)), round(Kind::First, [8.0, 7.0, 7.5], Some(3)), round(Kind::After, [2.5, 2.4, 2.6], Some(99))],
            machine: Machine { cpu: "AMD Ryzen 5 2600 Six-Core Processor            ".into(), memory: 16 * GB, windows: "Windows 11 26H2 (28000.1234)".into(), hdd: "ST1000DM010-2EP102".into(), hdd_size: 1000204886016, full: 45, ssd: "AirDisk 256GB SSD".into(), cache: 238 * GB, used: 5 * GB, fast: false },
        }
    }

    #[test]
    fn a_round_is_told_in_seconds_for_each_gigabyte_by_its_middle_part() {
        let r = report();
        assert_eq!(r.rounds.iter().map(Round::seconds).collect::<Vec<_>>(), [24.0, 15.0, 5.0]);
        assert_eq!(r.gain(), Some(4.8));
        let alone = Report { rounds: r.rounds[..1].to_vec(), ..r };
        assert_eq!(alone.gain(), None);
    }

    #[test]
    fn the_report_has_what_is_needed_to_compare() {
        let t = report().markdown();
        for part in ["| hard drive alone | 24.0 s | 43 MB/s |", "| first time with TyreWarmer | 15.0 s | 68 MB/s |", "| from the second time on | 5.0 s | 205 MB/s |", "4.8 times", "99% from the SSD", "assettocorsa", "3 parts of 512 MB", "ST1000DM010-2EP102, 931.5 GB, 45% full", "AirDisk 256GB SSD, 238.0 GB of cache", "AMD Ryzen 5 2600 Six-Core Processor, 16 GB of memory", "Windows 11 26H2", env!("CARGO_PKG_VERSION")] {
            assert!(t.contains(part), "{part} is missing in:\n{t}");
        }
    }

    #[test]
    fn the_report_never_tells_where_files_are_nor_the_name_of_other_folders() {
        let mut r = report();
        assert!(!r.markdown().contains("Mario") && !r.markdown().contains(r"\"), "{}", r.markdown());
        r.game.known = false;
        r.game.name = "Foto del matrimonio".into();
        assert!(!r.markdown().contains("matrimonio"), "{}", r.markdown());
    }

    #[test]
    fn the_link_fills_in_the_form_and_nothing_can_get_out_of_its_place() {
        assert_eq!(link("a&b=c #1", "| x |\n\u{e8}"), format!("{NUMBERS}&title=a%26b%3Dc%20%231&report=%7C%20x%20%7C%0A%C3%A8"));
        let r = report();
        assert_eq!(r.title(), "ST1000DM010-2EP102 with AirDisk 256GB SSD: 4.8 times quicker");
        // Longer addresses are refused.
        assert!(link(&r.title(), &r.markdown()).len() < 4000);
    }

    #[test]
    fn without_the_cache_only_the_drive_is_told() {
        let mut r = report();
        r.rounds.truncate(1);
        r.machine.cache = 0;
        let t = r.markdown();
        assert!(t.contains("| hard drive alone |") && !t.contains("from the second time on") && !t.contains("SSD") && !t.contains("times"), "{t}");
    }

    fn tree(files: &[(&str, usize)]) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("tw-bench-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
        for (f, size) in files {
            let f = root.join(f);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(f, vec![7; *size]).unwrap();
        }
        root
    }

    #[test]
    fn games_are_found_where_stores_put_them_and_come_first() {
        let root = tree(&[("SteamLibrary/steamapps/common/ets2/a", 1), ("SteamLibrary/steamapps/common/acs/a", 1), ("XboxGames/Forza/a", 1), ("F1 24/a", 1), ("$RECYCLE.BIN/x/a", 1), ("System Volume Information/a", 1), ("Windows/a", 1), ("loose.txt", 1)]);
        let g = games(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(g.iter().map(|g| (g.name.as_str(), g.known)).collect::<Vec<_>>(), [("acs", true), ("ets2", true), ("Forza", true), ("F1 24", false)]);
    }

    #[test]
    fn parts_share_no_file_and_are_always_the_same() {
        let files: Vec<File> = (0..2000).map(|i| (PathBuf::from(format!("{i:04}")), 100_000 + i)).collect();
        let parts: Vec<_> = (0..PARTS).map(|p| part_of(&files, p, PARTS, 20 << 20)).collect();
        for p in &parts {
            let total: u64 = p.iter().map(|f| f.1).sum();
            assert!((20 << 20..22 << 20).contains(&total), "{total}");
        }
        let mut names: Vec<_> = parts.iter().flatten().map(|f| &f.0).collect();
        let all = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all, "a file is in two parts");
        assert_eq!(parts[1], part_of(&files, 1, PARTS, 20 << 20));
    }

    #[test]
    fn all_the_files_of_a_part_are_read() {
        let root = tree(&[("a/one", 100_000), ("b/two", 3), ("b/three", 70_000), ("empty", 0)]);
        let mut files = Vec::new();
        walk(&root, &mut files).unwrap();
        let part: Vec<&File> = files.iter().collect();
        let seen = AtomicU64::new(0);
        let read = read(&part, &|n| { seen.fetch_add(n, Relaxed); }, &|| false).unwrap();
        assert_eq!((read.0, seen.load(Relaxed)), (170_003, 170_003));
        assert!(super::read(&part, &|_| (), &|| true).is_err(), "it did not stop");
        fs::remove_dir_all(&root).unwrap();
        assert!(super::read(&part, &|_| (), &|| false).is_err(), "files that cannot be read are not a measurement");
    }
}
