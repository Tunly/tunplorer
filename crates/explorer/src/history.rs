//! Where the window is, and how it got there.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// How `kept` writes `Recent`, in every language.
const RECENT: &str = "Zuletzt geändert";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    ThisPc,
    Folder(PathBuf),
    Search(Search),
    /// The files changed last, on all drives.
    Recent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub text: String,
    /// The folder that was open before.
    pub from: Option<PathBuf>,
    /// Only below that folder.
    pub here: bool,
    /// Within the files below that folder, not in names.
    pub inside: bool,
}

impl Search {
    /// As the index service understands it.
    pub fn query(&self) -> String {
        let mut query = self.text.clone();
        if let (true, Some(folder)) = (self.here, &self.from) {
            // An open quote would swallow the folder.
            if query.matches('"').count() % 2 == 1 {
                query.push('"');
            }
            query += &format!(" in:\"{}\"", folder.display());
        }
        query
    }
}

impl Location {
    pub fn title(&self) -> String {
        match self {
            Self::ThisPc => tr!("This PC", "Dieser PC").into(),
            Self::Folder(path) => match path.file_name() {
                Some(name) => name.to_string_lossy().into_owned(),
                None => path.display().to_string(),
            },
            Self::Search(search) if search.inside => {
                trf!("Content: {}", "Inhalt: {}", search.text.trim())
            }
            Self::Search(search) => trf!("Search: {}", "Suche: {}", search.text.trim()),
            Self::Recent => tr!("Recently changed", RECENT).into(),
        }
    }

    /// Whether files are searched for a text.
    pub fn is_inside(&self) -> bool {
        self.search().is_some_and(|search| search.inside)
    }

    /// The open folder.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Folder(path) => Some(path),
            Self::ThisPc | Self::Search(_) | Self::Recent => None,
        }
    }

    pub fn search(&self) -> Option<&Search> {
        match self {
            Self::Search(search) => Some(search),
            _ => None,
        }
    }

    /// What to ask the index service, if the files come from there.
    pub fn query(&self) -> Option<String> {
        match self {
            Self::Search(search) if search.inside => None,
            Self::Search(search) => Some(search.query()),
            Self::Recent => Some("recent:".into()),
            Self::ThisPc | Self::Folder(_) => None,
        }
    }

    /// Whether the files come out of many folders.
    pub fn has_hits(&self) -> bool {
        matches!(self, Self::Search(_) | Self::Recent)
    }

    /// What to come back to next time, for `parse`. `None` is "This PC". Of
    /// a search only its folder is remembered.
    pub fn kept(&self) -> Option<&str> {
        match self {
            Self::Search(search) => search.from.as_ref()?.to_str(),
            Self::Recent => Some(RECENT),
            other => other.path()?.to_str(),
        }
    }

    pub fn parent(&self) -> Option<Self> {
        let path = self.path()?;
        Some(
            path.parent()
                .map_or(Self::ThisPc, |parent| Self::Folder(parent.into())),
        )
    }

    /// The way here from tr!("This PC", "Dieser PC"), as label and target of each step.
    pub fn trail(&self) -> Vec<(String, Location)> {
        let mut steps = vec![(Self::ThisPc.title(), Self::ThisPc)];
        let Some(path) = self.path() else {
            if self.has_hits() {
                steps.push((self.title(), self.clone()));
            }
            return steps;
        };
        let mut current = PathBuf::new();
        for part in path.components() {
            current.push(part);
            match part {
                // The root follows its prefix; together they are one step.
                Component::Prefix(_) => {}
                Component::RootDir => {
                    let name = current.display().to_string();
                    let name = name.trim_end_matches('\\').to_owned();
                    steps.push((name, Self::Folder(current.clone())));
                }
                _ => {
                    let name = part.as_os_str().to_string_lossy().into_owned();
                    steps.push((name, Self::Folder(current.clone())));
                }
            }
        }
        steps
    }

    /// Understands what people type or paste into the address bar.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_matches('"').trim();
        if text.is_empty() {
            return None;
        }
        if ["this pc", "dieser pc"].contains(&&*text.to_ascii_lowercase()) {
            return Some(Self::ThisPc);
        }
        if ["Recently changed", RECENT]
            .iter()
            .any(|name| text.eq_ignore_ascii_case(name))
        {
            return Some(Self::Recent);
        }
        // "C:" alone would mean the current folder of that drive.
        let text = if text.len() == 2 && text.ends_with(':') {
            format!("{text}\\")
        } else {
            text.into()
        };
        let path = Path::new(&text);
        if !path.is_absolute() {
            return None;
        }
        // Collecting the components normalises slashes and trailing ones.
        std::path::absolute(path)
            .ok()
            .map(|p| Self::Folder(p.components().collect()))
    }
}

