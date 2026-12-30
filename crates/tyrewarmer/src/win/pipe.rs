//! Requests of the command line and of the window to the service.

use super::{error, secure, wide};
use crate::config::{Answer, Request};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE},
        Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_GENERIC_WRITE, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION},
        System::Pipes::*,
    },
};

const NAME: &str = r"\\.\pipe\TyreWarmer";
const WINDOW: &str = r"\\.\pipe\TyreWarmer-window";
/// To read and to write, but not to make another pipe with this name and answer in our place.
const WINDOW_ACCESS: u32 = 0x0012_019b;
/// How the names of the pipes begin where a command says how it goes, and the lines with an error.
pub const TELL: &str = r"\\.\pipe\TyreWarmer-tell-";
pub const WRONG: char = '\u{1}';
pub const NOT_ALLOWED: &str = "only an administrator can do that";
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

/// Makes the pipe. If someone else owns the name already, better not to work at all.
pub fn listen(name: &str, sddl: &str) -> io::Result<File> {
    let (name, access) = (wide(name), secure::attributes(sddl)?);
    // SAFETY: the name is terminated and the attributes live as long as the call.
    unsafe {
        let h = CreateNamedPipeW(PCWSTR(name.as_ptr()), PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 65536, 65536, 0, Some(&access.get()));
        if h.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_handle(h.0))
    }
}

/// Waits for a client.
pub fn accept(pipe: &File) -> io::Result<()> {
    // SAFETY: the handle is valid during the call.
    match unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) } {
        Err(e) if e.code() != ERROR_PIPE_CONNECTED.to_hresult() => Err(e.into()),
        _ => Ok(()),
    }
}

/// The window that started this program, if one did.
static LISTENER: OnceLock<Mutex<File>> = OnceLock::new();

/// Says something to who started this program: the window, or a terminal.
pub fn say(what: &str) {
    match LISTENER.get() {
        // If it was closed, what was asked is done anyway.
        Some(l) => drop(l.lock().unwrap().write_all(format!("{what}\n").as_bytes())),
        None => println!("{what}"),
    }
}

/// The same for what went wrong.
pub fn complain(what: &str) {
    if LISTENER.get().is_some() { say(&format!("{WRONG}{what}")) } else { eprintln!("{what}") }
}

/// From now on what this program says goes to the window that started it.
pub fn tell(name: &str) -> io::Result<()> {
    if !name.starts_with(TELL) {
        return Err(error("this is not for you to use"));
    }
    // Who listens has fewer rights than us, and must not be able to borrow ours.
    let f = OpenOptions::new().write(true).security_qos_flags(SECURITY_IDENTIFICATION.0).open(name)?;
    let _ = LISTENER.set(Mutex::new(f));
    Ok(())
}

/// Deals with one client at a time, forever.
fn each_client(mut pipe: File, deal: impl Fn(&mut File)) -> io::Result<()> {
    loop {
        accept(&pipe)?;
        deal(&mut pipe);
        // SAFETY: the handle is valid.
        unsafe { DisconnectNamedPipe(HANDLE(pipe.as_raw_handle()))? };
    }
}

/// Answers the command line, forever.
pub fn serve(answer: impl Fn(Request) -> Answer) -> io::Result<()> {
    each_client(listen(NAME, "D:P(A;;GA;;;SY)(A;;GA;;;BA)")?, |pipe| {
        if let Ok(r) = receive(pipe) {
            let _ = send(pipe, &answer(r));
            let _ = pipe.sync_all(); // until the client has read it
        }
    })
}

/// Answers the window, which has no special rights: anyone at this computer can see how things are.
/// Emptying the cache and the switch of fast writes are for the administrators, without the question
/// of Windows every time: a program of theirs could at most make the drive slower, or put on the SSD
/// what would be lost with it, and it can already delete the same files. The rest changes the disks of
/// the computer: the window asks Windows, and uses the command line.
pub fn serve_window(answer: impl Fn(Request) -> Answer) -> io::Result<()> {
    each_client(listen(WINDOW, &format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{WINDOW_ACCESS:#x};;;IU)"))?, |pipe| {
        // Nobody can keep the others out by staying silent.
        let end = Instant::now() + Duration::from_secs(2);
        let mut len = [0; 4];
        if !arrived(pipe, len.len(), end) || pipe.read_exact(&mut len).is_err() {
            return;
        }
        let mut m = vec![0; u32::from_le_bytes(len) as usize & 0xffff];
        if !arrived(pipe, m.len(), end) || pipe.read_exact(&mut m).is_err() {
            return;
        }
        let Ok(r) = serde_json::from_slice::<Request>(&m) else { return };
        let allowed = match r {
            // A rest only makes the drive slower, for a minute at most.
            Request::Status | Request::Rest { .. } => true,
            Request::Fast { .. } | Request::Empty { .. } => secure::is_administrators(pipe),
            _ => false,
        };
        let _ = send(pipe, &if allowed { answer(r) } else { Answer::Failed(NOT_ALLOWED.into()) });
        // Until the client has read it, and leaves.
        while Instant::now() < end && available(pipe).is_ok() {
            std::thread::sleep(Duration::from_millis(2));
        }
    })
}

/// Bytes that can be read without waiting. Fails when the client is gone.
fn available(pipe: &File) -> io::Result<usize> {
    let mut n = 0;
    // SAFETY: the handle is valid, and only the count is written.
    unsafe { PeekNamedPipe(HANDLE(pipe.as_raw_handle()), None, 0, None, Some(&mut n), None)? };
    Ok(n as usize)
}

/// What a client writes, line by line and as soon as it does, until it leaves.
pub fn lines(mut pipe: &File) -> impl Iterator<Item = String> + use<'_> {
    let mut waiting = Vec::new();
    std::iter::from_fn(move || loop {
        if let Some(end) = waiting.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = waiting.drain(..=end).collect();
            return Some(String::from_utf8_lossy(&line[..end]).into_owned());
        }
        // Only what is there already: to ask for more is to wait until the client leaves.
        match available(pipe) {
            Ok(0) => std::thread::sleep(Duration::from_millis(20)),
            Ok(n) => {
                let mut new = vec![0; n];
                pipe.read_exact(&mut new).ok()?;
                waiting.extend(new);
            }
            Err(_) => return None,
        }
    })
}

fn arrived(pipe: &File, bytes: usize, end: Instant) -> bool {
    loop {
        match available(pipe) {
            Ok(n) if n >= bytes => return true,
            Ok(_) if Instant::now() < end => std::thread::sleep(Duration::from_millis(2)),
            _ => return false,
        }
    }
}

/// Sends a request to the service from the window. Waits for `patience` if it is not listening yet.
pub fn ask_from_window(request: &Request, patience: Duration) -> io::Result<Answer> {
    ask_at(WINDOW, WINDOW_ACCESS, request, patience)
}

/// The same with the rights of an administrator.
pub fn ask(request: &Request, patience: Duration) -> io::Result<Answer> {
    ask_at(NAME, (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0, request, patience)
}

fn ask_at(name: &str, access: u32, request: &Request, patience: Duration) -> io::Result<Answer> {
    let end = Instant::now() + patience;
    loop {
        // The service may learn who we are, but not act on our behalf.
        match OpenOptions::new().access_mode(access).security_qos_flags(SECURITY_IDENTIFICATION.0).open(name) {
            Ok(mut f) => {
                send(&mut f, request)?;
                return receive(&mut f);
            }
            Err(e) if Instant::now() > end => {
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
