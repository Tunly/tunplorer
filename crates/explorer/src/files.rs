//! Drives and folder contents, straight from Windows. Everything here may
//! block and belongs on a background thread, except where noted.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
#[cfg(not(test))]
use std::sync::OnceLock;
use std::{fs, io, mem, slice};
#[cfg(not(test))]
use windows_sys::Win32::Globalization::{GetLocaleInfoEx, LOCALE_STHOUSAND};

use search_core::query::Hit;
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Globalization::{
    DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, LCMAP_SORTKEY, LCMapStringEx,
    LINGUISTIC_IGNORECASE, LOCALE_SDECIMAL, SORT_DIGITSASNUMBERS, TIME_NOSECONDS,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM,
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, SHFILEINFOW,
    SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetKnownFolderPath,
};

use crate::content::{Found, Place};

pub fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub fn from_wide(text: &[u16]) -> String {
    let end = text.iter().position(|&c| c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

impl DriveKind {
    pub fn text(self) -> &'static str {
        match self {
            Self::Fixed => tr!("Local Disk", "Lokaler Datenträger"),
            Self::Removable => tr!("Removable Disk", "Wechseldatenträger"),
            Self::Network => tr!("Network Drive", "Netzlaufwerk"),
            Self::Optical => tr!("Optical Drive", "Optisches Laufwerk"),
            Self::Other => tr!("Drive", "Laufwerk"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub letter: char,
    pub kind: DriveKind,
    /// Unknown until read, and while no medium is inserted.
    pub details: Option<DriveDetails>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveDetails {
    pub label: String,
    pub free: u64,
    pub total: u64,
}

impl Drive {
    pub fn root(&self) -> String {
        format!("{}:\\", self.letter)
    }

    pub fn name(&self) -> String {
        let label = self.details.as_ref().map_or("", |d| d.label.as_str());
        let label = if label.is_empty() {
            self.kind.text()
        } else {
            label
        };
        format!("{label} ({}:)", self.letter)
    }
}

/// One bit per drive letter. Fast enough for the UI thread.
pub fn drive_mask() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLogicalDrives() }
}

/// All drives without their details. Touches no disk.
pub fn drives(mask: u32) -> Vec<Drive> {
    ('A'..='Z')
        .enumerate()
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, letter)| {
            // SAFETY: NUL-terminated string.
            let kind = match unsafe { GetDriveTypeW(wide(format!("{letter}:\\")).as_ptr()) } {
                2 => DriveKind::Removable,
                3 => DriveKind::Fixed,
                4 => DriveKind::Network,
                5 => DriveKind::Optical,
                _ => DriveKind::Other,
            };
            Drive {
                letter,
                kind,
                details: None,
            }
        })
        .collect()
}

pub fn drive_details(letter: char) -> Option<DriveDetails> {
    let root = wide(format!("{letter}:\\"));
    let mut label = [0u16; 261];
    let (mut free, mut total) = (0, 0);
    // SAFETY: `root` is NUL-terminated, buffers are passed with their length.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            0,
        ) != 0
            && GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, null_mut()) != 0
    };
    ok.then(|| DriveDetails {
        label: from_wide(&label),
        free,
        total,
    })
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// For hits of a search the whole path, as only that is unique.
    pub name: OsString,
    pub is_dir: bool,
    /// For folders only once the index service has told it.
    pub size: Option<u64>,
    /// Leads to another place, where its contents are counted.
    is_link: bool,
    /// Windows file time, 0 if unknown.
    pub modified: u64,
    /// Index into `Listing::kinds`.
    kind: u16,
    /// Hidden files are drawn paler.
    pub hidden: bool,
    sort_key: Box<[u8]>,
    /// Where a text was found in it.
    pub place: Option<Box<Place>>,
}

impl Entry {
    /// The name without the folder.
    pub fn label(&self) -> &OsStr {
        label(&self.name)
    }

    /// The folder of a hit.
    pub fn folder(&self) -> &Path {
        Path::new(&self.name).parent().unwrap_or(Path::new(""))
    }
}

/// File name of a hit. Other names stay as they are.
pub fn label(name: &OsStr) -> &OsStr {
    Path::new(name).file_name().unwrap_or(name)
}

#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Left out by the filter, in no particular order.
    filtered: Vec<Entry>,
    kinds: Vec<String>,
}

/// Positions in `Listing::kinds` by extension.
#[derive(Default)]
pub struct Kinds(HashMap<OsString, u16>);

