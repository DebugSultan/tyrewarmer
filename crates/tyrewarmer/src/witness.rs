//! Detects that the hard drive was changed while TyreWarmer was not looking.
//!
//! A drive that was used without us, by another system or after being brought back online, would
//! make the cached copies wrong. Two things tell:
//!
//! * The places that almost every driver changes as soon as it mounts a volume for writing: for NTFS
//!   the restart area of the log and the volume record. Their recent contents are recorded *before*
//!   they are written, so also after a power failure the drive must match one of them.
//! * A [`Seal`] on each volume, made when the drive is left in good order: a fingerprint of the whole
//!   file table, where every change to a file leaves a trace. Some drivers, like ntfs-3g on Linux,
//!   leave no other. After a power failure there is no seal, but those drivers do not write to a
//!   volume whose log says that it is in use: if it does not say so, its copies are not trusted.
//!
//! On a volume encrypted by BitLocker all this can be found only while it is unlocked, but then it
//! can be watched as it is, encrypted: the same data always looks the same there. What the log says
//! cannot be read, so without a seal its copies are not trusted.

use crate::{
    buf::PAGE,
    disk::Disk,
    ntfs::{read, Run, Volume, PLACES, TABLE},
};
use std::io;
use xxhash_rust::xxh3::{xxh3_64, Xxh3};

const HISTORY: usize = 16;
const ENTRY: usize = 16 + HISTORY * 8;
const HEADER: usize = 16;
/// Size of the record on the SSD.
pub const AREA: usize = 4 * PAGE;
const PER_PAGE: usize = (PAGE - HEADER) / ENTRY;
const MAX: usize = PER_PAGE * AREA / PAGE;

/// Size of the seals on the SSD.
pub const SEALS: usize = 8 * PAGE;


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

/// An encrypted partition that was unlocked at least once, and what was found then.
#[derive(Clone)]
pub struct Encrypted {
    start: u64,
    places: Vec<(u64, usize)>,
    /// Where its file table is, or nothing if that could have changed since.
    table: Vec<Run>,
}

/// How a volume was left.
pub struct Seal {
    /// Of the partition.
    start: u64,
    /// Fingerprint of the file table.
    print: u64,
    /// Where the table is, if the volume is encrypted.
    table: Vec<Run>,
}

struct Partition {
    start: u64,
    end: u64,
}

fn le(b: &[u8], at: usize, len: usize) -> u64 {
    b[at..at + len].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b))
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

fn print(disk: &dyn Disk, table: &[Run]) -> io::Result<u64> {
    const STEP: u64 = 1 << 20;
    let mut all = Xxh3::new();
    for (start, len) in table {
        for at in (0..*len).step_by(STEP as usize) {
            all.update(&read(disk, start + at, STEP.min(len - at) as usize)?);
        }
    }
    Ok(all.digest())
}

impl Encrypted {
    /// Its start, and its places: enough to watch it again.
    pub fn known(&self) -> (u64, &[(u64, usize)]) {
        (self.start, &self.places)
    }

    pub fn again(start: u64, places: Vec<(u64, usize)>) -> Option<Self> {
        (places.len() == PLACES).then_some(Self { start, places, table: vec![] })
    }

    /// The same, with its table, if there is a seal that says where it is.
    pub fn with_table(mut self, seals: &[Seal]) -> Self {
        self.table = seals.iter().find(|s| s.start == self.start).map(|s| s.table.clone()).unwrap_or_default();
        self
    }

