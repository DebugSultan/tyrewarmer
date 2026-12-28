//! Which part of a file to read from the hard drive for a given request.

/// Transfers to the Cloud Files platform must be aligned to this, except at the end of the file.
pub const ALIGN: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: u64,
    pub end: u64,
}

impl Range {
    pub fn new(start: u64, end: u64) -> Self {
        Self { start, end }
    }
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Grows a requested range to one that is worth a head seek.
///
/// Files up to `whole_file_max` are read entirely: a seek costs as much as reading ~1 MB, so
/// fetching a small file in pieces is never worth it. Larger files are read in blocks of `block`
/// bytes, so that a huge archive only occupies what is really used.
pub fn plan(size: u64, required: Range, whole_file_max: u64, block: u64) -> Range {
    let whole = Range::new(0, size);
    if size <= whole_file_max {
        return whole;
    }
    let block = block.max(ALIGN) / ALIGN * ALIGN;
    let start = required.start.min(size) / block * block;
    let end = required.end.min(size).div_ceil(block).saturating_mul(block).min(size);
    Range::new(start, end)
}

/// Parts of `wanted` that are not in `present` (sorted, non overlapping), aligned to [`ALIGN`].
pub fn missing(wanted: Range, present: &[Range], size: u64) -> Vec<Range> {
    let mut out: Vec<Range> = Vec::new();
    let mut pos = wanted.start;
    let mut push = |a: u64, b: u64| {
        let r = Range::new(a / ALIGN * ALIGN, b.div_ceil(ALIGN).saturating_mul(ALIGN).min(size));
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ if !r.is_empty() => out.push(r),
            _ => {}
        }
    };
    for p in present.iter().filter(|p| p.end > wanted.start && p.start < wanted.end) {
        if p.start > pos {
            push(pos, p.start);
        }
        pos = pos.max(p.end);
    }
    if pos < wanted.end {
        push(pos, wanted.end);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    const MB: u64 = 1 << 20;

    #[test]
    fn small_files_are_read_whole() {
        assert_eq!(plan(10 * MB + 5, Range::new(4096, 8192), 64 * MB, 4 * MB), Range::new(0, 10 * MB + 5));
        assert_eq!(plan(0, Range::new(0, 0), 64 * MB, 4 * MB), Range::new(0, 0));
    }

    #[test]
    fn large_files_are_read_in_blocks() {
        let size = 1000 * MB + 5;
        assert_eq!(plan(size, Range::new(9 * MB, 9 * MB + 4096), 64 * MB, 4 * MB), Range::new(8 * MB, 12 * MB));
        assert_eq!(plan(size, Range::new(8 * MB, 12 * MB), 64 * MB, 4 * MB), Range::new(8 * MB, 12 * MB));
        assert_eq!(plan(size, Range::new(1000 * MB, size), 64 * MB, 4 * MB), Range::new(1000 * MB, size));
    }

    #[test]
    fn plan_always_covers_the_request_and_stays_aligned() {
        let size = 300 * MB + 1234;
        for start in (0..size).step_by((7 * MB + 4096) as usize) {
            for len in [4096, 65536, 9 * MB] {
                let req = Range::new(start / ALIGN * ALIGN, (start / ALIGN * ALIGN + len).min(size));
                let p = plan(size, req, 64 * MB, 3 * MB + 100);
                assert!(p.start <= req.start && p.end >= req.end && p.end <= size, "{req:?} -> {p:?}");
                assert!(p.start % ALIGN == 0 && (p.end % ALIGN == 0 || p.end == size));
            }
        }
    }

    #[test]
    fn missing_skips_what_is_already_there() {
        let size = 100_000;
        let r = Range::new;
        assert_eq!(missing(r(0, size), &[], size), vec![r(0, size)]);
        assert_eq!(missing(r(0, size), &[r(0, size)], size), vec![]);
        assert_eq!(missing(r(0, 40960), &[r(8192, 16384)], size), vec![r(0, 8192), r(16384, 40960)]);
        assert_eq!(missing(r(8192, 16384), &[r(0, 12288)], size), vec![r(12288, 16384)]);
        assert_eq!(missing(r(0, 4096), &[r(8192, 16384)], size), vec![r(0, 4096)]);
    }
}
