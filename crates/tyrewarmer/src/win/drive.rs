//! Physical drives and the volumes on them.

use super::{error, initiator, text, users, wide};
use crate::{
    buf::Buf,
    config::Entry,
    disk::{Disk, DAMAGED},
};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io, mem,
    os::windows::{
        fs::{FileExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{ERROR_CRC, ERROR_IO_PENDING, ERROR_SECTOR_NOT_FOUND, HANDLE},
        Storage::{
            FileSystem::*,
            IscsiDisc::{IOCTL_SCSI_GET_ADDRESS, IOCTL_SCSI_RESCAN_BUS},
        },
        System::{
            Ioctl::*,
            Threading::CreateEventW,
            IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED, OVERLAPPED_0_0},
        },
    },
};

#[derive(Debug, Clone)]
pub struct Drive {
    pub number: u32,
    /// Identity in the partition table; the disk we serve has the same as the original.
    pub id: String,
    pub model: String,
    pub size: u64,
    pub sector: u32,
    /// `None` if the drive does not say.
    pub rotates: Option<bool>,
    pub iscsi: bool,
    /// Served by TyreWarmer.
    pub ours: bool,
    /// Whether its volumes are spread by Windows over several drives, or could be.
    pub pooled: bool,
    pub offline: bool,
}

#[derive(Debug, Clone)]
pub struct Volume {
    /// `\\?\Volume{...}`
    pub name: String,
    /// `D:`, or empty.
    pub letter: String,
    pub drives: Vec<u32>,
    /// Where it begins on the first of them, and its length there.
    pub place: (u64, u64),
}

/// The content of a volume as its file system sees it, even if it is encrypted. To read only.
pub struct Content {
    volume: File,
    len: u64,
}

impl Disk for Content {
    fn len(&self) -> u64 {
        self.len
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let n = self.volume.seek_read(buf, offset)?;
        if n == buf.len() { Ok(()) } else { Err(io::ErrorKind::UnexpectedEof.into()) }
    }
    fn write(&self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::PermissionDenied.into())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}

fn open_device(path: &str, access: u32) -> io::Result<File> {
    OpenOptions::new().access_mode(access).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).open(path)
}

fn ioctl(file: &File, code: u32, input: &[u8], output: &mut [u8]) -> io::Result<usize> {
    let mut returned = 0;
    // SAFETY: both buffers are valid for the lengths given.
    unsafe {
        DeviceIoControl(
            HANDLE(file.as_raw_handle()),
            code,
            (!input.is_empty()).then_some(input.as_ptr().cast()),
            input.len() as u32,
            (!output.is_empty()).then_some(output.as_mut_ptr().cast()),
            output.len() as u32,
            Some(&mut returned),
            None,
        )?;
    }
    Ok(returned as usize)
}

/// The bytes of a plain structure, to pass to an ioctl.
fn bytes_of<T: Copy>(v: &T) -> &[u8] {
    // SAFETY: only used with ioctl input structures, which are plain data.
    unsafe { std::slice::from_raw_parts((v as *const T).cast(), mem::size_of::<T>()) }
}

fn query(file: &File, property: STORAGE_PROPERTY_ID, output: &mut [u8]) -> io::Result<usize> {
    let q = STORAGE_PROPERTY_QUERY { PropertyId: property, QueryType: PropertyStandardQuery, ..Default::default() };
    ioctl(file, IOCTL_STORAGE_QUERY_PROPERTY, bytes_of(&q), output)
}

fn le(b: &[u8], at: usize, len: usize) -> u64 {
    b[at..at + len].iter().rev().fold(0, |v, b| v << 8 | u64::from(*b))
}

const OURS: &str = "TyreWarm";

/// Vendor, product and serial number of a drive, and its bus. Windows remembers them: this does not
/// wait for the drive.
fn describe(f: &File) -> io::Result<([String; 3], u64)> {
    let mut d = [0; 1024];
    let n = query(f, StorageDeviceProperty, &mut d)?;
    // Offsets in STORAGE_DEVICE_DESCRIPTOR.
    let field = |at: usize| {
        let start = le(&d, at, 4) as usize;
        let s: Vec<u8> = if start == 0 { vec![] } else { d[start.min(n)..n].iter().copied().take_while(|c| *c != 0).collect() };
        String::from_utf8_lossy(&s).trim().to_string()
    };
    Ok(([field(12), field(16), field(24)], le(&d, 28, 4)))
}

