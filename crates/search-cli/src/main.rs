//! Command line prototype: measures the index and lets you search it.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use search_core::engine::{Engine, State};
use search_core::index::{Details, ROOT_RECORD, VolumeIndex};
use search_core::ntfs;
use search_core::query::{self, Query, Results};
use search_core::sizes::FolderSizes;
use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;

const USAGE: &str = "\
search-cli                      build the index, then search interactively
search-cli bench                measure build, memory and search times
search-cli live FOLDER          measure how fast changes show up; creates and
                                deletes small files in a new folder in FOLDER
search-cli bench --synthetic N  measure searches over N made-up names (no admin)
search-cli verify FOLDER        compare the index with a normal folder walk

Everything except --synthetic needs an administrator terminal.

Search syntax:  word word   \"two words\"   ext:jpg;png   type:folder   in:\"C:\\Folder\"";

const QUERIES: &[&str] = &[
    "e",
    "config",
    "report 2024",
    "readme.md",
    "ext:jpg;png",
    "ext:pdf",
    "type:folder src",
    "zzqqxxyy",
    "recent:",
    "size:>1kb",
    "date:>2021",
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] => interactive(),
        ["bench"] => bench(),
        ["live", folder] => live(folder),
        ["bench", "--synthetic", n] => match n.parse() {
            Ok(n) => synthetic(n),
            Err(_) => Err(format!("not a number: {n}")),
        },
        ["verify", folder] => verify(folder),
        _ => {
            println!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("Error: {message}");
            ExitCode::FAILURE
        }
    }
}

fn load(letters: &[char]) -> Result<Engine, String> {
    println!("Reading {letters:?} ...");
    let started = Instant::now();
    let engine = Engine::start(letters);
    engine.wait_until_read();
    let elapsed = started.elapsed();
    let (mut entries, mut bytes, mut ready) = (0, 0, false);
    for drive in engine.drives() {
        let status = drive.status();
        if let State::Failed(error) = status.state {
            eprintln!("  {}: failed: {error}", status.letter);
            continue;
        }
        ready = true;
        entries += status.entries;
        bytes += status.index_bytes as usize;
        println!(
            "  {}: {:>9} entries  {:>8.2} s  {:>6.1} MB",
            status.letter,
            status.entries,
            status.read_ms as f64 / 1e3,
            mb(status.index_bytes as usize)
        );
    }
    if !ready {
        return Err("no drive could be read; try an administrator terminal".into());
    }
    println!(
        "  total {entries} entries in {:.2} s, index {:.1} MB, process {:.1} MB (peak {:.1} MB)",
        elapsed.as_secs_f64(),
        mb(bytes),
        mb(process_memory().0),
        mb(process_memory().1),
    );
    Ok(engine)
}

fn mb(bytes: usize) -> f64 {
    bytes as f64 / 1e6
}

/// Private bytes now, and the peak.
fn process_memory() -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut info = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..Default::default()
    };
    // SAFETY: `info` is a valid struct of the size passed.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut info, size) };
    (info.PagefileUsage, info.PeakPagefileUsage)
}

fn interactive() -> Result<(), String> {
    let engine = load(&ntfs::local_drives())?;
    println!("Type to search, empty line to quit. Changes are followed live.");
    let mut lines = io::stdin().lock().lines();
    loop {
        print!("> ");
        io::stdout().flush().map_err(|e| e.to_string())?;
        let Some(Ok(line)) = lines.next() else {
            return Ok(());
        };
        if line.trim().is_empty() {
            return Ok(());
        }
        let query = match Query::parse(&line) {
            Ok(query) => query,
            Err(message) => {
                println!("{message}");
                continue;
            }
        };
        let started = Instant::now();
        let results = engine.search(&query, 20);
        let elapsed = started.elapsed();
        for hit in &results.hits {
            println!("{}{}", hit.path, if hit.is_dir { "\\" } else { "" });
        }
        println!(
            "{} matches in {:.2} ms",
            results.total,
            elapsed.as_secs_f64() * 1e3
        );
    }
}

fn bench() -> Result<(), String> {
    let engine = load(&ntfs::local_drives())?;
    time_queries(|q| engine.search(q, 100));
    Ok(())
}

