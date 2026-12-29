//! Just enough of NTFS to find the places that tell whether a volume was changed.

use crate::{buf::Buf, disk::Disk};
use std::io;

const LIST: u64 = 0x20;
const DATA: u64 = 0x80;
const END: u64 = 0xffff_ffff;
/// The largest list of attributes that NTFS allows.
const LONGEST_LIST: u64 = 256 << 10;
/// Four million files. A larger table takes too long to read at every start, if it is real at all.
const LARGEST_TABLE: u64 = 4 << 30;

/// Part of the drive, in bytes: where it starts and how long it is.
pub type Run = (u64, u64);
/// How many places are watched in a volume, and which one is the record of the file table.
pub const PLACES: usize = 5;
pub const TABLE: usize = 1;

pub struct Volume<'a> {
    disk: &'a dyn Disk,
    start: u64,
    end: u64,
    cluster: u64,
    record: u64,
    table: u64,
}

pub fn read(disk: &dyn Disk, offset: u64, len: usize) -> io::Result<Buf> {
    if offset.checked_add(len as u64).is_none_or(|end| end > disk.len()) || !offset.is_multiple_of(512) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut b = Buf::new(len);
    disk.read(offset, &mut b)?;
    Ok(b)
}

fn num(b: &[u8], at: usize, len: usize) -> Option<u64> {
    Some(b.get(at..at.checked_add(len)?)?.iter().rev().fold(0, |v, b| v << 8 | u64::from(*b)))
}

/// Checks a record of the file table, and makes it readable. The last two bytes of each sector are
/// kept elsewhere, to notice what was written in part.
fn repair(r: &mut [u8]) -> Option<()> {
    if r.get(..4)? != b"FILE" {
        return None;
    }
    let (saved, count) = (num(r, 4, 2)? as usize, num(r, 6, 2)? as usize);
    for sector in 1..count.min(r.len() / 512 + 1) {
        let (last, right) = (sector * 512 - 2, saved + sector * 2);
        if num(r, last, 2)? != num(r, saved, 2)? {
            return None;
        }
        let right = [*r.get(right)?, *r.get(right + 1)?];
        r[last..last + 2].copy_from_slice(&right);
    }
    Some(())
}

/// The attribute without a name of this kind, or its piece that begins at this cluster, or any.
fn attribute(record: &[u8], kind: u64, piece: Option<u64>) -> Option<&[u8]> {
    let mut at = num(record, 20, 2)? as usize;
    loop {
        let (this, len) = (num(record, at, 4)?, num(record, at + 4, 4)? as usize);
        if this == END || len < 24 {
            return None;
        }
        let a = record.get(at..at + len)?;
        if this == kind && a[9] == 0 && (a[8] == 0 || piece.is_none_or(|p| num(a, 16, 8) == Some(p))) {
            return Some(a);
        }
        at += len;
    }
}

pub fn total(runs: &[Run]) -> u64 {
    runs.iter().map(|r| r.1).sum()
}

impl<'a> Volume<'a> {
    pub fn open(disk: &'a dyn Disk, start: u64, end: u64) -> Option<Self> {
        let boot = read(disk, start, 512).ok()?;
        if &boot[3..11] != b"NTFS    " || end > disk.len() || end <= start {
            return None;
        }
        let cluster = num(&boot, 11, 2)? * match boot[13] {
            n @ 0..=128 => u64::from(n),
            n => 1 << (256 - u32::from(n)).min(12),
        };
        let record = match boot[64] as i8 {
            n if n < 0 => 1u64 << (-i32::from(n)).min(16),
            n => n as u64 * cluster,
        };
        if cluster == 0 || !cluster.is_multiple_of(512) || !(512..=65536).contains(&record) || !record.is_multiple_of(512) {
            return None;
        }
        let table = num(&boot, 48, 8)?.checked_mul(cluster)?.checked_add(start)?;
        Some(Self { disk, start, end, cluster, record, table })
    }

    /// A record of the file table, given where it is.
    fn record(&self, at: u64) -> Option<Buf> {
        let mut r = read(self.disk, at, self.record as usize).ok()?;
        repair(&mut r)?;
        Some(r)
    }

    /// Where the content of an attribute is on the drive.
    fn runs(&self, attribute: &[u8]) -> Option<Vec<Run>> {
        if *attribute.get(8)? != 1 {
            return None;
        }
        let (mut at, mut place, mut runs) = (num(attribute, 32, 2)? as usize, 0i64, vec![]);
        loop {
            let head = *attribute.get(at)?;
            if head == 0 {
                return Some(runs);
            }
            let (l, o) = (usize::from(head & 15), usize::from(head >> 4));
            if !(1..=8).contains(&l) || !(1..=8).contains(&o) {
                return None;
            }
            let (len, jump) = (num(attribute, at + 1, l)?, num(attribute, at + 1 + l, o)?);
            // Relative to the one before, with a sign.
            let shift = 64 - o as u32 * 8;
            place = place.checked_add((jump << shift) as i64 >> shift)?;
            let start = u64::try_from(place).ok()?.checked_mul(self.cluster)?.checked_add(self.start)?;
            let len = len.checked_mul(self.cluster)?;
            if len == 0 || start.checked_add(len)? > self.end {
                return None;
            }
            runs.push((start, len));
            at += 1 + l + o;
        }
    }

