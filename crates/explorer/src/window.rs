//! The explorer window: sidebar and one or two panes with tabs.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Selectable as _, Sizable as _, Theme, h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::drag::{Dragged, OnDrop, drop_target, target_color};
use crate::drag_out;
use crate::drives::Drives;
use crate::favorites::Favorites;
use crate::files;
use crate::grid::TileSize;
use crate::history::{History, Location, Visit};
use crate::preview::Preview;
use crate::search::{MapSource, SizeSource, Source};
use crate::store::{Dock, PaneTabs, Session, Store};
use crate::tab::{FolderTab, Shared, TabEvent};
use crate::table::drive_icon;
use crate::thumbs::{PictureSource, Thumb, Thumbs};
use crate::views::Views;

actions!(
    explorer,
    [
        Open,
        OpenInTab,
        GoBack,
        GoForward,
        GoUp,
        Reload,
        EditAddress,
        CloseAddress,
        EditFilter,
        CloseFilter,
        EditSearch,
        SearchInside,
        LeaveSearch,
        ShowInFolder,
        FocusList,
        CopyPath,
        QuickLook,
        DockPreview,
        CutFiles,
        CopyFiles,
        PasteFiles,
        Recycle,
        DeleteForever,
        Rename,
        CancelRename,
        ShowBlockers,
        ShowWindowsMenu,
        NewFolder,
        Undo,
        NewTab,
        CloseTab,
        ReopenTab,
        NextTab,
        PreviousTab,
        Split,
        OtherPane,
        ShowTiles,
        ShowList,
        ToggleMap,
        ZoomIn,
        ZoomOut,
        ZoomReset
    ]
);

/// Counts from 0; the last stands for the last tab, as in browsers.
#[derive(Clone, Copy, PartialEq, Action)]
#[action(namespace = explorer, no_json)]
struct SelectTab(usize);

const CONTEXT: &str = "Explorer";
const LAST_TAB: usize = 8;
/// Changes in quick succession are saved together.
const SAVE_AFTER: Duration = Duration::from_millis(500);
/// How many closed tabs can be brought back.
const REMEMBER_CLOSED: usize = 20;

pub fn bind_keys(cx: &mut App) {
    // First, so that closing the filter comes before clearing the selection.
    crate::grid::bind_keys(cx);
    crate::disk_map::bind_keys(cx);
    // Not while a name is edited within the list.
    let list = Some("(Explorer && !Renaming) > DataTable");
    let anywhere = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("enter", Open, list),
        KeyBinding::new("ctrl-enter", OpenInTab, list),
        KeyBinding::new("backspace", GoBack, list),
        KeyBinding::new("alt-left", GoBack, anywhere),
        KeyBinding::new("alt-right", GoForward, anywhere),
        KeyBinding::new("alt-up", GoUp, anywhere),
        KeyBinding::new("f5", Reload, anywhere),
        KeyBinding::new("ctrl-l", EditAddress, anywhere),
        KeyBinding::new("alt-d", EditAddress, anywhere),
        KeyBinding::new("escape", CloseAddress, Some("Address > Input")),
        KeyBinding::new("ctrl-f", EditFilter, anywhere),
        KeyBinding::new("escape", CloseFilter, list),
        KeyBinding::new("escape", CloseFilter, Some("Filter > Input")),
        KeyBinding::new("down", FocusList, Some("Filter > Input")),
        KeyBinding::new("ctrl-e", EditSearch, anywhere),
        KeyBinding::new("ctrl-shift-f", SearchInside, anywhere),
        KeyBinding::new("escape", LeaveSearch, Some("Search > Input")),
        KeyBinding::new("down", FocusList, Some("Search > Input")),
        KeyBinding::new("space", QuickLook, list),
        KeyBinding::new("alt-p", DockPreview, anywhere),
        KeyBinding::new("ctrl-x", CutFiles, list),
        KeyBinding::new("ctrl-c", CopyFiles, list),
        KeyBinding::new("ctrl-v", PasteFiles, list),
        KeyBinding::new("delete", Recycle, list),
        KeyBinding::new("shift-delete", DeleteForever, list),
        KeyBinding::new("f2", Rename, list),
        KeyBinding::new("ctrl-shift-n", NewFolder, list),
        KeyBinding::new("ctrl-z", Undo, list),
        KeyBinding::new("shift-f10", ShowWindowsMenu, list),
        KeyBinding::new("escape", CancelRename, Some("Rename > Input")),
        KeyBinding::new("escape", CancelRename, Some("RenameMany")),
        KeyBinding::new("escape", CancelRename, Some("RenameMany > Input")),
        // They would move the selection in the list around it.
        KeyBinding::new("up", NoAction {}, Some("Rename > Input")),
        KeyBinding::new("down", NoAction {}, Some("Rename > Input")),
        KeyBinding::new("pageup", NoAction {}, Some("Rename > Input")),
        KeyBinding::new("pagedown", NoAction {}, Some("Rename > Input")),
        KeyBinding::new("ctrl-shift-c", CopyPath, anywhere),
        KeyBinding::new("ctrl-t", NewTab, anywhere),
        KeyBinding::new("ctrl-w", CloseTab, anywhere),
        KeyBinding::new("ctrl-shift-t", ReopenTab, anywhere),
        KeyBinding::new("ctrl-tab", NextTab, anywhere),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, anywhere),
        KeyBinding::new("ctrl-shift-d", Split, anywhere),
        KeyBinding::new("ctrl-shift-m", ToggleMap, anywhere),
        KeyBinding::new("ctrl-+", ZoomIn, anywhere),
        // The same key on other keyboards.
        KeyBinding::new("ctrl-=", ZoomIn, anywhere),
        KeyBinding::new("ctrl--", ZoomOut, anywhere),
        KeyBinding::new("ctrl-0", ZoomReset, anywhere),
        KeyBinding::new("f6", OtherPane, anywhere),
    ]);
    // Which character Shift and a digit give depends on the keyboard.
    let views: [(&str, Box<dyn Action>); 2] = [
        ("ctrl-shift-2", Box::new(ShowTiles)),
        ("ctrl-shift-6", Box::new(ShowList)),
    ];
    let context = KeyBindingContextPredicate::parse(CONTEXT).ok().map(Rc::new);
    let views: Vec<_> = views
        .into_iter()
        .filter_map(|(keys, action)| {
            KeyBinding::load(keys, action, context.clone(), false, None, cx).ok()
        })
        .collect();
    cx.bind_keys(views);
    let numbers = [
        "ctrl-1", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5", "ctrl-6", "ctrl-7", "ctrl-8", "ctrl-9",
    ];
    cx.bind_keys(
        (0..)
            .zip(numbers)
            .map(|(tab, keys)| KeyBinding::new(keys, SelectTab(tab), anywhere)),
    );
}

struct OpenedTab {
    view: Entity<FolderTab>,
    _events: [Subscription; 2],
}

/// Never without tabs.
struct Pane {
    tabs: Vec<OpenedTab>,
    current: usize,
    scroll: ScrollHandle,
}

impl Pane {
    fn new(tab: OpenedTab) -> Self {
        Self {
            tabs: vec![tab],
            current: 0,
            scroll: ScrollHandle::new(),
        }
    }

    fn select(&mut self, tab: usize) {
        self.current = tab;
        self.scroll.scroll_to_item(tab);
    }
}

pub struct ExplorerWindow {
    shared: Shared,
    store: Store,
    /// Last saved tabs. `None` in windows whose tabs are not remembered.
    saved: Option<Session>,
    save: Option<Task<()>>,
    /// One, or two side by side.
    panes: Vec<Pane>,
    active: usize,
    comparing: bool,
    /// Beside the panes, for the file selected last.
    preview: Option<(Entity<Preview>, Subscription)>,
    dock: Dock,
    /// Tabs with marks.
    compared: Vec<Entity<FolderTab>>,
    closed: Vec<(Visit, History)>,
    _subscriptions: [Subscription; 3],
}

