//! The places where Windows shows a program: the Start menu, and what starts with it.

use super::{error, service::log, wide};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use windows::{
    core::{w, Interface, HSTRING, PCWSTR},
    Win32::{
        Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT},
        System::{Com::*, Registry::*},
        UI::Shell::{IShellLinkW, ShellLink},
    },
};

const RUN: PCWSTR = w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run");
const NAME: PCWSTR = w!("TyreWarmer");

fn shortcut() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramData").unwrap_or_else(|| r"C:\ProgramData".into())).join(r"Microsoft\Windows\Start Menu\Programs\TyreWarmer.lnk")
}

/// Puts the window in the Start menu, and the icon near the clock at every start. The drives work
/// without them.
pub fn integrate(program: &Path) {
    let command = wide(format!("\"{}\" tray", program.display()));
    // SAFETY: the names and the value end with a zero, and the size is in bytes.
    let run = unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, RUN, NAME, REG_SZ.0, Some(command.as_ptr().cast()), command.len() as u32 * 2) }.ok();
    for e in [run.map_err(io::Error::from), link(program)].into_iter().filter_map(Result::err) {
        log(format!("the window will not be easy to find: {e}"));
    }
}

fn link(program: &Path) -> io::Result<()> {
    // SAFETY: plain calls on objects that live until the end.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        l.SetPath(&HSTRING::from(program.as_os_str()))?;
        l.SetArguments(w!("window"))?;
        l.SetDescription(w!("SSD cache for hard drives"))?;
        l.cast::<IPersistFile>()?.Save(&HSTRING::from(shortcut().as_os_str()), true)?;
    }
    Ok(())
}

/// Undoes [`integrate`].
pub fn forget() {
    // SAFETY: the names end with a zero.
    let _ = unsafe { RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, RUN, NAME) };
    let _ = fs::remove_file(shortcut());
}

/// Deletes a file. One that is running cannot be deleted, but it can be moved: its place is free at
/// once, and the rest goes at the next restart.
pub fn put_aside(file: &Path) {
    if !file.exists() || fs::remove_file(file).is_ok() {
        return;
    }
    let moment = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let old = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join(format!(r"Temp\TyreWarmer-{moment:x}.old"));
    let moved = fs::rename(file, &old).and_then(|()| {
        // SAFETY: the name ends with a zero.
        unsafe { MoveFileExW(&HSTRING::from(old.as_os_str()), None, MOVEFILE_DELAY_UNTIL_REBOOT) }.map_err(|e| error(e.to_string()))
    });
    if let Err(e) = moved {
        log(format!("{} was not deleted: {e}", file.display()));
    }
}
