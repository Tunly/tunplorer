//! Sizes of the folders in the list. They come after the list itself.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Component, Path, Prefix};
use std::time::Duration;

use gpui_kit::{Context, Task};

use super::FolderTab;
use crate::files::SortBy;
use crate::search::SizeSource;
use crate::table::{self, Content};

/// When to ask again while the drive is still being read.
const AGAIN: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct FolderSizes {
    /// By name, for the open folder.
    pub known: HashMap<OsString, u64>,
    /// Dropping it discards an answer that is out of date.
    question: Option<Task<()>>,
}

/// The service only knows drives with a letter.
pub fn is_on_drive(path: &Path) -> bool {
    let first = path.components().next();
    matches!(first, Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
}

impl FolderTab {
    pub(super) fn ask_for_sizes(&mut self, cx: &mut Context<Self>) {
        self.sizes.question = None;
        let Some(folder) = self.location.path().filter(|path| is_on_drive(path)) else {
            return;
        };
        match &self.table.read(cx).delegate().content {
            Content::Folder(listing) if listing.has_folders() => {}
            _ => return,
        }
        let Some(folder) = folder.to_str().map(str::to_owned) else {
            return;
        };
        let source = cx.global::<SizeSource>().clone();
        self.sizes.question = Some(cx.spawn(async move |this, cx| {
            loop {
                let (source, folder) = (source.clone(), folder.clone());
                let answer = cx
                    .background_executor()
                    .spawn(async move { source.ask(&folder) });
                let Some(answer) = answer.await else { return };
                if !answer.reading {
                    let sizes = answer.folders.into_iter();
                    let sizes = sizes.map(|(name, size)| (name.into(), size)).collect();
                    let _ = this.update(cx, |this, cx| this.show_sizes(sizes, cx));
                    return;
                }
                cx.background_executor().timer(AGAIN).await;
            }
        }));
    }

    fn show_sizes(&mut self, sizes: HashMap<OsString, u64>, cx: &mut Context<Self>) {
        if sizes == self.sizes.known {
            return;
        }
        self.sizes.known = sizes;
        let selected = self.selected_names(cx);
        self.table.update(cx, |table, cx| {
            let sort = table.delegate().sort;
            let Content::Folder(listing) = &mut table.delegate_mut().content else {
                return;
            };
            listing.set_folder_sizes(&self.sizes.known, sort);
            // The rows have moved, and the selection has to move with them.
            if sort.by == SortBy::Size {
                table::select_names(table, &selected, cx);
            }
            cx.notify();
        });
    }
}
