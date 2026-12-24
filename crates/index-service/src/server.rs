//! The service's end of the pipe.

use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::null_mut;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use search_core::engine::{Engine, State};
use search_core::query::Query;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountNameW, PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA,
    FILE_WRITE_EA, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::access::Access;
use crate::protocol::{self, Answer, Hits, Map, MapItem, Request, Sizes};
use crate::{SERVICE_NAME, wide};

/// Reading and writing, but not `FILE_CREATE_PIPE_INSTANCE`: nobody else may
/// add an instance of our pipe.
pub(crate) const CLIENT_ACCESS: u32 =
    FILE_GENERIC_READ | FILE_WRITE_DATA | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES;
const MAX_CONNECTIONS: u32 = 64;
/// More than fit on a screen in a readable way.
const MAP_ITEMS: usize = 6000;

/// Text form of an account's identifier.
fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: valid SID; the string is copied, then freed as documented.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(copy)
    }
}

/// The account this process runs as.
fn own_sid() -> io::Result<String> {
    let mut token = null_mut();
    let mut buffer = [0u64; 32];
    let mut length = 0;
    // SAFETY: the buffer is aligned and passed with its size, the token closed.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        );
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if ok == 0 {
            return Err(error);
        }
        sid_text((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// The identity Windows gives the installed service; `None` if not installed.
fn service_sid() -> Option<String> {
    let name = wide(format!("NT SERVICE\\{SERVICE_NAME}"));
    let (mut sid, mut domain) = ([0u64; 16], [0u16; 256]);
    let (mut sid_size, mut domain_size) = (size_of_val(&sid) as u32, domain.len() as u32);
    let mut kind = 0;
    // SAFETY: buffers are passed with their sizes.
    let ok = unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_size,
            domain.as_mut_ptr(),
            &mut domain_size,
            &mut kind,
        )
    };
    (ok != 0).then(|| sid_text(sid.as_mut_ptr().cast()).ok())?
}

/// Who may use the pipe: people logged on to this computer, not over the
/// network. The service itself needs all rights to add instances; with a
/// restricted token, Windows also asks for its service identity.
fn permissions(is_service: bool) -> io::Result<String> {
    let mut text = format!(
        "D:P(D;;GA;;;NU)(A;;GA;;;{})(A;;0x{CLIENT_ACCESS:x};;;IU)",
        own_sid()?
    );
    if is_service && let Some(sid) = service_sid() {
        text += &format!("(A;;GA;;;{sid})");
    }
    Ok(text)
}

struct Listener {
    name: Vec<u16>,
    security: *mut core::ffi::c_void,
    first: bool,
}

// SAFETY: the security descriptor is never changed and belongs to the listener.
unsafe impl Send for Listener {}

impl Listener {
    fn new(name: &str, is_service: bool) -> io::Result<Self> {
        let text = wide(permissions(is_service)?);
        let mut security = null_mut();
        // SAFETY: NUL-terminated string; the result is freed in `drop`.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut security,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            name: wide(name),
            security,
            first: true,
        })
    }

    /// Creates a free end of the pipe.
    fn instance(&mut self) -> io::Result<File> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.security,
            bInheritHandle: 0,
        };
        // Fails if another program already took the name.
        let first = if self.first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
        // SAFETY: valid name and attributes; `File` owns the handle.
        unsafe {
            let handle = CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX | first,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                MAX_CONNECTIONS,
                64 * 1024,
                4 * 1024,
                0,
                &attributes,
            );
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            self.first = false;
            Ok(File::from_raw_handle(handle))
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: allocated by Windows for us, freed once.
        unsafe { LocalFree(self.security) };
    }
}

/// Offers the pipe and answers in the background until the process ends.
pub fn start(name: &str, is_service: bool, engine: Arc<Engine>) -> io::Result<()> {
    let mut listener = Listener::new(name, is_service)?;
    let mut free = listener.instance()?;
    thread::spawn(move || {
        loop {
            let connected = connect(&free);
            // The next end comes first, so that the name is never up for grabs.
            let next = loop {
                match listener.instance() {
                    Ok(next) => break next,
                    // All connections are in use.
                    Err(_) => thread::sleep(Duration::from_millis(100)),
                }
            };
            let mut client = std::mem::replace(&mut free, next);
            if connected.is_ok() {
                let engine = engine.clone();
                // Ends when the client goes away or sends nonsense.
                thread::spawn(move || serve(&mut client, &engine));
            }
        }
    });
    Ok(())
}

fn connect(pipe: &File) -> io::Result<()> {
    // SAFETY: valid pipe handle, blocking call.
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => Ok(()),
        e => Err(e),
    }
}

fn serve(client: &mut File, engine: &Engine) -> io::Result<()> {
    let mut access = Access::default();
    loop {
        let answer = match protocol::receive_request(client)? {
            Request::Status => Answer::Status(engine.drives().iter().map(|d| d.status()).collect()),
            Request::Search { query, limit } => match Query::parse(&query) {
                Err(reason) => Answer::Rejected(reason),
                Ok(query) => {
                    // Asked first: a drive that becomes ready meanwhile may
                    // have been missed.
                    let reading = engine.is_reading();
                    access.refresh();
                    let (hits, more) = engine
                        .search_allowed(&query, limit.into(), |hit| access.may_see(client, hit));
                    Answer::Hits(Hits {
                        hits,
                        more,
                        reading,
                    })
                }
            },
            Request::Sizes { folder } => {
                access.refresh();
                Answer::Sizes(sizes(client, engine, &mut access, &folder))
            }
            Request::Map { folder } => {
                access.refresh();
                Answer::Map(map(client, engine, &mut access, &folder))
            }
        };
        protocol::send_answer(client, &answer)?;
    }
}

