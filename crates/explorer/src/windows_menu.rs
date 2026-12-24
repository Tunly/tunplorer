//! The context menu of Windows with everything that other programs add to it.
//!
//! These additions are code of other programs. A process of our own shows the
//! menu, so that they can neither crash nor block the window.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_INVALIDARG, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::Ole::{OleFlushClipboard, OleInitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, IContextMenu,
    IContextMenu2, IContextMenu3, SHCreateThreadRef, SHSetInstanceExplorer, SHSetThreadRef,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DispatchMessageW,
    EnumWindows, GetWindowThreadProcessId, HMENU, IsWindowVisible, MSG,
    MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS, MsgWaitForMultipleObjectsEx, PM_REMOVE, PeekMessageW,
    PostMessageW, QS_ALLINPUT, RegisterClassW, SW_SHOWNORMAL, SetForegroundWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, TranslateMessage, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{BOOL, IUnknown, Interface, PCSTR, PCWSTR, Result, w};

use crate::shell_items::shell_object;

pub const ARGUMENT: &str = "--windows-menu";
/// Some additions take long when they are used for the first time.
const PATIENCE: Duration = Duration::from_secs(20);
/// Names are longer than this only in Unicode, which older additions lack.
const CMIC_MASK_UNICODE: u32 = 0x4000;
/// The process ends afterwards, so commands have to be done by then.
const CMIC_MASK_NOASYNC: u32 = 0x100;
const LAST_COMMAND: u32 = 0x7FFF;
/// How long nothing may happen after a command until it counts as done.
const QUIET: Duration = Duration::from_secs(1);
/// The same for commands that seem to be at work without showing anything.
const AT_MOST: Duration = Duration::from_secs(60);

/// Shows the menu at a point on the screen, in physical pixels. Returns once
/// it is there.
pub fn show(paths: &[PathBuf], at: (i32, i32)) -> std::result::Result<(), String> {
    let failed = |_| {
        tr!(
            "The Windows menu could not be started.",
            "Das Windows-Menü ließ sich nicht starten."
        )
        .to_owned()
    };
    let mut menu = Command::new(std::env::current_exe().map_err(failed)?)
        .args([ARGUMENT, &at.0.to_string(), &at.1.to_string()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    // Otherwise the menu would stay open when clicking elsewhere. It waits for
    // the files, and so for this.
    // SAFETY: a process that we started.
    let _ = unsafe { AllowSetForegroundWindow(menu.id()) };
    if let Some(mut input) = menu.stdin.take() {
        // Fails only if the process is gone, which is noticed below.
        let _ = input.write_all(&encode(paths));
    }
    let (send, shown) = mpsc::channel();
    if let Some(mut output) = menu.stdout.take() {
        std::thread::spawn(move || send.send(output.read_exact(&mut [0]).is_ok()));
    }
    match shown.recv_timeout(PATIENCE) {
        Ok(true) => Ok(()),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = menu.kill();
            Err(tr!(
                "The Windows menu did not answer.",
                "Das Windows-Menü hat nicht geantwortet."
            )
            .into())
        }
        _ => Err(tr!(
            "The Windows menu could not be opened.",
            "Das Windows-Menü ließ sich nicht öffnen."
        )
        .into()),
    }
}

/// Paths may contain anything but NUL, also what is not valid Unicode.
fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let units = paths
        .iter()
        .flat_map(|p| p.as_os_str().encode_wide().chain([0]));
    units.flat_map(u16::to_le_bytes).collect()
}

fn decode(bytes: &[u8]) -> Vec<PathBuf> {
    let units = bytes
        .as_chunks()
        .0
        .iter()
        .map(|&unit| u16::from_le_bytes(unit));
    let units: Vec<_> = units.collect();
    let paths = units
        .split(|&unit| unit == 0)
        .filter(|path| !path.is_empty());
    paths.map(|path| OsString::from_wide(path).into()).collect()
}

