//! Which line of the hard drive is in which slot of the SSD, and which slot to reuse next.
//!
//! A *line* is a fixed size piece of the hard drive, a *slot* the space for one on the SSD.

use rustc_hash::FxHashMap;

pub const NONE: u32 = u32::MAX;
/// Entries in one page of the index on the SSD.
pub const PER_PAGE: usize = crate::buf::PAGE / ENTRY;
const ENTRY: usize = 16;

#[derive(Clone)]
struct Slot {
    line: u32,
    /// Seconds, only to restore the order after a restart.
    used: u32,
    sum: u64,
    newer: u32,
    older: u32,
    /// Readers and writers of the data. A pinned slot is never reused.
    pins: u32,
    /// Whether the data was compared with `sum` since the program started.
    verified: bool,
}

pub struct Hit {
    pub slot: u32,
    pub sum: u64,
    pub verified: bool,
}

pub struct Index {
    slots: Vec<Slot>,
    by_line: FxHashMap<u32, u32>,
    free: Vec<u32>,
    newest: u32,
    oldest: u32,
    dirty: Vec<bool>,
}

impl Index {
    pub fn new(slots: u32) -> Self {
        let empty = Slot { line: NONE, used: 0, sum: 0, newer: NONE, older: NONE, pins: 0, verified: false };
        Self {
            slots: vec![empty; slots as usize],
            by_line: FxHashMap::default(),
            free: (0..slots).rev().collect(),
            newest: NONE,
            oldest: NONE,
            dirty: vec![false; (slots as usize).div_ceil(PER_PAGE)],
        }
    }

    pub fn len(&self) -> usize {
        self.by_line.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_line.is_empty()
    }

    pub fn contains(&self, line: u32) -> bool {
        self.by_line.contains_key(&line)
    }

    fn unlink(&mut self, slot: u32) {
        let (newer, older) = (self.slots[slot as usize].newer, self.slots[slot as usize].older);
        match newer {
            NONE => self.newest = older,
            n => self.slots[n as usize].older = older,
        }
        match older {
            NONE => self.oldest = newer,
            o => self.slots[o as usize].newer = newer,
        }
    }

    fn link_newest(&mut self, slot: u32) {
        let old = self.newest;
        let s = &mut self.slots[slot as usize];
        (s.newer, s.older) = (NONE, old);
        match old {
            NONE => self.oldest = slot,
            o => self.slots[o as usize].newer = slot,
        }
        self.newest = slot;
    }

    /// Finds a line and pins its slot: the caller must [`Index::unpin`] it.
    pub fn lookup(&mut self, line: u32, now: u32) -> Option<Hit> {
        let slot = *self.by_line.get(&line)?;
        if self.newest != slot {
            self.unlink(slot);
            self.link_newest(slot);
        }
        let s = &mut self.slots[slot as usize];
        s.used = now;
        s.pins += 1;
        Some(Hit { slot, sum: s.sum, verified: s.verified })
    }

    /// As [`Index::lookup`], but it does not count as a use.
    pub fn peek(&mut self, line: u32) -> Option<Hit> {
        let slot = *self.by_line.get(&line)?;
        let s = &mut self.slots[slot as usize];
        s.pins += 1;
        Some(Hit { slot, sum: s.sum, verified: s.verified })
    }

    pub fn holds(&self, line: u32, slot: u32) -> bool {
        self.by_line.get(&line) == Some(&slot)
    }

    /// The lines that have a copy, in order.
    pub fn lines(&self) -> Vec<u32> {
        let mut all: Vec<u32> = self.by_line.keys().copied().collect();
        all.sort_unstable();
        all
    }

    pub fn unpin(&mut self, slot: u32) {
        let s = &mut self.slots[slot as usize];
        s.pins -= 1;
        if s.pins == 0 && s.line == NONE {
            self.free.push(slot);
        }
    }

    pub fn set_verified(&mut self, slot: u32, line: u32) {
        let s = &mut self.slots[slot as usize];
        s.verified |= s.line == line;
    }

    /// Forgets a line. Whoever pinned the slot can still finish reading it.
    pub fn remove(&mut self, line: u32) {
        if let Some(slot) = self.by_line.remove(&line) {
            self.unlink(slot);
            let s = &mut self.slots[slot as usize];
            (s.line, s.verified) = (NONE, false);
            self.dirty[slot as usize / PER_PAGE] = true;
            if self.slots[slot as usize].pins == 0 {
                self.free.push(slot);
            }
        }
    }

    /// A pinned slot to write a new line to, taken from the least recently used if none is free.
    pub fn allocate(&mut self) -> Option<u32> {
        if self.free.is_empty() {
            let mut slot = self.oldest;
            while slot != NONE && self.slots[slot as usize].pins > 0 {
                slot = self.slots[slot as usize].newer;
            }
            let line = self.slots.get(slot as usize)?.line;
            self.remove(line);
        }
        let slot = self.free.pop()?;
        self.slots[slot as usize].pins = 1;
        Some(slot)
    }

    /// Makes `line` available from an allocated slot whose data has been written, and unpins it.
    pub fn commit(&mut self, slot: u32, line: u32, sum: u64, now: u32) {
        self.remove(line);
        let s = &mut self.slots[slot as usize];
        (s.line, s.sum, s.used, s.verified) = (line, sum, now, true);
        s.pins -= 1;
        self.by_line.insert(line, slot);
        self.link_newest(slot);
        self.dirty[slot as usize / PER_PAGE] = true;
    }

