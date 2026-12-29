//! Detects that the hard drive was changed while TyreWarmer was not looking.
//!
//! A drive that was used without us, by another system or after being brought back online, would
//! make the cached copies wrong. File systems leave traces in a few known places every time they
//! are mounted for writing: NTFS updates the restart area of its log and its volume record. The
//! recent contents of those places are recorded *before* they are written, so also after a power
//! failure the drive must match one of them. If it does not, the cache is emptied.
//!
//! On a volume encrypted by BitLocker those places can be found only while it is unlocked, but
//! then they can be watched as they are, encrypted: the same data always looks the same there.

use crate::{
    buf::{Buf, PAGE},
    disk::Disk,
};
use std::io;
use xxhash_rust::xxh3::xxh3_64;

const HISTORY: usize = 16;
const ENTRY: usize = 16 + HISTORY * 8;
const HEADER: usize = 16;
/// Size of the record on the SSD.
pub const AREA: usize = 4 * PAGE;
const PER_PAGE: usize = (PAGE - HEADER) / ENTRY;
const MAX: usize = PER_PAGE * AREA / PAGE;

/// Places in one volume.
const PLACES: usize = 4;

struct Place {
    offset: u64,
    now: Vec<u8>,
    /// Hashes of the last contents, newest first.
    history: [u64; HISTORY],
}

pub struct Witness {
    places: Vec<Place>,
    encrypted: Vec<Encrypted>,
    /// Partitions, in bytes, whose copies can be trusted after a restart.
    pub covered: Vec<(u64, u64)>,
    /// Encrypted partitions whose places are not known.
    pub locked: Vec<(u64, u64)>,
}

/// An encrypted partition that was unlocked at least once, and the places found then.
#[derive(Clone)]
pub struct Encrypted {
    start: u64,
    places: Vec<(u64, usize)>,
}

struct Partition {
    start: u64,
    end: u64,
}

fn le(b: &[u8], at: usize, len: usize) -> u64 {
    b[at..at + len].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b))
}

fn read(disk: &dyn Disk, offset: u64, len: usize) -> io::Result<Buf> {
    if offset.checked_add(len as u64).is_none_or(|end| end > disk.len()) || !offset.is_multiple_of(512) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut b = Buf::new(len);
    disk.read(offset, &mut b)?;
    Ok(b)
}

/// Partitions, and the places where the partition table itself is.
fn partitions(disk: &dyn Disk) -> io::Result<(Vec<Partition>, Vec<(u64, usize)>)> {
    let mbr = read(disk, 0, 512)?;
    if mbr[510..] != [0x55, 0xaa] {
        return Ok((vec![], vec![(0, 512)]));
    }
    let entries: Vec<&[u8]> = mbr[446..510].chunks(16).collect();
    if entries.iter().any(|e| e[4] == 0xee) {
        let header = read(disk, 512, 512)?;
        let (table, count, size) = (le(&header, 72, 8), le(&header, 80, 4), le(&header, 84, 4));
        if &header[..8] != b"EFI PART" || !(128..=4096).contains(&size) || count > 1024 {
            return Ok((vec![], vec![(0, 1024)]));
        }
        let len = ((count * size) as usize).next_multiple_of(512);
        let raw = read(disk, table.saturating_mul(512), len)?;
        let used = raw.chunks_exact(size as usize).filter(|e| e[..16] != [0; 16]);
        let parts = used.map(|e| Partition { start: le(e, 32, 8).saturating_mul(512), end: le(e, 40, 8).saturating_add(1).saturating_mul(512) }).collect();
        return Ok((parts, vec![(0, 1024), (table * 512, len)]));
    }
    // Extended partitions are left out, and so never kept across restarts.
    let used = entries.iter().filter(|e| !matches!(e[4], 0 | 0x05 | 0x0f));
    let parts = used.map(|e| Partition { start: le(e, 8, 4) * 512, end: (le(e, 8, 4) + le(e, 12, 4)) * 512 }).collect();
    Ok((parts, vec![(0, 512)]))
}

fn is_encrypted(disk: &dyn Disk, p: &Partition) -> bool {
    p.start < p.end && p.end <= disk.len() && read(disk, p.start, 512).is_ok_and(|boot| &boot[3..11] == b"-FVE-FS-")
}

