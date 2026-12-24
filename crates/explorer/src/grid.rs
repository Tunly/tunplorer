//! The files as tiles. Selection and rows belong to the table, of which this
//! is another view.

use std::ffi::OsString;
use std::ops::Range;
use std::path::Path;

use gpui_kit::component::input::SelectAll;
use gpui_kit::component::menu::ContextMenuExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::table::{TableDelegate as _, TableEvent, TableState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::frame::steps;
use crate::icons;
use crate::table::{Files, rename_input};
use crate::thumbs::{Thumb, Wanted};

actions!(explorer, [ClearSelection]);

/// Selects another file, or up to there.
#[derive(Clone, Copy, PartialEq, Action)]
#[action(namespace = explorer, no_json)]
struct Move {
    step: Step,
    extending: bool,
}

/// How large tiles are, by the width of the room for the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileSize(f32);

impl Default for TileSize {
    fn default() -> Self {
        Self(160.)
    }
}

impl TileSize {
    const ALL: [Self; 6] = [
        Self(96.),
        Self(128.),
        Self(160.),
        Self(224.),
        Self(320.),
        Self(448.),
    ];

    /// The one closest to a width.
    pub fn from_width(width: f32) -> Self {
        let distance = |size: &Self| (size.0 - width).abs();
        let closest = |a: &Self, b: &Self| distance(a).total_cmp(&distance(b));
        Self::ALL.into_iter().min_by(closest).unwrap_or_default()
    }

    pub fn picture_width(self) -> f32 {
        self.0
    }

    fn picture_height(self) -> f32 {
        self.0 * 0.75
    }

    fn icon(self) -> f32 {
        self.0 * 0.4
    }

    /// Least width of a tile, with the space around it.
    fn width(self) -> f32 {
        self.0 + 16.
    }

    /// Height of a tile, with two lines for the name and the space around it.
    fn height(self) -> f32 {
        self.picture_height() + 76.
    }

    /// The next one, if there is any.
    pub fn step(self, larger: bool) -> Option<Self> {
        if larger {
            Self::ALL.into_iter().find(|size| size.0 > self.0)
        } else {
            Self::ALL.into_iter().rev().find(|size| size.0 < self.0)
        }
    }

    /// Room for the picture in pixels.
    fn room(self, scale: f32) -> Size<i32> {
        let pixels = |length: f32| (length * scale).ceil() as i32;
        size(pixels(self.0), pixels(self.picture_height()))
    }
}

/// Beside the tiles, which also leaves room for the scroll bar.
const MARGIN: f32 = 10.;
/// Around each tile.
const GAP: f32 = 4.;

type Table = TableState<Files>;

/// These come before the keys of the table, which it has for itself.
pub fn bind_keys(cx: &mut App) {
    const GRID: Option<&str> = Some("Grid");
    let steps = [
        ("left", "shift-left", Step::Left),
        ("right", "shift-right", Step::Right),
        ("up", "shift-up", Step::Up),
        ("down", "shift-down", Step::Down),
        ("pageup", "shift-pageup", Step::PageUp),
        ("pagedown", "shift-pagedown", Step::PageDown),
        ("home", "shift-home", Step::First),
        ("end", "shift-end", Step::Last),
    ];
    let steps = steps.into_iter().flat_map(|(key, with_shift, step)| {
        [(key, false), (with_shift, true)]
            .map(|(keys, extending)| KeyBinding::new(keys, Move { step, extending }, GRID))
    });
    cx.bind_keys(steps);
    cx.bind_keys([KeyBinding::new("escape", ClearSelection, GRID)]);
}

/// What the table needs to know while it is shown as tiles.
pub struct Tiles {
    /// Tiles side by side.
    columns: usize,
    size: TileSize,
    pub scroll: UniformListScrollHandle,
    /// Where a range starts, together with the selected row at that time. The
    /// anchor is void once another row was selected in some other way.
    anchor: Option<(OsString, Option<OsString>)>,
}

fn columns(room: f32, size: TileSize) -> usize {
    // The room is unknown before the first layout.
    if room == f32::MAX {
        return 1;
    }
    (((room - 2. * MARGIN) / size.width()) as usize).max(1)
}

impl Tiles {
    pub fn new(room: f32, size: TileSize) -> Self {
        Self {
            columns: columns(room, size),
            size,
            scroll: UniformListScrollHandle::new(),
            anchor: None,
        }
    }

    pub fn scroll_to(&self, row: usize) {
        self.scroll
            .scroll_to_item(row / self.columns, ScrollStrategy::Nearest);
    }

    /// Tiles side by side, and the lines and columns that are touched.
    pub fn touched(
        &self,
        area: Bounds<Pixels>,
        width: Pixels,
        rows: usize,
    ) -> (usize, (Range<usize>, Range<usize>)) {
        let columns = self.columns;
        let tile = (f32::from(width) - 2. * MARGIN) / columns as f32;
        let across = f32::from(area.left()) - MARGIN..f32::from(area.right()) - MARGIN;
        let down = area.top().into()..area.bottom().into();
        let lines = steps(down, self.size.height(), GAP, rows.div_ceil(columns));
        (columns, (lines, steps(across, tile, GAP, columns)))
    }

    /// Lines of tiles that fit on the screen.
    fn page(&self) -> usize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((height / px(self.size.height())) as usize).max(1)
    }

    /// Adjusts to the width and the size of the tiles. The selected file stays
    /// in view if it was, and otherwise the first one that was. Whether
    /// anything changed.
    pub fn fit(&mut self, room: f32, size: TileSize, lead: Option<usize>) -> bool {
        let (old, new) = (self.columns, columns(room, size));
        if new == old && size == self.size {
            return false;
        }
        let (asked, top) = {
            let state = self.scroll.0.borrow();
            let asked = state.deferred_scroll_to_item.as_ref();
            let top = -state.base_handle.offset().y / px(self.size.height());
            (asked.map(|asked| asked.item_index), top.max(0.) as usize)
        };
        let in_view = match asked {
            Some(line) => line..line + 1,
            None => top..top + self.page() + 1,
        };
        (self.columns, self.size) = (new, size);
        match lead.filter(|lead| in_view.contains(&(lead / old))) {
            Some(lead) => self.scroll_to(lead),
            None => self
                .scroll
                .scroll_to_item_strict(in_view.start * old / new, ScrollStrategy::Top),
        }
        true
    }
}

