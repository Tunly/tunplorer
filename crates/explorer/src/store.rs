//! What is remembered between starts, as small JSON files in one folder.

use std::path::PathBuf;
use std::{env, fs, io};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::history::Location;

const FAVORITES: &str = "favorites.json";
const RECENT: &str = "recent.json";
const SESSION: &str = "tabs.json";
const TILES: &str = "tiles.json";
const TILE_SIZE: &str = "tile-size.json";
const PREVIEW: &str = "preview.json";

/// Without a folder nothing is remembered.
#[derive(Clone, Default)]
pub struct Store(pub Option<PathBuf>);

/// The preview beside the files.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dock {
    pub shown: bool,
    pub width: f32,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            shown: false,
            width: 420.,
        }
    }
}

/// Open tabs by path, `None` being tr!("This PC", "Dieser PC").
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub panes: Vec<PaneTabs>,
    pub active: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PaneTabs {
    pub tabs: Vec<Option<String>>,
    pub current: usize,
}

impl Store {
    /// `EXPLORER_DATA` replaces the usual folder, for tests.
    pub fn from_environment() -> Self {
        let usual = || Some(PathBuf::from(env::var_os("APPDATA")?).join("Tunplorer"));
        Self(
            env::var_os("EXPLORER_DATA")
                .map(PathBuf::from)
                .or_else(usual),
        )
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let text = fs::read(self.0.as_ref()?.join(name)).ok()?;
        serde_json::from_slice(&text).ok()
    }

    fn write(&self, name: &str, value: &impl Serialize) -> io::Result<()> {
        let Some(folder) = &self.0 else {
            return Ok(());
        };
        fs::create_dir_all(folder)?;
        // Renaming never leaves a half-written file behind.
        let unfinished = folder.join(format!("{name}.{}", std::process::id()));
        fs::write(&unfinished, serde_json::to_vec_pretty(value)?)?;
        fs::rename(&unfinished, folder.join(name))
    }

    /// `None` until something was saved.
    pub fn favorites(&self) -> Option<Vec<PathBuf>> {
        self.read(FAVORITES)
    }

    pub fn save_favorites(&self, favorites: &[PathBuf]) -> io::Result<()> {
        self.write(FAVORITES, &favorites)
    }

    /// Whether the files changed last are listed among the favorites.
    pub fn shows_recent(&self) -> bool {
        self.read(RECENT).unwrap_or(true)
    }

    pub fn save_shows_recent(&self, shown: bool) -> io::Result<()> {
        self.write(RECENT, &shown)
    }

    /// What is shown as tiles, see `Views`.
    pub fn tiles(&self) -> Option<Vec<String>> {
        self.read(TILES)
    }

    pub fn save_tiles(&self, tiles: &[String]) -> io::Result<()> {
        self.write(TILES, &tiles)
    }

    /// Width of the pictures in tiles.
    pub fn tile_size(&self) -> Option<f32> {
        self.read(TILE_SIZE)
    }

    pub fn save_tile_size(&self, width: f32) -> io::Result<()> {
        self.write(TILE_SIZE, &width)
    }

    pub fn dock(&self) -> Dock {
        let dock: Dock = self.read(PREVIEW).unwrap_or_default();
        Dock {
            width: dock.width.clamp(200., 2000.),
            ..dock
        }
    }

    pub fn save_dock(&self, dock: &Dock) -> io::Result<()> {
        self.write(PREVIEW, dock)
    }

    /// Only a session that can be shown: one or two panes, none empty.
    pub fn session(&self) -> Option<Session> {
        let mut session: Session = self.read(SESSION)?;
        session.panes.retain(|pane| !pane.tabs.is_empty());
        session.panes.truncate(2);
        for pane in &mut session.panes {
            pane.current = pane.current.min(pane.tabs.len() - 1);
        }
        session.active = session.active.min(session.panes.len().checked_sub(1)?);
        Some(session)
    }

    pub fn save_session(&self, session: &Session) -> io::Result<()> {
        self.write(SESSION, session)
    }
}

impl PaneTabs {
    pub fn locations(&self) -> impl Iterator<Item = Location> {
        self.tabs.iter().map(|tab| {
            let location = tab.as_deref().and_then(Location::parse);
            location.unwrap_or(Location::ThisPc)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_missing_and_damaged_files() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-store-{}", std::process::id()));
        let store = Store(Some(folder.clone()));
        assert!(store.session().is_none() && store.favorites().is_none());

        let tabs = |tabs: &[&str], current| PaneTabs {
            tabs: tabs.iter().map(|t| Some(t.to_string())).collect(),
            current,
        };
        let session = Session {
            panes: vec![tabs(&["C:\\a", "C:\\ö"], 1), tabs(&["D:\\"], 0)],
            active: 1,
        };
        store.save_session(&session).unwrap();
        assert_eq!(store.session(), Some(session));

        // Edited by hand or from another version.
        let odd = Session {
            panes: vec![tabs(&[], 3), tabs(&["C:\\a"], 9)],
            active: 7,
        };
        store.save_session(&odd).unwrap();
        let expected = Session {
            panes: vec![tabs(&["C:\\a"], 0)],
            active: 0,
        };
        assert_eq!(store.session(), Some(expected));
        for text in ["", "{", "{\"panes\":[],\"active\":0}"] {
            fs::write(folder.join(SESSION), text).unwrap();
            assert_eq!(store.session(), None);
        }
        assert_eq!(store.dock(), Dock::default());
        fs::write(folder.join(PREVIEW), "{\"shown\":true,\"width\":1}").unwrap();
        let narrow = Dock {
            shown: true,
            width: 200.,
        };
        assert_eq!(store.dock(), narrow);
        store.save_dock(&narrow).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2, "no leftovers");
        fs::remove_dir_all(&folder).unwrap();
    }
}