/// Where an NTFS volume leaves its traces: boot sector, first four MFT records (the last is the
/// volume record), and the two restart pages of the log.
fn ntfs_places(disk: &dyn Disk, p: &Partition) -> Option<Vec<(u64, usize)>> {
    let boot = read(disk, p.start, 512).ok()?;
    if &boot[3..11] != b"NTFS    " || p.end > disk.len() || p.end <= p.start {
        return None;
    }
    let cluster = le(&boot, 11, 2) * match boot[13] {
        n @ 0..=128 => u64::from(n),
        n => 1 << (256 - u32::from(n)).min(12),
    };
    let record = match boot[64] as i8 {
        n if n < 0 => 1u64 << (-i32::from(n)).min(16),
        n => n as u64 * cluster,
    };
    if cluster == 0 || !(512..=65536).contains(&record) {
        return None;
    }
    let mft = p.start + le(&boot, 48, 8).checked_mul(cluster)?;
    let records = read(disk, mft, record as usize * 4).ok()?;
    let log = &records[record as usize * 2..][..record as usize];
    if &log[..4] != b"FILE" {
        return None;
    }
    // Find the first extent of the data attribute of $LogFile.
    let mut at = le(log, 20, 2) as usize;
    while at + 64 < log.len() && le(log, at, 4) != 0xffff_ffff {
        let (kind, len) = (le(log, at, 4), le(log, at + 4, 4) as usize);
        if kind == 0x80 && log[at + 8] == 1 {
            let runs = at + le(log, at + 32, 2) as usize;
            let head = *log.get(runs)?;
            let (l, o) = (usize::from(head & 15), usize::from(head >> 4));
            if l == 0 || o == 0 || l > 8 || o > 8 || runs + 1 + l + o > log.len() {
                return None;
            }
            let start = p.start + le(log, runs + 1 + l, o).checked_mul(cluster)?;
            return (start + 8192 <= p.end).then(|| vec![(p.start, 512), (mft, record as usize * 4), (start, 4096), (start + 4096, 4096)]);
        }
        if len < 16 {
            return None;
        }
        at += len;
    }
    None
}

impl Encrypted {
    /// Finds the places of the partition that begins at `start` in its volume, unlocked.
    pub fn find(start: u64, volume: &dyn Disk) -> io::Result<Self> {
        let places = ntfs_places(volume, &Partition { start: 0, end: volume.len() }).ok_or(io::ErrorKind::InvalidData)?;
        Ok(Self { start, places: places.into_iter().map(|(at, len)| (start + at, len)).collect() })
    }
}

impl Witness {
    /// Looks at the drive as it is now and trusts it. What is known of the encrypted partitions
    /// must be told.
    pub fn observe(disk: &dyn Disk, encrypted: &[Encrypted]) -> io::Result<Self> {
        let (parts, mut wanted) = partitions(disk)?;
        let mut w = Self { places: vec![], encrypted: vec![], covered: vec![], locked: vec![] };
        for p in &parts {
            let (places, e) = if is_encrypted(disk, p) {
                let Some(e) = encrypted.iter().find(|e| e.start == p.start) else {
                    w.locked.push((p.start, p.end));
                    continue;
                };
                (e.places.clone(), Some(e))
            } else if let Some(places) = ntfs_places(disk, p) {
                (places, None)
            } else {
                continue;
            };
            if wanted.len() + places.len() <= MAX {
                wanted.extend(places);
                w.encrypted.extend(e.cloned());
                w.covered.push((p.start, p.end));
            }
        }
        for (offset, len) in wanted {
            let now = read(disk, offset, len)?.to_vec();
            let mut history = [0; HISTORY];
            history[0] = xxh3_64(&now);
            w.places.push(Place { offset, now, history });
        }
        Ok(w)
    }

    /// Watches the places of an encrypted partition too, trusting them as they are now.
    pub fn learn(&self, disk: &dyn Disk, new: Encrypted) -> io::Result<Self> {
        let mut encrypted = self.encrypted.clone();
        encrypted.retain(|e| e.start != new.start);
        encrypted.push(new);
        // What was seen in the other places is still good, and more than what is there now.
        let mut w = Self::observe(disk, &encrypted)?;
        for p in &mut w.places {
            if let Some(old) = self.places.iter().find(|o| o.offset == p.offset && o.now.len() == p.now.len()) {
                (p.now, p.history) = (old.now.clone(), old.history);
            }
        }
        Ok(w)
    }

