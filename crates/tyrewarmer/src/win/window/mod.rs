//! The icon near the clock, and the window. They have only the rights of the user: what needs more
//! is done by the command line, after the question of Windows.

mod elevate;
mod state;
mod web;

use super::{error, install, measure, pipe, reports, wide};
use crate::{
    bench,
    config::{Answer, Request},
    reports::Report,
};
use elevate::End;
use serde::Deserialize;
use state::{Event, State, Wake};
use std::{
    cell::{Cell, OnceCell, RefCell},
    fs, io,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{channel, Receiver, Sender},
        Mutex,
    },
    time::{Duration, SystemTime},
};
use web::Page;
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Globalization::GetUserDefaultUILanguage,
        Graphics::{Dwm::*, Gdi::*},
        System::{
            Com::{CoInitializeEx, COINIT_APARTMENTTHREADED},
            Console::{FreeConsole, GetConsoleProcessList},
            LibraryLoader::GetModuleHandleW,
            Registry::*,
            Threading::{CreateMutexW, WaitForSingleObject},
        },
        UI::{
            Controls::{LoadIconMetric, LIM_SMALL},
            HiDpi::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const TRAY: PCWSTR = w!("TyreWarmerTray");
const WINDOW: PCWSTR = w!("TyreWarmerWindow");
const NAME: PCWSTR = w!("TyreWarmer");
/// Something is waiting in the channel.
const EVENT: u32 = WM_APP;
const ICON: u32 = WM_APP + 1;
/// From another copy of this program.
const SHOW: u32 = WM_APP + 2;
const QUIT: u32 = WM_APP + 3;
/// The icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

/// What to open.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// Only near the clock.
    Icon,
    Window,
    /// The window, that asks at once whether to remove everything.
    Removal,
}

