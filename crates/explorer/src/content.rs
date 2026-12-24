//! Finds files that contain a text. Reads them one by one, with the rights of
//! the user and without an index.

use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use grep_matcher::Matcher as _;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::{DirEntry, WalkBuilder, WalkState};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::preview::{FROM_80, ONLY_IN_CLOUD, text_of};

/// More than anyone reads.
pub const LIMIT: usize = 1000;
/// Larger files are hardly ever texts someone wrote.
pub const LARGEST: u64 = 50 << 20;
/// Characters of a line that are shown, and how many of them before the text.
const SHOWN: usize = 200;
const BEFORE: usize = 30;

/// Folders full of files nobody wrote.
const LEFT_OUT: [&str; 5] = [".git", ".venv", "__pycache__", "node_modules", "target"];

/// Opening these would only take time: pictures, music, videos, programs,
/// archives and the like.
const NOT_TEXT: &[&str] = &[
    "7z", "a", "aac", "avi", "avif", "blend", "bmp", "bz2", "cab", "class", "dds", "dll", "doc",
    "docx", "exe", "fbx", "flac", "gif", "glb", "gz", "heic", "ico", "iso", "jar", "jpeg", "jpg",
    "lib", "m4a", "m4v", "mkv", "mov", "mp3", "mp4", "mpg", "msi", "node", "o", "obj", "odt",
    "ogg", "otf", "pak", "pdb", "pdf", "png", "ppt", "pptx", "psd", "pyc", "rar", "rlib", "rmeta",
    "rpf", "sqlite", "sys", "tga", "tif", "tiff", "ttf", "uasset", "umap", "vhdx", "wasm", "wav",
    "webm", "webp", "wma", "wmv", "woff", "woff2", "xls", "xlsx", "xz", "ydr", "yft", "ytd",
    "ytyp", "zip", "zst",
];

/// Where a text was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub line: u64,
    /// The line, or the part of it around the text.
    pub text: String,
}

#[derive(Debug)]
pub struct Found {
    pub path: PathBuf,
    pub size: u64,
    /// Windows file time.
    pub modified: u64,
    pub hidden: bool,
    pub place: Place,
}

/// Files that were not searched, and why.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Skipped {
    pub folders: usize,
    pub not_text: usize,
    pub too_large: usize,
    pub in_cloud: usize,
    pub unreadable: usize,
}

/// A search that runs, or has ended. Shared with the threads doing it.
#[derive(Default)]
pub struct Run {
    /// Not picked up yet.
    found: Mutex<Vec<Found>>,
    count: AtomicUsize,
    searched: AtomicUsize,
    folders: AtomicUsize,
    not_text: AtomicUsize,
    too_large: AtomicUsize,
    in_cloud: AtomicUsize,
    unreadable: AtomicUsize,
    stop: AtomicBool,
    more: AtomicBool,
    done: AtomicBool,
    gentle: AtomicBool,
}

impl Run {
    /// Lets other programs go first at the drive as well, which takes about
    /// twice as long.
    pub fn set_gentle(&self, gentle: bool) {
        self.gentle.store(gentle, Relaxed);
    }

    #[cfg(test)]
    pub fn is_gentle(&self) -> bool {
        self.gentle.load(Relaxed)
    }

