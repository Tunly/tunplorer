//! Installing and removing the service. Needs an administrator terminal.

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use index_service::SERVICE_NAME;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceSidType,
    ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
    SERVICE_REQUIRED_PRIVILEGES_INFOW,
};
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, SHGetKnownFolderPath};

const PROGRAM: &str = "tunplorer-service.exe";
/// The only ones the service keeps: checking folders in the name of the client,
/// and passing through folders, which every account may do.
const PRIVILEGES: &str = "SeImpersonatePrivilege\0SeChangeNotifyPrivilege\0\0";
const PATIENCE: Duration = Duration::from_secs(30);

type Result<T> = std::result::Result<T, String>;

fn explain(what: &str) -> impl Fn(windows_service::Error) -> String {
    move |error| match &error {
        windows_service::Error::Winapi(e) if is(e, ERROR_ACCESS_DENIED) => {
            trf!(
                "{what}: access denied. Please run this in an administrator terminal.",
                "{what}: kein Zugriff. Bitte in einem Admin-Terminal ausführen."
            )
        }
        windows_service::Error::Winapi(e) => format!("{what}: {e}"),
        _ => format!("{what}: {error}"),
    }
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

/// `C:\Program Files\TunplorerIndex`, asked from Windows instead of the
/// environment, which others could have changed.
fn folder() -> Result<PathBuf> {
    let mut path = null_mut();
    // SAFETY: the string is NUL-terminated, copied, then freed as documented.
    unsafe {
        let result = SHGetKnownFolderPath(&FOLDERID_ProgramFiles, 0, null_mut(), &mut path);
        let text = (result >= 0).then(|| {
            let length = (0..).take_while(|&i| *path.add(i) != 0).count();
            OsString::from_wide(std::slice::from_raw_parts(path, length))
        });
        CoTaskMemFree(path.cast());
        text.map(|t| PathBuf::from(t).join(SERVICE_NAME))
            .ok_or_else(|| {
                tr!(
                    "The program folder cannot be determined.",
                    "Der Programmordner ist nicht zu ermitteln."
                )
                .into()
            })
    }
}

/// `None` if the service is not installed.
fn open(access: ServiceAccess) -> Result<Option<Service>> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(explain(tr!("Service manager", "Dienstverwaltung")))?;
    match manager.open_service(SERVICE_NAME, access) {
        Ok(service) => Ok(Some(service)),
        Err(windows_service::Error::Winapi(e)) if is(&e, ERROR_SERVICE_DOES_NOT_EXIST) => Ok(None),
        Err(e) => Err(explain(tr!("Opening the service", "Dienst öffnen"))(e)),
    }
}

pub fn install() -> Result<()> {
    // Checks for administrator rights before anything is changed.
    let access = ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE;
    let manager = ServiceManager::local_computer(None::<&str>, access)
        .map_err(explain(tr!("Installing", "Installieren")))?;
    if open(ServiceAccess::QUERY_STATUS)?.is_some() {
        return Err(tr!(
            "The service is already installed. To renew it, use “uninstall” first.",
            "Der Dienst ist schon installiert. Zum Erneuern erst „uninstall“."
        )
        .into());
    }
    let folder = folder()?;
    // Also fails if the folder exists: we never touch one we did not make.
    fs::create_dir(&folder)
        .map_err(|e| trf!("Creating {}: {e}", "{} anlegen: {e}", folder.display()))?;
    match set_up(&manager, &folder.join(PROGRAM)) {
        Ok(()) => {
            println!(
                "{}",
                trf!(
                    "Installed and started: {}",
                    "Installiert und gestartet: {}",
                    folder.display()
                )
            );
            Ok(())
        }
        Err(reason) => {
            println!(
                "{}",
                tr!(
                    "Failed, undoing everything ...",
                    "Fehlgeschlagen, mache alles rückgängig ..."
                )
            );
            match uninstall() {
                Ok(()) => Err(reason),
                Err(e) => Err(trf!(
                    "{reason}\nUndoing: {e}",
                    "{reason}\nRückgängig machen: {e}"
                )),
            }
        }
    }
}

fn set_up(manager: &ServiceManager, program: &PathBuf) -> Result<()> {
    std::env::current_exe()
        .and_then(|own| fs::copy(own, program))
        .map_err(|e| trf!("Copying the program: {e}", "Programm kopieren: {e}"))?;
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: tr!("Tunplorer Search Index", "Tunplorer-Suchindex").into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: program.clone(),
        launch_arguments: vec!["service".into()],
        dependencies: Vec::new(),
        account_name: None, // LocalSystem, the only account that may read volumes.
        account_password: None,
    };
    let service = manager
        .create_service(&info, ServiceAccess::ALL_ACCESS)
        .map_err(explain(tr!("Creating the service", "Dienst anlegen")))?;
    configure(&service).map_err(explain(tr!("Setting up the service", "Dienst einrichten")))?;
    service
        .start::<&OsStr>(&[])
        .map_err(explain(tr!("Starting the service", "Dienst starten")))?;
    wait_for(&service, ServiceState::Running)
}

