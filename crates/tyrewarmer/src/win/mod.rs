//! Everything that needs Windows.

pub mod drive;
pub mod initiator;
pub mod install;
pub mod measure;
pub mod pipe;
pub mod port;
pub mod reports;
pub mod secure;
pub mod service;
pub mod shell;
pub mod users;
pub mod window;

use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt};
use windows::{
    core::PCWSTR,
    Win32::System::{Registry::*, SystemInformation::GetLocalTime},
};

pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Text up to the first zero.
pub fn text(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
}

pub fn error(what: impl Into<String>) -> io::Error {
    io::Error::other(what.into())
}

pub fn now() -> String {
    // SAFETY: no arguments.
    let t = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Strings of a value of the local machine; empty if it is missing.
fn registry(key: &str, value: &str) -> Vec<String> {
    let (key, value, mut data, mut size) = (wide(key), wide(value), vec![0u16; 4096], 8192);
    // SAFETY: the names are terminated and `size` is that of `data`, in bytes.
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()), RRF_RT_REG_SZ | RRF_RT_REG_MULTI_SZ, None, Some(data.as_mut_ptr().cast()), Some(&mut size)) };
    if r.is_err() {
        return vec![];
    }
    data[..size as usize / 2].split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// Paging files in use, like `\??\C:\pagefile.sys`.
pub fn paging_files() -> Vec<String> {
    registry(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management", "ExistingPageFiles")
}

/// Volume the computer starts from, like `\Device\HarddiskVolume1`: not always that of Windows.
pub fn boot_device() -> Option<String> {
    registry(r"SYSTEM\Setup", "SystemPartition").pop()
}

/// Writes to the disk what Windows was asked to remember across restarts. On its own it would do it
/// up to a minute later, and a power cut would leave a drive offline with nobody to bring it back.
pub fn settle() {
    let name = wide("SYSTEM");
    let mut key = HKEY::default();
    // SAFETY: the name ends with a zero, and the key is closed once.
    unsafe {
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(name.as_ptr()), None, KEY_QUERY_VALUE, &mut key).is_ok() {
            let _ = RegFlushKey(key);
            let _ = RegCloseKey(key);
        }
    }
}