/// Entries of a folder: whether it is a folder, size and time by name.
pub struct Names(HashMap<String, (bool, Option<u64>, u64)>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difference {
    Missing,
    Changed,
}

fn key(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

impl Names {
    /// Goes by size and time, not by content. Folders only need the same name.
    pub fn difference(&self, entry: &Entry) -> Option<Difference> {
        // FAT stores times in steps of two seconds.
        const TOLERANCE: u64 = 2 * 10_000_000;
        let Some(&(is_dir, size, modified)) = self.0.get(&key(&entry.name)) else {
            return Some(Difference::Missing);
        };
        let same = is_dir == entry.is_dir
            && (is_dir || (size == entry.size && modified.abs_diff(entry.modified) <= TOLERANCE));
        (!same).then_some(Difference::Changed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Name,
    /// Only for hits.
    Folder,
    /// Only for hits within files.
    Place,
    Modified,
    Kind,
    Size,
}

impl SortBy {
    pub fn title(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Folder => tr!("Folder", "Ordner"),
            Self::Place => tr!("Match", "Fundstelle"),
            Self::Modified => tr!("Modified", "Geändert"),
            Self::Kind => tr!("Type", "Typ"),
            Self::Size => tr!("Size", "Größe"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self {
            by: SortBy::Name,
            descending: false,
        }
    }
}

impl Listing {
    pub fn kind(&self, entry: &Entry) -> &str {
        &self.kinds[entry.kind as usize]
    }

    /// Folders always come first, equal values are ordered by name.
    pub fn sort(&mut self, sort: Sort) {
        let kinds: Vec<Box<[u8]>> = self.kinds.iter().map(|k| sort_key(k.as_ref())).collect();
        self.entries.sort_unstable_by(|a, b| {
            let by_name = || {
                a.sort_key
                    .cmp(&b.sort_key)
                    .then_with(|| a.name.cmp(&b.name))
            };
            let order = match sort.by {
                SortBy::Name => by_name(),
                SortBy::Folder => a.folder().cmp(b.folder()),
                SortBy::Place => {
                    let text = |entry: &Entry| entry.place.as_ref().map(|p| p.text.to_lowercase());
                    text(a).cmp(&text(b))
                }
                SortBy::Modified => a.modified.cmp(&b.modified),
                SortBy::Kind => kinds[a.kind as usize].cmp(&kinds[b.kind as usize]),
                SortBy::Size => a.size.cmp(&b.size),
            };
            let order = if sort.descending {
                order.reverse()
            } else {
                order
            };
            b.is_dir.cmp(&a.is_dir).then(order).then_with(by_name)
        });
    }

    /// Shows only entries whose name contains all words, in any order.
    pub fn filter(&mut self, text: &str, sort: Sort) {
        if !self.filtered.is_empty() {
            self.entries.append(&mut self.filtered);
            self.sort(sort);
        }
        let text = text.to_lowercase();
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            return;
        }
        let entries = mem::take(&mut self.entries);
        (self.entries, self.filtered) = entries.into_iter().partition(|entry| {
            let name = entry.name.to_string_lossy().to_lowercase();
            words.iter().all(|word| name.contains(word))
        });
    }

    /// Fills in how much is in each folder, and orders them if it is by size.
    pub fn set_folder_sizes(&mut self, sizes: &HashMap<OsString, u64>, sort: Sort) {
        for entry in self.entries.iter_mut().chain(&mut self.filtered) {
            if entry.is_dir && !entry.is_link {
                entry.size = sizes.get(&entry.name).copied();
            }
        }
        if sort.by == SortBy::Size {
            self.sort(sort);
        }
    }

    pub fn has_folders(&self) -> bool {
        self.all().any(|entry| entry.is_dir)
    }

    /// Including those the filter leaves out.
    pub fn total(&self) -> usize {
        self.entries.len() + self.filtered.len()
    }

    fn all(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().chain(&self.filtered)
    }

    pub fn lower_names(&self) -> HashSet<String> {
        self.all().map(|entry| key(&entry.name)).collect()
    }

    /// For comparing another folder with this one.
    pub fn by_name(&self) -> Names {
        let names = self
            .all()
            .map(|e| (key(&e.name), (e.is_dir, e.size, e.modified)));
        Names(names.collect())
    }

    /// How many entries are missing in the other folder, and how many differ.
    pub fn count_differences(&self, other: &Names) -> (usize, usize) {
        self.all().fold((0, 0), |(missing, changed), entry| {
            match other.difference(entry) {
                None => (missing, changed),
                Some(Difference::Missing) => (missing + 1, changed),
                Some(Difference::Changed) => (missing, changed + 1),
            }
        })
    }

    /// Hits of a search, best first.
    pub fn of_hits(hits: Vec<Hit>) -> Self {
        let mut listing = Self::default();
        let mut known = HashMap::new();
        for hit in hits {
            let modified = u64::from(hit.details.modified);
            listing.push(
                &mut known,
                Entry {
                    sort_key: Box::default(),
                    name: hit.path.into(),
                    is_dir: hit.is_dir,
                    size: (!hit.is_dir).then_some(hit.details.size),
                    is_link: false,
                    modified: match modified {
                        0 => 0,
                        seconds => (seconds + EPOCH) * 10_000_000,
                    },
                    kind: 0,
                    hidden: hit.details.hidden,
                    place: None,
                },
            );
        }
        listing
    }

    /// Adds files a text was found in, except known ones. `kinds` stays with
    /// the listing.
    pub fn add_found(&mut self, found: Vec<Found>, kinds: &mut Kinds) {
        let known: HashSet<OsString> = self.entries.iter().map(|e| e.name.clone()).collect();
        for found in found {
            let name = found.path.into_os_string();
            if known.contains(&name) {
                continue;
            }
            let entry = Entry {
                sort_key: Box::default(),
                name,
                is_dir: false,
                size: Some(found.size),
                is_link: false,
                modified: found.modified,
                kind: 0,
                hidden: found.hidden,
                place: Some(Box::new(found.place)),
            };
            self.push(&mut kinds.0, entry);
        }
    }

    /// Adds an entry after finding out its kind and its place in the order.
    fn push(&mut self, known: &mut HashMap<OsString, u16>, mut entry: Entry) {
        // "/" cannot occur in an extension, so it stands for folders.
        let extension = if entry.is_dir {
            OsString::from("/")
        } else {
            let extension = Path::new(&entry.name).extension();
            extension.unwrap_or_default().to_ascii_lowercase()
        };
        entry.kind = *known.entry(extension).or_insert_with_key(|extension| {
            // Past the limit of u16, further kinds share the last one.
            if self.kinds.len() < usize::from(u16::MAX) {
                self.kinds.push(kind_name(extension, entry.is_dir));
            }
            (self.kinds.len() - 1) as u16
        });
        entry.sort_key = sort_key(entry.label());
        self.entries.push(entry);
    }

    /// Path of a hit after a change, also when a folder above it was changed.
    pub fn now_called(
        path: &OsStr,
        gone: &[PathBuf],
        renamed: &[(PathBuf, PathBuf)],
    ) -> Option<OsString> {
        let path = Path::new(path);
        for (old, new) in renamed {
            if path == old {
                return Some(new.into());
            }
            if let Ok(rest) = path.strip_prefix(old) {
                return Some(new.join(rest).into());
            }
        }
        let gone = gone.iter().any(|gone| path.starts_with(gone));
        (!gone).then(|| path.into())
    }

    /// Brings hits up to date after files were removed or renamed.
    pub fn follow(&mut self, gone: &[PathBuf], renamed: &[(PathBuf, PathBuf)]) {
        let mut known = HashMap::new();
        for mut entry in mem::take(&mut self.entries) {
            if let Some(name) = Self::now_called(&entry.name, gone, renamed) {
                entry.name = name;
                self.push(&mut known, entry);
            }
        }
    }

    pub fn position(&self, name: &OsStr) -> Option<usize> {
        self.entries.iter().position(|e| e.name == name)
    }
}

/// Seconds between 1601, where file times start, and 1970.
const EPOCH: u64 = 11_644_473_600;

/// Desktop, downloads and so on, wherever they have been moved to.
pub fn personal_folders() -> Vec<(PathBuf, &'static str)> {
    let folders = [
        (FOLDERID_Desktop, "Desktop"),
        (FOLDERID_Downloads, "Downloads"),
        (FOLDERID_Documents, tr!("Documents", "Dokumente")),
        (FOLDERID_Pictures, tr!("Pictures", "Bilder")),
    ];
    let path = |id| {
        let mut text = null_mut();
        // SAFETY: on success `text` is a NUL-terminated string, which has to be
        // freed in any case.
        unsafe {
            let found = SHGetKnownFolderPath(&id, 0, null_mut(), &mut text) >= 0;
            let path = found.then(|| {
                let length = (0..).take_while(|&i| *text.add(i) != 0).count();
                OsString::from_wide(slice::from_raw_parts(text, length)).into()
            });
            CoTaskMemFree(text.cast());
            path
        }
    };
    let found = folders.map(|(id, name)| Some((path(id)?, name)));
    found.into_iter().flatten().collect()
}

/// What Windows Explorer is set to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visibility {
    pub hidden: bool,
    pub system: bool,
}

impl Visibility {
    pub fn from_windows() -> Self {
        Self {
            hidden: explorer_setting("Hidden") == 1,
            system: explorer_setting("ShowSuperHidden") == 1,
        }
    }

    fn shows(self, attributes: u32) -> bool {
        let hidden = attributes & FILE_ATTRIBUTE_HIDDEN != 0;
        let protected = hidden && attributes & FILE_ATTRIBUTE_SYSTEM != 0;
        (self.hidden || !hidden) && (self.system || !protected)
    }
}

fn explorer_setting(name: &str) -> u32 {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced");
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: NUL-terminated strings, `value` is 4 bytes as stated in `size`.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    value
}

pub fn list(folder: &Path, visibility: Visibility, sort: Sort) -> io::Result<Listing> {
    let mut listing = Listing::default();
    let mut known = HashMap::new();
    for entry in fs::read_dir(folder)? {
        // On Windows both the entry and its metadata come with the listing.
        let Ok(entry) = entry else { continue };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let attributes = metadata.file_attributes();
        if !visibility.shows(attributes) {
            continue;
        }
        let is_dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let entry = Entry {
            sort_key: Box::default(),
            name: entry.file_name(),
            is_dir,
            size: (!is_dir).then(|| metadata.file_size()),
            is_link: metadata.file_type().is_symlink(),
            modified: metadata.last_write_time(),
            kind: 0,
            hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
            place: None,
        };
        listing.push(&mut known, entry);
    }
    listing.sort(sort);
    Ok(listing)
}

/// The type as Windows names it, for example "Textdokument".
fn kind_name(extension: &OsStr, is_dir: bool) -> String {
    let (sample, attributes) = if is_dir {
        (OsString::from("folder"), FILE_ATTRIBUTE_DIRECTORY)
    } else {
        let mut name = OsString::from("file.");
        name.push(extension);
        (name, FILE_ATTRIBUTE_NORMAL)
    };
    // SAFETY: plain struct that may be zero; size and string are valid.
    let info = unsafe {
        let mut info: SHFILEINFOW = mem::zeroed();
        SHGetFileInfoW(
            wide(sample).as_ptr(),
            attributes,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
        info
    };
    match from_wide(&info.szTypeName) {
        name if !name.is_empty() => name,
        _ if is_dir => tr!("File folder", "Dateiordner").into(),
        _ => tr!("File", "Datei").into(),
    }
}

/// Bytes that compare like Windows sorts names: by language, ignoring case,
/// and with "2" before "10".
fn sort_key(name: &OsStr) -> Box<[u8]> {
    let name: Vec<u16> = name.encode_wide().collect();
    let flags = LCMAP_SORTKEY | LINGUISTIC_IGNORECASE | SORT_DIGITSASNUMBERS;
    let map = |out: &mut [u8]| {
        // SAFETY: lengths match the slices; for sort keys the output counts bytes.
        unsafe {
            LCMapStringEx(
                null(),
                flags,
                name.as_ptr(),
                name.len() as i32,
                if out.is_empty() {
                    null_mut()
                } else {
                    out.as_mut_ptr().cast()
                },
                out.len() as i32,
                null(),
                null(),
                0,
            )
        }
    };
    let mut buffer = [0u8; 1024];
    match map(&mut buffer) {
        0 if name.is_empty() => Box::default(),
        0 => {
            let mut long = vec![0; map(&mut []) as usize];
            map(&mut long);
            long.into()
        }
        length => buffer[..length as usize].into(),
    }
}

/// Orders two names the way folder contents are ordered.
#[cfg(test)]
fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    sort_key(a.as_ref()).cmp(&sort_key(b.as_ref()))
}

pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 999.5 rather than 1024, so that no rounded value has four digits.
    while value >= 999.5 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let digits = if value < 9.95 { 1 } else { 0 };
    format!("{value:.digits$} {}", UNITS[unit]).replace('.', separator(LOCALE_SDECIMAL))
}

/// `LOCALE_SDECIMAL` or `LOCALE_STHOUSAND` in the user's Windows format.
#[cfg(not(test))]
pub fn separator(which: u32) -> &'static str {
    static BOTH: OnceLock<[String; 2]> = OnceLock::new();
    let both = BOTH.get_or_init(|| {
        [LOCALE_SDECIMAL, LOCALE_STHOUSAND].map(|which| {
            let mut text = [0u16; 8];
            // SAFETY: the buffer is passed with its length.
            unsafe { GetLocaleInfoEx(null(), which, text.as_mut_ptr(), text.len() as i32) };
            from_wide(&text)
        })
    });
    &both[usize::from(which == LOCALE_STHOUSAND)]
}

/// Tests expect the American one, whatever is set in Windows.
#[cfg(test)]
pub fn separator(which: u32) -> &'static str {
    if which == LOCALE_SDECIMAL { "." } else { "," }
}

