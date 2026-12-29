//! SCSI commands of a direct access disk (SPC-4, SBC-3), for the subset that systems use.

use std::{
    io,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
};

use crate::{
    buf::Buf,
    disk::{Disk, DAMAGED, SECTOR},
    iscsi::MAX_TRANSFER,
};

pub struct Unit {
    pub disk: Box<dyn Disk>,
    /// Up to 16 characters, shown by Windows as the name of the disk.
    pub product: String,
    /// Identifies the disk across restarts.
    pub serial: String,
    gone: AtomicBool,
}

pub enum Reply {
    Good(Data),
    /// Sense key, additional sense code and qualifier.
    Check(u8, u8, u8),
}

pub enum Data {
    None,
    Small(Vec<u8>),
    Large(Buf),
}

const INVALID_COMMAND: Reply = Reply::Check(5, 0x20, 0);
const INVALID_FIELD: Reply = Reply::Check(5, 0x24, 0);
const OUT_OF_RANGE: Reply = Reply::Check(5, 0x21, 0);
/// The drive does not work: internal target failure.
const FAILURE: Reply = Reply::Check(4, 0x44, 0);

/// Only a sector that the drive cannot read is reported as such. NTFS never uses it again: when a
/// drive is unplugged, good sectors would be lost for ever.
fn failed_read(e: &io::Error) -> Reply {
    if e.kind() == DAMAGED { Reply::Check(3, 0x11, 0) } else { FAILURE }
}
fn failed_write(e: &io::Error) -> Reply {
    if e.kind() == DAMAGED { Reply::Check(3, 0x0c, 0) } else { FAILURE }
}

fn be16(b: &[u8]) -> u64 {
    u64::from(u16::from_be_bytes([b[0], b[1]]))
}
fn be32(b: &[u8]) -> u64 {
    u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}
fn be64(b: &[u8]) -> u64 {
    be32(b) << 32 | be32(&b[4..])
}

/// First sector and number of sectors of a read, write or verify command.
fn extent(cdb: &[u8; 16]) -> (u64, u64) {
    match cdb[0] >> 5 {
        0 => (be32(cdb) & 0x1f_ffff, if cdb[4] == 0 { 256 } else { u64::from(cdb[4]) }),
        1 | 2 => (be32(&cdb[2..]), be16(&cdb[7..])),
        5 => (be32(&cdb[2..]), be32(&cdb[6..])),
        _ => (be64(&cdb[2..]), be32(&cdb[10..])),
    }
}

/// Number of bytes the command sends to the disk, if it is one that does.
pub fn write_len(cdb: &[u8; 16]) -> Option<u64> {
    matches!(cdb[0], 0x0a | 0x2a | 0xaa | 0x8a | 0x2e | 0x8e).then(|| extent(cdb).1 * SECTOR)
}

impl Unit {
    pub fn new(disk: Box<dyn Disk>, product: String, serial: String) -> Self {
        Self { disk, product, serial, gone: AtomicBool::new(false) }
    }

    /// From now on there is no disk here, as if it had been unplugged.
    pub fn remove(&self) {
        self.gone.store(true, SeqCst);
    }