fn configure(service: &Service) -> windows_service::Result<()> {
    service.set_description(tr!(
        "Keeps the file names of the internal drives ready for searching. Only reads.",
        "Hält die Dateinamen der eingebauten Laufwerke für die Suche bereit. Liest nur."
    ))?;
    service.set_delayed_auto_start(true)?;
    // Windows then refuses writing to everything not meant for this service.
    service.set_config_service_sid_info(ServiceSidType::Restricted)?;
    let restart = |seconds| ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(seconds),
    };
    let give_up = ServiceAction {
        action_type: ServiceActionType::None,
        delay: Duration::ZERO,
    };
    service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(24 * 60 * 60)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart(5), restart(60), give_up]),
    })?;
    let mut privileges: Vec<u16> = PRIVILEGES.encode_utf16().collect();
    let info = SERVICE_REQUIRED_PRIVILEGES_INFOW {
        pmszRequiredPrivileges: privileges.as_mut_ptr(),
    };
    // SAFETY: valid service handle; the list ends with an empty string.
    let ok = unsafe {
        ChangeServiceConfig2W(
            service.raw_handle() as _,
            SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
            (&raw const info).cast(),
        )
    };
    if ok == 0 {
        return Err(windows_service::Error::Winapi(io::Error::last_os_error()));
    }
    Ok(())
}

fn wait_for(service: &Service, state: ServiceState) -> Result<()> {
    let started = Instant::now();
    loop {
        let status = service
            .query_status()
            .map_err(explain(tr!("Service status", "Dienststatus")))?;
        if status.current_state == state {
            return Ok(());
        }
        if status.current_state == ServiceState::Stopped {
            return Err(trf!(
                "The service has ended: {:?}",
                "Der Dienst hat sich beendet: {:?}",
                status.exit_code
            ));
        }
        if started.elapsed() > PATIENCE {
            return Err(tr!(
                "The service does not respond.",
                "Der Dienst reagiert nicht."
            )
            .into());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn uninstall() -> Result<()> {
    let folder = folder()?;
    let program = folder.join(PROGRAM);
    let own = std::env::current_exe().and_then(fs::canonicalize);
    if let (Ok(own), Ok(installed)) = (own, fs::canonicalize(&program))
        && own == installed
    {
        return Err(tr!(
            "A running program cannot delete itself. \
                    Please use the file from the project folder.",
            "Ein laufendes Programm kann sich nicht selbst löschen. \
                    Bitte die Datei aus dem Projektordner verwenden."
        )
        .into());
    }
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let service = open(access)?;
    if let Some(service) = &service {
        match service.stop() {
            Ok(_) => wait_for(service, ServiceState::Stopped)?,
            Err(windows_service::Error::Winapi(e)) if is(&e, ERROR_SERVICE_NOT_ACTIVE) => {}
            Err(e) => return Err(explain(tr!("Stopping the service", "Dienst stoppen"))(e)),
        }
        service
            .delete()
            .map_err(explain(tr!("Removing the service", "Dienst löschen")))?;
    }
    let found = service.is_some() || folder.exists();
    // Windows removes the service once the last handle is closed.
    drop(service);
    // Only what `install` made, and the folder only if nothing else is in it.
    remove(|| fs::remove_file(&program)).map_err(|e| format!("{}: {e}", program.display()))?;
    remove(|| fs::remove_dir(&folder)).map_err(|e| format!("{}: {e}", folder.display()))?;
    if open(ServiceAccess::QUERY_STATUS)?.is_some() {
        return Err(tr!(
            "The service disappears as soon as other programs let go of it, \
                    for example the “Services” window.",
            "Der Dienst verschwindet, sobald andere Programme ihn loslassen, \
                    zum Beispiel das Fenster „Dienste“."
        )
        .into());
    }
    println!(
        "{}",
        if found {
            tr!("Completely removed.", "Vollständig entfernt.")
        } else {
            tr!("Nothing was installed.", "Es war nichts installiert.")
        }
    );
    Ok(())
}

/// The program file stays locked for a moment after the service has stopped.
fn remove(delete: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let started = Instant::now();
    loop {
        match delete() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) if started.elapsed() < Duration::from_secs(10) => {
                thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}
