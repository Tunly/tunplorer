//! In-memory name index of one volume.
//!
//! All names sit in one buffer in lower case, separated by NUL, so a search is
//! a single substring scan. One bit per byte tells which letters were capital.
//! Changed entries are appended and the old ones marked dead, which keeps
//! offsets sorted. A file with several hard links has one entry per link.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

/// MFT record number of an NTFS root directory.
pub const ROOT_RECORD: u32 = 5;

const NONE: u32 = u32::MAX;
const DIR: u8 = 1;
const DEAD: u8 = 2;
const HIDDEN: u8 = 4;
/// A folder in which programs keep their files.
const TOOLS: u8 = 8;
/// Takes no room of its own, as the contents fit into the file record.
const IN_RECORD: u8 = 16;
/// Stands for sizes that do not fit and are kept aside.
const LARGE: u32 = u32::MAX;
const MAX_DEPTH: usize = 1024;

/// Lowercases without ever changing a character's UTF-8 length, so folded and
/// original text share offsets. The rare characters that would change are kept.
pub fn fold(text: &str, out: &mut Vec<u8>) {
    if text.is_ascii() {
        out.extend(text.bytes().map(|b| b.to_ascii_lowercase()));
        return;
    }
    let mut buf = [0; 4];
    for c in text.chars() {
        out.extend_from_slice(fold_char(c).encode_utf8(&mut buf).as_bytes());
    }
}

fn fold_char(c: char) -> char {
    only(c.to_lowercase())
        .filter(|l| l.len_utf8() == c.len_utf8())
        .unwrap_or(c)
}

/// The reverse for characters that folding has changed. A few are not restored.
fn unfold_char(c: char) -> char {
    only(c.to_uppercase()).unwrap_or(c)
}

fn only(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next();
    first.filter(|_| chars.next().is_none())
}

pub fn folded(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    fold(text, &mut out);
    out
}

/// Programs put a file of this name into folders they can fill again, see
/// <https://bford.info/cachedir/>.
const CACHE_TAG: &[u8] = b"cachedir.tag";

/// Whether programs rather than people fill a folder, by its folded name.
fn is_for_tools(name: &[u8], in_root: bool) -> bool {
    match name {
        [b'.', ..] | b"appdata" | b"node_modules" | b"target" | b"__pycache__" => true,
        b"windows" | b"program files" | b"program files (x86)" | b"programdata" => in_root,
        _ => false,
    }
}

/// What is known about a file apart from its names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Details {
    /// Last change in seconds since 1970, 0 if unknown.
    pub modified: u32,
    /// 0 for folders.
    pub size: u64,
    pub hidden: bool,
}

/// A set of folders by record number, one bit each.
#[derive(Default)]
pub struct Folders(Vec<u64>);

impl Folders {
    pub fn contains(&self, folder: u32) -> bool {
        let bits = self.0.get(folder as usize / 64);
        bits.is_some_and(|bits| bits & (1 << (folder % 64)) != 0)
    }

    /// The bits themselves, 64 folders at a time.
    pub(crate) fn groups(&self) -> &[u64] {
        &self.0
    }

    pub(crate) fn set(&mut self, folder: u32, contained: bool) {
        let (at, bit) = (folder as usize / 64, 1 << (folder % 64));
        if contained {
            if at >= self.0.len() {
                self.0.resize(at + 1, 0);
            }
            self.0[at] |= bit;
        } else if let Some(bits) = self.0.get_mut(at) {
            *bits &= !bit;
        }
    }
}

pub struct VolumeIndex {
    /// Path of the volume root, for example `C:\`.
    root: String,
    folded: Vec<u8>,
    /// One bit per byte of `folded`: folding has changed the character there.
    capitals: Vec<u8>,
    /// Entry -> name, where `folded` and `capitals` do not lead back to it.
    odd_names: HashMap<u32, Box<str>>,
    offsets: Vec<u32>,
    records: Vec<u32>,
    parents: Vec<u32>,
    flags: Vec<u8>,
    modified: Vec<u32>,
    sizes: Vec<u32>,
    /// File record -> size, for sizes of `LARGE` and more.
    large: HashMap<u32, u64>,
    /// NTFS gives room in units of so many bytes.
    unit: u64,
    /// File record -> room taken, where it does not follow from the size.
    on_disk: HashMap<u32, u64>,
    /// MFT record number -> first entry.
    by_record: Vec<u32>,
    /// Entry -> next entry of the same file, for files with several links.
    next_link: HashMap<u32, u32>,
    /// Folder record -> number that stands for its permissions.
    rights: HashMap<u32, u32>,
    /// Folders with a `CACHE_TAG`.
    caches: HashSet<u32>,
    /// Found out by the first search that needs it.
    for_people: OnceLock<Folders>,
    dead: usize,
    /// Loading is done: grow in small steps instead of doubling.
    loaded: bool,
}

