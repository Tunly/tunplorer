//! What takes the most room in a folder, drawn as a map: the larger the area,
//! the more room on the drive. Beside it are the largest files.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, ElementExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use index_service::protocol::{Map, MapItem};
use windows_sys::Win32::Globalization::LOCALE_SDECIMAL;

use crate::file_icons;
use crate::files;
use crate::search::MapSource;
use crate::table::LOADING_DELAY;
use crate::window::{CopyFiles, CopyPath, CutFiles, Open, Recycle, ShowBlockers};
use crate::window::{ShowInFolder, ShowWindowsMenu};

actions!(explorer, [LargerFile, SmallerFile]);

/// When to ask again while the drive is still being read.
const AGAIN: Duration = Duration::from_secs(2);
/// How many of the largest files are listed.
const LISTED: usize = 100;
/// Width of that list, and the least width of the view to have it.
const LIST: f32 = 280.;
const LEAST_FOR_LIST: f32 = 700.;
const ROW: f32 = 42.;
/// Height of the line with the name of a folder.
const TITLE: f32 = 18.;
const FONT: f32 = 11.;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", LargerFile, Some("Map")),
        KeyBinding::new("down", SmallerFile, Some("Map")),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Video,
    Picture,
    Music,
    Archive,
    Program,
    Document,
    Other,
}

impl Kind {
    const ALL: [Self; 7] = [
        Self::Video,
        Self::Picture,
        Self::Music,
        Self::Archive,
        Self::Program,
        Self::Document,
        Self::Other,
    ];

    fn of(name: &str) -> Self {
        let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
        match ending.to_ascii_lowercase().as_str() {
            "3gp" | "avi" | "flv" | "m2ts" | "m4v" | "mkv" | "mov" | "mp4" | "mpeg" | "mpg"
            | "webm" | "wmv" => Self::Video,
            "arw" | "avif" | "bmp" | "cr2" | "cr3" | "dds" | "dng" | "exr" | "gif" | "heic"
            | "ico" | "jpeg" | "jpg" | "nef" | "png" | "psd" | "raw" | "svg" | "tga" | "tif"
            | "tiff" | "webp" => Self::Picture,
            "aac" | "aif" | "aiff" | "flac" | "m4a" | "mid" | "mp3" | "ogg" | "opus" | "wav"
            | "wma" => Self::Music,
            "7z" | "bz2" | "cab" | "gz" | "img" | "iso" | "jar" | "rar" | "tar" | "tgz" | "vdi"
            | "vhd" | "vhdx" | "vmdk" | "wim" | "xz" | "zip" | "zst" => Self::Archive,
            "appx" | "bat" | "cmd" | "dll" | "exe" | "lib" | "msi" | "msix" | "msu" | "node"
            | "obj" | "ocx" | "pdb" | "ps1" | "pyd" | "rlib" | "so" | "sys" => Self::Program,
            "c" | "cpp" | "cs" | "css" | "csv" | "doc" | "docx" | "epub" | "h" | "hpp" | "htm"
            | "html" | "java" | "js" | "json" | "log" | "lua" | "md" | "odt" | "pdf" | "ppt"
            | "pptx" | "py" | "rs" | "rtf" | "toml" | "ts" | "tsx" | "txt" | "xls" | "xlsx"
            | "xml" | "yaml" | "yml" => Self::Document,
            _ => Self::Other,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Video => tr!("Videos", "Videos"),
            Self::Picture => tr!("Pictures", "Bilder"),
            Self::Music => tr!("Music", "Musik"),
            Self::Archive => tr!("Archives, disk images", "Archive, Abbilder"),
            Self::Program => tr!("Programs", "Programme"),
            Self::Document => tr!("Documents, code", "Dokumente, Code"),
            Self::Other => tr!("Other files", "Andere Dateien"),
        }
    }

    /// Neighbours stay apart for color-blind people as well.
    fn color(self, dark: bool) -> Hsla {
        let (light, in_dark) = match self {
            Self::Video => (0x257de0, 0x338ced),
            Self::Picture => (0xf47230, 0xe76624),
            Self::Music => (0x00b894, 0x00a888),
            Self::Archive => (0xf2a600, 0xd28e05),
            Self::Program => (0xee7fac, 0xe24d8b),
            Self::Document => (0x008a17, 0x0aac23),
            Self::Other => (0x7d828a, 0x6b7078),
        };
        rgb(if dark { in_dark } else { light }).into()
    }

