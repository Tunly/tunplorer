//! Loads all volumes and keeps them current.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::index::{Details, VolumeIndex};
use crate::map::{self, Map};
use crate::mft::{self, FileRecord};
use crate::ntfs::{self, Position, Volume, Watch};
use crate::query::{self, Hit, Query, Results};
use crate::sizes::FolderSizes;
use crate::usn::{
    REASON_CLOSE, REASON_FILE_CREATE, REASON_FILE_DELETE, REASON_HARD_LINK_CHANGE,
    REASON_RENAME_NEW_NAME, REASON_SECURITY_CHANGE, Record,
};

const POLL: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_secs(5);
const REOPEN: Duration = Duration::from_secs(1);
/// Drives without a journal are read again after this long without changes,
const QUIET: Duration = Duration::from_millis(500);
/// or after this long if the changes do not stop.
const LONGEST_UNREST: Duration = Duration::from_secs(2);

/// Records per unit of work: about 4 MB of MFT, so that parallel readers stay
/// close together, which matters on hard disks.
const CHUNK: u64 = 4096;
/// Records below this are NTFS-internal files such as `$MFT`. The next twelve are
/// kept free, but Windows has been seen to put ordinary files there.
const FIRST_USER_RECORD: u32 = 12;
/// Folder `$Extend`, which holds more internal files.
const EXTEND_RECORD: u32 = 11;

fn apply(index: &RwLock<VolumeIndex>, volume: &mut Volume, change: &Record) {
    if change.reason & REASON_FILE_DELETE != 0 {
        index.write().unwrap().remove(change.record);
        return;
    }
    if change.is_dir {
        let mut index = index.write().unwrap();
        index.upsert(change.record, change.parent, &change.name, true);
        return;
    }
    // Only the permissions of folders matter.
    if change.reason & CHANGES_NAMES == 0 {
        return;
    }
    let linked = change.reason & REASON_HARD_LINK_CHANGE != 0;
    // The journal names only one link and not whether it was added or removed,
    // so ask for the current state. Never while holding the write lock.
    if linked || index.read().unwrap().has_several_links(change.record) {
        match volume.links(change.reference) {
            Ok(Some(links)) if !links.is_empty() => {
                let links: Vec<_> = links.iter().map(|(p, n)| (*p, n.as_str())).collect();
                index
                    .write()
                    .unwrap()
                    .set_links(change.record, change.is_dir, &links);
            }
            // Gone: its deletion follows in the journal.
            Ok(_) => {}
            // No access. The first report of a change toggles the link; the
            // closing one repeats it.
            Err(_) if linked && change.reason & REASON_CLOSE == 0 => {
                index
                    .write()
                    .unwrap()
                    .toggle_link(change.record, change.parent, &change.name);
            }
            Err(_) => {}
        }
        return;
    }
    let mut index = index.write().unwrap();
    index.upsert(change.record, change.parent, &change.name, change.is_dir);
}

#[derive(Default)]
struct Batch {
    text: String,
    /// Record, parent, end of the name in `text`.
    names: Vec<(u32, u32, usize)>,
    folders: Vec<bool>,
    details: Vec<(u32, Details)>,
    /// Room taken by files that need only one record,
    on_disk: Vec<(u32, u64)>,
    /// and by parts of others, under the number of the base record.
    on_disk_parts: Vec<(u32, u64)>,
    /// Permission numbers of folders.
    rights: Vec<(u32, u32)>,
    /// Names found in continuation records, under the number of the base record.
    continued: Vec<(u32, u32, String)>,
    /// Sizes found in continuation records, under the number of the base record.
    continued_sizes: Vec<(u32, u64)>,
    /// Files whose own record has no name, and whether they are folders.
    nameless: Vec<(u32, bool, Details)>,
}

impl Batch {
    fn add(&mut self, record: u32, data: &[u8]) {
        let before = self.names.len();
        let parsed = mft::parse(data, |parent, name| {
            self.text.extend(mft::decode_name(name));
            self.names.push((record, parent, self.text.len()));
        });
        match parsed {
            Some(FileRecord {
                base: None,
                is_dir,
                rights,
                modified,
                hidden,
                size,
                on_disk,
                in_parts,
            }) => {
                let details = Details {
                    modified,
                    size: size.unwrap_or(0),
                    hidden,
                };
                if is_dir {
                    self.rights.push((record, rights));
                }
                match (is_dir, in_parts) {
                    (true, _) => {}
                    (_, true) => self.on_disk_parts.push((record, on_disk)),
                    _ => self.on_disk.push((record, on_disk)),
                }
                self.folders.resize(self.names.len(), is_dir);
                if self.names.len() == before {
                    self.nameless.push((record, is_dir, details));
                } else {
                    self.details.push((record, details));
                }
            }
            Some(FileRecord {
                base: Some(base),
                size,
                on_disk,
                ..
            }) => {
                self.on_disk_parts.push((base, on_disk));
                self.continued_sizes.extend(size.map(|size| (base, size)));
                let mut start = before.checked_sub(1).map_or(0, |last| self.names[last].2);
                let text_before = start;
                for (_, parent, end) in self.names.drain(before..) {
                    self.continued
                        .push((base, parent, self.text[start..end].to_owned()));
                    start = end;
                }
                self.text.truncate(text_before);
            }
            None => {}
        }
    }
}

