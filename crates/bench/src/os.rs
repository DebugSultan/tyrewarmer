//! The few things that need the operating system.

use std::{io, path::Path};

#[cfg(windows)]
pub fn purge_file_cache() -> Result<(), String> {
    use windows::{
        core::w,
        Win32::{Foundation::*, Security::*, System::Threading::*},
    };
    #[link(name = "ntdll")]
    extern "system" {
        fn NtSetSystemInformation(class: i32, info: *const std::ffi::c_void, len: u32) -> NTSTATUS;
    }
    const SYSTEM_MEMORY_LIST_INFORMATION: i32 = 80;
    const FLUSH_MODIFIED: u32 = 3;
    const PURGE_STANDBY: u32 = 4;
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).map_err(|e| e.to_string())?;
        for name in [w!("SeProfileSingleProcessPrivilege"), w!("SeIncreaseQuotaPrivilege")] {
            let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
            LookupPrivilegeValueW(None, name, &mut tp.Privileges[0].Luid).map_err(|e| e.to_string())?;
            tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
            AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).map_err(|e| e.to_string())?;
        }
        let _ = CloseHandle(token);
        for command in [FLUSH_MODIFIED, PURGE_STANDBY] {
            let status = NtSetSystemInformation(SYSTEM_MEMORY_LIST_INFORMATION, &command as *const u32 as *const _, 4);
            if status.is_err() {
                return Err(format!("status {:08x}, run as administrator", status.0));
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
pub fn read_mapped(path: &Path, each: &mut dyn FnMut(u64, &[u8])) -> io::Result<u64> {
    use std::os::windows::io::AsRawHandle;
    use windows::{
        core::PCWSTR,
        Win32::{Foundation::*, System::Memory::*},
    };
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(0);
    }
    unsafe {
        let map = CreateFileMappingW(HANDLE(file.as_raw_handle()), None, PAGE_READONLY, 0, 0, PCWSTR::null())?;
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        let data = std::slice::from_raw_parts(view.Value as *const u8, len as usize);
        // Backwards, so that nothing can cheat by reading ahead sequentially.
        for (i, chunk) in data.chunks(1 << 20).enumerate().rev() {
            each((i as u64) << 20, chunk);
        }
        UnmapViewOfFile(view)?;
        CloseHandle(map)?;
    }
    Ok(len)
}

#[cfg(not(windows))]
pub fn purge_file_cache() -> Result<(), String> {
    Err("only on Windows".into())
}

#[cfg(not(windows))]
pub fn read_mapped(_: &Path, _: &mut dyn FnMut(u64, &[u8])) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}
