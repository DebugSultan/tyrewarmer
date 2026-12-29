//! Who has something open on a volume.

use super::text;
use crate::win::secure;
use std::{
    collections::{BTreeMap, HashMap},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::mpsc::{channel, Sender},
    time::{Duration, Instant},
};
use windows::{
    core::{w, PWSTR},
    Wdk::{
        Foundation::{NtQueryObject, OBJECT_INFORMATION_CLASS},
        System::SystemInformation::{NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS},
    },
    Win32::{
        Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING},
        Storage::FileSystem::{GetFileType, FILE_TYPE_DISK},
        System::Threading::{GetCurrentProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_DUP_HANDLE, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION},
    },
};

/// `SystemExtendedHandleInformation`: how many, a reserved word, and five words for each.
const HANDLES: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(64);
const WORDS: usize = 5;
/// `ObjectNameInformation`.
const NAME: OBJECT_INFORMATION_CLASS = OBJECT_INFORMATION_CLASS(1);
const ENOUGH: Duration = Duration::from_secs(5);

/// The programs that have something open on a volume, given its device, with one of the files.
/// Those that Windows protects, like the antivirus, cannot be seen.
pub fn of(device: &str) -> BTreeMap<String, String> {
    let (send, receive) = channel();
    let device = device.to_string();
    // Some handles, of pipes for example, make who asks about them wait for as long as they like.
    std::thread::spawn(move || look(&device, &send));
    let (end, mut found) = (Instant::now() + ENOUGH, BTreeMap::new());
    while let Ok((program, file)) = receive.recv_timeout(end.saturating_duration_since(Instant::now())) {
        found.entry(program).or_insert(file);
    }
    found
}

fn look(device: &str, found: &Sender<(String, String)>) {
    let _ = secure::enable_privilege(w!("SeDebugPrivilege"));
    // Tells which of the many kinds of objects is a file.
    let Ok(mine) = std::env::current_exe().and_then(std::fs::File::open) else { return };
    let mut all = vec![0u64; 1 << 20];
    loop {
        let mut size = 0;
        // SAFETY: the length is that of the buffer.
        let r = unsafe { NtQuerySystemInformation(HANDLES, all.as_mut_ptr().cast(), (all.len() * 8) as u32, &mut size) };
        if r == STATUS_INFO_LENGTH_MISMATCH && all.len() < 1 << 26 {
            all.resize(all.len() * 2, 0);
            continue;
        }
        if r.is_err() {
            return;
        }
        break;
    }
    let entries = || all[2..].as_chunks::<WORDS>().0.iter().take(all[0] as usize);
    // The number of the kind is in the upper half of the second half of the fourth word.
    let kind = |e: &[u64; WORDS]| (e[3] >> 48) as u16;
    let me = u64::from(std::process::id());
    let Some(file) = entries().find(|e| e[1] == me && e[2] == mine.as_raw_handle() as u64).map(kind) else { return };
    let mut programs: HashMap<u64, Option<(OwnedHandle, String)>> = HashMap::new();
    for e in entries().filter(|e| e[1] != me && kind(e) == file) {
        let program = programs.entry(e[1]).or_insert_with(|| open(e[1] as u32));
        let Some((process, name)) = program else { continue };
        let mut copy = HANDLE::default();
        // SAFETY: both processes are open, and the copy is owned from here on.
        let copy = unsafe {
            if DuplicateHandle(HANDLE(process.as_raw_handle()), HANDLE(e[2] as *mut _), GetCurrentProcess(), &mut copy, 0, false, DUPLICATE_SAME_ACCESS).is_err() {
                continue;
            }
            OwnedHandle::from_raw_handle(copy.0)
        };
        // SAFETY: the handle is valid.
        if unsafe { GetFileType(HANDLE(copy.as_raw_handle())) } != FILE_TYPE_DISK {
            continue;
        }
        if let Some(rest) = path(&copy).as_deref().and_then(|p| p.strip_prefix(device)).filter(|r| r.is_empty() || r.starts_with('\\')) {
            if found.send((name.clone(), rest.to_string())).is_err() {
                return;
            }
        }
    }
}

fn open(process: u32) -> Option<(OwnedHandle, String)> {
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    // SAFETY: the handle is owned from here on, and the length is that of the buffer.
    let process = unsafe {
        let p = OwnedHandle::from_raw_handle(OpenProcess(PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?.0);
        QueryFullProcessImageNameW(HANDLE(p.as_raw_handle()), PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len).ok()?;
        p
    };
    let name = text(&name);
    Some((process, name.rsplit('\\').next()?.to_string()))
}

/// The device and the path of an open file.
fn path(file: &OwnedHandle) -> Option<String> {
    let mut b = [0u64; 4096];
    // SAFETY: the length is that of the buffer, aligned like the string that comes first; its text
    // is in the buffer too.
    unsafe {
        NtQueryObject(Some(HANDLE(file.as_raw_handle())), NAME, Some(b.as_mut_ptr().cast()), size_of_val(&b) as u32, None).ok().ok()?;
        let s = &*b.as_ptr().cast::<UNICODE_STRING>();
        (!s.Buffer.is_null()).then(|| String::from_utf16_lossy(std::slice::from_raw_parts(s.Buffer.0, s.Length as usize / 2)))
    }
}
