//! Files with an icon of their own: programs, and shortcuts to them.

use std::io::Read as _;
use std::os::windows::fs::MetadataExt as _;
use std::path::Path;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
use windows::core::{HSTRING, Interface as _};
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

use crate::preview::{ONLY_IN_CLOUD, text_of};

/// As the function above returns it.
const REMOTE: u32 = 4;

/// Whether Windows shows more for this file than an icon for its type.
pub fn has_own(path: &Path) -> bool {
    let own = ["exe", "ico", "lnk", "url"];
    let ending = path.extension().unwrap_or_default();
    own.iter().any(|own| ending.eq_ignore_ascii_case(own))
}

/// Whether getting the icon neither waits for a server that may be gone nor
/// downloads anything. Blocks. COM has to be set up.
pub fn is_near(path: &Path) -> bool {
    let is = |ending: &str| {
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ending))
    };
    let sources = if is("lnk") {
        link_sources(path)
    } else if is("url") {
        url_sources(path)
    } else {
        // The user has opened its folder already.
        return true;
    };
    sources.is_some_and(|sources| sources.iter().all(|source| is_local(source)))
}

/// Where a shortcut leads and where its icon is, without looking there.
fn link_sources(path: &Path) -> Option<Vec<String>> {
    let text = |buffer: &[u16]| {
        let end = buffer.iter().position(|&unit| unit == 0);
        String::from_utf16_lossy(&buffer[..end.unwrap_or(buffer.len())])
    };
    let (mut target, mut icon) = ([0u16; 1024], [0u16; 1024]);
    // SAFETY: valid arguments. The buffers know their length.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        // Fails for what is not a file, like a store app.
        let _ = link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32);
        let _ = link.GetIconLocation(&mut icon, &mut 0);
    }
    Some(vec![text(&target), text(&icon)])
}

/// The same for a link to a website or a game.
fn url_sources(path: &Path) -> Option<Vec<String>> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(1 << 16).read_to_end(&mut bytes).ok()?;
    let text = text_of(&bytes);
    let sources = text.lines().filter_map(|line| {
        let (key, value) = line.split_once('=')?;
        let key = key.trim();
        let value = value.trim();
        let is_file = value.to_lowercase().starts_with("file:");
        (key.eq_ignore_ascii_case("IconFile") || (key.eq_ignore_ascii_case("URL") && is_file))
            .then(|| value.to_owned())
    });
    Some(sources.collect())
}

fn is_local(source: &str) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(1) != Some(&b':') {
        // Nothing, a name, or a folder of Windows like "%SystemRoot%".
        return !source.starts_with(['\\', '/']) && !source.contains("://");
    }
    let drive = [bytes[0].into(), b':'.into(), b'\\'.into(), 0u16];
    // SAFETY: ends with a zero. Does not wait for the server.
    if unsafe { GetDriveTypeW(drive.as_ptr()) } == REMOTE {
        return false;
    }
    let in_cloud = |about: std::fs::Metadata| about.file_attributes() & ONLY_IN_CLOUD != 0;
    !Path::new(source).symlink_metadata().is_ok_and(in_cloud)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn looks_only_at_near_places() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-icons-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let link = |target: &str, icon: &str| {
            let path = folder.join("a.lnk");
            // SAFETY: valid arguments.
            unsafe {
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(target)).unwrap();
                link.SetIconLocation(&HSTRING::from(icon), 0).unwrap();
                let file: IPersistFile = link.cast().unwrap();
                file.Save(&HSTRING::from(path.as_os_str()), true).unwrap();
            }
            is_near(&path)
        };
        let url = |text: &str| {
            let path = folder.join("a.URL");
            std::fs::write(&path, text).unwrap();
            is_near(&path)
        };
        crate::shell::with_com(|| {
            let program = r"C:\Windows\notepad.exe";
            assert!(link(program, ""));
            assert!(link(program, r"%SystemRoot%\System32\shell32.dll"));
            assert!(!link(program, r"\\gone.invalid\share\a.ico"));
            Some(())
        });
        assert!(url("[InternetShortcut]\r\nURL=https://example.com/\r\n"));
        assert!(url(
            "URL=steam://rungameid/1\r\nIconFile=C:\\Windows\\a.ico"
        ));
        assert!(!url("URL=x:1\r\nIconFile=\\\\gone.invalid\\a.ico"));
        assert!(!url("URL=file://gone.invalid/a.txt"));
        assert!(!url("IconFile=https://example.com/a.ico"));
        std::fs::write(folder.join("odd.lnk"), "x").unwrap();
        crate::shell::with_com(|| {
            assert!(!is_near(&folder.join("odd.lnk")));
            Some(())
        });
        assert!(has_own(Path::new("a.EXE")) && !has_own(Path::new("exe")));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