fn tiles(table: &mut Table) -> Option<&mut Tiles> {
    table.delegate_mut().tiles.as_mut()
}

/// Selects everything from the anchor to a row, `more` in addition to what is
/// selected already.
fn extend(table: &mut Table, row: usize, more: bool, cx: &mut Context<Table>) {
    let lead = table.selected_row();
    let files = table.delegate();
    let lead_name = lead.and_then(|row| files.name(row));
    let anchor = files.tiles.as_ref().and_then(|tiles| tiles.anchor.as_ref());
    let anchor = anchor
        .filter(|(_, then)| *then == lead_name)
        .and_then(|(name, _)| files.row_of(name))
        .or(lead)
        .unwrap_or(0);
    let range = anchor.min(row)..anchor.max(row) + 1;
    // The last one is where arrow keys continue.
    let mut rows = vec![anchor];
    if more {
        let others = table.selected_rows(cx).into_iter();
        rows.extend(others.filter(|row| !range.contains(row)));
    }
    if anchor <= row {
        rows.extend(anchor + 1..=row);
    } else {
        rows.extend((row..anchor).rev());
    }
    table.set_selected_rows(rows, cx);
    set_anchor(table, anchor);
}

fn toggle(table: &mut Table, row: usize, cx: &mut Context<Table>) {
    let was_selected = table.is_row_selected(row, cx);
    let lead = table.selected_row();
    let mut rows = table.selected_rows(cx);
    rows.retain(|&other| other != row && Some(other) != lead);
    rows.extend(lead.filter(|&lead| lead != row));
    if !was_selected {
        rows.push(row);
    }
    if rows.is_empty() {
        table.clear_selection(cx);
    } else {
        table.set_selected_rows(rows, cx);
    }
    set_anchor(table, row);
}

pub fn set_anchor(table: &mut Table, row: usize) {
    let lead = table.selected_row();
    let files = table.delegate();
    let anchor = files.name(row);
    let anchor = anchor.map(|name| (name, lead.and_then(|lead| files.name(lead))));
    if let Some(tiles) = tiles(table) {
        tiles.anchor = anchor;
    }
}

