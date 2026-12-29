//! How much SSD a hard drive needs.

const GB: u64 = 1 << 30;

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

/// Most that may be taken from the SSD Windows runs from: a quarter of it.
pub fn most_on_system_disk(ssd: u64) -> u64 {
    ssd / 4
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
