//! A frame drawn with the mouse, which selects the files it touches.

use std::collections::HashSet;
use std::ops::Range;
use std::time::Duration;

use gpui_kit::component::table::{TableDelegate as _, TableState};
use gpui_kit::component::{ActiveTheme as _, Size as Sizing};
use gpui_kit::*;

use crate::grid;
use crate::table::Files;

type Table = TableState<Files>;

/// How often the list moves on while the mouse is above or below it.
const TICK: Duration = Duration::from_millis(16);
/// Farthest that it moves each time.
const FASTEST: f32 = 40.;

/// What GPUI drags. Names the table, as there may be two on the screen.
#[derive(Clone, Copy, PartialEq)]
pub struct Framing(pub EntityId);

/// Lines and columns of files that are touched.
type Touched = (Range<usize>, Range<usize>);

/// Lives as long as the mouse button is held.
pub struct Frame {
    table: Entity<Table>,
    /// Within the scrolled contents, so that it stays when they move.
    start: Point<Pixels>,
    mouse: Point<Pixels>,
    /// Where the files are on the screen.
    body: Bounds<Pixels>,
    offset: Point<Pixels>,
    keys: Modifiers,
    /// Selected before, and the number of rows then. Only with a key held.
    before: (HashSet<usize>, usize),
    touched: Option<Touched>,
    _follow: Task<()>,
}

/// Height of the list's header, and of each of its rows.
pub fn row_height() -> Pixels {
    Sizing::Small.table_row_height()
}

fn scroll_handle(table: &Table) -> ScrollHandle {
    let scroll = match &table.delegate().tiles {
        Some(tiles) => &tiles.scroll,
        None => &table.vertical_scroll_handle,
    };
    scroll.0.borrow().base_handle.clone()
}

/// Which of `count` equal steps lie between two places. Each leaves a gap at
/// both of its ends.
pub fn steps(between: Range<f32>, step: f32, gap: f32, count: usize) -> Range<usize> {
    let first = ((between.start + gap) / step).ceil() - 1.;
    let end = ((between.end - gap) / step).floor() + 1.;
    // Negative numbers become 0.
    let end = (end as usize).min(count);
    (first as usize).min(end)..end
}

impl Frame {
    /// `grabbed` is where the mouse is within the part with the files, and
    /// `pressed` where it was on the screen when the button was pressed.
    pub fn new(
        table: Entity<Table>,
        grabbed: Point<Pixels>,
        pressed: Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mouse = window.mouse_position();
        let keys = window.modifiers();
        let state = table.read(cx);
        let handle = scroll_handle(state);
        let before = if keys.control || keys.shift {
            state.selected_rows(cx).into_iter().collect()
        } else {
            HashSet::new()
        };
        let mut this = Self {
            start: pressed - (mouse - grabbed) - handle.offset(),
            mouse,
            body: Bounds::new(mouse - grabbed, handle.bounds().size),
            offset: handle.offset(),
            keys,
            before: (before, state.delegate().rows_count(cx)),
            touched: None,
            _follow: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(TICK).await;
                    if this.update(cx, |this, cx| this.follow(cx)).is_err() {
                        break;
                    }
                }
            }),
            table,
        };
        this.select(cx);
        this
    }

    pub fn move_to(&mut self, mouse: Point<Pixels>, body: Bounds<Pixels>, cx: &mut Context<Self>) {
        (self.mouse, self.body) = (mouse, body);
        self.select(cx);
        cx.notify();
    }

    /// Scrolls while the mouse is outside, and follows the mouse wheel.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let handle = scroll_handle(self.table.read(cx));
        let above = f32::from(self.body.top() - self.mouse.y).max(0.);
        let below = f32::from(self.mouse.y - self.body.bottom()).max(0.);
        let speed = |outside: f32| (outside / 4.).ceil().min(FASTEST);
        let mut offset = handle.offset();
        offset.y = (offset.y + px(speed(above) - speed(below)))
            .max(-handle.max_offset().y)
            .min(px(0.));
        if offset != handle.offset() {
            handle.set_offset(offset);
            self.table.update(cx, |_, cx| cx.notify());
        }
        if offset != self.offset {
            self.offset = offset;
            self.select(cx);
            cx.notify();
        }
    }

    /// Within the scrolled contents.
    fn area(&self) -> Bounds<Pixels> {
        let end = self.mouse - self.body.origin - self.offset;
        Bounds::from_corners(self.start.min(&end), self.start.max(&end))
    }

    fn select(&mut self, cx: &mut Context<Self>) {
        let area = self.area();
        let (before, rows_then) = &self.before;
        let table = self.table.read(cx);
        let rows = table.delegate().rows_count(cx);
        // Other files may be at these positions now.
        if !before.is_empty() && rows != *rows_then {
            return;
        }
        let (columns, touched) = match &table.delegate().tiles {
            Some(tiles) => tiles.touched(area, self.body.size.width, rows),
            None => {
                let between = area.top().into()..area.bottom().into();
                (1, (steps(between, row_height().into(), 0., rows), 0..1))
            }
        };
        if self.touched.as_ref() == Some(&touched) {
            return;
        }
        let (lines, across) = touched.clone();
        self.touched = Some(touched);
        let files =
            lines.flat_map(|line| across.clone().map(move |column| line * columns + column));
        let mut files: Vec<usize> = files.filter(|&row| row < rows).collect();
        // The one at the mouse is where arrow keys continue.
        if self.mouse.y - self.body.top() - self.offset.y < self.start.y {
            files.reverse();
        }
        let mut chosen: Vec<usize> = Vec::new();
        if !before.is_empty() {
            let inside: HashSet<usize> = files.iter().copied().collect();
            chosen.extend(before.difference(&inside));
            chosen.sort_unstable();
            if self.keys.control {
                files.retain(|row| !before.contains(row));
            }
        }
        let anchor = files.first().copied();
        chosen.extend(files);
        self.table.update(cx, |table, cx| {
            if chosen.is_empty() {
                table.clear_selection(cx);
            } else {
                table.set_selected_rows(chosen, cx);
            }
            if let Some(anchor) = anchor {
                grid::set_anchor(table, anchor);
            }
        });
    }

    /// To be placed over the files.
    pub fn draw(&self, cx: &App) -> impl IntoElement + use<> {
        let area = self.area() + self.offset;
        let color = cx.theme().primary;
        let frame = div()
            .absolute()
            .left(area.left())
            .top(area.top())
            .w(area.size.width)
            .h(area.size.height)
            .border_1()
            .border_color(color.opacity(0.7))
            .bg(color.opacity(0.15));
        div().size_full().overflow_hidden().child(frame)
    }
}

/// Nothing follows the mouse.
impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[cfg(test)]
mod tests {
    use super::steps;

    #[core::prelude::v1::test]
    fn finds_what_is_touched() {
        let rows = |from: f32, to: f32| steps(from..to, 30., 0., 5);
        assert_eq!(rows(10., 20.), 0..1);
        assert_eq!(rows(29., 31.), 0..2);
        assert_eq!(rows(-50., 1000.), 0..5);
        assert!(rows(160., 200.).is_empty(), "below the last one");
        assert!(rows(-20., -10.).is_empty());
        // Between two tiles.
        let tiles = |from: f32, to: f32| steps(from..to, 100., 4., 3);
        assert!(tiles(97., 103.).is_empty());
        assert_eq!(tiles(97., 104.), 1..2);
        assert_eq!(tiles(96., 103.), 0..1);
    }
}
