//! What is sent of this computer, only if its user chose to: how the drives go, and where the program
//! failed. No names, no paths, no serial numbers, and no code that links two reports of the same
//! computer. Who receives them refuses anything that is not here: see `collector/`.

use crate::{
    bench::{self, Kind, Machine},
    config::DiskStatus,
};
use serde::Serialize;

/// How many seconds pass between two reports.
pub const EVERY: u64 = 7 * 24 * 3600;
const GB: u64 = 1 << 30;
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Report {
    /// How it goes, once a week.
    Use {
        app: &'static str,
        windows: u32,
        drives: Vec<Drive>,
        /// Files and lines of this program.
        errors: Vec<String>,
    },
    /// A measurement, when the user sends it.
    Speed {
        app: &'static str,
        windows: u32,
        #[serde(flatten)]
        cache: Cache,
        game: Option<String>,
        cpu: String,
        memory_gb: u64,
        alone: f64,
        first: Option<f64>,
        after: f64,
        from_ssd: u64,
    },
}

#[derive(Debug, Serialize)]
pub struct Cache {
    hdd: String,
    hdd_gb: u64,
    ssd: String,
    cache_gb: u64,
    used_gb: u64,
    fast: bool,
}

#[derive(Debug, Serialize)]
pub struct Drive {
    #[serde(flatten)]
    cache: Cache,
    read_gb: u64,
    /// In hundredths, if anything was read.
    from_ssd: Option<u64>,
    damaged: u64,
    ssd_failed: bool,
    stuck: bool,
}

/// Whole gigabytes: the exact size would tell one computer from another.
fn gb(bytes: u64) -> u64 {
    (bytes + GB / 2) / GB
}

fn plain(text: &str, most: usize) -> String {
    text.trim().chars().filter(|c| (' '..='~').contains(c)).take(most).collect()
}

fn cache(m: &Machine) -> Cache {
    Cache { hdd: plain(&m.hdd, 64), hdd_gb: gb(m.hdd_size), ssd: plain(&m.ssd, 64), cache_gb: gb(m.cache), used_gb: gb(m.used), fast: m.fast }
}

impl Report {
    /// `log` is the part written since the last report.
    pub fn usage(windows: u32, drives: &[(DiskStatus, Machine)], log: &str) -> Self {
        let drive = |(d, m): &(DiskStatus, Machine)| {
            let s = d.stats.unwrap_or_default();
            let read = s.ssd_read + s.hdd_read;
            Drive { cache: cache(m), read_gb: gb(read), from_ssd: (s.ssd_read * 100).checked_div(read), damaged: s.damaged, ssd_failed: s.broken, stuck: d.waiting.is_some_and(|w| w.stuck) }
        };
        Report::Use { app: VERSION, windows, drives: drives.iter().take(16).map(drive).collect(), errors: errors(log) }
    }

    /// Nothing without the numbers with the cache.
    pub fn speed(windows: u32, r: &bench::Report) -> Option<Self> {
        let round = |kind| r.rounds.iter().find(|r| r.kind == kind);
        let tenths = |s: f64| (s * 10.0).round() / 10.0;
        let after = round(Kind::After)?;
        Some(Report::Speed {
            app: VERSION,
            windows,
            cache: cache(&r.machine),
            game: r.game.known.then(|| plain(&r.game.name, 80)),
            cpu: plain(&r.machine.cpu, 64),
            memory_gb: gb(r.machine.memory),
            alone: tenths(round(Kind::Alone)?.seconds()),
            first: round(Kind::First).map(|r| tenths(r.seconds())),
            after: tenths(after.seconds()),
            from_ssd: after.from_ssd?,
        })
    }

    pub fn json(&self) -> String {
        serde_json::to_string_pretty(self).expect("plain data")
    }
}

