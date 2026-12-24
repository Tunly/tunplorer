//! What the table shows: the drives, or the contents of a folder.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::drag::{Dragged, OnDrop, drop_target, target_color};
use crate::file_icons;
use crate::files::{self, Difference, Drive, DriveKind, Listing, Names, Sort, SortBy};
use crate::grid::Tiles;
use crate::icons;
use crate::thumbs::{Thumb, Thumbs, Wanted};
use crate::window::{
    CopyFiles, CopyPath, CutFiles, NewFolder, Open, PasteFiles, QuickLook, Recycle, Rename,
    ShowBlockers, ShowInFolder, ShowWindowsMenu, Undo,
};

/// Size of the icons in the list.
const ICON: f32 = 16.;
/// Loading is only mentioned when it takes noticeably long.
pub const LOADING_DELAY: Duration = Duration::from_millis(200);

pub enum Content {
    Drives(Vec<Drive>),
    Folder(Listing),
    Loading(Instant),
    Failed(SharedString),
}

/// Called with the row.
type RowAction = Rc<dyn Fn(usize, &mut App)>;

/// Column widths for the room there is.
#[derive(Clone, Copy, PartialEq)]
pub struct Widths {
    name: f32,
    /// Only for hits.
    folder: f32,
    /// Only for hits within files, in place of the kind.
    place: f32,
    modified: f32,
    kind: f32,
    size: f32,
}

impl Default for Widths {
    fn default() -> Self {
        Self {
            name: 420.,
            folder: 0.,
            place: 0.,
            modified: 150.,
            kind: 200.,
            size: 100.,
        }
    }
}

impl Widths {
    /// The usual widths, or narrower ones that let all columns fit.
    fn fitting(room: f32, hits: Hits) -> Self {
        let sum = |w: Self| w.name + w.folder + w.place + w.modified + w.kind + w.size;
        if hits == Hits::Inside {
            // The place takes what is left, as it is what one looks for.
            let (size, modified) = (80., 130.);
            let rest = (room.min(1600.) - size - modified).max(420.);
            let (name, folder) = ((rest * 0.27).max(130.), (rest * 0.25).max(110.));
            return Self {
                name,
                folder,
                place: rest - name - folder,
                modified,
                kind: 0.,
                size,
            };
        }
        let hits = hits != Hits::No;
        let usual = if hits {
            Self {
                name: 280.,
                folder: 270.,
                place: 0.,
                modified: 140.,
                kind: 140.,
                size: 90.,
            }
        } else {
            Self::default()
        };
        if room >= sum(usual) {
            return usual;
        }
        // The type gives way first, then the name.
        let narrow = Self { size: 80., ..usual };
        let kind = (narrow.kind - (sum(narrow) - room)).max(90.);
        let narrow = Self { kind, ..narrow };
        let narrow = Self {
            folder: (narrow.folder - (sum(narrow) - room)).max(if hits { 140. } else { 0. }),
            ..narrow
        };
        let name = (narrow.name - (sum(narrow) - room)).max(140.);
        Self { name, ..narrow }
    }
}

/// Whether the entries are hits of a search, with their whole path as name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Hits {
    #[default]
    No,
    Names,
    /// Files with a text in them.
    Inside,
}

pub struct Files {
    pub content: Content,
    /// Where the entries are. `None` for drives and hits.
    pub folder: Option<PathBuf>,
    pub hits: Hits,
    pub on_drop: OnDrop,
    pub sort: Sort,
    /// `None` for the best first.
    pub hit_sort: Option<Sort>,
    pub room: f32,
    pub widths: Widths,
    pub on_middle_click: RowAction,
    /// The folder in the other pane, while the two are compared.
    pub other: Option<Rc<Names>>,
    /// The entry that is being renamed.
    pub renaming: Option<(OsString, Entity<InputState>)>,
    /// Present while the files are shown as tiles.
    pub tiles: Option<Tiles>,
    pub thumbs: Entity<Thumbs>,
}

