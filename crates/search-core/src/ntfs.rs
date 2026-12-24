//! Read-only access to NTFS volumes. Needs administrator rights.

use std::fs::File;
use std::io;
use std::ops::Range;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Wdk::Storage::FileSystem::{FileHardLinkInformation, NtQueryInformationFile};
use windows_sys::Win32::Foundation::{
    ERROR_DELETE_PENDING, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER,
    ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
    GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE, RtlNtStatusToDosError, STATUS_BUFFER_OVERFLOW,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    BusTypeAta, BusTypeAtapi, BusTypeNvme, BusTypeRAID, BusTypeSas, BusTypeSata, BusTypeScsi,
    BusTypeSpaces, CreateFileW, FILE_COMPRESSION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileCompressionInfo, FileIdType,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    GetDriveTypeW, GetFileInformationByHandleEx, GetLogicalDrives, GetVolumeInformationW,
    OPEN_EXISTING, OpenFileById,
};
use windows_sys::Win32::System::IO::{DeviceIoControl, IO_STATUS_BLOCK};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_GET_NTFS_VOLUME_DATA, FSCTL_QUERY_USN_JOURNAL,
    FSCTL_READ_USN_JOURNAL, IOCTL_STORAGE_QUERY_PROPERTY, NTFS_VOLUME_DATA_BUFFER,
    PropertyStandardQuery, READ_USN_JOURNAL_DATA_V0, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_PROPERTY_QUERY, StorageDeviceProperty, USN_JOURNAL_DATA_V0,
};

use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::mft::{self, FileRecord, decode_name, record_number};
use crate::usn::{self, Record};
use windows_sys::Win32::System::Ioctl::{
    FSCTL_ENUM_USN_DATA, MFT_ENUM_DATA_V0, StorageDeviceSeekPenaltyProperty,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
/// 64 KiB, as u64 for the alignment the records need.
const BUFFER_WORDS: usize = 8 * 1024;
/// 8 KiB; MFT records have 1 or 4 KiB.
const RECORD_WORDS: usize = 1024;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Letters of all local NTFS drives.
pub fn local_drives() -> Vec<char> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, letter)| letter)
        .filter(|&letter| is_local_ntfs(letter))
        .collect()
}

fn is_local_ntfs(letter: char) -> bool {
    let root = wide(&format!("{letter}:\\"));
    let mut name = [0u16; 32];
    // SAFETY: `root` is NUL-terminated, `name` is passed with its length.
    unsafe {
        matches!(GetDriveTypeW(root.as_ptr()), DRIVE_FIXED | DRIVE_REMOVABLE)
            && GetVolumeInformationW(
                root.as_ptr(),
                null_mut(),
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            ) != 0
            && name.starts_with(&wide("NTFS"))
    }
}

/// Letters of the NTFS drives built into this computer. An open volume keeps
/// external and virtual drives from being ejected, so they are left out.
pub fn internal_drives() -> Vec<char> {
    let mut letters = local_drives();
    letters.retain(|&letter| is_internal(letter).unwrap_or(false));
    letters
}

fn is_internal(letter: char) -> io::Result<bool> {
    // Needs neither access rights nor the disk to spin up.
    let mut volume = Volume::open_with(letter, 0)?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let written = volume.control(IOCTL_STORAGE_QUERY_PROPERTY, Some(&query))?;
    if written < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    // SAFETY: size checked, buffer is 8-byte aligned. Read as raw integers.
    let bus = unsafe {
        let data = volume.buffer.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>();
        (*data).BusType
    };
    let internal = [
        BusTypeScsi,
        BusTypeAtapi,
        BusTypeAta,
        BusTypeRAID,
        BusTypeSas,
        BusTypeSata,
        BusTypeSpaces,
        BusTypeNvme,
    ];
    Ok(internal.contains(&bus))
}

/// Whether jumping between places on the drive takes time.
pub fn is_hard_disk(letter: char) -> bool {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    // The answer is version, size, then the flag.
    Volume::open_with(letter, 0).is_ok_and(|mut volume| {
        let written = volume.control(IOCTL_STORAGE_QUERY_PROPERTY, Some(&query));
        written.is_ok_and(|n| volume.bytes(n).get(8).is_some_and(|&flag| flag != 0))
    })
}

