//! Dragging files to other programs.
//!
//! GPUI only drags within its windows. Once the mouse leaves ours, its drag is
//! ended and Windows takes over with the same files. They may come back, which
//! then looks like files from another program.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;

use gpui_kit::{Modifiers, Pixels, Point, Window};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HWND, LPARAM, POINT, S_OK,
    WPARAM,
};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, IDropSource, IDropSource_Impl,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MK_RBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LBUTTON, VK_SHIFT,
};
use windows::Win32::UI::Shell::{BHID_DataObject, SHDoDragDrop};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, IDC_ARROW, KillTimer, LoadCursorW, SendMessageW, SetCursor,
    SetTimer, WM_LBUTTONUP, WindowFromPoint,
};
use windows::core::{BOOL, HRESULT, Result, implement};

use crate::shell_items::{native_window, shell_object};

thread_local! {
    static WAITING: RefCell<Option<(Vec<PathBuf>, HWND)>> = const { RefCell::new(None) };
    static UNDER_WAY: Cell<bool> = const { Cell::new(false) };
}

/// Whether the files that Windows is dragging come from this window.
pub fn is_own() -> bool {
    UNDER_WAY.get()
}

fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: only reads the state.
    unsafe { GetKeyState(key.0.into()) < 0 }
}

/// GPUI does not know the keys while Windows drags.
pub fn keys() -> Modifiers {
    // Tests must not depend on what someone is typing meanwhile.
    if cfg!(test) {
        return Modifiers::none();
    }
    Modifiers {
        control: is_down(VK_CONTROL),
        shift: is_down(VK_SHIFT),
        ..Modifiers::none()
    }
}

/// Whether the mouse is over this window, and not over one in front of it.
fn is_over(window: HWND) -> bool {
    let mut at = POINT::default();
    // SAFETY: plain calls with valid pointers.
    unsafe { GetCursorPos(&mut at).is_err() || GetAncestor(WindowFromPoint(at), GA_ROOT) == window }
}

/// Lets Windows take over once the mouse has left the window.
pub fn when_leaving(paths: &[PathBuf], mouse: Point<Pixels>, window: &Window) {
    let Some(native) = native_window(window) else {
        return;
    };
    let size = window.viewport_size();
    let zero = Pixels::ZERO;
    let inside =
        mouse.x >= zero && mouse.y >= zero && mouse.x < size.width && mouse.y < size.height;
    if paths.is_empty() || (inside && is_over(native)) {
        return;
    }
    if WAITING.replace(Some((paths.to_vec(), native))).is_none() {
        // Windows handles everything itself until the files are dropped. That
        // must not happen within a call from GPUI, which would block it.
        // SAFETY: the function lives forever.
        unsafe { SetTimer(None, 0, 0, Some(take_over)) };
    }
}

unsafe extern "system" fn take_over(_: HWND, _: u32, timer: usize, _: u32) {
    // SAFETY: called on the thread of the window, with its timer.
    unsafe {
        let _ = KillTimer(None, timer);
        let Some((paths, window)) = WAITING.take() else {
            return;
        };
        if !is_down(VK_LBUTTON) {
            return;
        }
        let Ok(files) = shell_object::<IDataObject>(&paths, &BHID_DataObject) else {
            return;
        };
        // GPUI will not see the button go up. This ends its own drag, far away
        // from anything that files could be dropped on.
        let far = i32::from(-10_000_i16 as u16);
        let far = LPARAM((far << 16 | far) as isize);
        SendMessageW(window, WM_LBUTTONUP, Some(WPARAM(0)), Some(far));
        UNDER_WAY.set(true);
        let _ = drag(&files, window);
        UNDER_WAY.set(false);
    }
}

/// Returns once the files have been dropped. What was done with them is not
/// used: if a program asks to delete the originals, they stay nevertheless.
fn drag(files: &IDataObject, window: HWND) -> Result<DROPEFFECT> {
    let source: IDropSource = Source(window).into();
    let effects = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // SAFETY: valid objects on a thread with OLE.
    unsafe { SHDoDragDrop(None, files, &source, effects) }
}

#[implement(IDropSource)]
struct Source(HWND);

#[allow(non_snake_case)]
impl IDropSource_Impl for Source_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() || keys.contains(MK_RBUTTON) {
            DRAGDROP_S_CANCEL
        } else if keys.contains(MK_LBUTTON) {
            S_OK
        } else {
            DRAGDROP_S_DROP
        }
    }

    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        if !is_over(self.0) {
            return DRAGDROP_S_USEDEFAULTCURSORS;
        }
        // GPUI always announces a copy, although we may move our own files.
        // SAFETY: a cursor of Windows.
        unsafe {
            if let Ok(arrow) = LoadCursorW(None, IDC_ARROW) {
                SetCursor(Some(arrow));
            }
        }
        S_OK
    }
}

