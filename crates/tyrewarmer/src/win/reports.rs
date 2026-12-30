//! Sends the anonymous reports of who chose to. It is done by the window, with the rights of the
//! user: the service, that has them all, never goes out of this computer.

use super::{error, install, measure, now, pipe, registry, service, wide};
use crate::{
    config::{Answer, Request},
    reports::{since, Report, EVERY},
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use windows::{
    core::{w, PCWSTR},
    Win32::Networking::WinHttp::*,
};

/// Where they go: a server and a path, always encrypted. Without it nothing can be sent, and the
/// window does not offer it.
const COLLECTOR: Option<(&str, &str)> = match option_env!("TYREWARMER_COLLECTOR") {
    Some(server) => Some((server, "/report")),
    None => None,
};

/// It exists only if the user turned them on.
#[derive(Serialize, Deserialize)]
struct Choice {
    /// Seconds since 1970, and the same moment as the log writes it.
    sent: u64,
    since: String,
}

fn file(folder: &Path) -> PathBuf {
    folder.join("reports.json")
}

fn seconds() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether they are on, if they can be sent at all.
pub fn on(folder: &Path) -> Option<bool> {
    COLLECTOR.map(|_| file(folder).exists())
}

pub fn turn(folder: &Path, on: bool) -> io::Result<()> {
    if on {
        // The first goes at once: it is what the user has just seen.
        return fs::write(file(folder), serde_json::to_string(&Choice { sent: 0, since: now() })?);
    }
    match fs::remove_file(file(folder)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The number of this Windows, like 26300.
pub fn windows() -> u32 {
    registry(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuild").pop().and_then(|b| b.parse().ok()).unwrap_or(0)
}

/// What would be sent now.
pub fn preview(folder: &Path) -> io::Result<Report> {
    let choice = fs::read(file(folder)).ok().and_then(|c| serde_json::from_slice::<Choice>(&c).ok());
    usage(&choice.map_or_else(now, |c| c.since))
}

/// With the errors after a moment.
fn usage(after: &str) -> io::Result<Report> {
    let Answer::Status(disks) = pipe::ask_from_window(&Request::Status, Duration::from_secs(5))? else { return Err(error("the service gave a wrong answer")) };
    let drives: Vec<_> = disks.into_iter().filter_map(|d| Some((d.clone(), measure::machine(d.letters.split(' ').next()?, Some(&d)).ok()?))).collect();
    let log = fs::read(service::data_folder().join("log.txt")).unwrap_or_default();
    Ok(Report::usage(windows(), &drives, since(&String::from_utf8_lossy(&log), after)))
}

/// Sends the report of this week, if there is one to send. To be called now and then.
pub fn weekly(folder: &Path) -> io::Result<()> {
    if on(folder) != Some(true) || !install::installed() {
        return Ok(());
    }
    let choice: Choice = serde_json::from_slice(&fs::read(file(folder))?)?;
    // The clock may have been wrong, in either direction.
    if (choice.sent..choice.sent.saturating_add(EVERY)).contains(&seconds()) {
        return Ok(());
    }
    let moment = Choice { sent: seconds(), since: now() };
    send(&usage(&choice.since)?)?;
    // Turned off in the meantime.
    if file(folder).exists() { fs::write(file(folder), serde_json::to_string(&moment)?) } else { Ok(()) }
}

struct Handle(*mut core::ffi::c_void);

impl Handle {
    fn new(h: *mut core::ffi::c_void) -> io::Result<Self> {
        if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Self(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: it is valid, and closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

pub fn send(report: &Report) -> io::Result<()> {
    let (server, path) = COLLECTOR.ok_or_else(|| error("there is nowhere to send it"))?;
    let (server, path, body) = (wide(server), wide(path), report.json());
    // SAFETY: the texts end with a zero, and with the body they outlive the calls. A handle is closed
    // before the one it comes from.
    unsafe {
        let session = Handle::new(WinHttpOpen(w!("TyreWarmer"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 10_000)?;
        let connection = Handle::new(WinHttpConnect(session.0, PCWSTR(server.as_ptr()), INTERNET_DEFAULT_HTTPS_PORT as u16, 0))?;
        let request = Handle::new(WinHttpOpenRequest(connection.0, w!("POST"), PCWSTR(path.as_ptr()), None, None, std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        // Nowhere else, whatever the answer is.
        WinHttpSetOption(Some(request.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes()))?;
        let size = body.len() as u32;
        WinHttpSendRequest(request.0, Some(&wide("Content-Type: application/json")[..30]), Some(body.as_ptr().cast()), size, size, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let (mut status, mut four) = (0u32, 4u32);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, None, Some((&raw mut status).cast()), &mut four, std::ptr::null_mut())?;
        if status == 204 { Ok(()) } else { Err(error(format!("the collector answered {status}"))) }
    }
}