const HIT_COLUMNS: [SortBy; 5] = [
    SortBy::Name,
    SortBy::Folder,
    SortBy::Modified,
    SortBy::Kind,
    SortBy::Size,
];
const PLACE_COLUMNS: [SortBy; 5] = [
    SortBy::Name,
    SortBy::Place,
    SortBy::Folder,
    SortBy::Modified,
    SortBy::Size,
];
const FOLDER_COLUMNS: [SortBy; 4] = [SortBy::Name, SortBy::Modified, SortBy::Kind, SortBy::Size];

fn drive_column(column: usize) -> &'static str {
    match column {
        0 => SortBy::Name.title(),
        1 => SortBy::Kind.title(),
        2 => tr!("Free", "Frei"),
        _ => SortBy::Size.title(),
    }
}

impl Files {
    /// Whether the columns changed.
    pub fn fit(&mut self, room: Pixels) -> bool {
        self.room = room.into();
        let widths = Widths::fitting(self.room, self.hits);
        std::mem::replace(&mut self.widths, widths) != widths
    }

    pub fn columns(&self) -> &'static [SortBy] {
        match self.hits {
            Hits::No => &FOLDER_COLUMNS,
            Hits::Names => &HIT_COLUMNS,
            Hits::Inside => &PLACE_COLUMNS,
        }
    }

    fn has_hits(&self) -> bool {
        self.hits != Hits::No
    }

    /// Path of an entry of a folder or a hit.
    pub fn path_of(&self, name: &OsStr) -> Option<PathBuf> {
        match (&self.content, &self.folder) {
            (Content::Folder(_), _) if self.has_hits() => Some(name.into()),
            (Content::Folder(_), Some(folder)) => Some(folder.join(name)),
            _ => None,
        }
    }

    fn cell(&self, row: usize, column: usize) -> String {
        match &self.content {
            Content::Drives(drives) => {
                let drive = &drives[row];
                match (column, &drive.details) {
                    (0, _) => drive.name(),
                    (1, _) => drive.kind.text().into(),
                    (2, Some(details)) => files::format_size(details.free),
                    (3, Some(details)) => files::format_size(details.total),
                    _ => String::new(),
                }
            }
            Content::Folder(listing) => {
                let entry = &listing.entries[row];
                match self.columns()[column] {
                    SortBy::Name => entry.label().to_string_lossy().into_owned(),
                    SortBy::Folder => entry.folder().display().to_string(),
                    SortBy::Place => entry.place.as_ref().map_or(String::new(), |place| {
                        format!("{}: {}", place.line, place.text)
                    }),
                    SortBy::Modified => files::format_time(entry.modified),
                    SortBy::Kind => listing.kind(entry).to_owned(),
                    SortBy::Size => entry.size.map_or(String::new(), files::format_size),
                }
            }
            _ => String::new(),
        }
    }

    /// What identifies a row while others come and go.
    pub fn name(&self, row: usize) -> Option<OsString> {
        match &self.content {
            Content::Drives(drives) => drives.get(row).map(|d| d.root().into()),
            Content::Folder(listing) => listing.entries.get(row).map(|e| e.name.clone()),
            _ => None,
        }
    }

    pub fn row_of(&self, name: &OsStr) -> Option<usize> {
        let Content::Folder(listing) = &self.content else {
            return None;
        };
        listing.entries.iter().position(|entry| entry.name == name)
    }

    /// The name people see.
    pub fn label(&self, row: usize) -> String {
        self.cell(row, 0)
    }

    /// Everything the columns say about a file.
    pub fn details(&self, row: usize) -> String {
        let Content::Folder(listing) = &self.content else {
            return String::new();
        };
        let entry = &listing.entries[row];
        let mut lines = vec![self.label(row)];
        if let Some(place) = &entry.place {
            lines.push(trf!("Line {}: {}", "Zeile {}: {}", place.line, place.text));
        }
        if self.has_hits() {
            lines.push(entry.folder().display().to_string());
        }
        let mut about = vec![listing.kind(entry).to_owned()];
        about.extend(entry.size.map(files::format_size));
        about.push(files::format_time(entry.modified));
        lines.push(about.join("  ·  "));
        lines.join("\n")
    }

    /// The icon of a program or shortcut, once it is loaded.
    fn own_icon(
        &self,
        row: usize,
        window: &Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Arc<RenderImage>> {
        let pixels = (ICON * window.scale_factor()).ceil() as i32;
        let wanted = self.picture(row, size(pixels, pixels))?;
        if !icons::has_own(&wanted.path) {
            return None;
        }
        let view = cx.entity_id();
        let thumb = self
            .thumbs
            .update(cx, |thumbs, cx| thumbs.get_or_load(view, wanted, cx));
        match thumb {
            Some(Thumb::Picture(icon)) => Some(icon),
            _ => None,
        }
    }

    /// What to ask for to get a picture of a file. Folders have none.
    pub fn picture(&self, row: usize, room: Size<i32>) -> Option<Wanted> {
        let Content::Folder(listing) = &self.content else {
            return None;
        };
        let entry = listing.entries.get(row).filter(|entry| !entry.is_dir)?;
        Some(Wanted {
            path: self.path_of(&entry.name)?,
            modified: entry.modified,
            bytes: entry.size,
            room,
        })
    }

    pub fn is_hidden(&self, row: usize) -> bool {
        matches!(&self.content, Content::Folder(listing) if listing.entries[row].hidden)
    }

    /// Mark for a file that is not the same in the other pane.
    pub fn difference(&self, row: usize, cx: &App) -> Option<(&'static str, Hsla)> {
        let (Content::Folder(listing), Some(other)) = (&self.content, &self.other) else {
            return None;
        };
        other
            .difference(&listing.entries[row])
            .map(|difference| match difference {
                Difference::Missing => ("+", cx.theme().success),
                Difference::Changed => ("≠", cx.theme().warning),
            })
    }

    /// The input, if this is the entry that is being renamed.
    pub fn renaming(&self, row: usize) -> Option<&Entity<InputState>> {
        let (name, input) = self.renaming.as_ref()?;
        (self.name(row).as_ref() == Some(name)).then_some(input)
    }

    /// The folder a row stands for, if it does.
    fn row_folder(&self, row: usize) -> Option<PathBuf> {
        match &self.content {
            Content::Drives(drives) => Some(drives.get(row)?.root().into()),
            Content::Folder(listing) => {
                let entry = listing.entries.get(row).filter(|entry| entry.is_dir)?;
                self.path_of(&entry.name)
            }
            _ => None,
        }
    }

    /// The colored icon for the type of a file. Folders and drives have none.
    pub fn type_icon(&self, row: usize, side: f32, window: &Window, cx: &mut App) -> Option<Img> {
        let Content::Folder(listing) = &self.content else {
            return None;
        };
        let entry = listing.entries.get(row).filter(|entry| !entry.is_dir)?;
        let name = Path::new(&entry.name).file_name()?.to_string_lossy();
        let pixels = (side * window.scale_factor()).round() as i32;
        Some(img(file_icons::get(&name, pixels, cx)?).size(px(side)))
    }

    /// The icon and its color, where there is no other.
    pub fn icon(&self, row: usize, cx: &App) -> (Icon, Hsla) {
        let muted = cx.theme().muted_foreground;
        let (icon, color) = match &self.content {
            Content::Drives(drives) => (drive_icon(drives[row].kind), muted),
            Content::Folder(listing) if !listing.entries[row].is_dir => (IconName::File, muted),
            _ => (IconName::Folder, cx.theme().warning),
        };
        (Icon::new(icon), color)
    }

    pub fn sort_by(&mut self, by: SortBy) {
        let descending = self
            .order()
            .is_some_and(|sort| sort.by == by && !sort.descending);
        self.set_order(Sort { by, descending });
    }

    pub fn set_order(&mut self, sort: Sort) {
        if self.has_hits() {
            self.hit_sort = Some(sort);
        } else {
            self.sort = sort;
        }
        if let Content::Folder(listing) = &mut self.content {
            listing.sort(sort);
        }
    }

    /// The column it is sorted by.
    pub fn order(&self) -> Option<Sort> {
        if self.has_hits() {
            self.hit_sort
        } else {
            Some(self.sort)
        }
    }

    /// First row whose name starts with `prefix`, searching from `start` and
    /// wrapping around.
    pub fn find_prefix(&self, prefix: &str, start: usize) -> Option<usize> {
        let rows = match &self.content {
            Content::Drives(drives) => drives.len(),
            Content::Folder(listing) => listing.entries.len(),
            _ => 0,
        };
        let prefix = prefix.to_lowercase();
        (0..rows).map(|i| (start + i) % rows).find(|&row| {
            let name = match &self.content {
                Content::Folder(listing) => listing.entries[row].label().to_string_lossy(),
                _ => self.cell(row, 0).into(),
            };
            // Usually decided by the first character, without converting the name.
            let mut name = name.chars().flat_map(char::to_lowercase);
            prefix.chars().all(|c| name.next() == Some(c))
        })
    }
}