/// As if Windows were dragging files from this window.
#[cfg(test)]
pub fn pretend(own: bool) {
    UNDER_WAY.set(own);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{HMODULE, POINTL};
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{
        CF_HDROP, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
        ReleaseStgMedium, RevokeDragDrop,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::SetKeyboardState;
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GUITHREADINFO, GetGUIThreadInfo, GetSystemMetrics,
        PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        WM_MOUSEMOVE, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };
    use windows::core::{Ref, w};

    fn files_in(data: &IDataObject) -> Vec<PathBuf> {
        let format = FORMATETC {
            cfFormat: CF_HDROP.0,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        // SAFETY: the format is a list of files in global memory.
        unsafe {
            let mut data = data.GetData(&format).unwrap();
            let files = HDROP(data.u.hGlobal.0);
            let paths = (0..DragQueryFileW(files, u32::MAX, None)).map(|index| {
                let mut path = vec![0; DragQueryFileW(files, index, None) as usize + 1];
                let length = DragQueryFileW(files, index, Some(&mut path)) as usize;
                std::ffi::OsString::from_wide(&path[..length]).into()
            });
            let paths = paths.collect();
            ReleaseStgMedium(&mut data);
            paths
        }
    }

    fn test_files(name: &str, count: usize) -> (PathBuf, Vec<PathBuf>) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let paths = (0..count).map(|n| folder.join(format!("größe {n}.txt")));
        let paths: Vec<_> = paths.collect();
        for path in &paths {
            std::fs::write(path, "x").unwrap();
        }
        (folder, paths)
    }

    #[test]
    fn hands_over_all_files() {
        let (folder, paths) = test_files("hand-over", 3000);
        crate::shell::with_com(|| {
            let start = Instant::now();
            let data = shell_object(&paths, &BHID_DataObject).unwrap();
            let time = start.elapsed();
            println!("3000 files in {time:?}");
            assert!(time < Duration::from_secs(5), "{time:?}");
            assert_eq!(files_in(&data), paths);
            let missing = [folder.join("missing")];
            assert!(shell_object::<IDataObject>(&missing, &BHID_DataObject).is_err());
        });
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[derive(Default)]
    struct Seen {
        over: Cell<usize>,
        dropped: RefCell<Vec<PathBuf>>,
    }

    #[implement(IDropTarget)]
    struct Target(Rc<Seen>);

    #[allow(non_snake_case)]
    impl IDropTarget_Impl for Target_Impl {
        fn DragEnter(
            &self,
            _: Ref<IDataObject>,
            _: MODIFIERKEYS_FLAGS,
            _: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> Result<()> {
            unsafe { *effect = DROPEFFECT_COPY };
            Ok(())
        }
        fn DragOver(
            &self,
            _: MODIFIERKEYS_FLAGS,
            _: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> Result<()> {
            unsafe { *effect = DROPEFFECT_COPY };
            self.0.over.set(self.0.over.get() + 1);
            Ok(())
        }
        fn DragLeave(&self) -> Result<()> {
            Ok(())
        }
        fn Drop(
            &self,
            data: Ref<IDataObject>,
            _: MODIFIERKEYS_FLAGS,
            _: &POINTL,
            effect: *mut DROPEFFECT,
        ) -> Result<()> {
            unsafe { *effect = DROPEFFECT_COPY };
            *self.0.dropped.borrow_mut() = files_in(data.ok()?);
            Ok(())
        }
    }

    /// A whole drag on an invisible desktop, where it disturbs nobody.
    #[test]
    #[ignore = "run alone: cargo test -p explorer real_drag -- --ignored"]
    fn real_drag() {
        use windows_sys::Win32::System::StationsAndDesktops::{CreateDesktopW, SetThreadDesktop};
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        let (folder, paths) = test_files("drag-out", 2);
        let expected = paths.clone();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || unsafe {
            let name = crate::files::wide("explorer-drag-test");
            let null = std::ptr::null();
            let desktop = CreateDesktopW(name.as_ptr(), null, null as _, 0, 0x1000_0000, null as _);
            assert!(!desktop.is_null());
            assert_ne!(SetThreadDesktop(desktop), 0);
            OleInitialize(None).unwrap();
            let window = CreateWindowExW(
                WS_EX_TOPMOST,
                w!("LISTBOX"),
                None,
                WS_POPUP | WS_VISIBLE,
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
                None,
                None,
                None::<HMODULE>.map(Into::into),
                None,
            )
            .unwrap();
            let seen = Rc::new(Seen::default());
            let target: IDropTarget = Target(seen.clone()).into();
            RegisterDragDrop(window, &target).unwrap();
            let mut keys = [0; 256];
            keys[VK_LBUTTON.0 as usize] = 0x80;
            SetKeyboardState(&keys).unwrap();
            // Moves the mouse and lets go of the button.
            let (thread, desktop) = (GetCurrentThreadId(), desktop as usize);
            std::thread::spawn(move || {
                assert_ne!(SetThreadDesktop(desktop as _), 0);
                for step in 0..100 {
                    std::thread::sleep(Duration::from_millis(50));
                    let mut info = GUITHREADINFO {
                        cbSize: size_of::<GUITHREADINFO>() as u32,
                        ..Default::default()
                    };
                    let _ = GetGUIThreadInfo(thread, &mut info);
                    let capture = Some(info.hwndCapture).filter(|c| !c.is_invalid());
                    if capture.is_none() {
                        continue;
                    }
                    let at = LPARAM(300 << 16 | (300 + step));
                    let (message, keys) = if step < 20 {
                        (WM_MOUSEMOVE, MK_LBUTTON.0 as usize)
                    } else {
                        (WM_LBUTTONUP, 0)
                    };
                    let _ = PostMessageW(capture, message, WPARAM(keys), at);
                }
            });
            let files = shell_object(&paths, &BHID_DataObject).unwrap();
            let effect = drag(&files, HWND::default());
            let _ = done.send((effect, seen.over.get(), seen.dropped.take()));
            let _ = RevokeDragDrop(window);
            let _ = DestroyWindow(window);
            drop(files);
            OleUninitialize();
        });
        let result = result.recv_timeout(Duration::from_secs(15));
        std::fs::remove_dir_all(folder).unwrap();
        let (effect, over, dropped) = result.expect("drag did not end");
        println!("{effect:?}, over {over}");
        assert_eq!(dropped, expected);
        assert_eq!(effect, Ok(DROPEFFECT_COPY));
    }
}
