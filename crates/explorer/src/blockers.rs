//! Which programs keep a file from being changed.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RmEndSession, RmGetList, RmRegisterResources,
    RmStartSession,
};

use crate::files::{from_wide, wide};

/// Windows only checks files, so folders stand for what is in them.
const MOST_FILES: usize = 5000;

#[derive(Debug, Default)]
pub struct Found {
    /// Name and process id.
    pub programs: Vec<(String, u32)>,
    /// There were too many files to check all of them.
    pub incomplete: bool,
}

pub fn who_uses(paths: &[PathBuf]) -> Result<Found, String> {
    let mut files = Vec::new();
    for path in paths {
        collect(path, &mut files);
    }
    let incomplete = files.len() > MOST_FILES;
    files.truncate(MOST_FILES);
    let programs = programs(&files).map_err(|code| {
        trf!(
            "Windows could not check this (error {code}).",
            "Windows konnte das nicht prüfen (Fehler {code})."
        )
    })?;
    Ok(Found {
        programs,
        incomplete,
    })
}

fn collect(path: &Path, files: &mut Vec<PathBuf>) {
    let Ok(about) = path.symlink_metadata() else {
        return;
    };
    if about.is_file() {
        files.push(path.into());
    } else if about.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            if files.len() > MOST_FILES {
                return;
            }
            collect(&entry.path(), files);
        }
    }
}

struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session is open.
        unsafe { RmEndSession(self.0) };
    }
}

fn check(code: u32) -> Result<(), u32> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(code)
    }
}

/// Asks the part of Windows that installers use to find out what to close.
fn programs(files: &[PathBuf]) -> Result<Vec<(String, u32)>, u32> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<_> = files.iter().map(wide).collect();
    let names: Vec<_> = names.iter().map(|name| name.as_ptr()).collect();
    // SAFETY: the key has the required size, the names are NUL-terminated and
    // outlive the calls, and `count` is the room in `found`.
    unsafe {
        let mut session = 0;
        let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
        check(RmStartSession(&mut session, 0, key.as_mut_ptr()))?;
        let session = Session(session);
        let count = names.len() as u32;
        check(RmRegisterResources(
            session.0,
            count,
            names.as_ptr(),
            0,
            null(),
            0,
            null(),
        ))?;
        let mut found: Vec<RM_PROCESS_INFO> = Vec::new();
        // More programs may turn up in between.
        for _ in 0..5 {
            let (mut needed, mut count, mut reasons) = (0, found.len() as u32, 0);
            let list = if found.is_empty() {
                null_mut()
            } else {
                found.as_mut_ptr()
            };
            match RmGetList(session.0, &mut needed, &mut count, list, &mut reasons) {
                ERROR_MORE_DATA => found.resize(needed as usize + 4, std::mem::zeroed()),
                code => {
                    check(code)?;
                    found.truncate(count as usize);
                    let name = |p: &RM_PROCESS_INFO| from_wide(&p.strAppName);
                    let found = found.iter().map(|p| (name(p), p.Process.dwProcessId));
                    return Ok(found.collect());
                }
            }
        }
        Err(ERROR_MORE_DATA)
    }
}

#[cfg(test)]
mod tests {
    use super::who_uses;
    use std::fs;

    #[test]
    fn finds_the_program_that_has_a_file_open() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-block-{}", std::process::id()));
        fs::create_dir_all(folder.join("deep")).unwrap();
        let file = folder.join("deep").join("größe.txt");
        fs::write(&file, "x").unwrap();
        let users = |path| {
            let found = who_uses(&[path]).unwrap();
            assert!(!found.incomplete);
            found.programs.iter().map(|(_, id)| *id).collect::<Vec<_>>()
        };
        assert_eq!(users(file.clone()), [0; 0]);
        let open = fs::File::open(&file).unwrap();
        assert_eq!(users(file.clone()), [std::process::id()]);
        assert_eq!(
            users(folder.clone()),
            [std::process::id()],
            "within a folder"
        );
        drop(open);
        assert_eq!(users(folder.clone()), [0; 0]);
        assert_eq!(users(folder.join("missing")), [0; 0]);
        fs::remove_dir_all(&folder).unwrap();
    }
}