/// Batches that may wait to be added to the index.
const QUEUE: usize = 16;

/// Reads all MFT records with several threads.
fn read_names(letter: char, volume: &mut Volume, index: &mut VolumeIndex) -> io::Result<()> {
    let count = volume.record_count()?;
    index.set_unit(volume.unit()?);
    let next = AtomicU64::new(0);
    // Hard disks are fastest with one reader going forward: its readings end up
    // in the file cache, where the other threads find them.
    let one_reader = Mutex::new(());
    let is_hard_disk = ntfs::is_hard_disk(letter);
    // Solid state drives want many requests at once, and reading ahead slows
    // them down. The threads mostly wait for the drive.
    let threads = if is_hard_disk { 8 } else { 32 };
    let (mut continued, mut sizes, mut nameless) = (Vec::new(), Vec::new(), HashMap::new());
    let mut on_disk_parts: HashMap<u32, u64> = HashMap::new();
    thread::scope(|scope| {
        // Bounded, so that fast readers do not pile up memory.
        let (sender, batches) = mpsc::sync_channel::<io::Result<Batch>>(QUEUE);
        for _ in 0..threads {
            let (sender, next, one_reader) = (sender.clone(), &next, &one_reader);
            scope.spawn(move || {
                let mut volume = match Volume::open(letter) {
                    Ok(volume) => volume,
                    Err(e) => return drop(sender.send(Err(e))),
                };
                loop {
                    let turn = is_hard_disk.then(|| one_reader.lock().unwrap());
                    let start = next.fetch_add(CHUNK, Ordering::Relaxed);
                    if start >= count {
                        return;
                    }
                    let end = (start + CHUNK).min(count);
                    if turn.is_some() {
                        volume.read_ahead(start..end);
                    }
                    drop(turn);
                    let mut batch = Batch::default();
                    let read = volume.file_records(start..end, |r, d| batch.add(r, d));
                    let failed = read.is_err();
                    if sender.send(read.map(|()| batch)).is_err() || failed {
                        return;
                    }
                }
            });
        }
        drop(sender);
        for batch in batches {
            let batch = batch?;
            let mut start = 0;
            for (&(record, parent, end), &is_dir) in batch.names.iter().zip(&batch.folders) {
                if record >= FIRST_USER_RECORD {
                    index.add_link(record, parent, &batch.text[start..end], is_dir);
                }
                start = end;
            }
            for (record, details) in batch.details {
                index.set_details(record, details);
            }
            for (record, bytes) in batch.on_disk {
                index.set_on_disk(record, bytes);
            }
            for (record, bytes) in batch.on_disk_parts {
                *on_disk_parts.entry(record).or_default() += bytes;
            }
            for (folder, rights) in batch.rights {
                index.set_rights(folder, rights);
            }
            continued.extend(batch.continued);
            sizes.extend(batch.continued_sizes);
            nameless.extend(batch.nameless.into_iter().map(|(r, d, i)| (r, (d, i))));
        }
        io::Result::Ok(())
    })?;
    for (record, parent, name) in continued {
        if record >= FIRST_USER_RECORD {
            let base = nameless.get(&record).copied();
            index.add_link(
                record,
                parent,
                &name,
                base.is_some_and(|(is_dir, _)| is_dir),
            );
            if let Some((_, details)) = base {
                index.set_details(record, details);
            }
        }
    }
    for (record, size) in sizes {
        if let Some(entry) = index.entry_of(record) {
            let details = index.details(entry);
            index.set_details(record, Details { size, ..details });
        }
    }
    for (record, bytes) in on_disk_parts {
        if index.entry_of(record).is_some_and(|e| !index.is_dir(e)) {
            index.set_on_disk(record, bytes);
        }
    }
    index.remove_below(EXTEND_RECORD);
    Ok(())
}