/// What the page asks.
#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
enum Said {
    Ready,
    Look,
    Close,
    Fast { letter: String, on: bool },
    Empty { letter: String },
    /// Sizes are in MB. Without one, the suggested.
    Attach { letter: String, cache: String, size: Option<u64>, #[serde(default)] force: bool },
    Resize { letter: String, size: u64, #[serde(default)] force: bool },
    Detach { letter: String, #[serde(default)] force: bool },
    Uninstall { #[serde(default)] force: bool },
    Update,
    /// What can be measured on a drive.
    Games { letter: String },
    /// Without a place in that list, any game.
    Bench { letter: String, game: Option<usize> },
    Stop,
    Share,
    /// The last measurement, without a name.
    Send,
    Reports { on: bool },
    /// What a report has inside.
    Preview,
}

/// The measurement has to end.
static STOP: AtomicBool = AtomicBool::new(false);
/// Where the last one can be shown to the others.
static LINK: Mutex<String> = Mutex::new(String::new());
/// The last one, for the anonymous reports.
static SPEED: Mutex<Option<Report>> = Mutex::new(None);

struct App {
    tray: HWND,
    window: Cell<HWND>,
    page: RefCell<Option<Page>>,
    state: RefCell<Option<State>>,
    events: Receiver<Event>,
    wake: Sender<Wake>,
    /// To post events from other threads.
    post: Sender<Event>,
    /// Things started from here and not over yet.
    jobs: Cell<u32>,
    /// Whether the icon is there, and shows a problem.
    icon: Cell<Option<bool>>,
    /// To ask whether to remove everything, as soon as the page is there.
    removal: Cell<bool>,
    restarted: u32,
    italian: bool,
    /// Of the file, when it was started.
    made: Option<SystemTime>,
}

thread_local!(static APP: OnceCell<App> = const { OnceCell::new() });

/// Nothing happens before the start.
fn with<R: Default>(f: impl FnOnce(&App) -> R) -> R {
    APP.with(|a| a.get().map(f)).unwrap_or_default()
}

fn low(v: usize) -> i32 {
    i32::from(v as u16 as i16)
}

/// Lets a console go if it was opened only for this program. True if there is another one, that of
/// who is writing commands.
pub fn in_terminal() -> bool {
    let mut ids = [0; 2];
    // SAFETY: plain calls.
    match unsafe { GetConsoleProcessList(&mut ids) } {
        0 => false,
        1 => {
            let _ = unsafe { FreeConsole() };
            false
        }
        _ => true,
    }
}

/// Opens the window, or only the icon.
pub fn run(show: Show) -> io::Result<()> {
    if in_terminal() {
        // The terminal must not wait for it.
        const DETACHED_PROCESS: u32 = 8;
        Command::new(std::env::current_exe()?).args(match show {
            Show::Icon => &["tray"][..],
            Show::Window => &["window"],
            Show::Removal => &["window", "remove"],
        }).creation_flags(DETACHED_PROCESS).spawn()?;
        return Ok(());
    }
    // SAFETY: plain calls. The mutex is held until the process ends.
    unsafe {
        let one = CreateMutexW(None, false, w!(r"Local\TyreWarmerWindow"))?;
        let mine = |ms| matches!(WaitForSingleObject(one, ms), WAIT_OBJECT_0 | WAIT_ABANDONED);
        if !mine(0) {
            let other = FindWindowW(TRAY, None).ok();
            let tell = |m| {
                if let Some(h) = other {
                    let mut id = 0;
                    GetWindowThreadProcessId(h, Some(&mut id));
                    let _ = AllowSetForegroundWindow(id);
                    let _ = PostMessageW(Some(h), m, WPARAM(usize::from(show == Show::Removal)), LPARAM(0));
                }
            };
            let icon = show == Show::Icon;
            if !icon && !state::is_update() {
                tell(SHOW);
                return Ok(());
            }
            if !icon {
                tell(QUIT);
            }
            // The other one is about to end, or it is enough.
            if !mine(10_000) {
                if !icon {
                    tell(SHOW);
                }
                return Ok(());
            }
        }
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    start(show)
}

fn start(show: Show) -> io::Result<()> {
    // SAFETY: the classes live as long as the process, and all the names end with a zero.
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon = LoadIconW(Some(instance), PCWSTR(1 as _))?;
        let class = |name, procedure| WNDCLASSEXW { cbSize: size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(procedure), hInstance: instance, lpszClassName: name, hIcon: icon, ..Default::default() };
        RegisterClassExW(&class(TRAY, tray_procedure));
        RegisterClassExW(&WNDCLASSEXW { hCursor: LoadCursorW(None, IDC_ARROW)?, ..class(WINDOW, window_procedure) });
        let tray = CreateWindowExW(WINDOW_EX_STYLE(0), TRAY, NAME, WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None)?;
        for m in [SHOW, QUIT] {
            // Even if this one has more rights than who asks.
            let _ = ChangeWindowMessageFilterEx(tray, m, MSGFLT_ALLOW, None);
        }

        let (wake, wakes) = channel();
        let (post, events) = channel();
        let italian = GetUserDefaultUILanguage() & 0x3ff == 0x10;
        let (to, target) = (post.clone(), tray.0 as isize);
        std::thread::spawn(move || {
            state::watch(&wakes, if italian { "it" } else { "en" }, |e| {
                let _ = to.send(e);
                let _ = PostMessageW(Some(HWND(target as _)), EVENT, WPARAM(0), LPARAM(0));
            });
        });
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(600));
            // Without a connection it is tried again later.
            let _ = reports::weekly(&folder());
        });
        let app = App { tray, window: Cell::default(), page: RefCell::default(), state: RefCell::default(), events, wake, post, jobs: Cell::new(0), icon: Cell::new(None), removal: Cell::new(false), restarted: RegisterWindowMessageW(w!("TaskbarCreated")), italian, made: made() };
        APP.with(|a| a.set(app).ok().expect("it starts once"));
        if show != Show::Icon {
            with(|a| a.removal.set(show == Show::Removal));
            open()?;
        }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    if !install::installed() {
        // It was removed. The browser needs a moment to let go of its files.
        web::unload();
        for _ in 0..30 {
            if fs::remove_dir_all(folder()).is_ok() || !folder().exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(())
}

/// Files of the page, for this user.
fn folder() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from).join("TyreWarmer")
}

// ---------------------------------------------------------------------------- the window

/// Colour of the page and of its text, as in `page.css`.
fn colours() -> ([u8; 3], [u8; 3], bool) {
    let (mut light, mut size) = (1u32, 4u32);
    // SAFETY: the value is of four bytes, as stated.
    let _ = unsafe { RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some((&raw mut light).cast()), Some(&mut size)) };
    if light == 0 { ([0x1a, 0x1f, 0x26], [0xf1, 0xf4, 0xf7], true) } else { ([0xe6, 0xea, 0xef], [0x1d, 0x21, 0x26], false) }
}

fn colour([r, g, b]: [u8; 3]) -> COLORREF {
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

/// Makes the title bar one with the page.
fn paint_title(h: HWND) {
    let (page, ink, dark) = colours();
    for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(dark)), (DWMWA_CAPTION_COLOR, colour(page).0), (DWMWA_TEXT_COLOR, colour(ink).0)] {
        // SAFETY: each value is of four bytes.
        let _ = unsafe { DwmSetWindowAttribute(h, what, (&raw const value).cast(), 4) };
    }
}