pub fn drive_icon(kind: DriveKind) -> IconName {
    if kind == DriveKind::Network {
        IconName::Network
    } else {
        IconName::HardDrive
    }
}

/// Drags the selected files, or this one if it is not among them.
fn draggable(
    element: Stateful<Div>,
    row: usize,
    cx: &mut Context<TableState<Files>>,
) -> Stateful<Div> {
    let table = cx.entity();
    element.on_drag(Dragged::default(), move |dragged, grabbed, window, cx| {
        let paths = table.update(cx, |table, cx| {
            if !table.is_row_selected(row, cx) {
                table.set_selected_row(row, cx);
            }
            selected_paths(table, cx)
        });
        dragged.start(paths, grabbed, window, cx)
    })
}

/// In place of the name while it is edited.
pub fn rename_input(input: &Entity<InputState>) -> Stateful<Div> {
    div()
        .id("rename")
        .key_context("Rename")
        // Otherwise the row would take the click.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(Input::new(input).xsmall())
}

/// The selected files, last the one that arrow keys start from.
pub fn selected_names(table: &TableState<Files>, cx: &App) -> Vec<OsString> {
    let lead = table.selected_row();
    let rows = table.selected_rows(cx).into_iter();
    rows.filter(|&row| Some(row) != lead)
        .chain(lead)
        .filter_map(|row| table.delegate().name(row))
        .collect()
}

