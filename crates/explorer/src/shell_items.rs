//! Files as the Windows shell knows them, for handing them to other programs.

use std::cell::Cell;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
use windows::Win32::System::Com::{BIND_OPTS, CoTaskMemFree, CreateBindCtx, IBindCtx, STGM_CREATE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFileSystemBindData, IFileSystemBindData_Impl, ILCombine, IShellFolder, SHBindToObject,
    SHCreateShellItemArrayFromIDLists, SHParseDisplayName, STR_FILE_SYS_BIND_DATA,
};
use windows::core::{GUID, HRESULT, HSTRING, Interface, Result, implement};

const NOT_FOUND: HRESULT = HRESULT(0x8007_0002_u32 as i32);

struct Id(*mut ITEMIDLIST);

impl Drop for Id {
    fn drop(&mut self) {
        // SAFETY: allocated by the shell for us, and freed only here.
        unsafe { CoTaskMemFree(Some(self.0.cast())) };
    }
}

/// Tells the shell about a file, which otherwise takes milliseconds for each to
/// find out by itself.
#[implement(IFileSystemBindData)]
struct Known(Cell<WIN32_FIND_DATAW>);

#[allow(non_snake_case)]
impl IFileSystemBindData_Impl for Known_Impl {
    fn SetFindData(&self, data: *const WIN32_FIND_DATAW) -> Result<()> {
        // SAFETY: called with a valid pointer.
        self.0.set(unsafe { *data });
        Ok(())
    }

    fn GetFindData(&self, data: *mut WIN32_FIND_DATAW) -> Result<()> {
        // SAFETY: called with a valid pointer.
        unsafe { *data = self.0.get() };
        Ok(())
    }
}

/// The folder of the files that were looked at last, as they mostly share it.
struct Parent<'a> {
    path: &'a Path,
    id: Id,
    folder: IShellFolder,
}

impl<'a> Parent<'a> {
    fn new(path: &'a Path) -> Result<Self> {
        let mut id = Id(null_mut());
        // SAFETY: a NUL-terminated string and pointers that outlive the calls.
        unsafe {
            let name = HSTRING::from(path.as_os_str());
            SHParseDisplayName(&name, None, &mut id.0, 0, None)?;
            let folder = SHBindToObject(None, id.0, None)?;
            Ok(Self { path, id, folder })
        }
    }
}

/// What the shell offers for these files, for example a menu.
pub fn shell_object<T: Interface>(paths: &[PathBuf], kind: &GUID) -> Result<T> {
    // SAFETY: valid objects, and strings that outlive the calls.
    unsafe {
        let known: IFileSystemBindData = Known(Cell::default()).into();
        let context: IBindCtx = CreateBindCtx(0)?;
        context.SetBindOptions(&BIND_OPTS {
            cbStruct: size_of::<BIND_OPTS>() as u32,
            grfMode: STGM_CREATE.0,
            ..Default::default()
        })?;
        context.RegisterObjectParam(STR_FILE_SYS_BIND_DATA, &known)?;

        let mut parent: Option<Parent> = None;
        let mut ids = Vec::with_capacity(paths.len());
        for path in paths {
            let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
                return Err(NOT_FOUND.into());
            };
            let about = path.symlink_metadata().map_err(|_| NOT_FOUND)?;
            let size = about.file_size();
            known.SetFindData(&WIN32_FIND_DATAW {
                dwFileAttributes: about.file_attributes(),
                nFileSizeHigh: (size >> 32) as u32,
                nFileSizeLow: size as u32,
                ..Default::default()
            })?;
            let parent = match &mut parent {
                Some(parent) if parent.path == folder => parent,
                other => other.insert(Parent::new(folder)?),
            };
            let mut id = Id(null_mut());
            let name = HSTRING::from(name);
            let window = HWND::default();
            (parent.folder).ParseDisplayName(
                window,
                &context,
                &name,
                None,
                &mut id.0,
                null_mut(),
            )?;
            ids.push(Id(ILCombine(Some(parent.id.0), Some(id.0))));
        }
        let ids: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
        // Copies the ids.
        SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, kind)
    }
}

/// `None` in tests, where windows are not real.
pub fn native_window(window: &Window) -> Option<HWND> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}