fn open() -> io::Result<()> {
    let h = with(|a| a.window.get());
    // SAFETY: plain calls on our own windows.
    unsafe {
        if !h.is_invalid() {
            let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(h);
            return Ok(());
        }
        // On the screen in use, and never taller than it.
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        let monitor = MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY);
        let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut m);
        let (mut dpi, mut y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
        let style = WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX;
        let mut r = RECT { left: 0, top: 0, right: 440 * dpi as i32 / 96, bottom: 710 * dpi as i32 / 96 };
        AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi)?;
        let work = m.rcWork;
        let (width, height) = ((r.right - r.left).min(work.right - work.left), (r.bottom - r.top).min(work.bottom - work.top));
        let (x, y) = (work.left + (work.right - work.left - width) / 2, work.top + (work.bottom - work.top - height) / 2);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), WINDOW, NAME, style, x, y, width, height, None, None, Some(GetModuleHandleW(None)?.into()), None)?;
        with(|a| a.window.set(h));
        paint_title(h);
        let _ = ShowWindow(h, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(h);
        let ready = move |page: windows_for_web::core::Result<Page>| match page {
            Ok(p) if with(|a| a.window.get()) == h => {
                with(|a| *a.page.borrow_mut() = Some(p.clone()));
                resize(h);
                p.focus();
            }
            Ok(p) => p.close(),
            Err(e) => without_page(&e.message()),
        };
        if let Err(e) = web::open(h.0 as isize, &folder(), colours().0, ready, said) {
            without_page(&e.to_string());
        }
    }
    Ok(())
}

fn without_page(why: &str) {
    let text = with(|a| a.italian.then(|| format!("La finestra ha bisogno di Microsoft Edge WebView2, che fa parte di Windows 11 e qui manca o non parte.\n\n{why}\n\nDal terminale TyreWarmer funziona lo stesso: tyrewarmer --help")))
        .unwrap_or_else(|| format!("The window needs Microsoft Edge WebView2, which is part of Windows 11 and is missing here, or does not start.\n\n{why}\n\nTyreWarmer still works from a terminal: tyrewarmer --help"));
    let h = with(|a| a.window.get());
    // SAFETY: the text ends with a zero.
    unsafe {
        MessageBoxW(Some(h), PCWSTR(wide(text).as_ptr()), NAME, MB_ICONWARNING);
        let _ = DestroyWindow(h);
    }
}

fn page() -> Option<Page> {
    with(|a| a.page.borrow().clone())
}

fn resize(h: HWND) {
    let mut r = RECT::default();
    // SAFETY: plain call.
    let _ = unsafe { GetClientRect(h, &mut r) };
    if let Some(p) = page() {
        p.fit(r.right, r.bottom);
    }
}

