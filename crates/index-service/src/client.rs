//! Asks the service. Calls block, so keep them off the UI thread.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::Duration;

use search_core::engine::DriveStatus;
use windows_service::service::ServiceAccess;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::SECURITY_IMPERSONATION;
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};

use crate::protocol::{self, Answer, Hits, Map, Request, Sizes};
use crate::{PIPE, SERVICE_NAME, TEST_PIPE, server, wide};

pub struct Client(File);

impl Client {
    /// Connects to the installed service.
    pub fn connect() -> io::Result<Self> {
        let client = Self::open(PIPE)?;
        // Any program could offer a pipe of this name while the service is not
        // running, and would then see the searches.
        if client.server_process()? != service_process()? {
            let message = "another program answers in place of the service";
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, message));
        }
        Ok(client)
    }

    /// Connects to a service that runs as a normal program.
    pub fn connect_to_test() -> io::Result<Self> {
        Self::open(TEST_PIPE)
    }

    pub(crate) fn open(name: &str) -> io::Result<Self> {
        for _ in 0..5 {
            let opened = OpenOptions::new()
                .access_mode(server::CLIENT_ACCESS)
                // The service needs our identity to check what we may see.
                .security_qos_flags(SECURITY_IMPERSONATION)
                .open(name);
            match opened {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                    // SAFETY: NUL-terminated string.
                    unsafe { WaitNamedPipeW(wide(name).as_ptr(), 200) };
                }
                opened => return opened.map(Self),
            }
        }
        Err(io::Error::from_raw_os_error(ERROR_PIPE_BUSY as i32))
    }

    fn server_process(&self) -> io::Result<u32> {
        let mut id = 0;
        // SAFETY: valid pipe handle and target.
        match unsafe { GetNamedPipeServerProcessId(self.0.as_raw_handle(), &mut id) } {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(id),
        }
    }

    fn ask(&mut self, request: &Request) -> io::Result<Answer> {
        protocol::send_request(&mut self.0, request)?;
        match protocol::receive_answer(&mut self.0)? {
            Answer::Rejected(reason) => Err(io::Error::new(io::ErrorKind::InvalidInput, reason)),
            answer => Ok(answer),
        }
    }

    pub fn status(&mut self) -> io::Result<Vec<DriveStatus>> {
        match self.ask(&Request::Status)? {
            Answer::Status(drives) => Ok(drives),
            _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }

    /// `limit` may be at most `protocol::MAX_LIMIT`.
    pub fn search(&mut self, query: &str, limit: u16) -> io::Result<Hits> {
        let query = query.to_owned();
        match self.ask(&Request::Search { query, limit })? {
            Answer::Hits(hits) => Ok(hits),
            _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }

    /// Sizes of the folders lying directly in `folder`.
    pub fn sizes(&mut self, folder: &str) -> io::Result<Sizes> {
        let folder = folder.to_owned();
        match self.ask(&Request::Sizes { folder })? {
            Answer::Sizes(sizes) => Ok(sizes),
            _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }

    /// What takes the most room below `folder`.
    pub fn map(&mut self, folder: &str) -> io::Result<Map> {
        let folder = folder.to_owned();
        match self.ask(&Request::Map { folder })? {
            Answer::Map(map) => Ok(map),
            _ => Err(io::Error::from(io::ErrorKind::InvalidData)),
        }
    }

    /// Waits until all drives have been read.
    pub fn wait_until_read(&mut self) -> io::Result<()> {
        while self.search("", 0)?.reading {
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

fn service_process() -> io::Result<u32> {
    let error = |e| match e {
        windows_service::Error::Winapi(e) => e,
        other => io::Error::other(other),
    };
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(error)?;
    manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .and_then(|service| service.query_status())
        .map_err(error)?
        .process_id
        .ok_or_else(|| io::Error::other("the service is not running"))
}