    fn text_color(self) -> Hsla {
        match self {
            Self::Archive => black(),
            _ => white(),
        }
    }
}

/// `f64`, as tiny parts of large drives have to add up.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Area {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Area {
    fn contains(&self, x: f64, y: f64) -> bool {
        (self.x..self.x + self.width).contains(&x) && (self.y..self.y + self.height).contains(&y)
    }

    fn inside(&self, top: f64, edge: f64) -> Self {
        Self {
            x: self.x + edge,
            y: self.y + top,
            width: (self.width - 2. * edge).max(0.),
            height: (self.height - top - edge).max(0.),
        }
    }
}

/// Divides an area in proportion to the sizes, with parts close to squares.
/// Works best with the largest first.
fn divide(sizes: &[u64], area: Area) -> Vec<Area> {
    let whole: f64 = sizes.iter().map(|&size| size as f64).sum();
    let mut parts = Vec::with_capacity(sizes.len());
    if whole <= 0. {
        return parts;
    }
    let scale = area.width * area.height / whole;
    let sizes: Vec<f64> = sizes.iter().map(|&size| size as f64 * scale).collect();
    let mut left = area;
    let mut start = 0;
    while start < sizes.len() {
        let side = left.width.min(left.height);
        // The longest side of the worst part, compared with its other side.
        let worst = |sum: f64, largest: f64, smallest: f64| {
            let depth = sum / side;
            (largest / depth / depth).max(depth * depth / smallest)
        };
        let (mut sum, mut smallest, mut end) = (sizes[start], sizes[start], start + 1);
        let mut largest = sum;
        while let Some(&next) = sizes.get(end) {
            let (more, small, large) = (sum + next, smallest.min(next), largest.max(next));
            if worst(more, large, small) > worst(sum, largest, smallest) {
                break;
            }
            (sum, smallest, largest, end) = (more, small, large, end + 1);
        }
        let depth = if side > 0. { sum / side } else { 0. };
        let mut at = 0.;
        for size in &sizes[start..end] {
            let length = if depth > 0. { size / depth } else { 0. };
            parts.push(if left.width >= left.height {
                Area {
                    x: left.x,
                    y: left.y + at,
                    width: depth,
                    height: length,
                }
            } else {
                Area {
                    x: left.x + at,
                    y: left.y,
                    width: length,
                    height: depth,
                }
            });
            at += length;
        }
        if left.width >= left.height {
            left.x += depth;
            left.width = (left.width - depth).max(0.);
        } else {
            left.y += depth;
            left.height = (left.height - depth).max(0.);
        }
        start = end;
    }
    parts
}

/// A part of the drawing. Those of folders come before what lies in them.
#[derive(Debug)]
struct Tile {
    /// For the rest this is the folder. `None` is the mapped folder itself.
    item: Option<usize>,
    /// All that is too small or locked.
    is_rest: bool,
    has_title: bool,
    area: Area,
}

fn lay_out(map: &Map, area: Area) -> Vec<Tile> {
    // Last for the mapped folder itself.
    let mut inside: Vec<Vec<usize>> = vec![Vec::new(); map.items.len() + 1];
    for (index, item) in map.items.iter().enumerate() {
        let folder = item
            .parent
            .map_or(map.items.len(), |parent| parent as usize);
        inside[folder].push(index);
    }
    let mut tiles = Vec::new();
    let mut folders = vec![(None, area)];
    while let Some((folder, area)) = folders.pop() {
        let children = &inside[folder.unwrap_or(map.items.len())];
        let mut sizes: Vec<u64> = children.iter().map(|&c| map.items[c].size).collect();
        let whole = folder.map_or(map.size, |folder| map.items[folder].size);
        // A file with several names is counted once for the folder.
        sizes.push(whole.saturating_sub(sizes.iter().sum()));
        for (index, area) in divide(&sizes, area).into_iter().enumerate() {
            // Nobody would see it.
            if area.width < 0.5 || area.height < 0.5 {
                continue;
            }
            let Some(&child) = children.get(index) else {
                tiles.push(Tile {
                    item: folder,
                    is_rest: true,
                    has_title: false,
                    area,
                });
                continue;
            };
            let is_dir = map.items[child].is_dir;
            let has_title = is_dir && area.width >= 60. && area.height >= 44.;
            tiles.push(Tile {
                item: Some(child),
                is_rest: false,
                has_title,
                area,
            });
            // Edges around all the small ones would leave little of them.
            if has_title {
                folders.push((Some(child), area.inside(TITLE.into(), 2.)));
            } else if is_dir {
                folders.push((Some(child), area));
            }
        }
    }
    tiles
}