/// Files selected in a folder or among hits. Drives are never dragged or changed.
pub fn selected_paths(table: &TableState<Files>, cx: &App) -> Vec<PathBuf> {
    let names = selected_names(table, cx).into_iter();
    names
        .filter_map(|name| table.delegate().path_of(&name))
        .collect()
}

/// Selects files by name. Has to follow every change of the rows: the table
/// itself only knows positions, where another file may be by then. Returns the
/// row of the last name.
pub fn select_names(
    table: &mut TableState<Files>,
    names: &[OsString],
    cx: &mut Context<TableState<Files>>,
) -> Option<usize> {
    let files = table.delegate();
    let wanted: HashSet<&OsStr> = names.iter().map(OsString::as_os_str).collect();
    let mut rows: Vec<usize> = match &files.content {
        _ if wanted.is_empty() => Vec::new(),
        Content::Drives(drives) => (0..drives.len())
            .filter(|&row| wanted.contains(OsStr::new(&drives[row].root())))
            .collect(),
        Content::Folder(listing) => (0..listing.entries.len())
            .filter(|&row| wanted.contains(listing.entries[row].name.as_os_str()))
            .collect(),
        _ => Vec::new(),
    };
    let lead = rows
        .iter()
        .position(|&row| files.name(row).as_ref() == names.last());
    if let Some(lead) = lead {
        let lead = rows.remove(lead);
        rows.push(lead);
    }
    let last = rows.last().copied();
    if last.is_some() {
        table.set_selected_rows(rows, cx);
    } else {
        table.clear_selection(cx);
    }
    last
}

