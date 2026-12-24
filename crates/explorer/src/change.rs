//! Copying, moving, renaming and deleting files, and taking that back.
//!
//! Windows does the work, with its own progress, conflict dialogs, recycle bin
//! and request for admin rights. Here it is only decided what goes where, and
//! remembered what happened.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Condvar, Mutex, PoisonError};

use gpui_kit::{App, Task};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FILEOPERATION_FLAGS, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION,
    FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_RECYCLEONDELETE, FOFX_SHOWELEVATIONPROMPT, FileOperation,
    IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
};
use windows::core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;

const ALREADY_EXISTS: HRESULT = HRESULT(0x8007_00B7_u32 as i32);

#[derive(Clone, Debug)]
pub enum Change {
    Copy {
        items: Vec<PathBuf>,
        folder: PathBuf,
    },
    Move {
        items: Vec<PathBuf>,
        folder: PathBuf,
    },
    Recycle(Vec<PathBuf>),
    /// Without a way back. Has to be confirmed before.
    Delete(Vec<PathBuf>),
    /// Files with their new names.
    Rename(Vec<(PathBuf, OsString)>),
    /// Creates a folder in this one.
    NewFolder(PathBuf),
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// Where the files are now. Empty for deleted ones.
    pub results: Vec<PathBuf>,
    /// How many files and folders were changed.
    pub count: usize,
    pub undo: Option<Undo>,
    pub problem: Option<String>,
}

impl Outcome {
    fn refused(problem: impl Into<String>) -> Self {
        Self {
            problem: Some(problem.into()),
            ..Self::default()
        }
    }
}

/// What it takes to take a change back.
#[derive(Debug, Default)]
pub struct Undo {
    steps: Vec<Step>,
    /// Why there is no way back, if so.
    lost: Option<&'static str>,
}

#[derive(Debug)]
enum Step {
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    /// `bin` is where it lies in the recycle bin.
    Recycled {
        from: PathBuf,
        bin: PathBuf,
    },
    Created {
        path: PathBuf,
        state: u64,
    },
}

/// Why a change cannot be taken back.
#[derive(Debug)]
pub struct Blocked {
    pub reason: String,
    /// Comes back when this can be solved, like a name in use.
    pub retry: Option<Undo>,
}

static RUNNING: Mutex<usize> = Mutex::new(0);
static FINISHED: Condvar = Condvar::new();

struct Running;

impl Running {
    fn new() -> Self {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        FINISHED.notify_all();
    }
}

/// Lets changes finish after the window has been closed.
pub fn wait_until_finished() {
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    let _finished = FINISHED.wait_while(running, |running| *running > 0);
}

/// Works on a thread of its own, which goes on without the window.
/// `None` if it crashed.
pub fn in_background<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    cx: &App,
) -> Task<Option<T>> {
    if cfg!(test) {
        // Where the clock of the tests waits for it.
        return cx.background_executor().spawn(async { Some(work()) });
    }
    let running = Running::new();
    let (done, result) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        let _running = running;
        let _ = done.send(work());
    });
    cx.background_executor().spawn(async { result.await.ok() })
}

/// Whether there is something at this path, without following links.
fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    a == b || lower(a) == lower(b)
}

/// Why Windows would not take this as a name.
pub fn check_name(name: &str) -> std::result::Result<(), &'static str> {
    if name.trim().is_empty() {
        Err(tr!(
            "The name must not be empty.",
            "Der Name darf nicht leer sein."
        ))
    } else if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(char::is_control)
    {
        Err(tr!(
            "Names cannot contain these characters: \\ / : * ? \" < > |",
            "Diese Zeichen gehen in Namen nicht: \\ / : * ? \" < > |"
        ))
    } else if name.ends_with(['.', ' ']) {
        Err(tr!(
            "A name must not end with a period or a space.",
            "Ein Name darf nicht mit Punkt oder Leerzeichen enden."
        ))
    } else {
        Ok(())
    }
}

