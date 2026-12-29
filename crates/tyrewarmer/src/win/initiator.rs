//! The iSCSI initiator that is part of Windows.

use super::{error, text, wide};
use std::{io, mem, time::Duration};
use windows::{
    core::PCWSTR,
    Win32::{Foundation::ERROR_INSUFFICIENT_BUFFER, Storage::IscsiDisc::*},
};

pub type Session = ISCSI_UNIQUE_SESSION_ID;

const ANY_PORT: u32 = u32::MAX;
const PATIENCE: Duration = Duration::from_secs(30);

fn check(what: &str, code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(error(format!("iSCSI initiator, {what}: error {code:#010x}")))
    }
}

fn portal(port: u16) -> ISCSI_TARGET_PORTALW {
    let mut p = ISCSI_TARGET_PORTALW { Socket: port, ..Default::default() };
    for (to, from) in p.Address.iter_mut().zip("127.0.0.1".encode_utf16()) {
        *to = from;
    }
    p
}

/// Calls into the initiator can block for as long as it is busy with something else, such as a
/// login that a process that no longer exists had asked for. The drive must not wait with them.
fn limited<T: Send + 'static>(call: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    let (done, result) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || done.send(call()));
    result.recv_timeout(PATIENCE).unwrap_or_else(|_| Err(error("the iSCSI initiator of Windows does not answer")))
}

/// The session with a target, if there is one: it outlives a crash of the service.
pub fn session(target: &str) -> io::Result<Option<Session>> {
    let target = target.to_string();
    limited(move || Ok(find_session(&target)))
}

fn find_session(target: &str) -> Option<Session> {
    let mut bytes = 0u32;
    loop {
        let mut buffer = vec![0u64; bytes as usize / 8 + 1];
        let (mut size, mut count) = ((buffer.len() * 8) as u32, 0);
        // SAFETY: the buffer has the size stated and the alignment of the structures; the names
        // it points to are inside of it.
        unsafe {
            match GetIScsiSessionListW(&mut size, &mut count, buffer.as_mut_ptr().cast()) {
                0 => {
                    let list = std::slice::from_raw_parts(buffer.as_ptr().cast::<ISCSI_SESSION_INFOW>(), count as usize);
                    return list.iter().find(|s| !s.TargetNodeName.is_null() && s.TargetNodeName.to_string().is_ok_and(|n| n == target)).map(|s| s.SessionId);
                }
                e if e == ERROR_INSUFFICIENT_BUFFER.0 => bytes = size.max(bytes * 2 + 1024),
                _ => return None,
            }
        }
    }
}

/// Connects to a target.
pub fn login(target: &str, port: u16) -> io::Result<Session> {
    let target = target.to_string();
    limited(move || try_login(&target, port))
}

fn try_login(target: &str, port: u16) -> io::Result<Session> {
    let (name, mut portal) = (wide(target), portal(port));
    let mut group = ISCSI_TARGET_PORTAL_GROUPW { Count: 1, Portals: [portal] };
    let (mut session, mut connection) = Default::default();
    // SAFETY: all the pointers are valid for the duration of the calls, null where optional.
    unsafe {
        // Naming the target here avoids a discovery, and leaves nothing behind after a restart.
        let _ = AddIScsiStaticTargetW(PCWSTR(name.as_ptr()), PCWSTR::null(), 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), &mut group);
        let r = LoginIScsiTargetW(PCWSTR(name.as_ptr()), 0, PCWSTR::null(), ANY_PORT, &mut portal, 0, std::ptr::null_mut(), std::ptr::null_mut(), None, 0, &mut session, &mut connection);
        check("login", r)?;
    }
    Ok(session)
}

pub fn logout(target: &str, session: Session) -> io::Result<()> {
    let target = target.to_string();
    limited(move || try_logout(&target, session))
}

fn try_logout(target: &str, mut session: Session) -> io::Result<()> {
    let name = wide(target);
    // SAFETY: the pointers are valid.
    unsafe {
        let r = LogoutIScsiTarget(&mut session);
        let _ = RemoveIScsiStaticTargetW(PCWSTR(name.as_ptr()));
        check("logout", r)
    }
}

/// Number of the physical drive that a session made appear.
pub fn drive_of(session: Session, wait: Duration) -> io::Result<u32> {
    limited(move || find_drive(session, wait))
}

fn find_drive(mut session: Session, wait: Duration) -> io::Result<u32> {
    let end = std::time::Instant::now() + wait;
    loop {
        let mut devices: Vec<ISCSI_DEVICE_ON_SESSIONW> = vec![unsafe { mem::zeroed() }; 4];
        let mut count = devices.len() as u32;
        // SAFETY: the array has the length stated.
        if unsafe { GetDevicesForIScsiSessionW(&mut session, &mut count, devices.as_mut_ptr()) } == 0 {
            for d in &devices[..count as usize] {
                if let Some(n) = text(&d.LegacyName).to_lowercase().strip_prefix(r"\\.\physicaldrive").and_then(|n| n.parse().ok()) {
                    return Ok(n);
                }
            }
        }
        if std::time::Instant::now() > end {
            return Err(error("the disk did not appear"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