unsafe extern "system" fn window_procedure(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_SIZE => resize(h),
        WM_MOVE => {
            if let Some(p) = page() {
                p.moved();
            }
        }
        WM_SETFOCUS => {
            if let Some(p) = page() {
                p.focus();
            }
        }
        WM_ERASEBKGND => {
            let mut r = RECT::default();
            let _ = GetClientRect(h, &mut r);
            let b = CreateSolidBrush(colour(colours().0));
            FillRect(HDC(w.0 as _), &r, b);
            let _ = DeleteObject(b.into());
            return LRESULT(1);
        }
        WM_GETMINMAXINFO => {
            let dpi = GetDpiForWindow(h).max(96) as i32;
            (*(l.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: 400 * dpi / 96, y: 360 * dpi / 96 };
        }
        WM_DPICHANGED => {
            let r = *(l.0 as *const RECT);
            let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        WM_SETTINGCHANGE => paint_title(h),
        WM_CLOSE => {
            // Nobody is there to read the numbers.
            STOP.store(true, Relaxed);
            if with(|a| a.jobs.get()) > 0 {
                // The page has to hear how it ends.
                let _ = ShowWindow(h, SW_HIDE);
            } else {
                let _ = DestroyWindow(h);
            }
        }
        WM_DESTROY => {
            if let Some(p) = with(|a| a.page.borrow_mut().take()) {
                p.close();
            }
            with(|a| {
                a.window.set(HWND::default());
                let _ = a.wake.send(Wake::Open(false));
            });
            // From now on the installed one, and this file can be deleted.
            if std::env::current_exe().is_ok_and(|me| me != install::program()) || with(App::replaced) {
                hand_over();
            }
            leave_if_useless();
        }
        _ => return DefWindowProcW(h, m, w, l),
    }
    LRESULT(0)
}

/// A message of the page.
fn said(json: String) {
    let Ok(s) = serde_json::from_str::<Said>(&json) else { return };
    let force = |f: bool| if f { " --force" } else { "" };
    match s {
        Said::Ready => with(|a| {
            let _ = a.wake.send(Wake::Open(true));
            // It asks when it knows how things are.
            if a.removal.take() {
                say(&a.post, a.tray.0 as isize, &serde_json::json!({ "type": "remove" }));
            }
        }),
        Said::Look => with(|a| drop(a.wake.send(Wake::Look))),
        Said::Close => {
            let h = with(|a| a.window.get());
            // Not from here: it would close the page while it speaks.
            // SAFETY: plain call.
            let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        Said::Fast { letter, on } => fast(letter, on),
        Said::Empty { letter } => ask(Request::Empty { letter: letter.clone() }, format!("empty {letter}")),
        Said::Attach { letter, cache, size, force: f } => elevated(format!("attach {letter} {cache}{}{}", size.map(|s| format!(" {s}M")).unwrap_or_default(), force(f))),
        Said::Resize { letter, size, force: f } => elevated(format!("resize {letter} {size}M{}", force(f))),
        Said::Detach { letter, force: f } => elevated(format!("detach {letter}{}", force(f))),
        Said::Uninstall { force: f } => elevated(format!("uninstall{}", force(f))),
        Said::Update => elevated("install".into()),
        Said::Games { letter } => aside(move || {
            let names: Vec<String> = measure::list(&letter).into_iter().map(|g| g.name).collect();
            serde_json::json!({ "type": "games", "letter": letter, "names": names })
        }),
        Said::Bench { letter, game } => measure(letter, game),
        Said::Stop => STOP.store(true, Relaxed),
        Said::Share => browse(&LINK.lock().unwrap()),
        Said::Send => aside(|| {
            let sent = SPEED.lock().unwrap().as_ref().ok_or_else(|| error("nothing was measured")).and_then(reports::send);
            serde_json::json!({ "type": "sent", "ok": sent.is_ok() })
        }),
        Said::Reports { on } => {
            let _ = reports::turn(&folder(), on);
            with(|a| drop(a.wake.send(Wake::Look)));
            aside(|| {
                let _ = reports::weekly(&folder());
                serde_json::Value::Null
            });
        }
        Said::Preview => aside(|| {
            let text = reports::preview(&folder()).map_or_else(|e| e.to_string(), |r| r.json());
            serde_json::json!({ "type": "preview", "text": text })
        }),
    }
}

/// Does something short in another thread, that gives something to say to the page.
fn aside(work: impl FnOnce() -> serde_json::Value + Send + 'static) {
    with(|a| {
        let (post, tray) = (a.post.clone(), a.tray.0 as isize);
        std::thread::spawn(move || match work() {
            serde_json::Value::Null => {}
            answer => say(&post, tray, &answer),
        });
    });
}

/// Says something to the page from another thread.
fn say(post: &Sender<Event>, tray: isize, what: &serde_json::Value) {
    let _ = post.send(Event::Say(what.to_string()));
    // SAFETY: plain call.
    let _ = unsafe { PostMessageW(Some(HWND(tray as _)), EVENT, WPARAM(0), LPARAM(0)) };
}

fn measure(letter: String, game: Option<usize>) {
    STOP.store(false, Relaxed);
    job(move |post, tray| {
        // Only the thread that reads the last byte of a hundredth speaks.
        let post = Mutex::new(post.clone());
        let tell = |what| say(&post.lock().unwrap(), tray, &what);
        let which = game.map(|n| (n + 1).to_string());
        match measure::run(&letter, which.as_deref(), &|n| tell(serde_json::json!({ "type": "measured", "n": n })), &|| STOP.load(Relaxed)) {
            Ok(r) => {
                *LINK.lock().unwrap() = bench::link(&r.title(), &r.markdown());
                *SPEED.lock().unwrap() = Report::speed(reports::windows(), &r);
                tell(r.json());
            }
            Err(_) if STOP.load(Relaxed) => {}
            Err(e) => return Err(e),
        }
        Ok(End::Done)
    });
}

/// Opens an address of ours in the browser of the user.
fn browse(address: &str) {
    if address.starts_with("https://") {
        // SAFETY: the address ends with a zero, and outlives the call.
        unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide(address).as_ptr()), None, None, SW_SHOWNORMAL) };
    }
}

