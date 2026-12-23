//! The list of drives, shared by the sidebar and all tabs.

use std::time::Duration;

use gpui_kit::*;

use crate::files::{self, Drive};

/// How often to look for drives plugged in or out.
const WATCH: Duration = Duration::from_secs(1);
/// How often, in checks, the free space is read again.
const DETAILS_EVERY: u32 = 10;

/// Notifies its observers when anything changes.
pub struct Drives {
    pub list: Vec<Drive>,
    _watch: Task<()>,
}

impl Drives {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            list: files::drives(files::drive_mask()),
            _watch: Self::watch(cx),
        }
    }

    fn watch(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let mut mask = files::drive_mask();
            for check in 0u32.. {
                let now = files::drive_mask();
                if now != mask || check.is_multiple_of(DETAILS_EVERY) {
                    let changed = now != mask;
                    mask = now;
                    let updated = this.update(cx, |this, cx| this.update(mask, changed, cx));
                    if updated.is_err() {
                        return;
                    }
                }
                cx.background_executor().timer(WATCH).await;
            }
        })
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.update(files::drive_mask(), true, cx);
    }

    fn update(&mut self, mask: u32, changed: bool, cx: &mut Context<Self>) {
        if changed {
            let mut list = files::drives(mask);
            for drive in &mut list {
                let known = self.list.iter().find(|d| d.letter == drive.letter);
                drive.details = known.and_then(|d| d.details.clone());
            }
            self.list = list;
            cx.notify();
        }
        for letter in self.list.iter().map(|d| d.letter).collect::<Vec<_>>() {
            // One task each, so a sleeping disk does not hold up the others.
            let details = cx
                .background_executor()
                .spawn(async move { files::drive_details(letter) });
            cx.spawn(async move |this, cx| {
                let details = details.await;
                let _ = this.update(cx, |this, cx| {
                    let drive = this.list.iter_mut().find(|d| d.letter == letter);
                    if let Some(drive) = drive
                        && drive.details != details
                    {
                        drive.details = details;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}
