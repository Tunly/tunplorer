//! Searching from a tab. Hits are shown in the list like the files of a folder.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _, h_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{FolderTab, TabEvent, group_digits};
use crate::content::{Found, Run, Skipped};
use crate::files::{Kinds, Listing};
use crate::history::{Location, Search, Visit};
use crate::search::Source;
use crate::table::{self, Content};

/// The index needs a moment to notice changes.
const AGAIN: Duration = Duration::from_secs(1);

/// How long to wait for more letters before files are read.
const TYPED: Duration = Duration::from_millis(300);
/// Shorter texts are in nearly every file.
const LETTERS: usize = 3;
/// How often files found so far are shown.
const NEWS: Duration = Duration::from_millis(100);

/// What is selected once the hits arrive.
pub enum Select {
    First,
    AsBefore,
    These(Vec<OsString>),
}

/// What the status bar says about the hits.
#[derive(Default)]
pub struct About {
    more: bool,
    reading: bool,
}

pub struct Searching {
    pub input: Entity<InputState>,
    _events: Subscription,
    select: Select,
    /// The text has changed while waiting for an answer.
    outdated: bool,
    /// The field is still in use since the text was changed.
    typing: bool,
    /// Asks once more after a while.
    later: Option<Task<()>>,
    about: About,
    /// The next text is looked for within files.
    inside: bool,
    /// The last search within files.
    pub run: Option<Arc<Run>>,
    /// Another window is in use, maybe a game loading from the same drive.
    in_background: bool,
}

fn hint(inside: bool) -> &'static str {
    if inside {
        tr!("Search in files", "In Dateien suchen")
    } else {
        tr!("Search (Ctrl+E)", "Suchen (Strg+E)")
    }
}

/// How the list of a search within files is doing.
struct News {
    kinds: Kinds,
    /// Until the first hit an earlier list stays.
    has_list: bool,
    /// It was not the same search before.
    fresh: bool,
    /// The first hit gets selected.
    first: bool,
    /// Get selected again once they are found.
    wanted: Vec<OsString>,
    /// Those that were.
    restored: Vec<OsString>,
}

/// How many files and folders were left out, and why.
fn left_out(skipped: Skipped) -> (usize, String) {
    let reasons = [
        (
            skipped.folders,
            tr!(
                "folders such as node_modules, target or .git",
                "Ordner wie node_modules, target oder .git"
            ),
        ),
        (
            skipped.not_text,
            tr!(
                "pictures, programs, archives and the like",
                "Bilder, Programme, Archive und Ähnliches"
            ),
        ),
        (
            skipped.too_large,
            tr!("files over 50 MB", "Dateien über 50 MB"),
        ),
        (
            skipped.in_cloud,
            tr!("files only in the cloud", "Dateien nur in der Cloud"),
        ),
        (skipped.unreadable, tr!("not readable", "nicht lesbar")),
    ];
    let count = reasons.iter().map(|(count, _)| count).sum();
    let lines = reasons.iter().filter(|(count, _)| *count > 0);
    let lines = lines.map(|&(count, what)| format!("{} {what}", group_digits(count)));
    (
        count,
        lines.collect::<Vec<_>>().join(
            "
",
        ),
    )
}

/// Ends a search within files as soon as nobody waits for it.
struct StopOnDrop(Arc<Run>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        // One that has ended was not stopped.
        if !self.0.is_done() {
            self.0.stop();
        }
    }
}

fn source(cx: &App) -> Source {
    cx.global::<Source>().clone()
}