enum State {
    Loading(Instant),
    /// The drive is still being read.
    Reading,
    Failed(SharedString),
    Ready,
}

pub enum MapEvent {
    /// Go to this folder.
    Enter(PathBuf),
    OpenTab(PathBuf),
    /// Something else is selected or shown.
    Changed,
}

pub struct DiskMap {
    folder: PathBuf,
    state: State,
    map: Map,
    /// The largest files, as places in the map.
    largest: Vec<usize>,
    selected: Option<usize>,
    hovered: Option<(Option<usize>, bool)>,
    mouse: Point<Pixels>,
    has_menu: bool,
    /// Where the drawing is on the screen, and the size it was made for.
    bounds: Bounds<Pixels>,
    tiles: Vec<Tile>,
    laid_out: Option<Size<Pixels>>,
    width: Pixels,
    scroll: UniformListScrollHandle,
    focus: FocusHandle,
    /// Dropping it discards an answer that is out of date.
    question: Option<Task<()>>,
}

impl EventEmitter<MapEvent> for DiskMap {}

impl Focusable for DiskMap {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiskMap {
    pub fn new(folder: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            folder: PathBuf::new(),
            state: State::Loading(Instant::now()),
            map: Map::default(),
            largest: Vec::new(),
            selected: None,
            hovered: None,
            mouse: Point::default(),
            has_menu: false,
            bounds: Bounds::default(),
            tiles: Vec::new(),
            laid_out: None,
            width: px(0.),
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle(),
            question: None,
        };
        this.open(folder, cx);
        this
    }

