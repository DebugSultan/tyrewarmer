//! Which files give their space back when the SSD fills up.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate<Id> {
    pub id: Id,
    /// Space the file occupies on the SSD.
    pub bytes: u64,
    /// Last time it was opened by a program, or prefetched if nobody opened it. Seconds.
    pub last_use: u64,
    /// Whether a program ever opened it since it was copied.
    pub used: bool,
}

/// A prefetched file is given this long to prove useful before it is the first to go.
pub const PREFETCH_GRACE: u64 = 15 * 60;

/// Files to free, in order, to recover at least `need` bytes: wrong guesses of the prefetch first,
/// then the least recently used. The caller must leave out modified and pinned files.
pub fn select<Id>(mut files: Vec<Candidate<Id>>, need: u64, now: u64) -> Vec<Candidate<Id>> {
    files.retain(|f| f.bytes > 0);
    files.sort_by_key(|f| (f.used || f.last_use + PREFETCH_GRACE > now, f.last_use));
    let mut freed = 0;
    let enough = files.iter().position(|f| {
        freed += f.bytes;
        freed >= need
    });
    files.truncate(if need == 0 { 0 } else { enough.map_or(files.len(), |last| last + 1) });
    files
}

/// How much to free. Nothing until `used` passes `limit`, or the disk has less than `reserve`
/// free; then 5% more than needed, so that the next request does not have to free again.
pub fn needed(used: u64, limit: u64, disk_free: u64, reserve: u64, incoming: u64) -> u64 {
    let over = (used + incoming).saturating_sub(limit).max((reserve + incoming).saturating_sub(disk_free));
    if over == 0 {
        0
    } else {
        over + limit / 20
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(id: &'static str, bytes: u64, last_use: u64, used: bool) -> Candidate<&'static str> {
        Candidate { id, bytes, last_use, used }
    }
    fn ids(v: Vec<Candidate<&'static str>>) -> Vec<&'static str> {
        v.into_iter().map(|c| c.id).collect()
    }

    #[test]
    fn least_recently_used_goes_first_and_only_as_needed() {
        let files = vec![c("new", 10, 300, true), c("old", 10, 100, true), c("mid", 10, 200, true)];
        assert_eq!(ids(select(files.clone(), 10, 400)), ["old"]);
        assert_eq!(ids(select(files.clone(), 11, 400)), ["old", "mid"]);
        assert_eq!(ids(select(files.clone(), 999, 400)), ["old", "mid", "new"]);
        assert!(select(files, 0, 400).is_empty());
    }

    #[test]
    fn unused_prefetch_goes_before_used_files_but_not_right_away() {
        let now = 100_000;
        let files = vec![c("used", 10, 1, true), c("wrong guess", 10, now - PREFETCH_GRACE, false), c("just prefetched", 10, now, false)];
        assert_eq!(ids(select(files, 30, now)), ["wrong guess", "used", "just prefetched"]);
    }

    #[test]
    fn files_without_data_are_never_chosen() {
        assert!(select(vec![c("empty", 0, 0, true)], 10, 1).is_empty());
    }

    #[test]
    fn needed_covers_both_limits() {
        assert_eq!(needed(50, 100, 1000, 10, 50), 0);
        assert_eq!(needed(50, 100, 1000, 10, 51), 1 + 5);
        assert_eq!(needed(0, 1000, 30, 20, 15), 5 + 50);
    }
}
