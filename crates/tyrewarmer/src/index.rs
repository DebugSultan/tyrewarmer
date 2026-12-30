//! Which line of the hard drive is in which slot of the SSD, and which slot to reuse next.
//!
//! A *line* is a fixed size piece of the hard drive, a *slot* the space for one on the SSD.
//!
//! What was used once is not worth much: an antivirus, the check of a game or a copy pass over
//! everything, once. So the lines used again, some time later, are *kept* apart, and the others
//! compete among themselves for what is left, which is never less than a quarter of the SSD.
//!
//! When the SSD is small a line may lose its slot before its second use. So the lines lost not long
//! ago are remembered, and if one is needed again it is kept at once. `examples/sizing.rs` compares
//! rules: against the plain least recently used, this one is worth 8 points more when something
//! passes over the drive now and then, and about the same when nothing does.

use rustc_hash::FxHashMap;
use std::collections::BTreeSet;

pub const NONE: u32 = u32::MAX;
/// Entries in one page of the index on the SSD.
pub const PER_PAGE: usize = crate::buf::PAGE / ENTRY;
const ENTRY: usize = 16;
/// Set in an entry on the SSD, next to the line, if the line is kept.
const KEPT: u32 = 1 << 31;
/// Lines that can be told apart.
pub const MOST_LINES: u32 = KEPT - 1;
/// Seconds between two uses for the second to count: shorter ones are parts of the same reading.
const LATER: u32 = 600;
/// Part of the slots that lines used once can always have.
const ONCE: usize = 4;
/// Size of one lost line on the SSD.
const LOST: usize = 8;
/// Places where a lost line can be: the oldest there is forgotten.
const GROUP: usize = 4;

#[derive(Clone)]
struct Slot {
    line: u32,
    /// Seconds: when it was used last if it is kept, otherwise when it was read from the drive.
    used: u32,
    kept: bool,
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
    /// The slots from here on are lent to something else.
    usable: u32,
    free: BTreeSet<u32>,
    /// Where to look for the next free slot: what is written together stays together.
    next: u32,
    /// Lines used once, and lines that are kept.
    lists: [List; 2],
    /// Lines that lost their slot, in groups that depend on the line, with what `losses` was.
    /// It is only a hint: a wrong one keeps a line that is not worth it.
    lost: Vec<(u32, u32)>,
    /// How many lines lost their slot until now.
    losses: u32,
    dirty: Vec<bool>,
}

/// Slots from the most to the least recently used.
#[derive(Clone, Copy)]
struct List {
    newest: u32,
    oldest: u32,
    len: u32,
}

impl Index {
    pub fn new(slots: u32) -> Self {
        let empty = Slot { line: NONE, used: 0, kept: false, sum: 0, newer: NONE, older: NONE, pins: 0, verified: false };
        Self {
            slots: vec![empty; slots as usize],
            by_line: FxHashMap::default(),
            usable: slots,
            free: (0..slots).collect(),
            next: 0,
            lists: [List { newest: NONE, oldest: NONE, len: 0 }; 2],
            lost: vec![(NONE, 0); Self::lost_len(slots) / LOST],
            losses: 0,
            dirty: vec![false; (slots as usize).div_ceil(PER_PAGE)],
        }
    }

    pub fn len(&self) -> usize {
        self.by_line.len()
    }

    pub fn slots(&self) -> u32 {
        self.slots.len() as u32
    }

    pub fn usable(&self) -> u32 {
        self.usable
    }

    /// Lends the slots from `usable` on, forgetting what they have, or takes them back.
    pub fn lend(&mut self, usable: u32) {
        let (before, usable) = (self.usable, usable.min(self.slots()));
        self.usable = usable;
        for slot in self.usable..self.slots() {
            match self.slots[slot as usize].line {
                NONE => {}
                line => self.remove(line),
            }
        }
        self.free.retain(|s| *s < self.usable);
        let back = (before..self.usable).filter(|s| self.slots[*s as usize].line == NONE && self.slots[*s as usize].pins == 0);
        self.free.extend(back);
    }

    /// Whether someone is still using a slot that was lent.
    pub fn lent_in_use(&self) -> bool {
        self.slots[self.usable as usize..].iter().any(|s| s.pins > 0)
    }

    pub fn is_empty(&self) -> bool {
        self.by_line.is_empty()
    }

    pub fn contains(&self, line: u32) -> bool {
        self.by_line.contains_key(&line)
    }

    fn unlink(&mut self, slot: u32) {
        let s = &self.slots[slot as usize];
        let (newer, older, list) = (s.newer, s.older, usize::from(s.kept));
        self.lists[list].len -= 1;
        match newer {
            NONE => self.lists[list].newest = older,
            n => self.slots[n as usize].older = older,
        }
        match older {
            NONE => self.lists[list].oldest = newer,
            o => self.slots[o as usize].newer = newer,
        }
    }