/// A visited location and what was selected when leaving it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub location: Location,
    pub selected: Option<OsString>,
}

impl From<Location> for Visit {
    fn from(location: Location) -> Self {
        Self {
            location,
            selected: None,
        }
    }
}

#[derive(Default)]
pub struct History {
    back: Vec<Visit>,
    forward: Vec<Visit>,
}

impl History {
    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn leave(&mut self, current: Visit) {
        self.back.push(current);
        self.forward.clear();
    }

    /// The last location, as if it had never been left.
    pub fn take_back(&mut self) -> Option<Visit> {
        self.back.pop()
    }

    pub fn go_back(&mut self, current: Visit) -> Option<Visit> {
        let target = self.back.pop()?;
        self.forward.push(current);
        Some(target)
    }

    pub fn go_forward(&mut self, current: Visit) -> Option<Visit> {
        let target = self.forward.pop()?;
        self.back.push(current);
        Some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &str) -> Location {
        Location::Folder(path.into())
    }

    #[test]
    fn trail_and_parent() {
        let steps: Vec<_> = folder("C:\\Users\\me").trail();
        let expected = [
            ("This PC", Location::ThisPc),
            ("C:", folder("C:\\")),
            ("Users", folder("C:\\Users")),
            ("me", folder("C:\\Users\\me")),
        ];
        assert_eq!(
            steps,
            expected.map(|(name, target)| (name.to_owned(), target))
        );
        assert_eq!(folder("\\\\nas\\media\\x").trail()[1].0, "\\\\nas\\media");
        assert_eq!(folder("C:\\Users").parent(), Some(folder("C:\\")));
        assert_eq!(folder("C:\\").parent(), Some(Location::ThisPc));
        assert_eq!(Location::ThisPc.parent(), None);
    }

    #[test]
    fn parses_typed_addresses() {
        assert_eq!(
            Location::parse(" \"C:/Users/me/\" "),
            Some(folder("C:\\Users\\me"))
        );
        assert_eq!(Location::parse("h:"), Some(folder("h:\\")));
        for name in ["this pc", "Dieser PC"] {
            assert_eq!(Location::parse(name), Some(Location::ThisPc), "{name}");
        }
        for name in ["recently changed", "Zuletzt geändert"] {
            assert_eq!(Location::parse(name), Some(Location::Recent), "{name}");
        }
        assert_eq!(
            Location::parse("\\\\nas\\media\\x"),
            Some(folder("\\\\nas\\media\\x"))
        );
        for bad in ["", "folder", "..\\x", "\\x"] {
            assert_eq!(Location::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn searches() {
        let mut search = Search {
            text: "a \"b".into(),
            from: Some("C:\\x y".into()),
            here: false,
            inside: false,
        };
        assert_eq!(search.query(), "a \"b");
        search.here = true;
        assert_eq!(search.query(), "a \"b\" in:\"C:\\x y\"");
        search.text = "\"a b\"".into();
        assert_eq!(search.query(), "\"a b\" in:\"C:\\x y\"");
        let location = Location::Search(search);
        assert_eq!(location.path(), None);
        assert_eq!(location.kept(), Some("C:\\x y"));
        assert_eq!(location.trail()[1].1, location);
        let recent = Location::parse(Location::Recent.kept().unwrap());
        assert_eq!(recent, Some(Location::Recent));
    }

    #[test]
    fn speaks_german_too() {
        let titles = || {
            let search = Location::Search(Search {
                text: "a".into(),
                from: None,
                here: false,
                inside: false,
            });
            let titles = [Location::ThisPc, Location::Recent, search].map(|l| l.title());
            for title in &titles[..2] {
                assert!(Location::parse(title).is_some(), "{title}");
            }
            titles
        };
        assert_eq!(titles(), ["This PC", "Recently changed", "Search: a"]);
        crate::language::GERMAN.set(true);
        let german = titles();
        crate::language::GERMAN.set(false);
        assert_eq!(german, ["Dieser PC", "Zuletzt geändert", "Suche: a"]);
    }

    #[test]
    fn back_and_forward() {
        let visit = |p: &str| Visit {
            location: folder(p),
            selected: Some(p.into()),
        };
        let mut history = History::default();
        assert_eq!(history.go_back(visit("C:\\a")), None);
        history.leave(visit("C:\\a"));
        history.leave(visit("C:\\b"));
        assert_eq!(history.go_back(visit("C:\\c")), Some(visit("C:\\b")));
        assert_eq!(history.go_forward(visit("C:\\b")), Some(visit("C:\\c")));
        assert_eq!(history.go_back(visit("C:\\c")), Some(visit("C:\\b")));
        history.leave(visit("C:\\b"));
        assert!(history.can_go_back() && !history.can_go_forward());
    }
}