fn path(number: u32) -> String {
    format!(r"\\.\PhysicalDrive{number}")
}

impl Drive {
    pub fn get(number: u32) -> io::Result<Self> {
        // Without asking to read it: this way anyone can know what drives there are.
        let f = open_device(&path(number), 0)?;
        let ([vendor, product, _], bus) = describe(&f)?;
        // DISK_GEOMETRY_EX has the size after a DISK_GEOMETRY of 24 bytes.
        let mut geometry = [0; 512];
        ioctl(&f, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut geometry)?;
        let mut alignment = [0; 28];
        let sector = if query(&f, StorageAccessAlignmentProperty, &mut alignment).is_ok() { le(&alignment, 16, 4) as u32 } else { 512 };
        let mut seek = [0; 12];
        let rotates = query(&f, StorageDeviceSeekPenaltyProperty, &mut seek).ok().map(|_| seek[8] != 0);
        let mut attributes = [0; 16];
        let offline = ioctl(&f, IOCTL_DISK_GET_DISK_ATTRIBUTES, &[], &mut attributes).is_ok() && le(&attributes, 8, 8) & DISK_ATTRIBUTE_OFFLINE != 0;
        let mut layout = [0; 16384];
        let id = match ioctl(&f, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, &[], &mut layout) {
            // PartitionStyle, then either the MBR signature or the GPT disk identifier.
            Ok(_) if le(&layout, 0, 4) == 0 && le(&layout, 8, 4) != 0 => format!("mbr-{:08x}", le(&layout, 8, 4)),
            Ok(_) if le(&layout, 0, 4) == 1 => format!("gpt-{:016x}{:016x}", le(&layout, 8, 8), le(&layout, 16, 8)),
            _ => String::new(),
        };
        // In DRIVE_LAYOUT_INFORMATION_EX, the partitions and the type of each. The types are those of
        // dynamic disks, on MBR and on GPT.
        const DYNAMIC: [u64; 2] = [0x42e0_7e8f_5808_c8aa, 0x4f62_1431_af9b_60a0];
        let pooled = bus == BusTypeSpaces.0 as u64
            || (0..le(&layout, 4, 4) as usize).map_while(|n| layout.get(48 + n * 144..192 + n * 144)).any(|p| match le(p, 0, 4) {
                0 => p[32] == 0x42,
                _ => DYNAMIC.contains(&le(p, 32, 8)),
            });
        Ok(Self { number, id, pooled, ours: vendor == OURS, model: format!("{vendor} {product}").trim().to_string(), size: le(&geometry, 24, 8), sector, rotates, iscsi: bus == BusTypeiScsi.0 as u64, offline })
    }

    /// The drives of this computer, without those we serve.
    pub fn list() -> Vec<Self> {
        let served = initiator::drives();
        (0..64).filter(|n| !served.contains(n)).filter_map(|n| Self::get(n).ok()).filter(|d| !d.ours).collect()
    }

    /// Whether Windows still has the drive that we serve, or served, in place of this one.
    pub fn is_served(e: &Entry) -> bool {
        (0..64).any(|n| Self::serves(n, e))
    }

    /// Whether the drive with this number is the one we serve in place of this one. It reads nothing.
    pub fn serves(number: u32, e: &Entry) -> bool {
        open_device(&path(number), 0).and_then(|f| describe(&f)).is_ok_and(|([vendor, _, serial], _)| vendor == OURS && serial == e.id)
    }

    /// The original drive with this identity, never the one we serve. It usually keeps the number
    /// it had: looking there first makes a restart immediate.
    pub fn find(e: &Entry) -> Option<Self> {
        let is_it = |d: &Self| d.id == e.id && d.size == e.size && !d.ours;
        Self::get(e.number).ok().filter(is_it).or_else(|| Self::list().into_iter().find(is_it))
    }