    fn content(&self, attribute: &[u8]) -> Option<Vec<u8>> {
        if *attribute.get(8)? == 0 {
            let (len, at) = (num(attribute, 16, 4)? as usize, num(attribute, 20, 2)? as usize);
            return Some(attribute.get(at..at.checked_add(len)?)?.to_vec());
        }
        let (size, runs) = (num(attribute, 48, 8)?, self.runs(attribute)?);
        if size > LONGEST_LIST || total(&runs) < size || total(&runs) > 2 * LONGEST_LIST {
            return None;
        }
        let mut all = Vec::new();
        for (at, len) in runs {
            all.extend_from_slice(&read(self.disk, at, len as usize).ok()?);
        }
        all.truncate(size as usize);
        Some(all)
    }

    /// Where every driver that writes to the volume leaves a trace, except for a few: the boot
    /// sector, the record of the file table, the next three (the last is the volume record), and the
    /// two restart pages of the log.
    pub fn places(&self) -> Option<[(u64, usize); PLACES]> {
        let log = self.record(self.table + self.record * 2)?;
        let log = self.runs(attribute(&log, DATA, Some(0))?)?.first()?.0;
        let record = self.record as usize;
        (log + 8192 <= self.end).then(|| [(self.start, 512), (self.table, record), (self.table + self.record, record * 3), (log, 4096), (log + 4096, 4096)])
    }

    /// Where the file table is, all of it. It has a record for each file, that changes every time
    /// the file does, whoever changes it.
    pub fn table(&self) -> Option<Vec<Run>> {
        let first = self.record(self.table)?;
        let data = attribute(&first, DATA, Some(0))?;
        let (size, mut runs) = (num(data, 48, 8)?, self.runs(data)?);
        if let Some(list) = attribute(&first, LIST, Some(0)) {
            // It is in so many pieces that their places do not fit in a record: the others are in
            // records of its own, each of them in the pieces before.
            let list = self.content(list)?;
            let mut at = 0;
            while at < list.len() {
                let (kind, len, piece) = (num(&list, at, 4)?, num(&list, at + 4, 2)? as usize, num(&list, at + 8, 8)?);
                if len < 26 {
                    return None;
                }
                if kind == DATA && *list.get(at + 6)? == 0 && piece > 0 {
                    if piece.checked_mul(self.cluster)? != total(&runs) {
                        return None;
                    }
                    let mut skip = num(&list, at + 16, 6)?.checked_mul(self.record)?;
                    let place = runs.iter().find_map(|(start, len)| {
                        if skip + self.record <= *len {
                            return Some(start + skip);
                        }
                        skip = skip.checked_sub(*len)?;
                        None
                    })?;
                    runs.extend(self.runs(attribute(&self.record(place)?, DATA, Some(piece))?)?);
                }
                at += len;
            }
        }
        // Without the space kept for the files to come.
        let mut left = size.checked_next_multiple_of(self.cluster)?;
        if size == 0 || size > LARGEST_TABLE || total(&runs) < left {
            return None;
        }
        runs.retain_mut(|r| {
            r.1 = r.1.min(left);
            left -= r.1;
            r.1 > 0
        });
        Some(runs)
    }

    /// Where the content of the files is, given a part of the file table. Pieces shorter than `least`
    /// are left out.
    pub fn files(&self, part: &mut [u8], least: u64, out: &mut Vec<Run>) {
        for r in part.chunks_exact_mut(self.record as usize) {
            // Those of deleted files are still there.
            let used = num(r, 22, 2).is_some_and(|flags| flags & 1 == 1) && repair(r).is_some();
            if let Some(runs) = used.then(|| attribute(r, DATA, None)).flatten().and_then(|a| self.runs(a)) {
                out.extend(runs.into_iter().filter(|(_, len)| *len >= least));
            }
        }
    }

    /// Whether the log says that the volume is in use, as after a power failure. Then the drivers
    /// that leave no other trace refuse to write to it, or empty the log before.
    pub fn in_use(&self) -> bool {
        let page = |at: u64| {
            let p = read(self.disk, at, 4096).ok()?;
            let area = num(&p, 24, 2)? as usize;
            let (age, users, flags) = (num(&p, area, 8)?, num(&p, area + 12, 2)?, num(&p, area + 14, 2)?);
            (&p[..4] == b"RSTR").then_some((age, users != 0xffff && flags & 2 == 0))
        };
        let Some([_, _, _, a, b]) = self.places() else { return false };
        match (page(a.0), page(b.0)) {
            // The last one written counts.
            (Some(a), Some(b)) if a.0 == b.0 => a.1 && b.1,
            (Some(a), Some(b)) => if a.0 > b.0 { a.1 } else { b.1 },
            _ => false,
        }
    }
}