/// What the process does that shows the menu.
pub fn run(mut arguments: impl Iterator<Item = String>) -> Result<()> {
    let mut number = || arguments.next()?.parse().ok();
    let (Some(x), Some(y)) = (number(), number()) else {
        return Err(E_INVALIDARG.into());
    };
    let mut paths = Vec::new();
    std::io::stdin().read_to_end(&mut paths)?;
    let paths = decode(&paths);
    // SAFETY: everything stays on this thread, and all pointers are valid for
    // the calls.
    unsafe {
        // Already set if the program says so itself.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OleInitialize(None)?;
        let busy = Busy::new()?;
        let window = create_window()?;
        let commands: IContextMenu = shell_object(&paths, &BHID_SFUIObject)?;
        let menu = CreatePopupMenu()?;
        commands
            .QueryContextMenu(menu, 0, 1, LAST_COMMAND, CMF_NORMAL)
            .ok()?;
        COMMANDS.set(Some(commands.clone()));
        let mut output = std::io::stdout();
        output.write_all(b"1")?;
        output.flush()?;
        if let Some(command) = choose(menu, window, (x, y)) {
            let before = REFERENCES.load(Ordering::SeqCst);
            // Problems are shown by whoever handles the command.
            let _ = invoke(&commands, command, window, (x, y));
            // Copied files would vanish from the clipboard with this process.
            let _ = OleFlushClipboard();
            busy.wait(before);
        }
    }
    Ok(())
}

unsafe fn choose(menu: HMENU, window: HWND, (x, y): (i32, i32)) -> Option<u32> {
    // SAFETY: a menu and a window of this thread.
    unsafe {
        let _ = SetForegroundWindow(window);
        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON).0;
        let command = TrackPopupMenuEx(menu, flags, x, y, window, None).0 as u32;
        // Documented as necessary for menus of windows that are not visible.
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        command.checked_sub(1)
    }
}

/// Commands are numbers here, as not all of them have names.
unsafe fn invoke(
    commands: &IContextMenu,
    command: u32,
    window: HWND,
    (x, y): (i32, i32),
) -> Result<()> {
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE | CMIC_MASK_NOASYNC,
        hwnd: window,
        lpVerb: PCSTR(command as usize as _),
        lpVerbW: PCWSTR(command as usize as _),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: POINT { x, y },
        ..Default::default()
    };
    // SAFETY: documented to take this larger structure as well.
    unsafe { commands.InvokeCommand((&raw const info).cast()) }
}

/// Knows whether commands are still at work, such as a window with properties.
struct Busy(IUnknown);

/// Counts the references to it, which the shell takes while it is at work.
static REFERENCES: AtomicI32 = AtomicI32::new(0);

impl Busy {
    unsafe fn new() -> Result<Self> {
        let mut object = None;
        // SAFETY: the counter lives forever.
        unsafe {
            SHCreateThreadRef(REFERENCES.as_ptr(), &mut object)?;
            let object = object.ok_or(E_INVALIDARG)?;
            SHSetThreadRef(&object)?;
            SHSetInstanceExplorer(&object);
            Ok(Self(object))
        }
    }

    /// `before` is how many references there were without a command, as some
    /// additions keep theirs.
    fn wait(self, before: i32) {
        let Self(_object) = self;
        let mut last_window = Instant::now();
        let mut last_work = Instant::now();
        while last_work.elapsed() < QUIET && last_window.elapsed() < AT_MOST {
            pump();
            if has_visible_window() {
                last_window = Instant::now();
                last_work = last_window;
            } else if REFERENCES.load(Ordering::SeqCst) > before {
                last_work = Instant::now();
            }
        }
    }
}