fn time_queries(search: impl Fn(&Query) -> Results) {
    println!(
        "\n{:<20} {:>10} {:>10} {:>10}",
        "query", "matches", "median", "max"
    );
    for text in QUERIES {
        let query = Query::parse(text).expect("built-in queries are valid");
        let mut times = Vec::new();
        let mut total = 0;
        for _ in 0..50 {
            let started = Instant::now();
            total = search(&query).total;
            times.push(started.elapsed().as_secs_f64() * 1e3);
        }
        times.sort_by(f64::total_cmp);
        println!(
            "{text:<20} {total:>10} {:>7.2} ms {:>7.2} ms",
            times[25], times[49]
        );
    }
}

struct TempFolder(PathBuf);

impl Drop for TempFolder {
    fn drop(&mut self) {
        // Only ever contains the files this run created.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live(folder: &str) -> Result<(), String> {
    let text = |e: io::Error| e.to_string();
    let base = std::path::absolute(folder).map_err(text)?;
    let letter = drive_letter(&base.to_string_lossy())?;
    let engine = load(&[letter])?;
    let tag = format!("search-cli-live-{}", std::process::id());
    let folder = TempFolder(base.join(&tag));
    fs::create_dir(&folder.0).map_err(text)?;
    println!("\nLive changes in {}", folder.0.display());

    const STEPS: [&str; 7] = [
        "created",
        "renamed",
        "link added",
        "second link added",
        "linked file renamed",
        "link removed",
        "deleted",
    ];
    let mut worst = [Duration::ZERO; STEPS.len()];
    for round in 0..10 {
        let name = |part: &str| format!("{tag}-{round}-{part}.txt");
        let path = |part: &str| folder.0.join(name(part));
        // Name of the round, and how many names of it must be found.
        let all = format!("{tag}-{round}-");
        let mut step = 0;
        let mut check = |visible: &str, count: usize| -> Result<(), String> {
            let started = Instant::now();
            wait_for(&engine, visible, usize::from(count > 0))?;
            wait_for(&engine, &all, count)?;
            worst[step] = worst[step].max(started.elapsed());
            step += 1;
            Ok(())
        };
        fs::write(path("a"), b"x").map_err(text)?;
        check(&name("a"), 1)?;
        fs::rename(path("a"), path("b")).map_err(text)?;
        check(&name("b"), 1)?;
        fs::hard_link(path("b"), path("c")).map_err(text)?;
        check(&name("c"), 2)?;
        fs::hard_link(path("b"), path("d")).map_err(text)?;
        check(&name("d"), 3)?;
        fs::rename(path("c"), path("e")).map_err(text)?;
        check(&name("e"), 3)?;
        fs::remove_file(path("b")).map_err(text)?;
        check(&name("d"), 2)?;
        fs::remove_file(path("d")).map_err(text)?;
        fs::remove_file(path("e")).map_err(text)?;
        check(&all, 0)?;
    }
    for (what, time) in STEPS.iter().zip(worst) {
        println!(
            "  {what:<20} visible after at most {:.0} ms",
            time.as_secs_f64() * 1e3
        );
    }
    live_details(&engine, &folder.0, &tag)
}

/// Whether dates, sizes and "hidden" follow, also for a file with two names
/// and for the folder.
fn live_details(engine: &Engine, folder: &Path, tag: &str) -> Result<(), String> {
    let text = |e: io::Error| e.to_string();
    let (a, b) = (
        folder.join(format!("{tag}-x")),
        folder.join(format!("{tag}-y")),
    );
    let mut worst = Duration::ZERO;
    for round in 1..=10u64 {
        let mut check = |path: &Path| -> Result<(), String> {
            let started = Instant::now();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let query = Query::parse(&name)?;
            loop {
                let expected = details(&fs::symlink_metadata(path).map_err(text)?);
                let hits = engine.search(&query, 10).hits;
                let hit = hits.iter().find(|h| Path::new(&h.path) == path);
                if hit.is_some_and(|h| h.details == expected) {
                    worst = worst.max(started.elapsed());
                    return Ok(());
                }
                if started.elapsed() > Duration::from_secs(5) {
                    let found = hit.map(|h| h.details);
                    return Err(format!("{name}: {found:?} instead of {expected:?}"));
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + round);
        let set_date = |path: &Path| {
            let times = fs::FileTimes::new().set_modified(long_ago);
            let file = fs::OpenOptions::new().write(true).open(path);
            file.and_then(|f| f.set_times(times)).map_err(text)
        };
        fs::write(&a, vec![1; 100 * round as usize]).map_err(text)?;
        check(&a)?;
        check(folder)?;
        fs::hard_link(&a, &b).map_err(text)?;
        // Large enough to leave the file record.
        fs::write(&b, vec![1; 100_000 + round as usize]).map_err(text)?;
        check(&b)?;
        set_date(&a)?;
        check(&a)?;
        // Not real data: the size is only reserved.
        let file = fs::OpenOptions::new().write(true).open(&a).map_err(text)?;
        file.set_len(1000 + round).map_err(text)?;
        drop(file);
        check(&a)?;
        fs::remove_file(&a).map_err(text)?;
        fs::remove_file(&b).map_err(text)?;
        check(folder)?;
    }
    println!(
        "  {:<20} visible after at most {:.0} ms",
        "dates and sizes",
        worst.as_secs_f64() * 1e3
    );
    Ok(())
}

/// What the index should know, according to Windows.
fn details(data: &fs::Metadata) -> Details {
    const HIDDEN: u32 = 2;
    let seconds = (data.last_write_time() / 10_000_000).saturating_sub(11_644_473_600);
    Details {
        modified: seconds.try_into().unwrap_or(u32::MAX),
        size: if data.is_dir() { 0 } else { data.len() },
        hidden: data.file_attributes() & HIDDEN != 0,
    }
}

/// Room a file takes, as Windows tells it. Without streams that have a name.
fn room(path: &str) -> Option<u64> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut high = 0;
    // SAFETY: a terminated path and a valid pointer.
    let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
    // The same value can be a size, but hardly ever is.
    (low != u32::MAX).then_some((u64::from(high) << 32) | u64::from(low))
}

fn compare_room(on_disk: &HashMap<String, u64>) {
    // Windows gives the exact number of bytes, and small files that lie in
    // their record have a size there as well.
    const UNIT: u64 = 4096;
    let (mut compared, mut ours, mut theirs) = (0, 0u64, 0u64);
    let mut wrong = Vec::new();
    for (path, &found) in on_disk {
        let Some(told) = room(path) else { continue };
        let expected = match found {
            0 if told < 1024 => 0,
            _ => told.next_multiple_of(UNIT),
        };
        compared += 1;
        ours += found;
        theirs += expected;
        if found != expected {
            wrong.push((found.abs_diff(expected), path, found, expected));
        }
    }
    wrong.sort_by(|a, b| b.cmp(a));
    println!(
        "Room on disk: {ours} bytes, by Windows {theirs}; {} of {compared} differ",
        wrong.len()
    );
    for (_, path, found, expected) in wrong.iter().take(15) {
        println!("  {path}: {found} instead of {expected}");
    }
}

fn drive_letter(path: &str) -> Result<char, String> {
    match path.as_bytes() {
        [letter, b':', ..] => Ok(letter.to_ascii_uppercase() as char),
        _ => Err("expected a folder on a local drive".into()),
    }
}

fn wait_for(engine: &Engine, name: &str, count: usize) -> Result<(), String> {
    let query = Query::parse(name)?;
    let started = Instant::now();
    while engine.search(&query, 1).total != count {
        if started.elapsed() > Duration::from_secs(5) {
            return Err(format!("change to {name} was not seen within 5 s"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

/// Reproducible made-up tree: every tenth entry is a folder.
fn synthetic(count: u32) -> Result<(), String> {
    const WORDS: &[&str] = &[
        "report",
        "config",
        "Image",
        "holiday",
        "src",
        "module",
        "Microsoft",
        "cache",
        "index",
        "Rechnung",
        "Übersicht",
        "backup",
        "texture",
        "player",
        "readme",
        "settings",
        "data",
        "Component",
        "2024",
        "final",
    ];
    const EXTENSIONS: &[&str] = &[
        "jpg", "png", "dll", "txt", "pdf", "json", "js", "rs", "md", "mp4",
    ];
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut random = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let started = Instant::now();
    let mut index = VolumeIndex::new("S:\\");
    for i in 0..count {
        let folders = (i / 10) as usize;
        let parent = if folders == 0 {
            ROOT_RECORD
        } else {
            100 + 10 * random(folders) as u32
        };
        let (a, b, n) = (
            WORDS[random(WORDS.len())],
            WORDS[random(WORDS.len())],
            random(100_000),
        );
        if i % 30 == 10 {
            // Almost everything ends up below one of these, which is the most
            // work for the ranking.
            index.upsert(100 + i, parent, "node_modules", true);
        } else if i % 10 == 0 {
            index.upsert(100 + i, parent, &format!("{a}_{b}{n}"), true);
        } else {
            let ext = EXTENSIONS[random(EXTENSIONS.len())];
            index.upsert(100 + i, parent, &format!("{a}-{b}_{n}.{ext}"), false);
        }
        let modified = 1_600_000_000 + random(150_000_000) as u32;
        let details = Details {
            modified,
            size: random(1 << 20) as u64,
            ..Default::default()
        };
        index.set_details(100 + i, details);
    }
    index.shrink();
    println!(
        "{} made-up entries in {:.2} s, index {:.1} MB",
        index.len(),
        started.elapsed().as_secs_f64(),
        mb(index.heap_bytes())
    );
    time_queries(|q| query::search(&[&index], q, 100));
    for _ in 0..5 {
        let started = Instant::now();
        let total = FolderSizes::of(&index).get(ROOT_RECORD);
        println!("folder sizes: {:?} ({total:?} bytes)", started.elapsed());
    }
    Ok(())
}

fn verify(folder: &str) -> Result<(), String> {
    let folder = std::path::absolute(folder).map_err(|e| e.to_string())?;
    let folder_text = folder.to_string_lossy().trim_end_matches('\\').to_owned();
    let letter = drive_letter(&folder_text)?;
    let engine = load(&[letter])?;

    let mut walked = HashSet::new();
    let mut listed = HashMap::new();
    let mut unreadable = 0;
    let mut pending = vec![PathBuf::from(format!("{folder_text}\\"))];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            unreadable += 1;
            continue;
        };
        for entry in entries.flatten() {
            // file_type() does not follow links, so junctions are not entered.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push(entry.path());
            }
            let path = entry.path().to_string_lossy().into_owned();
            if let Ok(data) = entry.metadata() {
                listed.insert(path.clone(), details(&data));
            }
            walked.insert(path);
        }
    }

    // Let the follower catch up with anything that changed during the walk.
    std::thread::sleep(Duration::from_millis(500));
    let drives = engine.drives();
    let index = drives[0].index.read().unwrap();
    let root = index
        .resolve_dir(&folder_text)
        .ok_or("folder is not in the index")?;
    let mut indexed = HashSet::new();
    let mut known = HashMap::new();
    let mut on_disk = HashMap::new();
    index.scan(b"", 0..index.slots(), |e| {
        if index.is_below(e, root)
            && let Some(path) = index.path(e)
        {
            known.insert(path.clone(), index.details(e));
            if !index.is_dir(e) {
                on_disk.insert(path.clone(), index.on_disk(e));
            }
            indexed.insert(path);
        }
    });

    // Compare below the folder, so its own spelling does not matter.
    let below = |p: &String| p[folder_text.len()..].to_owned();
    let walked_below: HashSet<String> = walked.iter().map(below).collect();
    let indexed_below: HashSet<String> = indexed.iter().map(below).collect();
    let (mut missing, mut gone) = (Vec::new(), 0);
    for name in walked_below.difference(&indexed_below) {
        let path = format!("{folder_text}{name}");
        let not_found = |e: io::Error| e.kind() == io::ErrorKind::NotFound;
        if fs::symlink_metadata(&path).is_err_and(not_found) {
            gone += 1;
        } else {
            missing.push(path);
        }
    }
    let extra: Vec<_> = indexed_below.difference(&walked_below).collect();

    println!(
        "\nWalk: {} entries, {unreadable} unreadable folders",
        walked.len()
    );
    println!("Index: {} entries below the folder", indexed.len());
    println!(
        "In both: {}",
        walked_below.intersection(&indexed_below).count()
    );
    println!("Vanished during the check: {gone}");
    println!("Missing from the index: {}", missing.len());
    missing.iter().take(10).for_each(|p| println!("  {p}"));
    println!(
        "Only in the index (unreadable folders, new files): {}",
        extra.len()
    );
    extra
        .iter()
        .take(10)
        .for_each(|p| println!("  {folder_text}{p}"));
    drop(index);
    compare_room(&on_disk);
    let mut wrong = Vec::new();
    let mut compared = 0;
    for (path, found) in &known {
        let Some(expected) = listed.get(path) else {
            continue;
        };
        compared += 1;
        if found == expected {
            continue;
        }
        // Folders list outdated details of files with several names, so the
        // file itself is asked before calling it wrong.
        if let Ok(data) = fs::symlink_metadata(path)
            && *found != details(&data)
        {
            let expected = details(&data);
            wrong.push(format!("{path}: {found:?} instead of {expected:?}"));
        }
    }
    println!("Date, size or hidden differ: {} of {compared}", wrong.len());
    wrong.iter().take(10).for_each(|p| println!("  {p}"));
    if missing.is_empty() {
        Ok(())
    } else {
        Err("the index is incomplete".into())
    }
}