    /// Looks into the volume, unlocked, of the partition that begins at `start`.
    pub fn find(start: u64, volume: &dyn Disk) -> io::Result<Self> {
        let found = Volume::open(volume, 0, volume.len()).and_then(|v| Some((v.places()?, v.table()?)));
        let (places, table) = found.ok_or(io::ErrorKind::InvalidData)?;
        Ok(Self { start, places: places.into_iter().map(|(at, len)| (start + at, len)).collect(), table: table.into_iter().map(|(at, len)| (start + at, len)).collect() })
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
            } else if let Some((places, _)) = Volume::open(disk, p.start, p.end).and_then(|v| Some((v.places()?, v.table()?))) {
                (places.to_vec(), None)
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

    /// The places that are watched, and what is there.
    pub fn contents(&self) -> impl Iterator<Item = (u64, &[u8])> {
        self.places.iter().map(|p| (p.offset, &p.now[..]))
    }

    /// Whether no volume that has a seal was changed since.
    pub fn seals_hold(&self, disk: &dyn Disk, seals: &[Seal]) -> bool {
        let now = self.seal(disk, disk);
        seals.iter().all(|s| now.iter().any(|n| n.start == s.start && n.print == s.print))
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

    /// Encrypted partitions, by their start, that must be looked into while they are unlocked.
    pub fn unlearned(&self) -> Vec<u64> {
        let grown = self.encrypted.iter().filter(|e| e.table.is_empty()).map(|e| e.start);
        self.locked.iter().map(|l| l.0).chain(grown).collect()
    }

    /// Fingerprint of the record of the file table of an encrypted partition, if no write to it is
    /// under way. It changes when the table grows.
    pub fn table_record(&self, disk: &dyn Disk, start: u64) -> Option<u64> {
        let (at, len) = self.encrypted.iter().find(|e| e.start == start)?.places[TABLE];
        let noted = self.places.iter().find(|p| p.offset == at)?.history[0];
        (xxh3_64(&read(disk, at, len).ok()?) == noted).then_some(noted)
    }

    /// Where the table of an encrypted partition is has to be found again.
    pub fn forget_table(&mut self, start: u64) {
        self.encrypted.iter_mut().filter(|e| e.start == start).for_each(|e| e.table.clear());
    }

    /// Puts a seal on the volumes, as they are now. The tables are read from `fast`, which must have
    /// the same content as `disk`.
    pub fn seal(&self, disk: &dyn Disk, fast: &dyn Disk) -> Vec<Seal> {
        let one = |(start, end): &(u64, u64)| {
            let (table, encrypted) = match self.encrypted.iter().find(|e| e.start == *start) {
                Some(e) => (e.table.clone(), true),
                None => (Volume::open(disk, *start, *end)?.table()?, false),
            };
            let print = if table.is_empty() { None } else { print(fast, &table).ok() }?;
            Some(Seal { start: *start, print, table: if encrypted { table } else { vec![] } })
        };
        self.covered.iter().filter_map(one).collect()
    }

    /// Whether the drive is as it was left, according to a saved record: `None` means that nothing
    /// can be trusted. Otherwise the parts, in bytes, that cannot have changed without a trace, and
    /// what is known of the encrypted ones.
    pub fn verify(disk: &dyn Disk, saved: &[u8], seals: &[Seal]) -> Option<(Vec<(u64, u64)>, Vec<Encrypted>)> {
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
            let seal = seals.iter().find(|s| s.start == p.start);
            let intact = |table: &[Run]| seal.map(|s| print(disk, table).is_ok_and(|now| now == s.print));
            if is_encrypted(disk, &p) {
                let places: Vec<(u64, usize)> = known.iter().filter(|(at, _, e)| *e && (p.start..p.end).contains(at)).map(|(at, len, _)| (*at, *len)).collect();
                let Some(seal) = seal.filter(|_| places.len() == PLACES) else { continue };
                if intact(&seal.table) != Some(true) {
                    return None;
                }
                covered.push((p.start, p.end));
                encrypted.push(Encrypted { start: p.start, places, table: seal.table.clone() });
            } else if let Some(v) = Volume::open(disk, p.start, p.end) {
                let (Some(places), Some(table)) = (v.places(), v.table()) else { continue };
                if !places.iter().all(|(offset, _)| known.iter().any(|k| k.0 == *offset)) {
                    continue;
                }
                match intact(&table) {
                    Some(true) => covered.push((p.start, p.end)),
                    Some(false) => return None,
                    None if v.in_use() => covered.push((p.start, p.end)),
                    None => {}
                }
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
        for e in &mut self.encrypted {
            let (at, len) = e.places[TABLE];
            if offset < at + len as u64 && at < offset + data.len() as u64 {
                e.table.clear();
            }
        }
    }
}

/// The seals as they are saved: a checksum, how many they are, and then each of them.
pub fn save_seals(seals: &[Seal], area: &mut [u8]) {
    area.fill(0);
    let (mut all, mut count) = (vec![0, 0], 0);
    for s in seals {
        // One that does not fit is lost, and with it only the copies of that volume.
        if (all.len() + 3 + s.table.len() * 2) * 8 <= area.len() {
            all.extend([s.start, s.print, s.table.len() as u64]);
            all.extend(s.table.iter().flat_map(|r| [r.0, r.1]));
            count += 1;
        }
    }
    all[1] = count;
    for (n, out) in all.iter().zip(area.as_chunks_mut::<8>().0) {
        *out = n.to_le_bytes();
    }
    let sum = xxh3_64(&area[8..]);
    area[..8].copy_from_slice(&sum.to_le_bytes());
}

/// If they were not written well, it is as if there were none.
pub fn load_seals(area: &[u8]) -> Vec<Seal> {
    let mut all = area.as_chunks::<8>().0.iter().map(|n| u64::from_le_bytes(*n));
    let mut next = || all.next().unwrap_or(0);
    if next() != xxh3_64(&area[8..]) {
        return vec![];
    }
    (0..next()).map(|_| Seal { start: next(), print: next(), table: (0..next()).map(|_| (next(), next())).collect() }).collect()
}