/// Reasons that come with another name, folder or existence of a file.
const CHANGES_NAMES: u32 =
    REASON_FILE_CREATE | REASON_FILE_DELETE | REASON_RENAME_NEW_NAME | REASON_HARD_LINK_CHANGE;

/// Files whose details have to be read again, with their full references where
/// known. Reading them together saves work when a file changes repeatedly.
type Stale = HashMap<u32, Option<u64>>;

/// Call before the change is applied, while the old folder is still known.
fn note_stale(index: &VolumeIndex, change: &Record, stale: &mut Stale) {
    let names = change.reason & CHANGES_NAMES != 0;
    let rights = change.is_dir && change.reason & REASON_SECURITY_CHANGE != 0;
    // Contents may be written in many steps; the last report is enough.
    if names || rights || change.reason & REASON_CLOSE != 0 {
        stale.insert(change.record, Some(change.reference));
    }
    // The journal does not mention that the date of the folder changes too.
    if names {
        for folder in index.parents_of(change.record).chain([change.parent]) {
            stale.entry(folder).or_insert(None);
        }
    }
}

fn refresh(index: &RwLock<VolumeIndex>, volume: &mut Volume, stale: Stale) {
    let known: Vec<_> = {
        let index = index.read().unwrap();
        let known = |&(record, _): &(u32, _)| index.entry_of(record).is_some();
        stale.into_iter().filter(known).collect()
    };
    let fresh: Vec<_> = known
        .into_iter()
        .map(|(number, reference)| {
            let mut record = volume.record(number).filter(|r| r.base.is_none());
            if let Some(record) = &mut record
                && !record.is_dir
                && record.size.is_none()
            {
                record.size = reference.and_then(|r| volume.size(r));
            }
            // The other records are not read here, so Windows has to add up.
            let on_disk = record.as_ref().and_then(|record| match record.in_parts {
                true => reference.and_then(|r| volume.on_disk(r)),
                false => Some(record.on_disk),
            });
            (number, record, on_disk)
        })
        .collect();
    let mut index = index.write().unwrap();
    for (number, record, on_disk) in fresh {
        let Some(entry) = index.entry_of(number) else {
            continue;
        };
        let Some(record) = record else {
            // Old permissions could show what is meant to be hidden by now.
            index.set_rights(number, 0);
            continue;
        };
        let details = Details {
            modified: record.modified,
            size: record.size.unwrap_or(index.details(entry).size),
            hidden: record.hidden,
        };
        let before = index.on_disk(entry);
        index.set_details(number, details);
        if record.is_dir {
            index.set_rights(number, record.rights);
        } else {
            let on_disk = on_disk.map(|bytes| index.in_units(bytes));
            index.set_on_disk(number, on_disk.unwrap_or(before));
        }
    }
}