impl Searching {
    pub fn new(window: &mut Window, cx: &mut Context<FolderTab>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint(false)));
        let events = cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Change => this.search_typed(window, cx),
            InputEvent::PressEnter { .. } => {
                this.search_now(cx);
                this.focus_list(window, cx);
            }
            InputEvent::Focus => {
                // Connects, so that the first letter does not have to wait.
                let source = source(cx);
                let connect = async move { drop(source.ask("")) };
                cx.background_executor().spawn(connect).detach();
            }
            // Nothing else gets selected behind the back of someone in the list.
            InputEvent::Blur => {
                this.searching.typing = false;
                let inside = this.location.is_inside();
                this.searching.set_inside(inside, window, cx);
            }
        });
        Self {
            input,
            _events: events,
            select: Select::First,
            outdated: false,
            typing: false,
            later: None,
            about: About::default(),
            inside: false,
            run: None,
            in_background: false,
        }
    }

    pub(super) fn set_in_background(&mut self, in_background: bool) {
        self.in_background = in_background;
        if let Some(run) = &self.run {
            run.set_gentle(in_background);
        }
    }

    fn set_inside(&mut self, inside: bool, window: &mut Window, cx: &mut Context<FolderTab>) {
        if std::mem::replace(&mut self.inside, inside) != inside {
            self.input.update(cx, |input, cx| {
                input.set_placeholder(hint(inside), window, cx)
            });
        }
    }

    /// Shows the text of the location that is open now.
    pub(super) fn follow(
        &mut self,
        location: &Location,
        window: &mut Window,
        cx: &mut Context<FolderTab>,
    ) {
        self.later = None;
        self.outdated = false;
        self.about = About::default();
        self.run = None;
        if location.search().is_some() || !self.typing {
            self.set_inside(location.is_inside(), window, cx);
        }
        let text = location.search().map_or("", |search| &search.text);
        self.input.update(cx, |input, cx| {
            // Setting it would move the cursor of someone typing.
            if input.value() != text {
                input.set_value(text.to_owned(), window, cx);
            }
        });
    }

    pub(super) fn status(&self, count: usize, recent: bool) -> String {
        let hits = match count {
            1 if recent => tr!("1 file", "1 Datei").into(),
            n if recent => trf!("{} files", "{} Dateien", group_digits(n)),
            1 => tr!("1 result", "1 Treffer").into(),
            n => trf!("{} results", "{} Treffer", group_digits(n)),
        };
        let more = if self.about.more && !recent {
            tr!(", there are more", ", es gibt mehr")
        } else {
            ""
        };
        let reading = if self.about.reading {
            tr!(
                " (drives are still being read)",
                " (Laufwerke werden noch eingelesen)"
            )
        } else {
            ""
        };
        format!("{hits}{more}{reading}")
    }
}