/// Empty for folders that do not exist, are not in the index, or may not be
/// opened; the client is not told which. The size of a folder does count what
/// is in locked folders below it, but these get no size of their own.
fn sizes(client: &File, engine: &Engine, access: &mut Access, folder: &str) -> Sizes {
    let Some(drive) = engine.drive_of(folder) else {
        return Sizes::default();
    };
    let reading = drive.state() == State::Reading;
    let found = drive.folder_sizes(folder);
    let found = found.filter(|found| access.may_open(client, &found.path, found.rights));
    let Some(found) = found else {
        return Sizes {
            reading,
            ..Default::default()
        };
    };
    let start = found.path.trim_end_matches('\\');
    let allowed = found.folders.into_iter().filter(|folder| {
        let path = format!("{start}\\{}", folder.name);
        access.may_open(client, &path, folder.rights)
    });
    Sizes {
        folders: allowed.map(|folder| (folder.name, folder.size)).collect(),
        reading,
    }
}

/// Empty in the same cases as `sizes`. Folders that the user may not open are
/// left out, and with them everything below.
fn map(client: &File, engine: &Engine, access: &mut Access, folder: &str) -> Map {
    let Some(drive) = engine.drive_of(folder) else {
        return Map::default();
    };
    let reading = drive.state() == State::Reading;
    let found = drive.map(folder, MAP_ITEMS);
    let Some(found) = found.filter(|map| access.may_open(client, &map.path, map.rights)) else {
        return Map {
            reading,
            ..Default::default()
        };
    };
    let allowed = |path: &str, rights| access.may_open(client, path, rights);
    Map {
        size: found.size,
        items: only_allowed(found, allowed),
        reading,
    }
}

fn only_allowed(
    map: search_core::map::Map,
    mut allowed: impl FnMut(&str, u32) -> bool,
) -> Vec<MapItem> {
    let start = map.path.trim_end_matches('\\').to_owned();
    // New places and paths of the folders that are shown.
    let mut folders: Vec<Option<(u32, String)>> = Vec::with_capacity(map.items.len());
    let mut items: Vec<MapItem> = Vec::new();
    for item in map.items {
        let own = items.len() as u32;
        let above = match item.parent {
            None => Some((None, &start)),
            Some(parent) => folders[parent as usize]
                .as_ref()
                .map(|(at, path)| (Some(*at), path)),
        };
        let mut folder = None;
        if let Some((parent, above)) = above {
            if item.is_dir {
                let path = format!("{above}\\{}", item.name);
                folder = allowed(&path, item.rights).then_some((own, path));
            }
            if !item.is_dir || folder.is_some() {
                items.push(MapItem {
                    parent,
                    name: item.name,
                    is_dir: item.is_dir,
                    size: item.size,
                });
            }
        }
        folders.push(folder);
    }
    items
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;
    use crate::client::Client;

    #[test]
    fn shows_nothing_from_locked_folders() {
        let item = |parent, name: &str, is_dir, rights| search_core::map::Item {
            parent,
            name: name.into(),
            is_dir,
            size: 1,
            rights,
        };
        let map = search_core::map::Map {
            path: "C:\\".into(),
            rights: 0,
            size: 9,
            items: vec![
                item(None, "locked", true, 1),
                item(Some(0), "inner", true, 2),
                item(Some(1), "secret.txt", false, 0),
                item(None, "open", true, 2),
                item(Some(3), "sub", true, 2),
                item(Some(4), "a.txt", false, 0),
                item(None, "b.txt", false, 0),
            ],
        };
        let mut asked = Vec::new();
        let items = only_allowed(map, |path, rights| {
            asked.push(path.to_owned());
            rights != 1
        });
        let items: Vec<_> = items.iter().map(|i| (i.parent, i.name.as_str())).collect();
        let expected = [
            (None, "open"),
            (Some(0), "sub"),
            (Some(1), "a.txt"),
            (None, "b.txt"),
        ];
        assert_eq!(items, expected);
        assert_eq!(asked, ["C:\\locked", "C:\\open", "C:\\open\\sub"]);
    }

    #[test]
    fn answers_over_the_pipe_and_survives_nonsense() {
        let name = format!("{}-{}", crate::TEST_PIPE, std::process::id());
        start(&name, false, Arc::new(Engine::default())).unwrap();
        assert!(
            start(&name, false, Arc::new(Engine::default())).is_err(),
            "a taken name is noticed"
        );

        let mut client = Client::open(&name).unwrap();
        assert_eq!(client.status().unwrap(), []);
        assert_eq!(client.search("x", 10).unwrap(), Hits::default());
        let error = client.search("type:nonsense", 10).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(client.search("still there", 10).is_ok());
        for folder in ["C:\\", "", "\\\\server\\x", "ä"] {
            assert_eq!(client.sizes(folder).unwrap(), Sizes::default());
            assert_eq!(client.map(folder).unwrap(), Map::default());
        }

        let mut bad = std::fs::OpenOptions::new();
        let access = std::os::windows::fs::OpenOptionsExt::access_mode(&mut bad, CLIENT_ACCESS);
        let mut bad = access.open(&name).unwrap();
        bad.write_all(&[3, 0, 0, 0, 9, 9, 9]).unwrap();
        assert!(!matches!(bad.read(&mut [0; 8]), Ok(1..)), "disconnected");
        assert!(client.search("others go on", 10).is_ok());
        assert!(Client::open(&name).unwrap().status().is_ok());
    }
}