/// In which order files can be renamed so that every new name is free by then,
/// like the last one first when all numbers go up by one. Takes old and new
/// names in lower case. `None` if names are swapped in a circle.
pub fn rename_order(names: &[(String, String)]) -> Option<Vec<usize>> {
    let old: HashMap<&str, usize> = names.iter().map(|n| n.0.as_str()).zip(0..).collect();
    // The file that has to go first, as it still has the name.
    let before = |index: usize| {
        let other = old.get(names[index].1.as_str()).copied();
        other.filter(|&other| other != index)
    };
    let mut order = Vec::with_capacity(names.len());
    let mut done = vec![false; names.len()];
    for start in 0..names.len() {
        let mut chain = Vec::new();
        let mut next = Some(start).filter(|&start| !done[start]);
        while let Some(index) = next {
            if chain.len() > names.len() {
                return None;
            }
            chain.push(index);
            next = before(index).filter(|&index| !done[index]);
        }
        for index in chain.into_iter().rev() {
            done[index] = true;
            order.push(index);
        }
    }
    Some(order)
}

/// Sorts files to be renamed, or says why that does not work.
fn plan_rename(
    files: Vec<(PathBuf, OsString)>,
) -> std::result::Result<Vec<(PathBuf, OsString)>, String> {
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    let targets = files.iter().map(|(item, name)| item.with_file_name(name));
    let names: Vec<_> = files
        .iter()
        .map(|(item, _)| lower(item))
        .zip(targets)
        .collect();
    let old: HashSet<&str> = names.iter().map(|(old, _)| old.as_str()).collect();
    let mut taken = HashSet::new();
    for ((_, target), (_, name)) in names.iter().zip(&files) {
        check_name(&name.to_string_lossy())?;
        let name = name.display();
        if !taken.insert(lower(target)) {
            return Err(trf!(
                "“{name}” would exist more than once.",
                "„{name}“ käme mehrfach vor."
            ));
        }
        if !old.contains(lower(target).as_str()) && exists(target) {
            return Err(trf!(
                "“{name}” already exists here.",
                "„{name}“ gibt es hier schon."
            ));
        }
    }
    let names: Vec<_> = names
        .iter()
        .map(|(old, new)| (old.clone(), lower(new)))
        .collect();
    let order = rename_order(&names).ok_or(tr!(
        "Names cannot be swapped in a circle.",
        "Namen lassen sich nicht im Kreis tauschen."
    ))?;
    let mut files: Vec<_> = files.into_iter().map(Some).collect();
    Ok(order
        .into_iter()
        .filter_map(|index| files[index].take())
        .collect())
}

/// Carries out a change. Takes as long as Windows needs, dialogs included.
pub fn run(change: Change) -> Outcome {
    let renamed: Vec<PathBuf> = match &change {
        Change::Rename(files) => files.iter().map(|(item, _)| item.clone()).collect(),
        _ => Vec::new(),
    };
    let (items, folder) = match &change {
        Change::Copy { items, folder } | Change::Move { items, folder } => (&items[..], folder),
        Change::Recycle(items) | Change::Delete(items) => (&items[..], &PathBuf::new()),
        Change::Rename(_) => (&renamed[..], &PathBuf::new()),
        Change::NewFolder(folder) => (&[][..], folder),
    };
    items.iter().for_each(|item| only_test_folders(item));
    if !folder.as_os_str().is_empty() {
        only_test_folders(folder);
    }
    if items.iter().any(|item| item.file_name().is_none()) {
        return Outcome::refused(tr!(
            "This does not work with drives.",
            "Das geht mit Laufwerken nicht."
        ));
    }
    if let Some(gone) = items.iter().find(|item| !exists(item)) {
        let name = gone.file_name().unwrap_or_default().display();
        return Outcome::refused(trf!(
            "“{name}” no longer exists.",
            "„{name}“ ist nicht mehr vorhanden."
        ));
    }
    // Replacing something cannot be taken back.
    let mut occupied = Vec::new();
    match &change {
        Change::Copy { .. } | Change::Move { .. } => {
            let inside = |item: &&PathBuf| folder.ancestors().any(|f| same_path(f, item));
            if items.iter().any(|item| inside(&item)) {
                return Outcome::refused(tr!(
                    "A folder does not fit into itself.",
                    "Ein Ordner passt nicht in sich selbst."
                ));
            }
            let here = |item: &PathBuf| item.parent().is_some_and(|p| same_path(p, folder));
            if matches!(change, Change::Move { .. }) && items.iter().any(here) {
                return Outcome::refused(tr!(
                    "This is already in that folder.",
                    "Das liegt schon in diesem Ordner."
                ));
            }
            let target = |item: &PathBuf| folder.join(item.file_name().unwrap_or_default());
            occupied.extend(items.iter().map(target).filter(|path| exists(path)));
        }
        _ => {}
    }
    let change = match change {
        Change::Rename(files) => match plan_rename(files) {
            Ok(files) => Change::Rename(files),
            Err(reason) => return Outcome::refused(reason),
        },
        change => change,
    };
    crate::shell::with_com(|| carry_out(&change, &occupied))
        .unwrap_or_else(|error| Outcome::refused(explain(&error)))
}