/// Where this program failed, like `cache.rs:123`: not why, because the reason may have names in it.
fn errors(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines().filter(|l| l.contains("internal error: ")) {
        let Some((_, place)) = line.split_once("panicked at ") else { continue };
        let mut place = place.rsplit(['/', '\\']).next().unwrap_or_default().split(':');
        let (Some(file), Some(Ok(number))) = (place.next(), place.next().map(str::parse::<u32>)) else { continue };
        let known = file.strip_suffix(".rs").is_some_and(|f| !f.is_empty() && f.len() <= 40 && f.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
        let place = format!("{file}:{number}");
        if known && number < 1_000_000 && !out.contains(&place) && out.len() < 8 {
            out.push(place);
        }
    }
    out
}

/// The lines of the log after a moment, written as the log does.
pub fn since<'a>(log: &'a str, moment: &str) -> &'a str {
    if moment.is_empty() {
        return log;
    }
    let mut at = 0;
    for line in log.split_inclusive('\n') {
        // The other lines of a message have no date.
        if line.starts_with("20") && line.get(..moment.len()).is_some_and(|l| l > moment) {
            return &log[at..];
        }
        at += line.len();
    }
    ""
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bench::{Game, Round},
        cache::Stats,
    };

    fn machine() -> Machine {
        Machine { cpu: "AMD Ryzen 5 2600 Six-Core Processor            ".into(), memory: 16 * GB - 5000, windows: String::new(), hdd: "ST1000DM010-2EP102".into(), hdd_size: 1000204886016, full: 45, ssd: "AirDisk 256GB SSD".into(), cache: 238 * GB + 77, used: 7 * GB, fast: false }
    }

    fn usage() -> Report {
        let stats = Stats { ssd_read: 58 * GB + GB / 2, hdd_read: 4 * GB, ..Default::default() };
        let d = DiskStatus { letters: "D:".into(), cache: r"S:\TyreWarmer\gpt-482ce5edf2df71508507cc2ef970de93.cache".into(), problem: r"C:\Users\Mario\a.txt".into(), stats: Some(stats), ..Default::default() };
        Report::usage(26300, &[(d, machine())], "2026-12-30 10:00:00 internal error: panicked at crates/tyrewarmer/src/cache.rs:123:9:\nMario's file")
    }

    fn speed() -> bench::Report {
        let round = |kind, s, from_ssd| Round { kind, parts: vec![(GB, s)], from_ssd: Some(from_ssd) };
        bench::Report { game: Game { name: "City Car Driving".into(), folder: r"D:\Mario\City Car Driving".into(), known: true }, rounds: vec![round(Kind::Alone, 26.8123, 0), round(Kind::After, 2.7, 100)], machine: machine() }
    }

    /// Who receives them has a test on the same file.
    #[test]
    fn the_reports_are_those_that_are_accepted() {
        let known: serde_json::Value = serde_json::from_str(&include_str!("../../../collector/examples.json").replace("VERSION", VERSION)).unwrap();
        let ours = serde_json::json!([usage(), Report::speed(26300, &speed()).unwrap()]);
        assert_eq!(ours, known, "\n{ours:#}");
    }

    #[test]
    fn nothing_tells_who_sent_it() {
        let mut s = speed();
        s.game.known = false;
        for r in [usage(), Report::speed(26300, &s).unwrap()] {
            let t = r.json();
            for private in ["Mario", "City", "D:", r"\", "gpt-", "482ce5"] {
                assert!(!t.contains(private), "{private} is in:\n{t}");
            }
        }
    }

    #[test]
    fn errors_are_places_in_this_program() {
        let log = "2026-12-30 10:00:00 internal error: panicked at C:\\Users\\Mario\\.cargo\\slice\\mod.rs:7:1:\n2026-12-30 10:00:01 internal error: panicked at src/cache.rs:9:1:\n2026-12-30 10:00:02 internal error: panicked at src/cache.rs:9:1:\n2026-12-30 10:00:03 D: panicked at Mario.rs:1:1\n2026-12-30 10:00:04 internal error: panicked at Mario Rossi.rs:1:1\n2026-12-30 10:00:05 internal error: panicked at x\n";
        assert_eq!(errors(log), ["mod.rs:7", "cache.rs:9"]);
    }

    #[test]
    fn only_what_is_new_in_the_log_is_read() {
        let log = "2026-12-30 10:00:00 a\r\n2026-12-30 10:00:01 b\r\nmore of b\r\n2026-12-30 10:00:02 c\r\n";
        assert_eq!(since(log, "2026-12-30 10:00:00"), "2026-12-30 10:00:01 b\r\nmore of b\r\n2026-12-30 10:00:02 c\r\n");
        assert_eq!(since(log, "2026-12-30 10:00:02"), "");
        assert_eq!(since(log, ""), log);
    }

    #[test]
    fn a_name_that_is_not_plain_text_does_not_stop_a_report() {
        let mut s = speed();
        s.game.name = "Assetto Corsa® è".repeat(20);
        let Some(Report::Speed { game: Some(game), .. }) = Report::speed(1, &s) else { panic!() };
        assert!(game.is_ascii() && game.len() == 80, "{game}");
    }
}