    /// Ends the search soon, even within a file.
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }

    pub fn was_stopped(&self) -> bool {
        self.stop.load(Relaxed)
    }

    /// Asked before `take`, this misses nothing.
    pub fn is_done(&self) -> bool {
        self.done.load(std::sync::atomic::Ordering::Acquire)
    }

    fn waiting(&self) -> MutexGuard<'_, Vec<Found>> {
        self.found.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What was found since the last time.
    pub fn take(&self) -> Vec<Found> {
        std::mem::take(&mut *self.waiting())
    }

    pub fn searched(&self) -> usize {
        self.searched.load(Relaxed)
    }

    /// Whether it ended because there were too many hits.
    pub fn has_more(&self) -> bool {
        self.more.load(Relaxed)
    }

    pub fn skipped(&self) -> Skipped {
        Skipped {
            folders: self.folders.load(Relaxed),
            not_text: self.not_text.load(Relaxed),
            too_large: self.too_large.load(Relaxed),
            in_cloud: self.in_cloud.load(Relaxed),
            unreadable: self.unreadable.load(Relaxed),
        }
    }

    /// Searches a folder with everything in it. Blocks until the end.
    pub fn search(self: &std::sync::Arc<Self>, folder: &Path, text: &str) -> Result<(), String> {
        let result = self.search_with(folder, text, threads(folder));
        self.done.store(true, std::sync::atomic::Ordering::Release);
        result
    }

    fn search_with(
        self: &std::sync::Arc<Self>,
        folder: &Path,
        text: &str,
        threads: usize,
    ) -> Result<(), String> {
        if !folder.is_dir() {
            return Err(tr!(
                "This folder no longer exists.",
                "Dieser Ordner ist nicht mehr vorhanden."
            )
            .into());
        }
        let wanted = Wanted::new(text).map_err(|e| {
            trf!(
                "This cannot be searched for: {e}",
                "Danach lässt sich nicht suchen: {e}"
            )
        })?;
        let run = self.clone();
        let mut walk = WalkBuilder::new(folder);
        walk.standard_filters(false)
            .follow_links(false)
            .threads(threads)
            .filter_entry(move |entry| {
                let left_out = entry.depth() > 0
                    && entry.file_type().is_some_and(|kind| kind.is_dir())
                    && LEFT_OUT.iter().any(|name| entry.file_name() == *name);
                if left_out {
                    run.folders.fetch_add(1, Relaxed);
                }
                !left_out
            });
        walk.build_parallel().run(|| {
            let mut searcher = SearcherBuilder::new()
                .binary_detection(BinaryDetection::quit(0))
                .build();
            let wanted = &wanted;
            let mut priority = None;
            Box::new(move |entry| {
                let gentle = self.gentle.load(Relaxed);
                if priority.replace(gentle) != Some(gentle) {
                    set_priority(gentle);
                }
                if self.stop.load(Relaxed) {
                    return WalkState::Quit;
                }
                match entry {
                    Ok(entry) => self.visit(&entry, wanted, &mut searcher),
                    Err(_) => {
                        self.unreadable.fetch_add(1, Relaxed);
                    }
                }
                WalkState::Continue
            })
        });
        Ok(())
    }

    fn visit(&self, entry: &DirEntry, wanted: &Wanted, searcher: &mut Searcher) {
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            return;
        }
        let skip = |why: &AtomicUsize| {
            why.fetch_add(1, Relaxed);
        };
        let path = entry.path();
        let ending = path.extension().unwrap_or_default().to_ascii_lowercase();
        if NOT_TEXT.iter().any(|not_text| ending == *not_text) {
            return skip(&self.not_text);
        }
        // Comes with the listing of the folder and does not open the file.
        let Ok(about) = entry.metadata() else {
            return skip(&self.unreadable);
        };
        let attributes = about.file_attributes();
        if attributes & ONLY_IN_CLOUD != 0 {
            return skip(&self.in_cloud);
        }
        if about.len() > LARGEST {
            return skip(&self.too_large);
        }
        let mut first = First {
            wanted,
            place: None,
            is_binary: false,
        };
        let read = File::open(path).and_then(|file| {
            let file = Stoppable {
                file,
                stop: &self.stop,
            };
            searcher.search_reader(&wanted.matcher, file, &mut first)
        });
        match (read, first.place) {
            _ if self.stop.load(Relaxed) => {}
            (Err(_), None) => skip(&self.unreadable),
            (Ok(()), None) if first.is_binary => skip(&self.not_text),
            (_, place) => {
                self.searched.fetch_add(1, Relaxed);
                let Some(place) = place else { return };
                if self.count.fetch_add(1, Relaxed) >= LIMIT {
                    self.more.store(true, Relaxed);
                    return self.stop();
                }
                self.waiting().push(Found {
                    path: path.to_owned(),
                    size: about.len(),
                    modified: about.last_write_time(),
                    hidden: attributes & FILE_ATTRIBUTE_HIDDEN != 0,
                    place,
                });
            }
        }
    }
}

/// Of this thread, which ends with the search.
fn set_priority(gentle: bool) {
    let priorities: &[i32] = if gentle {
        &[THREAD_MODE_BACKGROUND_BEGIN]
    } else {
        &[THREAD_MODE_BACKGROUND_END, THREAD_PRIORITY_BELOW_NORMAL]
    };
    for &priority in priorities {
        // SAFETY: only changes the current thread. Fails without harm if there
        // is nothing to end.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
    }
}

