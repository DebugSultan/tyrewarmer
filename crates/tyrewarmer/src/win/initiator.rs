//! The iSCSI initiator that is part of Windows.

use super::{error, text, wide};
use std::{
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    io, mem,
    time::{Duration, Instant},
};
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

static RUNNING: AtomicUsize = AtomicUsize::new(0);

/// Whether no call is still running, not even one that was given up.
pub fn idle() -> bool {
    RUNNING.load(SeqCst) == 0
}

/// Calls into the initiator can block for as long as it is busy with something else, such as a
/// login that a process that no longer exists had asked for. The drive must not wait with them.
///
/// Those that were given up may still finish later, a login among them: see [`idle`].
fn limited<T: Send + 'static>(call: impl FnOnce() -> io::Result<T> + Send + 'static) -> io::Result<T> {
    let (done, result) = crossbeam_channel::bounded(1);
    RUNNING.fetch_add(1, SeqCst);
    std::thread::spawn(move || {
        let r = call();
        RUNNING.fetch_sub(1, SeqCst);
        done.send(r)
    });
    result.recv_timeout(PATIENCE).unwrap_or_else(|_| Err(error("the iSCSI initiator of Windows does not answer")))
}

/// A session, which outlives a crash of the service.
pub struct Found {
    target: String,
    pub session: Session,
    /// Where it is connected: nowhere, while it tries to reconnect.
    ports: Vec<u16>,
}

impl Found {
    /// Whether it is connected to a port, or may be trying to.
    pub fn may_reach(&self, port: u16) -> bool {
        self.ports.is_empty() || self.reaches(port)
    }

    pub fn reaches(&self, port: u16) -> bool {
        self.ports.contains(&port)
    }
}

/// The sessions with a target.
pub fn sessions(target: &str) -> io::Result<Vec<Found>> {
    Ok(all()?.into_iter().filter(|f| f.target == target).collect())
}

/// Ends every session with a target. True only if it is certain that there are none.
pub fn end(target: &str, patience: Duration) -> bool {
    for f in sessions(target).unwrap_or_default() {
        let _ = logout(target, f.session, patience);
    }
    sessions(target).is_ok_and(|left| left.is_empty())
}

/// The session left with a target, once it is seen to be connected to `port`. Windows reconnects on
/// its own, but only to the port it knows: one that leads elsewhere, or nowhere, is ended.
pub fn recover(target: &str, port: u16, patience: Duration) -> io::Result<Option<Session>> {
    let end_at = Instant::now() + patience;
    loop {
        match &sessions(target)?[..] {
            [] => return Ok(None),
            [f] if f.reaches(port) => return Ok(Some(f.session)),
            [f] if f.may_reach(port) && Instant::now() < end_at => std::thread::sleep(Duration::from_millis(50)),
            _ if end(target, Duration::from_secs(10)) => return Ok(None),
            _ => return Err(error("Windows does not let go of an old connection yet. If this does not go away, restart the computer")),
        }
    }
}

fn all() -> io::Result<Vec<Found>> {
    limited(|| {
        let mut bytes = 0u32;
        loop {
            let mut buffer = vec![0u64; bytes as usize / 8 + 1];
            let (mut size, mut count) = ((buffer.len() * 8) as u32, 0);
            // SAFETY: the buffer has the size stated and the alignment of the structures; the
            // names it points to are inside of it.
            unsafe {
                match GetIScsiSessionListW(&mut size, &mut count, buffer.as_mut_ptr().cast()) {
                    0 => {
                        let list = std::slice::from_raw_parts(buffer.as_ptr().cast::<ISCSI_SESSION_INFOW>(), count as usize);
                        // The first name is missing while the session is not connected.
                        let name = |s: &ISCSI_SESSION_INFOW| [s.TargetNodeName, s.TargetName].iter().filter(|n| !n.is_null()).find_map(|n| n.to_string().ok()).unwrap_or_default();
                        let ports = |s: &ISCSI_SESSION_INFOW| match s.Connections.is_null() {
                            true => Vec::new(),
                            false => std::slice::from_raw_parts(s.Connections, s.ConnectionCount as usize).iter().map(|c| c.TargetSocket).collect(),
                        };
                        return Ok(list.iter().map(|s| Found { target: name(s), session: s.SessionId, ports: ports(s) }).collect());
                    }
                    e if e == ERROR_INSUFFICIENT_BUFFER.0 => bytes = size.max(bytes * 2 + 1024),
                    e => return check("sessions", e).map(|()| Vec::new()),
                }
            }
        }
    })
}

/// Drives that belong to a target. When it does not answer, whoever opens them waits a minute.
pub fn drives() -> Vec<u32> {
    let all = all().unwrap_or_default();
    all.into_iter().filter_map(|f| drive_of(f.session, Duration::ZERO).ok()).collect()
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

/// Ends a session. Windows refuses while a program has the disk open, and there are some that look
/// at every new disk: it is asked again for as long as `patience`.
pub fn logout(target: &str, session: Session, patience: Duration) -> io::Result<()> {
    const BUSY: u32 = 0xefff_0040;
    let end = Instant::now() + patience;
    loop {
        let r = limited(move || {
            let mut session = session;
            // SAFETY: the pointer is valid.
            Ok(unsafe { LogoutIScsiTarget(&mut session) })
        })?;
        if r != BUSY || Instant::now() > end {
            let name = wide(target);
            // SAFETY: the name is terminated.
            let _ = unsafe { RemoveIScsiStaticTargetW(PCWSTR(name.as_ptr())) };
            return check("logout", r);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Number of the physical drive that a session made appear.
pub fn drive_of(session: Session, wait: Duration) -> io::Result<u32> {
    limited(move || find_drive(session, wait))
}

fn find_drive(mut session: Session, wait: Duration) -> io::Result<u32> {
    let end = Instant::now() + wait;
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
        if Instant::now() > end {
            return Err(error("the disk did not appear"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