    pub fn encrypted(&self) -> &[Encrypted] {
        &self.encrypted
    }

    /// Whether the drive is as it was left, according to a saved record: `None` means that nothing
    /// can be trusted. Otherwise the parts, in bytes, that cannot have changed without a trace, and
    /// what is known of the encrypted ones.
    pub fn verify(disk: &dyn Disk, saved: &[u8]) -> Option<(Vec<(u64, u64)>, Vec<Encrypted>)> {
        let mut known = Vec::new();
        for page in saved.as_chunks::<PAGE>().0 {
            if le(page, 0, 8) != xxh3_64(&page[8..]) {
                return None;
            }
            for e in page[HEADER..].as_chunks::<ENTRY>().0.iter().take(le(page, 8, 4) as usize) {
                let (offset, len, encrypted) = (le(e, 0, 8), le(e, 8, 4) as usize, le(e, 12, 4) != 0);
                if len > 1 << 20 {
                    return None;
                }
                let hash = xxh3_64(&read(disk, offset, len).ok()?);
                if !e[16..].as_chunks::<8>().0.iter().any(|h| le(h, 0, 8) == hash) {
                    return None;
                }
                known.push((offset, len, encrypted));
            }
        }
        // The layout is unchanged too, being one of the places, so it can be read again.
        let (mut covered, mut encrypted) = (Vec::new(), Vec::new());
        for p in partitions(disk).ok()?.0 {
            if is_encrypted(disk, &p) {
                let places: Vec<(u64, usize)> = known.iter().filter(|(at, _, e)| *e && (p.start..p.end).contains(at)).map(|(at, len, _)| (*at, *len)).collect();
                if places.len() == PLACES {
                    covered.push((p.start, p.end));
                    encrypted.push(Encrypted { start: p.start, places });
                }
            } else if ntfs_places(disk, &p).is_some_and(|places| places.iter().all(|(offset, _)| known.iter().any(|k| k.0 == *offset))) {
                covered.push((p.start, p.end));
            }
        }
        Some((covered, encrypted))
    }

    /// The record to save.
    pub fn save(&self, area: &mut [u8]) {
        area.fill(0);
        for (n, page) in area.as_chunks_mut::<PAGE>().0.iter_mut().enumerate() {
            let places = self.places.iter().skip(n * PER_PAGE).take(PER_PAGE);
            page[8..12].copy_from_slice(&(places.len() as u32).to_le_bytes());
            for (p, e) in places.zip(page[HEADER..].chunks_exact_mut(ENTRY)) {
                e[..8].copy_from_slice(&p.offset.to_le_bytes());
                e[8..12].copy_from_slice(&(p.now.len() as u32).to_le_bytes());
                let encrypted = self.encrypted.iter().any(|e| e.places.iter().any(|(at, _)| *at == p.offset));
                e[12..16].copy_from_slice(&u32::from(encrypted).to_le_bytes());
                for (h, out) in p.history.iter().zip(e[16..].chunks_exact_mut(8)) {
                    out.copy_from_slice(&h.to_le_bytes());
                }
            }
            let sum = xxh3_64(&page[8..]);
            page[..8].copy_from_slice(&sum.to_le_bytes());
        }
    }

    pub fn touches(&self, offset: u64, len: u64) -> bool {
        self.places.iter().any(|p| offset < p.offset + p.now.len() as u64 && p.offset < offset + len)
    }

    /// Takes note of a write that is about to happen. The record must be saved before it does.
    pub fn note(&mut self, offset: u64, data: &[u8]) {
        for p in &mut self.places {
            let (start, end) = (offset.max(p.offset), (offset + data.len() as u64).min(p.offset + p.now.len() as u64));
            if start < end {
                p.now[(start - p.offset) as usize..(end - p.offset) as usize].copy_from_slice(&data[(start - offset) as usize..(end - offset) as usize]);
                p.history.rotate_right(1);
                p.history[0] = xxh3_64(&p.now);
            }
        }
    }
}