/// How many files are read at the same time.
fn threads(folder: &Path) -> usize {
    let letter = folder.components().next().and_then(|start| match start {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(char::from(letter)),
            _ => None,
        },
        _ => None,
    });
    if letter.is_some_and(search_core::ntfs::is_hard_disk) {
        return ON_HARD_DISKS;
    }
    // Leaves some for everything else.
    let cores = std::thread::available_parallelism().map_or(4, usize::from);
    cores.saturating_sub(2).clamp(1, 8)
}

/// Four times as fast as one. More hardly help.
const ON_HARD_DISKS: usize = 4;

/// Fails once the search has been stopped.
struct Stoppable<'a> {
    file: File,
    stop: &'a AtomicBool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Relaxed) {
            // "Interrupted" would be tried again.
            return Err(io::ErrorKind::Other.into());
        }
        self.file.read(buffer)
    }
}

/// The text that is looked for, in upper and lower case.
pub struct Wanted {
    /// Also finds the text in older files, which store "ö" as one byte.
    matcher: RegexMatcher,
    /// Only in UTF-8. Missing if there is no difference.
    unicode: Option<RegexMatcher>,
}

impl Wanted {
    pub fn new(text: &str) -> Result<Self, grep_regex::Error> {
        let build = |pattern: &str| {
            RegexMatcherBuilder::new()
                .case_insensitive(true)
                .line_terminator(Some(b'\n'))
                .build(pattern)
        };
        let unicode = escape(text);
        Ok(match in_1252(text) {
            Some(older) => Self {
                matcher: build(&format!("{unicode}|{older}"))?,
                unicode: Some(build(&unicode)?),
            },
            None => Self {
                matcher: build(&unicode)?,
                unicode: None,
            },
        })
    }

    /// All places in a line.
    pub fn find_all(&self, line: &str) -> Vec<Range<usize>> {
        let matcher = self.unicode.as_ref().unwrap_or(&self.matcher);
        let mut places = Vec::new();
        // Never fails with this kind of matcher.
        let _ = matcher.find_iter(line.as_bytes(), |found| {
            places.push(found.start()..found.end());
            true
        });
        places
    }

    /// Where the text is in a line.
    fn find(&self, line: &[u8]) -> Option<Range<usize>> {
        // Bytes that mean "ö" in older files are parts of other characters in
        // UTF-8.
        let matcher = match &self.unicode {
            Some(unicode) if std::str::from_utf8(line).is_ok() => unicode,
            _ => &self.matcher,
        };
        let found = matcher.find(line).ok()??;
        Some(found.start()..found.end())
    }
}

/// A pattern that means exactly this text.
fn escape(text: &str) -> String {
    let mut pattern = String::new();
    for char in text.chars() {
        if char.is_ascii_punctuation() {
            pattern.push('\\');
        }
        pattern.push(char);
    }
    pattern
}

/// A pattern for the text in the encoding of older German files. `None` if it
/// looks the same there, or cannot occur.
fn in_1252(text: &str) -> Option<String> {
    if text.is_ascii() {
        return None;
    }
    let byte = |char: char| match u32::from(char) {
        code @ 0xA0..=0xFF => Some(code as u8),
        _ => {
            let position = FROM_80.chars().position(|other| other == char)?;
            Some(0x80 + position as u8)
        }
    };
    let mut pattern = String::from("(?-u:");
    for char in text.chars() {
        if char.is_ascii() {
            pattern += &escape(char.encode_utf8(&mut [0; 4]));
            continue;
        }
        let mut same = vec![byte(char)?];
        // "ß" becomes two letters, which are left to the other pattern.
        same.extend(single(char.to_lowercase()).and_then(byte));
        same.extend(single(char.to_uppercase()).and_then(byte));
        pattern.push('[');
        for byte in same {
            pattern += &format!("\\x{byte:02X}");
        }
        pattern.push(']');
    }
    pattern.push(')');
    Some(pattern)
}

fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next();
    first.filter(|_| chars.next().is_none())
}

/// Keeps the first place in a file and ends the search there.
struct First<'a> {
    wanted: &'a Wanted,
    place: Option<Place>,
    is_binary: bool,
}

impl Sink for First<'_> {
    type Error = io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> io::Result<bool> {
        let line = found.bytes();
        let Some(at) = self.wanted.find(line) else {
            return Ok(true);
        };
        self.place = Some(Place {
            line: found.line_number().unwrap_or(0),
            text: part(line, at),
        });
        Ok(false)
    }

    fn binary_data(&mut self, _: &Searcher, _: u64) -> io::Result<bool> {
        self.is_binary = true;
        Ok(false)
    }
}

