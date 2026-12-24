//! What takes the most room in a folder, for drawing a map of it.

use std::collections::{BinaryHeap, HashMap};

use crate::index::VolumeIndex;
use crate::sizes::FolderSizes;

/// Smaller than this part of the whole nobody would see it on a screen.
const PARTS: u64 = 20_000;

/// A file or folder on the map.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Place in the list of the folder it lies in, which comes before it.
    /// `None` if it lies directly in the mapped folder.
    pub parent: Option<u32>,
    pub name: String,
    pub is_dir: bool,
    /// Room taken on the drive, with everything in it.
    pub size: u64,
    /// Stands for the permissions of a folder, 0 if unknown.
    pub rights: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Map {
    /// Path as the index knows it.
    pub path: String,
    pub rights: u32,
    pub size: u64,
    /// The largest first.
    pub items: Vec<Item>,
}

/// The `most` largest files and folders anywhere below a folder.
pub fn of(index: &VolumeIndex, folder: u32, most: usize) -> Option<Map> {
    let path = match index.entry_of(folder) {
        Some(entry) => index.path(entry)?,
        None => index.root().to_owned(),
    };
    let sizes = FolderSizes::on_disk(index);
    let whole = sizes.get(folder)?;
    let least = (whole / PARTS).max(1);
    let below = index.folders_below(folder);
    let mut inside: HashMap<u32, Vec<(u64, u32)>> = HashMap::new();
    for e in (0..index.slots()).filter(|&e| index.is_live(e)) {
        let size = match index.is_dir(e) {
            true => sizes.get(index.record(e)).unwrap_or(0),
            false => index.on_disk(e),
        };
        if size >= least && below.contains(index.parent(e)) {
            let entry = u32::try_from(e).ok()?;
            inside
                .entry(index.parent(e))
                .or_default()
                .push((size, entry));
        }
    }
    // Always the largest that is left, so nothing large is ever missing.
    let mut items: Vec<Item> = Vec::new();
    let mut next = BinaryHeap::new();
    let found = inside.remove(&folder).unwrap_or_default();
    next.extend(found.into_iter().map(|(size, entry)| (size, entry, None)));
    while items.len() < most
        && let Some((size, entry, parent)) = next.pop()
    {
        let (own, entry) = (items.len() as u32, entry as usize);
        let is_dir = index.is_dir(entry);
        let record = index.record(entry);
        items.push(Item {
            parent,
            name: index.name(entry),
            is_dir,
            size,
            rights: if is_dir { index.rights_of(record) } else { 0 },
        });
        if is_dir {
            let found = inside.remove(&record).unwrap_or_default();
            next.extend(
                found
                    .into_iter()
                    .map(|(size, entry)| (size, entry, Some(own))),
            );
        }
    }
    Some(Map {
        path,
        rights: index.rights_of(folder),
        size: whole,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Details, ROOT_RECORD};

    #[test]
    fn finds_the_largest_below_a_folder() {
        const MB: u64 = 1 << 20;
        let mut index = VolumeIndex::new("C:\\");
        index.upsert(100, ROOT_RECORD, "Work", true);
        index.upsert(101, 100, "Videos", true);
        index.upsert(102, ROOT_RECORD, "Other", true);
        index.set_rights(101, 7);
        let files = [
            (200, 101, "long.mkv", 700 * MB),
            (201, 101, "short.mkv", 200 * MB),
            (202, 100, "disk.img", 500 * MB),
            (203, 100, "note.txt", 10),
            (204, 102, "elsewhere.bin", 900 * MB),
        ];
        for (record, parent, name, size) in files {
            index.upsert(record, parent, name, false);
            let details = Details {
                size,
                ..Default::default()
            };
            index.set_details(record, details);
        }
        // Mostly gaps.
        index.set_on_disk(202, 300 * MB);
        let map = |folder, most| of(&index, folder, most).unwrap();
        let names = |map: &Map| {
            let items = map.items.iter();
            let items = items.map(|item| (item.name.clone(), item.parent, item.size / MB));
            items.collect::<Vec<_>>()
        };
        let work = map(100, 10);
        assert_eq!(
            (work.path.as_str(), work.size),
            ("C:\\Work", 1200 * MB + 4096)
        );
        let expected = [
            ("Videos".to_owned(), None, 900),
            ("long.mkv".to_owned(), Some(0), 700),
            ("disk.img".to_owned(), None, 300),
            ("short.mkv".to_owned(), Some(0), 200),
        ];
        assert_eq!(names(&work), expected, "without what nobody would see");
        assert_eq!((work.items[0].rights, work.items[0].is_dir), (7, true));
        assert_eq!(names(&map(100, 2)), expected[..2]);
        let drive = map(ROOT_RECORD, 10);
        assert_eq!((drive.path.as_str(), drive.items.len()), ("C:\\", 7));
        assert_eq!(of(&index, 200, 10), None, "not a folder");
    }
}
