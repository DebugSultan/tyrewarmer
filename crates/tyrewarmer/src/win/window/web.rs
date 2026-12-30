//! The page, drawn by the WebView2 that is part of Windows 11.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
    sync::atomic::{AtomicIsize, Ordering},
};
use webview2_com::{CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, Microsoft::Web::WebView2::Win32::*, WebMessageReceivedEventHandler};
use windows::{
    core::{s, PCWSTR as PCWSTR16},
    Win32::{
        Foundation::{FreeLibrary, HANDLE, HMODULE},
        Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_SHARE_READ, GETFINALPATHNAMEBYHANDLE_FLAGS},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};
use windows_for_web::{
    core::{Interface, Result, HRESULT, HSTRING, PCWSTR, PWSTR},
    Win32::Foundation::{E_POINTER, HWND, RECT},
};

static LOADER: &[u8] = include_bytes!(env!("WEBVIEW2_LOADER"));

/// The whole page: nothing is taken from outside.
fn html() -> String {
    include_str!("page.html").replace("/*STYLE*/", include_str!("page.css")).replace("/*TEXTS*/", include_str!("texts.js")).replace("/*SCRIPT*/", include_str!("page.js"))
}

#[derive(Clone)]
pub struct Page {
    controller: ICoreWebView2Controller,
    view: ICoreWebView2,
}

impl Page {
    pub fn say(&self, json: &str) {
        // SAFETY: the text outlives the call.
        let _ = unsafe { self.view.PostWebMessageAsJson(&HSTRING::from(json)) };
    }

    pub fn fit(&self, width: i32, height: i32) {
        // SAFETY: plain call.
        let _ = unsafe { self.controller.SetBounds(RECT { left: 0, top: 0, right: width, bottom: height }) };
    }

    pub fn moved(&self) {
        // SAFETY: plain call.
        let _ = unsafe { self.controller.NotifyParentWindowPositionChanged() };
    }

    pub fn focus(&self) {
        // SAFETY: plain call.
        let _ = unsafe { self.controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC) };
    }

    pub fn close(&self) {
        // SAFETY: plain call.
        let _ = unsafe { self.controller.Close() };
    }
}

/// The library of the loader, once it is there.
static LOADED: AtomicIsize = AtomicIsize::new(0);

/// Lets go of the loader, whose file could not be deleted otherwise. To be called at the end.
pub fn unload() {
    let library = LOADED.swap(0, Ordering::Relaxed);
    if library != 0 {
        // SAFETY: no page is open any more, and nobody will open another.
        let _ = unsafe { FreeLibrary(HMODULE(library as _)) };
    }
}

type Create = unsafe extern "system" fn(PCWSTR, PCWSTR, *mut core::ffi::c_void, *mut core::ffi::c_void) -> HRESULT;

/// The function of the loader of Microsoft, that comes inside of this program.
fn loader(folder: &Path) -> io::Result<Create> {
    // Loaded twice, it would have to be let go twice.
    let library = match LOADED.load(Ordering::Relaxed) {
        0 => {
            let l = load(folder)?;
            LOADED.store(l.0 as isize, Ordering::Relaxed);
            l
        }
        l => HMODULE(l as _),
    };
    // SAFETY: the library stays loaded until the end, and the function has this signature.
    unsafe {
        let f = GetProcAddress(library, s!("CreateCoreWebView2EnvironmentWithOptions")).ok_or_else(io::Error::last_os_error)?;
        Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(f))
    }
}

fn load(folder: &Path) -> io::Result<HMODULE> {
    let path = folder.join("WebView2Loader.dll");
    // It may be there already, and in use.
    if fs::read(&path).ok().as_deref() != Some(LOADER) {
        File::create(&path)?.write_all(LOADER)?;
    }
    // As long as this is open nobody can change it, nor rename the folders it is in. This program may
    // have more rights than who can write there.
    let mut held = File::options().read(true).share_mode(FILE_SHARE_READ.0).open(&path)?;
    let mut now = Vec::new();
    held.read_to_end(&mut now)?;
    if now != LOADER {
        return Err(io::Error::other("the loader of WebView2 was changed"));
    }
    // SAFETY: the buffer is as long as stated, and the name ends with a zero.
    unsafe {
        // The file that was checked, even if the name leads elsewhere by now.
        let mut real = [0; 1024];
        let n = GetFinalPathNameByHandleW(HANDLE(held.as_raw_handle()), &mut real, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) as usize;
        if n == 0 || n >= real.len() {
            return Err(io::Error::last_os_error());
        }
        Ok(LoadLibraryExW(PCWSTR16(real.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?)
    }
}

/// Opens the page in a window. `ready` gets it when it is there, `said` every message it sends.
pub fn open(window: isize, folder: &Path, background: [u8; 3], ready: impl FnOnce(Result<Page>) + 'static, said: impl Fn(String) + 'static) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let create = loader(folder)?;
    let data: Vec<u16> = folder.join("WebView2").as_os_str().encode_wide().chain([0]).collect();
    let window = HWND(window as _);
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, environment| {
        let (Ok(()), Some(environment)) = (&code, environment) else {
            ready(Err(code.err().unwrap_or_else(|| E_POINTER.into())));
            return Ok(());
        };
        let then = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |code, controller| {
            ready(code.and_then(|()| start(controller.ok_or(E_POINTER)?, background, said)));
            Ok(())
        }));
        // SAFETY: called on the thread of the window.
        unsafe { environment.CreateCoreWebView2Controller(window, &then) }
    }));
    // SAFETY: the texts end with a zero, and the handler is kept by who receives it.
    unsafe { create(PCWSTR::null(), PCWSTR(data.as_ptr()), std::ptr::null_mut(), handler.as_raw()) }.ok().map_err(|e| io::Error::other(e.message()))
}

fn start(controller: ICoreWebView2Controller, [r, g, b]: [u8; 3], said: impl Fn(String) + 'static) -> Result<Page> {
    // SAFETY: plain calls on objects that are alive.
    unsafe {
        // Not white, while it loads.
        if let Ok(c) = controller.cast::<ICoreWebView2Controller2>() {
            c.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: r, G: g, B: b })?;
        }
        // A file dropped here would replace the page.
        if let Ok(c) = controller.cast::<ICoreWebView2Controller4>() {
            c.SetAllowExternalDrop(false)?;
        }
        let view = controller.CoreWebView2()?;
        let settings = view.Settings()?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        settings.SetIsZoomControlEnabled(false)?;
        if let Ok(s) = settings.cast::<ICoreWebView2Settings3>() {
            s.SetAreBrowserAcceleratorKeysEnabled(false)?;
        }
        let mut token = 0;
        view.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, message| {
                if let Some(m) = message {
                    let mut json = PWSTR::null();
                    m.WebMessageAsJson(&mut json)?;
                    said(webview2_com::take_pwstr(json));
                }
                Ok(())
            })),
            &mut token,
        )?;
        view.NavigateToString(&HSTRING::from(html()))?;
        Ok(Page { controller, view })
    }
}
