//! What a tab does with files: clipboard, renaming, deleting, taking back.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::ClientToScreen;

use super::{FolderTab, TabEvent, group_digits};
use crate::blockers;
use crate::change::{self, Blocked, Change, Outcome, Undo};
use crate::clipboard;
use crate::files;
use crate::rename::{self, Item, RenameEvent, RenameMany};
use crate::shell_items::native_window;
use crate::table::{self, Content};
use crate::windows_menu;

/// How many changes can be taken back.
const REMEMBER: usize = 20;
/// How many files are named before deleting them for good.
const NAMED: usize = 8;

/// What was changed, for taking it back. The same for all tabs.
#[derive(Default)]
pub struct Changes {
    done: Vec<(Undo, &'static str)>,
    /// How many are under way.
    running: usize,
    /// One is being taken back, and this many more are to follow.
    undoing: Option<usize>,
}

impl Changes {
    fn add(&mut self, undo: Undo, what: &'static str) {
        self.done.push((undo, what));
        if self.done.len() > REMEMBER {
            self.done.remove(0);
        }
    }
}

fn elements(count: usize) -> String {
    match count {
        1 => tr!("1 item", "1 Element").into(),
        n => trf!("{} items", "{} Elemente", group_digits(n)),
    }
}

/// Hits can contain a folder and also files in it, which then go with it.
fn outermost(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let all: HashSet<PathBuf> = paths.iter().cloned().collect();
    paths.retain(|path| !path.ancestors().skip(1).any(|above| all.contains(above)));
    paths
}

fn is_gone(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound)
}

impl FolderTab {
    fn selected_paths(&self, cx: &App) -> Vec<PathBuf> {
        match self.map() {
            Some(map) => map
                .read(cx)
                .selected()
                .map(|(path, _)| path)
                .into_iter()
                .collect(),
            None => table::selected_paths(self.table.read(cx), cx),
        }
    }

    pub fn copy_files(&mut self, cut: bool, cx: &mut Context<Self>) {
        let paths = self.selected_paths(cx);
        if paths.is_empty() {
            return;
        }
        let count = elements(paths.len());
        self.clear_message();
        match clipboard::write(&clipboard::Files { paths, cut }) {
            Ok(()) if cut => {
                self.notice = Some(trf!("{count} cut", "{count} ausgeschnitten").into())
            }
            Ok(()) => {
                self.notice =
                    Some(trf!("{count} on the clipboard", "{count} in der Zwischenablage").into())
            }
            Err(e) => {
                self.problem = Some(
                    trf!(
                        "Clipboard not available: {e}",
                        "Zwischenablage nicht verfügbar: {e}"
                    )
                    .into(),
                )
            }
        }
        cx.notify();
    }