    /// Forgets every line for which `keep` is false.
    pub fn retain(&mut self, keep: impl Fn(u32) -> bool) {
        let drop: Vec<u32> = self.by_line.keys().copied().filter(|l| !keep(*l)).collect();
        for line in drop {
            self.remove(line);
        }
    }

    pub fn pages(&self) -> usize {
        self.dirty.len()
    }

    pub fn mark_all_dirty(&mut self) {
        self.dirty.fill(true);
    }

    pub fn mark_dirty(&mut self, page: usize) {
        self.dirty[page] = true;
    }

    /// The next page at or after `from` that changed since it was last taken, and its content.
    pub fn take_dirty(&mut self, from: usize, page: &mut [u8]) -> Option<usize> {
        let n = from + self.dirty.get(from..)?.iter().position(|d| *d)?;
        self.dirty[n] = false;
        page.fill(0);
        for (s, out) in self.slots[n * PER_PAGE..].iter().zip(page.chunks_exact_mut(ENTRY)) {
            if s.line != NONE {
                out[..4].copy_from_slice(&(s.line + 1).to_le_bytes());
                out[4..8].copy_from_slice(&s.used.to_le_bytes());
                out[8..].copy_from_slice(&s.sum.to_le_bytes());
            }
        }
        Some(n)
    }

    /// Restores the index from its pages. Entries that make no sense or fail `keep` are ignored;
    /// all the others are unverified, so a wrong one costs a read and nothing else.
    pub fn load(slots: u32, pages: &[u8], keep: impl Fn(u32) -> bool) -> Self {
        let mut index = Self::new(slots);
        let mut found = Vec::new();
        for (slot, e) in pages.as_chunks::<ENTRY>().0.iter().take(slots as usize).enumerate() {
            let word = |at: usize| u32::from_le_bytes(e[at..at + 4].try_into().unwrap());
            if word(0) != 0 {
                found.push((word(4), slot as u32, word(0) - 1, u64::from_le_bytes(e[8..].try_into().unwrap())));
            }
        }
        found.sort_unstable();
        let mut taken = vec![false; slots as usize];
        for (used, slot, line, sum) in found {
            if line == NONE || !keep(line) || index.by_line.contains_key(&line) {
                index.dirty[slot as usize / PER_PAGE] = true;
                continue;
            }
            let s = &mut index.slots[slot as usize];
            (s.line, s.sum, s.used) = (line, sum, used);
            index.by_line.insert(line, slot);
            index.link_newest(slot);
            taken[slot as usize] = true;
        }
        index.free = (0..slots).rev().filter(|s| !taken[*s as usize]).collect();
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(i: &mut Index, line: u32) {
        let slot = i.allocate().unwrap();
        i.commit(slot, line, u64::from(line) * 10, line);
    }
    fn dump(i: &mut Index) -> Vec<u8> {
        i.mark_all_dirty();
        let mut all = vec![0; i.pages() * 4096];
        let mut from = 0;
        while let Some(n) = i.take_dirty(from, &mut vec![0; 4096]) {
            i.dirty[n] = true;
            i.take_dirty(n, &mut all[n * 4096..][..4096]);
            from = n + 1;
        }
        all
    }

    #[test]
    fn reuses_the_least_recently_used() {
        let mut i = Index::new(3);
        (1..=3).for_each(|l| put(&mut i, l));
        let hit = i.lookup(1, 9).unwrap();
        i.unpin(hit.slot);
        put(&mut i, 4);
        assert!(i.contains(1) && !i.contains(2) && i.contains(3) && i.contains(4));
        assert_eq!(i.len(), 3);
    }

    #[test]
    fn a_pinned_slot_is_not_reused_even_if_forgotten() {
        let mut i = Index::new(2);
        put(&mut i, 1);
        put(&mut i, 2);
        let one = i.lookup(1, 0).unwrap().slot;
        i.remove(1);
        put(&mut i, 3); // takes the slot of 2, the only one that is not in use
        assert!(i.contains(3) && !i.contains(2));
        let three = i.lookup(3, 0).unwrap().slot;
        assert_ne!(one, three);
        assert!(i.allocate().is_none());
        i.unpin(one);
        assert_eq!(i.allocate(), Some(one));
    }

    #[test]
    fn commit_replaces_an_older_copy() {
        let mut i = Index::new(4);
        put(&mut i, 7);
        let slot = i.allocate().unwrap();
        i.commit(slot, 7, 99, 0);
        assert_eq!((i.len(), i.lookup(7, 0).unwrap().sum), (1, 99));
    }

    #[test]
    fn survives_a_reload_in_order_and_unverified() {
        let mut i = Index::new(300);
        (0..290).for_each(|l| put(&mut i, l));
        let pages = dump(&mut i);
        let mut j = Index::load(300, &pages, |l| l != 5);
        assert_eq!(j.len(), 289);
        let hit = j.lookup(17, 0).unwrap();
        assert_eq!((hit.sum, hit.verified), (170, false));
        for l in 1000..1012 {
            put(&mut j, l); // 11 free slots, then the oldest
        }
        assert!(!j.contains(0) && j.contains(1) && !j.contains(5));
    }

    #[test]
    fn garbage_on_disk_is_harmless() {
        let mut pages = vec![0xff; 4096 * 2];
        pages[16..32].fill(1);
        pages[32..48].fill(1); // the same line twice
        let i = Index::load(400, &pages, |l| l < 0x0200_0000);
        assert_eq!(i.len(), 1);
    }
}
