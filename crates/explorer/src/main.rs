#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
#[path = "../../language.rs"]
mod language;

mod bench;
mod blockers;
mod change;
mod clipboard;
mod content;
mod disk_map;
mod drag;
mod drag_out;
mod drives;
mod favorites;
mod file_icons;
mod files;
mod frame;
mod grid;
mod history;
mod icons;
mod pdf;
mod preview;
mod rename;
mod search;
mod shell;
mod shell_items;
mod store;
mod tab;
mod table;
mod thumbs;
mod views;
mod window;
mod windows_menu;

use std::borrow::Cow;

use gpui_kit::component::Theme;
use gpui_kit::*;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SetErrorMode,
};

use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, TerminateProcess};

use history::Location;
use store::Store;
use window::ExplorerWindow;

// Icons beyond the default set.
gpui_kit::assets::icon_assets!(
    MoreIcons,
    [
        ArrowUpDown,
        ChartPie,
        Clock,
        Cloud,
        FolderPlus,
        Funnel,
        GitCompare,
        LayoutGrid,
        LayoutList,
        Play
    ]
);

struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match MoreIcons.load(path)? {
            None => gpui_kit::assets::Assets.load(path),
            found => Ok(found),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut icons = gpui_kit::assets::Assets.list(path)?;
        icons.extend(MoreIcons.list(path)?);
        Ok(icons)
    }
}

fn main() {
    // Empty card readers must not bring up a system dialog.
    // SAFETY: plain setting for this process.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };

    let mut arguments = std::env::args().skip(1);
    let first = arguments.next();
    if first.as_deref() == Some(windows_menu::ARGUMENT) {
        // Without a report to Microsoft when an addition crashes.
        // SAFETY: as above.
        unsafe { SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX) };
        let failed = windows_menu::run(arguments).is_err();
        // Some additions never return when a process ends in the usual way.
        // SAFETY: everything is done, and nothing is left to be saved.
        unsafe { TerminateProcess(GetCurrentProcess(), failed.into()) };
        return;
    }
    // The setup looks for this name and asks people to close Tunplorer first.
    // SAFETY: plain call with a valid name; Windows closes the handle at the end.
    unsafe { CreateMutexW(std::ptr::null(), 0, windows_sys::w!("Global\\Tunplorer")) };

    let bench = first.as_deref() == Some("--bench");
    let folder = if bench { arguments.next() } else { first };
    let options: Vec<String> = if bench {
        arguments.collect()
    } else {
        Vec::new()
    };
    let has = |option: &str| options.iter().any(|o| o == option);
    let (crowded, tiles) = (has("crowded"), has("tiles"));
    let folder = folder.as_deref().and_then(Location::parse);

    gpui_kit::application().with_assets(Icons).run(move |cx| {
        gpui_kit::init(cx);
        window::bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1180.), px(720.)), cx);
        let mut options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(520.), px(320.))),
            ..Default::default()
        };
        if let Some(display) = test_display(cx) {
            options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
                Some(display),
                size(px(1180.), px(720.)),
                cx,
            )));
            options.display_id = Some(display);
            options.focus = false;
        }
        if bench {
            // Otherwise GPUI limits windows in the background to 30 frames.
            options.inactive_frame_interval = None;
        }
        // The benchmark neither uses nor changes what is remembered.
        let (start, store) = if bench {
            (Some(Location::ThisPc), Store::default())
        } else {
            (folder.clone(), Store::from_environment())
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
            let view = cx.new(|cx| ExplorerWindow::new(start, store, window, cx));
            if let (true, Some(folder)) = (bench, folder) {
                let view = view.clone();
                window.defer(cx, move |window, cx| {
                    bench::start(view, folder, crowded, tiles, window, cx)
                });
            }
            view
        })
        .detach_and_log_err(cx);
    });
    change::wait_until_finished();
}

/// For tests while someone uses the computer: with `EXPLORER_TEST_AT=X,Y` the
/// window opens on the screen at that point and leaves the focus alone.
fn test_display(cx: &App) -> Option<DisplayId> {
    let at = std::env::var("EXPLORER_TEST_AT").ok()?;
    let (x, y) = at.split_once(',')?;
    let at = point(px(x.parse().ok()?), px(y.parse().ok()?));
    let displays = cx.displays();
    let display = displays.iter().find(|d| d.bounds().contains(&at));
    // Better no window than one on the wrong screen.
    Some(display.expect("no screen at EXPLORER_TEST_AT").id())
}