fn fast(letter: String, on: bool) {
    let command = format!("fast {letter} {}", if on { "on" } else { "off" });
    ask(Request::Fast { letter, on, size: None }, command);
}

/// Does something in another thread, and tells the page how it went.
fn job(work: impl FnOnce(&Sender<Event>, isize) -> io::Result<End> + Send + 'static) {
    with(|a| {
        a.jobs.set(a.jobs.get() + 1);
        let (post, wake, tray) = (a.post.clone(), a.wake.clone(), a.tray.0 as isize);
        std::thread::spawn(move || {
            let (ok, refused, text) = match work(&post, tray) {
                Ok(End::Done) => (true, false, String::new()),
                Ok(End::Refused) => (false, true, String::new()),
                Ok(End::Failed(why)) => (false, false, why),
                Err(e) => (false, false, e.to_string()),
            };
            let _ = wake.send(Wake::Done(serde_json::json!({ "type": "done", "ok": ok, "refused": refused, "text": text }).to_string()));
        });
    });
}

/// Asks the service, or Windows if this user cannot.
fn ask(request: Request, command: String) {
    let window = with(|a| a.window.get().0 as isize);
    job(move |post, tray| match pipe::ask_from_window(&request, Duration::from_secs(5))? {
        Answer::Failed(why) if why == pipe::NOT_ALLOWED => as_administrator(&command, false, window, post, tray),
        Answer::Failed(why) => Ok(End::Failed(why)),
        _ => Ok(End::Done),
    });
}

fn elevated(command: String) {
    let (window, none) = with(|a| (a.window.get().0 as isize, a.state.borrow().as_ref().is_some_and(|s| s.disks.is_empty())));
    let first = none && command.starts_with("attach");
    job(move |post, tray| as_administrator(&command, first, window, post, tray));
}

fn as_administrator(command: &str, first: bool, window: isize, post: &Sender<Event>, tray: isize) -> io::Result<End> {
    // The letters come from the page.
    if !command.bytes().all(|b| b.is_ascii_alphanumeric() || b" :-".contains(&b)) {
        return Err(error("wrong request"));
    }
    // The one that is open replaces the installed one only if the user wants it, or has just begun.
    let installed = install::program();
    let program = if installed.exists() && install::installed() && !(first || command == "install" && state::is_update()) { installed } else { std::env::current_exe()? };
    let post = post.clone();
    elevate::run(&program, command, window, move |line| {
        say(&post, tray, &serde_json::json!({ "type": "progress", "text": line }));
    })
}

// ---------------------------------------------------------------------------- the icon

fn quit() {
    with(|a| {
        // SAFETY: plain call on our own window.
        let _ = unsafe { DestroyWindow(a.tray) };
    });
}