    /// Shows another folder.
    pub fn open(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        if folder != self.folder {
            self.folder = folder;
            self.state = State::Loading(Instant::now());
            self.set_map(Map::default());
            // Draws again once loading has become worth mentioning.
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(LOADING_DELAY).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        self.load(Duration::ZERO, cx);
    }

    /// Asks again. What was shown stays until the answer is here.
    pub fn load(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let source = cx.global::<MapSource>().clone();
        let folder = self.folder.to_string_lossy().into_owned();
        self.question = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            loop {
                let (source, folder) = (source.clone(), folder.clone());
                let answer = cx
                    .background_executor()
                    .spawn(async move { source.ask(&folder) })
                    .await;
                let reading = matches!(&answer, Ok(map) if map.reading);
                if this.update(cx, |this, cx| this.show(answer, cx)).is_err() || !reading {
                    return;
                }
                cx.background_executor().timer(AGAIN).await;
            }
        }));
        cx.notify();
    }

    fn show(&mut self, answer: Result<Map, String>, cx: &mut Context<Self>) {
        let (state, map) = match answer {
            Ok(map) if map.reading => (State::Reading, Map::default()),
            Ok(map) => (State::Ready, map),
            Err(problem) => (State::Failed(problem.into()), Map::default()),
        };
        self.state = state;
        self.set_map(map);
        cx.emit(MapEvent::Changed);
        cx.notify();
    }

    /// The selection stays with its file.
    fn set_map(&mut self, map: Map) {
        let selected = self.selected.map(|item| self.path_of(item));
        self.map = map;
        self.selected = selected.and_then(|path| self.find(&path));
        self.hovered = None;
        self.laid_out = None;
        let items = self.map.items.iter().enumerate();
        let files = items.filter(|(_, item)| !item.is_dir);
        self.largest = files.map(|(index, _)| index).take(LISTED).collect();
    }

    fn path_of(&self, item: usize) -> PathBuf {
        let mut names = Vec::new();
        let mut next = Some(item);
        while let Some(item) = next.map(|item| &self.map.items[item]) {
            names.push(&item.name);
            next = item.parent.map(|parent| parent as usize);
        }
        let mut path = self.folder.clone();
        path.extend(names.into_iter().rev());
        path
    }

    fn find(&self, path: &Path) -> Option<usize> {
        let below = path.strip_prefix(&self.folder).ok()?;
        let mut found = None;
        for name in below {
            let mut items = self.map.items.iter();
            let parent = found.map(|item: usize| item as u32);
            found = Some(items.position(|i| i.parent == parent && *i.name == *name)?);
        }
        found
    }

    #[cfg(test)]
    pub fn hovered(&self) -> Option<PathBuf> {
        Some(self.path_of(self.hovered?.0?))
    }

    /// Path of the selected file or folder, and whether it is a folder.
    pub fn selected(&self) -> Option<(PathBuf, bool)> {
        let item = self.selected?;
        Some((self.path_of(item), self.map.items[item].is_dir))
    }

    /// For the status bar.
    pub fn status(&self) -> String {
        if !matches!(self.state, State::Ready) {
            return String::new();
        }
        let whole = files::format_size(self.map.size);
        let whole = trf!("{whole} on disk", "{whole} belegt");
        match self.selected.map(|item| &self.map.items[item]) {
            Some(item) => format!(
                "{whole}  ·  {}: {} ({})",
                item.name,
                files::format_size(item.size),
                self.share(item.size)
            ),
            None => whole,
        }
    }

    fn share(&self, size: u64) -> String {
        let percent = size as f64 * 100. / self.map.size.max(1) as f64;
        if percent < 0.1 {
            return format!("< 0{}1 %", files::separator(LOCALE_SDECIMAL));
        }
        format!("{percent:.1} %").replace('.', files::separator(LOCALE_SDECIMAL))
    }

    fn select(&mut self, item: Option<usize>, cx: &mut Context<Self>) {
        if item != self.selected {
            self.selected = item;
            cx.emit(MapEvent::Changed);
            cx.notify();
        }
    }

    fn step(&mut self, down: bool, cx: &mut Context<Self>) {
        let place = self.selected;
        let place = place.and_then(|item| self.largest.iter().position(|&other| other == item));
        let place = match place {
            None => 0,
            Some(place) if down => (place + 1).min(self.largest.len() - 1),
            Some(place) => place.saturating_sub(1),
        };
        if let Some(&item) = self.largest.get(place) {
            self.scroll.scroll_to_item(place, ScrollStrategy::Nearest);
            self.select(Some(item), cx);
        }
    }

    /// The innermost part at a place on the screen.
    fn tile_at(&self, place: Point<Pixels>) -> Option<&Tile> {
        if !self.bounds.contains(&place) {
            return None;
        }
        let place = place - self.bounds.origin;
        let (x, y) = (f32::from(place.x).into(), f32::from(place.y).into());
        self.tiles
            .iter()
            .rev()
            .find(|tile| tile.area.contains(x, y))
    }

    fn hover(&mut self, mouse: Point<Pixels>, cx: &mut Context<Self>) {
        let hovered = self.tile_at(mouse).map(|tile| (tile.item, tile.is_rest));
        if hovered != self.hovered || (hovered.is_some() && mouse != self.mouse) {
            self.hovered = hovered;
            self.mouse = mouse;
            cx.notify();
        }
    }

    fn click(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.tile_at(event.position()).map(|tile| tile.item) else {
            return;
        };
        self.focus.focus(window, cx);
        self.click_item(item, event, cx);
    }

    fn click_item(&mut self, item: Option<usize>, event: &ClickEvent, cx: &mut Context<Self>) {
        self.select(item, cx);
        if event.click_count() == 2
            && let Some(folder) = self.folder_of(item)
        {
            cx.emit(MapEvent::Enter(folder));
        }
    }

    /// The folder itself, or the one a file lies in.
    fn folder_of(&self, item: Option<usize>) -> Option<PathBuf> {
        let mut path = self.path_of(item?);
        if !self.map.items[item?].is_dir {
            path.pop();
        }
        Some(path)
    }

    fn fit(&mut self, bounds: Bounds<Pixels>) {
        self.bounds = bounds;
        if self.laid_out != Some(bounds.size) {
            self.laid_out = Some(bounds.size);
            let area = Area {
                x: 0.,
                y: 0.,
                width: f32::from(bounds.size.width).into(),
                height: f32::from(bounds.size.height).into(),
            };
            self.tiles = lay_out(&self.map, area);
        }
    }

    fn paint(&self, window: &mut Window, cx: &mut App) {
        let theme = cx.theme();
        let dark = theme.is_dark();
        let (background, border) = (theme.secondary, theme.muted_foreground.opacity(0.4));
        let (foreground, muted) = (theme.foreground, theme.muted_foreground);
        let on_screen = |area: Area| {
            let place = point(px(area.x as f32), px(area.y as f32));
            let size = size(px(area.width as f32), px(area.height as f32));
            Bounds::new(self.bounds.origin + place, size)
        };
        // Text comes after all areas, which lets them be drawn at once.
        let mut texts = Vec::new();
        for tile in &self.tiles {
            let bounds = on_screen(tile.area);
            let mut gap = bounds;
            // Between neighbours, unless there is nothing left of them.
            if tile.area.width > 3. && tile.area.height > 3. {
                gap.size.width -= px(1.);
                gap.size.height -= px(1.);
            }
            let item = tile.item.map(|item| &self.map.items[item]);
            match item {
                Some(item) if !tile.is_rest && !item.is_dir => {
                    let kind = Kind::of(&item.name);
                    window.paint_quad(fill(gap, kind.color(dark)));
                    if tile.area.width >= 44. && tile.area.height >= 18. {
                        texts.push((gap, item, kind.text_color(), tile.area.height >= 34.));
                    }
                }
                Some(item) if !tile.is_rest => {
                    window.paint_quad(fill(gap, background));
                    if tile.has_title {
                        window.paint_quad(outline(gap, border, BorderStyle::Solid));
                        texts.push((gap, item, foreground, false));
                    }
                }
                _ => {
                    window.paint_quad(fill(gap, muted.opacity(0.18)));
                    if tile.area.width >= 60. && tile.area.height >= 18. {
                        let text = tr!("Small items", "Kleinteile");
                        write(text, gap, 0., muted, window, cx);
                    }
                }
            }
        }
        for (bounds, item, color, with_size) in texts {
            let size = files::format_size(item.size);
            if item.is_dir {
                let text = format!("{}  {size}", item.name);
                write(&text, bounds, 0., color, window, cx);
            } else {
                write(&item.name, bounds, 0., color, window, cx);
                if with_size {
                    write(&size, bounds, 14., color, window, cx);
                }
            }
        }
        let marked = [
            (self.hovered.and_then(|(item, _)| item), 1.),
            (self.selected, 2.),
        ];
        for (item, width) in marked {
            let mut tiles = self.tiles.iter();
            let tile = item.and_then(|_| tiles.find(|tile| tile.item == item && !tile.is_rest));
            if let Some(tile) = tile {
                let frame = outline(on_screen(tile.area), foreground, BorderStyle::Solid);
                window.paint_quad(frame.border_widths(px(width)));
            }
        }
    }

    fn render_drawing(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (this, painted) = (cx.entity(), cx.entity());
        canvas(
            move |bounds, _, cx| this.update(cx, |this, _| this.fit(bounds)),
            move |bounds, (), window, cx| {
                painted.update(cx, |this, cx| {
                    let mask = ContentMask { bounds };
                    window.with_content_mask(Some(mask), |window| this.paint(window, cx));
                });
            },
        )
        .size_full()
    }

    fn render_hint(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let (item, is_rest) = self.hovered.filter(|_| !self.has_menu)?;
        const WIDTH: f32 = 320.;
        let of = |item: usize| &self.map.items[item];
        let (title, size) = if is_rest {
            let inside = self.map.items.iter();
            let inside = inside.filter(|i| i.parent.map(|p| p as usize) == item);
            let shown: u64 = inside.map(|item| item.size).sum();
            let whole = item.map_or(self.map.size, |item| of(item).size);
            let title = tr!("Small or locked items", "Kleines oder Gesperrtes");
            (title.to_owned(), whole.saturating_sub(shown))
        } else {
            (of(item?).name.clone(), of(item?).size)
        };
        let place = match item {
            Some(item) if is_rest => self.path_of(item),
            Some(item) => self.path_of(item).parent()?.to_owned(),
            None => self.folder.clone(),
        };
        // Where the open folder is stands above the map.
        let place = place.strip_prefix(&self.folder).unwrap_or(&place);
        let place = place.display().to_string();
        let mouse = self.mouse - self.bounds.origin;
        let room = self.bounds.size;
        let right = mouse.x + px(16. + WIDTH) < room.width;
        let below = mouse.y + px(90.) < room.height;
        Some(
            v_flex()
                .absolute()
                .max_w(px(WIDTH))
                .map(|hint| match right {
                    true => hint.left(mouse.x + px(16.)),
                    false => hint.right(
                        (room.width - mouse.x + px(8.))
                            .min(room.width - px(WIDTH))
                            .max(px(0.)),
                    ),
                })
                .map(|hint| match below {
                    true => hint.top(mouse.y + px(16.)),
                    false => hint.bottom(room.height - mouse.y + px(8.)),
                })
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().popover)
                .text_color(cx.theme().popover_foreground)
                .text_xs()
                .shadow_md()
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .when(!place.is_empty(), |hint| {
                    let color = cx.theme().muted_foreground;
                    hint.child(div().text_color(color).child(place))
                })
                .child(trf!(
                    "{} on disk, {} of this folder",
                    "{} belegt, {} dieses Ordners",
                    files::format_size(size),
                    self.share(size)
                )),
        )
    }

    fn render_legend(&self, cx: &App) -> impl IntoElement + use<> {
        let dark = cx.theme().is_dark();
        h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .gap_x_3()
            .px_2()
            .py_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .children(Kind::ALL.map(|kind| {
                h_flex()
                    .gap_1()
                    .child(div().size_2().rounded_xs().bg(kind.color(dark)))
                    .child(kind.title())
            }))
    }

    fn render_row(&self, place: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        const ICON: f32 = 16.;
        let item = self.largest[place];
        let MapItem { name, size, .. } = &self.map.items[item];
        let path = self.path_of(item);
        let folder = path
            .parent()
            .and_then(|p| p.strip_prefix(&self.folder).ok());
        let folder = folder.map(|folder| folder.display().to_string());
        let pixels = (ICON * window.scale_factor()).round() as i32;
        let icon = file_icons::get(name, pixels, cx);
        let look = cx.theme().tokens;
        h_flex()
            .id(place)
            .role(Role::ListBoxOption)
            .aria_label(name.clone())
            .aria_selected(self.selected == Some(item))
            .w_full()
            .h(px(ROW))
            .px_2()
            .gap_2()
            .when(self.selected == Some(item), |row| row.bg(look.table_active))
            .when(self.selected != Some(item), |row| {
                row.hover(|row| row.bg(look.table_hover))
            })
            .child(
                div()
                    .size(px(ICON))
                    .flex_shrink_0()
                    .children(icon.map(|icon| img(icon).size_full())),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name.clone()))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(folder.unwrap_or_default()),
                    ),
            )
            .child(div().flex_shrink_0().child(files::format_size(*size)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, _, cx| {
                    this.has_menu = true;
                    this.select(Some(item), cx);
                }),
            )
            .on_click(cx.listener(move |this, event, window, cx| {
                cx.stop_propagation();
                this.focus.focus(window, cx);
                this.click_item(Some(item), event, cx);
            }))
            .into_any_element()
    }

    fn render_largest(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
            let rows = range.map(|place| this.render_row(place, window, cx));
            rows.collect::<Vec<_>>()
        });
        v_flex()
            .w(px(LIST))
            .flex_shrink_0()
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(tr!(
                        "Largest files, size on disk",
                        "Größte Dateien, belegter Platz"
                    )),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        uniform_list("largest", self.largest.len(), rows)
                            .size_full()
                            .track_scroll(&self.scroll),
                    )
                    .vertical_scrollbar(&self.scroll),
            )
    }

    fn message(&self) -> Option<SharedString> {
        Some(match &self.state {
            State::Loading(since) if since.elapsed() < LOADING_DELAY => "".into(),
            State::Loading(_) => tr!("Loading …", "Wird geladen …").into(),
            State::Reading => tr!(
                "The search service is still reading this drive …",
                "Der Suchdienst liest dieses Laufwerk noch ein …"
            )
            .into(),
            State::Failed(problem) => problem.clone(),
            State::Ready if self.map.size == 0 => tr!(
                "Nothing takes up room here, or the search service does not know this folder.",
                "Hier belegt nichts Platz, oder der Suchdienst kennt diesen Ordner nicht."
            )
            .into(),
            State::Ready => return None,
        })
    }
}