/// Makes room for `extra` more items, growing by a sixteenth when needed.
fn grow<T>(items: &mut Vec<T>, extra: usize) {
    if items.capacity() - items.len() < extra {
        items.reserve_exact(extra.max(items.len() / 16));
    }
}

impl VolumeIndex {
    pub fn new(root: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            folded: Vec::new(),
            capitals: Vec::new(),
            odd_names: HashMap::new(),
            offsets: Vec::new(),
            records: Vec::new(),
            parents: Vec::new(),
            flags: Vec::new(),
            modified: Vec::new(),
            sizes: Vec::new(),
            large: HashMap::new(),
            unit: 4096,
            on_disk: HashMap::new(),
            by_record: Vec::new(),
            next_link: HashMap::new(),
            rights: HashMap::new(),
            caches: HashSet::new(),
            for_people: OnceLock::new(),
            dead: 0,
            loaded: false,
        }
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// Live entries.
    pub fn len(&self) -> usize {
        self.offsets.len() - self.dead
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Slots including dead ones; the range a full scan has to cover.
    pub fn slots(&self) -> usize {
        self.offsets.len()
    }

    pub fn heap_bytes(&self) -> usize {
        self.folded.capacity()
            + self.capitals.capacity()
            + self.flags.capacity()
            + 4 * (self.offsets.capacity()
                + self.records.capacity()
                + self.parents.capacity()
                + self.modified.capacity()
                + self.sizes.capacity()
                + self.by_record.capacity())
            // Two u32 and a control byte per slot.
            + 9 * (self.next_link.capacity() + self.rights.capacity())
            + 17 * (self.large.capacity() + self.on_disk.capacity())
            + self.for_people.get().map_or(0, |f| 8 * f.0.capacity())
            + 25 * self.odd_names.capacity()
            + self.odd_names.values().map(|n| n.len()).sum::<usize>()
    }

    /// Call once loading is done. Later changes then grow the buffers slowly.
    pub fn shrink(&mut self) {
        self.loaded = true;
        self.for_people.take();
        self.capitals.shrink_to_fit();
        self.odd_names.shrink_to_fit();
        self.modified.shrink_to_fit();
        self.sizes.shrink_to_fit();
        self.large.shrink_to_fit();
        self.on_disk.shrink_to_fit();
        self.folded.shrink_to_fit();
        self.offsets.shrink_to_fit();
        self.records.shrink_to_fit();
        self.parents.shrink_to_fit();
        self.flags.shrink_to_fit();
        self.by_record.shrink_to_fit();
        self.next_link.shrink_to_fit();
        self.rights.shrink_to_fit();
    }

    pub fn details(&self, entry: usize) -> Details {
        Details {
            modified: self.modified[entry],
            size: self.size(entry),
            hidden: self.flags[entry] & HIDDEN != 0,
        }
    }

    /// Sets the details of a file under all its names. Ignores unknown files.
    pub fn set_details(&mut self, record: u32, details: Details) {
        let mut next = self.entry_of(record);
        if next.is_none() {
            return;
        }
        let before = self.was_for_people(record);
        let size = u32::try_from(details.size).unwrap_or(LARGE);
        if size == LARGE {
            self.large.insert(record, details.size);
        } else {
            self.large.remove(&record);
        }
        while let Some(entry) = next {
            self.modified[entry] = details.modified;
            self.sizes[entry] = size;
            self.flags[entry] &= !HIDDEN;
            self.flags[entry] |= if details.hidden { HIDDEN } else { 0 };
            next = self.next_link.get(&(entry as u32)).map(|&e| e as usize);
        }
        if self.entry_of(record).is_some_and(|e| self.is_dir(e)) {
            self.folder_changed(record, before);
        }
    }

    pub fn set_unit(&mut self, bytes: u64) {
        self.unit = bytes.max(1);
    }

    /// Windows tells some sizes to the byte.
    pub fn in_units(&self, bytes: u64) -> u64 {
        bytes.next_multiple_of(self.unit)
    }

    /// Room a file takes on the drive.
    pub fn on_disk(&self, entry: usize) -> u64 {
        if self.flags[entry] & IN_RECORD != 0 {
            return 0;
        }
        match self.on_disk.get(&self.records[entry]) {
            Some(&bytes) => bytes,
            None => self.size(entry).next_multiple_of(self.unit),
        }
    }

    /// Call after `set_details`, as only what does not follow from the size is
    /// kept. Ignores unknown files.
    pub fn set_on_disk(&mut self, record: u32, bytes: u64) {
        let Some(first) = self.entry_of(record) else {
            return;
        };
        let in_record = bytes == 0 && self.size(first) > 0;
        if in_record || bytes == self.size(first).next_multiple_of(self.unit) {
            self.on_disk.remove(&record);
        } else {
            self.on_disk.insert(record, bytes);
        }
        let mut next = Some(first);
        while let Some(entry) = next {
            self.flags[entry] &= !IN_RECORD;
            self.flags[entry] |= if in_record { IN_RECORD } else { 0 };
            next = self.next_link.get(&(entry as u32)).map(|&e| e as usize);
        }
    }

    /// Parent folders of all links of a file.
    pub fn parents_of(&self, record: u32) -> impl Iterator<Item = u32> {
        self.links(record).map(|e| self.parents[e])
    }

    /// Files with more than one name.
    pub(crate) fn with_several_links(&self) -> impl Iterator<Item = u32> {
        let firsts = self.next_link.keys().filter(|&&e| {
            let record = self.records[e as usize];
            self.by_record[record as usize] == e
        });
        firsts.map(|&e| self.records[e as usize])
    }

    /// Remembers the permission number of a folder; 0 forgets it.
    pub fn set_rights(&mut self, folder: u32, rights: u32) {
        if rights == 0 {
            self.rights.remove(&folder);
        } else {
            self.rights.insert(folder, rights);
        }
    }

    /// Permission number of the folder an entry lies in, 0 if unknown.
    pub fn folder_rights(&self, entry: usize) -> u32 {
        self.rights_of(self.parents[entry])
    }

    /// Permission number of a folder, 0 if unknown.
    pub fn rights_of(&self, folder: u32) -> u32 {
        self.rights.get(&folder).copied().unwrap_or_default()
    }

    pub fn entry_of(&self, record: u32) -> Option<usize> {
        match self.by_record.get(record as usize) {
            Some(&e) if e != NONE => Some(e as usize),
            _ => None,
        }
    }

    /// Entries of all links of a file.
    fn links(&self, record: u32) -> impl Iterator<Item = usize> {
        let first = self.entry_of(record).map(|e| e as u32);
        std::iter::successors(first, |e| self.next_link.get(e).copied()).map(|e| e as usize)
    }

    pub fn has_several_links(&self, record: u32) -> bool {
        self.links(record).nth(1).is_some()
    }

    /// Adds a file or replaces all its names by this one.
    pub fn upsert(&mut self, record: u32, parent: u32, name: &str, is_dir: bool) {
        self.set_links(record, is_dir, &[(parent, name)]);
    }

    /// Makes `links` (parent and name) the only names of a file. Its details stay.
    pub fn set_links(&mut self, record: u32, is_dir: bool, links: &[(u32, &str)]) {
        let old: Vec<usize> = self.links(record).collect();
        let same = |s: &Self, e: usize, link: &(u32, &str)| {
            s.parents[e] == link.0 && s.name(e) == link.1 && s.is_dir(e) == is_dir
        };
        if old.len() == links.len() && links.iter().all(|l| old.iter().any(|&e| same(self, e, l))) {
            return;
        }
        let details = old.first().map(|&e| (self.details(e), self.on_disk(e)));
        let before = self.was_for_people(record);
        self.remove(record);
        for (parent, name) in links {
            self.add_link(record, *parent, name, is_dir);
        }
        if let Some((details, on_disk)) = details {
            self.set_details(record, details);
            self.set_on_disk(record, on_disk);
        }
        if is_dir {
            self.folder_changed(record, before);
        }
    }

    /// Adds one more name to a file, with the details of the others. Does not
    /// check whether it is known.
    pub fn add_link(&mut self, record: u32, parent: u32, name: &str, is_dir: bool) {
        if record == ROOT_RECORD || name.is_empty() {
            return;
        }
        let slot = record as usize;
        if self.loaded {
            grow(&mut self.capitals, name.len() / 8 + 2);
            grow(&mut self.folded, name.len() + 1);
            grow(&mut self.offsets, 1);
            grow(&mut self.records, 1);
            grow(&mut self.parents, 1);
            grow(&mut self.flags, 1);
            grow(&mut self.modified, 1);
            grow(&mut self.sizes, 1);
            let missing = (slot + 1).saturating_sub(self.by_record.len());
            grow(&mut self.by_record, missing);
        }
        if slot >= self.by_record.len() {
            self.by_record.resize(slot + 1, NONE);
        }
        let entry = self.offsets.len() as u32;
        let first = self.by_record[slot];
        let (mut modified, mut size, mut hidden) = (0, 0, 0);
        if first == NONE {
            self.by_record[slot] = entry;
        } else {
            let other = first as usize;
            (modified, size) = (self.modified[other], self.sizes[other]);
            hidden = self.flags[other] & (HIDDEN | IN_RECORD);
            let after = self.next_link.insert(first, entry);
            if let Some(after) = after {
                self.next_link.insert(entry, after);
            }
        }
        let offset = u32::try_from(self.folded.len()).expect("name buffer exceeds 4 GiB");
        self.offsets.push(offset);
        self.records.push(record);
        self.parents.push(parent);
        self.flags.push(hidden | if is_dir { DIR } else { 0 });
        self.modified.push(modified);
        self.sizes.push(size);
        fold(name, &mut self.folded);
        let name_folded = &self.folded[offset as usize..];
        if is_dir && is_for_tools(name_folded, parent == ROOT_RECORD) {
            self.flags[entry as usize] |= TOOLS;
        }
        if name_folded == CACHE_TAG && self.caches.insert(parent) {
            self.for_people.take();
        }
        self.folded.push(0);
        self.capitals.resize(self.folded.len().div_ceil(8), 0);
        let start = offset as usize;
        for (at, c) in name.char_indices() {
            let folded = fold_char(c);
            if folded != c {
                self.capitals[(start + at) / 8] |= 1 << ((start + at) % 8);
                if !c.is_ascii() && unfold_char(folded) != c {
                    self.odd_names.insert(entry, name.into());
                }
            }
        }
        debug_assert_eq!(self.name(entry as usize), name);
    }

    /// Adds the link if it is unknown, removes it if it is known.
    pub fn toggle_link(&mut self, record: u32, parent: u32, name: &str) {
        let links: Vec<(u32, String)> = self
            .links(record)
            .map(|e| (self.parents[e], self.name(e)))
            .collect();
        let mut fresh: Vec<(u32, &str)> = links.iter().map(|(p, n)| (*p, n.as_str())).collect();
        fresh.retain(|&link| link != (parent, name));
        if fresh.len() == links.len() {
            fresh.push((parent, name));
        }
        self.set_links(record, false, &fresh);
    }

    pub fn remove(&mut self, record: u32) {
        self.rights.remove(&record);
        self.large.remove(&record);
        self.on_disk.remove(&record);
        let links: Vec<usize> = self.links(record).collect();
        for &e in &links {
            self.kill(e);
            self.next_link.remove(&(e as u32));
            self.odd_names.remove(&(e as u32));
        }
        if !links.is_empty() {
            self.by_record[record as usize] = NONE;
        }
    }

    /// Removes everything below a folder, but not the folder itself.
    pub fn remove_below(&mut self, folder: u32) {
        let mut folders = vec![folder];
        while !folders.is_empty() {
            let found: Vec<usize> = (0..self.slots())
                .filter(|&e| self.is_live(e) && folders.contains(&self.parents[e]))
                .collect();
            folders = found
                .iter()
                .filter(|&&e| self.is_dir(e))
                .map(|&e| self.records[e])
                .collect();
            found.iter().for_each(|&e| self.remove(self.records[e]));
        }
    }

    fn kill(&mut self, entry: usize) {
        if self.folded_name(entry) == CACHE_TAG && self.caches.remove(&self.parents[entry]) {
            self.for_people.take();
        }
        self.flags[entry] |= DEAD;
        self.dead += 1;
    }

    /// Rebuilds without dead entries once they make up a quarter of the index.
    pub fn compact_if_needed(&mut self) -> bool {
        if self.dead < 50_000 || self.dead * 4 < self.offsets.len() {
            return false;
        }
        self.compact();
        true
    }

    pub fn compact(&mut self) {
        let mut fresh = Self::new(std::mem::take(&mut self.root));
        fresh.unit = self.unit;
        fresh.folded.reserve(self.folded.len());
        fresh.capitals.reserve(self.capitals.len());
        for e in 0..self.slots() {
            if self.is_live(e) {
                fresh.add_link(
                    self.records[e],
                    self.parents[e],
                    &self.name(e),
                    self.is_dir(e),
                );
                fresh.set_details(self.records[e], self.details(e));
                fresh.set_on_disk(self.records[e], self.on_disk(e));
            }
        }
        fresh.rights = std::mem::take(&mut self.rights);
        fresh.shrink();
        *self = fresh;
    }

    fn span(&self, entry: usize) -> Range<usize> {
        let start = self.offsets[entry] as usize;
        start..self.end_with_nul(entry) - 1
    }

    fn end_with_nul(&self, entry: usize) -> usize {
        self.offsets
            .get(entry + 1)
            .map_or(self.folded.len(), |&o| o as usize)
    }

    pub fn name(&self, entry: usize) -> String {
        if let Some(name) = self.odd_names.get(&(entry as u32)) {
            return name.to_string();
        }
        let start = self.offsets[entry] as usize;
        let is_capital = |at: usize| self.capitals[at / 8] & (1 << (at % 8)) != 0;
        std::str::from_utf8(self.folded_name(entry))
            .expect("names are stored from &str")
            .char_indices()
            .map(|(at, c)| match is_capital(start + at) {
                true => unfold_char(c),
                false => c,
            })
            .collect()
    }

    pub fn folded_name(&self, entry: usize) -> &[u8] {
        &self.folded[self.span(entry)]
    }

    pub fn is_dir(&self, entry: usize) -> bool {
        self.flags[entry] & DIR != 0
    }

    pub fn is_hidden(&self, entry: usize) -> bool {
        self.flags[entry] & HIDDEN != 0
    }

    /// Last change in seconds since 1970, 0 if unknown.
    pub fn size(&self, entry: usize) -> u64 {
        match self.sizes[entry] {
            LARGE => self.large.get(&self.records[entry]).copied().unwrap_or(0),
            size => size.into(),
        }
    }

    pub fn modified(&self, entry: usize) -> u32 {
        self.modified[entry]
    }

    pub fn is_live(&self, entry: usize) -> bool {
        self.flags[entry] & DEAD == 0
    }

    /// Full path, or `None` if a parent is unknown (NTFS-internal files).
    pub fn path(&self, entry: usize) -> Option<String> {
        let mut parts = vec![self.name(entry)];
        let mut parent = self.parents[entry];
        while parent != ROOT_RECORD {
            if parts.len() > MAX_DEPTH {
                return None;
            }
            let e = self.entry_of(parent)?;
            parts.push(self.name(e));
            parent = self.parents[e];
        }
        parts.reverse();
        Some(format!("{}{}", self.root, parts.join("\\")))
    }

    /// Whether `entry` lies anywhere below the folder `ancestor`.
    pub fn is_below(&self, entry: usize, ancestor: u32) -> bool {
        let mut parent = self.parents[entry];
        for _ in 0..MAX_DEPTH {
            if parent == ancestor {
                return true;
            }
            if parent == ROOT_RECORD {
                return false;
            }
            match self.entry_of(parent) {
                Some(e) => parent = self.parents[e],
                None => return false,
            }
        }
        false
    }

    /// Whether a folder is neither hidden nor made by programs. Says nothing
    /// about the folders above it.
    fn is_plain(&self, entry: usize) -> bool {
        self.flags[entry] & (TOOLS | HIDDEN) == 0 && !self.caches.contains(&self.records[entry])
    }

    /// Whether the files in `folder` are for people: neither it nor a folder
    /// above it, up to but without `top`, is hidden or filled by programs.
    pub fn is_for_people(&self, folder: u32, top: u32) -> bool {
        let mut folder = folder;
        for _ in 0..MAX_DEPTH {
            if folder == top || folder == ROOT_RECORD {
                return true;
            }
            match self.entry_of(folder) {
                Some(e) if self.is_plain(e) => folder = self.parents[e],
                // Files without a known folder belong to NTFS itself.
                _ => return false,
            }
        }
        false
    }

    /// The same for all folders of the drive.
    pub fn folders_for_people(&self) -> &Folders {
        self.for_people.get_or_init(|| {
            let mut people = Folders::default();
            let mut known = Folders::default();
            people.set(ROOT_RECORD, true);
            known.set(ROOT_RECORD, true);
            let mut path = Vec::new();
            for e in (0..self.slots()).filter(|&e| self.flags[e] & (DIR | DEAD) == DIR) {
                let mut folder = self.records[e];
                let found = loop {
                    if known.contains(folder) {
                        break people.contains(folder);
                    }
                    path.push(folder);
                    match self.entry_of(folder) {
                        Some(e) if self.is_plain(e) && path.len() < MAX_DEPTH => {
                            folder = self.parents[e];
                        }
                        _ => break false,
                    }
                };
                for folder in path.drain(..) {
                    known.set(folder, true);
                    people.set(folder, found);
                }
            }
            people
        })
    }

    /// This folder and all below it.
    pub fn folders_below(&self, top: u32) -> Folders {
        let mut below = Folders::default();
        let mut known = Folders::default();
        below.set(top, true);
        known.set(top, true);
        known.set(ROOT_RECORD, true);
        let mut path = Vec::new();
        for e in (0..self.slots()).filter(|&e| self.flags[e] & (DIR | DEAD) == DIR) {
            let mut folder = self.records[e];
            let found = loop {
                if known.contains(folder) {
                    break below.contains(folder);
                }
                path.push(folder);
                match self.entry_of(folder) {
                    Some(e) if path.len() < MAX_DEPTH => folder = self.parents[e],
                    _ => break false,
                }
            };
            for folder in path.drain(..) {
                known.set(folder, true);
                below.set(folder, found);
            }
        }
        below
    }

    /// Keeps `folders_for_people` right after a folder was added or changed.
    /// `before` is what it said when the folder was known already.
    fn folder_changed(&mut self, folder: u32, before: Option<bool>) {
        let Some(entry) = self.entry_of(folder) else {
            return;
        };
        let (plain, parent) = (self.is_plain(entry), self.parents[entry]);
        if let Some(people) = self.for_people.get_mut() {
            let now = plain && people.contains(parent);
            people.set(folder, now);
            // The folders below have changed as well.
            if before.is_some_and(|before| before != now) {
                self.for_people.take();
            }
        }
    }

    fn was_for_people(&self, folder: u32) -> Option<bool> {
        self.entry_of(folder)?;
        Some(self.for_people.get()?.contains(folder))
    }

    /// Record number of the folder an entry lies in.
    pub fn parent(&self, entry: usize) -> u32 {
        self.parents[entry]
    }

    pub fn record(&self, entry: usize) -> u32 {
        self.records[entry]
    }

    /// Folders lying directly in a folder.
    pub fn folders_in(&self, folder: u32) -> impl Iterator<Item = usize> {
        let inside = (0..self.slots()).filter(move |&e| self.parents[e] == folder);
        inside.filter(|&e| self.is_live(e) && self.is_dir(e))
    }

    /// Record number of a folder, from its absolute path.
    pub fn resolve_dir(&self, path: &str) -> Option<u32> {
        let path = path.replace('/', "\\");
        let root = self.root.trim_end_matches('\\');
        if !path.get(..root.len())?.eq_ignore_ascii_case(root) {
            return None;
        }
        let rest = &path[root.len()..];
        if !rest.is_empty() && !rest.starts_with('\\') {
            return None;
        }
        let mut current = ROOT_RECORD;
        for part in rest.split('\\').filter(|p| !p.is_empty()) {
            let part = folded(part);
            // Looking for the parent is quicker than looking for the name.
            let found = self
                .folders_in(current)
                .find(|&e| self.folded_name(e) == part);
            current = self.records[found?];
        }
        Some(current)
    }

    /// Calls `f` once for every live entry in `range` whose folded name
    /// contains `needle`. An empty needle matches everything.
    pub fn scan(&self, needle: &[u8], range: Range<usize>, mut f: impl FnMut(usize)) {
        if range.is_empty() {
            return;
        }
        if needle.is_empty() {
            range.filter(|&e| self.is_live(e)).for_each(f);
            return;
        }
        let finder = memchr::memmem::Finder::new(needle);
        let end = self.end_with_nul(range.end - 1);
        let mut entry = range.start;
        let mut pos = self.offsets[entry] as usize;
        while let Some(hit) = finder.find(&self.folded[pos..end]) {
            entry = self.entry_at(pos + hit, entry, range.end);
            if self.is_live(entry) {
                f(entry);
            }
            entry += 1;
            if entry >= range.end {
                break;
            }
            pos = self.offsets[entry] as usize;
        }
    }

    /// Entry containing byte `pos`, searching forward from `from`.
    fn entry_at(&self, pos: usize, from: usize, end: usize) -> usize {
        let mut low = from;
        let mut step = 1;
        while low + step < end && self.offsets[low + step] as usize <= pos {
            low += step;
            step *= 2;
        }
        let high = (low + step).min(end);
        low + self.offsets[low..high].partition_point(|&o| o as usize <= pos) - 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_the_room_files_take() {
        let mut v = VolumeIndex::new("C:\\");
        let details = |size| Details {
            size,
            ..Default::default()
        };
        let of = |v: &VolumeIndex, record| v.entry_of(record).map(|e| v.on_disk(e));
        for (record, size) in [(20, 5000), (21, 300), (22, 1 << 40), (23, 0)] {
            v.upsert(record, ROOT_RECORD, &format!("{record}"), false);
            v.set_details(record, details(size));
        }
        assert_eq!(of(&v, 20), Some(8192), "follows from the size");
        v.set_on_disk(20, 8192);
        v.set_on_disk(21, 0);
        v.set_on_disk(22, 4096);
        v.set_on_disk(23, 65536); // Only a stream with a name.
        assert_eq!(v.on_disk.len(), 2);
        let all = |v: &VolumeIndex| [20, 21, 22, 23].map(|record| of(v, record).unwrap());
        let expected = [8192, 0, 4096, 65536];
        assert_eq!(all(&v), expected);
        // Kept with other names, another folder, and when cleaning up.
        v.add_link(21, ROOT_RECORD, "second", false);
        assert!(v.links(21).all(|e| v.on_disk(e) == 0));
        for record in [21, 22] {
            v.upsert(record, ROOT_RECORD, "renamed", false);
        }
        assert_eq!(all(&v), expected);
        v.compact();
        assert_eq!(all(&v), expected);
        // It has grown, and later its number is used again.
        v.set_details(21, details(5000));
        v.set_on_disk(21, 8192);
        assert_eq!(of(&v, 21), Some(8192));
        v.remove(22);
        v.upsert(22, ROOT_RECORD, "new", false);
        assert_eq!(of(&v, 22), Some(0));
    }

    #[test]
    fn knows_the_folders_below() {
        let mut v = VolumeIndex::new("C:\\");
        for (record, parent) in [
            (32, 31),
            (31, 30),
            (30, ROOT_RECORD),
            (40, ROOT_RECORD),
            (50, 99),
        ] {
            v.upsert(record, parent, "folder", true);
        }
        let below = |top| {
            let below = v.folders_below(top);
            [30, 31, 32, 40, 50].map(|folder| below.contains(folder))
        };
        assert_eq!(below(31), [false, true, true, false, false]);
        assert_eq!(below(ROOT_RECORD), [true, true, true, true, false]);
        assert_eq!(below(50), [false, false, false, false, true]);
    }

    fn sample() -> VolumeIndex {
        let mut v = VolumeIndex::new("C:\\");
        // Children may arrive before their parents.
        v.upsert(12, 11, "Report.PDF", false);
        v.upsert(10, ROOT_RECORD, "Users", true);
        v.upsert(11, 10, "Ägypten Straße", true);
        v.upsert(13, 10, "notes.txt", false);
        v
    }

    fn matches(v: &VolumeIndex, needle: &str) -> Vec<String> {
        let mut out = Vec::new();
        v.scan(&folded(needle), 0..v.slots(), |e| out.push(v.name(e)));
        out
    }

    #[test]
    fn folders_for_people_follow_changes() {
        let mut state = 7u32;
        let mut random = |n: u32| {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (state >> 16) % n
        };
        let mut v = VolumeIndex::new("C:\\");
        let (mut people, mut tools) = (0, 0);
        for _ in 0..3000 {
            // Parents have lower numbers, so there are no circles.
            let folder = 10 + random(60);
            let parent = match random(folder - 9) {
                0 => ROOT_RECORD,
                n => 9 + n,
            };
            match random(9) {
                0 => {
                    let hidden = random(2) == 0;
                    v.set_details(
                        folder,
                        Details {
                            hidden,
                            ..Details::default()
                        },
                    );
                }
                1 => v.upsert(folder, parent, "target", true),
                2 if random(20) == 0 => v.compact(),
                3 if random(2) == 0 => v.upsert(folder + 100, folder, "CACHEDIR.TAG", false),
                3 => v.remove(folder + 100),
                _ if v.entry_of(parent).is_some() || parent == ROOT_RECORD => {
                    v.upsert(folder, parent, "mine", true);
                }
                _ => {}
            }
            for folder in 10..70 {
                if v.entry_of(folder).is_some() {
                    let expected = v.is_for_people(folder, ROOT_RECORD);
                    assert_eq!(v.folders_for_people().contains(folder), expected);
                    *(if expected { &mut people } else { &mut tools }) += 1;
                }
            }
        }
        assert!(people > 1000 && tools > 1000, "{people} {tools}");
    }

    #[test]
    fn builds_paths_regardless_of_order() {
        let v = sample();
        let e = v.entry_of(12).unwrap();
        assert_eq!(v.path(e).unwrap(), "C:\\Users\\Ägypten Straße\\Report.PDF");
    }

    #[test]
    fn unknown_parent_and_cycles_have_no_path() {
        let mut v = VolumeIndex::new("C:\\");
        v.upsert(20, 99, "orphan", false);
        v.upsert(30, 31, "a", true);
        v.upsert(31, 30, "b", true);
        assert_eq!(v.path(v.entry_of(20).unwrap()), None);
        assert_eq!(v.path(v.entry_of(30).unwrap()), None);
        assert!(!v.is_below(v.entry_of(30).unwrap(), 77));
    }

    #[test]
    fn matching_ignores_case_including_umlauts() {
        let v = sample();
        assert_eq!(matches(&v, "report.pdf"), ["Report.PDF"]);
        assert_eq!(matches(&v, "ÄGYPTEN"), ["Ägypten Straße"]);
    }

    #[test]
    fn folding_never_changes_length() {
        for s in ["İstanbul", "ẞ", "Kelvin K", "ÄÖÜ", "日本", "Ⱥ", "🎮"] {
            assert_eq!(folded(s).len(), s.len(), "{s}");
        }
    }

    #[test]
    fn names_come_back_unchanged() {
        let names = [
            "İstanbul",
            "ẞ",
            "Kelvin K",
            "ÄÖÜ äöü ß",
            "日本",
            "Ⱥ",
            "🎮",
            "ΣΑΣ σας",
            "ϴ Θ θ",
            "ǅ Ǆ ǆ",
            "README.md",
            "Ωm Å",
            "ᲀ В в",
            "ſ S s",
            "µ Μ μ",
        ];
        let every: Vec<String> = ('\u{1}'..=char::MAX)
            .collect::<Vec<_>>()
            .chunks(200)
            .map(|c| c.iter().collect())
            .collect();
        let mut v = VolumeIndex::new("C:\\");
        for (record, name) in (100..).zip(names.into_iter().chain(every.iter().map(|n| n.as_str())))
        {
            v.upsert(record, 5, name, false);
            assert_eq!(v.name(v.entry_of(record).unwrap()), name);
        }
        v.compact();
        for (record, name) in (100..).zip(names) {
            assert_eq!(v.name(v.entry_of(record).unwrap()), name);
        }
    }

    #[test]
    fn details_belong_to_the_file_not_to_one_name() {
        let details = |size| Details {
            modified: 1_700_000_000,
            size,
            hidden: true,
        };
        let mut v = sample();
        let all = |v: &VolumeIndex| -> Vec<Details> { v.links(12).map(|e| v.details(e)).collect() };
        assert_eq!(all(&v), [Details::default()]);
        for size in [7, u64::from(LARGE) - 1, u64::from(LARGE), 1 << 40] {
            v.set_details(12, details(size));
            v.add_link(12, 10, "Copy.pdf", false);
            assert_eq!(all(&v), [details(size); 2]);
            v.upsert(12, ROOT_RECORD, "Renamed.pdf", false);
            assert_eq!(all(&v), [details(size)], "kept when renamed");
            v.compact();
            assert_eq!(all(&v), [details(size)]);
        }
        v.remove(12);
        v.set_details(12, details(1 << 40));
        v.upsert(12, 10, "new file", false);
        assert_eq!(
            all(&v),
            [Details::default()],
            "nothing left of the old file"
        );
        assert!(v.is_dir(v.entry_of(10).unwrap()));
    }

    #[test]
    fn matches_do_not_cross_names_and_count_once() {
        let mut v = VolumeIndex::new("C:\\");
        v.upsert(20, 5, "ab", false);
        v.upsert(21, 5, "cd", false);
        v.upsert(22, 5, "aaaa", false);
        assert!(matches(&v, "bc").is_empty());
        assert_eq!(matches(&v, "aa"), ["aaaa"]);
    }

    #[test]
    fn rename_move_and_delete() {
        let mut v = sample();
        v.upsert(11, ROOT_RECORD, "Moved", true);
        assert_eq!(
            v.path(v.entry_of(12).unwrap()).unwrap(),
            "C:\\Moved\\Report.PDF"
        );
        assert!(matches(&v, "ägypten").is_empty());
        v.remove(12);
        v.remove(12);
        assert!(matches(&v, "report").is_empty());
        assert_eq!(v.len(), 3);
        v.compact();
        assert_eq!((v.len(), v.slots()), (3, 3));
        assert_eq!(
            v.path(v.entry_of(13).unwrap()).unwrap(),
            "C:\\Users\\notes.txt"
        );
    }

    #[test]
    fn split_ranges_find_the_same_as_one_scan() {
        let mut v = VolumeIndex::new("C:\\");
        for i in 0..1000u32 {
            v.upsert(100 + i, 5, &format!("file{i}.txt"), false);
        }
        for needle in ["7", "file99", "txt", ""] {
            let mut whole = Vec::new();
            v.scan(needle.as_bytes(), 0..1000, |e| whole.push(e));
            let expected: Vec<_> = (0..1000).filter(|&e| v.name(e).contains(needle)).collect();
            assert_eq!(whole, expected);
            let mut parts = Vec::new();
            for start in (0..1000).step_by(37) {
                v.scan(needle.as_bytes(), start..(start + 37).min(1000), |e| {
                    parts.push(e)
                });
            }
            assert_eq!(parts, expected);
        }
    }

    #[test]
    fn changes_after_loading_do_not_double_the_memory() {
        let mut v = VolumeIndex::new("C:\\");
        for i in 0..200_000u32 {
            v.upsert(100 + i, 5, &format!("file{i}.txt"), false);
        }
        v.shrink();
        let loaded = v.heap_bytes();
        v.upsert(300_000, 5, "new.txt", false);
        assert!(
            v.heap_bytes() < loaded * 5 / 4,
            "{loaded} -> {}",
            v.heap_bytes()
        );
    }

    #[test]
    fn files_with_several_links() {
        let mut v = sample();
        v.add_link(12, 10, "Copy.pdf", false);
        v.add_link(12, 10, "Third.pdf", false);
        assert!(v.has_several_links(12) && !v.has_several_links(13));
        assert_eq!(matches(&v, ".pdf"), ["Report.PDF", "Copy.pdf", "Third.pdf"]);
        let slots = v.slots();
        v.set_links(
            12,
            false,
            &[(10, "Third.pdf"), (11, "Report.PDF"), (10, "Copy.pdf")],
        );
        assert_eq!(
            v.slots(),
            slots,
            "same links in another order change nothing"
        );

        v.toggle_link(12, 11, "Report.PDF");
        assert_eq!(matches(&v, ".pdf").len(), 2);
        v.toggle_link(12, 11, "Report.PDF");
        assert_eq!(matches(&v, ".pdf").len(), 3);
        v.compact();
        assert_eq!((v.len(), v.slots(), v.links(12).count()), (6, 6, 3));
        v.remove(12);
        assert!(matches(&v, ".pdf").is_empty());
        assert_eq!(v.len(), 3);
    }

    #[test]
    fn removes_everything_below_a_folder() {
        let mut v = sample();
        v.remove_below(10);
        assert_eq!(
            (v.len(), matches(&v, "users")),
            (1, vec!["Users".to_owned()])
        );
    }

    #[test]
    fn resolves_folders() {
        let v = sample();
        assert_eq!(v.resolve_dir("c:\\"), Some(ROOT_RECORD));
        assert_eq!(v.resolve_dir("c:/users/ägypten straße/"), Some(11));
        assert_eq!(v.resolve_dir("C:\\Users\\notes.txt"), None);
        assert_eq!(v.resolve_dir("D:\\Users"), None);
        assert!(v.is_below(v.entry_of(12).unwrap(), 10));
        assert!(!v.is_below(v.entry_of(13).unwrap(), 11));
    }
}
