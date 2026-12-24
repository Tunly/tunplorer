//! Opening files the way Windows Explorer does, and terminals.

use std::io;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::ptr::null_mut;

use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::files::wide;

const NO_ASSOCIATION: usize = 31;

/// Sets up COM on this thread, as the shell and its extensions need it. `work`
/// must not return COM objects.
pub fn with_com<T>(work: impl FnOnce() -> T) -> T {
    // SAFETY: released on the same thread if it was set up.
    unsafe {
        let options = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
        let com = CoInitializeEx(std::ptr::null(), options as u32);
        let result = work();
        if com >= 0 {
            CoUninitialize();
        }
        result
    }
}

/// Opens a file with its default program. May take a while.
pub fn open(path: &Path) -> Result<(), String> {
    // Programs expect to start in their own folder.
    let folder = path.parent().map(wide);
    let (file, name) = (wide(path), path.file_name().unwrap_or_default().display());
    // SAFETY: NUL-terminated strings that outlive the call.
    let result = with_com(|| unsafe {
        ShellExecuteW(
            null_mut(),
            std::ptr::null(),
            file.as_ptr(),
            std::ptr::null(),
            folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr()),
            SW_SHOWNORMAL,
        ) as usize
    });
    match result {
        // Documented: anything above 32 is success.
        33.. => Ok(()),
        NO_ASSOCIATION => Err(trf!(
            "No program is set for “{name}”.",
            "Für „{name}“ ist kein Programm festgelegt."
        )),
        code => Err(trf!(
            "“{name}” cannot be opened (error {code}).",
            "„{name}“ lässt sich nicht öffnen (Fehler {code})."
        )),
    }
}

/// Opens Windows Terminal in a folder, or PowerShell where it is missing.
pub fn open_terminal(folder: &Path) -> io::Result<()> {
    // The folder is not passed as text, as Terminal reads ";" in it as the
    // start of another command.
    let terminal = Command::new("wt.exe")
        .args(["-d", "."])
        .current_dir(folder)
        .spawn();
    if terminal.is_err() {
        Command::new("powershell.exe")
            .current_dir(folder)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::{fs, thread};

    #[test]
    fn opens_a_file_in_its_own_folder() {
        let folder =
            crate::change::temp_dir().join(format!("explorer öffnen {}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let script = folder.join("mark it.cmd");
        fs::write(&script, "@echo x> opened.txt\r\n").unwrap();
        super::open(&script).unwrap();
        let opened = (0..100).any(|_| {
            thread::sleep(Duration::from_millis(50));
            folder.join("opened.txt").exists()
        });
        // The console may still hold the folder for a moment.
        let removed = (0..100).any(|_| {
            thread::sleep(Duration::from_millis(50));
            fs::remove_dir_all(&folder).is_ok()
        });
        assert!(opened && removed);
        assert!(super::open(&folder.join("missing.txt")).is_err());
    }
}
