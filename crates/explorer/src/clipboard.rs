//! Files on the clipboard, in the form Windows Explorer understands.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

/// Values of the format "Preferred DropEffect".
const COPY: u32 = 1;
const MOVE: u32 = 2;
const LINK: u32 = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Files {
    pub paths: Vec<PathBuf>,
    /// To be moved instead of copied.
    pub cut: bool,
}

/// The structure DROPFILES followed by the paths.
fn encode(paths: &[PathBuf]) -> Vec<u8> {
    let mut bytes = Vec::new();
    // Where the paths start, a point, whether it is on the frame, UTF-16.
    for number in [20u32, 0, 0, 0, 1] {
        bytes.extend(number.to_le_bytes());
    }
    for path in paths {
        let path = path.as_os_str().encode_wide().chain([0]);
        bytes.extend(path.flat_map(u16::to_le_bytes));
    }
    bytes.extend([0, 0]);
    bytes
}

fn decode(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let number = |at: usize| Some(u32::from_le_bytes(*bytes.get(at..)?.first_chunk()?));
    if number(16)? == 0 {
        return None; // Not Unicode. No longer used by anyone.
    }
    let text = bytes.get(number(0)? as usize..)?;
    let units: Vec<u16> = text
        .as_chunks()
        .0
        .iter()
        .map(|&b| u16::from_le_bytes(b))
        .collect();
    let paths = units.split(|&unit| unit == 0).take_while(|p| !p.is_empty());
    let paths: Vec<_> = paths.map(|p| OsString::from_wide(p).into()).collect();
    (!paths.is_empty()).then_some(paths)
}

#[cfg(not(test))]
pub use system::{clear, read, write};
#[cfg(test)]
pub use tests::{clear, read, write};

#[cfg_attr(test, allow(dead_code))]
pub mod system {
    use std::ptr::null_mut;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
        SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_HDROP;

    use super::{COPY, Files, LINK, MOVE, decode, encode, io};
    use crate::files::wide;

    const FILES: u32 = CF_HDROP as u32;

    /// Open until dropped.
    struct Clipboard;

    impl Clipboard {
        fn open() -> io::Result<Self> {
            // Another program may be using it for a moment.
            for _ in 0..10 {
                // SAFETY: no pointers involved.
                if unsafe { OpenClipboard(null_mut()) } != 0 {
                    return Ok(Self);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(io::Error::last_os_error())
        }

        fn get(&self, format: u32) -> Option<Vec<u8>> {
            // SAFETY: the clipboard is open. Its memory stays valid while
            // locked and is as large as `GlobalSize` says.
            unsafe {
                let memory = GetClipboardData(format);
                let data = GlobalLock(memory);
                if memory.is_null() || data.is_null() {
                    return None;
                }
                let size = GlobalSize(memory);
                let bytes = std::slice::from_raw_parts(data.cast::<u8>(), size).to_vec();
                GlobalUnlock(memory);
                Some(bytes)
            }
        }

        fn set(&self, format: u32, bytes: &[u8]) -> io::Result<()> {
            // SAFETY: the memory has room for the bytes. It belongs to Windows
            // once it is on the clipboard, and to us otherwise.
            unsafe {
                let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
                let data = GlobalLock(memory);
                if memory.is_null() || data.is_null() {
                    return Err(io::Error::last_os_error());
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast(), bytes.len());
                GlobalUnlock(memory);
                if SetClipboardData(format, memory).is_null() {
                    let error = io::Error::last_os_error();
                    GlobalFree(memory);
                    return Err(error);
                }
            }
            Ok(())
        }
    }

    impl Drop for Clipboard {
        fn drop(&mut self) {
            // SAFETY: it is open.
            unsafe { CloseClipboard() };
        }
    }

    fn effect_format() -> u32 {
        // SAFETY: a NUL-terminated string.
        unsafe { RegisterClipboardFormatW(wide("Preferred DropEffect").as_ptr()) }
    }

    pub fn write(files: &Files) -> io::Result<()> {
        let clipboard = Clipboard::open()?;
        // SAFETY: the clipboard is open.
        unsafe { EmptyClipboard() };
        // First, so that a copy never passes for the opposite.
        let effect = if files.cut { MOVE } else { COPY | LINK };
        clipboard.set(effect_format(), &effect.to_le_bytes())?;
        clipboard.set(FILES, &encode(&files.paths))
    }

    pub fn read() -> Option<Files> {
        let clipboard = Clipboard::open().ok()?;
        let paths = decode(&clipboard.get(FILES)?)?;
        let effect = clipboard.get(effect_format());
        let effect = effect.and_then(|e| Some(u32::from_le_bytes(*e.first_chunk()?)));
        let cut = effect.is_some_and(|effect| effect & (MOVE | COPY) == MOVE);
        Some(Files { paths, cut })
    }

    /// Takes cut files off once they have been moved.
    pub fn clear(files: &Files) {
        if read().as_ref() == Some(files)
            && let Ok(_clipboard) = Clipboard::open()
        {
            // SAFETY: the clipboard is open.
            unsafe { EmptyClipboard() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Files, decode, encode, io, system};
    use std::cell::RefCell;

    // Tests leave the real clipboard alone.
    thread_local!(static FILES: RefCell<Option<Files>> = const { RefCell::new(None) });

    pub fn write(files: &Files) -> io::Result<()> {
        FILES.set(Some(files.clone()));
        Ok(())
    }

    pub fn read() -> Option<Files> {
        FILES.with_borrow(Clone::clone)
    }

    pub fn clear(_: &Files) {
        FILES.set(None);
    }

    #[test]
    fn encodes_paths() {
        let paths = vec![r"C:\Größe\a b.txt".into(), r"\\server\share\c".into()];
        let bytes = encode(&paths);
        assert_eq!(decode(&bytes), Some(paths));
        assert_eq!(decode(&[]), None);
        assert_eq!(decode(&bytes[..12]), None);
        assert_eq!(decode(&encode(&[])), None);
    }

    /// Needs a process of its own: it moves to an invisible session with a
    /// separate clipboard.
    #[test]
    #[ignore = "run alone: cargo test -p explorer real_clipboard -- --ignored"]
    fn real_clipboard() {
        use windows_sys::Win32::System::StationsAndDesktops::{
            CreateWindowStationW, SetProcessWindowStation,
        };
        const ALL_ACCESS: u32 = 0x37F;
        // SAFETY: no name and default security.
        unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, ALL_ACCESS, std::ptr::null());
            assert!(!station.is_null(), "{}", io::Error::last_os_error());
            assert_ne!(SetProcessWindowStation(station), 0);
        }
        // The session may still be there from another test.
        if let Some(old) = system::read() {
            system::clear(&old);
        }
        assert_eq!(system::read(), None);
        for cut in [false, true] {
            let paths = vec![r"C:\Größe\a b.txt".into(), r"D:\c".into()];
            let files = Files { paths, cut };
            system::write(&files).unwrap();
            assert_eq!(system::read(), Some(files.clone()));
            system::clear(&Files {
                cut: !cut,
                ..files.clone()
            });
            assert_eq!(system::read(), Some(files.clone()), "something else");
            system::clear(&files);
            assert_eq!(system::read(), None);
        }
    }
}