    pub fn execute(&self, lun: u64, cdb: &[u8; 16], data: &[u8]) -> Reply {
        let small = |v: Vec<u8>, allocation: u64| Reply::Good(Data::Small(v.into_iter().take(allocation as usize).collect()));
        let sectors = self.disk.len() / SECTOR;
        let gone = self.gone.load(SeqCst);
        match (cdb[0], if gone { 1 } else { lun }) {
            (0xa0, _) if gone => return small(vec![0; 8], be32(&cdb[6..])),
            (0xa0, _) => {
                let mut v = vec![0; 16];
                v[3] = 8;
                return small(v, be32(&cdb[6..]));
            }
            // INQUIRY of a unit that does not exist must still answer.
            (0x12, 1..) => return small([&[0x7f, 0, 6, 2, 31][..], &[0; 31]].concat(), be16(&cdb[3..])),
            (_, 1..) => return Reply::Check(5, 0x25, 0),
            _ => {}
        }
        match cdb[0] {
            // TEST UNIT READY, START STOP UNIT, PREVENT ALLOW MEDIUM REMOVAL
            0x00 | 0x1b | 0x1e => Reply::Good(Data::None),
            0x03 => small([&[0x70, 0, 0, 0, 0, 0, 0, 10][..], &[0; 10]].concat(), u64::from(cdb[4])),
            0x12 => match self.inquiry(cdb) {
                Some(v) => small(v, be16(&cdb[3..])),
                None => INVALID_FIELD,
            },
            0x1a | 0x5a => match Self::mode_sense(cdb) {
                Some(v) => small(v, if cdb[0] == 0x1a { u64::from(cdb[4]) } else { be16(&cdb[7..]) }),
                None => INVALID_FIELD,
            },
            0x25 => {
                let last = u32::try_from(sectors - 1).unwrap_or(u32::MAX);
                small([last.to_be_bytes(), (SECTOR as u32).to_be_bytes()].concat(), 8)
            }
            0x9e if cdb[1] & 0x1f == 0x10 => {
                let mut v = vec![0; 32];
                v[..8].copy_from_slice(&(sectors - 1).to_be_bytes());
                v[8..12].copy_from_slice(&(SECTOR as u32).to_be_bytes());
                v[13] = 3; // 8 sectors in each physical block
                small(v, be32(&cdb[10..]))
            }
            0x08 | 0x28 | 0xa8 | 0x88 => {
                let (first, count) = extent(cdb);
                if first.checked_add(count).is_none_or(|end| end > sectors) {
                    return OUT_OF_RANGE;
                }
                if count * SECTOR > u64::from(MAX_TRANSFER) {
                    return INVALID_FIELD;
                }
                let mut buf = Buf::any((count * SECTOR) as usize);
                if count > 0 {
                    if let Err(e) = self.disk.read(first * SECTOR, &mut buf) {
                        return failed_read(&e);
                    }
                }
                Reply::Good(Data::Large(buf))
            }
            0x0a | 0x2a | 0xaa | 0x8a | 0x2e | 0x8e => {
                let (first, count) = extent(cdb);
                if first.checked_add(count).is_none_or(|end| end > sectors) {
                    return OUT_OF_RANGE;
                }
                if data.len() as u64 != count * SECTOR {
                    return INVALID_FIELD;
                }
                let durable = cdb[0] != 0x0a && cdb[1] & 0x08 != 0 || matches!(cdb[0], 0x2e | 0x8e);
                let written = if count > 0 { self.disk.write(first * SECTOR, data) } else { Ok(()) };
                match written.and_then(|()| if durable { self.disk.flush() } else { Ok(()) }) {
                    Ok(()) => Reply::Good(Data::None),
                    Err(e) => failed_write(&e),
                }
            }
            // SYNCHRONIZE CACHE
            0x35 | 0x91 => match self.disk.flush() {
                Ok(()) => Reply::Good(Data::None),
                Err(e) => failed_write(&e),
            },
            // VERIFY, without comparing data
            0x2f | 0x8f if cdb[1] & 0x06 == 0 => {
                let (first, count) = extent(cdb);
                if first.checked_add(count).is_none_or(|end| end > sectors) {
                    return OUT_OF_RANGE;
                }
                let mut buf = Buf::any((count * SECTOR).min(1 << 20) as usize);
                let (mut at, end) = (first * SECTOR, (first + count) * SECTOR);
                while at < end {
                    let n = (end - at).min(buf.len() as u64) as usize;
                    if let Err(e) = self.disk.read(at, &mut buf[..n]) {
                        return failed_read(&e);
                    }
                    at += n as u64;
                }
                Reply::Good(Data::None)
            }
            _ => INVALID_COMMAND,
        }
    }

    fn inquiry(&self, cdb: &[u8; 16]) -> Option<Vec<u8>> {
        let page = |code: u8, body: &[u8]| Some([&[0, code, (body.len() >> 8) as u8, body.len() as u8], body].concat());
        if cdb[1] & 1 == 0 {
            // Fixed disk, SPC-4, command queuing.
            let mut v = vec![0, 0, 6, 2, 31, 0, 0, 2];
            v.extend(format!("{:<8.8}{:<16.16}{:<4.4}", "TyreWarm", self.product, "1").bytes());
            return (cdb[2] == 0).then_some(v);
        }
        match cdb[2] {
            0x00 => page(0, &[0x00, 0x80, 0x83, 0xb0, 0xb1]),
            0x80 => page(0x80, self.serial.as_bytes()),
            0x83 => {
                let id = format!("TyreWarm{}", self.serial);
                page(0x83, &[&[0x02, 0x01, 0, id.len() as u8], id.as_bytes()].concat())
            }
            0xb0 => {
                let mut v = vec![0; 60];
                v[2..4].copy_from_slice(&8u16.to_be_bytes()); // granularity: 4 KiB
                v[4..8].copy_from_slice(&8192u32.to_be_bytes()); // maximum: 4 MiB
                v[8..12].copy_from_slice(&2048u32.to_be_bytes()); // optimal: 1 MiB
                page(0xb0, &v)
            }
            // Declared as a rotating disk: what is not cached still is, and Windows must keep
            // defragmenting it and must not send TRIM.
            0xb1 => {
                let mut v = vec![0; 60];
                v[..2].copy_from_slice(&7200u16.to_be_bytes());
                page(0xb1, &v)
            }
            _ => None,
        }
    }

    fn mode_sense(cdb: &[u8; 16]) -> Option<Vec<u8>> {
        let (page, changeable) = (cdb[2] & 0x3f, cdb[2] >> 6 == 1);
        let mut pages = Vec::new();
        if matches!(page, 0x08 | 0x3f) {
            // Caching: the drive has a volatile write cache, so the system must send flushes.
            let mut p = vec![0; 20];
            (p[0], p[1], p[2]) = (0x08, 18, if changeable { 0 } else { 0x04 });
            pages.extend(p);
        }
        if matches!(page, 0x0a | 0x3f) {
            pages.extend([0x0a, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        if pages.is_empty() {
            return None;
        }
        const DPOFUA: u8 = 0x10;
        Some(if cdb[0] == 0x1a {
            [&[pages.len() as u8 + 3, 0, DPOFUA, 0], &pages[..]].concat()
        } else {
            let len = (pages.len() as u16 + 6).to_be_bytes();
            [&[len[0], len[1], 0, DPOFUA, 0, 0, 0, 0], &pages[..]].concat()
        })
    }
}