    pub fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.location.path().map(ToOwned::to_owned) else {
            return;
        };
        let Some(files) = clipboard::read() else {
            self.clear_message();
            self.problem = Some(
                tr!(
                    "There are no files on the clipboard.",
                    "In der Zwischenablage sind keine Dateien."
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let items = files.paths.clone();
        if files.cut {
            self.change(Change::Move { items, folder }, Some(files), window, cx);
        } else {
            self.change(Change::Copy { items, folder }, None, window, cx);
        }
    }

    pub fn recycle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.selected_paths(cx);
        if !items.is_empty() {
            self.change(Change::Recycle(items), None, window, cx);
        }
    }

    /// Asks first, as there is no way back.
    pub fn delete_forever(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Exactly these, whatever is selected by the time of the answer.
        let items = self.selected_paths(cx);
        if items.is_empty() {
            return;
        }
        let question = trf!(
            "Permanently delete {}?",
            "{} endgültig löschen?",
            elements(items.len())
        );
        let names = items.iter().take(NAMED);
        let hits = self.location.has_hits() || self.map().is_some();
        let names = names.map(|path| match path.file_name() {
            // Several hits may have the same name.
            Some(name) if !hits => name.to_string_lossy(),
            _ => path.to_string_lossy(),
        });
        let mut detail = names.collect::<Vec<_>>().join("\n");
        if items.len() > NAMED {
            detail += &trf!(
                "\nand {} more",
                "\nund {} weitere",
                group_digits(items.len() - NAMED)
            );
        }
        detail += tr!(
            "\n\nThis cannot be undone.",
            "\n\nDas lässt sich nicht rückgängig machen."
        );
        // The first is chosen by Enter.
        let answers = [
            PromptButton::cancel(tr!("Cancel", "Abbrechen")),
            PromptButton::new(tr!("Delete permanently", "Endgültig löschen")),
        ];
        let level = PromptLevel::Warning;
        let answer = window.prompt(level, &question, Some(&detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.change(Change::Delete(items), None, window, cx);
                });
            }
        })
        .detach();
    }

    pub fn new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(folder) = self.location.path().map(ToOwned::to_owned) {
            // It gets its name in the list.
            self.show_map(false, window, cx);
            self.change(Change::NewFolder(folder), None, window, cx);
        }
    }

    /// `moved` is taken off the clipboard when done.
    pub fn change(
        &mut self,
        change: Change,
        moved: Option<clipboard::Files>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_message();
        cx.notify();
        let what = match &change {
            Change::Copy { .. } => tr!("copied", "kopiert"),
            Change::Move { .. } => tr!("moved", "verschoben"),
            Change::Recycle(_) => tr!("moved to the Recycle Bin", "in den Papierkorb gelegt"),
            Change::Delete(_) => tr!("permanently deleted", "endgültig gelöscht"),
            Change::Rename(_) => tr!("renamed", "umbenannt"),
            Change::NewFolder(_) => tr!("created", "angelegt"),
        };
        let is_new = matches!(change, Change::NewFolder(_));
        let change = match change {
            Change::Move { items, folder } => Change::Move {
                items: outermost(items),
                folder,
            },
            Change::Recycle(items) => Change::Recycle(outermost(items)),
            Change::Delete(items) => Change::Delete(outermost(items)),
            other => other,
        };
        // A folder is read again afterwards, hits are adjusted.
        let hits = self.location.has_hits();
        let (touched, mut renamed) = match &change {
            Change::Move { items, .. } | Change::Recycle(items) | Change::Delete(items) if hits => {
                (items.clone(), Vec::new())
            }
            Change::Rename(files) if hits => {
                let names = files.iter();
                let names = names.map(|(old, new)| (old.clone(), old.with_file_name(new)));
                (Vec::new(), names.collect())
            }
            _ => Default::default(),
        };
        let work = move || {
            let outcome = change::run(change);
            let gone: Vec<_> = touched.into_iter().filter(|path| is_gone(path)).collect();
            (outcome, gone)
        };
        let work = change::in_background(work, cx);
        let changes = self.changes.clone();
        changes.update(cx, |changes, _| changes.running += 1);
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let (mut outcome, gone) = done.unwrap_or_else(|| (crashed(), Vec::new()));
            renamed.retain(|(_, new)| outcome.results.contains(new));
            // Also when the tab has been closed since.
            changes.update(cx, |changes, _| {
                changes.running -= 1;
                if let Some(undo) = outcome.undo.take() {
                    changes.add(undo, what);
                }
            });
            if let (Some(files), None) = (moved, &outcome.problem) {
                clipboard::clear(&files);
            }
            let _ = this.update_in(cx, |this, _, cx| {
                this.changed(outcome, what, is_new, cx);
                this.hits_changed(&gone, &renamed, cx);
            });
        })
        .detach();
    }

    /// Takes back the last change, wherever it was made.
    pub fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_message();
        cx.notify();
        let next = self.changes.update(cx, |changes, _| {
            if changes.running > 0 {
                // Otherwise an older change would be taken back by mistake.
                return Err(tr!(
                    "Undo has to wait until the current action is done",
                    "Rückgängig geht erst, wenn die laufende Aktion fertig ist"
                ));
            }
            // One after the other, as each builds on the one before.
            if let Some(waiting) = &mut changes.undoing {
                *waiting += 1;
                return Ok(None);
            }
            let next = changes
                .done
                .pop()
                .ok_or(tr!("Nothing to undo", "Nichts rückgängig zu machen"))?;
            changes.undoing = Some(0);
            Ok(Some(next))
        });
        let (undo, what) = match next {
            Ok(Some(next)) => next,
            Ok(None) => return,
            Err(notice) => {
                self.notice = Some(notice.into());
                return;
            }
        };
        let work = change::in_background(move || change::take_back(undo), cx);
        let changes = self.changes.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await.unwrap_or_else(|| Ok(crashed()));
            let done = done.map_err(|Blocked { reason, retry }| {
                if let Some(undo) = retry {
                    changes.update(cx, |changes, _| changes.add(undo, what));
                }
                reason
            });
            let waiting = changes.update(cx, |changes, _| changes.undoing.take());
            let _ = this.update_in(cx, |this, window, cx| {
                let went_well = matches!(&done, Ok(outcome) if outcome.problem.is_none());
                match done {
                    Ok(outcome) => {
                        this.changed(
                            outcome,
                            &trf!("{what} (undone)", "{what} (rückgängig gemacht)"),
                            false,
                            cx,
                        );
                        if this.location.has_hits() {
                            this.search_later(cx);
                        }
                    }
                    Err(reason) => this.problem = Some(reason.into()),
                }
                cx.notify();
                if let (true, Some(waiting @ 1..)) = (went_well, waiting) {
                    this.undo(window, cx);
                    this.changes.update(cx, |changes, _| {
                        if let Some(still) = &mut changes.undoing {
                            *still += waiting - 1;
                        }
                    });
                }
            });
        })
        .detach();
    }

    /// Shows what happened and selects the files it happened to.
    fn changed(&mut self, outcome: Outcome, what: &str, is_new: bool, cx: &mut Context<Self>) {
        if outcome.count > 0 && !is_new {
            let count = elements(outcome.count);
            self.notice = Some(format!("{count} {what}").into());
        }
        self.problem = outcome.problem.map(Into::into);
        cx.emit(TabEvent::Changed);
        cx.notify();
        let Some(folder) = self.location.path().map(ToOwned::to_owned) else {
            return;
        };
        self.reload_map(true, cx);
        let here = outcome.results.iter();
        let here = here.filter(|path| path.parent() == Some(&folder));
        let names: Vec<OsString> = here
            .filter_map(|path| path.file_name().map(OsStr::to_owned))
            .collect();
        if is_new {
            self.name_next = names.first().cloned();
        }
        self.reveal = !names.is_empty();
        self.start_load(folder, (!names.is_empty()).then_some(names), false, cx);
    }

    /// Once the folder has been read again.
    pub fn listed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        if let (Content::Folder(listing), Some((name, _))) =
            (&table.delegate().content, &table.delegate().renaming)
            && listing.position(name).is_none()
        {
            self.end_rename(cx);
            self.focus(window, cx);
        }
        if let Some(name) = self.name_next.take()
            && self.selected_names(cx) == [name]
        {
            self.rename(window, cx);
        }
    }

    /// Lets the selected file be renamed in place.
    pub fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.map().is_some() {
            return;
        }
        let Content::Folder(listing) = &self.table.read(cx).delegate().content else {
            return;
        };
        let names = self.selected_names(cx);
        let row = names.last().and_then(|name| listing.position(name));
        let Some(is_dir) = row.map(|row| listing.entries[row].is_dir) else {
            return;
        };
        self.clear_message();
        self.close_preview(cx);
        let [name] = &names[..] else {
            if self.location.has_hits() {
                self.notice = Some(
                    tr!(
                        "Search results can only be renamed one at a time.",
                        "Treffer lassen sich nur einzeln umbenennen."
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
            self.rename_many(window, cx);
            return;
        };
        let Some(text) = files::label(name).to_str() else {
            self.problem = Some(invalid_name().into());
            return;
        };
        let end = rename::ending(text, is_dir);
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned()));
        self.renaming = Some(
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.finish_rename(true, window, cx),
                InputEvent::Blur => this.finish_rename(false, window, cx),
                _ => {}
            }),
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.set_selected_range(0..end, cx);
        });
        self.table.update(cx, |table, cx| {
            table.delegate_mut().renaming = Some((names[0].clone(), input));
            if let Some(row) = row {
                table::scroll_to(table, row, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Opens the view for renaming all selected files.
    fn rename_many(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let table = self.table.read(cx);
        let Content::Folder(listing) = &table.delegate().content else {
            return;
        };
        // Numbered in the order of the list.
        let rows = table.selected_rows(cx);
        let items = rows.iter().map(|&row| {
            let entry = &listing.entries[row];
            let name = entry.name.to_str()?.to_owned();
            let is_dir = entry.is_dir;
            Some(Item { name, is_dir })
        });
        let Some(items) = items.collect::<Option<Vec<_>>>() else {
            self.problem = Some(invalid_name().into());
            return;
        };
        let mut others = listing.lower_names();
        for item in &items {
            others.remove(&item.name.to_lowercase());
        }
        let view = cx.new(|cx| RenameMany::new(items, others, window, cx));
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.close_rename_many(window, cx);
            if let (RenameEvent::Rename(names), Some(folder)) = (event, this.location.path()) {
                let names = names.iter();
                let files = names.map(|(old, new)| (folder.join(old), new.into()));
                this.change(Change::Rename(files.collect()), None, window, cx);
            }
        });
        self.rename_many = Some((view, events));
        cx.notify();
    }

    fn close_rename_many(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_many = None;
        self.focus(window, cx);
        cx.notify();
    }

    /// Shows what other programs offer for the selected files.
    pub fn show_windows_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths(cx);
        let Some(native) = native_window(window).filter(|_| !paths.is_empty()) else {
            return;
        };
        let mouse = window
            .mouse_position()
            .map(|p| p.as_f32() * window.scale_factor());
        let mut at = POINT {
            x: mouse.x as i32,
            y: mouse.y as i32,
        };
        // SAFETY: a valid window and pointer.
        let _ = unsafe { ClientToScreen(native, &mut at) };
        self.clear_message();
        let loading = tr!("Loading the Windows menu …", "Windows-Menü wird geladen …");
        self.notice = Some(loading.into());
        cx.notify();
        let work = cx
            .background_executor()
            .spawn(async move { windows_menu::show(&paths, (at.x, at.y)) });
        cx.spawn(async move |this, cx| {
            let shown = work.await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .notice
                    .as_ref()
                    .is_some_and(|notice| *notice == loading)
                {
                    this.notice = None;
                }
                if let Err(problem) = shown {
                    this.problem = Some(problem.into());
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Finds out which programs have the selected files open.
    pub fn show_blockers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.selected_paths(cx);
        let subject = match &paths[..] {
            [] => return,
            [path] => trf!(
                "“{}”",
                "„{}“",
                path.file_name().unwrap_or_default().display()
            ),
            paths => elements(paths.len()),
        };
        self.clear_message();
        self.notice = Some(tr!("Looking for programs …", "Suche nach Programmen …").into());
        cx.notify();
        let work = change::in_background(move || blockers::who_uses(&paths), cx);
        cx.spawn_in(window, async move |this, cx| {
            let found = work.await.unwrap_or_else(|| Err(crash().into()));
            let answer = this.update_in(cx, |this, window, cx| {
                this.clear_message();
                cx.notify();
                let found = match found {
                    Ok(found) => found,
                    Err(problem) => {
                        this.problem = Some(problem.into());
                        return None;
                    }
                };
                let programs = found.programs.iter();
                let programs = programs
                    .map(|(name, id)| trf!("{name} (process {id})", "{name} (Prozess {id})"));
                let mut detail = programs.collect::<Vec<_>>().join("\n");
                let title = if detail.is_empty() {
                    detail += tr!(
                        "Programs that only have the folder itself open are not recognized, \
                               for example a terminal in it.",
                        "Nicht erkannt werden Programme, die nur den Ordner selbst offen \
                               haben, zum Beispiel ein Terminal darin."
                    );
                    trf!(
                        "No program found that is using {subject}",
                        "Kein Programm gefunden, das {subject} benutzt"
                    )
                } else {
                    trf!("Programs using {subject}:", "{subject} wird benutzt von:")
                };
                if found.incomplete {
                    detail += tr!(
                        "\n\nOnly the first 5,000 files were checked.",
                        "\n\nEs wurden nur die ersten 5.000 Dateien geprüft."
                    );
                }
                // Only a cancel button lets Escape close it.
                let answers = [PromptButton::cancel(tr!("Close", "Schließen"))];
                let level = PromptLevel::Info;
                Some(window.prompt(level, &title, Some(&detail), &answers, cx))
            });
            // The message closes as soon as nobody waits for the answer.
            if let Ok(Some(answer)) = answer {
                let _ = answer.await;
            }
        })
        .detach();
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub(super) fn end_rename(&mut self, cx: &mut Context<Self>) -> Option<(OsString, String)> {
        self.renaming = None;
        cx.notify();
        self.table.update(cx, |table, cx| {
            let (name, input) = table.delegate_mut().renaming.take()?;
            cx.notify();
            Some((name, input.read(cx).value().to_string()))
        })
    }

    pub fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rename_many = None;
        self.end_rename(cx);
        self.clear_message();
        self.focus(window, cx);
    }

    /// By Enter, a name that does not work can be corrected.
    fn finish_rename(&mut self, by_enter: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_message();
        cx.notify();
        let renaming = &self.table.read(cx).delegate().renaming;
        let Some((_, input)) = renaming else {
            return;
        };
        if let Err(reason) = change::check_name(&input.read(cx).value()) {
            self.problem = Some(reason.into());
            if by_enter {
                return;
            }
            self.end_rename(cx);
            return;
        }
        let Some((old, new)) = self.end_rename(cx) else {
            return;
        };
        if by_enter {
            self.focus(window, cx);
        }
        let item = self.table.read(cx).delegate().path_of(&old);
        if let (true, Some(item)) = (*files::label(&old) != *new, item) {
            self.change(Change::Rename(vec![(item, new.into())]), None, window, cx);
        }
    }
}

fn invalid_name() -> &'static str {
    tr!(
        "This name contains invalid characters.",
        "Dieser Name enthält ungültige Zeichen."
    )
}

fn crash() -> &'static str {
    tr!(
        "The action ended unexpectedly.",
        "Die Aktion ist unerwartet abgebrochen."
    )
}

fn crashed() -> Outcome {
    Outcome {
        problem: Some(crash().into()),
        ..Outcome::default()
    }
}
