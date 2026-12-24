//! The map of a folder in place of its list.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::*;

use super::sizes::is_on_drive;
use super::{FolderTab, TabEvent};
use crate::disk_map::{DiskMap, MapEvent};
use crate::history::Location;

/// The index learns of changes a moment later.
const AFTER_CHANGE: Duration = Duration::from_millis(500);

/// The map, as long as this tab shows one.
#[derive(Default)]
pub struct Mapping {
    /// Also for the folders opened next.
    wanted: bool,
    shown: Option<(Entity<DiskMap>, Subscription)>,
}

impl FolderTab {
    pub fn map(&self) -> Option<&Entity<DiskMap>> {
        self.mapping.shown.as_ref().map(|(map, _)| map)
    }

    /// Whether there can be a map of the open folder.
    pub(super) fn has_map(&self) -> bool {
        self.location.path().is_some_and(is_on_drive)
    }

    pub fn toggle_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.map().is_some() || self.has_map() {
            self.show_map(self.map().is_none(), window, cx);
        }
    }

    pub(super) fn show_map(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        if shown == self.mapping.wanted {
            return;
        }
        self.cancel_rename(window, cx);
        self.close_preview(cx);
        self.filter = None;
        self.apply_filter(cx);
        self.mapping.wanted = shown;
        self.follow_map(window, cx);
        self.focus(window, cx);
        // The preview beside it is about the selection.
        cx.notify();
    }

    /// Shows the open folder in the map, if there is to be one.
    pub(super) fn follow_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.location.path().filter(|_| self.has_map());
        let Some(folder) = folder.filter(|_| self.mapping.wanted) else {
            self.mapping.shown = None;
            return;
        };
        let folder = folder.to_owned();
        if let Some(map) = self.map() {
            map.update(cx, |map, cx| map.open(folder, cx));
            return;
        }
        let map = cx.new(|cx| DiskMap::new(folder, cx));
        let events = cx.subscribe_in(&map, window, |this, _, event, window, cx| match event {
            MapEvent::Enter(folder) => {
                if this.location.path() != Some(folder) {
                    this.go_to(Location::Folder(folder.clone()), window, cx);
                }
            }
            MapEvent::OpenTab(folder) => {
                cx.emit(TabEvent::OpenTab(Location::Folder(folder.clone())));
            }
            MapEvent::Changed => cx.notify(),
        });
        self.mapping.shown = Some((map, events));
    }

    pub(super) fn reload_map(&mut self, after_change: bool, cx: &mut Context<Self>) {
        if let Some(map) = self.map() {
            let delay = if after_change {
                AFTER_CHANGE
            } else {
                Duration::ZERO
            };
            map.update(cx, |map, cx| map.load(delay, cx));
        }
    }

    /// The selected file or folder, and whether it is a folder.
    pub(super) fn chosen(&self, cx: &App) -> Option<(PathBuf, bool)> {
        match self.map() {
            Some(map) => map.read(cx).selected(),
            None => self.target(self.table.read(cx).selected_row()?, cx),
        }
    }
}
