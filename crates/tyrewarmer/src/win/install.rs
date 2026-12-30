//! Installation, and the dialogue with the service manager of Windows.

use super::{error, secure, service, service::log, shell};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult, ServiceStatusHandle},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

const NAME: &str = "TyreWarmer";
const INITIATOR: &str = "MSiSCSI";
/// What closing may take: the writes still in the memory of Windows go to a slow drive.
const PATIENCE: Duration = Duration::from_secs(180);

fn other(e: windows_service::Error) -> io::Error {
    match e {
        windows_service::Error::Winapi(e) if e.raw_os_error() == Some(5) => error("run this command as administrator"),
        windows_service::Error::Winapi(e) => e,
        e => error(e.to_string()),
    }
}

/// Where the installed copy is.
pub fn program() -> PathBuf {
    PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into())).join(NAME).join("tyrewarmer.exe")
}

fn wait(s: &Service, state: ServiceState) -> io::Result<()> {
    let end = Instant::now() + PATIENCE;
    loop {
        let now = s.query_status().map_err(other)?.current_state;
        if now == state {
            return Ok(());
        }
        if now == ServiceState::Stopped {
            return Err(error("it stopped at once"));
        }
        if Instant::now() > end {
            return Err(error("the service does not respond"));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn stop(s: &Service) -> io::Result<()> {
    if s.query_status().map_err(other)?.current_state != ServiceState::Stopped {
        let _ = s.stop();
        wait(s, ServiceState::Stopped)?;
    }
    Ok(())
}

/// Installs or updates the service, and starts it.
pub fn install() -> io::Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE).map_err(other)?;
    let (me, target) = (std::env::current_exe()?, program());
    let old = manager.open_service(NAME, ServiceAccess::ALL_ACCESS).ok();
    if let Some(s) = &old {
        if me == target || fs::read(&me)? == fs::read(&target).unwrap_or_default() {
            if s.query_status().map_err(other)?.current_state == ServiceState::Stopped {
                s.start::<&OsStr>(&[]).map_err(other)?;
            }
            started(s)?;
            shell::integrate(&target);
            return Ok(());
        }
        stop(s)?;
    }
    // The service would do it too, but here the user gets to know what is wrong.
    check_folder()?;
    start_initiator()?;
    if me != target {
        secure::folder(target.parent().unwrap(), secure::READABLE)?;
        // It may be the one with the icon near the clock.
        shell::put_aside(&target);
        fs::copy(&me, &target)?;
    }
    let info = ServiceInfo {
        name: NAME.into(),
        display_name: NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: target,
        launch_arguments: vec!["service".into()],
        // Not even the initiator: if it could not start we would not either, and the drives would
        // stay offline.
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let s = match old {
        Some(s) => s,
        None => manager.create_service(&info, ServiceAccess::ALL_ACCESS).map_err(other)?,
    };
    s.set_description("Keeps the most used parts of a hard drive on an SSD.").map_err(other)?;
    s.set_preshutdown_timeout(PATIENCE).map_err(other)?;
    let restart = |ms| ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_millis(ms) };
    s.update_failure_actions(ServiceFailureActions { reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)), reboot_msg: None, command: None, actions: Some(vec![restart(0), restart(1000), restart(5000)]) }).map_err(other)?;
    s.set_failure_actions_on_non_crash_failures(true).map_err(other)?;
    super::settle();
    s.start::<&OsStr>(&[]).map_err(other)?;
    started(&s)?;
    shell::integrate(&program());
    Ok(())
}

fn started(s: &Service) -> io::Result<()> {
    wait(s, ServiceState::Running).map_err(|e| error(format!("the service does not start: {e}, see {}", service::data_folder().join("log.txt").display())))
}

/// Remembers that the initiator was disabled before us.
fn was_disabled() -> PathBuf {
    service::data_folder().join("initiator-was-disabled")
}

fn set_start(s: &Service, disabled: bool) -> io::Result<()> {
    use windows::{core::PCWSTR, Win32::System::Services::*};
    let start = if disabled { SERVICE_DISABLED } else { SERVICE_DEMAND_START };
    // SAFETY: the handle is valid, and what is null is left as it is.
    Ok(unsafe { ChangeServiceConfigW(SC_HANDLE(s.raw_handle() as _), ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE), start, SERVICE_ERROR(SERVICE_NO_CHANGE), PCWSTR::null(), PCWSTR::null(), None, PCWSTR::null(), PCWSTR::null(), PCWSTR::null(), PCWSTR::null())? })
}