/// Local date and time in the user's Windows format. Fast.
pub fn format_time(file_time: u64) -> String {
    if file_time == 0 {
        return String::new();
    }
    let time = FILETIME {
        dwLowDateTime: file_time as u32,
        dwHighDateTime: (file_time >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let (mut date, mut clock) = ([0u16; 80], [0u16; 80]);
    // SAFETY: valid structs, buffers are passed with their length.
    unsafe {
        if FileTimeToSystemTime(&time, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) == 0
        {
            return String::new();
        }
        GetDateFormatEx(
            null(),
            DATE_SHORTDATE,
            &local,
            null(),
            date.as_mut_ptr(),
            80,
            null(),
        );
        GetTimeFormatEx(
            null(),
            TIME_NOSECONDS,
            &local,
            null(),
            clock.as_mut_ptr(),
            80,
        );
    }
    format!("{} {}", from_wide(&date), from_wide(&clock))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    const ALL: Visibility = Visibility {
        hidden: true,
        system: true,
    };

    struct Temp(std::path::PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let path =
                crate::change::temp_dir().join(format!("explorer-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn names(listing: &Listing) -> Vec<&str> {
        listing
            .entries
            .iter()
            .map(|e| e.name.to_str().unwrap())
            .collect()
    }

    #[test]
    fn sorts_names_like_windows() {
        assert_eq!(compare("Bild 2.jpg", "Bild 10.jpg"), Ordering::Less);
        assert_eq!(compare("apfel", "Birne"), Ordering::Less);
        assert_eq!(compare("Äpfel", "Birne"), Ordering::Less);
        assert_eq!(compare("ABC", "abc"), Ordering::Equal);
        assert_ne!(compare(&"x".repeat(250), &"x".repeat(251)), Ordering::Equal);
    }

    #[test]
    fn lists_and_sorts_a_folder() {
        let temp = Temp::new("list");
        fs::create_dir(temp.0.join("z folder")).unwrap();
        fs::write(temp.0.join("b 10.txt"), "12345").unwrap();
        fs::write(temp.0.join("B 9.txt"), "1").unwrap();
        fs::write(temp.0.join("a.zzz"), "123").unwrap();
        let mut listing = list(&temp.0, ALL, Sort::default()).unwrap();
        assert_eq!(
            names(&listing),
            ["z folder", "a.zzz", "B 9.txt", "b 10.txt"]
        );
        assert!(listing.entries[0].is_dir && !listing.kind(&listing.entries[0]).is_empty());
        assert_ne!(
            listing.kind(&listing.entries[1]),
            listing.kind(&listing.entries[2])
        );

        listing.sort(Sort {
            by: SortBy::Size,
            descending: true,
        });
        assert_eq!(
            names(&listing),
            ["z folder", "b 10.txt", "a.zzz", "B 9.txt"]
        );
        listing.sort(Sort {
            by: SortBy::Name,
            descending: true,
        });
        assert_eq!(
            names(&listing),
            ["z folder", "b 10.txt", "B 9.txt", "a.zzz"]
        );
        assert_eq!(listing.position("a.zzz".as_ref()), Some(3));
        assert!(list(&temp.0.join("missing"), ALL, Sort::default()).is_err());
    }

    #[test]
    fn folders_get_their_sizes_later() {
        let temp = Temp::new("sizes");
        for name in ["a", "b", "c"] {
            fs::create_dir(temp.0.join(name)).unwrap();
        }
        fs::write(temp.0.join("file.txt"), "12345").unwrap();
        let link = temp.0.join("link");
        // Needs no rights, unlike a symbolic link.
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &temp.0.join("a")])
            .output();
        assert!(made.unwrap().status.success());
        let mut listing = list(&temp.0, ALL, Sort::default()).unwrap();
        fs::remove_dir(&link).unwrap();
        let sizes = |listing: &Listing| -> Vec<_> {
            let entries = listing.entries.iter();
            entries
                .map(|e| (e.name.to_str().unwrap().to_owned(), e.size))
                .collect()
        };
        let expect = |list: &[(&str, Option<u64>)]| -> Vec<_> {
            list.iter().map(|(n, s)| ((*n).to_owned(), *s)).collect()
        };
        assert!(listing.has_folders());
        let sort = Sort {
            by: SortBy::Size,
            descending: true,
        };
        listing.filter("b", sort);
        let known = [("a", 10), ("b", 0), ("link", 99), ("file.txt", 99)];
        let known = known.map(|(name, size)| (name.into(), size)).into();
        listing.set_folder_sizes(&known, sort);
        assert_eq!(sizes(&listing), expect(&[("b", Some(0))]));
        // Those the filter had left out are filled in as well.
        listing.filter("", sort);
        let all = [
            ("a", Some(10)),
            ("b", Some(0)),
            ("c", None),
            ("link", None),
            ("file.txt", Some(5)),
        ];
        assert_eq!(sizes(&listing), expect(&all));
    }

    #[test]
    fn follows_the_windows_setting_for_hidden_files() {
        let (hidden, system) = (FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM);
        let normal = Visibility {
            hidden: false,
            system: false,
        };
        assert!(normal.shows(0) && normal.shows(system) && !normal.shows(hidden));
        let show = Visibility {
            hidden: true,
            system: false,
        };
        assert!(show.shows(hidden) && !show.shows(hidden | system));
        assert!(ALL.shows(hidden | system));
    }

    #[test]
    fn formats_sizes() {
        let sizes = [
            0,
            1023,
            1024,
            1536,
            10 * 1024,
            1023 * 1024,
            5 << 30,
            u64::MAX,
        ];
        let texts = sizes.map(format_size);
        assert_eq!(
            texts,
            [
                "0 B", "1023 B", "1.0 KB", "1.5 KB", "10 KB", "1.0 MB", "5.0 GB", "16384 PB"
            ]
        );
    }

    #[test]
    fn finds_the_system_drive() {
        let drives = drives(drive_mask());
        let system = std::env::var("SystemDrive").unwrap();
        let drive = drives
            .iter()
            .find(|d| system.starts_with(d.letter))
            .unwrap();
        assert_eq!(drive.kind, DriveKind::Fixed);
        let details = drive_details(drive.letter).unwrap();
        assert!(details.total > details.free && details.free > 0);
        assert_eq!(drive_mask() & !((1 << 26) - 1), 0);
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0), "");
        // 2026-07-01 12:00 UTC is the same day everywhere people live, bar UTC+12 and up.
        assert!(format_time(134_273_808_000_000_000).contains("26"));
    }

    #[test]
    fn filters_and_brings_everything_back() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-filter-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        for name in ["Rechnung März.pdf", "rechnung april.PDF", "Notiz.txt"] {
            fs::write(folder.join(name), "").unwrap();
        }
        let sort = Sort::default();
        let mut listing = list(&folder, Visibility::from_windows(), sort).unwrap();
        fs::remove_dir_all(&folder).unwrap();
        let mut check = |text, expected: &[&str]| {
            listing.filter(text, sort);
            assert_eq!(names(&listing), expected, "{text}");
            assert_eq!(listing.total(), 3);
        };
        check("pdf RECH", &["rechnung april.PDF", "Rechnung März.pdf"]);
        check("märz", &["Rechnung März.pdf"]);
        check("nichts", &[]);
        check(
            " ",
            &["Notiz.txt", "rechnung april.PDF", "Rechnung März.pdf"],
        );
    }

    #[test]
    fn finds_the_personal_folders() {
        let folders = personal_folders();
        assert!(
            folders
                .iter()
                .any(|(path, name)| *name == "Desktop" && path.is_absolute())
        );
    }
}
