//! How much SSD a hard drive needs.

const GB: u64 = 1 << 30;
/// Left free on the volume of the copies, so that Windows and programs do not suffer. On an SSD of
/// its own there is nothing else to leave room for.
const SPARE: u64 = 10 * GB;

/// What a drive needs, in GB, from the simulation in `examples/sizing.rs`.
pub struct Advice {
    /// Below this, one game does not even fit and the cache only wears the SSD out.
    pub least: u64,
    /// Beyond this, twice the SSD adds about two points or less to the share of data read from it.
    pub best: u64,
    /// Beyond this, more SSD gives nothing.
    pub most: u64,
}

pub fn advice(hdd: u64) -> Advice {
    // How much one plays in a few weeks does not grow with the drive: from 1 TB on, neither does
    // the cache.
    if hdd < 700_000_000_000 {
        Advice { least: 32, best: 64, most: 128 }
    } else {
        Advice { least: 64, best: 256, most: 512 }
    }
}

/// The size with the best return for a drive of `hdd` bytes.
pub fn recommended(hdd: u64) -> u64 {
    advice(hdd).best * GB
}

/// How much of an SSD the cache may take, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Room {
    /// What is taken if nobody says otherwise.
    pub good: u64,
    /// Beyond this it is refused.
    pub most: u64,
}

/// `ssd` and `free` are the size of the SSD and the free part of the volume; `system` if Windows runs
/// from it.
pub fn room(hdd: u64, ssd: u64, free: u64, system: bool) -> Room {
    let most = free.saturating_sub(if system { SPARE } else { SPARE / 40 }) >> 20 << 20;
    // Windows needs the rest more than the cache does, and both wear the SSD.
    let share = if system { ssd / 4 } else { u64::MAX };
    Room { good: recommended(hdd).min(share).min(most) >> 20 << 20, most }
}

pub fn human(bytes: u64) -> String {
    match bytes {
        0..=0xfffff => format!("{} KB", bytes >> 10),
        0x10_0000..=0x3fff_ffff => format!("{} MB", bytes >> 20),
        _ => format!("{:.1} GB", bytes as f64 / GB as f64),
    }
}

/// `32G`, `500M` or a plain number of GB.
pub fn parse(s: &str) -> Option<u64> {
    let s = s.trim().to_uppercase();
    let s = s.trim_end_matches('B').trim_end();
    let (n, unit) = match s.strip_suffix(['G', 'M', 'T']) {
        Some(n) => (n, s.as_bytes()[s.len() - 1]),
        None => (s, b'G'),
    };
    n.trim().parse::<u64>().ok()?.checked_mul(match unit {
        b'M' => 1 << 20,
        b'T' => 1 << 40,
        _ => GB,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ssd_of_its_own_can_be_filled() {
        let r = room(1000 * GB, 128 * GB, 120 * GB, false);
        assert_eq!((r.good, r.most), (120 * GB - SPARE / 40, 120 * GB - SPARE / 40));
        // More than what helps is taken only if asked for.
        let r = room(1000 * GB, 1000 * GB, 990 * GB, false);
        assert_eq!((r.good, r.most), (256 * GB, 990 * GB - SPARE / 40));
    }

    #[test]
    fn on_the_ssd_of_windows_a_quarter_is_suggested_and_more_is_possible() {
        let r = room(1000 * GB, 500 * GB, 400 * GB, true);
        assert_eq!((r.good, r.most), (125 * GB, 390 * GB));
        let r = room(1000 * GB, 2000 * GB, 1500 * GB, true);
        assert_eq!((r.good, r.most), (256 * GB, 1490 * GB), "on a large one what helps is less than a quarter");
        let r = room(1000 * GB, 500 * GB, 60 * GB, true);
        assert_eq!((r.good, r.most), (50 * GB, 50 * GB), "Windows keeps some free room");
        let r = room(1000 * GB, 500 * GB, 5 * GB, true);
        assert_eq!((r.good, r.most), (0, 0));
    }

    #[test]
    fn sizes_are_whole_mebibytes() {
        let r = room(1000 * GB, 500 * GB + 4096, 100 * GB + 12345, false);
        assert_eq!((r.good % (1 << 20), r.most % (1 << 20)), (0, 0));
    }

    #[test]
    fn reads_sizes() {
        assert_eq!(parse("32G"), Some(32 * GB));
        assert_eq!(parse(" 32 gb"), Some(32 * GB));
        assert_eq!(parse("500M"), Some(500 << 20));
        assert_eq!(parse("1T"), Some(1024 * GB));
        assert_eq!(parse("64"), Some(64 * GB));
        for bad in ["", "G", "-1", "1.5G", "99999999999999999999", "99999999T"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }
}