/// Brings a row into view.
pub fn scroll_to(table: &mut TableState<Files>, row: usize, cx: &mut Context<TableState<Files>>) {
    match &table.delegate().tiles {
        Some(tiles) => {
            tiles.scroll_to(row);
            cx.notify();
        }
        None => table.scroll_to_row(row, cx),
    }
}

/// Changes the order, keeping the selected files selected.
pub fn sort_table(
    table: &mut TableState<Files>,
    change: impl FnOnce(&mut Files),
    cx: &mut Context<TableState<Files>>,
) {
    let selected = selected_names(table, cx);
    change(table.delegate_mut());
    table.refresh(cx);
    select_names(table, &selected, cx);
    cx.notify();
}

impl TableDelegate for Files {
    fn columns_count(&self, _: &App) -> usize {
        self.columns().len()
    }

    fn rows_count(&self, _: &App) -> usize {
        match &self.content {
            Content::Drives(drives) => drives.len(),
            Content::Folder(listing) => listing.entries.len(),
            _ => 0,
        }
    }

    fn column(&self, column: usize, _: &App) -> Column {
        let is_drives = matches!(self.content, Content::Drives(_));
        let Widths {
            name,
            folder,
            place,
            modified,
            kind,
            size,
        } = self.widths;
        let (name, width) = if is_drives {
            (drive_column(column), [name, kind, size, size][column])
        } else {
            let by = self.columns()[column];
            let width = match by {
                SortBy::Name => name,
                SortBy::Folder => folder,
                SortBy::Place => place,
                SortBy::Modified => modified,
                SortBy::Kind => kind,
                SortBy::Size => size,
            };
            (by.title(), width)
        };
        let numbers = column + 1 == self.columns().len() || (is_drives && column == 2);
        Column::new(name, name)
            .width(px(width))
            .min_width(px(60.))
            .movable(false)
            .when(numbers, Column::text_right)
    }

    fn render_th(
        &mut self,
        column: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let is_drives = matches!(self.content, Content::Drives(_));
        let by = self.columns()[column];
        let name = if is_drives {
            drive_column(column)
        } else {
            by.title()
        };
        h_flex()
            .id(("sort", column))
            .size_full()
            .gap_1()
            .child(name)
            .when(!is_drives, |header| {
                header
                    .when(by == SortBy::Size, |h| h.justify_end())
                    .when_some(self.order().filter(|s| s.by == by), |header, sort| {
                        let icon = if sort.descending {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronUp
                        };
                        header.child(Icon::new(icon).xsmall())
                    })
                    .on_click(cx.listener(move |table, _, _, cx| {
                        sort_table(table, |files| files.sort_by(by), cx)
                    }))
            })
            .when(is_drives && column > 1, |h| h.justify_end())
    }

    fn render_tr(
        &mut self,
        row: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let on_middle_click = self.on_middle_click.clone();
        let element = div().id(("row", row)).on_aux_click(move |click, _, cx| {
            if click.is_middle_click() {
                on_middle_click(row, cx);
            }
        });
        let element = match self.row_folder(row) {
            Some(folder) => {
                let color = target_color(cx);
                drop_target(element, folder, move |s| s.bg(color), self.on_drop.clone())
            }
            None => element,
        };
        // In the list a frame can begin beside the name.
        if self.tiles.is_some() && matches!(self.content, Content::Folder(_)) {
            draggable(element, row, cx)
        } else {
            element
        }
    }

