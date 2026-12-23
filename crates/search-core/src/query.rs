//! Query syntax and ranked, parallel search over several volumes.
//!
//! `word word` all must occur · `"two words"` · `ext:jpg;png` ·
//! `type:file` / `type:folder` · `in:"C:\Some Folder"` ·
//! `recent:` people's files only, last changed first ·
//! `size:>100mb` files only, without words the largest first ·
//! `date:week` without words last changed first; for both see `filter`

use std::collections::BinaryHeap;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::filter;
use crate::index::{Details, VolumeIndex, folded};

const CHUNK: usize = 32 * 1024;

#[derive(Debug, Default, PartialEq)]
pub struct Query {
    terms: Vec<Vec<u8>>,
    /// Folded, with leading dot.
    extensions: Vec<Vec<u8>>,
    dirs: Option<bool>,
    folder: Option<String>,
    recent: bool,
    /// In bytes.
    sizes: Option<RangeInclusive<u64>>,
    /// In seconds since 1970.
    dates: Option<RangeInclusive<u64>>,
}

/// What comes first.
#[derive(Clone, Copy, PartialEq)]
enum Order {
    Name,
    Newest,
    Largest,
}

#[derive(Debug, Default, PartialEq)]
pub struct Hit {
    pub path: String,
    pub is_dir: bool,
    pub details: Details,
    /// Folders with the same number on the same drive have the same
    /// permissions. 0 if unknown; not sent to clients.
    pub folder_rights: u32,
}

impl Hit {
    /// Path of the folder it lies in.
    pub fn folder(&self) -> &str {
        match self.path.rfind('\\') {
            // The root keeps its backslash.
            Some(2) => &self.path[..3],
            Some(end) => &self.path[..end],
            None => "",
        }
    }
}

#[derive(Debug, Default)]
pub struct Results {
    pub total: usize,
    /// The best matches, best first.
    pub hits: Vec<Hit>,
}

impl Query {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut query = Self::default();
        for token in tokens(text) {
            if let Some(list) = token.strip_prefix("ext:") {
                query.extensions.extend(
                    list.split([';', ','])
                        .map(|e| e.trim_start_matches('.'))
                        .filter(|e| !e.is_empty())
                        .map(|e| folded(&format!(".{e}"))),
                );
            } else if let Some(kind) = token.strip_prefix("type:") {
                query.dirs = Some(match kind {
                    "folder" => true,
                    "file" => false,
                    other => return Err(format!("unknown type '{other}', use file or folder")),
                });
            } else if let Some(folder) = token.strip_prefix("in:") {
                query.folder = Some(folder.to_owned());
            } else if token == "recent:" {
                query.recent = true;
            } else if let Some(size) = token.strip_prefix("size:") {
                query.sizes = Some(filter::sizes(size)?);
            } else if let Some(date) = token.strip_prefix("date:") {
                query.dates = Some(filter::dates(date)?);
            } else {
                query.terms.push(folded(&token));
            }
        }
        Ok(query)
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn order(&self) -> Order {
        if self.recent {
            Order::Newest
        } else if !self.terms.is_empty() {
            Order::Name
        } else if self.sizes.is_some() {
            Order::Largest
        } else if self.dates.is_some() {
            Order::Newest
        } else {
            Order::Name
        }
    }

    /// The substring to scan for; everything else is checked on its matches.
    fn needle(&self) -> &[u8] {
        let longest = self.terms.iter().max_by_key(|t| t.len());
        match (longest, self.extensions.as_slice()) {
            (Some(term), _) => term,
            (None, [only]) => only,
            _ => &[],
        }
    }

    fn accepts(&self, volume: &VolumeIndex, entry: usize, folder: Option<u32>) -> bool {
        if self.recent && (volume.is_dir(entry) || volume.is_hidden(entry)) {
            return false;
        }
        if self.dirs.is_some_and(|d| d != volume.is_dir(entry)) {
            return false;
        }
        // The index does not know how much is in a folder.
        if let Some(sizes) = &self.sizes
            && (volume.is_dir(entry) || !sizes.contains(&volume.size(entry)))
        {
            return false;
        }
        if let Some(dates) = &self.dates {
            let modified = volume.modified(entry);
            if modified == 0 || !dates.contains(&modified.into()) {
                return false;
            }
        }
        let name = volume.folded_name(entry);
        (self.extensions.is_empty()
            || (!volume.is_dir(entry) && self.extensions.iter().any(|e| name.ends_with(e))))
            && (self.terms.len() < 2
                || self
                    .terms
                    .iter()
                    .all(|t| memchr::memmem::find(name, t).is_some()))
            && folder.is_none_or(|f| volume.is_below(entry, f))
    }