/// The part of a line around the text, on one line and without indentation.
fn part(line: &[u8], at: Range<usize>) -> String {
    // Decoding all of it would take long for files without line breaks.
    const ROOM: usize = SHOWN * 4;
    let is_middle = |&byte: &u8| byte & 0xC0 == 0x80;
    let unicode = std::str::from_utf8(line).is_ok();
    let mut start = at.start.saturating_sub(ROOM);
    let mut end = line.len().min(at.start + ROOM);
    while unicode && start > 0 && is_middle(&line[start]) {
        start -= 1;
    }
    while unicode && end < line.len() && is_middle(&line[end]) {
        end += 1;
    }
    let clean = |bytes: &[u8]| {
        let text = text_of(bytes);
        text.replace(|char: char| char.is_control(), " ")
    };
    let (before, rest) = (clean(&line[start..at.start]), clean(&line[at.start..end]));
    let before = if start == 0 {
        before.trim_start()
    } else {
        &before
    };
    let count = before.chars().count();
    let cut = start > 0 || count > BEFORE;
    let before: String = before.chars().skip(count.saturating_sub(BEFORE)).collect();
    let rest: String = rest.trim_end().chars().take(SHOWN - BEFORE).collect();
    let dots = if cut { "…" } else { "" };
    format!("{dots}{before}{rest}")
}