fn carry_out(change: &Change, occupied: &[PathBuf]) -> Result<Outcome> {
    let mut flags = FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING;
    match change {
        Change::Delete(_) => flags = FOF_NOCONFIRMATION,
        Change::Copy { items, folder } => {
            // A copy next to the original gets a name of its own.
            let here = |item: &PathBuf| item.parent().is_some_and(|p| same_path(p, folder));
            if items.iter().any(here) {
                flags |= FOF_RENAMEONCOLLISION;
            }
        }
        _ => {}
    }
    let operation = Operation::new(flags)?;
    let mut sources = Vec::new();
    // SAFETY: valid objects and strings that outlive the calls.
    unsafe {
        let ops = &operation.ops;
        let mut source = |path: &Path| -> Result<IShellItem> {
            let item = shell_item(path)?;
            sources.push(path_of(&item).unwrap_or_else(|| path.into()));
            Ok(item)
        };
        match change {
            Change::Copy { items, folder } => {
                let folder = shell_item(folder)?;
                for item in items {
                    ops.CopyItem(&source(item)?, &folder, None, None)?;
                }
            }
            Change::Move { items, folder } => {
                let folder = shell_item(folder)?;
                for item in items {
                    ops.MoveItem(&source(item)?, &folder, None, None)?;
                }
            }
            Change::Recycle(items) | Change::Delete(items) => {
                for item in items {
                    ops.DeleteItem(&source(item)?, None)?;
                }
            }
            Change::Rename(files) => {
                for (item, name) in files {
                    ops.RenameItem(&source(item)?, &HSTRING::from(name.as_os_str()), None)?;
                }
            }
            Change::NewFolder(folder) => {
                let plain = tr!("New folder", "Neuer Ordner");
                let numbered = (2..).map(|n| format!("{plain} ({n})"));
                let name = std::iter::once(plain.to_owned())
                    .chain(numbered)
                    .find(|name| !exists(&folder.join(name)))
                    .unwrap_or_default();
                let folder = shell_item(folder)?;
                let name = HSTRING::from(name);
                ops.NewItem(&folder, FILE_ATTRIBUTE_DIRECTORY, &name, None, None)?;
            }
        }
    }
    let problem = operation.perform();

    let mut undo = Undo::default();
    let mut outcome = Outcome {
        problem,
        ..Outcome::default()
    };
    for event in operation.events.take() {
        // Windows also reports what happens within folders.
        let asked = |source: &PathBuf| sources.iter().any(|s| same_path(s, source));
        if !event.source.as_ref().is_none_or(asked) {
            continue;
        }
        if event.result.is_err() {
            let error = || explain(&event.result.into());
            outcome.problem.get_or_insert_with(error);
            continue;
        }
        let (source, new) = (event.source, event.new);
        if let Some(path) = &new
            && occupied.iter().any(|o| same_path(o, path))
        {
            undo.lost = Some(tr!(
                "Something was replaced. That cannot be undone.",
                "Dabei wurde etwas ersetzt. Das lässt sich nicht rückgängig machen."
            ));
        }
        match (change, source, new) {
            (Change::Delete(_), ..) => {
                undo.lost = Some(tr!(
                    "What was permanently deleted cannot be restored.",
                    "Endgültig Gelöschtes lässt sich nicht zurückholen."
                ));
            }
            (Change::Recycle(_), Some(from), Some(bin)) => {
                undo.steps.push(Step::Recycled { from, bin });
            }
            (Change::Recycle(_), ..) => {
                undo.lost = Some(tr!(
                    "That did not go to the Recycle Bin and cannot be restored.",
                    "Das lag nicht im Papierkorb und lässt sich nicht zurückholen."
                ));
            }
            (Change::Move { .. } | Change::Rename(_), Some(from), Some(to)) => {
                outcome.results.push(to.clone());
                undo.steps.push(Step::Moved { from, to });
            }
            (Change::Copy { .. } | Change::NewFolder(_), _, Some(path)) => {
                outcome.results.push(path.clone());
                let state = state_of(&path);
                undo.steps.push(Step::Created { path, state });
            }
            // Skipped in a dialog.
            _ => continue,
        }
        outcome.count += 1;
    }
    outcome.undo = (outcome.count > 0).then_some(undo);
    Ok(outcome)
}