    /// Lower is better: exact name, exact stem, prefix, anywhere.
    fn rank(&self, name: &[u8]) -> u8 {
        match self
            .terms
            .first()
            .and_then(|t| name.strip_prefix(t.as_slice()))
        {
            Some([]) => 0,
            Some([b'.', ..]) => 1,
            Some(_) => 2,
            None => 3,
        }
    }
}

fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Sort key. What programs keep for themselves comes last, however well its
/// name fits, as there is so much of it. Ties break on volume and entry so results are deterministic.
type Key = (bool, u8, usize, usize, usize);

fn is_good_enough(heap: &BinaryHeap<Key>, key: Key, limit: usize) -> bool {
    heap.len() < limit || heap.peek().is_some_and(|worst| key < *worst)
}

fn keep_best(heap: &mut BinaryHeap<Key>, key: Key, limit: usize) {
    if heap.len() < limit {
        heap.push(key);
    } else if let Some(mut worst) = heap.peek_mut()
        && key < *worst
    {
        *worst = key;
    }
}

pub fn search(volumes: &[&VolumeIndex], query: &Query, limit: usize) -> Results {
    // A little ahead is a clock that was wrong. Dates beyond that say nothing.
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let latest = now.map_or(u64::MAX, |now| now.as_secs() + 60 * 60 * 24);
    if query.is_empty() {
        return Results::default();
    }
    let mut chunks = Vec::new();
    for (v, volume) in volumes.iter().enumerate() {
        let folder = match &query.folder {
            Some(path) => match volume.resolve_dir(path) {
                Some(record) => Some(record),
                None => continue,
            },
            None => None,
        };
        for start in (0..volume.slots()).step_by(CHUNK) {
            chunks.push((v, folder, start..(start + CHUNK).min(volume.slots())));
        }
    }

    // Below a folder of programs everything is theirs, so only what lies in
    // between counts. That is slower, but there is less to look at.
    let people: Vec<_> = volumes
        .iter()
        .map(|volume| {
            let top = query.folder.as_ref().and_then(|f| volume.resolve_dir(f));
            let folders = volume.folders_for_people();
            (folders, top.filter(|&top| !folders.contains(top)))
        })
        .collect();

    let needle = query.needle();
    let order = query.order();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut heap = BinaryHeap::new();
        let mut total = 0;
        while let Some((v, folder, range)) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
            let volume = volumes[*v];
            let (people, top) = people[*v];
            volume.scan(needle, range.clone(), |e| {
                if query.accepts(volume, e, *folder) {
                    let mut key = match order {
                        Order::Newest => {
                            let modified = u64::from(volume.modified(e));
                            let known = if modified > latest { 0 } else { modified };
                            (false, 0, usize::MAX - known as usize, *v, e)
                        }
                        Order::Largest => (false, 0, usize::MAX - volume.size(e) as usize, *v, e),
                        Order::Name => {
                            let name = volume.folded_name(e);
                            (false, query.rank(name), name.len(), *v, e)
                        }
                    };
                    total += 1;
                    if !is_good_enough(&heap, key, limit) {
                        return;
                    }
                    // Whoever looks for what fills the drive wants all of it.
                    if order == Order::Largest {
                        return keep_best(&mut heap, key, limit);
                    }
                    let parent = volume.parent(e);
                    key.0 = !match top {
                        None => people.contains(parent),
                        Some(top) => volume.is_for_people(parent, top),
                    };
                    if key.0 && query.recent {
                        total -= 1;
                    } else {
                        keep_best(&mut heap, key, limit);
                    }
                }
            });
        }
        (total, heap)
    };

    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let helpers = cores.min(chunks.len()).saturating_sub(1);
    let parts = std::thread::scope(|s| {
        let handles: Vec<_> = (0..helpers).map(|_| s.spawn(work)).collect();
        let mut parts = vec![work()];
        parts.extend(
            handles
                .into_iter()
                .map(|h| h.join().expect("search thread panicked")),
        );
        parts
    });

    let total = parts.iter().map(|(n, _)| n).sum();
    let mut keys: Vec<Key> = parts.into_iter().flat_map(|(_, heap)| heap).collect();
    keys.sort_unstable();
    keys.truncate(limit);
    let hits = keys
        .into_iter()
        .map(|(_, _, _, v, e)| Hit {
            path: volumes[v].path(e).unwrap_or_else(|| {
                format!("{}<unknown>\\{}", volumes[v].root(), volumes[v].name(e))
            }),
            is_dir: volumes[v].is_dir(e),
            details: volumes[v].details(e),
            folder_rights: volumes[v].folder_rights(e),
        })
        .collect();
    Results { total, hits }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volumes() -> [VolumeIndex; 2] {
        let mut c = VolumeIndex::new("C:\\");
        c.upsert(10, 5, "Photos", true);
        c.upsert(11, 10, "my report old.pdf", false);
        c.upsert(12, 10, "report.pdf", false);
        c.upsert(13, 5, "report", false);
        c.upsert(14, 5, "reports.jpg", false);
        c.upsert(15, 5, "folder.jpg", true);
        let mut d = VolumeIndex::new("D:\\");
        d.upsert(10, 5, "Report.PNG", false);
        [c, d]
    }

    fn paths(text: &str, limit: usize) -> (usize, Vec<String>) {
        let v = volumes();
        let r = search(&[&v[0], &v[1]], &Query::parse(text).unwrap(), limit);
        (r.total, r.hits.into_iter().map(|h| h.path).collect())
    }

    #[test]
    fn ranks_exact_then_stem_then_prefix_then_inside() {
        let (total, hits) = paths("report", 10);
        assert_eq!(total, 5);
        assert_eq!(
            hits,
            [
                "C:\\report",
                "C:\\Photos\\report.pdf",
                "D:\\Report.PNG",
                "C:\\reports.jpg",
                "C:\\Photos\\my report old.pdf",
            ]
        );
    }

    #[test]
    fn files_of_programs_come_last() {
        let mut v = VolumeIndex::new("C:\\");
        v.upsert(10, 5, "Windows", true);
        v.upsert(11, 5, "work", true);
        v.upsert(12, 11, "Node_Modules", true);
        v.upsert(13, 12, "deep", true);
        v.upsert(14, 11, "windows", true);
        v.upsert(15, 11, "secret", true);
        let hidden = Details {
            hidden: true,
            ..Default::default()
        };
        v.set_details(15, hidden);
        for (record, parent) in [(20, 10), (21, 13), (22, 15)] {
            v.upsert(record, parent, "conf", false);
        }
        v.upsert(23, 14, "conf", false);
        v.upsert(24, 11, "my conf.txt", false);
        v.upsert(25, 11, ".conf", false);
        let find = |v: &VolumeIndex, text: &str, limit| -> Vec<String> {
            let found = search(&[v], &Query::parse(text).unwrap(), limit);
            found.hits.into_iter().map(|h| h.path).collect()
        };
        let own = [
            "C:\\work\\windows\\conf",
            "C:\\work\\.conf",
            "C:\\work\\my conf.txt",
        ];
        let all = find(&v, "conf", 9);
        assert_eq!(all[..3], own);
        assert_eq!(all.len(), 6, "but they are there");
        for limit in 1..=3 {
            assert_eq!(find(&v, "conf", limit), own[..limit]);
        }
        // The folders themselves are not hidden among their contents.
        assert_eq!(find(&v, "node_modules", 1), ["C:\\work\\Node_Modules"]);
        // Searching within such a folder, only what is below it counts.
        v.upsert(26, 13, "a conf", false);
        v.upsert(27, 13, ".cache", true);
        v.upsert(28, 27, "conf", false);
        assert_eq!(
            find(&v, "conf in:C:\\work\\node_modules", 9),
            [
                "C:\\work\\Node_Modules\\deep\\conf",
                "C:\\work\\Node_Modules\\deep\\a conf",
                "C:\\work\\Node_Modules\\deep\\.cache\\conf",
            ]
        );
        // Still known after renaming and tidying up.
        v.upsert(12, 11, "modules", true);
        v.compact();
        let both = ["C:\\work\\modules\\deep\\conf", "C:\\work\\windows\\conf"];
        assert_eq!(find(&v, "conf", 2), both);
    }

    #[test]
    fn recent_files() {
        let mut v = VolumeIndex::new("C:\\");
        v.upsert(10, 5, "work", true);
        v.upsert(11, 10, "node_modules", true);
        let mut add = |record, parent, name: &str, modified, hidden| {
            v.upsert(record, parent, name, false);
            let details = Details {
                modified,
                hidden,
                ..Default::default()
            };
            v.set_details(record, details);
        };
        add(20, 10, "old.txt", 1000, false);
        add(21, 10, "new.txt", 3000, false);
        add(22, 5, "middle.pdf", 2000, false);
        add(23, 11, "package.json", 4000, false);
        add(24, 10, "~lock", 5000, true);
        // Year 2106.
        add(25, 10, "wrong clock", u32::MAX, false);
        v.set_details(
            10,
            Details {
                modified: 9000,
                ..Default::default()
            },
        );
        let find = |text: &str, limit| {
            let found = search(&[&v], &Query::parse(text).unwrap(), limit);
            let names = found.hits.iter().map(|h| h.path.rsplit('\\').next());
            let names: Vec<_> = names.map(|n| n.unwrap().to_owned()).collect();
            (found.total, names)
        };
        let all = ["new.txt", "middle.pdf", "old.txt", "wrong clock"];
        assert_eq!(find("recent:", 9), (4, all.map(String::from).to_vec()));
        assert_eq!(find("recent:", 1).1, all[..1]);
        assert_eq!(find("recent: ext:pdf", 9), (1, vec!["middle.pdf".into()]));
        assert_eq!(find("recent: in:C:\\work old", 9).1, ["old.txt"]);
    }

    #[test]
    fn sizes_and_dates() {
        const DAY: u32 = 86_400;
        let noon = |text: &str| *filter::dates(text).unwrap().start() as u32 + DAY / 2;
        let mut v = VolumeIndex::new("C:\\");
        v.upsert(10, 5, "node_modules", true);
        v.upsert(11, 5, "work", true);
        for (record, parent, name, size, modified) in [
            (20, 10, "huge.bin", 9 << 30, noon("2024-05-01")),
            (21, 11, "film.mkv", 5 << 30, noon("2025-07-10")),
            (22, 11, "note.txt", 100, noon("today")),
            (23, 11, "plan.txt", 3000, noon("2025-07-11")),
            (24, 11, "undated.txt", 100, 0),
        ] {
            v.upsert(record, parent, name, false);
            let details = Details {
                size,
                modified,
                hidden: false,
            };
            v.set_details(record, details);
        }
        let find = |text: &str| -> Vec<String> {
            let found = search(&[&v], &Query::parse(text).unwrap(), 9);
            assert_eq!(found.total, found.hits.len());
            let names = found.hits.iter().map(|h| h.path.rsplit('\\').next());
            names.map(|n| n.unwrap().to_owned()).collect()
        };
        // The largest first, wherever it lies.
        assert_eq!(find("size:>1kb"), ["huge.bin", "film.mkv", "plan.txt"]);
        assert_eq!(find("size:1gb..6gb"), ["film.mkv"]);
        assert_eq!(find("size:<1kb date:today"), ["note.txt"]);
        assert_eq!(find("size:<1kb"), ["note.txt", "undated.txt"], "no folders");
        // The newest first, but what belongs to programs last.
        assert_eq!(
            find("date:<today type:file"),
            ["plan.txt", "film.mkv", "huge.bin"]
        );
        assert_eq!(find("date:2025-07"), ["plan.txt", "film.mkv"]);
        // With words the name counts.
        assert_eq!(find("date:2025 ext:txt"), ["plan.txt"]);
        assert_eq!(
            find("size:>1 .txt"),
            ["note.txt", "plan.txt", "undated.txt"]
        );
        assert_eq!(find("recent: size:>1gb"), ["film.mkv"]);
        for text in ["size:", "size:big", "date:", "date:2025-13"] {
            assert!(Query::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn limit_keeps_the_best_but_counts_all() {
        let (total, hits) = paths("report", 1);
        assert_eq!((total, hits), (5, vec!["C:\\report".to_owned()]));
        assert_eq!(paths("report", 0).0, 5);
    }

    #[test]
    fn folder_of_a_hit() {
        let folder = |path: &str| {
            let hit = Hit {
                path: path.into(),
                ..Default::default()
            };
            hit.folder().to_owned()
        };
        assert_eq!(folder("C:\\a.txt"), "C:\\");
        assert_eq!(folder("C:\\b\\c\\a.txt"), "C:\\b\\c");
    }

    #[test]
    fn filters() {
        assert_eq!(paths("old report", 9).0, 1);
        assert_eq!(paths("\"report old\"", 9).0, 1);
        assert_eq!(paths("\"old report\"", 9).0, 0);
        assert_eq!(paths("ext:jpg", 9).1, ["C:\\reports.jpg"]);
        assert_eq!(paths("ext:.JPG;png", 9).0, 2);
        assert_eq!(paths("type:folder", 9).0, 2);
        assert_eq!(paths("in:\"c:\\photos\" report", 9).0, 2);
        assert_eq!(paths("in:X:\\ report", 9).0, 0);
        assert!(paths("", 9).1.is_empty());
        assert!(Query::parse("type:foo").is_err());
    }

    #[test]
    fn parallel_search_equals_naive_filter() {
        let mut v = VolumeIndex::new("C:\\");
        for i in 0..100_000u32 {
            v.upsert(100 + i, 5, &format!("item-{i}.dat"), false);
        }
        let r = search(&[&v], &Query::parse("99").unwrap(), 50);
        let expected = (0..100_000)
            .filter(|i| i.to_string().contains("99"))
            .count();
        assert_eq!((r.total, r.hits.len()), (expected, 50));
        assert_eq!(r.hits[0].path, "C:\\item-99.dat");
    }
}