#[cfg(test)]
mod tests {
    use super::{LIMIT, Run, Skipped, in_1252};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn folder(name: &str) -> PathBuf {
        let folder = crate::change::temp_dir()
            .join(format!("explorer-content-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Paths below the folder with line and text, ordered.
    fn find(folder: &Path, text: &str) -> (Vec<String>, Arc<Run>) {
        let run = Arc::new(Run::default());
        run.search(folder, text).unwrap();
        assert!(run.is_done());
        let found = run.take().into_iter().map(|found| {
            let path = found.path.strip_prefix(folder).unwrap().display();
            format!("{path}:{}:{}", found.place.line, found.place.text)
        });
        let mut found: Vec<_> = found.collect();
        found.sort();
        (found, run)
    }

    #[test]
    fn finds_texts_in_all_encodings() {
        let folder = folder("codes");
        let write = |name: &str, bytes: &[u8]| fs::write(folder.join(name), bytes).unwrap();
        write(
            "a.txt",
            "GRÖSSE\r\n\tDie GRÖßE und größe\r\ngröße\r\n".as_bytes(),
        );
        write("b.txt", b"x\ny\nGr\xF6\xDFe");
        write("c.txt", b"GR\xD6\xDFE");
        let wide = |bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            let text = "\u{FEFF}Größe\n";
            text.encode_utf16().flat_map(bytes).collect()
        };
        write("d.txt", &wide(u16::to_le_bytes));
        write("e.txt", &wide(u16::to_be_bytes));
        write("f.txt", b"\xEF\xBB\xBFgr\xC3\xB6\xC3\x9Fe");
        write("g.txt", b"groesse");
        let expected = [
            "a.txt:2:Die GRÖßE und größe",
            "b.txt:3:Größe",
            "c.txt:1:GRÖßE",
            "d.txt:1:Größe",
            "e.txt:1:Größe",
            "f.txt:1:größe",
        ];
        assert_eq!(find(&folder, "größe").0, expected);
        // One byte in older files, but the end of "À" here.
        write("h.txt", "À5".as_bytes());
        write("i.txt", b"\x805");
        assert_eq!(find(&folder, "€5").0, ["i.txt:1:€5"]);
        assert_eq!(in_1252("日本"), None);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn takes_the_text_literally() {
        let folder = folder("exact");
        fs::write(folder.join("a.txt"), "f(x)*2 [a]\n").unwrap();
        fs::write(folder.join("b.txt"), "fx2 a\n").unwrap();
        let run = Arc::new(Run::default());
        run.set_gentle(true);
        run.search(&folder, "*2").unwrap();
        assert_eq!(run.take().len(), 1);
        for text in ["F(X)*2 [a]", "*2 ", "[a]"] {
            assert_eq!(find(&folder, text).0, ["a.txt:1:f(x)*2 [a]"], "{text}");
        }
        assert!(find(&folder, "(x)  *").0.is_empty());
        // Only a part of long lines.
        let long = format!("{}Ziel{}", "ä".repeat(5000), "ö".repeat(5000));
        fs::write(folder.join("c.txt"), long).unwrap();
        let expected = format!("c.txt:1:…{}Ziel{}", "ä".repeat(30), "ö".repeat(166));
        assert_eq!(find(&folder, "ziel").0, [expected]);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn leaves_out_what_is_no_text() {
        let folder = folder("out");
        for name in ["node_modules/deep", "sub/.git", "sub/more"] {
            fs::create_dir_all(folder.join(name)).unwrap();
        }
        let files = [
            "node_modules/deep/a.txt",
            "sub/.git/a.txt",
            "sub/more/a.txt",
            "picture.JPG",
            ".hidden",
        ];
        for name in files {
            fs::write(folder.join(name), "needle").unwrap();
        }
        fs::write(folder.join("data"), b"\0\x01 needle").unwrap();
        let large = fs::File::create(folder.join("large.log")).unwrap();
        large.set_len(super::LARGEST + 1).unwrap();
        drop(large);
        let (found, run) = find(&folder, "needle");
        assert_eq!(found, [".hidden:1:needle", "sub\\more\\a.txt:1:needle"]);
        let expected = Skipped {
            folders: 2,
            not_text: 2,
            too_large: 1,
            in_cloud: 0,
            unreadable: 0,
        };
        assert_eq!((run.searched(), run.skipped()), (2, expected));
        // Someone who is there wants to search there.
        let inside = find(&folder.join("node_modules"), "needle").0;
        assert_eq!(inside, ["deep\\a.txt:1:needle"]);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn never_opens_files_in_the_cloud() {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, SetFileAttributesW};
        let folder = folder("cloud");
        let file = folder.join("a.txt");
        fs::write(&file, "needle").unwrap();
        let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: NUL-terminated string.
        assert_ne!(
            unsafe { SetFileAttributesW(path.as_ptr(), FILE_ATTRIBUTE_OFFLINE) },
            0
        );
        let (found, run) = find(&folder, "needle");
        assert!(found.is_empty());
        assert_eq!((run.searched(), run.skipped().in_cloud), (0, 1));
        fs::remove_dir_all(&folder).unwrap();
    }

    /// Searches a real folder. `EXPLORER_THREADS`, `EXPLORER_GENTLE` and
    /// `EXPLORER_STOP`, in milliseconds, are optional.
    #[test]
    #[ignore = "run alone: EXPLORER_FOLDER=.. EXPLORER_TEXT=.. cargo test -p explorer real_content -- --ignored --nocapture"]
    fn real_content() {
        let number = |name| std::env::var(name).ok()?.parse::<u64>().ok();
        let folder = PathBuf::from(std::env::var("EXPLORER_FOLDER").unwrap());
        let text = std::env::var("EXPLORER_TEXT").unwrap();
        let threads = number("EXPLORER_THREADS").map(|n| n as usize);
        let threads = threads.unwrap_or_else(|| super::threads(&folder));
        let run = Arc::new(Run::default());
        run.set_gentle(number("EXPLORER_GENTLE").is_some());
        let start = std::time::Instant::now();
        let mut stopped = None;
        std::thread::scope(|scope| {
            let work = scope.spawn(|| run.search_with(&folder, &text, threads));
            let mut first = true;
            while !work.is_finished() {
                std::thread::sleep(std::time::Duration::from_millis(1));
                if first && !run.waiting().is_empty() {
                    println!("first hit after {:?}", start.elapsed());
                    first = false;
                }
                let limit = number("EXPLORER_STOP").map(u128::from);
                if stopped.is_none() && limit.is_some_and(|l| start.elapsed().as_millis() > l) {
                    run.stop();
                    stopped = Some(std::time::Instant::now());
                }
            }
        });
        if let Some(stopped) = stopped {
            println!("stopped within {:?}", stopped.elapsed());
        }
        let (hits, searched) = (run.take().len(), run.searched());
        let skipped = run.skipped();
        println!(
            "{threads} threads: {hits} hits, {searched} files in {:?}, {skipped:?}",
            start.elapsed()
        );
    }

    #[test]
    fn ends_early() {
        let folder = folder("end");
        for number in 0..LIMIT + 50 {
            fs::write(folder.join(number.to_string()), "needle").unwrap();
        }
        let (found, run) = find(&folder, "needle");
        assert!(found.len() == LIMIT && run.has_more());

        let run = Arc::new(Run::default());
        run.stop();
        run.search(&folder, "needle").unwrap();
        assert!(run.is_done() && run.take().is_empty() && !run.has_more());
        let gone = run.search(&folder.join("gone"), "needle");
        assert!(gone.is_err() && run.is_done());
        fs::remove_dir_all(&folder).unwrap();
    }
}