/// One line within an area, cut off if it is too long.
fn write(
    text: &str,
    bounds: Bounds<Pixels>,
    down: f32,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let run = |text: &str| TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shape = |text: String| {
        let run = run(&text);
        window
            .text_system()
            .shape_line(text.into(), px(FONT), &[run], None)
    };
    let room = bounds.size.width - px(8.);
    // File names may contain anything.
    let text = text.replace(['\n', '\r'], " ");
    let mut line = shape(text.clone());
    if line.width() > room {
        let end = line.closest_index_for_x((room - px(10.)).max(px(0.)));
        let end = text.floor_char_boundary(end);
        line = shape(format!("{}…", text[..end].trim_end()));
    }
    let place = bounds.origin + point(px(4.), px(down + 1.));
    let _ = line.paint(place, px(16.), TextAlign::Left, None, window, cx);
}

fn context_menu(menu: PopupMenu) -> PopupMenu {
    menu.menu(tr!("Open", "Öffnen"), Box::new(Open))
        .menu(
            tr!("Show in folder", "Im Ordner zeigen"),
            Box::new(ShowInFolder),
        )
        .separator()
        .menu(tr!("Cut", "Ausschneiden"), Box::new(CutFiles))
        .menu(tr!("Copy", "Kopieren"), Box::new(CopyFiles))
        .menu(tr!("Copy path", "Pfad kopieren"), Box::new(CopyPath))
        .separator()
        .menu(
            tr!("Move to Recycle Bin", "In den Papierkorb"),
            Box::new(Recycle),
        )
        .menu(
            tr!("What is using this?", "Wer blockiert das?"),
            Box::new(ShowBlockers),
        )
        .separator()
        .menu(
            tr!("More options (Windows)", "Weitere Optionen (Windows)"),
            Box::new(ShowWindowsMenu),
        )
}

