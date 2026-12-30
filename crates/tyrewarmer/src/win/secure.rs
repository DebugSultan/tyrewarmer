//! Keeps unprivileged programs away from what a service with full powers relies on.

use super::{error, install, service::log, wide};
use std::{
    fs, io,
    net::{SocketAddr, TcpStream},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        NetworkManagement::IpHelper::*,
        Networking::WinSock::AF_INET,
        Security::{Authorization::*, *},
        Storage::FileSystem::*,
        System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
        System::Pipes::ImpersonateNamedPipeClient,
        System::Threading::{GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken},
    },
};

/// Only the system and the administrators.
pub const PRIVATE: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
/// As above, and everyone can read.
pub const READABLE: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FRFX;;;BU)";

/// Creates a folder with these permissions, or sets them if it is there already.
///
/// Anyone may have made it first, to leave in it something that we would trust: if others than the
/// administrators could write there it is refused, and what is inside is not touched.
pub fn folder(path: &Path, sddl: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let (name, d) = (wide(path), Descriptor::new(sddl)?);
    // SAFETY: the name is terminated, and the descriptor outlives the call.
    match unsafe { CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&d.get())) } {
        Ok(()) => return Ok(()),
        Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => {}
        Err(e) => return Err(e.into()),
    }
    // Held open, and not to be renamed or deleted, so that it is the same one until the end. If it
    // is a link, this is the link.
    let f = fs::OpenOptions::new()
        .access_mode((READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0)
        .open(path)?;
    let kind = f.metadata()?;
    if !kind.is_dir() || kind.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !only_administrators_write(&f)? {
        return Err(error(format!("{} was not made by TyreWarmer, or others can write in it: remove it or rename it, then try again", path.display())));
    }
    let (mut owner, mut dacl, mut has, mut default) = (PSID::default(), std::ptr::null_mut(), false.into(), false.into());
    // SAFETY: the owner and the list point inside the descriptor, which outlives the calls.
    unsafe {
        GetSecurityDescriptorOwner(d.0, &mut owner, &mut default)?;
        GetSecurityDescriptorDacl(d.0, &mut has, &mut dacl, &mut default)?;
        let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        SetSecurityInfo(HANDLE(f.as_raw_handle()), SE_FILE_OBJECT, info, Some(owner), None, Some(dacl), None).ok()?;
    }
    Ok(())
}

/// Whether nobody but the administrators and the system owns this, or can change it.
fn only_administrators_write(f: &fs::File) -> io::Result<bool> {
    let (mut owner, mut dacl, mut d) = (PSID::default(), std::ptr::null_mut(), PSECURITY_DESCRIPTOR::default());
    // SAFETY: the owner, the list and its entries point inside the descriptor, freed at the end.
    // Every entry is as long as its kind says, and only allowed and denied ones are looked into.
    unsafe {
        GetSecurityInfo(HANDLE(f.as_raw_handle()), SE_FILE_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION, Some(&mut owner), None, Some(&mut dacl), None, Some(&mut d)).ok()?;
        let trusted = |sid| [WinBuiltinAdministratorsSid, WinLocalSystemSid].into_iter().any(|k| IsWellKnownSid(sid, k).as_bool());
        // Without a list everyone can do everything.
        let mut good = trusted(owner) && !dacl.is_null();
        for i in 0..if good { u32::from((*dacl).AceCount) } else { 0 } {
            let mut entry = std::ptr::null_mut();
            good &= GetAce(dacl, i, &mut entry).is_ok() && {
                let e = &*entry.cast::<ACCESS_ALLOWED_ACE>();
                match u32::from(e.Header.AceType) {
                    ACCESS_DENIED_ACE_TYPE => true,
                    ACCESS_ALLOWED_ACE_TYPE => trusted(PSID((&raw const e.SidStart).cast_mut().cast())) || e.Mask & !(FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0 == 0,
                    _ => false,
                }
            };
        }
        LocalFree(Some(HLOCAL(d.0)));
        Ok(good)
    }
}

/// Permissions in the form Windows wants.
pub struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(sddl: &str) -> io::Result<Self> {
        let (sddl, mut d) = (wide(sddl), PSECURITY_DESCRIPTOR::default());
        // SAFETY: the text is terminated; what is allocated is freed on drop.
        unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), 1, &mut d, None)? };
        Ok(Self(d))
    }
    /// Valid as long as `self`.
    pub fn get(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: self.0 .0, bInheritHandle: false.into() }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the system, and only freed here.
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

pub fn attributes(sddl: &str) -> io::Result<Descriptor> {
    Descriptor::new(sddl)
}