impl ExplorerWindow {
    /// Without `start` it continues with the tabs of last time, and remembers
    /// them for the next.
    pub fn new(
        start: Option<Location>,
        store: Store,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !cx.has_global::<Source>() {
            cx.set_global(Source::service());
        }
        if !cx.has_global::<SizeSource>() {
            // Tests must not depend on what is installed.
            cx.set_global(if cfg!(test) {
                SizeSource::new(|_| None)
            } else {
                SizeSource::service()
            });
        }
        if !cx.has_global::<MapSource>() {
            cx.set_global(if cfg!(test) {
                MapSource::new(|_| Ok(Default::default()))
            } else {
                MapSource::service()
            });
        }
        if !cx.has_global::<PictureSource>() {
            cx.set_global(if cfg!(test) {
                PictureSource::new(|_, _| Thumb::Nothing)
            } else {
                PictureSource::windows()
            });
        }
        let drives = cx.new(Drives::new);
        let favorites = cx.new(|_| Favorites::new(store.clone()));
        let subscriptions = [
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
            }),
            cx.observe(&drives, |_, _, cx| cx.notify()),
            cx.observe(&favorites, |_, _, cx| cx.notify()),
        ];
        let mut this = Self {
            shared: Shared {
                drives,
                favorites,
                changes: cx.new(|_| Default::default()),
                views: cx.new(|_| Views::new(store.clone())),
                thumbs: cx.new(|_| Thumbs::new()),
            },
            saved: start.is_none().then(Session::default),
            store,
            save: None,
            panes: Vec::new(),
            active: 0,
            comparing: false,
            preview: None,
            dock: Dock::default(),
            compared: Vec::new(),
            closed: Vec::new(),
            _subscriptions: subscriptions,
        };
        let session = this.saved.as_ref().and_then(|_| this.store.session());
        for tabs in session.iter().flat_map(|session| &session.panes) {
            let mut views = tabs.locations().map(|location| {
                this.create_tab(location.into(), History::default(), false, window, cx)
            });
            let mut pane = Pane::new(views.next().expect("saved panes have tabs"));
            pane.tabs.extend(views);
            pane.select(tabs.current);
            this.panes.push(pane);
        }
        this.active = session.map_or(0, |session| session.active);
        if this.panes.is_empty() {
            let start = start.unwrap_or(Location::ThisPc);
            let tab = this.create_tab(start.into(), History::default(), true, window, cx);
            this.panes.push(Pane::new(tab));
        }
        this.dock = this.store.dock();
        this.show_preview(this.dock.shown, cx);
        this.tabs_changed(window, cx);
        let view = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = view.update(cx, |this, cx| this.save_now(cx));
            true
        });
        this
    }

    pub fn current_tab(&self) -> &Entity<FolderTab> {
        let pane = &self.panes[self.active];
        &pane.tabs[pane.current].view
    }

    /// One per pane.
    pub fn visible_tabs(&self) -> impl Iterator<Item = &Entity<FolderTab>> {
        self.panes.iter().map(|pane| &pane.tabs[pane.current].view)
    }

    pub fn go_to(&mut self, location: Location, window: &mut Window, cx: &mut Context<Self>) {
        self.in_tab(window, cx, |tab, window, cx| {
            tab.go_to(location, window, cx)
        });
    }

    /// Does something in the current tab.
    fn in_tab(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FolderTab, &mut Window, &mut Context<FolderTab>),
    ) {
        self.current_tab()
            .clone()
            .update(cx, |tab, cx| f(tab, window, cx));
    }

    fn create_tab(
        &self,
        start: Visit,
        history: History,
        load: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> OpenedTab {
        let shared = self.shared.clone();
        let view = cx.new(|cx| FolderTab::new(start, history, load, shared, window, cx));
        let events = cx.subscribe_in(&view, window, |this, tab, event, window, cx| match event {
            TabEvent::Moved => this.tabs_changed_quietly(window, cx),
            TabEvent::Loaded => {
                tab.update(cx, |tab, cx| tab.listed(window, cx));
                this.update_comparison(cx);
            }
            // Without waiting until they notice by themselves.
            TabEvent::Changed => {
                let others: Vec<_> = this.visible_tabs().filter(|t| *t != tab).cloned().collect();
                for other in others {
                    other.update(cx, |other, cx| other.others_changed(cx));
                }
            }
            TabEvent::OpenTab(location) => {
                let pane = this
                    .panes
                    .iter()
                    .position(|p| p.tabs.iter().any(|t| t.view == *tab));
                if let Some(pane) = pane {
                    this.open_in_background(pane, location.clone(), window, cx);
                }
            }
        });
        // Also when another file is selected.
        let selection = cx.observe(&view, |this, tab, cx| {
            if this.panes.get(this.active).is_some() && *this.current_tab() == tab {
                this.update_preview(cx);
            }
        });
        OpenedTab {
            view,
            _events: [events, selection],
        }
    }

    /// Files dropped outside of the lists are up to the current tab.
    fn on_drop(&self, cx: &Context<Self>) -> OnDrop {
        let this = cx.weak_entity();
        Rc::new(move |change, window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.in_tab(window, cx, |tab, window, cx| {
                    tab.change(change, None, window, cx);
                });
            });
        })
    }

    /// Puts a tab after the current one and shows it.
    fn open_tab(
        &mut self,
        start: Visit,
        history: History,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.create_tab(start, history, true, window, cx);
        let pane = &mut self.panes[self.active];
        pane.tabs.insert(pane.current + 1, tab);
        pane.select(pane.current + 1);
        self.tabs_changed(window, cx);
    }

    pub fn open_in_background(
        &mut self,
        pane: usize,
        location: Location,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.create_tab(location.into(), History::default(), true, window, cx);
        // At the end, so that several opened in a row keep their order.
        self.panes[pane].tabs.push(tab);
        self.save_soon(cx);
        cx.notify();
    }

    /// The last tab of a pane closes the pane, the very last one the window.
    fn close_tab(&mut self, pane: usize, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes.len() == 1 && self.panes[0].tabs.len() == 1 {
            self.save_now(cx);
            window.remove_window();
            return;
        }
        let tabs = &mut self.panes[pane];
        let closed = tabs.tabs.remove(tab);
        // The tab that moves into the gap becomes current, otherwise the last.
        if tab < tabs.current || tabs.current == tabs.tabs.len() {
            tabs.current = tabs.current.saturating_sub(1);
        }
        if tabs.tabs.is_empty() {
            self.panes.remove(pane);
            self.active = 0;
        }
        self.closed
            .push(closed.view.update(cx, |tab, cx| tab.take_parts(cx)));
        if self.closed.len() > REMEMBER_CLOSED {
            self.closed.remove(0);
        }
        self.tabs_changed(window, cx);
    }

    fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((visit, history)) = self.closed.pop() {
            self.open_tab(visit, history, window, cx);
        }
    }

    fn select_tab(&mut self, pane: usize, tab: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = pane;
        self.panes[pane].select(tab);
        self.tabs_changed(window, cx);
    }

    /// Goes `step` tabs to the right, starting over at the end.
    fn step_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = &self.panes[self.active];
        let next = (pane.current as isize + step).rem_euclid(pane.tabs.len() as isize);
        self.select_tab(self.active, next as usize, window, cx);
    }

    /// Shows the current folder in a second pane as well. With two panes, puts
    /// all tabs back into one.
    pub fn split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panes.len() == 1 {
            let visit = self.current_tab().read(cx).visit(cx);
            let tab = self.create_tab(visit, History::default(), true, window, cx);
            self.panes.push(Pane::new(tab));
            self.active = 1;
        } else {
            let right = self.panes.remove(1);
            let left = &mut self.panes[0];
            if self.active == 1 {
                left.current = left.tabs.len() + right.current;
            }
            left.tabs.extend(right.tabs);
            left.select(left.current);
            self.active = 0;
        }
        self.tabs_changed(window, cx);
    }

    fn activate_pane(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != pane && pane < self.panes.len() {
            self.active = pane;
            self.tabs_changed(window, cx);
        }
    }

    fn tabs_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs_changed_quietly(window, cx);
        self.in_tab(window, cx, |tab, window, cx| tab.focus(window, cx));
    }

    /// Without taking the keyboard focus.
    fn tabs_changed_quietly(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for pane in &self.panes {
            for (index, tab) in pane.tabs.iter().enumerate() {
                let visible = index == pane.current;
                tab.view.update(cx, |tab, cx| tab.set_visible(visible, cx));
            }
        }
        window.set_window_title(&self.current_tab().read(cx).location().title());
        self.update_comparison(cx);
        self.update_preview(cx);
        self.save_soon(cx);
        cx.notify();
    }

    fn show_preview(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.preview = shown.then(|| {
            let preview = cx.new(|cx| Preview::new(true, cx));
            let closed = cx.subscribe(&preview, |this, _, _: &DismissEvent, cx| {
                this.dock_preview(false, cx);
            });
            (preview, closed)
        });
        self.update_preview(cx);
        cx.notify();
    }

    /// Also the next time. Losing it is no reason to bother anyone.
    fn dock_preview(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.dock.shown = shown;
        let _ = self.store.save_dock(&self.dock);
        self.show_preview(shown, cx);
    }

    fn update_preview(&mut self, cx: &mut Context<Self>) {
        let Some((preview, _)) = &self.preview else {
            return;
        };
        let file = self.current_tab().read(cx).selected_file(cx);
        preview.update(cx, |preview, cx| match file {
            Some((subject, details)) => preview.show(subject, details, cx),
            None => preview.show_nothing(cx),
        });
    }

    fn toggle_comparison(&mut self, cx: &mut Context<Self>) {
        self.comparing = !self.comparing;
        self.update_comparison(cx);
        cx.notify();
    }

    /// Marks in both panes what the other one lacks or has differently.
    fn update_comparison(&mut self, cx: &mut Context<Self>) {
        let was_comparing = self.comparing;
        self.comparing &= self.panes.len() == 2;
        if !was_comparing && self.compared.is_empty() {
            return;
        }
        for tab in self.compared.drain(..) {
            tab.update(cx, |tab, cx| tab.compare_with(None, cx));
        }
        if !self.comparing {
            return;
        }
        let tabs: Vec<_> = self.visible_tabs().cloned().collect();
        let names = |tab: &Entity<FolderTab>| tab.read(cx).names(cx).map(Rc::new);
        if let (Some(left), Some(right)) = (names(&tabs[0]), names(&tabs[1])) {
            tabs[0].update(cx, |tab, cx| tab.compare_with(Some(right), cx));
            tabs[1].update(cx, |tab, cx| tab.compare_with(Some(left), cx));
            self.compared = tabs;
        }
    }

    fn session(&self, cx: &App) -> Session {
        let tabs = |pane: &Pane| {
            let tabs = pane
                .tabs
                .iter()
                .map(|tab| tab.view.read(cx).location().kept().map(Into::into));
            PaneTabs {
                tabs: tabs.collect(),
                current: pane.current,
            }
        };
        Session {
            panes: self.panes.iter().map(tabs).collect(),
            active: self.active,
        }
    }

    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if self.saved.is_some() {
            self.save = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_AFTER).await;
                let _ = this.update(cx, |this, cx| this.save_now(cx));
            }));
        }
    }

    /// A tiny file, so this is fine on the UI thread. Losing it is no reason
    /// to bother anyone.
    fn save_now(&mut self, cx: &mut Context<Self>) {
        let session = self.session(cx);
        if self.saved.as_ref().is_some_and(|saved| *saved != session)
            && self.store.save_session(&session).is_ok()
        {
            self.saved = Some(session);
        }
    }

    fn render_tabs(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = &self.panes[index];
        let split = self.panes.len() > 1;
        let button = |id: &'static str, icon, tip: &'static str| {
            Button::new(id)
                .icon(icon)
                .ghost()
                .xsmall()
                .tooltip(tip)
                .tab_stop(false)
        };
        let on_drop = self.on_drop(cx);
        let color = target_color(cx);
        let tabs = pane.tabs.iter().enumerate().map(|(tab, opened)| {
            let location = opened.view.read(cx).location();
            let icon = match location {
                Location::ThisPc => Icon::new(IconName::Cpu),
                Location::Folder(path) if path.parent().is_none() => Icon::new(IconName::HardDrive),
                Location::Folder(_) => Icon::new(IconName::Folder),
                Location::Search(_) => Icon::new(IconName::Search),
                Location::Recent => Icon::new(gpui_kit::assets::IconName::Clock),
            };
            let folder = location.path().map(ToOwned::to_owned);
            let element = Tab::new()
                .label(location.title())
                .prefix(icon.xsmall().ml_2())
                .suffix(
                    div().mr_1().child(
                        button(
                            "close",
                            IconName::Close,
                            tr!("Close (Ctrl+W)", "Schließen (Strg+W)"),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, tab, window, cx);
                            },
                        )),
                    ),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(index, tab, window, cx);
                    }),
                );
            match folder {
                Some(folder) => drop_target(element, folder, move |s| s.bg(color), on_drop.clone()),
                None => element,
            }
        });
        TabBar::new(("tabs", index))
            .small()
            .max_width(px(220.))
            .selected_index(pane.current)
            .track_scroll(&pane.scroll)
            .children(tabs)
            .on_click(cx.listener(move |this, tab: &usize, window, cx| {
                this.select_tab(index, *tab, window, cx);
            }))
            .on_reorder({
                let this = cx.weak_entity();
                move |from, to, window, cx| {
                    let _ = this.update(cx, |this, cx| {
                        let tabs = &mut this.panes[index].tabs;
                        let moved = tabs.remove(from);
                        tabs.insert(to, moved);
                        this.select_tab(index, to, window, cx);
                    });
                }
            })
            .suffix(
                h_flex()
                    .px_1()
                    .gap_0p5()
                    .child(
                        button(
                            "new",
                            IconName::Plus,
                            tr!("New tab (Ctrl+T)", "Neuer Tab (Strg+T)"),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.active = index;
                                let start = Location::ThisPc.into();
                                this.open_tab(start, History::default(), window, cx);
                            },
                        )),
                    )
                    .when(index + 1 == self.panes.len(), |buttons| {
                        let tip = if split {
                            tr!(
                                "Close split view (Ctrl+Shift+D)",
                                "Teilung aufheben (Strg+Umschalt+D)"
                            )
                        } else {
                            tr!(
                                "Split view (Ctrl+Shift+D)",
                                "Ansicht teilen (Strg+Umschalt+D)"
                            )
                        };
                        buttons
                            .when(split, |buttons| {
                                buttons.child(
                                    button(
                                        "compare",
                                        IconName::Copy,
                                        tr!("Compare panes", "Bereiche vergleichen"),
                                    )
                                    .icon(gpui_kit::assets::IconName::GitCompare)
                                    .selected(self.comparing)
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.toggle_comparison(cx)),
                                    ),
                                )
                            })
                            .child(button("split", IconName::PanelRight, tip).on_click(
                                cx.listener(|this, _, window, cx| this.split(window, cx)),
                            ))
                            .child(
                                button(
                                    "dock",
                                    IconName::Eye,
                                    tr!("Preview pane (Alt+P)", "Vorschaubereich (Alt+P)"),
                                )
                                .selected(self.dock.shown)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dock_preview(!this.dock.shown, cx);
                                    },
                                )),
                            )
                    }),
            )
    }

    fn render_pane(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = &self.panes[index];
        let marked = self.panes.len() > 1 && index == self.active;
        v_flex()
            .id(("pane", index))
            .size_full()
            .border_t_2()
            .border_color(if marked {
                cx.theme().primary
            } else {
                cx.theme().transparent
            })
            // Before anything in the pane reacts to the click.
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                this.activate_pane(index, window, cx);
            }))
            .child(self.render_tabs(index, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(pane.tabs[pane.current].view.clone()),
            )
    }

    fn render_beside_preview(&self, files: Div, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let preview = self.preview.as_ref().map(|(view, _)| view.clone());
        h_resizable("files-and-preview")
            .child(
                resizable_panel()
                    .size_range(px(250.)..Pixels::MAX)
                    .child(files),
            )
            .when_some(preview, |panels, preview| {
                panels.child(
                    resizable_panel()
                        .size(px(self.dock.width))
                        .size_range(px(200.)..px(2000.))
                        .fixed()
                        .child(preview),
                )
            })
            .on_resize(move |state, _, cx| {
                let width = state.read(cx).sizes().get(1).copied();
                let _ = this.update(cx, |this, _| {
                    if let Some(width) = width.filter(|_| this.dock.shown) {
                        this.dock.width = width.into();
                        let _ = this.store.save_dock(&this.dock);
                    }
                });
            })
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // The drive that contains the open folder is marked.
        let location = self.current_tab().read(cx).location().clone();
        let open = location
            .path()
            .map(|p| p.to_string_lossy().to_ascii_uppercase());
        let row = |id: ElementId, active: bool| {
            h_flex()
                .id(id)
                .gap_2()
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .when(active, |row| row.bg(cx.theme().secondary))
                .hover(|row| row.bg(cx.theme().secondary.opacity(0.7)))
        };
        let favorites = self.shared.favorites.read(cx);
        let on_drop = self.on_drop(cx);
        let color = target_color(cx);
        let target_row = |id: ElementId, active: bool, folder: PathBuf| {
            drop_target(
                row(id, active),
                folder,
                move |s| s.bg(color),
                on_drop.clone(),
            )
        };
        let this = cx.weak_entity();
        let open_tab = |target: Location| {
            let this = this.clone();
            move |click: &ClickEvent, window: &mut Window, cx: &mut App| {
                if click.is_middle_click() {
                    let _ = this.update(cx, |this, cx| {
                        this.open_in_background(this.active, target.clone(), window, cx);
                    });
                }
            }
        };
        v_flex()
            .id("sidebar")
            .size_full()
            .p_2()
            .gap_0p5()
            .overflow_y_scroll()
            .bg(cx.theme().sidebar)
            .child(
                row("this-pc".into(), location == Location::ThisPc)
                    .font_weight(FontWeight::MEDIUM)
                    .child(Icon::new(IconName::Cpu).small())
                    .child(tr!("This PC", "Dieser PC"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.go_to(Location::ThisPc, window, cx)),
                    )
                    .on_aux_click(open_tab(Location::ThisPc)),
            )
            .children(self.shared.drives.read(cx).list.iter().map(|drive| {
                let root = drive.root();
                let target = Location::Folder(root.clone().into());
                let active = open.as_ref().is_some_and(|open| open.starts_with(&root));
                let used = drive
                    .details
                    .as_ref()
                    .filter(|d| d.total > 0)
                    .map(|details| {
                        let used = 1.0 - details.free as f32 / details.total as f32;
                        (
                            used,
                            trf!("{} free", "{} frei", files::format_size(details.free)),
                        )
                    });
                target_row(
                    ("drive", drive.letter as usize).into(),
                    active,
                    root.clone().into(),
                )
                .ml_4()
                .items_start()
                .child(
                    Icon::new(drive_icon(drive.kind))
                        .small()
                        .mt_1()
                        .flex_shrink_0(),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(drive.name()))
                        .when_some(used, |info, (used, free)| {
                            let color = if used > 0.95 {
                                cx.theme().danger
                            } else {
                                cx.theme().primary
                            };
                            info.child(
                                div()
                                    .my_1()
                                    .h_1()
                                    .w_full()
                                    .rounded_full()
                                    .bg(cx.theme().border)
                                    .child(
                                        div().h_full().w(relative(used)).rounded_full().bg(color),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(free),
                            )
                        }),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.go_to(target.clone(), window, cx)),
                )
                .on_aux_click(open_tab(Location::Folder(root.into())))
            }))
            .child(
                div()
                    .mt_3()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!("Favorites", "Favoriten")),
            )
            .children(favorites.recent.then(|| {
                row("recent".into(), location == Location::Recent)
                    .child(Icon::new(gpui_kit::assets::IconName::Clock).small())
                    .child(div().truncate().child(Location::Recent.title()))
                    .on_aux_click(open_tab(Location::Recent))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.go_to(Location::Recent, window, cx)),
                    )
            }))
            .children(favorites.list.iter().enumerate().map(|(index, path)| {
                let target = Location::Folder(path.clone());
                target_row(("favorite", index).into(), location == target, path.clone())
                    .child(Icon::new(IconName::Folder).small().flex_shrink_0())
                    .child(div().truncate().child(favorites.name(path)))
                    .on_aux_click(open_tab(target.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.go_to(target.clone(), window, cx)
                    }))
            }))
    }
}

