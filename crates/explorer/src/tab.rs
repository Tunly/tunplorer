//! One tab: an open folder with its own history, selection and order.

mod edit;
mod map;
mod search;
mod sizes;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, ElementExt as _, FocusableExt as _, Icon, IconName,
    Selectable as _, Sizable as _, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use windows_sys::Win32::Globalization::LOCALE_STHOUSAND;

use crate::drag::drop_target;
use crate::drives::Drives;
use crate::favorites::Favorites;
use crate::files::{self, Names, Sort, Visibility};
use crate::frame::{self, Frame, Framing};
use crate::grid::{Grid, TileSize, Tiles};
use crate::history::{History, Location, Visit};
use crate::preview::{Preview, Subject};
use crate::rename::RenameMany;
use crate::table::{self, Content, Files, Hits, LOADING_DELAY, Widths};
use crate::thumbs::Thumbs;
use crate::views::Views;
use edit::Changes;
use map::Mapping;
use search::{Searching, Select};
use sizes::FolderSizes;

/// How often the open folder is checked for changes.
pub const WATCH: Duration = Duration::from_secs(1);
/// Letters typed within this time belong to one name.
const TYPING: Duration = Duration::from_millis(1000);

/// What all tabs of a window have in common.
#[derive(Clone)]
pub struct Shared {
    pub drives: Entity<Drives>,
    pub favorites: Entity<Favorites>,
    pub changes: Entity<Changes>,
    pub views: Entity<Views>,
    pub thumbs: Entity<Thumbs>,
}

pub enum TabEvent {
    /// Another location is shown.
    Moved,
    /// The folder has been read or has changed.
    Loaded,
    /// Files were changed, maybe also in folders open elsewhere.
    Changed,
    /// Open this in a new tab in the background.
    OpenTab(Location),
}

pub struct FolderTab {
    location: Location,
    history: History,
    drives: Entity<Drives>,
    favorites: Entity<Favorites>,
    changes: Entity<Changes>,
    views: Entity<Views>,
    /// Turned so far, up being positive.
    wheel: f32,
    /// The files as tiles, if that is how they are shown.
    grid: Option<Entity<Grid>>,
    mapping: Mapping,
    /// Only alive while the mouse draws it.
    frame: WeakEntity<Frame>,
    /// Where the mouse was pressed, as a drag is only noticed later.
    pressed: Point<Pixels>,
    /// Ends the renaming in progress when the input is left.
    renaming: Option<Subscription>,
    /// A new folder that gets its name once it is listed.
    name_next: Option<OsString>,
    /// Scroll to the selection once the folder has been read again.
    reveal: bool,
    pub table: Entity<TableState<Files>>,
    /// Present while the address is being edited.
    pub address: Option<(Entity<InputState>, Subscription)>,
    pub trail_scroll: ScrollHandle,
    trail_width: Pixels,
    /// Shown in the status bar until the next action.
    pub problem: Option<SharedString>,
    /// The same for good news.
    notice: Option<SharedString>,
    /// Present while the folder is filtered.
    pub filter: Option<(Entity<InputState>, Subscription)>,
    pub searching: Searching,
    pub preview: Option<(Entity<Preview>, Subscription)>,
    /// Present while several files are being renamed.
    pub rename_many: Option<(Entity<RenameMany>, Subscription)>,
    /// How many files are missing in the other pane and how many differ.
    pub differences: Option<(usize, usize)>,
    typed: String,
    typed_at: Instant,
    /// Dropping it discards the result of an outdated load.
    load: Option<Task<()>>,
    /// Modification time of the folder when it was listed.
    listed: Option<SystemTime>,
    sizes: FolderSizes,
    /// Only tabs on screen look for changes.
    watch: Option<Task<()>>,
    _subscriptions: [Subscription; 6],
}

impl EventEmitter<TabEvent> for FolderTab {}

/// Contents of a folder together with its modification time.
fn read(path: &Path, sort: files::Sort) -> (std::io::Result<files::Listing>, Option<SystemTime>) {
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    (
        files::list(path, Visibility::from_windows(), sort),
        modified,
    )
}

