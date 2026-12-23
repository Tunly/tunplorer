//! Pinned folders, shared by the sidebar and all tabs.

use std::io;
use std::path::{Path, PathBuf};

use gpui_kit::*;

use crate::files;
use crate::history::Location;
use crate::store::Store;

pub struct Favorites {
    pub list: Vec<PathBuf>,
    /// The files changed last are pinned as well.
    pub recent: bool,
    /// Folders Windows shows under another name than the one on disk.
    known: Vec<(PathBuf, &'static str)>,
    store: Store,
}

impl Favorites {
    /// Starts with the personal folders until something is pinned or removed.
    pub fn new(store: Store) -> Self {
        let known = files::personal_folders();
        let personal = || known.iter().map(|(path, _)| path.clone()).collect();
        Self {
            list: store.favorites().unwrap_or_else(personal),
            known,
            recent: store.shows_recent(),
            store,
        }
    }

    pub fn name(&self, path: &Path) -> String {
        let known = self.known.iter().find(|(known, _)| known == path);
        known.map_or_else(
            || Location::Folder(path.into()).title(),
            |(_, name)| (*name).into(),
        )
    }

    /// Whether it is pinned. `None` if it cannot be.
    pub fn contains(&self, location: &Location) -> Option<bool> {
        match location {
            Location::Folder(path) => Some(self.list.contains(path)),
            Location::Recent => Some(self.recent),
            Location::ThisPc | Location::Search(_) => None,
        }
    }

    /// Pins a location, or removes it if it is pinned.
    pub fn toggle(&mut self, location: &Location, cx: &mut Context<Self>) -> io::Result<()> {
        match location {
            Location::Folder(path) => self.toggle_folder(path)?,
            Location::Recent => {
                self.store.save_shows_recent(!self.recent)?;
                self.recent = !self.recent;
            }
            Location::ThisPc | Location::Search(_) => {}
        }
        cx.notify();
        Ok(())
    }

    fn toggle_folder(&mut self, path: &Path) -> io::Result<()> {
        // Another window may have changed them.
        let mut list = self.store.favorites().unwrap_or_else(|| self.list.clone());
        if self.list.iter().any(|favorite| favorite == path) {
            list.retain(|favorite| favorite != path);
        } else if !list.iter().any(|favorite| favorite == path) {
            list.push(path.into());
        }
        self.store.save_favorites(&list)?;
        self.list = list;
        Ok(())
    }
}