fn click(table: &mut Table, event: &ClickEvent, row: usize, cx: &mut Context<Table>) {
    let keys = event.modifiers();
    if keys.shift {
        extend(table, row, keys.control, cx);
    } else if keys.control {
        toggle(table, row, cx);
    } else {
        table.set_selected_row(row, cx);
        set_anchor(table, row);
    }
    crate::table::scroll_to(table, row, cx);
    if event.click_count() == 2 {
        cx.emit(TableEvent::DoubleClickedRow(row));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
}

impl Step {
    fn from(self, row: usize, rows: usize, columns: usize, page: usize) -> usize {
        let last = rows - 1;
        let up = |lines: usize| row - columns * lines.min(row / columns);
        // The last line may be shorter.
        let down = |lines: usize| {
            let lines = lines.min(last / columns - row / columns);
            (row + columns * lines).min(last)
        };
        match self {
            Self::Left => row.saturating_sub(1),
            Self::Right => (row + 1).min(last),
            Self::Up => up(1),
            Self::Down => down(1),
            Self::PageUp => up(page),
            Self::PageDown => down(page),
            Self::First => 0,
            Self::Last => last,
        }
    }
}

fn step(table: &mut Table, step: Step, extending: bool, cx: &mut Context<Table>) {
    let rows = table.delegate().rows_count(cx);
    let lead = table.selected_row();
    let Some(tiles) = tiles(table).filter(|_| rows > 0) else {
        return;
    };
    let row = match lead {
        Some(lead) => step.from(lead.min(rows - 1), rows, tiles.columns, tiles.page()),
        None if matches!(step, Step::Last) => rows - 1,
        None => 0,
    };
    if extending {
        extend(table, row, false, cx);
    } else {
        table.set_selected_row(row, cx);
        set_anchor(table, row);
    }
    crate::table::scroll_to(table, row, cx);
}

fn select_all(table: &mut Table, cx: &mut Context<Table>) {
    let rows = table.delegate().rows_count(cx);
    let lead = table.selected_row();
    let others = (0..rows).filter(|&row| Some(row) != lead);
    table.set_selected_rows(others.chain(lead), cx);
}

fn tile(
    table: &mut Table,
    row: usize,
    (columns, size): (usize, TileSize),
    thumb: Shown,
    window: &mut Window,
    cx: &mut Context<Table>,
) -> impl IntoElement {
    let selected = table.is_row_selected(row, cx);
    // Otherwise it is not clear where the arrow keys continue.
    let marked = selected
        && table.selected_row() == Some(row)
        && table.selected_row_count(cx) > 1
        && table.focus_handle(cx).is_focused(window);
    let has_menu = table.right_clicked_row() == Some(row);
    let element = table.delegate_mut().render_tr(row, window, cx);
    let files = table.delegate();
    let name = files.label(row);
    let hidden = files.is_hidden(row);
    let (icon, color) = files.icon(row, cx);
    let difference = files.difference(row, cx);
    let renaming = files.renaming(row).cloned();
    let details: SharedString = files.details(row).into();
    let has_picture = matches!(thumb.picture, Some(Thumb::Picture(_)));
    let is_video = has_picture && is_video(&name);
    let own_icon = icons::has_own(Path::new(&*name));
    let icon = match files.type_icon(row, size.icon(), window, cx) {
        Some(icon) => icon.into_any_element(),
        None => icon
            .size(px(size.icon()))
            .text_color(color)
            .into_any_element(),
    };
    let picture = render_picture(thumb, own_icon.then(|| size.icon()), icon, cx);

    let label = match renaming {
        Some(input) => rename_input(&input).flex_none().w_full().into_any_element(),
        None => div()
            .w_full()
            .text_center()
            .line_clamp(2)
            .text_ellipsis()
            .child(name.clone())
            .into_any_element(),
    };
    let look = cx.theme().tokens;
    let element = element
        .role(Role::ListBoxOption)
        .aria_label(name)
        .aria_selected(selected)
        .size_full()
        .p_2()
        .flex()
        .flex_col()
        .gap_1()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(if marked {
            cx.theme().ring
        } else {
            cx.theme().transparent
        })
        .when(selected, |tile| tile.bg(look.table_active))
        .when(!selected, |tile| {
            tile.hover(|tile| tile.bg(look.table_hover))
        })
        .child(
            h_flex()
                .relative()
                .flex_shrink_0()
                .w_full()
                .h(px(size.picture_height()))
                .justify_center()
                .when(hidden, |picture| picture.opacity(0.55))
                .child(picture)
                .when(is_video, |picture| {
                    picture.child(
                        h_flex().absolute().inset_0().justify_center().child(
                            div()
                                .rounded_full()
                                .p_2()
                                .bg(black().opacity(0.55))
                                .text_color(white())
                                .child(Icon::new(gpui_kit::assets::IconName::Play).small()),
                        ),
                    )
                })
                .when_some(difference, |picture, (mark, color)| {
                    picture.child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .font_weight(FontWeight::BOLD)
                            .text_color(color)
                            .child(mark),
                    )
                }),
        )
        .child(label)
        // It would cover the menu.
        .when(!has_menu, |tile| {
            tile.tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
        })
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |table, _, _, cx| {
                table.set_right_clicked_row(Some(row), cx);
                cx.emit(TableEvent::RightClickedRow(Some(row)));
            }),
        )
        .on_click(cx.listener(move |table, event, _, cx| {
            cx.stop_propagation();
            click(table, event, row, cx);
        }));
    div()
        .flex_none()
        // Long names must not make it wider.
        .min_w_0()
        .w(relative(1. / columns as f32))
        .h_full()
        .p(px(GAP))
        .child(element)
}