    fn link_newest(&mut self, slot: u32) {
        let s = &mut self.slots[slot as usize];
        let list = &mut self.lists[usize::from(s.kept)];
        (s.newer, s.older) = (NONE, list.newest);
        list.len += 1;
        match std::mem::replace(&mut list.newest, slot) {
            NONE => list.oldest = slot,
            o => self.slots[o as usize].newer = slot,
        }
    }

    /// Finds a line and pins its slot: the caller must [`Index::unpin`] it.
    pub fn lookup(&mut self, line: u32, now: u32) -> Option<Hit> {
        let slot = *self.by_line.get(&line)?;
        let s = &self.slots[slot as usize];
        let again = !s.kept && now.saturating_sub(s.used) >= LATER;
        if again || self.lists[usize::from(s.kept)].newest != slot {
            self.unlink(slot);
            self.slots[slot as usize].kept |= again;
            self.link_newest(slot);
        }
        // Written down at the first change only: the order in between is not worth the writes.
        self.dirty[slot as usize / PER_PAGE] |= again;
        let s = &mut self.slots[slot as usize];
        // The clock may have been set back.
        s.used = if s.kept { now } else { s.used.min(now) };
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
        if s.pins == 0 && s.line == NONE && slot < self.usable {
            self.free.insert(slot);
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
            (s.line, s.kept, s.verified) = (NONE, false, false);
            self.dirty[slot as usize / PER_PAGE] = true;
            if self.slots[slot as usize].pins == 0 && slot < self.usable {
                self.free.insert(slot);
            }
        }
    }

    /// Where a lost line can be.
    fn places(&self, line: u32) -> std::ops::Range<usize> {
        let groups = self.lost.len() / GROUP;
        let n = ((u64::from(line.wrapping_mul(0x9e37_79b1)) * groups as u64) >> 32) as usize;
        n * GROUP..(n + 1) * GROUP
    }

    fn lose(&mut self, line: u32) {
        self.losses = self.losses.wrapping_add(1);
        let (now, places) = (self.losses, self.places(line));
        let forgotten = self.lost[places].iter_mut().max_by_key(|(l, when)| (*l == NONE || *l == line, now.wrapping_sub(*when)));
        *forgotten.unwrap() = (line, now);
    }

    /// Whether a line lost its slot so recently that it would still have it, if the lines used once
    /// had the whole SSD. Otherwise new habits could not take the place of the old ones.
    fn was_lost(&self, line: u32) -> bool {
        let reach = self.usable as usize - self.usable as usize / ONCE;
        self.lost[self.places(line)].iter().any(|(l, when)| *l == line && self.losses.wrapping_sub(*when) as usize <= reach)
    }

    /// Bytes that the lost lines take on the SSD.
    pub fn lost_len(slots: u32) -> usize {
        ((slots as usize).next_power_of_two() * LOST).next_multiple_of(crate::buf::PAGE)
    }

    pub fn save_lost(&self, out: &mut [u8]) {
        out.fill(0);
        for ((line, when), out) in self.lost.iter().zip(out.as_chunks_mut::<LOST>().0) {
            out[..4].copy_from_slice(&line.wrapping_add(1).to_le_bytes());
            out[4..].copy_from_slice(&when.to_le_bytes());
        }
    }

    pub fn load_lost(&mut self, from: &[u8]) {
        for (l, e) in self.lost.iter_mut().zip(from.as_chunks::<LOST>().0) {
            let word = |at: usize| u32::from_le_bytes(e[at..at + 4].try_into().unwrap());
            *l = (word(0).wrapping_sub(1), word(4));
        }
        self.losses = self.lost.iter().filter(|l| l.0 != NONE).map(|l| l.1).max().unwrap_or(0);
    }

    /// The least recently used slot of a list that is not pinned.
    fn oldest(&self, list: usize) -> Option<u32> {
        let mut slot = self.lists[list].oldest;
        while slot != NONE && self.slots[slot as usize].pins > 0 {
            slot = self.slots[slot as usize].newer;
        }
        (slot != NONE).then_some(slot)
    }

    /// A pinned slot to write a new line to. If none is free, one is taken from the lines used once,
    /// unless they are few already.
    pub fn allocate(&mut self) -> Option<u32> {
        if self.free.is_empty() {
            let first = usize::from(self.lists[0].len <= self.usable / ONCE as u32);
            let slot = self.oldest(first).or_else(|| self.oldest(1 - first))?;
            let line = self.slots[slot as usize].line;
            self.lose(line);
            self.remove(line);
        }
        let slot = *self.free.range(self.next..).next().or_else(|| self.free.first())?;
        self.free.remove(&slot);
        self.next = slot + 1;
        self.slots[slot as usize].pins = 1;
        Some(slot)
    }