    fn context_menu(
        &mut self,
        _: usize,
        menu: PopupMenu,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let menu = menu.menu(tr!("Open", "Öffnen"), Box::new(Open));
        if !matches!(self.content, Content::Folder(_)) {
            return menu;
        }
        // Without a common folder there is no place for new files.
        let hits = self.has_hits();
        menu.menu(tr!("Preview", "Vorschau"), Box::new(QuickLook))
            .when(hits, |menu| {
                menu.menu(
                    tr!("Show in folder", "Im Ordner zeigen"),
                    Box::new(ShowInFolder),
                )
            })
            .separator()
            .menu(tr!("Cut", "Ausschneiden"), Box::new(CutFiles))
            .menu(tr!("Copy", "Kopieren"), Box::new(CopyFiles))
            .when(!hits, |menu| {
                menu.menu(tr!("Paste", "Einfügen"), Box::new(PasteFiles))
            })
            .menu(tr!("Copy path", "Pfad kopieren"), Box::new(CopyPath))
            .separator()
            .menu(tr!("Rename", "Umbenennen"), Box::new(Rename))
            .menu(
                tr!("Move to Recycle Bin", "In den Papierkorb"),
                Box::new(Recycle),
            )
            .menu(
                tr!("What is using this?", "Wer blockiert das?"),
                Box::new(ShowBlockers),
            )
            .separator()
            .when(!hits, |menu| {
                menu.menu(tr!("New folder", "Neuer Ordner"), Box::new(NewFolder))
            })
            .menu(tr!("Undo", "Rückgängig"), Box::new(Undo))
            .separator()
            .menu(
                tr!("More options (Windows)", "Weitere Optionen (Windows)"),
                Box::new(ShowWindowsMenu),
            )
    }

    fn render_td(
        &mut self,
        row: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = self.cell(row, column);
        if column > 0 {
            return div()
                .text_color(cx.theme().muted_foreground)
                .truncate()
                .child(text);
        }
        let mark = self.difference(row, cx);
        let (icon, color) = self.icon(row, cx);
        let icon = match self.own_icon(row, window, cx) {
            Some(own) => img(own).size_full().into_any_element(),
            None => match self.type_icon(row, ICON, window, cx) {
                Some(icon) => icon.into_any_element(),
                None => icon.small().text_color(color).into_any_element(),
            },
        };
        // The same room for each, so that the names line up.
        let icon = h_flex()
            .size(px(ICON))
            .flex_shrink_0()
            .justify_center()
            .child(icon);
        let renaming = self.renaming(row);
        let can_drag = renaming.is_none() && matches!(self.content, Content::Folder(_));
        let name = h_flex()
            .id(("name", row))
            .gap_2()
            .min_w_0()
            .when(renaming.is_some(), |name| name.flex_1())
            .when(can_drag, |name| draggable(name, row, cx))
            .when(self.is_hidden(row), |name| name.opacity(0.55))
            .child(icon)
            .when_some(mark, |name, (mark, color)| {
                name.child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::BOLD)
                        .text_color(color)
                        .child(mark),
                )
            })
            .map(|cell| match renaming {
                None => cell.child(div().truncate().child(text)),
                Some(input) => cell.child(rename_input(input).flex_1()),
            });
        h_flex().overflow_hidden().child(name)
    }

    fn cell_label(&self, row: usize, column: usize, _: &App) -> Option<SharedString> {
        Some(self.cell(row, column).into())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let text = match &self.content {
            Content::Loading(since) if since.elapsed() < LOADING_DELAY => "".into(),
            Content::Loading(_) if self.hits == Hits::Inside => {
                tr!("Searching files …", "Dateien werden durchsucht …").into()
            }
            Content::Loading(_) => tr!("Loading …", "Wird geladen …").into(),
            Content::Failed(message) => message.clone(),
            _ if self.hits == Hits::Inside => tr!(
                "Not found in any of the searched files.",
                "In keiner der durchsuchten Dateien gefunden."
            )
            .into(),
            _ if self.has_hits() => tr!(
                "Nothing found. USB and network drives are not searched.",
                "Nichts gefunden. USB- und Netzlaufwerke werden nicht durchsucht."
            )
            .into(),
            _ => tr!("This folder is empty.", "Dieser Ordner ist leer.").into(),
        };
        h_flex()
            .size_full()
            .items_start()
            .justify_center()
            .pt_12()
            .text_color(cx.theme().muted_foreground)
            .child(text)
    }
}
