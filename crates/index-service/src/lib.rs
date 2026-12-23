//! Talks to the index service. The explorer uses `client`, the service `server`.

pub mod access;
pub mod client;
pub mod protocol;
pub mod server;

/// Name of the Windows service and its folder. Changing it orphans installed
/// services, so uninstall first.
pub const SERVICE_NAME: &str = "TunplorerIndex";
pub const PIPE: &str = r"\\.\pipe\TunplorerIndex";
/// Used when the service runs as a normal program for testing.
pub const TEST_PIPE: &str = r"\\.\pipe\TunplorerIndex-test";

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.as_ref().encode_wide().chain([0]).collect()
}
