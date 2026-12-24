//! Dragging files to folders, within the window and from other programs.

use std::cell::OnceCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gpui_kit::component::{ActiveTheme as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::change::{Change, same_path};
use crate::drag_out;

/// A drag starts after two pixels, which also happens when clicking. Files
/// dropped this close to where they were are left alone.
const CLOSE: f64 = 12.;

/// Called with what is to be done with the dropped files.
pub type OnDrop = Rc<dyn Fn(Change, &mut Window, &mut App)>;

/// Files dragged from a list. They are only looked up once a drag begins, as
/// every row on screen has one of these.
#[derive(Clone, Default)]
pub struct Dragged(Rc<OnceCell<(Vec<PathBuf>, Point<Pixels>)>>);

impl Dragged {
    /// The label that follows the mouse. `grabbed` is where the mouse is within
    /// the dragged element.
    pub fn start(
        &self,
        paths: Vec<PathBuf>,
        grabbed: Point<Pixels>,
        window: &Window,
        cx: &mut App,
    ) -> Entity<Label> {
        let text = match &paths[..] {
            [path] => {
                let name = path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            paths => trf!("{} items", "{} Elemente", paths.len()),
        };
        let _ = self.0.set((paths, window.mouse_position()));
        let text = text.into();
        cx.new(|_| Label { text, grabbed })
    }

    pub fn paths(&self) -> &[PathBuf] {
        self.0.get().map_or(&[], |(paths, _)| paths)
    }

    fn has_moved(&self, window: &Window) -> bool {
        let start = self.0.get().map(|(_, start)| *start);
        start.is_some_and(|start| (window.mouse_position() - start).magnitude() > CLOSE)
    }
}

pub struct Label {
    text: SharedString,
    grabbed: Point<Pixels>,
}

impl Render for Label {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let keys = window.modifiers();
        let how = if keys.control {
            Some(tr!("Copy", "Kopieren"))
        } else {
            keys.shift.then_some(tr!("Move", "Verschieben"))
        };
        let label = h_flex()
            .gap_2()
            .max_w(px(320.))
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .text_sm()
            .when_some(how, |label, how| {
                let color = cx.theme().muted_foreground;
                label.child(div().flex_shrink_0().text_color(color).child(how))
            })
            .child(div().truncate().child(self.text.clone()));
        // GPUI puts it where the element was relative to the mouse. It should
        // be right beside the mouse and leave the target visible.
        div()
            .pl(self.grabbed.x + px(14.))
            .pt(self.grabbed.y + px(10.))
            .child(label)
    }
}

/// The drive or network share.
fn volume(path: &Path) -> Option<String> {
    let first = path.components().next()?;
    Some(first.as_os_str().to_string_lossy().to_lowercase())
}

/// What dropping files on a folder does, as in Windows: move them within a
/// drive and copy them to another, unless a key says otherwise. `None` if
/// there is nothing to do.
fn dropped(paths: &[PathBuf], folder: &Path, keys: Modifiers) -> Option<Change> {
    let first = paths.first()?;
    let copy = keys.control || (!keys.shift && volume(first) != volume(folder));
    let is_here = |path: &PathBuf| path.parent().is_some_and(|p| same_path(p, folder));
    let contains = |path: &PathBuf| folder.ancestors().any(|f| same_path(f, path));
    if paths.iter().any(contains) || (!copy && paths.iter().any(is_here)) {
        return None;
    }
    let (items, folder) = (paths.to_vec(), folder.to_owned());
    Some(if copy {
        Change::Copy { items, folder }
    } else {
        Change::Move { items, folder }
    })
}

/// Files that Windows drags: from other programs, or our own ones that left
/// the window and came back.
fn dropped_by_windows(files: &ExternalPaths, folder: &Path) -> Option<Change> {
    if drag_out::is_own() {
        dropped(files.paths(), folder, drag_out::keys())
    } else {
        dropped_from_outside(files.paths(), folder)
    }
}

/// Files from other programs are always copied, as GPUI tells them so.
fn dropped_from_outside(paths: &[PathBuf], folder: &Path) -> Option<Change> {
    let is_here = |path: &PathBuf| path.parent().is_some_and(|p| same_path(p, folder));
    if paths.iter().any(is_here) {
        return None;
    }
    dropped(paths, folder, Modifiers::control())
}

/// Background of a row or tab that files can be dropped on.
pub fn target_color(cx: &App) -> Hsla {
    cx.theme().primary.opacity(0.25)
}

/// Lets files be dropped on an element that stands for a folder. `mark` is how
/// it looks meanwhile.
pub fn drop_target<E: InteractiveElement>(
    element: E,
    folder: PathBuf,
    mark: impl Fn(StyleRefinement) -> StyleRefinement + Clone + 'static,
    on_drop: OnDrop,
) -> E {
    let folder: Rc<Path> = folder.into();
    let when = move |possible: bool, style| if possible { mark(style) } else { style };
    element
        .drag_over::<Dragged>({
            let (folder, when) = (folder.clone(), when.clone());
            move |style, dragged, window, _| {
                let change = dropped(dragged.paths(), &folder, window.modifiers());
                when(change.is_some(), style)
            }
        })
        .drag_over::<ExternalPaths>({
            let folder = folder.clone();
            move |style, files, _, _| when(dropped_by_windows(files, &folder).is_some(), style)
        })
        .on_drop::<Dragged>({
            let (folder, on_drop) = (folder.clone(), on_drop.clone());
            move |dragged, window, cx| {
                if dragged.has_moved(window)
                    && let Some(change) = dropped(dragged.paths(), &folder, window.modifiers())
                {
                    on_drop(change, window, cx);
                }
            }
        })
        .on_drop::<ExternalPaths>(move |files, window, cx| {
            if let Some(change) = dropped_by_windows(files, &folder) {
                on_drop(change, window, cx);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::{Change, dropped, dropped_from_outside};
    use gpui_kit::Modifiers;
    use std::path::{Path, PathBuf};

    #[core::prelude::v1::test]
    fn moves_or_copies_like_windows() {
        let how = |path: &str, folder: &str, keys: Modifiers| match dropped(
            &[PathBuf::from(path)],
            Path::new(folder),
            keys,
        ) {
            None => "nothing",
            Some(Change::Copy { .. }) => "copy",
            Some(Change::Move { .. }) => "move",
            Some(other) => panic!("{other:?}"),
        };
        let (none, ctrl, shift) = (Modifiers::none(), Modifiers::control(), Modifiers::shift());
        assert_eq!(how(r"C:\a\x.txt", r"c:\b", none), "move");
        assert_eq!(how(r"C:\a\x.txt", r"D:\b", none), "copy");
        assert_eq!(how(r"C:\a\x.txt", r"C:\b", ctrl), "copy");
        assert_eq!(how(r"C:\a\x.txt", r"D:\b", shift), "move");
        assert_eq!(how(r"\\pc\one\x", r"\\pc\one\b", none), "move");
        assert_eq!(how(r"\\pc\one\x", r"\\pc\two\b", none), "copy");
        assert_eq!(how(r"C:\a\x.txt", r"C:\A", none), "nothing");
        assert_eq!(how(r"C:\a\x.txt", r"C:\a", ctrl), "copy");
        for keys in [none, ctrl, shift] {
            assert_eq!(how(r"C:\a", r"C:\a", keys), "nothing", "into itself");
            assert_eq!(how(r"C:\a", r"C:\A\b\c", keys), "nothing", "into itself");
        }
        let outside = |folder: &str| dropped_from_outside(&[r"C:\a\x".into()], Path::new(folder));
        assert!(matches!(outside(r"C:\b"), Some(Change::Copy { .. })));
        assert!(outside(r"C:\a").is_none());
    }
}