/// Reports created, changed, renamed and deleted files anywhere on a drive.
pub struct Watch(HANDLE);

// SAFETY: change notification handles may be used from any thread.
unsafe impl Send for Watch {}

impl Watch {
    pub fn new(letter: char) -> io::Result<Self> {
        let root = wide(&format!("{letter}:\\"));
        // SAFETY: `root` is NUL-terminated.
        let handle = unsafe {
            FindFirstChangeNotificationW(
                root.as_ptr(),
                1,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_ATTRIBUTES
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    /// Whether something changed since the last `true`, waiting up to `timeout`.
    pub fn changed(&self, timeout: Duration) -> io::Result<bool> {
        // SAFETY: valid handle, owned by `self`.
        unsafe {
            match WaitForSingleObject(self.0, timeout.as_millis() as u32) {
                WAIT_OBJECT_0 if FindNextChangeNotification(self.0) != 0 => Ok(true),
                WAIT_TIMEOUT => Ok(false),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: valid handle, closed once.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}

pub struct Volume {
    handle: File,
    buffer: Vec<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub journal: u64,
    pub next: i64,
}

impl Volume {
    pub fn open(letter: char) -> io::Result<Self> {
        Self::open_with(letter, GENERIC_READ)
    }

    fn open_with(letter: char, access: u32) -> io::Result<Self> {
        let path = wide(&format!("\\\\.\\{letter}:"));
        // SAFETY: `path` is NUL-terminated; the handle is owned by `File` below.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: valid handle that nothing else owns.
        let handle = unsafe { File::from_raw_handle(handle) };
        Ok(Self {
            handle,
            buffer: vec![0; BUFFER_WORDS],
        })
    }

    /// Runs a control code that fills the buffer; returns the bytes written.
    fn control<T>(&mut self, code: u32, input: Option<&T>) -> io::Result<usize> {
        self.control_into(code, input, BUFFER_WORDS)
    }

    /// Windows copies the whole output buffer for some codes, so calls made
    /// per file must offer only as many `words` as they need.
    fn control_into<T>(&mut self, code: u32, input: Option<&T>, words: usize) -> io::Result<usize> {
        let output = &mut self.buffer[..words];
        let mut written = 0;
        // SAFETY: input and output pointers match the sizes passed with them,
        // and the call is synchronous.
        let ok = unsafe {
            DeviceIoControl(
                self.handle.as_raw_handle(),
                code,
                input.map_or(null(), |i| (i as *const T).cast()),
                input.map_or(0, |_| size_of::<T>() as u32),
                output.as_mut_ptr().cast(),
                size_of_val(output) as u32,
                &mut written,
                null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(written as usize)
        }
    }

    fn bytes(&self, written: usize) -> &[u8] {
        let size = size_of_val(self.buffer.as_slice());
        // SAFETY: the buffer is initialised and at least this long.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast(), written.min(size)) }
    }

    /// The journal call returns a 64-bit "continue here" value, then records.
    fn records(&self, written: usize, f: impl FnMut(Record)) {
        usn::parse(self.bytes(written).get(8..).unwrap_or_default(), f);
    }

    /// Current end of the change journal. Never creates a journal.
    pub fn position(&mut self) -> io::Result<Position> {
        let written = self.control::<()>(FSCTL_QUERY_USN_JOURNAL, None)?;
        if written < size_of::<USN_JOURNAL_DATA_V0>() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        // SAFETY: size checked, buffer is 8-byte aligned, plain integers only.
        let data = unsafe { &*self.buffer.as_ptr().cast::<USN_JOURNAL_DATA_V0>() };
        Ok(Position {
            journal: data.UsnJournalID,
            next: data.NextUsn,
        })
    }

    /// Number of MFT records, used or not.
    pub fn record_count(&mut self) -> io::Result<u64> {
        let written = self.control::<()>(FSCTL_GET_NTFS_VOLUME_DATA, None)?;
        if written < size_of::<NTFS_VOLUME_DATA_BUFFER>() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        // SAFETY: size checked, buffer is 8-byte aligned, plain integers only.
        let data = unsafe { &*self.buffer.as_ptr().cast::<NTFS_VOLUME_DATA_BUFFER>() };
        Ok(data.MftValidDataLength as u64 / u64::from(data.BytesPerFileRecordSegment.max(1)))
    }

    /// Room is given to files in units of so many bytes.
    pub fn unit(&mut self) -> io::Result<u64> {
        let written = self.control::<()>(FSCTL_GET_NTFS_VOLUME_DATA, None)?;
        if written < size_of::<NTFS_VOLUME_DATA_BUFFER>() {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        // SAFETY: size checked, buffer is 8-byte aligned, plain integers only.
        let data = unsafe { &*self.buffer.as_ptr().cast::<NTFS_VOLUME_DATA_BUFFER>() };
        Ok(data.BytesPerCluster.into())
    }

    /// Lets Windows read these records in one go, much faster than it does for
    /// single records. They then come from the file cache. The list itself is
    /// not used, as it names only one link of each file.
    pub fn read_ahead(&mut self, range: Range<u64>) {
        let mut request = MFT_ENUM_DATA_V0 {
            StartFileReferenceNumber: range.start,
            LowUsn: 0,
            HighUsn: i64::MAX,
        };
        while request.StartFileReferenceNumber < range.end {
            // Fails at the end of the list. Worst case, reading is just slower.
            let Ok(9..) = self.control(FSCTL_ENUM_USN_DATA, Some(&request)) else {
                return;
            };
            let next = self.buffer[0] & 0xFFFF_FFFF_FFFF;
            if next <= request.StartFileReferenceNumber {
                return;
            }
            request.StartFileReferenceNumber = next;
        }
    }

    /// Raw MFT records with numbers in `range`, last one first. Windows skips
    /// the unused ones.
    pub fn file_records(
        &mut self,
        range: Range<u64>,
        mut f: impl FnMut(u32, &[u8]),
    ) -> io::Result<()> {
        const HEADER: usize = 12;
        let mut end = range.end;
        while end > range.start {
            let request = end - 1;
            let written =
                match self.control_into(FSCTL_GET_NTFS_FILE_RECORD, Some(&request), RECORD_WORDS) {
                    Ok(written) if written > HEADER => written,
                    Ok(_) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                    Err(e) => return Err(e),
                };
            let number = self.buffer[0] & 0xFFFF_FFFF_FFFF;
            if number < range.start || number > request {
                return Ok(());
            }
            if let Some(record) = record_number(number) {
                f(record, &self.bytes(written)[HEADER..]);
            }
            end = number;
        }
        Ok(())
    }

    /// Current record of a file, `None` if it is gone.
    pub fn record(&mut self, record: u32) -> Option<FileRecord> {
        let range = u64::from(record)..u64::from(record) + 1;
        let mut found = None;
        let _ = self.file_records(range, |_, data| found = mft::parse(data, |_, _| ()));
        found
    }

    /// Size of a file, asked from Windows. Slower than reading its record.
    pub fn size(&self, reference: u64) -> Option<u64> {
        let file = self.open_file(reference).ok()??;
        file.metadata().ok().map(|m| m.len())
    }

    /// Room a file takes, asked from Windows. Without streams that have a name.
    pub fn on_disk(&self, reference: u64) -> Option<u64> {
        let file = self.open_file(reference).ok()??;
        // SAFETY: plain struct that may be zero; the handle is valid, and the
        // size of the struct is passed with it.
        unsafe {
            let mut info: FILE_COMPRESSION_INFO = std::mem::zeroed();
            let known = GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileCompressionInfo,
                (&raw mut info).cast(),
                size_of::<FILE_COMPRESSION_INFO>() as u32,
            );
            (known != 0).then_some(info.CompressedFileSize as u64)
        }
    }

    /// Opens a file for its details only, or `None` if it is gone.
    fn open_file(&self, reference: u64) -> io::Result<Option<File>> {
        let id = FILE_ID_DESCRIPTOR {
            dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                FileId: reference as i64,
            },
        };
        // SAFETY: valid volume handle and descriptor; `File` owns the result.
        unsafe {
            let handle = OpenFileById(
                self.handle.as_raw_handle(),
                &id,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                null(),
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            );
            if handle == INVALID_HANDLE_VALUE {
                let error = io::Error::last_os_error();
                let gone = [
                    ERROR_FILE_NOT_FOUND,
                    ERROR_INVALID_PARAMETER,
                    ERROR_DELETE_PENDING,
                ];
                return if gone.iter().any(|&c| is(&error, c)) {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
            Ok(Some(File::from_raw_handle(handle)))
        }
    }

    /// Parent record and name of every hard link of one file, or `None` if the
    /// file is gone.
    pub fn links(&self, reference: u64) -> io::Result<Option<Vec<(u32, String)>>> {
        let Some(file) = self.open_file(reference)? else {
            return Ok(None);
        };
        let mut buffer = vec![0u64; 512];
        loop {
            let mut status = IO_STATUS_BLOCK::default();
            // SAFETY: pointers and length describe `buffer` and `status`.
            let result = unsafe {
                NtQueryInformationFile(
                    file.as_raw_handle(),
                    &mut status,
                    buffer.as_mut_ptr().cast(),
                    size_of_val(buffer.as_slice()) as u32,
                    FileHardLinkInformation,
                )
            };
            if result == STATUS_BUFFER_OVERFLOW && buffer.len() < 8 << 20 {
                buffer = vec![0; buffer.len() * 4];
            } else if result < 0 || result == STATUS_BUFFER_OVERFLOW {
                // SAFETY: plain conversion of a status code.
                let code = unsafe { RtlNtStatusToDosError(result) };
                return Err(io::Error::from_raw_os_error(code as i32));
            } else {
                // SAFETY: initialised memory, viewed as bytes.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        buffer.as_ptr().cast::<u8>(),
                        size_of_val(buffer.as_slice()),
                    )
                };
                return Ok(Some(parse_links(bytes)));
            }
        }
    }

    /// Reads changes after `position` and advances it. Returns whether there
    /// may be more.
    pub fn changes(&mut self, position: &mut Position, f: impl FnMut(Record)) -> io::Result<bool> {
        let request = READ_USN_JOURNAL_DATA_V0 {
            StartUsn: position.next,
            ReasonMask: usn::REASON_FILE_CREATE
                | usn::REASON_FILE_DELETE
                | usn::REASON_RENAME_NEW_NAME
                | usn::REASON_HARD_LINK_CHANGE
                | usn::REASON_SECURITY_CHANGE
                | usn::REASON_DATA_OVERWRITE
                | usn::REASON_DATA_EXTEND
                | usn::REASON_DATA_TRUNCATION
                | usn::REASON_BASIC_INFO_CHANGE,
            ReturnOnlyOnClose: 0,
            Timeout: 0,
            BytesToWaitFor: 0,
            UsnJournalID: position.journal,
        };
        let written = self.control(FSCTL_READ_USN_JOURNAL, Some(&request))?;
        if written < 8 {
            return Ok(false);
        }
        self.records(written, f);
        let next = self.buffer[0] as i64;
        let advanced = next != position.next;
        position.next = next;
        Ok(advanced)
    }
}

/// Reads FILE_LINKS_INFORMATION.
fn parse_links(data: &[u8]) -> Vec<(u32, String)> {
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            data.get(at..at.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    let mut links = Vec::new();
    let mut at = 8;
    let mut read = || -> Option<()> {
        for _ in 0..u32_at(4)? {
            let parent = u64::from(u32_at(at + 8)?) | u64::from(u32_at(at + 12)?) << 32;
            let length = u32_at(at + 16)? as usize * 2;
            let name = data.get(at + 20..at + 20 + length)?;
            links.push((record_number(parent)?, decode_name(name).collect()));
            match u32_at(at)? as usize {
                0 => break,
                next => at += next,
            }
        }
        Some(())
    };
    let _ = read();
    links
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == Some(code as i32)
}

/// The journal no longer covers our position, so the volume must be read again.
pub fn needs_rebuild(error: &io::Error) -> bool {
    [
        ERROR_JOURNAL_ENTRY_DELETED,
        ERROR_JOURNAL_DELETE_IN_PROGRESS,
        ERROR_JOURNAL_NOT_ACTIVE,
        ERROR_INVALID_PARAMETER,
    ]
    .iter()
    .any(|&code| is(error, code))
}