/// To be called with no drive attached.
pub fn uninstall() -> io::Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(other)?;
    let s = manager.open_service(NAME, ServiceAccess::ALL_ACCESS).map_err(other)?;
    stop(&s)?;
    s.delete().map_err(other)?;
    let trusted = check_folder().is_ok();
    if trusted {
        service::release_all_ports();
    }
    if trusted && was_disabled().exists() {
        set_start(&manager.open_service(INITIATOR, ServiceAccess::CHANGE_CONFIG).map_err(other)?, true)?;
    }
    let _ = fs::remove_dir_all(service::data_folder());
    shell::forget();
    // The window may be open, and this program may be the installed one.
    let folder = program().parent().unwrap().to_path_buf();
    for f in fs::read_dir(&folder).into_iter().flatten().flatten() {
        shell::put_aside(&f.path());
    }
    let _ = fs::remove_dir(folder);
    Ok(())
}

/// Process of the service part of the iSCSI initiator.
pub fn initiator_process() -> Option<u32> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    manager.open_service(INITIATOR, ServiceAccess::QUERY_STATUS).ok()?.query_status().ok()?.process_id
}

/// Starts the part of Windows that talks to us, even if something disabled it since last time.
pub fn start_initiator() -> io::Result<()> {
    let start = || -> io::Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).map_err(other)?;
        let s = manager.open_service(INITIATOR, ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG | ServiceAccess::CHANGE_CONFIG | ServiceAccess::START).map_err(other)?;
        if s.query_status().map_err(other)?.current_state == ServiceState::Running {
            return Ok(());
        }
        if s.query_config().map_err(other)?.start_type == ServiceStartType::Disabled {
            fs::write(was_disabled(), "")?;
            set_start(&s, false)?;
        }
        s.start::<&OsStr>(&[]).map_err(other)?;
        wait(&s, ServiceState::Running)
    };
    start().map_err(|e| error(format!("the iSCSI service of Windows ({INITIATOR}) does not start: {e}")))
}

/// Whether what the service relies on is only in the hands of the administrators.
pub fn check_folder() -> io::Result<()> {
    secure::folder(&service::data_folder(), secure::READABLE)
}

/// Whether the service is there to answer, or about to be.
pub fn running() -> bool {
    let state = || {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
        Some(manager.open_service(NAME, ServiceAccess::QUERY_STATUS).ok()?.query_status().ok()?.current_state)
    };
    // After a failure Windows starts it again within a few seconds.
    (0..15).any(|i| {
        std::thread::sleep(Duration::from_millis(if i == 0 { 0 } else { 100 }));
        state() == Some(ServiceState::Running)
    })
}

pub fn installed() -> bool {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).is_ok_and(|m| m.open_service(NAME, ServiceAccess::QUERY_STATUS).is_ok())
}

define_windows_service!(entry_point, service_main);

/// Called by Windows, never by the user.
pub fn dispatch() -> io::Result<()> {
    service_dispatcher::start(NAME, entry_point).map_err(other)
}

fn service_main(_: Vec<OsString>) {
    std::panic::set_hook(Box::new(|p| log(format!("internal error: {p}"))));
    if let Err(e) = run() {
        log(format!("stopped: {e}"));
        std::process::exit(1); // so that Windows starts it again
    }
}

fn run() -> io::Result<()> {
    let service = service::Service::new()?;
    let handle = Arc::new(OnceLock::new());
    let report = {
        let handle = handle.clone();
        move |current_state, controls_accepted, wait_hint| {
            let Some(handle): Option<&ServiceStatusHandle> = handle.get() else { return };
            let _ = handle.set_service_status(ServiceStatus { service_type: ServiceType::OWN_PROCESS, current_state, controls_accepted, exit_code: ServiceExitCode::Win32(0), checkpoint: 0, wait_hint, process_id: None });
        }
    };
    let registered = {
        let (service, report) = (service.clone(), report.clone());
        service_control_handler::register(NAME, move |c| match c {
            ServiceControl::Stop | ServiceControl::Preshutdown => {
                report(ServiceState::StopPending, ServiceControlAccept::empty(), PATIENCE);
                service.stop();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        })
        .map_err(other)?
    };
    let _ = handle.set(registered);
    report(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN, Duration::ZERO);
    log("started");
    service.run();
    log("stopped");
    report(ServiceState::Stopped, ServiceControlAccept::empty(), Duration::ZERO);
    Ok(())
}
