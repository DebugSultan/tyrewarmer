//! Runs the command line as administrator, after Windows asked the user, and listens to what it says.

use crate::win::{error, pipe};
use std::{
    fs::OpenOptions,
    io,
    path::Path,
    time::Duration,
};
use windows::{
    core::{w, HSTRING, PCWSTR},
    Win32::{
        Foundation::{CloseHandle, ERROR_CANCELLED, HWND},
        System::{
            Com::{CoInitializeEx, COINIT_APARTMENTTHREADED},
            Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE},
        },
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_HIDE,
        },
    },
};

pub enum End {
    Done,
    /// The user said no to the question of Windows.
    Refused,
    Failed(String),
}

/// `owner` is the window that asks. `progress` gets every line, and an empty one as soon as the user
/// says yes.
pub fn run(program: &Path, arguments: &str, owner: isize, progress: impl Fn(&str) + Clone + Send + 'static) -> io::Result<End> {
    let moment = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("{}{}-{moment:x}", pipe::TELL, std::process::id());
    let ear = pipe::listen(&name, "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)")?;
    let heard = progress.clone();
    let reader = std::thread::spawn(move || {
        let mut wrong: Option<String> = None;
        if pipe::accept(&ear).is_ok() {
            for line in pipe::lines(&ear) {
                match (&mut wrong, line.strip_prefix(pipe::WRONG)) {
                    (Some(w), _) => *w = format!("{w}\n{line}"),
                    (None, Some(l)) => wrong = Some(l.to_string()),
                    (None, None) => heard(&line),
                }
            }
        }
        wrong
    });

    let (file, parameters) = (HSTRING::from(program.as_os_str()), HSTRING::from(format!("{arguments} --tell {name}")));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_NO_CONSOLE,
        hwnd: HWND(owner as _),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and the process is closed once.
    let code = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        ShellExecuteExW(&mut info).map(|()| {
            progress("");
            let mut code = 1;
            WaitForSingleObject(info.hProcess, INFINITE);
            let _ = GetExitCodeProcess(info.hProcess, &mut code);
            let _ = CloseHandle(info.hProcess);
            code
        })
    };
    // If the command never came, the reader is still waiting for someone.
    while !reader.is_finished() {
        let _ = OpenOptions::new().read(true).open(&name);
        std::thread::sleep(Duration::from_millis(10));
    }
    let wrong = reader.join().map_err(|_| error("internal error"))?;
    Ok(match code {
        Ok(0) => End::Done,
        Ok(n) => End::Failed(wrong.unwrap_or_else(|| format!("it ended with code {n}"))),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => End::Refused,
        Err(e) => return Err(e.into()),
    })
}