/// The picture of a file, or its icon. Pictures that are icons have a fixed
/// size.
fn render_picture(thumb: Shown, own_icon: Option<f32>, icon: AnyElement, cx: &App) -> AnyElement {
    match thumb.picture {
        Some(Thumb::Picture(picture)) => match own_icon {
            Some(side) => img(picture).size(px(side)).into_any_element(),
            None => img(picture)
                .size_full()
                .object_fit(if thumb.for_other_size {
                    ObjectFit::Contain
                } else {
                    ObjectFit::ScaleDown
                })
                .into_any_element(),
        },
        Some(Thumb::Cloud) => div()
            .relative()
            .child(icon)
            .child(
                div()
                    .absolute()
                    .right(px(-14.))
                    .bottom_0()
                    .p_1()
                    .rounded_full()
                    .bg(cx.theme().secondary)
                    .text_color(cx.theme().secondary_foreground)
                    .child(Icon::new(gpui_kit::assets::IconName::Cloud).small()),
            )
            .into_any_element(),
        Some(Thumb::Nothing) | None => icon,
    }
}

fn is_video(name: &str) -> bool {
    const ENDINGS: [&str; 12] = [
        "3gp", "avi", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg", "mpg", "webm", "wmv",
    ];
    let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
    ENDINGS
        .iter()
        .any(|video| ending.eq_ignore_ascii_case(video))
}

#[derive(Clone, Default)]
struct Shown {
    picture: Option<Thumb>,
    /// Fills the gap after zooming, until the right one is loaded.
    for_other_size: bool,
}

/// Pictures for some rows, as far as they are loaded. Asks for the others and
/// after that for as many rows again, which are likely to be seen next.
fn pictures(
    table: &Table,
    rows: Range<usize>,
    size: TileSize,
    window: &Window,
    cx: &mut Context<Table>,
) -> Vec<Shown> {
    let files = table.delegate();
    let scale = window.scale_factor();
    let room = size.room(scale);
    let ahead = rows.end..rows.end + rows.len();
    let picture = |row| {
        let mut wanted = files.picture(row, room)?;
        if icons::has_own(&wanted.path) {
            let side = (size.icon() * scale).ceil() as i32;
            wanted.room = gpui_kit::size(side, side);
        }
        Some(wanted)
    };
    let wanted: Vec<_> = rows.map(picture).collect();
    let ahead = ahead.filter_map(picture);
    let view = cx.entity_id();
    files.thumbs.update(cx, |thumbs, cx| {
        let known = wanted
            .iter()
            .map(|wanted| {
                let Some(wanted) = wanted else {
                    return Shown::default();
                };
                let picture = thumbs.get(wanted);
                if picture.is_some() || icons::has_own(&wanted.path) {
                    return Shown {
                        picture,
                        for_other_size: false,
                    };
                }
                // The largest one there is.
                let picture = TileSize::ALL.iter().rev().find_map(|other| {
                    thumbs.get(&Wanted {
                        room: other.room(scale),
                        ..wanted.clone()
                    })
                });
                Shown {
                    picture,
                    for_other_size: true,
                }
            })
            .collect();
        thumbs.load(view, wanted.into_iter().flatten().chain(ahead), cx);
        known
    })
}

/// Lines of tiles.
fn lines(
    table: &mut Table,
    range: Range<usize>,
    window: &mut Window,
    cx: &mut Context<Table>,
) -> Vec<AnyElement> {
    let rows = table.delegate().rows_count(cx);
    let (columns, size) = tiles(table).map_or((1, TileSize::default()), |tiles| {
        (tiles.columns, tiles.size)
    });
    let first = range.start * columns;
    let shown = first..(range.end * columns).min(rows);
    let mut thumbs = pictures(table, shown, size, window, cx);
    let line = |line: usize| {
        let tiles = (line * columns..((line + 1) * columns).min(rows))
            .map(|row| {
                let thumb = std::mem::take(&mut thumbs[row - first]);
                tile(table, row, (columns, size), thumb, window, cx).into_any_element()
            })
            .collect::<Vec<_>>();
        div()
            .flex()
            .w_full()
            .h(px(size.height()))
            .px(px(MARGIN))
            .children(tiles)
            .into_any_element()
    };
    range.map(line).collect()
}