impl FolderTab {
    /// Without `load` the folder is only read once the tab is shown.
    pub fn new(
        start: Visit,
        history: History,
        load: bool,
        shared: Shared,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let Shared {
            drives,
            favorites,
            changes,
            views,
            thumbs,
        } = shared;
        let this = cx.weak_entity();
        let delegate = Files {
            content: Content::Drives(drives.read(cx).list.clone()),
            folder: None,
            hits: Hits::No,
            on_drop: Rc::new({
                let this = this.clone();
                move |change, window, cx| {
                    let _ = this.update(cx, |this, cx| this.change(change, None, window, cx));
                }
            }),
            sort: files::Sort::default(),
            hit_sort: None,
            room: f32::MAX,
            widths: Widths::default(),
            other: None,
            renaming: None,
            tiles: None,
            thumbs,
            on_middle_click: Rc::new(move |row, cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some((path, true)) = this.target(row, cx) {
                        cx.emit(TabEvent::OpenTab(Location::Folder(path)));
                    }
                });
            }),
        };
        let pictures = delegate.thumbs.clone();
        let table = cx.new(|cx| {
            TableState::new(delegate, window, cx)
                .multiple(true)
                .col_movable(false)
                .col_selectable(false)
                .sortable(false)
                .loop_selection(false)
        });
        let subscriptions = [
            cx.subscribe_in(&table, window, |this, _, event, window, cx| match event {
                TableEvent::DoubleClickedRow(row) => this.open_row(*row, window, cx),
                TableEvent::SelectRow(_) | TableEvent::ClearSelection => {
                    this.update_preview(cx);
                    cx.notify();
                }
                // The menu is about the selection.
                TableEvent::RightClickedRow(Some(row)) => {
                    let row = *row;
                    this.table.update(cx, |table, cx| {
                        if !table.is_row_selected(row, cx) {
                            table.set_selected_row(row, cx);
                            // Selecting forgets it, and with it the menu.
                            table.set_right_clicked_row(Some(row), cx);
                        }
                    });
                }
                _ => {}
            }),
            cx.observe(&drives, |this, _, cx| this.show_drives(cx)),
            cx.observe(&favorites, |_, _, cx| cx.notify()),
            cx.observe(&views, |_, _, cx| cx.notify()),
            // Tiles look for themselves.
            cx.observe(&pictures, |this, _, cx| {
                if this.grid.is_none() {
                    this.table.update(cx, |_, cx| cx.notify());
                }
            }),
            // Back from another program, which may have saved something.
            cx.observe_window_activation(window, |this, window, cx| {
                let in_background = !window.is_window_active();
                this.searching.set_in_background(in_background);
                if window.is_window_active() && this.watch.is_some() {
                    this.update_recent(cx);
                }
            }),
        ];
        let mut this = Self {
            location: Location::ThisPc,
            history,
            drives,
            favorites,
            changes,
            wheel: 0.,
            views,
            grid: None,
            mapping: Mapping::default(),
            frame: WeakEntity::new_invalid(),
            pressed: Point::default(),
            renaming: None,
            name_next: None,
            reveal: false,
            table,
            address: None,
            trail_scroll: ScrollHandle::new(),
            trail_width: px(0.),
            problem: None,
            notice: None,
            filter: None,
            searching: Searching::new(window, cx),
            preview: None,
            rename_many: None,
            differences: None,
            typed: String::new(),
            typed_at: Instant::now(),
            load: None,
            listed: None,
            sizes: FolderSizes::default(),
            watch: None,
            _subscriptions: subscriptions,
        };
        if load || start.location == Location::ThisPc {
            this.show(start, window, cx);
        } else {
            this.location = start.location;
            this.set_view(cx);
            this.set_content(Content::Loading(Instant::now()), &[], true, cx);
        }
        this
    }

    pub fn location(&self) -> &Location {
        &self.location
    }

    /// What is needed to open the same tab again.
    pub fn take_parts(&mut self, cx: &App) -> (Visit, History) {
        (self.visit(cx), std::mem::take(&mut self.history))
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self.map() {
            Some(map) => map.focus_handle(cx).focus(window, cx),
            None => self.table.focus_handle(cx).focus(window, cx),
        }
    }

    /// Tabs coming into view check their folder at once.
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible != self.watch.is_some() {
            self.watch = visible.then(|| Self::watch(cx));
            let waiting = matches!(self.table.read(cx).delegate().content, Content::Loading(_));
            if let (true, true, None, Some(path)) =
                (visible, waiting, &self.load, self.location.path())
            {
                self.start_load(path.into(), None, true, cx);
            }
            if visible {
                self.update_recent(cx);
            }
        }
    }

    fn watch(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let Ok(open) = this.read_with(cx, |this, _| {
                    let idle = this.load.is_none();
                    let path = this.location.path().filter(|_| idle);
                    path.map(|p| (p.to_owned(), this.listed))
                }) else {
                    return;
                };
                if let Some((path, listed)) = open {
                    let folder = path.clone();
                    let check =
                        async move { std::fs::metadata(&folder).and_then(|m| m.modified()).ok() };
                    if cx.background_executor().spawn(check).await != listed {
                        let _ = this.update(cx, |this, cx| {
                            if this.load.is_none() && this.location.path() == Some(&path) {
                                this.reload_list(cx);
                            }
                        });
                    }
                }
                cx.background_executor().timer(WATCH).await;
            }
        })
    }

    /// Passes changed drives on to "This PC", if that is open.
    fn show_drives(&mut self, cx: &mut Context<Self>) {
        if self.location == Location::ThisPc {
            let selected = self.selected_names(cx);
            let content = Content::Drives(self.drives.read(cx).list.clone());
            self.set_content(content, &selected, false, cx);
        }
    }

    pub fn selected_name(&self, cx: &App) -> Option<OsString> {
        self.selected_names(cx).pop()
    }

    pub fn selected_names(&self, cx: &App) -> Vec<OsString> {
        table::selected_names(self.table.read(cx), cx)
    }

    pub fn visit(&self, cx: &App) -> Visit {
        Visit {
            location: self.location.clone(),
            selected: self.selected_name(cx),
        }
    }

    pub fn go_to(&mut self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        let selected = None;
        self.go_to_and_select(Visit { location, selected }, window, cx);
    }

    pub fn go_to_and_select(&mut self, target: Visit, window: &mut Window, cx: &mut Context<Self>) {
        if target.location != self.location {
            self.history.leave(self.visit(cx));
        }
        self.show(target, window, cx);
        self.focus(window, cx);
    }

    pub fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.history.go_back(self.visit(cx)) {
            self.show(target, window, cx);
            self.focus(window, cx);
        }
    }

    pub fn go_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.history.go_forward(self.visit(cx)) {
            self.show(target, window, cx);
            self.focus(window, cx);
        }
    }

    /// Goes to the parent and selects the folder we came from.
    pub fn go_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(location) = self.location.parent() else {
            return;
        };
        let selected = self
            .location
            .path()
            .map(|p| p.file_name().unwrap_or(p.as_os_str()).into());
        self.go_to_and_select(Visit { location, selected }, window, cx);
    }

    fn show(&mut self, target: Visit, window: &mut Window, cx: &mut Context<Self>) {
        self.location = target.location;
        self.set_view(cx);
        let newest_first = files::Sort {
            by: files::SortBy::Modified,
            descending: true,
        };
        let sort = (self.location == Location::Recent).then_some(newest_first);
        self.table
            .update(cx, |table, _| table.delegate_mut().hit_sort = sort);
        self.searching.follow(&self.location, window, cx);
        self.address = None;
        self.filter = None;
        self.preview = None;
        self.rename_many = None;
        self.end_rename(cx);
        self.name_next = None;
        self.clear_message();
        self.typed.clear();
        self.load = None;
        self.sizes = FolderSizes::default();
        self.trail_width = px(0.); // Scrolls to the end of the new path.
        match self.location.clone() {
            Location::ThisPc => {
                let content = Content::Drives(self.drives.read(cx).list.clone());
                self.set_content(content, target.selected.as_slice(), true, cx);
            }
            Location::Search(_) => {
                self.set_content(Content::Loading(Instant::now()), &[], true, cx);
                let selected = target.selected.map(|name| Select::These(vec![name]));
                self.search(selected.unwrap_or(Select::First), cx);
            }
            Location::Recent => {
                self.set_content(Content::Loading(Instant::now()), &[], true, cx);
                self.search(Select::These(target.selected.into_iter().collect()), cx);
            }
            Location::Folder(path) => {
                self.set_content(Content::Loading(Instant::now()), &[], true, cx);
                self.start_load(path, target.selected.map(|name| vec![name]), true, cx);
            }
        }
        self.follow_map(window, cx);
        cx.emit(TabEvent::Moved);
    }

    /// Shows the location the way it was last time.
    fn set_view(&mut self, cx: &mut Context<Self>) {
        let tiles = self.views.read(cx).shows_tiles(&self.location);
        if tiles == self.grid.is_some() {
            return;
        }
        let size = self.views.read(cx).size;
        self.grid = tiles.then(|| cx.new(|cx| Grid::new(&self.table, cx)));
        self.table.update(cx, |table, cx| {
            let files = table.delegate_mut();
            files.tiles = tiles.then(|| Tiles::new(files.room, size));
            if let Some(row) = table.selected_row() {
                table::scroll_to(table, row, cx);
            }
        });
        cx.notify();
    }

    /// Tiles or the list, also the next time.
    pub fn show_tiles(&mut self, tiles: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.show_map(false, window, cx);
        let location = &self.location;
        let saved = self.views.update(cx, |views, _| views.set(location, tiles));
        self.report_view(saved, cx);
        self.set_view(cx);
        // Not while a name is edited.
        if !self.is_renaming() {
            self.focus(window, cx);
        }
    }

    fn report_view(&mut self, saved: std::io::Result<()>, cx: &mut Context<Self>) {
        if let Err(error) = saved {
            self.problem = Some(
                trf!(
                    "The view cannot be remembered: {error}",
                    "Die Ansicht lässt sich nicht merken: {error}"
                )
                .into(),
            );
            cx.notify();
        }
    }

    /// Larger or smaller tiles. The list comes before the smallest ones.
    pub fn zoom(&mut self, larger: bool, window: &mut Window, cx: &mut Context<Self>) {
        // It would lose what was typed so far.
        if self.is_renaming() || self.map().is_some() {
            return;
        }
        let size = self.views.read(cx).size;
        match (self.grid.is_some(), size.step(larger)) {
            (true, Some(size)) => self.set_tile_size(size, cx),
            (true, None) if !larger => self.show_tiles(false, window, cx),
            (false, _) if larger => self.show_tiles(true, window, cx),
            _ => {}
        }
    }

    pub fn set_tile_size(&mut self, size: TileSize, cx: &mut Context<Self>) {
        let saved = self.views.update(cx, |views, cx| {
            cx.notify();
            views.set_size(size)
        });
        self.report_view(saved, cx);
    }

    /// The wheel together with Ctrl.
    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        // One notch of a wheel is at least one line. Touchpads send little by
        // little.
        const NOTCH: f32 = 20.;
        self.wheel += f32::from(event.delta.pixel_delta(px(NOTCH)).y);
        if self.wheel.abs() >= NOTCH {
            let larger = self.wheel > 0.;
            self.wheel = 0.;
            self.zoom(larger, window, cx);
        }
    }

    /// Takes the wheel before the files scroll.
    fn render_wheel(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.modifiers.control
                        && hitbox.should_handle_scroll(window)
                    {
                        cx.stop_propagation();
                        let _ = this.update(cx, |this, cx| this.on_wheel(event, window, cx));
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    /// The switch between list and tiles.
    fn render_view(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        use gpui_kit::assets::IconName;
        let (icon, tip, tiles) = if self.grid.is_some() {
            (
                IconName::LayoutList,
                tr!(
                    "As a list (Ctrl+Shift+6). Change size: Ctrl+mouse wheel",
                    "Als Liste (Strg+Umschalt+6). Größe ändern: Strg+Mausrad"
                ),
                false,
            )
        } else {
            (
                IconName::LayoutGrid,
                tr!(
                    "As tiles (Ctrl+Shift+2 or Ctrl+mouse wheel)",
                    "Als Kacheln (Strg+Umschalt+2 oder Strg+Mausrad)"
                ),
                true,
            )
        };
        h_flex()
            .gap_1()
            .children(self.grid.is_some().then(|| self.render_order()))
            .child(
                Button::new("view")
                    .icon(icon)
                    .ghost()
                    .xsmall()
                    .tooltip(tip)
                    .tab_stop(false)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.show_tiles(tiles, window, cx)),
                    ),
            )
    }

    /// Tiles have no columns to click on.
    fn render_order(&self) -> impl IntoElement + use<> {
        let table = self.table.clone();
        Button::new("order")
            .icon(gpui_kit::assets::IconName::ArrowUpDown)
            .ghost()
            .xsmall()
            .tooltip(tr!("Sort", "Sortieren"))
            .tab_stop(false)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, cx| {
                let files = table.read(cx).delegate();
                let order = files.order();
                let item = |name: &'static str, checked: bool, to: Sort| {
                    let table = table.clone();
                    PopupMenuItem::new(name)
                        .checked(checked)
                        .on_click(move |_, _, cx| {
                            table.update(cx, |table, cx| {
                                table::sort_table(table, |files| files.set_order(to), cx);
                            });
                        })
                };
                let descending = order.is_some_and(|order| order.descending);
                let menu = files.columns().iter().fold(menu, |menu, &by| {
                    let checked = order.is_some_and(|order| order.by == by);
                    menu.item(item(by.title(), checked, Sort { by, descending }))
                });
                // The best hits first have no other direction.
                let Some(Sort { by, .. }) = order else {
                    return menu;
                };
                let ways = [
                    (tr!("Ascending", "Aufsteigend"), false),
                    (tr!("Descending", "Absteigend"), true),
                ];
                ways.into_iter()
                    .fold(menu.separator(), |menu, (name, way)| {
                        let to = Sort {
                            by,
                            descending: way,
                        };
                        menu.item(item(name, descending == way, to))
                    })
            })
    }

    /// Reads the open folder again, keeping selection and scroll position.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.reload_list(cx);
        self.reload_map(false, cx);
    }

    fn reload_list(&mut self, cx: &mut Context<Self>) {
        match self.location.clone() {
            Location::ThisPc => self.drives.update(cx, |drives, cx| drives.reload(cx)),
            Location::Search(_) | Location::Recent => self.search(Select::AsBefore, cx),
            Location::Folder(path) => self.start_load(path, None, false, cx),
        }
    }

    /// Without `selected` the selection stays as it is by then.
    fn start_load(
        &mut self,
        path: PathBuf,
        selected: Option<Vec<OsString>>,
        fresh: bool,
        cx: &mut Context<Self>,
    ) {
        let sort = self.table.read(cx).delegate().sort;
        let result = cx
            .background_executor()
            .spawn(async move { read(&path, sort) });
        self.load = Some(cx.spawn(async move |this, cx| {
            let slow = cx.background_executor().timer(LOADING_DELAY);
            let table = this.read_with(cx, |this, _| this.table.clone());
            if let (true, Ok(table)) = (fresh, table) {
                // Draws again once loading has become worth mentioning.
                cx.spawn(async move |cx| {
                    slow.await;
                    table.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
            let (listing, modified) = result.await;
            let _ = this.update(cx, |this, cx| {
                this.load = None;
                this.listed = modified;
                let content = match listing {
                    Ok(mut listing) => {
                        // The order may have been changed while loading.
                        let now = this.table.read(cx).delegate().sort;
                        if now != sort {
                            listing.sort(now);
                        }
                        // Shown until the new ones are here.
                        listing.set_folder_sizes(&this.sizes.known, now);
                        listing.filter(&this.filter_text(cx), now);
                        Content::Folder(listing)
                    }
                    Err(e) => Content::Failed(explain(&e).into()),
                };
                let selected = selected.unwrap_or_else(|| this.selected_names(cx));
                this.set_content(content, &selected, fresh, cx);
                this.ask_for_sizes(cx);
                cx.emit(TabEvent::Loaded);
            });
        }));
        cx.notify();
    }

    fn set_content(
        &mut self,
        content: Content,
        selected: &[OsString],
        fresh: bool,
        cx: &mut Context<Self>,
    ) {
        let reveal = std::mem::take(&mut self.reveal);
        let folder = self.location.path().map(Path::to_owned);
        let hits = match &self.location {
            location if location.is_inside() => Hits::Inside,
            location if location.has_hits() => Hits::Names,
            _ => Hits::No,
        };
        self.table.update(cx, |table, cx| {
            let files = table.delegate_mut();
            let columns = |files: &Files| (matches!(files.content, Content::Drives(_)), files.hits);
            let had_columns = columns(files);
            files.content = content;
            files.folder = folder;
            files.hits = hits;
            let has_columns = columns(files);
            if had_columns != has_columns {
                files.fit(px(files.room));
            }
            // Columns are only set up again when they differ, which keeps
            // widths the user has chosen.
            if had_columns != has_columns || !fresh {
                table.refresh(cx);
            }
            let row = table::select_names(table, selected, cx);
            if fresh || (reveal && row.is_some()) {
                table::scroll_to(table, row.unwrap_or(0), cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Path of a row and whether it is a folder.
    fn target(&self, row: usize, cx: &App) -> Option<(PathBuf, bool)> {
        match &self.table.read(cx).delegate().content {
            Content::Drives(drives) => drives.get(row).map(|d| (PathBuf::from(d.root()), true)),
            Content::Folder(listing) => {
                let entry = listing.entries.get(row)?;
                let path = self.table.read(cx).delegate().path_of(&entry.name)?;
                Some((path, entry.is_dir))
            }
            _ => None,
        }
    }

    fn open_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open_target(self.target(row, cx), window, cx);
    }

    fn open_target(
        &mut self,
        target: Option<(PathBuf, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_message();
        match target {
            Some((path, true)) => self.go_to(Location::Folder(path), window, cx),
            Some((path, false)) => self.open_file(path, cx),
            None => {}
        }
    }

    pub fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.chosen(cx);
        if target.is_some() {
            self.open_target(target, window, cx);
        }
    }

    pub fn selected_folder(&self, cx: &App) -> Option<Location> {
        let (path, is_dir) = self.chosen(cx)?;
        is_dir.then_some(Location::Folder(path))
    }

    fn clear_message(&mut self) {
        self.problem = None;
        self.notice = None;
    }

    fn filter_text(&self, cx: &App) -> String {
        let filter = self.filter.as_ref();
        filter.map_or(String::new(), |(input, _)| {
            input.read(cx).value().to_string()
        })
    }

    /// Opens the filter, or goes back to it.
    pub fn edit_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.location.path().is_none() {
            return;
        }
        // Only the list is filtered.
        self.show_map(false, window, cx);
        if self.filter.is_none() {
            let hint = tr!("Filter folder", "Ordner filtern");
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            let events =
                cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => this.apply_filter(cx),
                    InputEvent::PressEnter { .. } => this.focus_list(window, cx),
                    _ => {}
                });
            self.filter = Some((input, events));
        }
        if let Some((input, _)) = &self.filter {
            input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        cx.notify();
    }

    /// False if there was no filter.
    pub fn close_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let filtered = self.filter.take().is_some();
        if filtered {
            self.apply_filter(cx);
            self.focus(window, cx);
        }
        filtered
    }

    /// Goes from the filter to the files it left.
    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let text = self.filter_text(cx);
        let selected = self.selected_names(cx);
        self.table.update(cx, |table, cx| {
            let sort = table.delegate().sort;
            let Content::Folder(listing) = &mut table.delegate_mut().content else {
                return;
            };
            listing.filter(&text, sort);
            // Something is always selected, so that Enter can open it.
            let first = (!text.is_empty() && !listing.entries.is_empty()).then_some(0);
            table.refresh(cx);
            let kept = table::select_names(table, &selected, cx);
            if let (None, Some(first)) = (kept, first) {
                table.set_selected_row(first, cx);
            }
            if let Some(row) = kept.or(first) {
                table::scroll_to(table, row, cx);
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Shows the selected file, or closes the preview. False while typing a
    /// name, where the space bar belongs to the name.
    pub fn toggle_preview(&mut self, cx: &mut Context<Self>) -> bool {
        if self.typed_at.elapsed() < TYPING && !self.typed.is_empty() {
            return false;
        }
        if !self.close_preview(cx) && self.selected_file(cx).is_some() {
            let preview = cx.new(|cx| Preview::new(false, cx));
            let closed = cx.subscribe(&preview, |this, _, _: &DismissEvent, cx| {
                this.close_preview(cx);
            });
            self.preview = Some((preview, closed));
            self.update_preview(cx);
        }
        cx.notify();
        true
    }

    /// False if there was none.
    pub fn close_preview(&mut self, cx: &mut Context<Self>) -> bool {
        cx.notify();
        self.preview.take().is_some()
    }

    /// Path and details of the selected entry in a folder.
    pub fn selected_file(&self, cx: &App) -> Option<(Subject, String)> {
        if self.map().is_some() {
            return None;
        }
        let table = self.table.read(cx);
        let Content::Folder(listing) = &table.delegate().content else {
            return None;
        };
        let entry = listing.entries.get(table.selected_row()?)?;
        let mut details = vec![listing.kind(entry).to_owned()];
        details.extend(entry.size.map(files::format_size));
        details.push(files::format_time(entry.modified));
        let search = self.location.search().filter(|search| search.inside);
        let subject = Subject {
            path: table.delegate().path_of(&entry.name)?,
            modified: entry.modified,
            size: entry.size,
            text: search.map(|search| search.text.clone()),
        };
        Some((subject, details.join("  ·  ")))
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        // Nothing is selected for a moment while a folder is read again.
        if let (Some((preview, _)), Some((subject, details))) =
            (&self.preview, self.selected_file(cx))
        {
            preview.update(cx, |preview, cx| preview.show(subject, details, cx));
        }
    }

    /// What another pane needs to be compared with this one.
    pub fn names(&self, cx: &App) -> Option<Names> {
        match &self.table.read(cx).delegate().content {
            Content::Folder(listing) if self.location.path().is_some() => Some(listing.by_name()),
            _ => None,
        }
    }

    pub fn compare_with(&mut self, other: Option<Rc<Names>>, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            let files = table.delegate_mut();
            self.differences = match (&files.content, &other) {
                (Content::Folder(listing), Some(other)) => Some(listing.count_differences(other)),
                _ => None,
            };
            files.other = other;
            cx.notify();
        });
        cx.notify();
    }

    /// The selected files, or the open folder.
    pub fn copy_path(&mut self, cx: &mut Context<Self>) {
        let rows = self.table.read(cx).selected_rows(cx).into_iter();
        let mut paths: Vec<_> = match self.map() {
            Some(_) => self.chosen(cx).into_iter().map(|(path, _)| path).collect(),
            None => rows
                .filter_map(|row| Some(self.target(row, cx)?.0))
                .collect(),
        };
        if paths.is_empty() {
            paths.extend(self.location.path().map(Path::to_owned));
        }
        let notice = match &paths[..] {
            [] => return,
            [path] => trf!("Path copied: {}", "Pfad kopiert: {}", path.display()),
            paths => trf!(
                "{} paths copied",
                "{} Pfade kopiert",
                group_digits(paths.len())
            ),
        };
        // In quotes, like Windows Explorer does.
        let lines = paths.iter().map(|path| format!("\"{}\"", path.display()));
        let text = lines.collect::<Vec<_>>().join("\r\n");
        self.clear_message();
        self.notice = Some(notice.into());
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        cx.notify();
    }

    fn open_terminal(&mut self, cx: &mut Context<Self>) {
        self.clear_message();
        if let Some(path) = self.location.path()
            && let Err(error) = crate::shell::open_terminal(path)
        {
            self.problem = Some(
                trf!(
                    "The terminal cannot be opened: {error}",
                    "Das Terminal lässt sich nicht öffnen: {error}"
                )
                .into(),
            );
        }
        cx.notify();
    }

    pub fn toggle_favorite(&mut self, cx: &mut Context<Self>) {
        let saved = self
            .favorites
            .update(cx, |favorites, cx| favorites.toggle(&self.location, cx));
        if let Err(error) = saved {
            self.problem = Some(
                trf!(
                    "Favorites cannot be saved: {error}",
                    "Favoriten lassen sich nicht speichern: {error}"
                )
                .into(),
            );
            cx.notify();
        }
    }

    pub fn close_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address = None;
        self.focus(window, cx);
        cx.notify();
    }

    fn open_file(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let opened = cx
            .background_executor()
            .spawn(async move { crate::shell::open(&path) });
        cx.spawn(async move |this, cx| {
            if let Err(message) = opened.await {
                let _ = this.update(cx, |this, cx| {
                    this.problem = Some(message.into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn edit_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = match self.location.path() {
            Some(path) => path.display().to_string(),
            None => String::new(),
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(text));
        let events = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().to_string();
                    this.enter_address(&text, window, cx);
                }
                InputEvent::Blur => {
                    this.address = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        self.address = Some((input, events));
        cx.notify();
    }

    pub fn enter_address(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(location) = Location::parse(text) else {
            self.problem = Some(
                trf!(
                    "“{}” is not a full path.",
                    "„{}“ ist kein vollständiger Pfad.",
                    text.trim()
                )
                .into(),
            );
            cx.notify();
            return;
        };
        let Some(path) = location.path().map(Path::to_owned) else {
            self.go_to(location, window, cx);
            return;
        };
        let is_file = {
            let path = path.clone();
            cx.background_executor()
                .spawn(async move { path.is_file() })
        };
        cx.spawn_in(window, async move |this, cx| {
            let is_file = is_file.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if is_file {
                    this.address = None;
                    this.focus(window, cx);
                    this.open_file(path, cx);
                } else {
                    this.go_to(location, window, cx);
                }
            });
        })
        .detach();
    }

    /// Typing jumps to the next name that starts with the typed letters.
    pub fn type_ahead(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let Some(text) = event.keystroke.key_char.as_deref() else {
            return;
        };
        if modifiers.control != modifiers.alt // AltGr reports both.
            || text.chars().any(char::is_control)
            || !self.table.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let continued = self.typed_at.elapsed() < TYPING && !self.typed.is_empty();
        if !continued {
            if text == " " {
                return;
            }
            self.typed.clear();
        }
        self.typed_at = Instant::now();
        // The same letter again steps through the names starting with it.
        let repeated = self.typed == text;
        if !repeated {
            self.typed.push_str(text);
        }
        let step = !continued || repeated;
        self.table.update(cx, |table, cx| {
            let start = table
                .selected_row()
                .map_or(0, |row| row + usize::from(step));
            if let Some(row) = table.delegate().find_prefix(&self.typed, start) {
                table.set_selected_row(row, cx);
                table::scroll_to(table, row, cx);
            }
        });
        cx.stop_propagation();
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, icon, tip: &'static str| {
            Button::new(id)
                .icon(icon)
                .ghost()
                .small()
                .tooltip(tip)
                .tab_stop(false)
        };
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                button(
                    "back",
                    IconName::ArrowLeft,
                    tr!("Back (Alt+Left)", "Zurück (Alt+Links)"),
                )
                .disabled(!self.history.can_go_back())
                .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx))),
            )
            .child(
                button(
                    "forward",
                    IconName::ArrowRight,
                    tr!("Forward (Alt+Right)", "Vorwärts (Alt+Rechts)"),
                )
                .disabled(!self.history.can_go_forward())
                .on_click(cx.listener(|this, _, window, cx| this.go_forward(window, cx))),
            )
            .child(
                button(
                    "up",
                    IconName::ArrowUp,
                    tr!("Up (Alt+Up)", "Nach oben (Alt+Hoch)"),
                )
                .disabled(self.location.parent().is_none())
                .on_click(cx.listener(|this, _, window, cx| this.go_up(window, cx))),
            )
            .child(
                button(
                    "reload",
                    IconName::RefreshCw,
                    tr!("Refresh (F5)", "Aktualisieren (F5)"),
                )
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
            )
            .child(self.render_address(cx))
            .when(self.location.path().is_some(), |bar| {
                bar.child(
                    button(
                        "new-folder",
                        IconName::Folder,
                        tr!(
                            "New folder (Ctrl+Shift+N)",
                            "Neuer Ordner (Strg+Umschalt+N)"
                        ),
                    )
                    .icon(gpui_kit::assets::IconName::FolderPlus)
                    .on_click(cx.listener(|this, _, window, cx| this.new_folder(window, cx))),
                )
            })
            .when_some(
                self.favorites.read(cx).contains(&self.location),
                |bar, pinned| {
                    let (icon, tip) = if pinned {
                        (
                            IconName::StarFill,
                            tr!("Remove from favorites", "Aus Favoriten entfernen"),
                        )
                    } else {
                        (
                            IconName::Star,
                            tr!("Add to favorites", "Zu Favoriten hinzufügen"),
                        )
                    };
                    bar.child(
                        button("favorite", icon, tip)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_favorite(cx))),
                    )
                },
            )
            .when(self.location.path().is_some(), |bar| {
                bar.child(
                    button(
                        "filter",
                        IconName::Search,
                        tr!("Filter folder (Ctrl+F)", "Ordner filtern (Strg+F)"),
                    )
                    .icon(gpui_kit::assets::IconName::Funnel)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if !this.close_filter(window, cx) {
                            this.edit_filter(window, cx);
                        }
                    })),
                )
                .when(self.has_map(), |bar| {
                    let tip = tr!(
                        "What takes up room here? (Ctrl+Shift+M)",
                        "Was belegt hier Platz? (Strg+Umschalt+M)"
                    );
                    bar.child(
                        button("map", IconName::Search, tip)
                            .icon(gpui_kit::assets::IconName::ChartPie)
                            .selected(self.map().is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_map(window, cx)),
                            ),
                    )
                })
                .child(
                    button(
                        "terminal",
                        IconName::SquareTerminal,
                        tr!("Open terminal here", "Terminal hier öffnen"),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.open_terminal(cx))),
                )
            })
            .child(self.render_search(cx))
    }

    fn render_address(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some((input, _)) = &self.address {
            return div()
                .key_context("Address")
                .flex_1()
                .child(Input::new(input).small())
                .into_any_element();
        }
        let steps = self.location.trail();
        let last = steps.len() - 1;
        let tab = cx.entity();
        let trail = h_flex()
            .id("address")
            .w_full()
            .h_7()
            .px_1()
            .overflow_x_scroll()
            .track_scroll(&self.trail_scroll)
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().input)
            .children(
                steps
                    .into_iter()
                    .enumerate()
                    .map(|(index, (name, target))| {
                        let in_new_tab = target.clone();
                        h_flex()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id(("step", index))
                                    .px_1p5()
                                    .rounded(cx.theme().radius)
                                    .hover(|step| step.bg(cx.theme().secondary))
                                    .child(name)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.go_to(target.clone(), window, cx);
                                    }))
                                    .on_aux_click(cx.listener(
                                        move |_, click: &ClickEvent, _, cx| {
                                            if click.is_middle_click() {
                                                cx.emit(TabEvent::OpenTab(in_new_tab.clone()));
                                            }
                                        },
                                    )),
                            )
                            .when(index < last, |step| {
                                let color = cx.theme().muted_foreground;
                                step.child(
                                    Icon::new(IconName::ChevronRight).xsmall().text_color(color),
                                )
                            })
                    }),
            )
            .on_click(cx.listener(|this, _, window, cx| this.edit_address(window, cx)));
        div()
            .flex_1()
            .min_w_0()
            // The end of a long path matters most. Measured out here, as this
            // adds a child, which would count as a step in the trail.
            .on_prepaint(move |bounds, _, cx| {
                tab.update(cx, |tab, _| {
                    if tab.trail_width != bounds.size.width {
                        tab.trail_width = bounds.size.width;
                        tab.trail_scroll.scroll_to_item(last);
                    }
                });
            })
            .child(trail)
            .into_any_element()
    }

    /// Lies behind the files and gets the mouse where there are none, also
    /// beside the names in the list.
    fn render_behind(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let table = self.table.entity_id();
        let has_files = matches!(self.table.read(cx).delegate().content, Content::Folder(_));
        let tab = cx.entity();
        self.over_files(div())
            .id("behind")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, _| this.pressed = event.position),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                let keys = event.modifiers();
                if !keys.control && !keys.shift {
                    this.table.update(cx, |table, cx| table.clear_selection(cx));
                }
            }))
            .when(has_files, |behind| {
                behind.on_drag(Framing(table), move |_, grabbed, window, cx| {
                    tab.update(cx, |this, cx| {
                        let (table, pressed) = (this.table.clone(), this.pressed);
                        let frame = cx.new(|cx| Frame::new(table, grabbed, pressed, window, cx));
                        cx.observe(&frame, |_, _, cx| cx.notify()).detach();
                        this.frame = frame.downgrade();
                        cx.notify();
                        frame
                    })
                })
            })
            .on_drag_move::<Framing>(cx.listener(move |this, event, _, cx| {
                let event: &DragMoveEvent<Framing> = event;
                if *event.drag(cx) == Framing(table) {
                    let (mouse, body) = (event.event.position, event.bounds);
                    let _ = this
                        .frame
                        .update(cx, |frame, cx| frame.move_to(mouse, body, cx));
                }
            }))
    }

    /// Covers the files, but not the header of the list.
    fn over_files(&self, element: Div) -> Div {
        let header = match self.grid {
            Some(_) => px(0.),
            None => frame::row_height(),
        };
        element.absolute().inset_0().top(header)
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.table.read(cx);
        let count = match &table.delegate().content {
            Content::Folder(_) | Content::Loading(_) if self.location.is_inside() => String::new(),
            Content::Drives(drives) => trf!("{} drives", "{} Laufwerke", drives.len()),
            Content::Folder(listing) if self.location.has_hits() => {
                let recent = self.location == Location::Recent;
                self.searching.status(listing.entries.len(), recent)
            }
            Content::Folder(listing) if listing.total() > listing.entries.len() => trf!(
                "{} of {} items",
                "{} von {} Elementen",
                group_digits(listing.entries.len()),
                group_digits(listing.total())
            ),
            Content::Folder(listing) => match listing.entries.len() {
                1 => tr!("1 item", "1 Element").into(),
                n => trf!("{} items", "{} Elemente", group_digits(n)),
            },
            _ => String::new(),
        };
        let selected = match self.map() {
            Some(_) => 0,
            None => table.selected_row_count(cx),
        };
        let count = match selected {
            _ if self.map().is_some() => {
                let map = self.map().map(|map| map.read(cx).status());
                map.unwrap_or_default()
            }
            0 | 1 => count,
            selected if count.is_empty() => {
                trf!("{} selected", "{} markiert", group_digits(selected))
            }
            selected => trf!(
                "{count}, {} selected",
                "{count}, {} markiert",
                group_digits(selected)
            ),
        };
        h_flex()
            .flex_shrink_0()
            .justify_between()
            .px_3()
            .py_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .border_t_1()
            .border_color(cx.theme().border)
            .children(self.render_progress(cx))
            .child(div().min_w_0().truncate().child(count))
            .when_some(self.differences, |bar, (missing, changed)| {
                let text = if missing + changed == 0 {
                    tr!("No differences", "Keine Unterschiede").into()
                } else {
                    let (missing, changed) = (group_digits(missing), group_digits(changed));
                    trf!(
                        "+ {missing} only here   ≠ {changed} different",
                        "+ {missing} nur hier   ≠ {changed} verschieden"
                    )
                };
                bar.child(text)
            })
            .when_some(self.notice.clone(), |bar, notice| {
                bar.child(div().truncate().child(notice))
            })
            .when_some(self.problem.clone(), |bar, problem| {
                bar.child(div().text_color(cx.theme().danger).child(problem))
            })
            .when(self.location != Location::ThisPc, |bar| {
                bar.child(self.render_view(cx))
            })
    }
}

