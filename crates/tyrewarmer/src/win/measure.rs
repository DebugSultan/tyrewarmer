//! Measures a game on a real drive: see [`crate::bench`].

use super::{
    drive::{space, Drive, Volume},
    error, install, pipe, registry,
};
use crate::{
    bench::{self, games, part_of, read, walk, File, Game, Kind, Machine, Report, Round, PART, PARTS},
    cache::Stats,
    config::{Answer, DiskStatus, Request},
};
use std::{
    fs, io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{channel, RecvTimeoutError, Sender},
    },
    thread::JoinHandle,
    time::Duration,
};
use windows::{
    Wdk::System::Threading::{ProcessIoPriority, PROCESSINFOCLASS},
    Win32::{
        Foundation::{HANDLE, NTSTATUS},
        Storage::FileSystem::FILE_FLAG_NO_BUFFERING,
        System::{
            SystemInformation::*,
            Threading::{GetCurrentProcess, SetPriorityClass, NORMAL_PRIORITY_CLASS},
        },
    },
};

/// A game smaller than this says little.
const LEAST: u64 = 384 << 20;

/// The one with this letter among those we make quicker.
fn ours(letter: &str) -> io::Result<Option<DiskStatus>> {
    if !install::installed() || !install::running() {
        return Ok(None);
    }
    match pipe::ask_from_window(&Request::Status, Duration::from_secs(5))? {
        Answer::Status(s) => Ok(s.into_iter().find(|d| d.letters.split(' ').any(|l| l == letter))),
        _ => Err(error("the service gave a wrong answer")),
    }
}

fn stats(letter: &str) -> io::Result<Stats> {
    ours(letter)?.and_then(|d| d.stats).ok_or_else(|| error(format!("{letter} is not working now")))
}

/// While it exists the hard drive is read alone.
struct Rest {
    letter: String,
    end: Option<(Sender<()>, JoinHandle<()>)>,
}

impl Rest {
    fn ask(letter: &str, seconds: u64) -> io::Result<()> {
        match pipe::ask_from_window(&Request::Rest { letter: letter.into(), seconds }, Duration::from_secs(5))? {
            Answer::Failed(why) => Err(error(why)),
            _ => Ok(()),
        }
    }

    fn start(letter: &str) -> io::Result<Self> {
        Self::ask(letter, 60)?;
        let ((end, ended), l) = (channel(), letter.to_string());
        let thread = std::thread::spawn(move || {
            while ended.recv_timeout(Duration::from_secs(15)) == Err(RecvTimeoutError::Timeout) {
                let _ = Self::ask(&l, 60);
            }
        });
        Ok(Self { letter: letter.into(), end: Some((end, thread)) })
    }
}

impl Drop for Rest {
    fn drop(&mut self) {
        if let Some((end, thread)) = self.end.take() {
            drop(end);
            let _ = thread.join();
        }
        let _ = Self::ask(&self.letter, 0);
    }
}

windows::core::link!("ntdll.dll" "system" fn NtSetInformationProcess(process: HANDLE, what: PROCESSINFOCLASS, value: *const core::ffi::c_void, size: u32) -> NTSTATUS);

/// Reads as a game does, even if who started this program gave it less right to the disk: the numbers
/// would be of another drive.
fn hurry() {
    let normal = 2u32;
    // SAFETY: plain calls on this process, with a value of four bytes as stated.
    unsafe {
        let me = GetCurrentProcess();
        let _ = SetPriorityClass(me, NORMAL_PRIORITY_CLASS);
        let _ = NtSetInformationProcess(me, ProcessIoPriority, (&raw const normal).cast(), 4);
    }
}

/// Windows drops what it has in memory of a file when someone wants to read it without that.
fn forget(part: &[&File]) {
    for (path, _) in part {
        let _ = fs::File::options().read(true).custom_flags(FILE_FLAG_NO_BUFFERING.0).open(path);
    }
}