    /// Hides the drive from the system, or gives it back. Kept across restarts if `persist`.
    pub fn set_offline(number: u32, offline: bool, persist: bool) -> io::Result<()> {
        let f = open_device(&path(number), (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0)?;
        let wanted = SET_DISK_ATTRIBUTES {
            Version: mem::size_of::<SET_DISK_ATTRIBUTES>() as u32,
            Persist: u8::from(persist),
            Attributes: if offline { DISK_ATTRIBUTE_OFFLINE } else { 0 },
            // A disk that appears offline is often read-only too.
            AttributesMask: DISK_ATTRIBUTE_OFFLINE | if offline { 0 } else { DISK_ATTRIBUTE_READ_ONLY },
            ..Default::default()
        };
        ioctl(&f, IOCTL_DISK_SET_DISK_ATTRIBUTES, bytes_of(&wanted), &mut [])?;
        ioctl(&f, IOCTL_DISK_UPDATE_PROPERTIES, &[], &mut [])?;
        if persist {
            super::settle();
        }
        Ok(())
    }

    /// Number of the adapter the drive is connected to.
    pub fn adapter(number: u32) -> io::Result<u8> {
        let mut b = [0; 8];
        ioctl(&open_device(&path(number), FILE_GENERIC_READ.0)?, IOCTL_SCSI_GET_ADDRESS, &[], &mut b)?;
        Ok(b[4])
    }

    /// Makes Windows look at what is connected to an adapter, and notice what is gone.
    pub fn rescan(adapter: u8) -> io::Result<()> {
        ioctl(&open_device(&format!(r"\\.\Scsi{adapter}:"), (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0)?, IOCTL_SCSI_RESCAN_BUS, &[], &mut [])?;
        Ok(())
    }

    /// Writes everything out, unmounts the volumes and takes the drive offline. If a volume is in
    /// use it fails, unless `force`: then the programs using it get errors.
    pub fn release(number: u32, force: bool, persist: bool) -> io::Result<()> {
        let mut held = Vec::new();
        for v in Volume::list().into_iter().filter(|v| v.drives.contains(&number)) {
            let name = if v.letter.is_empty() { "a volume without letter" } else { &v.letter };
            let f = open_device(&v.name, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0)?;
            let locked = (0..10).any(|i| {
                std::thread::sleep(std::time::Duration::from_millis(if i == 0 { 0 } else { 200 }));
                ioctl(&f, FSCTL_LOCK_VOLUME, &[], &mut []).is_ok()
            });
            if !locked {
                if !force {
                    return Err(error(format!("{name} is in use{}", v.users())));
                }
                f.sync_all()?;
            }
            ioctl(&f, FSCTL_DISMOUNT_VOLUME, &[], &mut [])?;
            held.push(f);
        }
        // The volumes stay locked until the drive is gone, so that nothing mounts them again.
        Self::set_offline(number, true, persist)
    }
}

impl Volume {
    pub fn list() -> Vec<Self> {
        let mut out = Vec::new();
        let mut name = [0u16; 64];
        // SAFETY: plain enumeration, the handle is closed at the end.
        unsafe {
            let Ok(find) = FindFirstVolumeW(&mut name) else { return out };
            loop {
                out.extend(Self::get(text(&name).trim_end_matches('\\')));
                if FindNextVolumeW(find, &mut name).is_err() {
                    break;
                }
            }
            let _ = FindVolumeClose(find);
        }
        out
    }

    fn get(name: &str) -> Option<Self> {
        let f = open_device(name, 0).ok()?;
        let mut b = [0; 1024];
        ioctl(&f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], &mut b).ok()?;
        // Extents of 24 bytes after an 8 byte header, each starting with the drive number.
        let drives = (0..(le(&b, 0, 4) as usize).min(40)).map(|i| le(&b, 8 + i * 24, 4) as u32).collect();
        let (mut paths, mut len, root) = ([0u16; 1024], 0, wide(format!("{name}\\")));
        // SAFETY: `root` is terminated and `paths` is as long as stated.
        let ok = unsafe { GetVolumePathNamesForVolumeNameW(PCWSTR(root.as_ptr()), Some(&mut paths), &mut len).is_ok() };
        let first = if ok { text(&paths) } else { String::new() };
        let letter = if first.len() == 3 && first.ends_with(":\\") { first[..2].to_uppercase() } else { String::new() };
        Some(Self { name: name.to_string(), letter, drives, place: (le(&b, 16, 8), le(&b, 24, 8)) })
    }

    /// Name in the kernel, like `\Device\HarddiskVolume1`.
    pub fn device(&self) -> Option<String> {
        let (name, mut target) = (wide(self.name.trim_start_matches(r"\\?\")), [0u16; 512]);
        // SAFETY: `name` is terminated.
        (unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut target)) } > 0).then(|| text(&target))
    }

    /// The programs using it, and what can be done about them.
    fn users(&self) -> String {
        let all = self.device().map(|d| users::of(&d)).unwrap_or_default();
        // Many parts of Windows, that let go by themselves.
        let known: Vec<_> = all.iter().filter(|(program, _)| !program.eq_ignore_ascii_case("svchost.exe")).collect();
        if known.is_empty() {
            return " by a part of Windows, or by the antivirus: try again in a few minutes. If no program is writing there, --force does it anyway".into();
        }
        let list: Vec<String> = known.iter().take(8).map(|(program, file)| format!("\n  {program}  {}{file}", self.letter)).collect();
        format!(". Close these programs and try again:{}", list.concat())
    }

    /// Fails to read as long as the volume is locked.
    pub fn content(&self) -> io::Result<Content> {
        Ok(Content { volume: open_device(&self.name, FILE_GENERIC_READ.0)?, len: self.place.1 })
    }

    /// Writes down everything still in memory. Until then, or for minutes, the space of deleted
    /// files counts as taken.
    pub fn flush(&self) -> io::Result<()> {
        open_device(&self.name, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0)?.sync_all()
    }

    pub fn with_letter(letter: &str) -> io::Result<Self> {
        let letter = format!("{}:", letter.trim_end_matches(['\\', ':']).to_uppercase());
        Self::list().into_iter().find(|v| !v.letter.is_empty() && v.letter == letter).ok_or_else(|| error(format!("there is no volume {letter}")))
    }
}

/// Letters of the volumes on a drive, like `D: E:`.
pub fn letters(number: u32) -> String {
    let mut l: Vec<String> = lettered(number).unwrap_or_default().into_iter().map(|v| v.1).collect();
    l.sort();
    l.join(" ")
}

/// Where the volumes with a letter begin on a drive, and their letter. `None` if Windows shows no
/// volume at all there.
pub fn lettered(number: u32) -> Option<Vec<(u64, String)>> {
    let mut mine: Vec<Volume> = Volume::list().into_iter().filter(|v| v.drives == [number]).collect();
    mine.sort_by_key(|v| v.place.0);
    (!mine.is_empty()).then(|| mine.into_iter().filter(|v| !v.letter.is_empty()).map(|v| (v.place.0, v.letter)).collect())
}

/// Name of the volume that has a letter, even if it is not on a drive, like that of a DVD.
fn holder(letter: &str) -> Option<String> {
    let (root, mut name) = (wide(format!("{letter}\\")), [0; 64]);
    // SAFETY: `root` is terminated.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut name) }.ok()?;
    Some(text(&name).trim_end_matches('\\').to_string())
}

/// Whether nothing has this letter, not even a network folder.
fn is_free(letter: &str) -> bool {
    // SAFETY: no arguments.
    let used = unsafe { GetLogicalDrives() };
    letter.bytes().next().is_some_and(|l| l.is_ascii_uppercase() && used & 1 << (l - b'A') == 0)
}

fn name(letter: &str, volume: &str) -> io::Result<()> {
    let (root, volume) = (wide(format!("{letter}\\")), wide(format!("{volume}\\")));
    // SAFETY: both are terminated.
    Ok(unsafe { SetVolumeMountPointW(PCWSTR(root.as_ptr()), PCWSTR(volume.as_ptr())) }?)
}

fn unname(letter: &str) -> io::Result<()> {
    let root = wide(format!("{letter}\\"));
    // SAFETY: `root` is terminated.
    Ok(unsafe { DeleteVolumeMountPointW(PCWSTR(root.as_ptr())) }?)
}

/// Gives the volumes of a drive the letters they `had`, which Windows may have given to others while
/// the drive was not there. With `others` those get a new one, except on the drives in `fixed`;
/// without, only letters that nobody has are taken. Says what it did.
pub fn restore_letters(number: u32, had: &[(u64, String)], others: bool, fixed: &[u32]) -> Vec<String> {
    let all = Volume::list();
    let can = |letter: &String| match holder(letter) {
        Some(h) => others && !all.iter().any(|v| v.name.eq_ignore_ascii_case(&h) && v.drives.iter().any(|d| fixed.contains(d))),
        None => is_free(letter),
    };
    let wrong: Vec<(&Volume, &String)> = had
        .iter()
        .filter_map(|(place, letter)| Some((all.iter().find(|v| v.drives == [number] && v.place.0 == *place && v.letter != *letter)?, letter)))
        .filter(|(_, letter)| can(letter))
        .collect();
    let mut said = Vec::new();
    // First they leave the letters they have: one may be that of the next.
    for (v, _) in wrong.iter().filter(|(v, _)| !v.letter.is_empty()) {
        if let Err(e) = unname(&v.letter) {
            said.push(format!("{} cannot be changed: {e}", v.letter));
        }
    }
    // Volumes left without a letter, and the one they had.
    let mut left = Vec::new();
    for (v, letter) in wrong {
        if let Some(h) = holder(letter).filter(|_| unname(letter).is_ok()) {
            left.push((h, letter));
        }
        match name(letter, &v.name) {
            Ok(()) => said.push(format!("{letter} is again the letter of this drive")),
            Err(e) => {
                said.push(format!("{letter} cannot be given back to this drive: {e}"));
                left.push((v.name.clone(), letter));
            }
        }
    }
    for (volume, letter) in left {
        let new = ('D'..='Z').map(|l| format!("{l}:")).find(|l| is_free(l) && !had.iter().any(|h| h.1 == *l));
        said.push(match new.map(|l| name(&l, &volume).map(|()| l)) {
            Some(Ok(l)) => format!("what was {letter} is now {l}"),
            _ => format!("what was {letter} has no letter now: give it one in Disk Management"),
        });
    }
    said
}

/// Tells the sectors that the drive cannot read from all that can go wrong.
fn failure(e: windows::core::Error) -> io::Error {
    if [ERROR_CRC, ERROR_SECTOR_NOT_FOUND].iter().any(|d| d.to_hresult() == e.code()) { io::Error::new(DAMAGED, e) } else { e.into() }
}

/// Unbuffered access to a drive or a file, from many threads.
pub struct Raw {
    len: u64,
    /// For reads and writes, which all proceed at the same time.
    data: File,
    /// For everything else.
    control: File,
}

// The event each request is waited with: every thread keeps its own.
thread_local!(static EVENTS: RefCell<Vec<OwnedHandle>> = const { RefCell::new(Vec::new()) });

/// Most requests of one thread at the same time.
const AT_ONCE: usize = 64;

#[derive(Clone, Copy)]
enum Direction {
    Read,
    Write,
}

impl Raw {
    pub fn drive(d: &Drive) -> io::Result<Self> {
        Self::open(Path::new(&path(d.number)), d.size)
    }