/// Leaves the icon to the program that is installed now.
fn hand_over() {
    if install::installed() && Command::new(install::program()).arg("tray").spawn().is_ok() {
        quit();
    }
}

/// With no window and nothing to show, there is no reason to stay.
fn leave_if_useless() {
    let useless = with(|a| a.window.get().is_invalid() && a.jobs.get() == 0 && a.state.borrow().as_ref().is_some_and(|s| !s.installed || s.running && s.disks.is_empty()));
    if useless {
        quit();
    }
}

fn happened(e: Event) {
    match e {
        Event::State(s) => {
            let json = serde_json::to_string(&s).unwrap_or_default();
            with(|a| {
                let had: Vec<String> = a.state.borrow().iter().flat_map(|s| s.disks.iter().filter(|d| d.wrong()).map(|d| d.status.letters.clone())).collect();
                let new = s.disks.iter().find(|d| d.wrong() && !had.contains(&d.status.letters)).map(|d| d.status.letters.clone());
                *a.state.borrow_mut() = Some(*s);
                a.show_icon(new);
            });
            if let Some(p) = page() {
                p.say(&json);
            }
            if with(|a| a.window.get().is_invalid() && a.jobs.get() == 0 && a.state.borrow().as_ref().is_some_and(|s| s.running) && a.replaced()) {
                hand_over();
            }
            leave_if_useless();
        }
        Event::Say(json) => {
            if let Some(p) = page() {
                p.say(&json);
            }
        }
        Event::Done(json) => {
            let h = with(|a| {
                a.jobs.set(a.jobs.get() - 1);
                a.window.get()
            });
            if let Some(p) = page() {
                p.say(&json);
            }
            // SAFETY: plain calls on our own window.
            unsafe {
                if !h.is_invalid() && !IsWindowVisible(h).as_bool() {
                    let _ = DestroyWindow(h);
                } else if !h.is_invalid() {
                    // The question of Windows took it away. If the user is elsewhere it only blinks.
                    let _ = SetForegroundWindow(h);
                }
            }
            leave_if_useless();
        }
    }
}

fn copy(to: &mut [u16], text: &str) {
    let last = to.len() - 1;
    for (t, c) in to[..last].iter_mut().zip(text.encode_utf16()) {
        *t = c;
    }
}

/// When the file of this program was made.
fn made() -> Option<SystemTime> {
    fs::metadata(std::env::current_exe().ok()?).ok()?.modified().ok()
}

impl App {
    /// An update put another program where this one was.
    fn replaced(&self) -> bool {
        made().is_some_and(|m| Some(m) != self.made)
    }

    fn icon_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.tray, uID: 1, ..Default::default() }
    }

    /// Shows how things are, and a message if a drive just got a problem.
    fn show_icon(&self, trouble: Option<String>) {
        let state = self.state.borrow();
        let Some(s) = &*state else { return };
        if !s.installed || s.running && s.disks.is_empty() {
            if self.icon.take().is_some() {
                // SAFETY: the structure is complete.
                let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.icon_data()) };
            }
            return;
        }
        let it = self.italian;
        let mut tip = "TyreWarmer".to_string();
        if !s.running {
            tip += if it { "\nNon è in funzione" } else { "\nIt is not running" };
        }
        for d in &s.disks {
            tip += &format!("\n{} ", d.status.letters);
            tip += &match (d.wrong(), d.share()) {
                (true, _) => if it { "ha un problema" } else { "has a problem" }.to_string(),
                (_, Some(n)) => if it { format!("{n}% dall'SSD") } else { format!("{n}% from the SSD") },
                _ => if it { "pronto" } else { "ready" }.to_string(),
            };
        }
        let wrong = !s.running || s.disks.iter().any(state::Disk::wrong);
        // SAFETY: the structure is complete, and the icon is one of ours.
        unsafe {
            let mut n = self.icon_data();
            n.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
            n.uCallbackMessage = ICON;
            let Ok(instance) = GetModuleHandleW(None) else { return };
            n.hIcon = LoadIconMetric(Some(instance.into()), PCWSTR(if wrong { 2 } else { 1 } as _), LIM_SMALL).unwrap_or_default();
            copy(&mut n.szTip, &tip);
            if let Some(l) = trouble {
                n.uFlags |= NIF_INFO;
                n.dwInfoFlags = NIIF_WARNING;
                copy(&mut n.szInfoTitle, &if it { format!("{l} ha un problema") } else { format!("{l} has a problem") });
                copy(&mut n.szInfo, if it { "Apri TyreWarmer per sapere cosa fare." } else { "Open TyreWarmer to know what to do." });
            }
            let shown = if self.icon.get().is_some() {
                Shell_NotifyIconW(NIM_MODIFY, &n).as_bool()
            } else {
                n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                // At logon the taskbar may not be there yet: it is tried again.
                Shell_NotifyIconW(NIM_ADD, &n).as_bool() && Shell_NotifyIconW(NIM_SETVERSION, &n).as_bool()
            };
            self.icon.set(shown.then_some(wrong));
            let _ = DestroyIcon(n.hIcon);
        }
    }
}