impl Render for FolderTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let table = self.table.clone();
        let tile_size = self.views.read(cx).size;
        let list = div().flex_1().min_h_0().border_1();
        let list = list.border_color(cx.theme().transparent);
        let list = match self.location.path() {
            Some(folder) => {
                let color = cx.theme().primary;
                let on_drop = self.table.read(cx).delegate().on_drop.clone();
                drop_target(list, folder.into(), move |s| s.border_color(color), on_drop)
            }
            None => list,
        };
        v_flex()
            .size_full()
            .child(self.render_toolbar(cx))
            .children(self.render_scope(cx))
            .when_some(self.filter.as_ref(), |view, (input, _)| {
                view.child(
                    div()
                        .key_context("Filter")
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(Input::new(input).small()),
                )
            })
            .child(match self.map() {
                Some(map) => list.child(map.clone()),
                None => list.child(
                    div()
                        .relative()
                        .size_full()
                        .child(self.render_behind(cx))
                        .child(match &self.grid {
                            Some(grid) => grid.clone().into_any_element(),
                            None => DataTable::new(&self.table)
                                .bordered(false)
                                .small()
                                // The selected row shows the focus.
                                .focus_ring(false)
                                .accessibility_label(tr!("Files", "Dateien"))
                                .into_any_element(),
                        })
                        .children(
                            self.frame
                                .upgrade()
                                .filter(|_| cx.has_active_drag())
                                .map(|frame| self.over_files(div()).child(frame.read(cx).draw(cx))),
                        )
                        .child(self.render_wheel(cx))
                        .on_prepaint(move |bounds, _, cx| {
                            table.update(cx, |table, cx| {
                                // Setting up the columns again drops widths the
                                // user has chosen, so only when they must change.
                                if table.delegate_mut().fit(bounds.size.width) {
                                    table.refresh(cx);
                                    cx.notify();
                                }
                                let lead = table.selected_row();
                                let tiles = table.delegate_mut().tiles.as_mut();
                                if tiles.is_some_and(|tiles| {
                                    tiles.fit(bounds.size.width.into(), tile_size, lead)
                                }) {
                                    cx.notify();
                                }
                            });
                        }),
                ),
            })
            .child(self.render_status(cx))
    }
}

fn explain(error: &std::io::Error) -> String {
    match error.kind() {
        std::io::ErrorKind::NotFound => tr!(
            "This folder no longer exists.",
            "Dieser Ordner ist nicht mehr vorhanden."
        )
        .into(),
        std::io::ErrorKind::PermissionDenied => tr!(
            "No access to this folder.",
            "Kein Zugriff auf diesen Ordner."
        )
        .into(),
        _ => trf!(
            "The folder cannot be opened: {error}",
            "Der Ordner lässt sich nicht öffnen: {error}"
        ),
    }
}

fn group_digits(number: usize) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push_str(files::separator(LOCALE_STHOUSAND));
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::group_digits;

    #[core::prelude::v1::test]
    fn groups_digits() {
        let numbers = [0, 999, 1000, 100_000, 1_234_567].map(group_digits);
        assert_eq!(numbers, ["0", "999", "1,000", "100,000", "1,234,567"]);
    }
}