pub struct Grid {
    table: Entity<Table>,
    _changes: [Subscription; 3],
}

impl Grid {
    pub fn new(table: &Entity<Table>, cx: &mut Context<Self>) -> Self {
        let thumbs = table.read(cx).delegate().thumbs.clone();
        Self {
            table: table.clone(),
            _changes: [
                cx.observe(table, |_, _, cx| cx.notify()),
                cx.observe(&thumbs, |_, _, cx| cx.notify()),
                cx.on_release(move |this, cx| {
                    let view = this.table.entity_id();
                    thumbs.update(cx, |thumbs, _| thumbs.forget(view));
                }),
            ],
        }
    }
}

impl Render for Grid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (table, menu_table) = (self.table.clone(), self.table.clone());
        let focus = table.focus_handle(cx);
        let rows = table.read(cx).delegate().rows_count(cx);
        let tiles = table.read(cx).delegate().tiles.as_ref();
        let (columns, scroll) = tiles.map_or_else(
            || (1, UniformListScrollHandle::new()),
            |tiles| (tiles.columns, tiles.scroll.clone()),
        );
        let content = if rows == 0 {
            table
                .update(cx, |table, cx| {
                    let files = table.delegate_mut();
                    files.render_empty(window, cx).into_any_element()
                })
                .into_any_element()
        } else {
            let table = table.clone();
            uniform_list("tiles", rows.div_ceil(columns), move |range, window, cx| {
                table.update(cx, |table, cx| lines(table, range, window, cx))
            })
            .size_full()
            .track_scroll(&scroll)
            .into_any_element()
        };
        v_flex()
            .id("grid")
            // The other keys of the list work here as well.
            .key_context("DataTable Grid")
            .track_focus(&focus)
            .role(Role::ListBox)
            .aria_label(tr!("Files", "Dateien"))
            .relative()
            .size_full()
            .on_action(cx.listener(|this, to: &Move, _, cx| {
                this.table
                    .update(cx, |table, cx| step(table, to.step, to.extending, cx));
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.table.update(cx, select_all);
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, _, cx| {
                this.table.update(cx, |table, cx| table.clear_selection(cx));
            }))
            // Tiles set it again on their own.
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                if event.button == MouseButton::Right {
                    let table = &this.table;
                    table.update(cx, |table, cx| table.set_right_clicked_row(None, cx));
                }
            }))
            .child(content)
            .vertical_scrollbar(&scroll)
            .context_menu(move |menu, window, cx| {
                let Some(row) = menu_table.read(cx).right_clicked_row() else {
                    return menu;
                };
                menu_table.update(cx, |table, cx| {
                    let files = table.delegate_mut();
                    files.context_menu(row, menu, window, cx)
                })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Step, TileSize, columns};

    #[core::prelude::v1::test]
    fn sizes_of_tiles() {
        let usual = TileSize::default();
        assert!(TileSize::ALL.contains(&usual));
        assert_eq!(
            usual.step(true).and_then(|size| size.step(false)),
            Some(usual)
        );
        assert_eq!(TileSize::ALL[0].step(false), None);
        assert_eq!(TileSize::from_width(1e9).step(true), None);
        assert_eq!(TileSize::from_width(-5.), TileSize::ALL[0]);
        assert_eq!(TileSize::from_width(170.), usual);
    }

    #[core::prelude::v1::test]
    fn steps_between_tiles() {
        assert_eq!(
            [0., 200., 372., 2000.].map(|room| columns(room, TileSize::default())),
            [1, 1, 2, 11]
        );
        // 0 1 2 3
        // 4 5 6 7
        // 8 9
        let to = |step: Step, row| step.from(row, 10, 4, 2);
        assert_eq!([0, 5].map(|row| to(Step::Left, row)), [0, 4]);
        assert_eq!([3, 9].map(|row| to(Step::Right, row)), [4, 9]);
        assert_eq!([2, 6].map(|row| to(Step::Up, row)), [2, 2]);
        assert_eq!([1, 5, 7, 8].map(|row| to(Step::Down, row)), [5, 9, 9, 8]);
        assert_eq!([9, 7].map(|row| to(Step::PageUp, row)), [1, 3]);
        assert_eq!([0, 3, 6].map(|row| to(Step::PageDown, row)), [8, 9, 9]);
    }
}
