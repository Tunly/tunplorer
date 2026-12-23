//! `tunplorer --bench FOLDER [crowded] [tiles]`: measures loading and scrolling
//! in a real window; `crowded` with two panes and 20 more tabs.

use std::time::{Duration, Instant};

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::*;

use crate::files::SortBy;
use crate::history::Location;
use crate::table::{self, Files};
use crate::window::ExplorerWindow;

const RUN: Duration = Duration::from_secs(5);

struct Run {
    started: Instant,
    last: Instant,
    frames: Vec<f64>,
    row: usize,
}

pub fn start(
    view: Entity<ExplorerWindow>,
    folder: Location,
    crowded: bool,
    tiles: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let asked = Instant::now();
    view.update(cx, |view, cx| {
        view.go_to(folder, window, cx);
        if crowded {
            for _ in 0..20 {
                let other = Location::Folder("C:\\Windows".into());
                view.open_in_background(0, other, window, cx);
            }
            view.split(window, cx);
        }
        if tiles {
            let tabs: Vec<_> = view.visible_tabs().cloned().collect();
            for tab in tabs {
                tab.update(cx, |tab, cx| tab.show_tiles(true, window, cx));
            }
        }
    });
    wait(view, asked, window);
}

fn tables(view: &Entity<ExplorerWindow>, cx: &App) -> Vec<Entity<TableState<Files>>> {
    let tabs = view.read(cx).visible_tabs();
    tabs.map(|tab| tab.read(cx).table.clone()).collect()
}

fn wait(view: Entity<ExplorerWindow>, asked: Instant, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let rows = tables(&view, cx)
            .iter()
            .map(|table| table.read(cx).delegate().rows_count(cx))
            .min()
            .unwrap_or(0);
        if rows == 0 {
            wait(view, asked, window);
            return;
        }
        println!(
            "{rows} files shown after {:.0} ms",
            asked.elapsed().as_secs_f64() * 1e3
        );
        for by in [SortBy::Size, SortBy::Kind, SortBy::Name] {
            let table = view.read(cx).current_tab().read(cx).table.clone();
            let began = Instant::now();
            table.update(cx, |table, _| table.delegate_mut().sort_by(by));
            println!(
                "sorting by {by:?}: {:.0} ms",
                began.elapsed().as_secs_f64() * 1e3
            );
        }
        load_pictures(view, Instant::now(), rows, window);
    });
    window.refresh();
}

/// With tiles, waits for the pictures on the screen and the next ones.
fn load_pictures(view: Entity<ExplorerWindow>, asked: Instant, rows: usize, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        let table = &tables(&view, cx)[0];
        let files = table.read(cx).delegate();
        let thumbs = files.thumbs.read(cx);
        if files.tiles.is_some() {
            if !thumbs.is_idle() || asked.elapsed() < Duration::from_millis(100) {
                load_pictures(view, asked, rows, window);
                return;
            }
            println!(
                "{} pictures after {:.0} ms",
                thumbs.count(),
                asked.elapsed().as_secs_f64() * 1e3
            );
        }
        let now = Instant::now();
        scroll(
            view,
            Run {
                started: now,
                last: now,
                frames: Vec::new(),
                row: 0,
            },
            rows,
            window,
            cx,
        );
    });
    window.refresh();
}

fn scroll(
    view: Entity<ExplorerWindow>,
    mut run: Run,
    rows: usize,
    window: &mut Window,
    cx: &mut App,
) {
    // Coprime step: every frame shows different rows.
    run.row = (run.row + 37) % rows;
    for table in tables(&view, cx) {
        table.update(cx, |table, cx| table::scroll_to(table, run.row, cx));
    }
    window.on_next_frame(move |window, cx| {
        run.frames.push(run.last.elapsed().as_secs_f64() * 1e3);
        run.last = Instant::now();
        if run.started.elapsed() < RUN {
            return scroll(view, run, rows, window, cx);
        }
        let mut frames = run.frames;
        frames.sort_by(f64::total_cmp);
        let at = |part: f64| frames[((frames.len() - 1) as f64 * part) as usize];
        println!(
            "scrolling: {} frames, {:.0} per second, median {:.1} ms, 99% {:.1} ms, worst {:.1} ms",
            frames.len(),
            frames.len() as f64 / RUN.as_secs_f64(),
            at(0.5),
            at(0.99),
            at(1.0),
        );
        cx.quit();
    });
}