    pub fn file(p: &Path) -> io::Result<Self> {
        Self::open(p, std::fs::metadata(p)?.len())
    }

    fn open(p: &Path, len: u64) -> io::Result<Self> {
        let open = |flags: FILE_FLAGS_AND_ATTRIBUTES| OpenOptions::new().read(true).write(true).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).custom_flags(flags.0).open(p);
        Ok(Self { len, data: open(FILE_FLAG_NO_BUFFERING | FILE_FLAG_OVERLAPPED)?, control: open(FILE_FLAG_NO_BUFFERING)? })
    }

    /// Whether the drive still answers.
    pub fn present(&self) -> bool {
        ioctl(&self.control, IOCTL_DISK_GET_LENGTH_INFO, &[], &mut [0; 8]).is_ok()
    }

    /// Moves all the parts, at the same time. Returns when none is in progress any more.
    ///
    /// # Safety
    /// Each part must be valid for its length, for reads or writes according to the direction.
    unsafe fn transfer(&self, direction: Direction, parts: &[(u64, *mut u8, usize)]) -> io::Result<()> {
        EVENTS.with_borrow_mut(|events| {
            for parts in parts.chunks(AT_ONCE) {
                while events.len() < parts.len() {
                    // SAFETY: a new event, owned from here on.
                    events.push(unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0) });
                }
                let handle = HANDLE(self.data.as_raw_handle());
                let mut requests: Vec<OVERLAPPED> = parts.iter().zip(&*events).map(|((offset, ..), e)| {
                    let mut o = OVERLAPPED { hEvent: HANDLE(e.as_raw_handle()), ..Default::default() };
                    o.Anonymous.Anonymous = OVERLAPPED_0_0 { Offset: *offset as u32, OffsetHigh: (*offset >> 32) as u32 };
                    o
                }).collect();
                let mut result: io::Result<()> = Ok(());
                let mut started = 0;
                for ((_, data, len), o) in parts.iter().zip(&mut requests) {
                    // SAFETY: data and request stay where they are until waited for, below.
                    let r = unsafe {
                        match direction {
                            Direction::Read => ReadFile(handle, Some(std::slice::from_raw_parts_mut(*data, *len)), None, Some(o)),
                            Direction::Write => WriteFile(handle, Some(std::slice::from_raw_parts(*data, *len)), None, Some(o)),
                        }
                    };
                    match r {
                        Err(e) if e.code() != ERROR_IO_PENDING.to_hresult() => {
                            result = Err(failure(e));
                            break;
                        }
                        _ => started += 1,
                    }
                }
                for ((_, _, len), o) in parts.iter().zip(&requests).take(started) {
                    let mut moved = 0;
                    // SAFETY: the request was started and is waited for once.
                    match unsafe { GetOverlappedResult(handle, o, &mut moved, true) } {
                        Ok(()) if moved as usize == *len => {}
                        Ok(()) => result = Err(io::ErrorKind::UnexpectedEof.into()),
                        Err(e) => result = Err(failure(e)),
                    }
                }
                result?;
            }
            Ok(())
        })
    }
}