/// Changes until the end of the journal.
fn catch_up(
    volume: &mut Volume,
    position: &mut Position,
    index: &RwLock<VolumeIndex>,
) -> io::Result<()> {
    loop {
        let mut changes = Vec::new();
        let more = volume.changes(position, |r| changes.push(r))?;
        if !changes.is_empty() {
            let mut stale = HashMap::new();
            for change in &changes {
                note_stale(&index.read().unwrap(), change, &mut stale);
                apply(index, volume, change);
            }
            refresh(index, volume, stale);
            index.write().unwrap().compact_if_needed();
        }
        if !more {
            return Ok(());
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Being read for the first time; not searchable yet.
    Reading,
    /// Searchable, changes are followed.
    Ready,
    /// Not searchable. Tried again every few seconds.
    Failed(String),
}

pub struct Drive {
    pub letter: char,
    pub index: RwLock<VolumeIndex>,
    state: Mutex<State>,
    /// How long the last reading took, in milliseconds.
    read_ms: AtomicU64,
    sizes: Mutex<Option<(Instant, FolderSizes)>>,
}

/// So long sizes are not added up again. Enough for two panes that ask at the
/// same time, and short enough to see what deleting something has freed.
const SIZES_LAST: Duration = Duration::from_secs(2);

/// A folder with the size of everything in it.
#[derive(Clone, Debug, PartialEq)]
pub struct SizedFolder {
    pub name: String,
    pub size: u64,
    /// Stands for the permissions of the folder, 0 if unknown.
    pub rights: u32,
}

/// The folders lying directly in a folder.
#[derive(Clone, Debug, PartialEq)]
pub struct SizedFolders {
    /// Path as the index knows it.
    pub path: String,
    pub rights: u32,
    pub folders: Vec<SizedFolder>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DriveStatus {
    pub letter: char,
    pub state: State,
    pub entries: u64,
    pub index_bytes: u64,
    pub read_ms: u64,
}

impl Drive {
    fn empty_index(letter: char) -> VolumeIndex {
        VolumeIndex::new(format!("{letter}:\\"))
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    fn set_state(&self, state: State) {
        *self.state.lock().unwrap() = state;
    }

    pub fn status(&self) -> DriveStatus {
        let index = self.index.read().unwrap();
        DriveStatus {
            letter: self.letter,
            state: self.state(),
            entries: index.len() as u64,
            index_bytes: index.heap_bytes() as u64,
            read_ms: self.read_ms.load(Ordering::Relaxed),
        }
    }

    /// `None` if there is no such folder.
    pub fn folder_sizes(&self, path: &str) -> Option<SizedFolders> {
        // Whoever comes second waits here and uses the same result.
        let mut sizes = self.sizes.lock().unwrap();
        let index = self.index.read().unwrap();
        let folder = index.resolve_dir(path)?;
        let path = match index.entry_of(folder) {
            Some(entry) => index.path(entry)?,
            None => index.root().to_owned(),
        };
        if !matches!(&*sizes, Some((since, _)) if since.elapsed() < SIZES_LAST) {
            *sizes = Some((Instant::now(), FolderSizes::of(&index)));
        }
        let (_, sizes) = sizes.as_ref()?;
        let sized = |e| {
            let record = index.record(e);
            Some(SizedFolder {
                name: index.name(e),
                size: sizes.get(record)?,
                rights: index.rights_of(record),
            })
        };
        Some(SizedFolders {
            path,
            rights: index.rights_of(folder),
            folders: index.folders_in(folder).filter_map(sized).collect(),
        })
    }

    /// `None` if there is no such folder.
    pub fn map(&self, path: &str, most: usize) -> Option<Map> {
        let index = self.index.read().unwrap();
        map::of(&index, index.resolve_dir(path)?, most)
    }

    /// Keeps the index current until told to stop.
    fn run(&self, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            if let Err(e) = self.read_and_follow(stop) {
                // What we have can no longer be trusted.
                *self.index.write().unwrap() = Self::empty_index(self.letter);
                self.set_state(State::Failed(e.to_string()));
                pause(RETRY, stop);
            }
        }
    }

    /// Returns `Ok` when the drive has to be read again.
    fn read_and_follow(&self, stop: &AtomicBool) -> io::Result<()> {
        let started = Instant::now();
        let mut volume = Volume::open(self.letter)?;
        // Both start before reading, so changes made meanwhile are not lost.
        let position = volume.position();
        let watch = match position {
            Ok(_) => None,
            Err(_) => Some(Watch::new(self.letter)?),
        };
        let mut index = Self::empty_index(self.letter);
        read_names(self.letter, &mut volume, &mut index)?;
        index.shrink();
        *self.index.write().unwrap() = index;
        let elapsed = started.elapsed();
        self.read_ms
            .store(elapsed.as_millis() as u64, Ordering::Relaxed);
        self.set_state(State::Ready);
        match (position, watch) {
            (Ok(position), _) => self.follow(volume, position, stop),
            (_, Some(watch)) => {
                // The next reading opens the volume again.
                drop(volume);
                wait_for_change(&watch, elapsed, stop)
            }
            _ => unreachable!("a drive without journal is watched"),
        }
    }

    fn follow(
        &self,
        mut volume: Volume,
        mut position: Position,
        stop: &AtomicBool,
    ) -> io::Result<()> {
        while !stop.load(Ordering::Relaxed) {
            match catch_up(&mut volume, &mut position, &self.index) {
                Ok(()) => pause(POLL, stop),
                Err(e) if ntfs::needs_rebuild(&e) => {
                    pause(REOPEN, stop);
                    return Ok(());
                }
                // Dismounting makes our handle useless for good. If another
                // volume took the letter, its journal does not know our position.
                Err(_) => {
                    pause(REOPEN, stop);
                    volume = Volume::open(self.letter)?;
                }
            }
        }
        Ok(())
    }
}

/// For drives without a journal: returns once names have changed and things
/// have calmed down. Drives that take long to read are read less often.
fn wait_for_change(watch: &Watch, read_time: Duration, stop: &AtomicBool) -> io::Result<()> {
    pause(read_time * 10, stop);
    while !watch.changed(POLL)? {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
    }
    let first = Instant::now();
    while first.elapsed() < LONGEST_UNREST && watch.changed(QUIET)? {
        // The notification stays set while changes go on.
        pause(POLL, stop);
    }
    Ok(())
}

/// Sleeps in short steps so that stopping stays quick.
fn pause(time: Duration, stop: &AtomicBool) {
    let until = Instant::now() + time;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        thread::sleep(left.min(POLL));
    }
}

#[derive(Default)]
pub struct Engine {
    drives: RwLock<Vec<Arc<Drive>>>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Engine {
    /// Starts reading the given drives in the background.
    pub fn start(letters: &[char]) -> Self {
        let engine = Self::default();
        letters.iter().for_each(|&letter| engine.add(letter));
        engine
    }

    /// Adds a drive unless it is already known.
    pub fn add(&self, letter: char) {
        let mut drives = self.drives.write().unwrap();
        if drives.iter().any(|d| d.letter == letter) {
            return;
        }
        let drive = Arc::new(Drive {
            letter,
            index: RwLock::new(Drive::empty_index(letter)),
            state: Mutex::new(State::Reading),
            read_ms: AtomicU64::new(0),
            sizes: Mutex::new(None),
        });
        drives.push(drive.clone());
        let stop = self.stop.clone();
        let thread = thread::spawn(move || drive.run(&stop));
        self.threads.lock().unwrap().push(thread);
    }

    pub fn drives(&self) -> Vec<Arc<Drive>> {
        self.drives.read().unwrap().clone()
    }

    /// Blocks until every drive has been read or has failed.
    pub fn wait_until_read(&self) {
        while self.is_reading() {
            thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn is_reading(&self) -> bool {
        self.drives().iter().any(|d| d.state() == State::Reading)
    }

    /// The drive a path is on, if it is one of ours.
    pub fn drive_of(&self, path: &str) -> Option<Arc<Drive>> {
        let letter = path.chars().next()?.to_ascii_uppercase();
        self.drives().into_iter().find(|d| d.letter == letter)
    }

    pub fn search(&self, query: &Query, limit: usize) -> Results {
        let drives = self.drives();
        let guards: Vec<_> = drives.iter().map(|d| d.index.read().unwrap()).collect();
        let volumes: Vec<&VolumeIndex> = guards.iter().map(|g| &**g).collect();
        query::search(&volumes, query, limit)
    }

    /// The best hits in folders that `allowed` lets through, and whether there
    /// are more. No lock is held while asking, as that may wake a disk.
    pub fn search_allowed(
        &self,
        query: &Query,
        limit: usize,
        allowed: impl FnMut(&Hit) -> bool,
    ) -> (Vec<Hit>, bool) {
        only_allowed(|n| self.search(query, n), limit, allowed)
    }
}

/// Most hits looked at when many of them are not allowed.
const MOST_CHECKED: usize = 10_000;

fn only_allowed(
    search: impl Fn(usize) -> Results,
    limit: usize,
    mut allowed: impl FnMut(&Hit) -> bool,
) -> (Vec<Hit>, bool) {
    // One more than wanted tells whether there are more, without a count that
    // would give away hidden files. Asking for twice as many costs little and
    // usually saves a second search when some are not allowed.
    let mut asked = limit * 2 + 1;
    loop {
        let results = search(asked);
        let complete = results.total <= asked;
        let hits = results.hits.into_iter().filter(&mut allowed);
        let mut hits: Vec<Hit> = hits.take(limit + 1).collect();
        if hits.len() > limit || complete || asked >= MOST_CHECKED {
            let more = hits.len() > limit || !complete;
            hits.truncate(limit);
            return (hits, more);
        }
        asked = (asked * 4).min(MOST_CHECKED);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.lock().unwrap().drain(..) {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_hits_are_left_out_and_not_counted() {
        let mut index = VolumeIndex::new("C:\\");
        index.upsert(10, 5, "open", true);
        index.upsert(11, 5, "secret", true);
        // Shorter names rank first, so all secret ones come before the others.
        for i in 0..500 {
            index.upsert(1000 + i, 11, &format!("x{i}"), false);
        }
        for i in 0..5 {
            index.upsert(2000 + i, 10, &format!("x-visible-{i}"), false);
        }
        let query = Query::parse("x").unwrap();
        let run = |limit| {
            let search = |n| query::search(&[&index], &query, n);
            let (hits, more) = only_allowed(search, limit, |hit| hit.folder() != "C:\\secret");
            assert!(hits.iter().all(|h| h.folder() == "C:\\open"));
            (hits.len(), more)
        };
        assert_eq!(run(3), (3, true));
        assert_eq!(run(5), (5, false));
        assert_eq!(run(50), (5, false));
    }
}
