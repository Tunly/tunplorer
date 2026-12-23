//! Which folders may the person at the other end of the pipe list?
//!
//! Windows shows a name to everyone who may list its folder, so that is the
//! right a hit needs. The question is put to Windows in the name of the client,
//! once for all folders that have the same permissions. That matters on hard
//! disks, where opening 200 folders can take seconds.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use search_core::query::Hit;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT, NtCreateFile,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, OBJ_CASE_INSENSITIVE, STATUS_ACCESS_DENIED, UNICODE_STRING,
};
use windows_sys::Win32::Security::RevertToSelf;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;

/// Answers are forgotten after this time. Permissions behind a number do not
/// change, but a drive letter may come to stand for another disk.
const REMEMBER: Duration = Duration::from_secs(300);

pub struct Access {
    /// Drive letter and permission number.
    known: HashMap<(char, u32), bool>,
    since: Instant,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            known: HashMap::new(),
            since: Instant::now(),
        }
    }
}

impl Access {
    /// Call before each search.
    pub fn refresh(&mut self) {
        if self.since.elapsed() > REMEMBER {
            *self = Self::default();
        }
    }

    pub fn may_see(&mut self, client: &File, hit: &Hit) -> bool {
        self.may_open(client, hit.folder(), hit.folder_rights)
    }

    /// `rights` is the permission number of the folder, 0 if unknown.
    pub fn may_open(&mut self, client: &File, folder: &str, rights: u32) -> bool {
        let drive = folder.chars().next().unwrap_or_default();
        let key = (drive, rights);
        if let Some(&known) = self.known.get(&key) {
            return known;
        }
        let Ok(Some(allowed)) = as_client(client, || may_list(folder)) else {
            // Not an answer about permissions, for example a folder that has
            // just been deleted. Says nothing about others.
            return false;
        };
        if rights != 0 {
            self.known.insert(key, allowed);
        }
        allowed
    }
}

/// Runs `f` with the rights of the client that last wrote to the pipe.
fn as_client<T>(client: &File, f: impl FnOnce() -> T) -> io::Result<T> {
    struct Revert;
    impl Drop for Revert {
        fn drop(&mut self) {
            // SAFETY: no arguments.
            if unsafe { RevertToSelf() } == 0 {
                // Going on with somebody else's rights would be wrong.
                std::process::abort();
            }
        }
    }
    // SAFETY: valid pipe handle.
    if unsafe { ImpersonateNamedPipeClient(client.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _revert = Revert;
    Ok(f())
}

/// Whether the current thread may list a folder given as `C:\...`; `None` if
/// it cannot be opened for other reasons.
fn may_list(folder: &str) -> Option<bool> {
    // Drive letters can be redefined per user, which would let a client answer
    // for a folder of the same name elsewhere. This path is the same for all.
    let mut path: Vec<u16> = format!("\\GLOBAL??\\{folder}").encode_utf16().collect();
    let length = u16::try_from(path.len() * 2).ok()?;
    let name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: path.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: null_mut(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut handle = null_mut();
    let mut status = IO_STATUS_BLOCK::default();
    // SAFETY: all pointers refer to live, initialised values; the handle is
    // closed right away.
    unsafe {
        let result = NtCreateFile(
            &mut handle,
            FILE_LIST_DIRECTORY,
            &attributes,
            &mut status,
            std::ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT,
            std::ptr::null(),
            0,
        );
        if result == STATUS_ACCESS_DENIED {
            return Some(false);
        }
        if result < 0 {
            return None;
        }
        CloseHandle(handle);
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    #[test]
    fn existing_folders_only() {
        for folder in ["C:\\", "C:\\Windows", "c:\\windows\\System32"] {
            assert_eq!(super::may_list(folder), Some(true), "{folder}");
        }
        let missing = ["", "C:\\no such folder", "C:\\Windows\\explorer.exe"];
        for folder in missing {
            assert_eq!(super::may_list(folder), None, "{folder}");
        }
        assert_eq!(super::may_list(&"x".repeat(40_000)), None);
    }
}