/// The games on a drive: their place in the list is a way to choose one.
pub fn list(letter: &str) -> Vec<Game> {
    games(Path::new(&format!(r"{letter}\")))
}

/// The game to read, and its files. `which` is its place in the list, or a folder.
fn choose(root: &Path, which: Option<&str>, most: u64) -> io::Result<(Game, Vec<File>)> {
    let all = games(root);
    let files = |g: &Game| {
        let mut f = Vec::new();
        walk(&g.folder, &mut f).map(|()| f)
    };
    let bytes = |f: &[File]| f.iter().map(|f| f.1).sum::<u64>();
    if let Some(which) = which {
        let game = match which.parse::<usize>() {
            Ok(n) => all.into_iter().nth(n.wrapping_sub(1)).ok_or_else(|| error(format!("there is no game number {n}")))?,
            Err(_) => {
                let folder = PathBuf::from(which);
                all.into_iter().find(|g| g.folder == folder).unwrap_or_else(|| Game { name: folder.file_name().unwrap_or_default().to_string_lossy().into_owned(), folder, known: false })
            }
        };
        let f = files(&game)?;
        return if bytes(&f) < LEAST { Err(error(format!("{} is too small: choose a game of at least {}", game.name, crate::sizing::human(LEAST)))) } else { Ok((game, f)) };
    }
    let mut largest: Option<(Game, Vec<File>)> = None;
    for g in all {
        // Not all the folders can be read.
        let Ok(f) = files(&g) else { continue };
        let n = bytes(&f);
        if n > largest.as_ref().map_or(LEAST, |l| bytes(&l.1)) {
            largest = Some((g, f));
        }
        if n >= most {
            break;
        }
    }
    largest.ok_or_else(|| error(format!("there is no game of at least {} on {}", crate::sizing::human(LEAST), root.display())))
}

/// The computer that makes `letter` quicker, or not.
pub fn machine(letter: &str, disk: Option<&DiskStatus>) -> io::Result<Machine> {
    let mut m = Machine::default();
    let drive = |letter: &str| Drive::get(*Volume::with_letter(letter)?.drives.first().ok_or_else(|| error("no drive"))?);
    let root = format!(r"{letter}\");
    if let Ok((free, total)) = space(&root) {
        m.full = 100 - (free * 100).checked_div(total).unwrap_or(0);
    }
    match disk {
        Some(d) => {
            (m.hdd, m.hdd_size) = (d.model.clone(), d.size);
            m.ssd = d.cache.get(..2).and_then(|l| drive(l).ok()).map(|d| d.model).unwrap_or_default();
            if let Some(s) = d.stats {
                (m.cache, m.used) = (s.capacity, s.used);
            }
            m.fast = d.waiting.is_some();
        }
        None => {
            let d = drive(letter)?;
            if d.rotates == Some(false) {
                return Err(error(format!("{letter} is an SSD already")));
            }
            (m.hdd, m.hdd_size) = (d.model, d.size);
        }
    }
    let of = |key, value| registry(key, value).pop().unwrap_or_default();
    m.cpu = of(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString");
    const VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    // The name there is that of Windows 10 even on 11.
    m.windows = format!("Windows {} {} ({})", if of(VERSION, "CurrentBuild").parse::<u32>().is_ok_and(|b| b < 22000) { 10 } else { 11 }, of(VERSION, "DisplayVersion"), of(VERSION, "CurrentBuild"));
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: the structure says how long it is.
    if unsafe { GlobalMemoryStatusEx(&mut memory) }.is_ok() {
        m.memory = memory.ullTotalPhys;
    }
    Ok(m)
}

/// Reads parts of a game on `letter`, and tells how much is done, in hundredths.
pub fn run(letter: &str, which: Option<&str>, say: &(dyn Fn(u64) + Sync), stop: &(dyn Fn() -> bool + Sync)) -> io::Result<Report> {
    let letter = format!("{}:", letter.trim_end_matches(['\\', ':']).to_uppercase());
    hurry();
    let mut disk = ours(&letter)?;
    // It was just turned on.
    for _ in 0..60 {
        if disk.as_ref().is_none_or(|d| d.problem != "starting") || stop() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
        disk = ours(&letter)?;
    }
    let mut machine = machine(&letter, disk.as_ref())?;
    if let Some(d) = &disk {
        let s = d.stats.ok_or_else(|| error(format!("{letter} is not working now: {}", d.problem)))?;
        if s.broken {
            return Err(error("the SSD failed: there is nothing to measure"));
        }
    }
    // What is read must stay in the cache, without taking the place of too much else.
    let part = if disk.is_some() { PART.min(machine.cache / 8) } else { PART };
    let (game, files) = choose(Path::new(&format!(r"{letter}\")), which, part * PARTS as u64)?;
    let parts: Vec<Vec<&File>> = (0..PARTS).map(|p| part_of(&files, p, PARTS, part)).filter(|p| !p.is_empty()).collect();
    let kinds: &[Kind] = if disk.is_some() { &[Kind::Alone, Kind::First, Kind::After] } else { &[Kind::Alone] };

    // Until the cache is measured too, nothing of this may be copied.
    let mut rest = disk.is_some().then(|| Rest::start(&letter)).transpose()?;
    // The antivirus reads what it sees for the first time: not while the time is taken.
    for (path, _) in parts.iter().flatten() {
        if stop() {
            return Err(error("stopped"));
        }
        fs::File::open(path).and_then(|mut f| io::Read::read(&mut f, &mut [0; 1]))?;
    }

    let whole = parts.iter().flatten().map(|f| f.1.min(bench::PIECE)).sum::<u64>() * kinds.len() as u64;
    let (done, told) = (AtomicU64::new(0), AtomicU64::new(0));
    let seen = |n: u64| {
        let now = ((done.fetch_add(n, Relaxed) + n) * 100).checked_div(whole).unwrap_or(0).min(100);
        if told.fetch_max(now, Relaxed) < now {
            say(now);
        }
    };
    let (mut rounds, mut new) = (Vec::new(), false);
    for &kind in kinds {
        if kind != Kind::Alone {
            rest = None;
        }
        let before = disk.is_some().then(|| stats(&letter)).transpose()?;
        let mut times = Vec::new();
        for p in &parts {
            forget(p);
            times.push(read(p, &seen, stop)?);
        }
        let mut from_ssd = None;
        if let Some(b) = before {
            let a = stats(&letter)?;
            let (ssd, all) = (a.ssd_read.saturating_sub(b.ssd_read), (a.ssd_read + a.hdd_read).saturating_sub(b.ssd_read + b.hdd_read));
            if all < times.iter().map(|t: &(u64, f64)| t.0).sum::<u64>() / 10 * 9 {
                return Err(error("Windows had a part of the game in memory, and the numbers would be wrong. Close the game, or restart the computer, and try again"));
            }
            from_ssd = (ssd * 100).checked_div(all);
        }
        if let (Kind::First, Some(b)) = (kind, before) {
            // What was read is still on its way to the SSD.
            let mut last = b.stored;
            for _ in 0..60 {
                std::thread::sleep(Duration::from_secs(1));
                let now = stats(&letter)?.stored;
                if now == last {
                    break;
                }
                last = now;
            }
            // Otherwise they were copied some other day.
            new = (last - b.stored) >= times.iter().map(|t| t.0).sum::<u64>() / 10 * 9;
        }
        rounds.push(Round { kind, parts: times, from_ssd });
    }
    drop(rest);
    rounds.retain(|r| r.kind != Kind::First || new);
    if let Some(s) = ours(&letter)?.and_then(|d| d.stats) {
        machine.used = s.used;
    }
    Ok(Report { game, rounds, machine })
}