impl Disk for Raw {
    fn len(&self) -> u64 {
        self.len
    }
    fn read(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.read_many(&mut [(offset, buf)])
    }
    fn read_many(&self, parts: &mut [(u64, &mut [u8])]) -> io::Result<()> {
        let parts: Vec<_> = parts.iter_mut().map(|(offset, b)| (*offset, b.as_mut_ptr(), b.len())).collect();
        // SAFETY: the buffers are borrowed for the whole call, and for us alone.
        unsafe { self.transfer(Direction::Read, &parts) }
    }
    fn write(&self, offset: u64, data: &[u8]) -> io::Result<()> {
        if data.as_ptr() as usize % 512 == 0 {
            // SAFETY: the data is borrowed for the whole call, and only read.
            return unsafe { self.transfer(Direction::Write, &[(offset, data.as_ptr().cast_mut(), data.len())]) };
        }
        let mut b = Buf::any(data.len());
        b.copy_from_slice(data);
        self.write(offset, &b)
    }
    fn flush(&self) -> io::Result<()> {
        self.control.sync_all()
    }
}

/// Free bytes and total bytes of the volume that contains `p`.
pub fn space(p: &str) -> io::Result<(u64, u64)> {
    let (p, mut free, mut total) = (wide(p), 0, 0);
    // SAFETY: `p` is terminated.
    unsafe { GetDiskFreeSpaceExW(PCWSTR(p.as_ptr()), None, Some(&mut total), Some(&mut free))? };
    Ok((free, total))
}

/// Label and file system of a volume, empty if it has none.
pub fn about(root: &str) -> (String, String) {
    let (root, mut label, mut name) = (wide(root), [0u16; 64], [0u16; 32]);
    // SAFETY: `root` is terminated.
    match unsafe { GetVolumeInformationW(PCWSTR(root.as_ptr()), Some(&mut label), None, None, None, Some(&mut name)) } {
        Ok(()) => (text(&label), text(&name)),
        Err(_) => Default::default(),
    }
}