/// Takes a change back completely, or leaves everything as it is.
pub fn take_back(undo: Undo) -> std::result::Result<Outcome, Blocked> {
    if let Some(reason) = undo.lost {
        return Err(Blocked {
            reason: reason.into(),
            retry: None,
        });
    }
    // They become free on the way.
    let leaving: HashSet<String> = undo
        .steps
        .iter()
        .filter_map(|step| match step {
            Step::Moved { to, .. } => Some(to.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let stays =
        |path: &Path| exists(path) && !leaving.contains(&path.to_string_lossy().to_lowercase());
    for step in &undo.steps {
        let name = |path: &Path| path.file_name().unwrap_or_default().display().to_string();
        let (now, before) = match step {
            Step::Moved { from, to } => (to, Some(from)),
            Step::Recycled { from, bin, .. } => (bin, Some(from)),
            Step::Created { path, .. } => (path, None),
        };
        if let Some(before) = before {
            only_test_folders(before);
        }
        let reason = match (step, before) {
            (Step::Recycled { from, .. }, _) if !exists(now) => {
                trf!(
                    "“{}” is no longer in the Recycle Bin.",
                    "„{}“ ist nicht mehr im Papierkorb.",
                    name(from)
                )
            }
            _ if !exists(now) => trf!(
                "“{}” is no longer there.",
                "„{}“ ist nicht mehr da.",
                name(now)
            ),
            (Step::Created { path, state }, _) if state_of(path) != *state => {
                trf!(
                    "“{}” has been changed since.",
                    "„{}“ wurde seitdem geändert.",
                    name(path)
                )
            }
            (_, Some(before)) if stays(before) => {
                let reason = trf!(
                    "The name “{}” is already taken there again.",
                    "Den Namen „{}“ gibt es dort schon wieder.",
                    name(before)
                );
                let retry = Some(undo);
                return Err(Blocked { reason, retry });
            }
            (_, Some(before)) if !before.parent().is_some_and(exists) => {
                let reason = trf!(
                    "The folder that “{}” was in is missing.",
                    "Der alte Ordner von „{}“ fehlt.",
                    name(before)
                );
                let retry = Some(undo);
                return Err(Blocked { reason, retry });
            }
            _ => continue,
        };
        return Err(Blocked {
            reason: trf!("Not undone: {reason}", "Nicht rückgängig gemacht: {reason}"),
            retry: None,
        });
    }
    let refused = |error: windows::core::Error| Outcome::refused(explain(&error));
    Ok(crate::shell::with_com(|| carry_back(&undo.steps)).unwrap_or_else(refused))
}

fn carry_back(steps: &[Step]) -> Result<Outcome> {
    let operation = Operation::new(FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING)?;
    let ops = &operation.ops;
    // Backwards, as a name may only be free since a later step.
    for step in steps.iter().rev() {
        // SAFETY: valid objects and strings that outlive the calls.
        unsafe {
            let (item, target) = match step {
                Step::Created { path, .. } => {
                    ops.DeleteItem(&shell_item(path)?, None)?;
                    continue;
                }
                Step::Moved { from, to } => (shell_item(to)?, from),
                Step::Recycled { from, bin } => (shell_item(bin)?, from),
            };
            let name = HSTRING::from(target.file_name().unwrap_or_default());
            let folder = target.parent().unwrap_or(target);
            match step {
                Step::Moved { to, .. } if to.parent().is_some_and(|p| same_path(p, folder)) => {
                    ops.RenameItem(&item, &name, None)?;
                }
                _ => ops.MoveItem(&item, &shell_item(folder)?, &name, None)?,
            }
        }
    }
    let mut problem = operation.perform();
    let mut results = Vec::new();
    let mut count = 0;
    for step in steps {
        let done = match step {
            Step::Moved { from, .. } | Step::Recycled { from, .. } => {
                let back = exists(from);
                results.extend(back.then(|| from.clone()));
                if let (true, Step::Recycled { bin, .. }) = (back, step) {
                    remove_note(bin, from);
                }
                back
            }
            Step::Created { path, .. } => !exists(path),
        };
        count += usize::from(done);
    }
    if count < steps.len() {
        problem.get_or_insert_with(|| {
            tr!(
                "Not everything could be undone.",
                "Nicht alles ließ sich rückgängig machen."
            )
            .into()
        });
    }
    Ok(Outcome {
        results,
        count,
        undo: None,
        problem,
    })
}

/// Tells whether a file or folder has been changed since.
fn state_of(path: &Path) -> u64 {
    fn add(path: &Path, hasher: &mut DefaultHasher) {
        let Ok(about) = path.symlink_metadata() else {
            return;
        };
        if !about.is_dir() {
            (about.file_size(), about.last_write_time()).hash(hasher);
            return;
        }
        let entries = std::fs::read_dir(path).into_iter().flatten().flatten();
        let mut names: Vec<_> = entries.map(|entry| entry.file_name()).collect();
        names.sort_unstable();
        for name in names {
            name.hash(hasher);
            add(&path.join(name), hasher);
        }
    }
    let mut hasher = DefaultHasher::new();
    add(path, &mut hasher);
    hasher.finish()
}

fn explain(error: &windows::core::Error) -> String {
    const CANCELLED: [HRESULT; 2] = [
        HRESULT(0x8027_0000_u32 as i32), // COPYENGINE_E_USER_CANCELLED
        HRESULT(0x8007_04C7_u32 as i32), // ERROR_CANCELLED
    ];
    let message = error.message();
    if CANCELLED.contains(&error.code()) {
        tr!("Canceled.", "Abgebrochen.").into()
    } else if message.is_empty() {
        trf!(
            "Windows could not do this (error {:#010X}).",
            "Windows konnte das nicht ausführen (Fehler {:#010X}).",
            error.code().0
        )
    } else {
        trf!(
            "Windows could not do this: {message}",
            "Windows konnte das nicht ausführen: {message}"
        )
    }
}

/// Where tests put their files. Its name may be shortened, as in
/// `C:\Users\RUNNER~1`, but Windows reports changed files with the long name.
pub fn temp_dir() -> PathBuf {
    let short = std::env::temp_dir();
    let long = short.canonicalize().unwrap_or(short);
    let plain = long.to_str().and_then(|long| long.strip_prefix(r"\\?\"));
    plain.map(PathBuf::from).unwrap_or(long)
}

/// Tests must never touch anything but their own files.
fn only_test_folders(path: &Path) {
    if cfg!(test) {
        let own = temp_dir().join("explorer-");
        let own = own.to_string_lossy().to_lowercase();
        let path = path.to_string_lossy().to_lowercase();
        assert!(path.starts_with(&own) && !path.contains(".."), "{path}");
    }
}

fn shell_item(path: &Path) -> Result<IShellItem> {
    // SAFETY: a NUL-terminated string that outlives the call.
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
}

fn path_of(item: &IShellItem) -> Option<PathBuf> {
    // SAFETY: Windows returns a NUL-terminated string that we have to free.
    unsafe {
        let text = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = OsString::from_wide(text.as_wide());
        CoTaskMemFree(Some(text.0.cast()));
        Some(path.into())
    }
}

/// Windows keeps a note about each file in the recycle bin next to it. It
/// stays behind when the file is moved out of there.
fn remove_note(bin: &Path, from: &Path) {
    let name = bin.file_name().unwrap_or_default().to_string_lossy();
    let Some(id) = name.strip_prefix("$R") else {
        return;
    };
    let note = bin.with_file_name(format!("$I{id}"));
    if !exists(bin) && note_names(&note, from) {
        let _ = std::fs::remove_file(note);
    }
}

/// Whether a note in the recycle bin is about a file from this path.
fn note_names(note: &Path, from: &Path) -> bool {
    let path: Vec<u8> = from
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    // Version, size, time and length of the path come first.
    std::fs::read(note).is_ok_and(|note| note.get(28..).is_some_and(|n| n.starts_with(&path)))
}

struct Operation {
    ops: IFileOperation,
    events: Rc<RefCell<Vec<Event>>>,
}

impl Operation {
    fn new(mut flags: FILEOPERATION_FLAGS) -> Result<Self> {
        flags |= if cfg!(test) {
            FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI
        } else {
            FOFX_SHOWELEVATIONPROMPT
        };
        if flags.contains(FOFX_RECYCLEONDELETE) {
            flags |= FOF_ALLOWUNDO;
        }
        let events = Rc::default();
        // SAFETY: COM is set up. The log lives as long as the operation.
        unsafe {
            let ops: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            ops.SetOperationFlags(flags)?;
            let log: IFileOperationProgressSink = Log(Rc::clone(&events)).into();
            ops.Advise(&log)?;
            Ok(Self { ops, events })
        }
    }

    /// What went wrong, if anything.
    fn perform(&self) -> Option<String> {
        // SAFETY: valid object on its own thread.
        unsafe {
            if let Err(error) = self.ops.PerformOperations() {
                return Some(explain(&error));
            }
            let aborted = self.ops.GetAnyOperationsAborted();
            let aborted = aborted.is_ok_and(|aborted| aborted.as_bool());
            aborted.then(|| tr!("Not everything was done.", "Nicht alles wurde ausgeführt.").into())
        }
    }
}

struct Event {
    source: Option<PathBuf>,
    new: Option<PathBuf>,
    result: HRESULT,
}

/// Writes down what Windows has done.
#[implement(IFileOperationProgressSink)]
struct Log(Rc<RefCell<Vec<Event>>>);

impl Log {
    fn add(&self, source: Option<&IShellItem>, new: Option<&IShellItem>, result: HRESULT) {
        let new = new.and_then(path_of);
        let source = source.and_then(path_of);
        let event = Event {
            source,
            new,
            result,
        };
        self.0.borrow_mut().push(event);
    }
}

#[rustfmt::skip]
#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Log_Impl {
    fn StartOperations(&self) -> Result<()> { Ok(()) }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> { Ok(()) }
    /// The last chance to keep a file from being replaced, for example when
    /// the one before could not be renamed. Stops everything after it, too.
    fn PreRenameItem(&self, _: u32, item: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        // SAFETY: Windows passes a NUL-terminated string.
        let name = OsString::from_wide(unsafe { name.as_wide() });
        if let Some(item) = item.as_ref().and_then(path_of) {
            let target = item.with_file_name(name);
            if exists(&target) && !same_path(&target, &item) {
                return Err(ALREADY_EXISTS.into());
            }
        }
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, item: Ref<IShellItem>, _: &PCWSTR, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.add(item.as_ref(), new.as_ref(), result);
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostMoveItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.add(item.as_ref(), new.as_ref(), result);
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostCopyItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.add(item.as_ref(), new.as_ref(), result);
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> { Ok(()) }
    fn PostDeleteItem(&self, _: u32, item: Ref<IShellItem>, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.add(item.as_ref(), new.as_ref(), result);
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> { Ok(()) }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, result: HRESULT, new: Ref<IShellItem>) -> Result<()> {
        self.add(None, new.as_ref(), result);
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> { Ok(()) }
    fn ResetTimer(&self) -> Result<()> { Ok(()) }
    fn PauseTimer(&self) -> Result<()> { Ok(()) }
    fn ResumeTimer(&self) -> Result<()> { Ok(()) }
}

/// Removes the folder of a test and what the test has left in the recycle bin.
#[cfg(test)]
pub fn empty_test_folder(folder: &Path) {
    use std::fs;
    only_test_folders(folder);
    let _ = fs::remove_dir_all(folder);
    // What the test has left in the recycle bin.
    let bin = Path::new(folder.ancestors().last().unwrap()).join("$Recycle.Bin");
    let users = fs::read_dir(bin).into_iter().flatten().flatten();
    let entries = users.flat_map(|user| fs::read_dir(user.path())).flatten();
    for note in entries.flatten().map(|entry| entry.path()) {
        let name = note.file_name().unwrap().to_string_lossy();
        if name.starts_with("$I") && note_names(&note, folder) {
            let file = note.with_file_name(name.replacen("$I", "$R", 1));
            let _ = fs::remove_dir_all(&file).or_else(|_| fs::remove_file(&file));
            let _ = fs::remove_file(&note);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Change, Outcome, Running, Step, check_name, exists, run, take_back, wait_until_finished,
    };
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = super::temp_dir().join(format!("explorer-{name}-{}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            super::empty_test_folder(&self.0);
        }
    }
    fn done(change: Change) -> Outcome {
        let outcome = run(change);
        assert_eq!(outcome.problem, None);
        outcome
    }

    fn text(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn brings_back_from_the_recycle_bin() {
        let folder = Folder::new("bin");
        let file = folder.file("Größe 1.txt", "one");
        folder.file("sub/deep/two.txt", "two");
        let sub = folder.0.join("sub");
        for _ in 0..3 {
            let outcome = done(Change::Recycle(vec![file.clone(), sub.clone()]));
            assert_eq!(outcome.count, 2);
            assert!(!exists(&file) && !exists(&sub));
            let undo = outcome.undo.unwrap();
            let bins = undo.steps.iter().map(|step| match step {
                Step::Recycled { bin, .. } => bin.clone(),
                other => panic!("{other:?}"),
            });
            let bins: Vec<_> = bins.collect();
            assert!(bins.iter().all(|bin| exists(bin)));
            let outcome = take_back(undo).unwrap();
            assert_eq!((outcome.problem, outcome.count), (None, 2));
            assert_eq!(text(&file), "one");
            assert_eq!(text(&sub.join("deep/two.txt")), "two");
            // Neither the files nor the notes about them stay in the bin.
            for bin in bins {
                let name = bin.file_name().unwrap().to_string_lossy();
                assert!(name.starts_with("$R"), "{name}");
                assert!(!exists(&bin));
                let note = bin.with_file_name(name.replacen("$R", "$I", 1));
                assert!(!exists(&note), "{}", note.display());
            }
        }
    }

    #[test]
    fn copies_and_moves_and_takes_it_back() {
        let folder = Folder::new("move");
        let (a, b) = (folder.file("a.txt", "a"), folder.file("b/inner.txt", "b"));
        let b = b.parent().unwrap().to_owned();
        let target = folder.0.join("target");
        fs::create_dir(&target).unwrap();

        let (items, to) = (vec![a.clone(), b.clone()], target.clone());
        let copied = done(Change::Copy {
            items: items.clone(),
            folder: to.clone(),
        });
        assert_eq!(copied.results, [target.join("a.txt"), target.join("b")]);
        assert_eq!(text(&target.join("b/inner.txt")), "b");
        take_back(copied.undo.unwrap()).unwrap();
        assert!(!exists(&target.join("a.txt")) && !exists(&target.join("b")));
        assert!(exists(&a) && exists(&b));

        let moved = done(Change::Move { items, folder: to });
        assert_eq!(moved.count, 2);
        assert!(!exists(&a) && !exists(&b));
        let back = take_back(moved.undo.unwrap()).unwrap();
        assert_eq!(back.results, [a.clone(), b.clone()]);
        assert_eq!(
            (text(&a), text(&b.join("inner.txt"))),
            ("a".into(), "b".into())
        );

        // Next to the original.
        let here = Change::Copy {
            items: vec![a.clone()],
            folder: folder.0.clone(),
        };
        let copy = done(here).results;
        assert_eq!(text(&copy[0]), "a");
        assert_ne!(copy[0], a);
    }

    #[test]
    fn renames_and_creates_folders() {
        let folder = Folder::new("rename");
        let a = folder.file("a.txt", "a");
        folder.file("b.txt", "b");
        let rename =
            |item: &Path, name: &str| run(Change::Rename(vec![(item.into(), name.into())]));
        let taken = rename(&a, "B.TXT");
        assert!(taken.problem.is_some() && taken.undo.is_none());
        assert_eq!(text(&folder.0.join("b.txt")), "b", "never replaced");
        for name in ["", "a/b", "a:b", "x.", "..", "x "] {
            assert!(rename(&a, name).problem.is_some(), "{name:?}");
        }
        assert!(check_name(".gitignore").is_ok());

        // Only the case differs.
        for name in ["A.txt", "ä neu.txt"] {
            let renamed = rename(&a, name);
            assert_eq!(renamed.results, [folder.0.join(name)]);
            take_back(renamed.undo.unwrap()).unwrap();
            let names = fs::read_dir(&folder.0)
                .unwrap()
                .map(|e| e.unwrap().file_name());
            assert!(names.into_iter().any(|n| n == "a.txt"));
        }

        let first = done(Change::NewFolder(folder.0.clone()));
        let second = done(Change::NewFolder(folder.0.clone()));
        assert_eq!(first.results, [folder.0.join("New folder")]);
        assert_eq!(second.results, [folder.0.join("New folder (2)")]);
        folder.file("New folder/used.txt", "x");
        let blocked = take_back(first.undo.unwrap()).unwrap_err();
        assert!(blocked.retry.is_none(), "it is in use now");
        take_back(second.undo.unwrap()).unwrap();
        assert!(exists(&first.results[0]) && !exists(&second.results[0]));
    }

    #[test]
    fn refuses_what_would_lose_files() {
        let folder = Folder::new("refuse");
        let (a, b) = (folder.file("a.txt", "a"), folder.file("b/a.txt", "old"));
        let b = b.parent().unwrap().to_owned();
        let into = |items: &[&PathBuf], folder: &Path| Change::Move {
            items: items.iter().map(|&p| p.clone()).collect(),
            folder: folder.into(),
        };
        assert!(run(into(&[&b], &b)).problem.is_some(), "into itself");
        assert!(
            run(into(&[&a], &folder.0)).problem.is_some(),
            "already there"
        );
        assert!(
            run(Change::Recycle(vec![folder.0.join("no")]))
                .problem
                .is_some()
        );

        // The old name is taken again: nothing happens, and it can be retried.
        let renamed = run(Change::Rename(vec![(a.clone(), "c.txt".into())]));
        folder.file("a.txt", "new");
        let blocked = take_back(renamed.undo.unwrap()).unwrap_err();
        assert_eq!(text(&a), "new");
        fs::remove_file(&a).unwrap();
        take_back(blocked.retry.unwrap()).unwrap();
        assert_eq!(text(&a), "a");

        // Replacing has no way back. Tests answer every dialog with yes.
        let moved = done(into(&[&a], &b));
        let blocked = take_back(moved.undo.unwrap()).unwrap_err();
        assert!(blocked.retry.is_none(), "{}", blocked.reason);
        assert_eq!(text(&b.join("a.txt")), "a");

        let deleted = done(Change::Delete(vec![b.clone()]));
        assert!(!exists(&b));
        assert!(
            take_back(deleted.undo.unwrap())
                .unwrap_err()
                .retry
                .is_none()
        );
    }

    #[test]
    fn waits_for_running_changes() {
        let running = Running::new();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker = std::thread::spawn({
            let done = done.clone();
            move || {
                let _running = running;
                std::thread::sleep(std::time::Duration::from_millis(100));
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        });
        wait_until_finished();
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        worker.join().unwrap();
    }
    #[test]
    #[should_panic(expected = "windows")]
    fn tests_stay_in_their_folders() {
        run(Change::Recycle(vec![
            r"C:\Windows\missing-explorer-test".into(),
        ]));
    }

    #[test]
    fn renames_many_without_losing_any() {
        let folder = Folder::new("many");
        let names = ["1.txt", "2.txt", "3.txt", "4.txt", "x.txt"];
        for name in names {
            folder.file(name, name);
        }
        let to = |pairs: &[(&str, &str)]| {
            let pairs = pairs.iter();
            let files = pairs.map(|(old, new)| (folder.0.join(old), new.into()));
            Change::Rename(files.collect())
        };
        let texts = || {
            let mut all: Vec<_> = fs::read_dir(&folder.0)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .map(|p| {
                    (
                        p.file_name().unwrap().to_str().unwrap().to_owned(),
                        text(&p),
                    )
                })
                .collect();
            all.sort();
            all
        };
        let before = texts();
        // Every new name but the last is still in use.
        let up = [
            ("1.txt", "2.txt"),
            ("2.txt", "3.txt"),
            ("3.txt", "4.txt"),
            ("4.txt", "5.txt"),
        ];
        let renamed = done(to(&up));
        assert_eq!(renamed.count, 4);
        for (old, new) in up {
            assert_eq!(text(&folder.0.join(new)), old);
        }
        let back = take_back(renamed.undo.unwrap()).unwrap();
        assert_eq!((back.problem, back.count), (None, 4));
        assert_eq!(texts(), before);

        for refused in [
            [("1.txt", "2.txt"), ("2.txt", "1.txt")],
            [("1.txt", "same.txt"), ("2.txt", "SAME.txt")],
            [("1.txt", "new.txt"), ("2.txt", "X.txt")],
            [("1.txt", "new.txt"), ("2.txt", "a?")],
        ] {
            let outcome = run(to(&refused));
            assert!(
                outcome.problem.is_some() && outcome.undo.is_none(),
                "{refused:?}"
            );
            assert_eq!(texts(), before, "{refused:?}");
        }

        // One in the middle cannot be renamed: what follows must not replace
        // it, and what was done can be taken back.
        let mut locked = fs::OpenOptions::new();
        locked.read(true).share_mode(1);
        let locked = locked.open(folder.0.join("3.txt")).unwrap();
        let outcome = run(to(&up));
        assert!(outcome.problem.is_some());
        let mut kept: Vec<_> = texts().into_iter().map(|(_, text)| text).collect();
        kept.sort();
        assert_eq!(kept, names);
        drop(locked);
        if let Some(undo) = outcome.undo {
            take_back(undo).unwrap();
        }
        assert_eq!(texts(), before);
    }
}