/// Handles messages for a moment.
fn pump() {
    // SAFETY: plain message loop.
    unsafe {
        let flags = MSG_WAIT_FOR_MULTIPLE_OBJECTS_EX_FLAGS(0);
        MsgWaitForMultipleObjectsEx(None, 100, QS_ALLINPUT, flags);
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn has_visible_window() -> bool {
    unsafe extern "system" fn check(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` points to the variable below.
        unsafe {
            let mut process = 0;
            GetWindowThreadProcessId(window, Some(&mut process));
            if process == std::process::id() && IsWindowVisible(window).as_bool() {
                *(found.0 as *mut bool) = true;
            }
        }
        true.into()
    }
    let mut found = false;
    // SAFETY: only used during the call.
    let _ = unsafe { EnumWindows(Some(check), LPARAM(&raw mut found as isize)) };
    found
}

thread_local! {
    static COMMANDS: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
}

unsafe fn create_window() -> Result<HWND> {
    let name = w!("explorer-windows-menu");
    let class = WNDCLASSW {
        lpfnWndProc: Some(on_message),
        lpszClassName: name,
        ..Default::default()
    };
    // SAFETY: the class lives as long as the process.
    unsafe {
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            name,
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
}

/// Submenus such as "Open with" are filled and drawn by whoever added them.
unsafe extern "system" fn on_message(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let for_menu = [WM_INITMENUPOPUP, WM_DRAWITEM, WM_MEASUREITEM, WM_MENUCHAR];
    let commands = COMMANDS.with_borrow(Clone::clone);
    // SAFETY: passes on what Windows sent.
    unsafe {
        if let Some(commands) = commands.filter(|_| for_menu.contains(&message)) {
            let mut result = LRESULT(0);
            if let Ok(menu) = commands.cast::<IContextMenu3>() {
                let result = &raw mut result;
                if menu
                    .HandleMenuMsg2(message, wparam, lparam, Some(result))
                    .is_ok()
                {
                    return *result;
                }
            } else if message != WM_MENUCHAR
                && let Ok(menu) = commands.cast::<IContextMenu2>()
                && menu.HandleMenuMsg(message, wparam, lparam).is_ok()
            {
                return result;
            }
        }
        DefWindowProcW(window, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Ole::OleUninitialize;

    #[test]
    fn passes_on_any_path() {
        let broken = OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x78]);
        let paths = [
            r"C:\Größe\a 'b' ;%PATH%.txt".into(),
            broken.into(),
            r"D:\日本".into(),
        ];
        assert_eq!(decode(&encode(&paths)), paths);
        assert!(decode(&[]).is_empty());
    }

    /// "Copy" from the menu has to outlive its process. On an invisible session
    /// with a separate clipboard.
    #[test]
    #[ignore = "run alone: cargo test -p explorer copied_files_stay -- --ignored"]
    fn copied_files_stay() {
        use windows_sys::Win32::System::StationsAndDesktops::{
            CreateWindowStationW, SetProcessWindowStation,
        };
        let file =
            crate::change::temp_dir().join(format!("explorer-menu-{}.txt", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, 0x37F, std::ptr::null());
            assert!(!station.is_null());
            assert_ne!(SetProcessWindowStation(station), 0);
            for (verb, cut) in [
                (windows::core::s!("copy"), false),
                (windows::core::s!("cut"), true),
            ] {
                OleInitialize(None).unwrap();
                let paths = std::slice::from_ref(&file);
                let commands: IContextMenu = shell_object(paths, &BHID_SFUIObject).unwrap();
                let menu = CreatePopupMenu().unwrap();
                commands
                    .QueryContextMenu(menu, 0, 1, LAST_COMMAND, CMF_NORMAL)
                    .unwrap();
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: CMIC_MASK_NOASYNC,
                    lpVerb: verb,
                    ..Default::default()
                };
                commands.InvokeCommand((&raw const info).cast()).unwrap();
                OleFlushClipboard().unwrap();
                drop(commands);
                OleUninitialize();
                let paths = vec![file.clone()];
                let expected = crate::clipboard::Files { paths, cut };
                assert_eq!(crate::clipboard::system::read(), Some(expected));
            }
        }
        std::fs::remove_file(&file).unwrap();
    }
}