impl Render for DiskMap {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (this, menu_of) = (cx.entity(), cx.entity());
        let view = h_flex()
            .id("map")
            // The other keys of the list work here as well.
            .key_context("DataTable Map")
            .track_focus(&self.focus)
            .role(Role::ListBox)
            .aria_label(tr!("Disk usage", "Belegter Platz"))
            .relative()
            .size_full()
            .on_prepaint(move |bounds, _, cx| {
                this.update(cx, |this, cx| {
                    if this.width != bounds.size.width {
                        this.width = bounds.size.width;
                        cx.notify();
                    }
                });
            })
            .on_action(cx.listener(|this, _: &LargerFile, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SmallerFile, _, cx| this.step(true, cx)));
        if let Some(message) = self.message() {
            let message = div()
                .size_full()
                .p_6()
                .text_center()
                .text_color(cx.theme().muted_foreground)
                .child(message);
            return view.child(message).into_any_element();
        }
        view
            // Rows of the list set it again on their own.
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                this.has_menu = false;
                if event.button == MouseButton::Right {
                    let item = this.tile_at(event.position).and_then(|tile| tile.item);
                    this.has_menu = item.is_some();
                    if item.is_some() {
                        this.select(item, cx);
                    }
                }
            }))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(
                        div()
                            .id("drawing")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(self.render_drawing(cx))
                            .children(self.render_hint(cx))
                            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                                this.hover(event.position, cx);
                            }))
                            .on_hover(cx.listener(|this, over: &bool, _, cx| {
                                if !over {
                                    this.hovered = None;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(|this, event, window, cx| {
                                this.click(event, window, cx);
                            }))
                            .on_aux_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                                let tile = this.tile_at(event.position());
                                let folder = this.folder_of(tile.and_then(|tile| tile.item));
                                if let (true, Some(folder)) = (event.is_middle_click(), folder) {
                                    cx.emit(MapEvent::OpenTab(folder));
                                }
                            })),
                    )
                    .child(self.render_legend(cx)),
            )
            .when(self.width >= px(LEAST_FOR_LIST), |view| {
                view.child(self.render_largest(cx))
            })
            .context_menu(move |menu, _, cx| match menu_of.read(cx).has_menu {
                true => context_menu(menu),
                false => menu,
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Area, Kind, divide, lay_out};
    use index_service::protocol::{Map, MapItem};

    const AREA: Area = Area {
        x: 0.,
        y: 0.,
        width: 600.,
        height: 400.,
    };

    #[core::prelude::v1::test]
    fn areas_match_the_sizes() {
        let sizes = [6, 6, 4, 3, 2, 2, 1, 0];
        let parts = divide(&sizes, AREA);
        assert_eq!(parts.len(), sizes.len());
        for (part, size) in parts.iter().zip(sizes) {
            let expected = f64::from(size as u32) * 10_000.;
            assert!((part.width * part.height - expected).abs() < 1., "{part:?}");
            assert!(part.x >= 0. && part.x + part.width <= 600.001, "{part:?}");
            assert!(part.y >= 0. && part.y + part.height <= 400.001, "{part:?}");
            if size > 0 {
                let ratio = part.width / part.height;
                assert!((0.3..3.4).contains(&ratio), "close to a square: {part:?}");
            }
        }
        // Each place belongs to one of them.
        for x in (0..60).map(|x| f64::from(x) * 10. + 5.3) {
            let found = parts.iter().filter(|part| part.contains(x, 123.4));
            assert_eq!(found.count(), 1, "{x}");
        }
        assert!(divide(&[], AREA).is_empty());
        assert!(divide(&[0, 0], AREA).is_empty());
        let flat = Area { height: 0., ..AREA };
        assert!(divide(&[3, 2], flat).iter().all(|part| part.x.is_finite()));
    }

    #[core::prelude::v1::test]
    fn parts_lie_in_their_folder() {
        let item = |parent, is_dir, size| MapItem {
            parent,
            name: "x".into(),
            is_dir,
            size,
        };
        let map = Map {
            size: 100,
            items: vec![
                item(None, true, 60),
                item(Some(0), false, 40),
                item(None, false, 30),
                item(Some(0), false, 15),
            ],
            reading: false,
        };
        let tiles = lay_out(&map, AREA);
        let find = |item, is_rest| {
            let mut tiles = tiles.iter();
            tiles.position(|tile| tile.item == item && tile.is_rest == is_rest)
        };
        let folder = find(Some(0), false).unwrap();
        for inside in [
            find(Some(1), false),
            find(Some(3), false),
            find(Some(0), true),
        ] {
            let inside = inside.unwrap();
            assert!(inside > folder, "drawn after the folder");
            let (inside, folder) = (tiles[inside].area, tiles[folder].area);
            assert!(folder.contains(inside.x, inside.y));
            assert!(inside.y >= folder.y + 18., "below the name");
        }
        let rest = &tiles[find(None, true).unwrap()].area;
        assert!((rest.width * rest.height - 24_000.).abs() < 1., "10 of 100");
    }

    #[core::prelude::v1::test]
    fn kinds_by_ending() {
        let kinds = ["a.MKV", "a.tar.gz", "gz", "a.pak"].map(Kind::of);
        let expected = [Kind::Video, Kind::Archive, Kind::Other, Kind::Other];
        assert_eq!(kinds, expected);
    }
}