    /// Makes `line` available from an allocated slot whose data has been written, and unpins it.
    pub fn commit(&mut self, slot: u32, line: u32, sum: u64, now: u32) {
        self.remove(line);
        let kept = self.was_lost(line);
        let s = &mut self.slots[slot as usize];
        (s.line, s.sum, s.used, s.kept, s.verified) = (line, sum, now, kept, true);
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

    /// Forgets everything, also what was lost. Whoever pinned a slot can still finish reading it.
    pub fn clear(&mut self) {
        self.retain(|_| false);
        self.lost.fill((NONE, 0));
        self.next = 0;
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
                out[..4].copy_from_slice(&((s.line + 1) | if s.kept { KEPT } else { 0 }).to_le_bytes());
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
            if word(0) & !KEPT != 0 {
                found.push((word(4), slot as u32, (word(0) & !KEPT) - 1, word(0) & KEPT != 0, u64::from_le_bytes(e[8..].try_into().unwrap())));
            }
        }
        found.sort_unstable();
        let mut taken = vec![false; slots as usize];
        for (used, slot, line, kept, sum) in found {
            if !keep(line) || index.by_line.contains_key(&line) {
                index.dirty[slot as usize / PER_PAGE] = true;
                continue;
            }
            let s = &mut index.slots[slot as usize];
            (s.line, s.sum, s.used, s.kept) = (line, sum, used, kept);
            index.by_line.insert(line, slot);
            index.link_newest(slot);
            taken[slot as usize] = true;
        }
        index.free = (0..slots).filter(|s| !taken[*s as usize]).collect();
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

    fn use_at(i: &mut Index, line: u32, now: u32) -> bool {
        match i.lookup(line, now) {
            Some(hit) => i.unpin(hit.slot),
            None => {
                let slot = i.allocate().unwrap();
                i.commit(slot, line, 0, now);
                return false;
            }
        }
        true
    }

    #[test]
    fn passing_over_everything_does_not_drop_what_is_used_again() {
        let mut i = Index::new(100);
        (0..60).for_each(|l| assert!(!use_at(&mut i, l, 0)));
        (0..60).for_each(|l| assert!(use_at(&mut i, l, LATER)));
        // Each line more than once, as who reads a little at a time does.
        (1000..5000).for_each(|l| (0..3).for_each(|n| assert_eq!(use_at(&mut i, l, LATER + n), n > 0)));
        assert!((0..60).all(|l| i.contains(l)));
        // What was used again only at once was not kept: the last ones are there, and only those.
        assert!((4960..5000).all(|l| i.contains(l)) && i.len() == 100);
    }

    #[test]
    fn new_habits_replace_the_old_ones() {
        let mut i = Index::new(100);
        for n in 0..3 {
            (0..90).for_each(|l| _ = use_at(&mut i, l, n * LATER));
        }
        for n in 3..10 {
            (200..290).for_each(|l| _ = use_at(&mut i, l, n * LATER));
        }
        let left = (200..290).filter(|l| i.contains(*l)).count();
        assert!(left >= 85, "{left} of 90");
    }

    #[test]
    fn what_was_lost_and_comes_back_is_kept_even_after_a_restart() {
        let mut i = Index::new(100);
        (0..130).for_each(|l| assert!(!use_at(&mut i, l, 0))); // the first 30 were lost
        let mut lost = vec![1; Index::lost_len(100)];
        i.save_lost(&mut lost);
        let mut i = Index::load(100, &dump(&mut i), |_| true);
        i.load_lost(&lost);
        (0..30).for_each(|l| assert!(!use_at(&mut i, l, 1)));
        let mut i = Index::load(100, &dump(&mut i), |_| true);
        (1000..2000).for_each(|l| assert!(!use_at(&mut i, l, 2)));
        assert!((0..30).filter(|l| i.contains(*l)).count() >= 25); // some took the place of others
        i.load_lost(&vec![0xff; lost.len()]); // nonsense is harmless
        assert!(!use_at(&mut i, 3000, 3));
    }

    #[test]
    fn a_clock_set_back_is_not_a_problem() {
        let mut i = Index::new(100);
        assert!(!use_at(&mut i, 1, 2_000_000_000));
        assert!(use_at(&mut i, 1, 1000));
        assert!(use_at(&mut i, 1, 1000 + LATER));
        (2..500).for_each(|l| assert!(!use_at(&mut i, l, 2000)));
        assert!(i.contains(1));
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
