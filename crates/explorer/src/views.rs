//! Which folders are shown as tiles, and how large, shared by all tabs.

use std::io;

use crate::grid::TileSize;
use crate::history::Location;
use crate::store::Store;

/// The oldest are forgotten.
const REMEMBER: usize = 1000;

pub struct Views {
    /// Last the one changed last.
    tiles: Vec<String>,
    /// The same everywhere.
    pub size: TileSize,
    store: Store,
}

/// All searches have one view in common, except that those within files have
/// their own, as only the list shows the place. `None` if there is no choice.
fn key(location: &Location) -> Option<String> {
    match location {
        Location::ThisPc => None,
        Location::Folder(path) => Some(path.to_string_lossy().to_lowercase()),
        Location::Search(search) if search.inside => Some("inside:".into()),
        Location::Search(_) => Some("search:".into()),
        Location::Recent => Some("recent:".into()),
    }
}

impl Views {
    pub fn new(store: Store) -> Self {
        Self {
            tiles: store.tiles().unwrap_or_default(),
            size: store
                .tile_size()
                .map_or_else(TileSize::default, TileSize::from_width),
            store,
        }
    }

    pub fn shows_tiles(&self, location: &Location) -> bool {
        key(location).is_some_and(|key| self.tiles.contains(&key))
    }

    pub fn set_size(&mut self, size: TileSize) -> io::Result<()> {
        self.size = size;
        self.store.save_tile_size(size.picture_width())
    }

    pub fn set(&mut self, location: &Location, tiles: bool) -> io::Result<()> {
        let Some(key) = key(location) else {
            return Ok(());
        };
        // Another window may have changed them.
        if let Some(now) = self.store.tiles() {
            self.tiles = now;
        }
        self.tiles.retain(|other| *other != key);
        if tiles {
            self.tiles.push(key);
        }
        let excess = self.tiles.len().saturating_sub(REMEMBER);
        self.tiles.drain(..excess);
        self.store.save_tiles(&self.tiles)
    }
}