impl FolderTab {
    pub fn edit_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inside = self.location.is_inside();
        self.searching.set_inside(inside, window, cx);
        self.focus_search(window, cx);
    }

    /// For a text within the files of the open folder.
    pub fn edit_search_inside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.location.search();
        let from = search.map_or(self.location.path(), |search| search.from.as_deref());
        if from.is_none() {
            self.clear_message();
            self.notice = Some(
                tr!(
                    "Open a folder first to search in files",
                    "Zum Suchen in Dateien zuerst einen Ordner öffnen"
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if search.is_some_and(|search| !search.inside) {
            self.search_inside(true, window, cx);
        }
        self.searching.set_inside(true, window, cx);
        self.focus_search(window, cx);
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching.input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn search_typed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.searching.typing = true;
        let text = self.searching.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            if self.location.search().is_some() {
                let before = self.before_search();
                self.show(before, window, cx);
            }
            return;
        }
        if let Location::Search(search) = &mut self.location {
            if search.text != text {
                search.text = text;
                self.search(Select::First, cx);
                cx.emit(TabEvent::Moved);
            }
            return;
        }
        self.history.leave(self.visit(cx));
        let search = Search {
            text,
            from: self.location.path().map(Into::into),
            here: false,
            inside: self.searching.inside,
        };
        self.show(Location::Search(search).into(), window, cx);
    }

    /// Where the search began, taken out of the history.
    fn before_search(&mut self) -> Visit {
        let from = self.location.search().and_then(|s| s.from.clone());
        let from = from.map_or(Location::ThisPc, Location::Folder);
        self.history.take_back().unwrap_or(from.into())
    }

    /// False if there was no search.
    pub fn leave_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.location.search().is_none() {
            return false;
        }
        if self.history.can_go_back() {
            self.go_back(window, cx);
        } else {
            let before = self.before_search();
            self.show(before, window, cx);
            self.focus(window, cx);
        }
        true
    }

    pub fn search_here(&mut self, here: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Location::Search(search) = &mut self.location {
            search.here = here;
            self.search(Select::First, cx);
            self.searching
                .input
                .update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Switches between names and the contents of files.
    pub fn search_inside(&mut self, inside: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Location::Search(search) = &mut self.location else {
            return;
        };
        search.inside = inside;
        // Nothing of the other kind may stay or arrive.
        self.load = None;
        self.searching.outdated = false;
        self.searching.about = About::default();
        self.searching.run = None;
        self.searching.set_inside(inside, window, cx);
        self.set_view(cx);
        self.set_content(Content::Loading(Instant::now()), &[], true, cx);
        self.search(Select::First, cx);
        self.searching
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.emit(TabEvent::Moved);
    }

    /// Reads files only once typing has paused.
    fn read_files(&mut self, select: Select, cx: &mut Context<Self>) {
        // Ends the search that is still running.
        self.load = None;
        self.searching.run = None;
        let text = self.location.search().map_or("", |search| &search.text);
        if !self.searching.typing || !matches!(select, Select::First) {
            return self.start_reading(select, cx);
        }
        if text.chars().count() < LETTERS {
            let hint = tr!(
                "Please type at least three characters or press Enter.",
                "Bitte mindestens drei Zeichen eingeben oder Enter drücken."
            );
            self.set_content(Content::Failed(hint.into()), &[], true, cx);
            return;
        }
        // Earlier hits stay until then, a message does not.
        if let Content::Failed(_) = self.table.read(cx).delegate().content {
            self.set_content(Content::Loading(Instant::now()), &[], true, cx);
        }
        self.searching.later = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPED).await;
            let _ = this.update(cx, |this, cx| this.search_now(cx));
        }));
        cx.notify();
    }

    /// Starts a search within files that still waits for more letters.
    fn search_now(&mut self, cx: &mut Context<Self>) {
        if self.location.is_inside() && self.searching.run.is_none() {
            self.start_reading(Select::First, cx);
        }
    }

    fn start_reading(&mut self, select: Select, cx: &mut Context<Self>) {
        self.searching.later = None;
        let Some(search) = self.location.search() else {
            return;
        };
        let (Some(folder), text) = (search.from.clone(), search.text.clone()) else {
            return;
        };
        let fresh = !matches!(select, Select::AsBefore);
        let (first, wanted) = match select {
            Select::First => (true, Vec::new()),
            Select::AsBefore => (false, self.selected_names(cx)),
            Select::These(names) => (false, names),
        };
        let run = Arc::new(Run::default());
        run.set_gentle(self.searching.in_background);
        self.searching.run = Some(run.clone());
        if fresh {
            self.set_content(Content::Loading(Instant::now()), &[], true, cx);
        }
        let work = cx.background_executor().spawn({
            let run = run.clone();
            async move { run.search(&folder, &text) }
        });
        self.load = Some(cx.spawn(async move |this, cx| {
            let run = StopOnDrop(run);
            let run = &run.0;
            let mut news = News {
                kinds: Kinds::default(),
                has_list: false,
                fresh,
                first,
                wanted,
                restored: Vec::new(),
            };
            loop {
                cx.background_executor().timer(NEWS).await;
                let done = run.is_done();
                let found = run.take();
                let there = this.update(cx, |this, cx| {
                    if !found.is_empty() || (done && !news.has_list) {
                        this.show_found(found, &mut news, cx);
                    }
                    // Mentions that it takes a while.
                    this.table.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
                if there.is_err() || done {
                    break;
                }
            }
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.load = None;
                if let Err(problem) = result {
                    this.searching.run = None;
                    this.set_content(Content::Failed(problem.into()), &[], true, cx);
                }
                cx.emit(TabEvent::Loaded);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Adds files to the list. What the user has selected stays selected.
    fn show_found(&mut self, found: Vec<Found>, news: &mut News, cx: &mut Context<Self>) {
        let mut selected = Vec::new();
        let mut listing = Listing::default();
        let begins = !std::mem::replace(&mut news.has_list, true);
        if !begins {
            selected = self.selected_names(cx);
            self.table.update(cx, |table, _| {
                let content = &mut table.delegate_mut().content;
                let content = std::mem::replace(content, Content::Loading(Instant::now()));
                if let Content::Folder(before) = content {
                    listing = before;
                }
            });
        }
        if selected.len() != news.restored.len() {
            // The user has selected something else by now.
            news.wanted.clear();
        }
        let back = |name: &OsString| found.iter().any(|found| found.path == Path::new(name));
        let (back, wanted) = std::mem::take(&mut news.wanted).into_iter().partition(back);
        news.wanted = wanted;
        self.reveal = !back.is_empty() && news.fresh;
        selected.extend(back);
        news.restored.clone_from(&selected);
        listing.add_found(found, &mut news.kinds);
        if let Some(sort) = self.table.read(cx).delegate().hit_sort {
            listing.sort(sort);
        }
        if let (true, Some(entry)) = (std::mem::take(&mut news.first), listing.entries.first()) {
            selected.push(entry.name.clone());
        }
        let fresh = begins && news.fresh;
        self.set_content(Content::Folder(listing), &selected, fresh, cx);
    }

    /// How far a search within files is, and what was left out.
    pub(super) fn render_progress(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let run = self.searching.run.as_ref()?;
        let hits = match &self.table.read(cx).delegate().content {
            Content::Folder(listing) => listing.entries.len(),
            Content::Loading(_) => 0,
            _ => return None,
        };
        let running = self.load.is_some();
        let hits = match hits {
            1 => tr!("1 result", "1 Treffer").into(),
            n => trf!("{} results", "{} Treffer", group_digits(n)),
        };
        let files = match run.searched() {
            1 => tr!("1 file searched", "1 Datei durchsucht").into(),
            n => trf!(
                "{} files searched",
                "{} Dateien durchsucht",
                group_digits(n)
            ),
        };
        let text = if run.has_more() {
            trf!("{hits}, there are more", "{hits}, es gibt mehr")
        } else if running {
            format!("{hits}, {files} …")
        } else if run.was_stopped() {
            trf!("Stopped: {hits}, {files}", "Angehalten: {hits}, {files}")
        } else {
            format!("{hits}, {files}")
        };
        let (left_out, why) = left_out(run.skipped());
        Some(
            h_flex()
                .flex_shrink_0()
                .gap_2()
                .child(text)
                .when(left_out > 0, |line| {
                    line.child(
                        div()
                            .id("left-out")
                            .child(trf!("{} skipped", "{} ausgelassen", group_digits(left_out)))
                            .tooltip(move |window, cx| Tooltip::new(why.clone()).build(window, cx)),
                    )
                })
                .when(running, |line| {
                    line.child(
                        Button::new("stop")
                            .label(tr!("Stop", "Anhalten"))
                            .ghost()
                            .xsmall()
                            .tab_stop(false)
                            .on_click(cx.listener(|this, _, _, cx| this.stop_reading(cx))),
                    )
                }),
        )
    }

    /// Ends a search within files. What it found stays.
    pub fn stop_reading(&mut self, cx: &mut Context<Self>) {
        if let Some(run) = &self.searching.run {
            run.stop();
        }
        cx.notify();
    }

    /// Asks one question at a time and drops answers that are out of date, so
    /// fast typing never piles up work.
    pub(super) fn search(&mut self, select: Select, cx: &mut Context<Self>) {
        self.searching.later = None;
        if self.location.is_inside() {
            return self.read_files(select, cx);
        }
        self.searching.select = select;
        if self.load.is_some() {
            self.searching.outdated = true;
            return;
        }
        self.searching.outdated = false;
        let Some(query) = self.location.query() else {
            return;
        };
        let source = source(cx);
        let answer = cx.background_executor().spawn(async move {
            let hits = source.ask(&query)?;
            let about = About {
                more: hits.more,
                reading: hits.reading,
            };
            Ok((Listing::of_hits(hits.hits), about))
        });
        let since = Instant::now();
        self.load = Some(cx.spawn(async move |this, cx| {
            let answer: Result<_, String> = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.load = None;
                let select = std::mem::replace(&mut this.searching.select, Select::AsBefore);
                if this.searching.outdated {
                    this.search(select, cx);
                } else {
                    this.show_hits(answer, select, cx);
                }
            });
        }));
        // Hits of the last text stay until then.
        self.table.update(cx, |table, cx| {
            if let Content::Failed(_) = table.delegate().content {
                table.delegate_mut().content = Content::Loading(since);
                cx.notify();
            }
        });
        cx.notify();
    }

    fn show_hits(
        &mut self,
        answer: Result<(Listing, About), String>,
        select: Select,
        cx: &mut Context<Self>,
    ) {
        let (content, about) = match answer {
            Ok((mut listing, about)) => {
                if let Some(sort) = self.table.read(cx).delegate().hit_sort {
                    listing.sort(sort);
                }
                (Content::Folder(listing), about)
            }
            Err(problem) => (Content::Failed(problem.into()), About::default()),
        };
        let fresh = !matches!(select, Select::AsBefore);
        let first = matches!(select, Select::First);
        let selected = match (select, &content) {
            (Select::AsBefore, _) => self.selected_names(cx),
            (Select::These(names), _) => names,
            (Select::First, Content::Folder(listing)) => {
                let first = listing.entries.first();
                first.map(|entry| entry.name.clone()).into_iter().collect()
            }
            _ => Vec::new(),
        };
        self.searching.about = about;
        if self.searching.about.reading {
            self.search_later(cx);
        }
        self.set_content(content, &selected, fresh, cx);
        if first && self.searching.typing && self.searching.about.reading {
            // Better hits may still come.
            self.searching.select = Select::First;
        }
        cx.emit(TabEvent::Loaded);
    }

    pub(super) fn search_later(&mut self, cx: &mut Context<Self>) {
        self.searching.later = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AGAIN).await;
            let _ = this.update(cx, |this, cx| {
                let select = std::mem::replace(&mut this.searching.select, Select::AsBefore);
                let first = this.searching.typing && matches!(select, Select::First);
                this.search(if first { select } else { Select::AsBefore }, cx);
            });
        }));
    }

    /// Asks again for the files changed last, if they are shown.
    pub(super) fn update_recent(&mut self, cx: &mut Context<Self>) {
        if self.location == Location::Recent && self.load.is_none() && !self.is_renaming() {
            self.search(Select::AsBefore, cx);
        }
    }

    /// Files were changed in another tab.
    pub fn others_changed(&mut self, cx: &mut Context<Self>) {
        if self.location.is_inside() {
            // Reading all files again would take too long for that.
        } else if self.location.has_hits() {
            self.search_later(cx);
        } else {
            self.reload_list(cx);
            self.reload_map(true, cx);
        }
    }

    /// Adjusts the hits to a change made here. The index would still have the
    /// old state for a moment.
    pub(super) fn hits_changed(
        &mut self,
        gone: &[PathBuf],
        renamed: &[(PathBuf, PathBuf)],
        cx: &mut Context<Self>,
    ) {
        if !self.location.has_hits() || (gone.is_empty() && renamed.is_empty()) {
            return;
        }
        // An answer that is on its way may be from before the change.
        if self.load.is_some() {
            self.searching.outdated = true;
        }
        self.table.update(cx, |table, cx| {
            let mut selected = table::selected_names(table, cx);
            let Content::Folder(listing) = &mut table.delegate_mut().content else {
                return;
            };
            listing.follow(gone, renamed);
            selected = selected
                .iter()
                .filter_map(|name| Listing::now_called(name, gone, renamed))
                .collect();
            table.refresh(cx);
            table::select_names(table, &selected, cx);
            cx.notify();
        });
        cx.notify();
    }

    pub fn show_in_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = self.chosen(cx) else {
            return;
        };
        self.show_map(false, window, cx);
        if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
            let target = Visit {
                location: Location::Folder(folder.into()),
                selected: Some(name.into()),
            };
            self.go_to_and_select(target, window, cx);
        }
    }

    pub(super) fn render_search(&self, cx: &App) -> impl IntoElement {
        let icon = Icon::new(IconName::Search).xsmall();
        div()
            .key_context("Search")
            .w(px(200.))
            .min_w(px(80.))
            .flex_shrink(1.)
            .child(
                Input::new(&self.searching.input)
                    .small()
                    .cleanable(true)
                    .prefix(icon.text_color(cx.theme().muted_foreground)),
            )
    }

    /// Where to search, if there is a choice.
    pub(super) fn render_scope(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let search = self.location.search()?;
        let folder = Location::Folder(search.from.clone()?).title();
        let inside = search.inside;
        let button = |id: &'static str, label: String, here: bool| {
            Button::new(id)
                .label(label)
                .ghost()
                .xsmall()
                .tab_stop(false)
                .selected((search.here || inside) == here)
                // Reading the files of all drives would take hours.
                .disabled(inside && !here)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.search_here(here, window, cx);
                }))
        };
        let kind = |id: &'static str, label: &'static str, tip: &'static str, to: bool| {
            Button::new(id)
                .label(label)
                .tooltip(tip)
                .ghost()
                .xsmall()
                .tab_stop(false)
                .selected(inside == to)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.search_inside(to, window, cx);
                }))
        };
        Some(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(button("everywhere", tr!("Everywhere", "Überall").into(), false))
                .child(button("here", trf!("In “{folder}”", "In „{folder}“"), true))
                .child(div().w_px().h_3().mx_1().bg(cx.theme().border))
                .child(kind("names", tr!("Names", "Namen"), tr!("File names. Filters: ext:pdf, type:folder, size:>100mb, date:week, date:2026-12", "Dateinamen. Filter: ext:pdf, type:folder, size:>100mb, date:week, date:2026-12"), false))
                .child(kind(
                    "inside",
                    tr!("Content", "Inhalt"),
                    tr!("Text in files (Ctrl+Shift+F)", "Text in Dateien (Strg+Umschalt+F)"),
                    true,
                )),
        )
    }
}
