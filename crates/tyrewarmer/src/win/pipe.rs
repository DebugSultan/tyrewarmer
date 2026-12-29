//! Requests of the command line to the service. Only administrators can open the pipe.

use super::{error, secure, wide};
use crate::config::{Answer, Request};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    time::Duration,
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION},
        System::Pipes::*,
    },
};

const NAME: &str = r"\\.\pipe\TyreWarmer";
const MAX_MESSAGE: u32 = 1 << 20;

fn send(f: &mut File, message: &impl serde::Serialize) -> io::Result<()> {
    let m = serde_json::to_vec(message)?;
    f.write_all(&[&(m.len() as u32).to_le_bytes()[..], &m].concat())
}

fn receive<T: serde::de::DeserializeOwned>(f: &mut File) -> io::Result<T> {
    let mut len = [0; 4];
    f.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_MESSAGE {
        return Err(error("message too long"));
    }
    let mut m = vec![0; len as usize];
    f.read_exact(&mut m)?;
    Ok(serde_json::from_slice(&m)?)
}

/// Answers one client at a time, forever.
pub fn serve(answer: impl Fn(Request) -> Answer) -> io::Result<()> {
    let name = wide(NAME);
    let access = secure::attributes("D:P(A;;GA;;;SY)(A;;GA;;;BA)")?;
    // SAFETY: the name is terminated and the attributes live as long as the call.
    let mut pipe = unsafe {
        // The first instance: if someone else owns the name already, better not to work at all.
        let h = CreateNamedPipeW(PCWSTR(name.as_ptr()), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 65536, 65536, 0, Some(&access.get()));
        if h.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(h.0)
    };
    loop {
        // SAFETY: the handle is valid for the whole loop.
        if let Err(e) = unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) } {
            if e.code() != ERROR_PIPE_CONNECTED.to_hresult() {
                return Err(e.into());
            }
        }
        if let Ok(r) = receive(&mut pipe) {
            let _ = send(&mut pipe, &answer(r));
            let _ = pipe.sync_all(); // until the client has read it
        }
        // SAFETY: as above.
        unsafe { DisconnectNamedPipe(HANDLE(pipe.as_raw_handle()))? };
    }
}

/// Sends a request to the service. Waits for `patience` if it is not listening yet.
pub fn ask(request: &Request, patience: Duration) -> io::Result<Answer> {
    let end = std::time::Instant::now() + patience;
    loop {
        // The service may learn who we are, but not act on our behalf.
        match OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(NAME) {
            Ok(mut f) => {
                send(&mut f, request)?;
                return receive(&mut f);
            }
            Err(e) if std::time::Instant::now() > end => {
                return Err(match e.kind() {
                    io::ErrorKind::NotFound => error("the service is not running"),
                    io::ErrorKind::PermissionDenied => error("run this command as administrator"),
                    _ if e.raw_os_error() == Some(ERROR_PIPE_BUSY.0 as i32) => error("the service is busy with another command"),
                    _ => e,
                })
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(error("run this command as administrator")),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}