fn menu(x: i32, y: i32) {
    let (tray, italian, disks) = with(|a| Some((a.tray, a.italian, a.state.borrow().as_ref().map(|s| s.disks.iter().filter(|d| d.status.stats.is_some()).map(|d| (d.status.letters.split(' ').next().unwrap_or_default().to_string(), d.status.waiting.is_some_and(|w| !w.leaving))).collect::<Vec<_>>()).unwrap_or_default()))).expect("the icon is there");
    let pick = |it: &str, en: &str| wide(if italian { it } else { en });
    // SAFETY: the texts end with a zero, and the menu is destroyed at the end.
    let chosen = unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, 1, PCWSTR(pick("Apri TyreWarmer", "Open TyreWarmer").as_ptr()));
        let _ = SetMenuDefaultItem(m, 1, 0);
        for (i, (letter, on)) in disks.iter().enumerate() {
            let text = pick(&format!("Scritture veloci su {letter}"), &format!("Fast writes on {letter}"));
            let _ = AppendMenuW(m, if *on { MF_CHECKED } else { MF_STRING }, 10 + i, PCWSTR(text.as_ptr()));
        }
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, 2, PCWSTR(pick("Nascondi l'icona fino al prossimo avvio", "Hide the icon until the next start").as_ptr()));
        // Or it would stay open when one clicks elsewhere.
        let _ = SetForegroundWindow(tray);
        let c = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0, x, y, tray, None);
        let _ = DestroyMenu(m);
        c.0 as usize
    };
    match chosen {
        1 => drop(open()),
        2 => {
            // With the window open it stays until that is closed too.
            if with(|a| a.window.get()).is_invalid() {
                quit();
            }
        }
        n => {
            if let Some((letter, on)) = n.checked_sub(10).and_then(|i| disks.get(i)) {
                fast(letter.clone(), !on);
            }
        }
    }
}

unsafe extern "system" fn tray_procedure(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        EVENT => {
            while let Some(e) = with(|a| a.events.try_recv().ok()) {
                happened(e);
            }
        }
        ICON => match l.0 as u32 & 0xffff {
            NIN_SELECT | NIN_KEYSELECT => drop(open()),
            WM_CONTEXTMENU => menu(low(w.0), low(w.0 >> 16)),
            _ => {}
        },
        SHOW => {
            match page() {
                Some(p) if w.0 == 1 => p.say(r#"{"type":"remove"}"#),
                _ => with(|a| a.removal.set(w.0 == 1)),
            }
            let _ = open();
        }
        QUIT => {
            if with(|a| a.jobs.get()) == 0 {
                let window = with(|a| a.window.get());
                if !window.is_invalid() {
                    let _ = DestroyWindow(window);
                }
                quit();
            }
        }
        WM_DESTROY => {
            with(|a| {
                if a.icon.take().is_some() {
                    let _ = Shell_NotifyIconW(NIM_DELETE, &a.icon_data());
                }
            });
            PostQuitMessage(0);
        }
        // The taskbar was restarted, and forgot all the icons.
        _ if m == with(|a| a.restarted) && m != 0 => with(|a| {
            a.icon.set(None);
            a.show_icon(None);
        }),
        _ => return DefWindowProcW(h, m, w, l),
    }
    LRESULT(0)
}
