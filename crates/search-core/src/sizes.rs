//! How much lies in each folder of a volume, with everything below it.

use crate::index::{Folders, ROOT_RECORD, VolumeIndex};

const NONE: u32 = u32::MAX;

/// Folders are numbered in the order of their records, so that one number per
/// folder is enough and nothing is stored for files.
pub struct FolderSizes {
    folders: Folders,
    /// How many folders come before each group of 64 records.
    before: Vec<u32>,
    sums: Vec<u64>,
}

impl FolderSizes {
    /// By the length of the files.
    pub fn of(index: &VolumeIndex) -> Self {
        Self::adding_up(index, |e| index.size(e))
    }

    /// By the room they take on the drive.
    pub fn on_disk(index: &VolumeIndex) -> Self {
        Self::adding_up(index, |e| index.on_disk(e))
    }

    /// Goes through the whole index once.
    fn adding_up(index: &VolumeIndex, size_of: impl Fn(usize) -> u64) -> Self {
        let mut folders = Folders::default();
        folders.set(ROOT_RECORD, true);
        let live = || (0..index.slots()).filter(|&e| index.is_live(e));
        for e in live().filter(|&e| index.is_dir(e)) {
            folders.set(index.record(e), true);
        }
        let mut count = 0;
        let before = folders.groups().iter().map(|group| {
            let before = count;
            count += group.count_ones();
            before
        });
        let before = before.collect();
        let count = count as usize;
        let mut this = Self {
            folders,
            before,
            sums: vec![0; count],
        };

        // The files lying directly in each folder.
        let mut parents = vec![NONE; count];
        let mut open_below = vec![0u32; count];
        for e in live() {
            // Files without a known folder belong to NTFS itself.
            let Some(folder) = this.number(index.parent(e)) else {
                continue;
            };
            if !index.is_dir(e) {
                let sum = &mut this.sums[folder];
                *sum = sum.wrapping_add(size_of(e));
            } else if let Some(own) = this.number(index.record(e)) {
                parents[own] = folder as u32;
                open_below[folder] += 1;
            }
        }

        // A file with several names counts once in every folder it is below.
        // So it is taken off again where the ways up from its names meet.
        // Sums may be below zero until the folders below have been added.
        let mut seen = vec![NONE; count];
        for record in index.with_several_links() {
            let size = index.entry_of(record).map_or(0, &size_of);
            for parent in index.parents_of(record) {
                let mut folder = this.number(parent).map_or(NONE, |f| f as u32);
                while folder != NONE {
                    let at = folder as usize;
                    if seen[at] == record {
                        this.sums[at] = this.sums[at].wrapping_sub(size);
                        break;
                    }
                    seen[at] = record;
                    folder = parents[at];
                }
            }
        }

        // From the innermost folders outwards.
        for start in 0..count {
            let mut folder = start;
            while open_below[folder] == 0 {
                open_below[folder] = NONE; // Done.
                let parent = parents[folder] as usize;
                if parent == NONE as usize {
                    break;
                }
                this.sums[parent] = this.sums[parent].wrapping_add(this.sums[folder]);
                open_below[parent] -= 1;
                folder = parent;
            }
        }
        this
    }

    fn number(&self, folder: u32) -> Option<usize> {
        let (group, bit) = (folder as usize / 64, folder % 64);
        let bits = *self.folders.groups().get(group)?;
        let smaller = bits & ((1 << bit) - 1);
        (bits & (1 << bit) != 0).then(|| (self.before[group] + smaller.count_ones()) as usize)
    }

    /// By record number. `None` for folders that were not there.
    pub fn get(&self, folder: u32) -> Option<u64> {
        self.number(folder).map(|n| self.sums[n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::Details;

    fn sized(index: &mut VolumeIndex, record: u32, size: u64) {
        let details = Details {
            size,
            ..Default::default()
        };
        index.set_details(record, details);
    }

    #[test]
    fn adds_up_everything_below() {
        let mut index = VolumeIndex::new("C:\\");
        // Children come before their parents, as may happen on a disk.
        index.upsert(200, 100, "inner", true);
        index.upsert(100, ROOT_RECORD, "outer", true);
        index.upsert(64, ROOT_RECORD, "empty", true);
        for (record, parent, size) in [(300, 200, 5 << 32), (301, 100, 7), (302, ROOT_RECORD, 1)] {
            index.upsert(record, parent, "file", false);
            sized(&mut index, record, size);
        }
        // Belongs to NTFS itself.
        index.upsert(303, 9999, "orphan", false);
        sized(&mut index, 303, 1000);
        let of = |index: &VolumeIndex| {
            let sizes = FolderSizes::of(index);
            [200, 100, 64, ROOT_RECORD].map(|folder| sizes.get(folder))
        };
        let inner = 5u64 << 32;
        assert_eq!(
            of(&index),
            [Some(inner), Some(inner + 7), Some(0), Some(inner + 8)]
        );
        assert_eq!(FolderSizes::of(&index).get(300), None, "a file");
        assert_eq!(FolderSizes::of(&index).get(u32::MAX - 1), None);

        index.remove(300);
        index.upsert(200, 64, "inner", true);
        index.upsert(301, 200, "file", false);
        assert_eq!(of(&index), [Some(7), Some(0), Some(7), Some(8)]);
        index.remove(200);
        assert_eq!(of(&index), [None, Some(0), Some(0), Some(1)]);
    }

    #[test]
    fn counts_a_file_with_several_names_once_per_folder() {
        let mut index = VolumeIndex::new("C:\\");
        index.upsert(10, ROOT_RECORD, "top", true);
        index.upsert(11, 10, "a", true);
        index.upsert(12, 10, "b", true);
        index.upsert(13, 12, "deep", true);
        index.upsert(14, ROOT_RECORD, "other", true);
        let links = [(11, "x"), (11, "y"), (13, "x"), (14, "x"), (12, "x")];
        index.set_links(20, false, &links);
        sized(&mut index, 20, 100);
        index.upsert(21, 13, "single", false);
        sized(&mut index, 21, 1);
        let sizes = FolderSizes::of(&index);
        let of = |folder| sizes.get(folder).unwrap();
        assert_eq!([11, 12, 13, 14].map(of), [100, 101, 101, 100]);
        assert_eq!([10, ROOT_RECORD].map(of), [101, 101]);
    }
}