impl Render for ExplorerWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panes = if self.panes.len() == 1 {
            self.render_pane(0, cx).into_any_element()
        } else {
            h_resizable("panes")
                .children((0..self.panes.len()).map(|index| {
                    resizable_panel()
                        .size_range(px(250.)..Pixels::MAX)
                        .child(self.render_pane(index, cx))
                }))
                .into_any_element()
        };
        let tab = self.current_tab().read(cx);
        let preview = tab.preview.as_ref().map(|(view, _)| view.clone());
        let rename = tab.rename_many.as_ref().map(|(view, _)| view.clone());
        let files = div()
            .relative()
            .size_full()
            .child(panes)
            .children(preview)
            .children(rename);
        v_flex()
            .key_context(if self.current_tab().read(cx).is_renaming() {
                "Explorer Renaming"
            } else {
                CONTEXT
            })
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .on_drag_move::<Dragged>(|event, window, cx| {
                let paths = event.drag(cx).paths();
                drag_out::when_leaving(paths, event.event.position, window);
            })
            .on_action(cx.listener(|this, _: &Open, window, cx| {
                this.in_tab(window, cx, FolderTab::open_selected);
            }))
            .on_action(cx.listener(|this, _: &OpenInTab, window, cx| {
                let folder = this.current_tab().read(cx).selected_folder(cx);
                if let Some(folder) = folder {
                    this.open_tab(folder.into(), History::default(), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| {
                this.in_tab(window, cx, FolderTab::go_back);
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| {
                this.in_tab(window, cx, FolderTab::go_forward);
            }))
            .on_action(cx.listener(|this, _: &GoUp, window, cx| {
                this.in_tab(window, cx, FolderTab::go_up);
            }))
            .on_action(cx.listener(|this, _: &Reload, window, cx| {
                this.in_tab(window, cx, |tab, _, cx| tab.reload(cx));
            }))
            .on_action(cx.listener(|this, _: &EditAddress, window, cx| {
                this.in_tab(window, cx, FolderTab::edit_address);
            }))
            .on_action(cx.listener(|this, _: &CloseAddress, window, cx| {
                this.in_tab(window, cx, FolderTab::close_address);
            }))
            .on_action(cx.listener(|this, _: &EditFilter, window, cx| {
                this.in_tab(window, cx, FolderTab::edit_filter);
            }))
            .on_action(cx.listener(|this, _: &QuickLook, _, cx| {
                let tab = this.current_tab().clone();
                if !tab.update(cx, |tab, cx| tab.toggle_preview(cx)) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &DockPreview, _, cx| {
                this.dock_preview(!this.dock.shown, cx);
            }))
            .on_action(cx.listener(|this, _: &CutFiles, window, cx| {
                this.in_tab(window, cx, |tab, _, cx| tab.copy_files(true, cx));
            }))
            .on_action(cx.listener(|this, _: &CopyFiles, window, cx| {
                this.in_tab(window, cx, |tab, _, cx| tab.copy_files(false, cx));
            }))
            .on_action(cx.listener(|this, _: &PasteFiles, window, cx| {
                this.in_tab(window, cx, FolderTab::paste);
            }))
            .on_action(cx.listener(|this, _: &Recycle, window, cx| {
                this.in_tab(window, cx, FolderTab::recycle);
            }))
            .on_action(cx.listener(|this, _: &DeleteForever, window, cx| {
                this.in_tab(window, cx, FolderTab::delete_forever);
            }))
            .on_action(cx.listener(|this, _: &Rename, window, cx| {
                this.in_tab(window, cx, FolderTab::rename);
            }))
            .on_action(cx.listener(|this, _: &CancelRename, window, cx| {
                this.in_tab(window, cx, FolderTab::cancel_rename);
            }))
            .on_action(cx.listener(|this, _: &ShowWindowsMenu, window, cx| {
                this.in_tab(window, cx, FolderTab::show_windows_menu);
            }))
            .on_action(cx.listener(|this, _: &ShowBlockers, window, cx| {
                this.in_tab(window, cx, FolderTab::show_blockers);
            }))
            .on_action(cx.listener(|this, _: &NewFolder, window, cx| {
                this.in_tab(window, cx, FolderTab::new_folder);
            }))
            .on_action(cx.listener(|this, _: &Undo, window, cx| {
                this.in_tab(window, cx, FolderTab::undo);
            }))
            .on_action(cx.listener(|this, _: &CloseFilter, window, cx| {
                if cx.stop_active_drag(window) {
                    return;
                }
                let tab = this.current_tab().clone();
                let closed = tab.update(cx, |tab, cx| {
                    tab.close_preview(cx)
                        || tab.close_filter(window, cx)
                        || tab.leave_search(window, cx)
                });
                if !closed {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &EditSearch, window, cx| {
                this.in_tab(window, cx, FolderTab::edit_search);
            }))
            .on_action(cx.listener(|this, _: &SearchInside, window, cx| {
                this.in_tab(window, cx, FolderTab::edit_search_inside);
            }))
            .on_action(cx.listener(|this, _: &LeaveSearch, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| {
                    if !tab.leave_search(window, cx) {
                        tab.focus(window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &ShowInFolder, window, cx| {
                this.in_tab(window, cx, FolderTab::show_in_folder);
            }))
            .on_action(cx.listener(|this, _: &FocusList, window, cx| {
                this.in_tab(window, cx, FolderTab::focus_list);
            }))
            .on_action(cx.listener(|this, _: &CopyPath, window, cx| {
                this.in_tab(window, cx, |tab, _, cx| tab.copy_path(cx));
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| {
                this.open_tab(Location::ThisPc.into(), History::default(), window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                let pane = this.active;
                this.close_tab(pane, this.panes[pane].current, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReopenTab, window, cx| {
                this.reopen_tab(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.step_tab(-1, window, cx);
            }))
            .on_action(cx.listener(|this, tab: &SelectTab, window, cx| {
                let last = this.panes[this.active].tabs.len() - 1;
                if tab.0 == LAST_TAB || tab.0 <= last {
                    this.select_tab(this.active, tab.0.min(last), window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Split, window, cx| this.split(window, cx)))
            .on_action(cx.listener(|this, _: &ShowTiles, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| {
                    tab.show_tiles(true, window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ShowList, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| {
                    tab.show_tiles(false, window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleMap, window, cx| {
                this.in_tab(window, cx, FolderTab::toggle_map);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| tab.zoom(true, window, cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| tab.zoom(false, window, cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.in_tab(window, cx, |tab, _, cx| {
                    tab.set_tile_size(TileSize::default(), cx);
                });
            }))
            .on_action(cx.listener(|this, _: &OtherPane, window, cx| {
                this.activate_pane(1 - this.active, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, window, cx| this.in_tab(window, cx, FolderTab::go_back)),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| this.in_tab(window, cx, FolderTab::go_forward)),
            )
            .on_key_down(cx.listener(|this, event, window, cx| {
                this.in_tab(window, cx, |tab, window, cx| {
                    tab.type_ahead(event, window, cx)
                });
            }))
            .child(
                h_resizable("panels")
                    .child(
                        resizable_panel()
                            .size(px(240.))
                            .size_range(px(150.)..px(500.))
                            .child(self.render_sidebar(cx)),
                    )
                    .child(resizable_panel().child(self.render_beside_preview(files, cx))),
            )
    }
}

#[cfg(test)]
mod tests {
    // No `super::*`: it would bring in GPUI's `test` in place of the usual one.
    use super::{ExplorerWindow, FolderTab, Location, SAVE_AFTER, Store, bind_keys};
    use crate::files::{Sort, SortBy};
    use crate::preview::Look;
    use crate::search::{MapSource, SizeSource, Source};
    use crate::table::Content;
    use crate::thumbs::{PictureSource, Thumb};
    use gpui_kit::{
        Entity, ExternalPaths, FileDropEvent, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent,
        Pixels, Point, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px,
        size,
    };
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn tab(view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext) -> Entity<FolderTab> {
        view.read_with(cx, |view, _| view.current_tab().clone())
    }

    fn rows(view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, cx| {
            match &view
                .current_tab()
                .read(cx)
                .table
                .read(cx)
                .delegate()
                .content
            {
                Content::Folder(listing) => listing
                    .entries
                    .iter()
                    .map(|e| e.name.to_string_lossy().into_owned())
                    .collect(),
                Content::Drives(drives) => drives.iter().map(|d| d.root()).collect(),
                Content::Loading(_) => vec!["loading".into()],
                Content::Failed(message) => vec![message.to_string()],
            }
        })
    }

    /// Lets loading finish and draws.
    fn settle(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui_kit::test]
    fn keyboard_navigation(cx: &mut TestAppContext) {
        let folder = crate::change::temp_dir().join(format!("explorer-ui-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("alpha").join("inner")).unwrap();
        std::fs::create_dir_all(folder.join("beta")).unwrap();
        std::fs::write(folder.join("notes.txt"), "x").unwrap();

        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Location::Folder(folder.clone());
        let (view, cx) = cx.add_window_view(|window, cx| {
            ExplorerWindow::new(Some(start), Store::default(), window, cx)
        });
        settle(cx);
        assert_eq!(rows(&view, cx), ["alpha", "beta", "notes.txt"]);

        cx.simulate_keystrokes("down enter");
        settle(cx);
        assert_eq!(rows(&view, cx), ["inner"]);
        cx.simulate_keystrokes("alt-up");
        settle(cx);
        let selected =
            |cx: &mut VisualTestContext| tab(&view, cx).read_with(cx, |t, cx| t.selected_name(cx));
        assert_eq!(
            selected(cx),
            Some("alpha".into()),
            "the folder we came from is selected"
        );
        cx.simulate_keystrokes("n");
        assert_eq!(
            selected(cx),
            Some("notes.txt".into()),
            "typing jumps to a name"
        );
        cx.simulate_keystrokes("alt-left");
        settle(cx);
        assert_eq!(rows(&view, cx), ["inner"]);
        cx.simulate_keystrokes("alt-right");
        settle(cx);
        assert_eq!(
            selected(cx),
            Some("notes.txt".into()),
            "history remembers the selection"
        );

        // A double click on the first row, right of the sidebar.
        let position = point(px(400.), px(125.));
        let (button, modifiers) = (MouseButton::Left, Modifiers::default());
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            });
            cx.simulate_event(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count,
            });
        }
        settle(cx);
        assert_eq!(
            rows(&view, cx),
            ["inner"],
            "a double click opens the folder"
        );
        cx.simulate_keystrokes("backspace");
        settle(cx);

        cx.simulate_keystrokes("down down ctrl-l");
        settle(cx);
        assert!(tab(&view, cx).read_with(cx, |t, _| t.address.is_some()));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(tab(&view, cx).read_with(cx, |t, _| t.address.is_none()));
        tab(&view, cx).update_in(cx, |t, window, cx| t.enter_address("relative", window, cx));
        assert!(tab(&view, cx).read_with(cx, |t, _| t.problem.is_some()));

        // Changes in the open folder show up by themselves.
        std::fs::write(folder.join("new.txt"), "x").unwrap();
        cx.executor().advance_clock(crate::tab::WATCH * 2);
        settle(cx);
        assert_eq!(rows(&view, cx), ["alpha", "beta", "new.txt", "notes.txt"]);
        assert_eq!(
            selected(cx),
            Some("notes.txt".into()),
            "the selection follows its file"
        );

        std::fs::remove_dir_all(&folder).unwrap();
        cx.simulate_keystrokes("f5");
        settle(cx);
        assert_eq!(rows(&view, cx), ["This folder no longer exists."]);
        tab(&view, cx).update_in(cx, |t, window, cx| t.enter_address("this pc", window, cx));
        settle(cx);
        assert!(rows(&view, cx).contains(&"C:\\".to_owned()));
    }

    /// Folder names of all tabs, the current one in brackets, per pane.
    fn tabs(view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext) -> Vec<String> {
        view.read_with(cx, |view, cx| {
            let panes = view.panes.iter().map(|pane| {
                let names = pane.tabs.iter().enumerate().map(|(index, tab)| {
                    let name = tab.view.read(cx).location().title();
                    if index == pane.current {
                        format!("[{name}]")
                    } else {
                        name.to_string()
                    }
                });
                names.collect::<Vec<_>>().join(" ")
            });
            panes.collect()
        })
    }

    fn click(button: MouseButton, x: f32, y: f32, cx: &mut VisualTestContext) {
        let (position, modifiers) = (point(px(x), px(y)), Modifiers::default());
        cx.simulate_event(MouseDownEvent {
            button,
            position,
            modifiers,
            click_count: 1,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button,
            position,
            modifiers,
            click_count: 1,
        });
        settle(cx);
    }

    #[gpui_kit::test]
    fn tabs_and_panes(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-tabs-{}", std::process::id()));
        for name in ["a", "b", "c"] {
            std::fs::create_dir_all(folder.join(name).join(format!("in-{name}"))).unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Location::Folder(folder.clone());
        let top = start.title();
        let (view, cx) = cx.add_window_view(|window, cx| {
            ExplorerWindow::new(Some(start), Store::default(), window, cx)
        });
        settle(cx);

        cx.simulate_keystrokes("down ctrl-enter");
        settle(cx);
        assert_eq!(tabs(&view, cx), [format!("{top} [a]")]);
        assert_eq!(rows(&view, cx), ["in-a"]);
        cx.simulate_keystrokes("ctrl-t");
        settle(cx);
        assert_eq!(tabs(&view, cx), [format!("{top} a [This PC]")]);

        // Each tab keeps its own selection, and typing reaches the right one.
        cx.simulate_keystrokes("ctrl-tab c");
        settle(cx);
        cx.simulate_keystrokes("ctrl-2 ctrl-1");
        settle(cx);
        let selected = tab(&view, cx).read_with(cx, |t, cx| t.selected_name(cx));
        assert_eq!(selected, Some("c".into()));
        cx.simulate_keystrokes("ctrl-shift-tab");
        assert_eq!(tabs(&view, cx), [format!("{top} a [This PC]")]);
        cx.simulate_keystrokes("ctrl-9 ctrl-w");
        assert_eq!(tabs(&view, cx), [format!("{top} [a]")]);

        // Closed tabs return with their history.
        cx.simulate_keystrokes("alt-up");
        settle(cx);
        cx.simulate_keystrokes("ctrl-w");
        assert_eq!(tabs(&view, cx), [format!("[{top}]")]);
        cx.simulate_keystrokes("ctrl-shift-t");
        settle(cx);
        cx.simulate_keystrokes("alt-left");
        settle(cx);
        assert_eq!(tabs(&view, cx), [format!("{top} [a]")]);

        // Only tabs on screen follow changes; others catch up when shown.
        std::fs::create_dir(folder.join("d")).unwrap();
        cx.executor().advance_clock(crate::tab::WATCH * 2);
        settle(cx);
        cx.simulate_keystrokes("ctrl-1");
        settle(cx);
        assert_eq!(rows(&view, cx), ["a", "b", "c", "d"]);

        // A middle click on the first row opens it behind the others.
        click(MouseButton::Middle, 400., 125., cx);
        assert_eq!(tabs(&view, cx), [format!("[{top}] a a")]);
        // The same in the sidebar.
        click(MouseButton::Middle, 60., 20., cx);
        assert_eq!(tabs(&view, cx), [format!("[{top}] a a This PC")]);
        cx.simulate_keystrokes("ctrl-9 ctrl-w ctrl-w ctrl-1");
        settle(cx);

        cx.simulate_keystrokes("ctrl-shift-d");
        settle(cx);
        assert_eq!(tabs(&view, cx), [format!("[{top}] a"), format!("[{top}]")]);
        assert_eq!(view.read_with(cx, |v, _| v.active), 1);
        for tab in view.read_with(cx, |v, _| v.visible_tabs().cloned().collect::<Vec<_>>()) {
            tab.read_with(cx, |tab, _| {
                let (scroll, end) = (tab.trail_scroll.offset(), tab.trail_scroll.max_offset());
                // Up to the padding.
                assert!(scroll.x + end.x < px(5.), "the end of the path is in view");
            });
        }
        // The panes are independent.
        cx.simulate_keystrokes("b enter");
        settle(cx);
        assert_eq!(tabs(&view, cx), [format!("[{top}] a"), "[b]".into()]);
        cx.simulate_keystrokes("f6 up up enter");
        settle(cx);
        assert_eq!(tabs(&view, cx), ["[a] a", "[b]"]);
        // Clicking into a pane makes it active, and the sidebar opens there.
        let width = cx.update(|window, _| f32::from(window.viewport_size().width));
        click(MouseButton::Left, width - 60., 300., cx);
        assert_eq!(view.read_with(cx, |v, _| v.active), 1);
        click(MouseButton::Left, 60., 20., cx);
        assert_eq!(tabs(&view, cx), ["[a] a", "[This PC]"]);

        // Ending the split keeps all tabs.
        cx.simulate_keystrokes("ctrl-shift-d");
        settle(cx);
        assert_eq!(tabs(&view, cx), ["a a [This PC]"]);
        cx.simulate_keystrokes("ctrl-shift-d");
        settle(cx);
        cx.simulate_keystrokes("ctrl-w");
        settle(cx);
        assert_eq!(tabs(&view, cx), ["a a [This PC]"]);
        cx.simulate_keystrokes("ctrl-w ctrl-w");
        settle(cx);
        assert_eq!(tabs(&view, cx), ["[a]"]);
        cx.simulate_keystrokes("ctrl-w");
        cx.run_until_parked();
        assert!(
            cx.windows().is_empty(),
            "the very last tab closes the window"
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn filter_favorites_and_restored_tabs(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-keep-{}", std::process::id()));
        for name in ["alpha", "beta", "gamma"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        std::fs::write(folder.join("alpha/x.txt"), "").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let store_folder = folder.with_extension("store");
        let store = Store(Some(store_folder.clone()));
        let open = |cx: &mut TestAppContext| {
            let store = store.clone();
            let (view, cx) =
                cx.add_window_view(|window, cx| ExplorerWindow::new(None, store, window, cx));
            let handle = cx.clone();
            (view, handle)
        };
        let (view, mut window) = open(cx);
        settle(&mut window);
        assert_eq!(tabs(&view, &mut window), ["[This PC]"]);
        let start = Location::Folder(folder.clone());
        let top = start.title();
        view.update_in(&mut window, |v, window, cx| v.go_to(start, window, cx));
        settle(&mut window);

        // Filtering, opening what is left, and leaving the filter.
        window.simulate_keystrokes("ctrl-f");
        settle(&mut window);
        window.simulate_input("ET");
        settle(&mut window);
        assert_eq!(rows(&view, &mut window), ["beta"]);
        window.simulate_keystrokes("escape");
        settle(&mut window);
        assert_eq!(rows(&view, &mut window), ["alpha", "beta", "gamma"]);
        window.simulate_keystrokes("ctrl-f");
        window.simulate_input("alp");
        settle(&mut window);
        std::fs::create_dir(folder.join("alpine")).unwrap();
        std::fs::create_dir(folder.join("delta")).unwrap();
        window.executor().advance_clock(crate::tab::WATCH * 2);
        settle(&mut window);
        assert_eq!(
            rows(&view, &mut window),
            ["alpha", "alpine"],
            "stays filtered"
        );
        window.simulate_keystrokes("down ctrl-shift-c");
        let copied = window.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(
            copied,
            Some(format!("\"{}\"", folder.join("alpha").display()))
        );
        window.simulate_keystrokes("enter");
        settle(&mut window);
        assert_eq!(
            rows(&view, &mut window),
            ["x.txt"],
            "a new folder is not filtered"
        );

        let favorites = view.read_with(&window, |v, _| v.shared.favorites.clone());
        let before = favorites.read_with(&window, |f, _| f.list.len());
        tab(&view, &mut window).update(&mut window, |tab, cx| tab.toggle_favorite(cx));
        assert_eq!(store.favorites().unwrap().len(), before + 1);
        assert_eq!(
            store.favorites().unwrap().last(),
            Some(&folder.join("alpha"))
        );

        // Tabs come back, unread until shown; a missing folder says so.
        window.simulate_keystrokes("alt-up ctrl-t ctrl-shift-d");
        view.update_in(&mut window, |v, window, cx| {
            v.go_to(Location::Folder(folder.join("beta")), window, cx);
        });
        settle(&mut window);
        let expected = [format!("{top} [This PC]"), "[beta]".to_owned()];
        assert_eq!(tabs(&view, &mut window), expected);
        window.executor().advance_clock(SAVE_AFTER * 2);
        settle(&mut window);
        std::fs::remove_dir(folder.join("beta")).unwrap();

        let (view, mut window) = open(cx);
        settle(&mut window);
        assert_eq!(tabs(&view, &mut window), expected);
        assert_eq!(view.read_with(&window, |v, _| v.active), 1);
        let missing = "This folder no longer exists.";
        assert_eq!(rows(&view, &mut window), [missing]);
        window.simulate_keystrokes("f6 ctrl-1");
        settle(&mut window);
        assert_eq!(rows(&view, &mut window)[0], "alpha");
        let kept = view.read_with(&window, |v, cx| v.shared.favorites.read(cx).list.len());
        assert_eq!(kept, before + 1);
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::remove_dir_all(&store_folder).unwrap();
    }

    #[gpui_kit::test]
    fn preview_and_comparison(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-peek-{}", std::process::id()));
        let (left, right) = (folder.join("left"), folder.join("right"));
        std::fs::create_dir_all(left.join("sub")).unwrap();
        std::fs::create_dir_all(right.join("SUB")).unwrap();
        for (path, text) in [
            ("both a.txt", "one"),
            ("changed.txt", "1"),
            ("only.txt", "x"),
        ] {
            std::fs::write(left.join(path), text).unwrap();
        }
        std::fs::copy(left.join("both a.txt"), right.join("both a.txt")).unwrap();
        std::fs::write(right.join("changed.txt"), "12").unwrap();
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Some(Location::Folder(left));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);

        let looked_at = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(SAVE_AFTER);
            settle(cx);
            tab(&view, cx).read_with(cx, |tab, cx| {
                let (preview, _) = tab.preview.as_ref()?;
                Some(match &preview.read(cx).look {
                    Look::Text { lines, .. } => lines[0].to_string(),
                    Look::Nothing(_) => "nothing".into(),
                    _ => "?".into(),
                })
            })
        };
        cx.simulate_keystrokes("space");
        assert_eq!(looked_at(cx), None, "nothing is selected");
        cx.simulate_keystrokes("down down space");
        assert_eq!(looked_at(cx), Some("one".into()));
        cx.simulate_keystrokes("down");
        assert_eq!(looked_at(cx), Some("1".into()), "follows the selection");
        cx.simulate_keystrokes("up up");
        assert_eq!(looked_at(cx), Some("nothing".into()), "a folder");
        cx.simulate_keystrokes("space");
        assert_eq!(looked_at(cx), None);
        cx.simulate_keystrokes("space escape");
        assert_eq!(looked_at(cx), None);
        // A space within a name goes to the name.
        cx.simulate_keystrokes("b o t h space a");
        assert_eq!(looked_at(cx), None);
        let selected = tab(&view, cx).read_with(cx, |t, cx| t.selected_name(cx));
        assert_eq!(selected, Some("both a.txt".into()));

        cx.simulate_keystrokes("ctrl-shift-d");
        view.update_in(cx, |v, window, cx| {
            v.go_to(Location::Folder(right.clone()), window, cx);
            v.toggle_comparison(cx);
        });
        settle(cx);
        let differences = |cx: &mut VisualTestContext| {
            view.read_with(cx, |v, cx| {
                let tabs = v.visible_tabs();
                tabs.map(|tab| tab.read(cx).differences).collect::<Vec<_>>()
            })
        };
        assert_eq!(differences(cx), [Some((1, 1)), Some((0, 1))]);
        // Follows changes in either folder.
        std::fs::write(right.join("new.txt"), "").unwrap();
        cx.executor().advance_clock(crate::tab::WATCH * 2);
        settle(cx);
        assert_eq!(differences(cx), [Some((1, 1)), Some((1, 1))]);
        cx.simulate_keystrokes("ctrl-shift-d");
        settle(cx);
        assert_eq!(differences(cx), [None], "ends with the split");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn changing_files(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-edit-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        for name in ["b.txt", "c.txt", "d.txt"] {
            std::fs::write(folder.join(name), name).unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Some(Location::Folder(folder.clone()));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        let selected = |cx: &mut VisualTestContext| {
            let mut names = tab(&view, cx).read_with(cx, |t, cx| t.selected_names(cx));
            names.sort();
            names
        };
        let problem =
            |cx: &mut VisualTestContext| tab(&view, cx).read_with(cx, |tab, _| tab.problem.clone());
        let press = |keys: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            settle(cx);
        };

        // The selection stays with the files when others come before them.
        press("down down shift-down", cx);
        assert_eq!(selected(cx), ["b.txt", "c.txt"]);
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        cx.executor().advance_clock(crate::tab::WATCH * 2);
        settle(cx);
        assert_eq!(rows(&view, cx), ["sub", "a.txt", "b.txt", "c.txt", "d.txt"]);
        assert_eq!(selected(cx), ["b.txt", "c.txt"]);
        // Moving on while the folder is being read is not undone by it.
        std::fs::write(folder.join("a2.txt"), "a").unwrap();
        tab(&view, cx).update(cx, |tab, cx| tab.reload(cx));
        cx.simulate_keystrokes("down");
        settle(cx);
        assert_eq!(selected(cx), ["d.txt"]);
        press("up shift-up", cx);
        assert_eq!(selected(cx), ["b.txt", "c.txt"]);
        press("delete", cx);
        assert_eq!(rows(&view, cx), ["sub", "a.txt", "a2.txt", "d.txt"]);
        assert_eq!(
            selected(cx),
            [""; 0],
            "nothing else moves into the selection"
        );
        press("delete", cx);
        assert_eq!(rows(&view, cx).len(), 4);
        press("ctrl-z", cx);
        assert_eq!(problem(cx), None);
        assert_eq!(rows(&view, cx).len(), 6);
        assert_eq!(selected(cx), ["b.txt", "c.txt"]);

        // Keys of the list do not get in the way of typing a name.
        press("ctrl-x", cx);
        view.update_in(cx, |v, window, cx| {
            v.go_to(Location::Folder(folder.join("sub")), window, cx);
        });
        settle(cx);
        press("ctrl-v", cx);
        assert_eq!(rows(&view, cx), ["b.txt", "c.txt"]);
        assert_eq!(selected(cx), ["b.txt", "c.txt"]);
        press("ctrl-v", cx);
        assert!(problem(cx).is_some(), "moved files are off the clipboard");
        press("f2", cx);
        let many = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |tab, _| tab.rename_many.is_some())
        };
        assert!(many(cx));
        cx.simulate_input("b");
        press("enter", cx);
        assert!(many(cx), "the same name twice");
        cx.simulate_input("x");
        press("escape", cx);
        assert!(!many(cx));
        press("f2", cx);
        cx.simulate_input("Bild ##");
        press("enter", cx);
        assert_eq!((many(cx), problem(cx)), (false, None));
        assert_eq!(rows(&view, cx), ["Bild 01.txt", "Bild 02.txt"]);
        assert_eq!(selected(cx), ["Bild 01.txt", "Bild 02.txt"]);
        press("ctrl-z", cx);
        assert_eq!(rows(&view, cx), ["b.txt", "c.txt"]);
        // Which program has it open.
        tab(&view, cx).update_in(cx, |tab, window, cx| tab.show_blockers(window, cx));
        settle(cx);
        assert_eq!(problem(cx), None);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Close");
        settle(cx);
        assert!(!cx.has_pending_prompt());
        press("home f2", cx);
        cx.simulate_input("new name");
        press("up down delete enter", cx);
        assert_eq!(problem(cx), None);
        assert_eq!(rows(&view, cx), ["c.txt", "new nametxt"]);
        assert_eq!(selected(cx), ["new nametxt"]);
        press("f2 x escape", cx);
        press("f2", cx);
        cx.simulate_input("a:b");
        press("enter", cx);
        assert!(problem(cx).is_some());
        press("escape", cx);
        assert_eq!(rows(&view, cx), ["c.txt", "new nametxt"]);

        // A new folder asks for its name at once.
        press("ctrl-shift-n", cx);
        cx.simulate_input("Neu");
        press("enter", cx);
        assert_eq!(rows(&view, cx), ["Neu", "c.txt", "new nametxt"]);
        assert_eq!(selected(cx), ["Neu"]);
        press("ctrl-z ctrl-z ctrl-z", cx);
        assert_eq!(rows(&view, cx), ["b.txt", "c.txt"], "name, folder, name");
        press("ctrl-z", cx);
        assert_eq!(rows(&view, cx), [""; 0]);
        assert!(folder.join("b.txt").exists() && folder.join("c.txt").exists());

        // The menu is about the clicked file, or about all selected ones.
        press("alt-up", cx);
        let right_click = |y: f32, cx: &mut VisualTestContext| {
            let at = point(px(400.), px(y));
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            settle(cx);
        };
        let menu_row = |cx: &mut VisualTestContext| {
            let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
            table.read_with(cx, |table, _| table.right_clicked_row())
        };
        press("home", cx);
        right_click(180., cx);
        let row = menu_row(cx).expect("a row was clicked");
        assert!(row > 0);
        assert_eq!(selected(cx), [rows(&view, cx)[row].as_str()]);
        press("escape", cx);
        press("ctrl-a", cx);
        right_click(180., cx);
        assert_eq!((menu_row(cx), selected(cx).len()), (Some(row), 6));
        press("escape", cx);

        // For good only after a question.
        press("end shift-delete", cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        settle(cx);
        assert!(folder.join("d.txt").exists());
        press("shift-delete", cx);
        cx.simulate_prompt_answer("Delete permanently");
        settle(cx);
        assert!(!folder.join("d.txt").exists());
        assert_eq!(
            rows(&view, cx),
            ["sub", "a.txt", "a2.txt", "b.txt", "c.txt"]
        );
        press("ctrl-z", cx);
        assert!(problem(cx).is_some(), "no way back");

        press("ctrl-c ctrl-a", cx);
        assert_eq!(selected(cx).len(), 5);
        crate::change::empty_test_folder(&folder);
    }

    /// Finds files by a part of their name, like the service would.
    fn walk(query: &str, all: &std::path::Path) -> Vec<search_core::query::Hit> {
        let (word, below) = query.split_once(" in:").unwrap_or((query, ""));
        let mut folders = vec![all.to_owned()];
        let mut hits = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path.clone());
                }
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if name.contains(word) && path.starts_with(below.trim_matches('"')) {
                    hits.push(search_core::query::Hit {
                        is_dir: path.is_dir(),
                        path: path.to_string_lossy().into_owned(),
                        ..Default::default()
                    });
                }
            }
        }
        hits.sort_by(|a, b| a.path.cmp(&b.path));
        hits
    }

    #[gpui_kit::test]
    fn map_of_a_folder(cx: &mut TestAppContext) {
        use index_service::protocol::{Map, MapItem};
        let folder = crate::change::temp_dir().join(format!("explorer-map-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("videos").join("old")).unwrap();
        for name in ["videos/large.mkv", "small.txt"] {
            std::fs::write(folder.join(name), "x").unwrap();
        }
        let asked = Arc::new(Mutex::new(Vec::new()));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let (folder, asked) = (folder.clone(), asked.clone());
            cx.set_global(MapSource::new(move |now| {
                asked.lock().unwrap().push(now.to_owned());
                let item = |parent, name: &str, is_dir, size| MapItem {
                    parent,
                    name: name.into(),
                    is_dir,
                    size,
                };
                let mut items = Vec::new();
                if std::path::Path::new(now) == folder {
                    items.push(item(None, "videos", true, 9000));
                    if folder.join("videos/large.mkv").exists() {
                        items.push(item(Some(0), "large.mkv", false, 8000));
                    }
                    items.push(item(None, "small.txt", false, 1000));
                }
                Ok(Map {
                    size: 10_000,
                    items,
                    reading: false,
                })
            }));
        });
        let start = Some(Location::Folder(folder.clone()));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        let selected = |cx: &mut VisualTestContext| {
            let tab = tab(&view, cx);
            tab.read_with(cx, |tab, cx| {
                tab.map().and_then(|map| map.read(cx).selected())
            })
        };
        let shown =
            |cx: &mut VisualTestContext| tab(&view, cx).read_with(cx, |tab, _| tab.map().is_some());
        cx.simulate_keystrokes("ctrl-shift-m");
        settle(cx);
        settle(cx);
        assert!(shown(cx));
        cx.simulate_keystrokes("down");
        let large = folder.join("videos").join("large.mkv");
        assert_eq!(selected(cx), Some((large.clone(), false)), "the largest");
        cx.simulate_keystrokes("down down");
        assert_eq!(selected(cx), Some((folder.join("small.txt"), false)));
        cx.simulate_keystrokes("up ctrl-shift-c");
        let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert_eq!(copied, Some(format!("\"{}\"", large.display())));
        cx.simulate_keystrokes("f2");
        assert!(!tab(&view, cx).read_with(cx, |tab, _| tab.is_renaming()));

        // The middle of the largest area.
        cx.simulate_mouse_move(point(px(420.), px(300.)), None, Modifiers::default());
        settle(cx);
        let hovered = tab(&view, cx).read_with(cx, |tab, cx| tab.map()?.read(cx).hovered());
        assert_eq!(hovered, Some(large.clone()));
        click(MouseButton::Left, 420., 300., cx);
        settle(cx);
        assert_eq!(selected(cx), Some((large.clone(), false)));
        // A change is shown a moment later, and nothing stays selected that is
        // gone.
        std::fs::remove_file(&large).unwrap();
        tab(&view, cx).update(cx, |tab, cx| tab.others_changed(cx));
        cx.executor().advance_clock(Duration::from_secs(1));
        settle(cx);
        assert_eq!(selected(cx), None);

        // It goes along to other folders, but not to a search or to This PC.
        let videos = folder.join("videos");
        let go = |to: Location, cx: &mut VisualTestContext| {
            tab(&view, cx).update_in(cx, |tab, window, cx| tab.go_to(to, window, cx));
            settle(cx);
        };
        go(Location::Folder(videos.clone()), cx);
        assert!(shown(cx));
        assert_eq!(
            asked.lock().unwrap().last(),
            videos.to_str().map(Into::into).as_ref()
        );
        go(Location::ThisPc, cx);
        assert!(!shown(cx));
        go(Location::Folder(folder.clone()), cx);
        assert!(shown(cx));

        // To the list, with the file selected.
        cx.simulate_keystrokes("down");
        tab(&view, cx).update_in(cx, |tab, window, cx| tab.show_in_folder(window, cx));
        settle(cx);
        assert!(!shown(cx));
        let name = tab(&view, cx).read_with(cx, |tab, cx| tab.selected_name(cx));
        assert_eq!(name, Some("small.txt".into()));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn sizes_of_folders(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-sized-{}", std::process::id()));
        for name in ["big/inner", "locked", "small"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        std::fs::write(folder.join("file.txt"), "12345").unwrap();
        let big = std::sync::Arc::new(AtomicU64::new(5000));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let (folder, big) = (folder.to_str().unwrap().to_owned(), big.clone());
            let reading = AtomicBool::new(true);
            cx.set_global(SizeSource::new(move |asked| {
                let name = |name: &str| name.to_owned();
                let big = big.load(Ordering::Relaxed);
                let folders = match asked.strip_prefix(&folder)? {
                    "" => vec![(name("big"), big), (name("small"), 1000)],
                    "\\big" => vec![(name("inner"), big)],
                    _ => Vec::new(),
                };
                // The first time the drive is still being read.
                let reading = reading.swap(false, Ordering::Relaxed);
                let folders = if reading { Vec::new() } else { folders };
                Some(index_service::protocol::Sizes { folders, reading })
            }));
        });
        let start = Some(Location::Folder(folder.clone()));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        let sizes = |cx: &mut VisualTestContext| -> Vec<(String, Option<u64>)> {
            let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
            table.read_with(cx, |table, _| match &table.delegate().content {
                Content::Folder(listing) => {
                    let entries = listing.entries.iter();
                    entries
                        .map(|e| (e.name.to_string_lossy().into_owned(), e.size))
                        .collect()
                }
                _ => Vec::new(),
            })
        };
        let expect = |list: &[(&str, u64)]| -> Vec<(String, Option<u64>)> {
            let size = |size| (size != u64::MAX).then_some(size);
            list.iter().map(|(n, s)| ((*n).into(), size(*s))).collect()
        };
        const NONE: u64 = u64::MAX;
        let file = ("file.txt", 5);
        let without = [("big", NONE), ("locked", NONE), ("small", NONE), file];
        assert_eq!(sizes(cx), expect(&without), "the list does not wait");
        cx.executor().advance_clock(Duration::from_secs(3));
        settle(cx);
        let with = [("big", 5000), ("locked", NONE), ("small", 1000), file];
        assert_eq!(sizes(cx), expect(&with), "asked again after reading");

        // Ordered by size, a change moves the row, and the selection with it.
        let tab_now = tab(&view, cx);
        let table = tab_now.read_with(cx, |tab, _| tab.table.clone());
        table.update(cx, |table, _| {
            table.delegate_mut().sort_by(crate::files::SortBy::Size)
        });
        cx.simulate_keystrokes("b");
        big.store(10, Ordering::Relaxed);
        cx.simulate_keystrokes("f5");
        settle(cx);
        let moved = [("locked", NONE), ("big", 10), ("small", 1000), file];
        assert_eq!(sizes(cx), expect(&moved));
        let selected = tab_now.read_with(cx, |tab, cx| tab.selected_name(cx));
        assert_eq!(selected, Some("big".into()));

        cx.simulate_keystrokes("enter");
        settle(cx);
        assert_eq!(sizes(cx), expect(&[("inner", 10)]));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn searching_within_files(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-inside-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("in/sub")).unwrap();
        for (name, text) in [
            ("in/a.txt", "one\nTwo needles\n"),
            ("in/sub/b.txt", "needle"),
            ("in/sub/c.png", "needle"),
            ("in/needle.txt", "nothing"),
            ("needle.txt", "needle"),
        ] {
            std::fs::write(folder.join(name), text).unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let folder = folder.clone();
            cx.set_global(Source::new(move |query| {
                Ok(index_service::protocol::Hits {
                    hits: walk(query, &folder),
                    ..Default::default()
                })
            }));
        });
        let start = Some(Location::Folder(folder.join("in")));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        // Long enough to read all files and to show the hits.
        let wait = |cx: &mut VisualTestContext| {
            for _ in 0..5 {
                cx.executor().advance_clock(Duration::from_millis(150));
                settle(cx);
            }
        };
        let found = |cx: &mut VisualTestContext| -> Vec<String> {
            let start = format!("{}\\", folder.display());
            let mut rows: Vec<_> = rows(&view, cx)
                .iter()
                .map(|path| path.replace(&start, "").replace('\\', "/"))
                .collect();
            rows.sort();
            rows
        };
        let selected = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |tab, cx| tab.selected_names(cx))
        };
        let press = |keys: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            settle(cx);
        };
        let place = |cx: &mut VisualTestContext| {
            let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
            table.read_with(cx, |table, _| {
                let files = table.delegate();
                let row = files.row_of(folder.join("in/a.txt").as_os_str());
                let row = row.or_else(|| files.row_of(folder.join("in\\a.txt").as_os_str()));
                files.details(row.unwrap())
            })
        };
        let both = ["in/a.txt", "in/sub/b.txt"];

        press("ctrl-shift-f", cx);
        cx.simulate_input("ne");
        wait(cx);
        assert!(found(cx)[0].contains("three characters"));
        cx.simulate_input("edle");
        settle(cx);
        assert_eq!(found(cx), ["loading"], "waits for more letters");
        wait(cx);
        assert_eq!(found(cx), both);
        assert_eq!(selected(cx).len(), 1, "Enter has something to open");
        assert!(place(cx).contains("Line 2: Two needles"));
        let run = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |tab, _| tab.searching.run.clone().unwrap())
        };
        assert!(!run(cx).was_stopped(), "it ended by itself");

        // The preview shows the place, and stays while more files are found.
        press("enter space", cx);
        wait(cx);
        let marked = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |tab, cx| {
                match &tab.preview.as_ref().unwrap().0.read(cx).look {
                    Look::Text {
                        found: Some(found), ..
                    } => found.marks.iter().map(Vec::len).sum(),
                    _ => 0,
                }
            })
        };
        assert_eq!(marked(cx), 1);
        press("f5", cx);
        assert_eq!(marked(cx), 1, "not read again");
        press("space ctrl-e", cx);
        wait(cx);

        // Slower while another program is in use.
        cx.update(|window, _| window.activate_window());
        settle(cx);
        for active in [false, true] {
            if active {
                cx.update(|window, _| window.activate_window());
            } else {
                cx.deactivate_window();
            }
            settle(cx);
            let gentle = tab(&view, cx).read_with(cx, |tab, _| {
                let run = tab.searching.run.as_ref();
                run.unwrap().is_gentle()
            });
            assert_eq!(gentle, !active);
        }

        // Names and back, with the same text.
        let switch = |inside: bool, cx: &mut VisualTestContext| {
            tab(&view, cx).update_in(cx, |tab, window, cx| tab.search_inside(inside, window, cx));
            wait(cx);
        };
        switch(false, cx);
        assert_eq!(found(cx), ["in/needle.txt", "needle.txt"]);
        // Tiles would hide the place, so they are chosen separately.
        let tiles = |cx: &mut VisualTestContext| {
            let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
            table.read_with(cx, |table, _| table.delegate().tiles.is_some())
        };
        tab(&view, cx).update_in(cx, |tab, window, cx| tab.show_tiles(true, window, cx));
        switch(true, cx);
        assert!(!tiles(cx));
        switch(false, cx);
        assert!(tiles(cx));
        press("ctrl-shift-f", cx);
        wait(cx);
        assert_eq!(found(cx), both);

        // Another text replaces the hits. Enter does not wait.
        press("ctrl-a", cx);
        cx.simulate_input("e");
        press("enter", cx);
        cx.executor().advance_clock(Duration::from_millis(150));
        settle(cx);
        assert_eq!(found(cx), both);
        press("ctrl-e ctrl-a", cx);
        cx.simulate_input("needles");
        wait(cx);
        assert_eq!(found(cx), both[..1]);

        // Read again the selection stays, and new files are found.
        press("enter", cx);
        std::fs::write(folder.join("in/0.txt"), "needles").unwrap();
        let before = selected(cx);
        press("f5", cx);
        assert_eq!(found(cx), both[..1], "the old ones stay until then");
        wait(cx);
        assert_eq!(found(cx), ["in/0.txt", "in/a.txt"]);
        assert_eq!(selected(cx), before);

        // Leaving or stopping ends a search that still runs.
        press("f5", cx);
        let running = run(cx);
        press("alt-left", cx);
        // Here all files are read before the first look at the result.
        assert!(running.was_stopped() || running.is_done());
        press("alt-right", cx);
        tab(&view, cx).update(cx, |tab, cx| tab.stop_reading(cx));
        assert!(run(cx).was_stopped());
        wait(cx);

        // Going back and forward searches again and selects the same file.
        press("alt-left", cx);
        assert_eq!(rows(&view, cx), ["sub", "0.txt", "a.txt", "needle.txt"]);
        press("alt-right", cx);
        wait(cx);
        assert_eq!(found(cx), ["in/0.txt", "in/a.txt"]);
        assert_eq!(selected(cx), before);
        press("escape", cx);
        assert_eq!(rows(&view, cx).len(), 4);
        // The next search is for names again.
        press("ctrl-e", cx);
        cx.simulate_input("needle");
        settle(cx);
        assert_eq!(found(cx), ["in/needle.txt", "needle.txt"]);

        // Without a folder there is nothing to read.
        press("escape", cx);
        tab(&view, cx).update_in(cx, |tab, window, cx| {
            tab.go_to(Location::ThisPc, window, cx);
        });
        press("ctrl-shift-f", cx);
        let location = tab(&view, cx).read_with(cx, |tab, _| tab.location().clone());
        assert_eq!(location, Location::ThisPc);
        // A folder that is gone.
        let search = Location::Search(crate::history::Search {
            text: "needle".into(),
            from: Some(folder.join("gone")),
            here: false,
            inside: true,
        });
        tab(&view, cx).update_in(cx, |tab, window, cx| tab.go_to(search, window, cx));
        wait(cx);
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        let failed = table.read_with(cx, |table, _| {
            matches!(table.delegate().content, Content::Failed(_))
        });
        assert!(failed);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn searching(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-find-{}", std::process::id()));
        for name in ["one", "two", "two/same box", "to"] {
            std::fs::create_dir_all(folder.join(name)).unwrap();
        }
        let files = ["one/same.txt", "two/same.txt", "two/same box/same.txt"];
        for name in files.iter().chain(&["one/other.txt"]) {
            std::fs::write(folder.join(name), name).unwrap();
        }
        let there = || files.map(|name| folder.join(name).exists());
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let folder = folder.clone();
            let asked = AtomicBool::new(false);
            cx.set_global(Source::new(move |query| {
                if query.contains("broken") {
                    return Err("no service".into());
                }
                // The best hits are on a drive that is read last.
                if query == "slow" && !asked.swap(true, Ordering::Relaxed) {
                    return Ok(index_service::protocol::Hits {
                        hits: walk("same", &folder),
                        reading: true,
                        ..Default::default()
                    });
                }
                let query = if query == "slow" { "other" } else { query };
                let hits = if query.is_empty() {
                    Vec::new()
                } else {
                    walk(query, &folder)
                };
                Ok(index_service::protocol::Hits {
                    hits,
                    ..Default::default()
                })
            }));
        });
        let start = Some(Location::Folder(folder.join("one")));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        let press = |keys: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(keys);
            settle(cx);
        };
        let find = |text: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes("ctrl-e");
            cx.simulate_input(text);
            settle(cx);
        };
        // Relative to the test folder, to keep them readable.
        let below = |paths: Vec<String>| -> Vec<String> {
            let start = format!("{}\\", folder.display());
            paths
                .iter()
                .map(|p| p.replace(&start, "").replace('\\', "/"))
                .collect()
        };
        let selected = |cx: &mut VisualTestContext| {
            let names = tab(&view, cx).read_with(cx, |t, cx| t.selected_names(cx));
            below(
                names
                    .iter()
                    .map(|n| n.to_string_lossy().into_owned())
                    .collect(),
            )
        };
        let problem =
            |cx: &mut VisualTestContext| tab(&view, cx).read_with(cx, |tab, _| tab.problem.clone());
        let all = [files[0], "two/same box", files[2], files[1]];

        // Hits appear while typing; Escape returns to the folder as it was.
        press("down", cx);
        find("same", cx);
        assert_eq!(below(rows(&view, cx)), all);
        assert_eq!(selected(cx), [files[0]], "Enter has something to open");
        press("escape", cx);
        assert_eq!(rows(&view, cx), ["other.txt", "same.txt"]);
        assert_eq!(selected(cx), ["other.txt"]);
        press("alt-right", cx);
        assert_eq!(below(rows(&view, cx)), all, "forward searches again");
        press("escape", cx);
        find("s", cx);
        cx.simulate_input("ame box");
        settle(cx);
        assert_eq!(below(rows(&view, cx)), ["two/same box"]);
        // Opening a hit and coming back to it.
        press("enter enter", cx);
        assert_eq!(rows(&view, cx), ["same.txt"]);
        press("alt-left", cx);
        assert_eq!(selected(cx), ["two/same box"]);
        press("alt-left", cx);
        assert_eq!(
            rows(&view, cx).len(),
            2,
            "typing is one step in the history"
        );
        // An emptied field ends the search too, without losing the focus.
        find("same", cx);
        press("ctrl-a backspace", cx);
        assert_eq!(rows(&view, cx), ["other.txt", "same.txt"]);
        cx.simulate_input("same");
        settle(cx);
        assert_eq!(below(rows(&view, cx)), all);

        // Only in the folder where the search began.
        let here = |here: bool, cx: &mut VisualTestContext| {
            tab(&view, cx).update_in(cx, |tab, window, cx| tab.search_here(here, window, cx));
            settle(cx);
        };
        here(true, cx);
        assert_eq!(below(rows(&view, cx)), [files[0]]);
        here(false, cx);
        assert_eq!(below(rows(&view, cx)), all);

        // Preview, path, blockers and dragging take the selected one, too.
        press("down end space", cx);
        let preview = |cx: &mut VisualTestContext| {
            cx.executor().advance_clock(SAVE_AFTER);
            settle(cx);
            tab(&view, cx).read_with(cx, |tab, cx| match &tab.preview.as_ref()?.0.read(cx).look {
                Look::Text { lines, .. } => Some(lines[0].to_string()),
                _ => None,
            })
        };
        assert_eq!(preview(cx).as_deref(), Some(files[1]));
        press("up", cx);
        assert_eq!(preview(cx).as_deref(), Some(files[2]));
        press("space ctrl-shift-c", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let path = folder.join("two").join("same box").join("same.txt");
        assert_eq!(copied, Some(format!("\"{}\"", path.display())));
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        let paths = table.read_with(cx, crate::table::selected_paths);
        assert_eq!(paths, [path], "for dragging, blockers and the Windows menu");

        // A hit that no longer exists is reported, and nothing else happens.
        std::fs::rename(folder.join(files[1]), folder.join("two/away.txt")).unwrap();
        press("end delete", cx);
        assert!(problem(cx).is_some());
        assert_eq!(there(), [true, false, true]);
        press("f5 end f2", cx);
        std::fs::rename(folder.join("two/away.txt"), folder.join(files[1])).unwrap();
        press("escape f5", cx);
        assert_eq!(below(rows(&view, cx)), all);

        // Of files with the same name only the selected one is changed.
        press("down end delete", cx);
        assert_eq!(problem(cx), None);
        assert_eq!(there(), [true, false, true]);
        assert_eq!(below(rows(&view, cx)), all[..3]);
        assert_eq!(selected(cx), [""; 0]);
        press("ctrl-z", cx);
        assert_eq!(there(), [true; 3]);
        cx.executor().advance_clock(crate::tab::WATCH * 2);
        settle(cx);
        assert_eq!(below(rows(&view, cx)), all, "back among the hits");

        press("end f2", cx);
        cx.simulate_input("same new");
        press("enter", cx);
        assert_eq!(problem(cx), None);
        assert_eq!(there(), [true, false, true]);
        assert!(folder.join("two/same new.txt").exists());
        assert_eq!(selected(cx), ["two/same new.txt"]);
        press("ctrl-z", cx);
        assert_eq!(there(), [true; 3]);
        press("f5 ctrl-a f2", cx);
        assert!(!tab(&view, cx).read_with(cx, |tab, _| tab.rename_many.is_some()));
        assert_eq!(there(), [true; 3]);

        // Hits in a folder follow it.
        press("home down f2", cx);
        cx.simulate_input("same bag");
        press("enter", cx);
        let moved = [files[0], "two/same bag", "two/same bag/same.txt", files[1]];
        assert_eq!(below(rows(&view, cx)), moved);
        press("ctrl-z", cx);
        press("f5", cx);
        assert_eq!(below(rows(&view, cx)), all);

        // A folder together with a file in it.
        press("home down shift-down delete", cx);
        assert_eq!(problem(cx), None);
        assert_eq!(there(), [true, true, false]);
        assert_eq!(below(rows(&view, cx)), [files[0], files[1]]);
        press("ctrl-z", cx);
        press("f5", cx);
        assert_eq!(there(), [true; 3]);
        press("end shift-delete", cx);
        cx.simulate_prompt_answer("Delete permanently");
        settle(cx);
        assert_eq!(there(), [true, false, true]);

        // Nothing to paste into; copies come from where the hits are.
        press("ctrl-v ctrl-shift-n", cx);
        assert_eq!(below(rows(&view, cx)), all[..3]);
        press("end ctrl-x", cx);
        view.update_in(cx, |v, window, cx| {
            v.go_to(Location::Folder(folder.join("to")), window, cx);
        });
        settle(cx);
        press("ctrl-v", cx);
        assert_eq!(rows(&view, cx), ["same.txt"]);
        let text = std::fs::read_to_string(folder.join("to/same.txt")).unwrap();
        assert_eq!((text.as_str(), there()), (files[2], [true, false, false]));

        // From a hit to its folder.
        find("other", cx);
        press("down", cx);
        tab(&view, cx).update_in(cx, |tab, window, cx| tab.show_in_folder(window, cx));
        settle(cx);
        assert_eq!(rows(&view, cx), ["other.txt", "same.txt"]);
        assert_eq!(selected(cx), ["other.txt"]);

        // Order by a column, and what can go wrong.
        find("same", cx);
        table.update(cx, |table, cx| {
            table.delegate_mut().sort_by(crate::files::SortBy::Folder);
            cx.notify();
        });
        settle(cx);
        assert_eq!(
            below(rows(&view, cx)),
            ["two/same box", files[0], "to/same.txt"]
        );
        press("ctrl-e", cx);
        cx.simulate_input("nothing");
        settle(cx);
        assert_eq!(rows(&view, cx), [""; 0]);
        press("ctrl-e", cx);
        cx.simulate_input("broken");
        settle(cx);
        assert_eq!(rows(&view, cx), ["no service"]);
        press("ctrl-e", cx);
        cx.simulate_input("slow");
        settle(cx);
        assert_eq!(rows(&view, cx).len(), 3);
        cx.executor().advance_clock(crate::tab::WATCH);
        settle(cx);
        assert_eq!(selected(cx), ["one/other.txt"], "the best one is selected");
        press("ctrl-e", cx);
        cx.simulate_input("broken");
        settle(cx);
        // A second pane without a history of its own.
        press("ctrl-shift-d", cx);
        assert_eq!(rows(&view, cx), ["no service"]);
        press("escape", cx);
        assert_eq!(rows(&view, cx), ["other.txt", "same.txt"]);
        crate::change::empty_test_folder(&folder);
    }

    #[gpui_kit::test]
    fn files_changed_last(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-last-{}", std::process::id()));
        let store = Store(Some(folder.join("store")));
        std::fs::create_dir_all(folder.join("files/sub")).unwrap();
        let files = folder.join("files");
        // Every file is changed a second after the one before.
        let clock = std::cell::Cell::new(1_700_000_000);
        let save = |name: &str| {
            std::fs::write(files.join(name), name).unwrap();
            clock.set(clock.get() + 1);
            let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(clock.get());
            let file = std::fs::File::options().write(true).open(files.join(name));
            file.unwrap().set_modified(time).unwrap();
        };
        ["a.txt", "sub/same.txt", "same.txt"]
            .iter()
            .for_each(|name| save(name));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let files = files.clone();
            cx.set_global(Source::new(move |query| {
                let mut hits = match query {
                    "" => Vec::new(),
                    "recent:" => walk("", &files),
                    query => walk(query, &files),
                };
                for hit in &mut hits {
                    let modified = std::fs::metadata(&hit.path).unwrap().modified().unwrap();
                    let since = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
                    hit.details.modified = since.as_secs() as u32;
                }
                hits.retain(|hit| !hit.is_dir);
                hits.sort_by_key(|hit| std::cmp::Reverse(hit.details.modified));
                Ok(index_service::protocol::Hits {
                    hits,
                    more: true,
                    reading: false,
                })
            }));
        });
        let open = |cx: &mut TestAppContext| {
            let store = store.clone();
            let window = cx.add_window(|window, cx| ExplorerWindow::new(None, store, window, cx));
            let view = window.root(cx).unwrap();
            (view, VisualTestContext::from_window(window.into(), cx))
        };
        let names = |view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext| {
            let start = format!("{}\\", files.display());
            let names = rows(view, cx).into_iter();
            names
                .map(|p| p.replace(&start, "").replace('\\', "/"))
                .collect::<Vec<_>>()
        };

        let (view, mut window) = open(cx);
        let cx = &mut window;
        settle(cx);
        view.update_in(cx, |v, window, cx| v.go_to(Location::Recent, window, cx));
        settle(cx);
        assert_eq!(names(&view, cx), ["same.txt", "sub/same.txt", "a.txt"]);
        let selected = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |t, cx| t.selected_names(cx).len())
        };
        assert_eq!(selected(cx), 0, "nothing was asked for");

        // Coming back to the tab shows what was saved meanwhile.
        cx.simulate_keystrokes("down");
        cx.simulate_keystrokes("ctrl-t");
        settle(cx);
        save("a.txt");
        cx.simulate_keystrokes("ctrl-1");
        settle(cx);
        let now = ["a.txt", "same.txt", "sub/same.txt"];
        assert_eq!(names(&view, cx), now);
        assert_eq!(selected(cx), 1);

        // Another order lasts until it is opened again.
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        table.update(cx, |t, _| {
            t.delegate_mut().sort_by(crate::files::SortBy::Modified)
        });
        cx.simulate_keystrokes("f5");
        settle(cx);
        assert_eq!(names(&view, cx), ["sub/same.txt", "same.txt", "a.txt"]);
        view.update_in(cx, |v, window, cx| v.go_to(Location::Recent, window, cx));
        settle(cx);
        assert_eq!(names(&view, cx), now);

        // Changes and searches work as with other hits.
        cx.simulate_keystrokes("end delete");
        settle(cx);
        assert!(!files.join("sub/same.txt").exists() && files.join("same.txt").exists());
        assert_eq!(names(&view, cx), now[..2]);
        cx.simulate_keystrokes("ctrl-z");
        settle(cx);
        assert!(files.join("sub/same.txt").exists());
        cx.simulate_keystrokes("ctrl-e");
        cx.simulate_input("sub");
        settle(cx);
        assert_eq!(names(&view, cx), [""; 0]);
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert_eq!(names(&view, cx), now);
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert_eq!(names(&view, cx), now, "there is nothing to leave");

        // Removed from the favorites like a folder, and remembered as a tab.
        tab(&view, cx).update(cx, |tab, cx| tab.toggle_favorite(cx));
        cx.executor().advance_clock(SAVE_AFTER * 2);
        settle(cx);
        assert!(!store.shows_recent());
        let (view, mut window) = open(&mut cx.cx.clone());
        settle(&mut window);
        assert_eq!(names(&view, &mut window), now);
        assert!(!view.read_with(&window, |v, cx| v.shared.favorites.read(cx).recent));
        tab(&view, &mut window).update(&mut window, |tab, cx| tab.toggle_favorite(cx));
        assert!(store.shows_recent());
        crate::change::empty_test_folder(&folder);
    }

    #[gpui_kit::test]
    fn files_as_tiles(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-tiles-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("files").join("sub")).unwrap();
        for number in 1..30 {
            // Long names must not move the other tiles.
            let more = " long".repeat(if number == 2 { 30 } else { 0 });
            let name = format!("f{number:02}{more}.txt");
            std::fs::write(folder.join("files").join(name), "x".repeat(number)).unwrap();
        }
        let store = Store(Some(folder.join("store")));
        let asked = Arc::new(Mutex::new(Vec::new()));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            let log = asked.clone();
            cx.set_global(PictureSource::new(move |path, room| {
                assert_eq!((room.width, room.height), (320, 240), "in pixels");
                log.lock().unwrap().push(path.to_owned());
                Thumb::Cloud
            }));
        });
        let start = Location::Folder(folder.join("files"));
        let open = |cx: &mut TestAppContext| {
            let (start, store) = (start.clone(), store.clone());
            let (view, cx) = cx
                .add_window_view(|window, cx| ExplorerWindow::new(Some(start), store, window, cx));
            (view, cx.clone())
        };
        let (view, mut window) = open(cx);
        let cx = &mut window;
        // Four tiles side by side.
        cx.simulate_resize(size(px(1000.), px(800.)));
        settle(cx);
        let is_grid = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |t, cx| t.table.read(cx).delegate().tiles.is_some())
        };
        let mut files: Vec<_> = std::fs::read_dir(folder.join("files"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        // Row numbers; "sub" is 0 and "f07.txt" 7.
        let selected = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |t, cx| t.table.read(cx).selected_rows(cx))
        };
        let lead = |cx: &mut VisualTestContext| {
            tab(&view, cx).read_with(cx, |t, cx| t.table.read(cx).selected_row())
        };
        assert!(!is_grid(cx));
        cx.simulate_keystrokes("down down ctrl-shift-2");
        settle(cx);
        assert!(is_grid(cx));
        assert_eq!(selected(cx), [1], "the selection stays");
        // Pictures of what is on the screen and of the next page, each once.
        settle(cx);
        let mut asked = std::mem::take(&mut *asked.lock().unwrap());
        asked.sort();
        files.pop(); // The folder has none.
        assert_eq!(asked, files);

        // Keys.
        for (keys, expected) in [
            ("down", 5),
            ("right", 6),
            ("up", 2),
            ("up", 2),
            ("left", 1),
            ("end", 29),
            ("up", 25),
            ("right right right", 28),
            ("home", 0),
            ("f", 1),
        ] {
            cx.simulate_keystrokes(keys);
            settle(cx);
            assert_eq!(selected(cx), [expected], "{keys}");
        }
        cx.simulate_keystrokes("shift-down");
        assert_eq!(selected(cx), [1, 2, 3, 4, 5]);
        cx.simulate_keystrokes("shift-left shift-left shift-left shift-left shift-left");
        assert_eq!(selected(cx), [0, 1], "the range turns around its anchor");
        assert_eq!(lead(cx), Some(0));
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(selected(cx).len(), 30);
        cx.simulate_keystrokes("escape");
        assert_eq!(selected(cx), [0; 0]);

        // The mouse.
        let at = |tile: usize| {
            let (x, y) = ((tile % 4) as f32, (tile / 4) as f32);
            point(px(250. + 182. * x + 60.), px(95. + 196. * y + 60.))
        };
        let (none, ctrl, shift) = (Modifiers::none(), Modifiers::control(), Modifiers::shift());
        cx.simulate_click(at(2), none);
        assert_eq!(selected(cx), [2]);
        cx.simulate_click(at(5), shift);
        assert_eq!(selected(cx), [2, 3, 4, 5]);
        cx.simulate_click(at(0), shift);
        assert_eq!(selected(cx), [0, 1, 2], "from the same anchor");
        cx.simulate_click(at(6), ctrl);
        assert_eq!((selected(cx), lead(cx)), (vec![0, 1, 2, 6], Some(6)));
        cx.simulate_click(at(1), ctrl);
        assert_eq!((selected(cx), lead(cx)), (vec![0, 2, 6], Some(6)));
        cx.simulate_click(at(4), Modifiers::control_shift());
        assert_eq!(selected(cx), [0, 1, 2, 3, 4, 6]);
        cx.simulate_click(at(3), none);
        assert_eq!(selected(cx), [3]);
        // A right click selects, unless the file is selected already.
        let right_click = |tile, cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(at(tile), MouseButton::Right, none);
            cx.simulate_mouse_up(at(tile), MouseButton::Right, none);
            settle(cx);
        };
        right_click(2, cx);
        assert_eq!(selected(cx), [2]);
        cx.simulate_keystrokes("escape");
        settle(cx);
        cx.simulate_click(at(3), shift);
        right_click(2, cx);
        assert_eq!(selected(cx), [2, 3]);
        cx.simulate_keystrokes("escape");
        settle(cx);

        // Dragging two files to the folder.
        cx.simulate_click(at(5), none);
        cx.simulate_click(at(6), ctrl);
        cx.simulate_mouse_down(at(6), MouseButton::Left, none);
        for step in [at(5), at(1), at(0)] {
            cx.simulate_mouse_move(step, MouseButton::Left, none);
        }
        cx.simulate_mouse_up(at(0), MouseButton::Left, none);
        settle(cx);
        for name in ["f05.txt", "f06.txt"] {
            assert!(folder.join("files").join("sub").join(name).exists());
        }
        assert_eq!(rows(&view, cx).len(), 28);
        cx.simulate_keystrokes("ctrl-z");
        settle(cx);
        assert_eq!(rows(&view, cx).len(), 30);

        // Another width keeps the selected file in view.
        cx.simulate_keystrokes("end");
        settle(cx);
        cx.simulate_resize(size(px(640.), px(800.)));
        settle(cx);
        settle(cx);
        cx.simulate_keystrokes("up");
        assert_eq!(selected(cx), [27], "two side by side");
        cx.simulate_resize(size(px(1000.), px(800.)));
        settle(cx);
        settle(cx);

        // A new name, with the keys of the input.
        cx.simulate_keystrokes("home right f2");
        settle(cx);
        cx.simulate_keystrokes("home right shift-right");
        cx.simulate_input("x");
        cx.simulate_keystrokes("enter");
        settle(cx);
        assert!(folder.join("files").join("fx1.txt").exists());
        assert_eq!((selected(cx), lead(cx)), (vec![29], Some(29)));
        cx.simulate_keystrokes("ctrl-z");
        settle(cx);

        // The order changes, the selection does not.
        cx.simulate_keystrokes("home right right");
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        let order = Sort {
            by: SortBy::Size,
            descending: true,
        };
        table.update(cx, |t, cx| {
            crate::table::sort_table(t, |files| files.set_order(order), cx);
        });
        settle(cx);
        assert_eq!(rows(&view, cx)[1], "f29.txt");
        assert_eq!(selected(cx), [28]);

        // Every folder has its own view. It is remembered, also for next time.
        cx.simulate_keystrokes("home enter");
        settle(cx);
        assert_eq!(rows(&view, cx), [""; 0]);
        assert!(!is_grid(cx));
        cx.simulate_keystrokes("alt-left");
        settle(cx);
        assert!(is_grid(cx));
        assert_eq!(selected(cx), [0], "back on the folder");
        let (other, mut window) = open(&mut cx.cx.clone());
        settle(&mut window);
        let grid = |cx: &mut VisualTestContext| {
            tab(&other, cx).read_with(cx, |t, cx| t.table.read(cx).delegate().tiles.is_some())
        };
        assert!(grid(&mut window));
        window.simulate_keystrokes("ctrl-shift-6");
        settle(&mut window);
        assert!(!grid(&mut window));
        assert_eq!(store.tiles(), Some(Vec::new()));
        crate::change::empty_test_folder(&folder);
    }

    #[gpui_kit::test]
    fn zooms_the_tiles(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-zoom-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("files")).unwrap();
        for number in 0..200 {
            std::fs::write(folder.join("files").join(format!("f{number:03}.txt")), "x").unwrap();
        }
        let store = Store(Some(folder.join("store")));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            cx.set_global(PictureSource::new(|_, _| Thumb::Nothing));
        });
        let start = Location::Folder(folder.join("files"));
        let (view, cx) = cx.add_window_view(|window, cx| {
            ExplorerWindow::new(Some(start), store.clone(), window, cx)
        });
        cx.simulate_resize(size(px(1000.), px(800.)));
        settle(cx);
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        // Tiles side by side, 0 for the list.
        let columns = |cx: &mut VisualTestContext| {
            let area = gpui_kit::Bounds::new(point(px(0.), px(0.)), size(px(1.), px(1.)));
            table.read_with(cx, |table, _| {
                let tiles = table.delegate().tiles.as_ref();
                tiles.map_or(0, |tiles| tiles.touched(area, px(750.), 200).0)
            })
        };
        let offset = |cx: &mut VisualTestContext| {
            table.read_with(cx, |table, _| {
                let tiles = table.delegate().tiles.as_ref().unwrap();
                f32::from(tiles.scroll.0.borrow().base_handle.offset().y)
            })
        };
        let wheel = |lines: f32, modifiers: Modifiers, cx: &mut VisualTestContext| {
            cx.simulate_event(ScrollEvent {
                position: point(px(500.), px(400.)),
                delta: ScrollDelta::Lines(point(0., lines)),
                modifiers,
                ..Default::default()
            });
            settle(cx);
        };
        let (none, ctrl) = (Modifiers::none(), Modifiers::control());

        // From the list to tiles, larger, and back.
        wheel(3., ctrl, cx);
        assert_eq!(columns(cx), 4);
        wheel(3., ctrl, cx);
        assert_eq!(
            (columns(cx), offset(cx)),
            (3, 0.),
            "does not scroll as well"
        );
        assert_eq!(store.tile_size(), Some(224.));
        // Touchpads send small steps.
        wheel(-0.4, ctrl, cx);
        assert_eq!(columns(cx), 3);
        wheel(-0.7, ctrl, cx);
        assert_eq!(columns(cx), 4);
        wheel(-3., none, cx);
        assert!(offset(cx) < 0., "without Ctrl it scrolls");
        for expected in [5, 7, 0, 0] {
            cx.simulate_keystrokes("ctrl--");
            settle(cx);
            assert_eq!(columns(cx), expected);
        }
        for expected in [7, 5, 4, 3, 2, 1, 1] {
            cx.simulate_keystrokes("ctrl-+");
            settle(cx);
            assert_eq!(columns(cx), expected);
        }
        cx.simulate_keystrokes("ctrl-0");
        settle(cx);
        assert_eq!(columns(cx), 4);

        // The selected file stays in view.
        cx.simulate_keystrokes("end left left");
        settle(cx);
        let in_view = |cx: &mut VisualTestContext| {
            table.read_with(cx, |table, _| {
                let tiles = table.delegate().tiles.as_ref().unwrap();
                let state = tiles.scroll.0.borrow();
                let handle = &state.base_handle;
                let (top, height) = (-handle.offset().y, handle.bounds().size.height);
                let area = gpui_kit::Bounds::new(point(px(0.), top), size(px(750.), height));
                let (columns, (lines, _)) = tiles.touched(area, px(750.), 200);
                lines.contains(&(197 / columns))
            })
        };
        assert!(in_view(cx));
        for keys in ["ctrl-+", "ctrl-+", "ctrl--", "ctrl--", "ctrl--", "ctrl--"] {
            cx.simulate_keystrokes(keys);
            settle(cx);
            assert!(in_view(cx), "{keys}");
        }
        assert_eq!(
            crate::views::Views::new(store).size,
            crate::grid::TileSize::from_width(0.)
        );
        crate::change::empty_test_folder(&folder);
    }

    #[gpui_kit::test]
    fn preview_beside_the_files(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-dock-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("files")).unwrap();
        let pages = crate::pdf::tests::sample(&[150; 30]);
        std::fs::write(folder.join("files").join("a.pdf"), pages).unwrap();
        std::fs::write(folder.join("files").join("b.txt"), "text").unwrap();
        let store = Store(Some(folder.join("store")));
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Location::Folder(folder.join("files"));
        let open = |cx: &mut TestAppContext| {
            let (start, store) = (start.clone(), store.clone());
            let (view, cx) = cx
                .add_window_view(|window, cx| ExplorerWindow::new(Some(start), store, window, cx));
            (view, cx.clone())
        };
        let (view, mut window) = open(cx);
        let cx = &mut window;
        cx.simulate_resize(size(px(1200.), px(800.)));
        settle(cx);
        let look = |view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext| {
            cx.executor().advance_clock(SAVE_AFTER);
            settle(cx);
            view.read_with(cx, |view, cx| {
                Some(match &view.preview.as_ref()?.0.read(cx).look {
                    Look::Pdf(pdf) => format!("{:?}", pdf.read(cx).place()),
                    Look::Text { lines, .. } => lines[0].to_string(),
                    Look::Nothing(hint) => hint.to_string(),
                    _ => "?".into(),
                })
            })
        };
        let hint = Some("Select a file to see it here.".to_owned());
        cx.simulate_keystrokes("down");
        assert_eq!(look(&view, cx), None, "off at first");
        cx.simulate_keystrokes("alt-p");
        assert_eq!(look(&view, cx).as_deref(), Some("(1, 30)"));
        cx.simulate_keystrokes("down");
        assert_eq!(look(&view, cx).as_deref(), Some("text"), "follows");
        cx.simulate_click(point(px(290.), px(116.)), Modifiers::none());
        assert_eq!(look(&view, cx).as_deref(), Some("(1, 30)"), "a click");
        let width = |view: &Entity<ExplorerWindow>, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let Look::Pdf(pdf) = &view.preview.as_ref().unwrap().0.read(cx).look else {
                    panic!("no pages");
                };
                f32::from(pdf.read(cx).room().width).round()
            })
        };
        assert_eq!(width(&view, cx), 420.);
        // Off and on, and another width by dragging the edge.
        cx.simulate_keystrokes("alt-p alt-p");
        look(&view, cx);
        assert_eq!(width(&view, cx), 420.);
        let edge = |x: f32| point(px(x), px(400.));
        cx.simulate_mouse_down(edge(780.), MouseButton::Left, Modifiers::none());
        for x in [770., 740., 700.] {
            cx.simulate_mouse_move(edge(x), MouseButton::Left, Modifiers::none());
            settle(cx);
        }
        cx.simulate_mouse_up(edge(700.), MouseButton::Left, Modifiers::none());
        settle(cx);
        assert!((width(&view, cx) - 500.).abs() < 5., "{}", width(&view, cx));
        assert!((store.dock().width - 500.).abs() < 5.);
        cx.simulate_keystrokes("alt-p alt-p");
        look(&view, cx);
        assert!((width(&view, cx) - 500.).abs() < 5., "{}", width(&view, cx));
        // The wheel turns the pages, which are drawn on the way.
        cx.simulate_mouse_move(point(px(1000.), px(400.)), None, Modifiers::none());
        for _ in 0..3 {
            cx.simulate_event(ScrollEvent {
                position: point(px(1000.), px(400.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-1000.))),
                ..Default::default()
            });
            settle(cx);
        }
        let place = look(&view, cx);
        assert_eq!(place.as_deref(), Some("(5, 30)"));
        // Reading the folder again changes nothing.
        cx.simulate_keystrokes("f5");
        assert_eq!(look(&view, cx), place);
        // The file is not kept open.
        std::fs::rename(folder.join("files"), folder.join("moved")).unwrap();
        std::fs::rename(folder.join("moved"), folder.join("files")).unwrap();
        cx.simulate_keystrokes("f5 escape");
        assert_eq!(look(&view, cx), hint);

        // The current pane counts.
        cx.simulate_keystrokes("home");
        assert_eq!(look(&view, cx).as_deref(), Some("(1, 30)"));
        cx.simulate_keystrokes("ctrl-shift-d");
        assert_eq!(look(&view, cx).as_deref(), Some("(1, 30)"), "same file");
        cx.simulate_keystrokes("end");
        assert_eq!(look(&view, cx).as_deref(), Some("text"));
        cx.simulate_keystrokes("f6");
        assert_eq!(look(&view, cx).as_deref(), Some("(1, 30)"));

        // Remembered, and off again.
        let (other, mut second) = open(&mut cx.cx.clone());
        settle(&mut second);
        assert_eq!(look(&other, &mut second), hint);
        second.simulate_keystrokes("alt-p");
        assert_eq!(look(&other, &mut second), None);
        assert!(!store.dock().shown);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn selecting_with_a_frame(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-frame-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for number in 0..60 {
            std::fs::write(folder.join(format!("f{number:02}.txt")), "x").unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Some(Location::Folder(folder.clone()));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        cx.simulate_resize(size(px(1000.), px(800.)));
        settle(cx);
        let (none, ctrl, shift) = (Modifiers::none(), Modifiers::control(), Modifiers::shift());
        let table = tab(&view, cx).read_with(cx, |tab, _| tab.table.clone());
        let selected = |cx: &mut VisualTestContext| {
            table.read_with(cx, |t, cx| (t.selected_rows(cx), t.selected_row()))
        };
        let hold = |from, to, keys, cx: &mut VisualTestContext| {
            cx.simulate_mouse_down(from, MouseButton::Left, keys);
            for at in [from + (to - from) * 0.5, to] {
                cx.simulate_mouse_move(at, MouseButton::Left, keys);
                settle(cx);
            }
        };
        let draw = |from, to, keys, cx: &mut VisualTestContext| {
            hold(from, to, keys, cx);
            cx.simulate_mouse_up(to, MouseButton::Left, keys);
            settle(cx);
        };

        // The list, beside the names.
        let row = |index: usize| point(px(600.), px(116. + 30. * index as f32));
        draw(row(2), row(4), none, cx);
        assert_eq!(selected(cx), (vec![2, 3, 4], Some(4)));
        draw(row(7), row(6), none, cx);
        assert_eq!(selected(cx), (vec![6, 7], Some(6)), "ends at the mouse");
        draw(row(1), row(2), shift, cx);
        assert_eq!(selected(cx).0, [1, 2, 6, 7], "in addition");
        draw(row(2), row(6), ctrl, cx);
        assert_eq!(selected(cx).0, [1, 3, 4, 5, 7], "the other way round");
        // It shrinks again, and ends with Escape.
        hold(row(2), row(8), none, cx);
        assert_eq!(selected(cx).0.len(), 7);
        cx.simulate_mouse_move(row(3), MouseButton::Left, none);
        assert_eq!(selected(cx).0, [2, 3]);
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_move(row(5), MouseButton::Left, none);
        cx.simulate_mouse_up(row(5), MouseButton::Left, none);
        settle(cx);
        assert_eq!(selected(cx).0, [2, 3]);
        // A click is still a click, and the header sorts as before.
        cx.simulate_click(row(5), none);
        assert_eq!(selected(cx).0, [5]);

        // Goes on below the list while the mouse is held still.
        let below = point(px(600.), px(799.));
        hold(row(1), below, none, cx);
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(16));
            cx.run_until_parked();
        }
        settle(cx);
        assert_eq!(selected(cx), ((1..60).collect(), Some(59)));
        cx.simulate_mouse_up(below, MouseButton::Left, none);
        settle(cx);
        cx.simulate_mouse_move(row(1), None, none);
        assert_eq!(selected(cx).0.len(), 59, "nothing follows any more");

        // Below the last file a frame touches none, and a click selects none.
        cx.simulate_resize(size(px(1000.), px(2200.)));
        settle(cx);
        draw(row(63), row(65), none, cx);
        assert_eq!(selected(cx).0, [0; 0]);
        draw(row(63), row(58), none, cx);
        assert_eq!(selected(cx), (vec![58, 59], Some(58)));
        cx.simulate_click(row(63), none);
        assert_eq!(selected(cx).0, [0; 0]);

        // Tiles, four side by side, from the gaps between them. The sidebar
        // is narrower here, the files begin at 151.
        cx.simulate_resize(size(px(1000.), px(800.)));
        cx.simulate_keystrokes("home ctrl-shift-2");
        settle(cx);
        settle(cx);
        let tile = |tile: usize| {
            let (x, y) = ((tile % 4) as f32, (tile / 4) as f32);
            point(px(161. + 207. * x + 100.), px(95. + 196. * y + 60.))
        };
        let gap = point(px(158.), px(150.));
        draw(gap, tile(5), none, cx);
        assert_eq!(selected(cx), (vec![0, 1, 4, 5], Some(5)));
        // Arrow keys and Shift continue from there.
        cx.simulate_keystrokes("shift-right");
        assert_eq!(selected(cx).0, [0, 1, 2, 3, 4, 5, 6]);
        draw(gap, gap + point(px(3.), px(300.)), none, cx);
        assert_eq!(selected(cx).0, [0; 0], "only beside the tiles");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[gpui_kit::test]
    fn dragging_files(cx: &mut TestAppContext) {
        let folder =
            crate::change::temp_dir().join(format!("explorer-drag-{}", std::process::id()));
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::create_dir_all(folder.with_extension("out")).unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(folder.join(name), name).unwrap();
        }
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
        });
        let start = Some(Location::Folder(folder.clone()));
        let (view, cx) = cx
            .add_window_view(|window, cx| ExplorerWindow::new(start, Store::default(), window, cx));
        settle(cx);
        // On the name. Beside it a frame would begin.
        let row = |index: usize| point(px(280.), px(116. + 30. * index as f32));
        let begin = |from: Point<Pixels>, to: Point<Pixels>, cx: &mut VisualTestContext| {
            let keys = Modifiers::none();
            cx.simulate_mouse_down(from, MouseButton::Left, keys);
            for at in [from + point(px(5.), px(0.)), to] {
                cx.simulate_mouse_move(at, MouseButton::Left, keys);
                settle(cx);
            }
        };
        let drag = |from, to, keys, cx: &mut VisualTestContext| {
            begin(from, to, cx);
            cx.simulate_mouse_up(to, MouseButton::Left, keys);
            settle(cx);
        };
        let sub = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let mut names: Vec<_> = std::fs::read_dir(folder.join("sub"))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let none = Modifiers::none();
        assert_eq!(rows(&view, cx).len(), 5);

        // Nothing happens on another file, on the empty space, on the folder
        // itself, right where it began, and after Escape.
        drag(row(1), row(3), none, cx);
        drag(row(1), row(8), none, cx);
        drag(row(0), row(0) + point(px(60.), px(0.)), none, cx);
        drag(
            row(1),
            row(1) + point(px(8.), px(0.)),
            Modifiers::control(),
            cx,
        );
        begin(row(1), row(0), cx);
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(row(0), MouseButton::Left, none);
        settle(cx);
        assert_eq!(rows(&view, cx), ["sub", "a.txt", "b.txt", "c.txt", "d.txt"]);
        assert_eq!(sub(cx), [""; 0]);

        // The file under the mouse, or all selected ones if it is one of them.
        drag(row(1), row(0), none, cx);
        assert_eq!(rows(&view, cx), ["sub", "b.txt", "c.txt", "d.txt"]);
        drag(row(1), row(0), Modifiers::control(), cx);
        assert_eq!(rows(&view, cx).len(), 4);
        assert_eq!(sub(cx), ["a.txt", "b.txt"]);
        cx.simulate_click(row(2), none);
        cx.simulate_click(row(3), Modifiers::shift());
        settle(cx);
        drag(row(3), row(0), none, cx);
        assert_eq!(rows(&view, cx), ["sub", "b.txt"]);
        assert_eq!(sub(cx), ["a.txt", "b.txt", "c.txt", "d.txt"]);
        cx.simulate_keystrokes("ctrl-z ctrl-z ctrl-z");
        settle(cx);
        assert_eq!(rows(&view, cx).len(), 5);
        assert_eq!(sub(cx), [""; 0]);

        // To the other pane, which shows it at once, as does the first one.
        cx.simulate_keystrokes("ctrl-shift-d");
        settle(cx);
        view.update_in(cx, |v, window, cx| {
            v.go_to(Location::Folder(folder.join("sub")), window, cx);
        });
        settle(cx);
        let width = cx.update(|window, _| window.viewport_size().width);
        let right = point(width - px(100.), px(300.));
        drag(row(1), right, none, cx);
        let shown = view.read_with(cx, |v, cx| {
            let tabs = v.visible_tabs();
            tabs.map(
                |tab| match &tab.read(cx).table.read(cx).delegate().content {
                    Content::Folder(listing) => listing.entries.len(),
                    _ => 0,
                },
            )
            .collect::<Vec<_>>()
        });
        assert_eq!(shown, [4, 1]);
        // Back by dropping it on the tab of the first pane.
        let right_row = point(px(240.) + (width - px(240.)) / 2. + px(40.), px(116.));
        drag(right_row, point(px(300.), px(14.)), none, cx);
        assert_eq!(sub(cx), [""; 0]);
        assert!(folder.join("a.txt").exists());

        // From other programs, always as a copy.
        let outside = folder.with_extension("out").join("x.txt");
        std::fs::write(&outside, "x").unwrap();
        let paths = ExternalPaths([outside.clone()].into_iter().collect());
        for event in [
            FileDropEvent::Entered {
                position: right,
                paths,
            },
            FileDropEvent::Pending { position: right },
            FileDropEvent::Submit { position: right },
        ] {
            cx.simulate_event(event);
            settle(cx);
        }
        assert_eq!(sub(cx), ["x.txt"]);
        assert!(outside.exists());

        // Our own files are moved as usual after leaving the window.
        let own = folder.join("b.txt");
        let paths = ExternalPaths([own.clone()].into_iter().collect());
        crate::drag_out::pretend(true);
        for event in [
            FileDropEvent::Entered {
                position: right,
                paths,
            },
            FileDropEvent::Submit { position: right },
        ] {
            cx.simulate_event(event);
            settle(cx);
        }
        crate::drag_out::pretend(false);
        assert_eq!(sub(cx), ["b.txt", "x.txt"]);
        assert!(!own.exists());
        crate::change::empty_test_folder(&folder.with_extension("out"));
        crate::change::empty_test_folder(&folder);
    }
}