pub fn enable_privilege(name: PCWSTR) -> io::Result<()> {
    // SAFETY: the token is ours and closed at the end.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token)?;
        let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        let r = LookupPrivilegeValueW(None, name, &mut tp.Privileges[0].Luid).and_then(|()| {
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None)
        });
        let _ = CloseHandle(token);
        Ok(r?)
    }
}

/// Whether who is at the other end of a pipe is one of the administrators, even if working without
/// their rights now, as Windows does until it asks. To be called after reading from it.
pub fn is_administrators(pipe: &fs::File) -> bool {
    let groups = || -> io::Result<Vec<u64>> {
        // SAFETY: the token is closed at the end. The buffer is as long as stated, and aligned.
        unsafe {
            ImpersonateNamedPipeClient(HANDLE(pipe.as_raw_handle()))?;
            let mut token = HANDLE::default();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut token);
            // Nothing else may be done as someone else.
            RevertToSelf()?;
            opened?;
            let mut size = 0;
            let _ = GetTokenInformation(token, TokenGroups, None, 0, &mut size);
            let mut buf = vec![0u64; size as usize / 8 + 1];
            let got = GetTokenInformation(token, TokenGroups, Some(buf.as_mut_ptr().cast()), size, &mut size);
            let _ = CloseHandle(token);
            got?;
            Ok(buf)
        }
    };
    groups().is_ok_and(|buf| {
        // SAFETY: Windows filled it with a count and as many entries, which point inside of it.
        unsafe {
            let g = buf.as_ptr().cast::<TOKEN_GROUPS>();
            let all = std::slice::from_raw_parts((&raw const (*g).Groups).cast::<SID_AND_ATTRIBUTES>(), (*g).GroupCount as usize);
            all.iter().any(|s| IsWellKnownSid(s.Sid, WinBuiltinAdministratorsSid).as_bool())
        }
    })
}

/// Creates the file for the copies, without the hours it would take to fill it with zeros. What
/// was on that part of the SSD can be read through it, but only by who can read the SSD anyway.
pub fn create_cache_file(path: &Path, len: u64) -> io::Result<()> {
    folder(path.parent().ok_or_else(|| error("no folder"))?, PRIVATE)?;
    let _ = fs::remove_file(path);
    // Needed already when the file is opened.
    enable_privilege(w!("SeManageVolumePrivilege"))?;
    let f = fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let made = f.set_len(len).and_then(|()| {
        // SAFETY: the handle is valid.
        unsafe { SetFileValidData(HANDLE(f.as_raw_handle()), len as i64)? };
        // The rest has what the deleted files left there, but not where we look for our own.
        std::io::Write::write_all(&mut &f, &vec![0; len.min(1 << 20) as usize])?;
        f.sync_all()
    });
    if made.is_err() {
        drop(f);
        let _ = fs::remove_file(path);
    }
    made
}

/// Whether the other end of a local connection is the iSCSI initiator. Any other program must not
/// reach the sectors of the drive.
pub fn is_initiator(stream: &TcpStream) -> bool {
    const KERNEL: u32 = 4;
    let owner = owner(stream);
    // Its sockets belong to the kernel, or to its service when that is what asked to connect.
    let good = owner.is_some_and(|p| p == KERNEL || Some(p) == install::initiator_process());
    if !good {
        log(format!("refused a connection from process {owner:?}"));
    }
    good
}

/// Process at the other end of a local connection.
fn owner(stream: &TcpStream) -> Option<u32> {
    let (Ok(SocketAddr::V4(peer)), Ok(SocketAddr::V4(local))) = (stream.peer_addr(), stream.local_addr()) else { return None };
    let is_it = |r: &&MIB_TCPROW_OWNER_PID| {
        let addr = |ip: u32, port: u32| SocketAddr::from((ip.to_ne_bytes(), u16::from_be(port as u16)));
        addr(r.dwLocalAddr, r.dwLocalPort) == SocketAddr::V4(peer) && addr(r.dwRemoteAddr, r.dwRemotePort) == SocketAddr::V4(local)
    };
    let mut table = vec![0u32; 16384];
    loop {
        let mut size = (table.len() * 4) as u32;
        // SAFETY: the table has the size stated, and is aligned like its rows.
        unsafe {
            match WIN32_ERROR(GetExtendedTcpTable(Some(table.as_mut_ptr().cast()), &mut size, false, u32::from(AF_INET.0), TCP_TABLE_OWNER_PID_CONNECTIONS, 0)) {
                ERROR_INSUFFICIENT_BUFFER => table.resize(size as usize / 4 + 1024, 0),
                NO_ERROR => {
                    let rows = std::slice::from_raw_parts(table.as_ptr().add(1).cast::<MIB_TCPROW_OWNER_PID>(), table[0] as usize);
                    return rows.iter().find(is_it).map(|r| r.dwOwningPid);
                }
                _ => return None,
            }
        }
    }
}
