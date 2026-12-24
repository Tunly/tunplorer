//! A quick look at a file without opening it.

use std::fs::File;
use std::io::{self, Read as _};
use std::ops::Range;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::content::{LARGEST, Wanted};
use crate::pdf::{Pdf, PdfView};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, GetDIBits,
    GetObjectW,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY,
};
use windows::core::{HSTRING, Owned};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_RECALL_ON_OPEN,
};

/// Longest side of a picture, in pixels.
const PICTURE: i32 = 1600;
/// How much of a text is shown.
const TEXT_BYTES: usize = 512 * 1024;
const TEXT_LINES: usize = 10_000;
const LINE_LENGTH: usize = 1000;
/// Characters shown before a place that is far into a line.
const BEFORE: usize = 30;
/// Width of a character in Consolas, relative to its height.
const CHARACTER: f32 = 0.55;
/// Of texts, relative to the usual size.
const TEXT_SIZE: f32 = 0.875;
pub const ONLY_IN_CLOUD: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
/// Files passed while an arrow key is held down are not read.
const SETTLE: Duration = Duration::from_millis(50);

pub enum Look {
    Loading,
    Picture(Arc<RenderImage>),
    Text {
        lines: Arc<[SharedString]>,
        cut: bool,
        /// Where a text was found that is looked for.
        found: Option<Arc<Places>>,
    },
    Pdf(Entity<PdfView>),
    Nothing(SharedString),
}

/// What was read in the background.
enum Loaded {
    Look(Look),
    Pdf(Pdf),
}

pub struct Places {
    /// Lines of the file before the first one shown.
    pub before: usize,
    /// The first line with the text, among those shown.
    pub first: usize,
    /// For each line shown.
    pub marks: Vec<Vec<Range<usize>>>,
}

/// A file as it is now, and the text that was found in it.
#[derive(Clone, PartialEq)]
pub struct Subject {
    pub path: PathBuf,
    pub modified: u64,
    pub size: Option<u64>,
    pub text: Option<String>,
}

pub struct Preview {
    /// Beside the files instead of over them.
    docked: bool,
    subject: Option<Subject>,
    name: SharedString,
    details: SharedString,
    pub look: Look,
    scroll: UniformListScrollHandle,
    /// The place has not been scrolled to sideways yet.
    reveal: bool,
    load: Option<Task<()>>,
    /// Soon nothing is shown any more.
    clear: Option<Task<()>>,
    /// Follows the page number.
    pages: Option<Subscription>,
    _release: Subscription,
}

impl EventEmitter<DismissEvent> for Preview {}

impl Preview {
    pub fn new(docked: bool, cx: &mut Context<Self>) -> Self {
        Self {
            docked,
            subject: None,
            name: "".into(),
            details: "".into(),
            look: Look::Loading,
            scroll: UniformListScrollHandle::new(),
            reveal: false,
            load: None,
            clear: None,
            pages: None,
            _release: cx.on_release(|this, cx| this.set_look(Look::Loading, cx)),
        }
    }

    /// Without a file. Waits, as nothing is selected for a moment while a
    /// folder is read again.
    pub fn show_nothing(&mut self, cx: &mut Context<Self>) {
        if self.clear.is_some() {
            return;
        }
        self.clear = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE * 2).await;
            let _ = this.update(cx, |this, cx| {
                (this.subject, this.load) = (None, None);
                (this.name, this.details) = (tr!("Preview", "Vorschau").into(), "".into());
                let hint = tr!(
                    "Select a file to see it here.",
                    "Markiere eine Datei, um sie hier zu sehen."
                );
                this.set_look(Look::Nothing(hint.into()), cx);
                cx.notify();
            });
        }));
    }

    pub fn show(&mut self, subject: Subject, details: String, cx: &mut Context<Self>) {
        self.clear = None;
        // The list may have changed around it.
        if self.subject.as_ref() == Some(&subject) {
            return;
        }
        self.subject = Some(subject.clone());
        let Subject { path, text, .. } = subject;
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.name = name.into_owned().into();
        self.details = details.into();
        self.set_look(Look::Loading, cx);
        self.load = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let look = cx.background_executor().spawn(async move {
                let found = text.and_then(|text| load_places(&path, &text));
                found.map_or_else(|| load(&path), Loaded::Look)
            });
            let loaded = look.await;
            let _ = this.update(cx, |this, cx| {
                let look = match loaded {
                    Loaded::Look(look) => look,
                    Loaded::Pdf(pdf) => {
                        let view = cx.new(|cx| PdfView::new(pdf, cx));
                        this.pages = Some(cx.observe(&view, |_, _, cx| cx.notify()));
                        Look::Pdf(view)
                    }
                };
                this.scroll = UniformListScrollHandle::new();
                if let Look::Text {
                    found: Some(found), ..
                } = &look
                {
                    this.scroll
                        .scroll_to_item(found.first, ScrollStrategy::Center);
                    this.reveal = true;
                }
                this.set_look(look, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Scrolls sideways if the place is far into its line.
    fn reveal_place(&mut self, window: &Window) {
        let Look::Text {
            lines,
            found: Some(found),
            ..
        } = &self.look
        else {
            return;
        };
        let Some(place) = found.marks[found.first].first() else {
            return;
        };
        let characters = lines[found.first][..place.start].chars().count();
        let size = window.rem_size() * TEXT_SIZE;
        let left = size * CHARACTER * characters as f32;
        // Beside the files there is far less room.
        let share = if self.docked { 0.1 } else { 0.3 };
        if left > window.viewport_size().width * share {
            let back = size * CHARACTER * BEFORE as f32;
            let handle = self.scroll.0.borrow().base_handle.clone();
            handle.set_offset(point((back - left).min(px(0.)), handle.offset().y));
        }
    }

    /// Frees the graphics memory of the previous picture.
    fn set_look(&mut self, look: Look, cx: &mut App) {
        if let Look::Picture(old) = std::mem::replace(&mut self.look, look) {
            cx.drop_image(old, None);
        }
    }
}

/// The part of a file around the first place with a text. `None` if it has
/// none by now, or cannot be read.
fn load_places(path: &Path, text: &str) -> Option<Look> {
    let about = path.metadata().ok()?;
    if about.file_attributes() & ONLY_IN_CLOUD != 0 || about.len() > LARGEST {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let bytes = match from_utf16(&bytes) {
        Some(text) => text.into_bytes(),
        None => bytes,
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let wanted = Wanted::new(&text.replace('\t', TAB)).ok()?;
    // Each on its own, as the search does.
    let decode = |line: &[u8]| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        text_of(line).replace('\t', TAB)
    };
    let mut lines: Vec<&[u8]> = bytes.split(|&byte| byte == b'\n').collect();
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let place = lines
        .iter()
        .position(|line| !wanted.find_all(&decode(line)).is_empty())?;
    // Half of them before it, unless one end is near.
    let before = place
        .saturating_sub(TEXT_LINES / 2)
        .min(lines.len().saturating_sub(TEXT_LINES));
    let shown = before..lines.len().min(before + TEXT_LINES);
    let cut = shown.len() < lines.len();
    let (lines, marks): (Vec<SharedString>, Vec<_>) = lines[shown]
        .iter()
        .map(|line| {
            let line = decode(line);
            let places = wanted.find_all(&line);
            let (line, places) = around(line, places);
            (SharedString::from(line), places)
        })
        .unzip();
    let found = Places {
        before,
        first: place - before,
        marks,
    };
    Some(Look::Text {
        lines: lines.into(),
        cut,
        found: Some(Arc::new(found)),
    })
}

/// Shortens a line that is too long to the part with the first place.
fn around(line: String, places: Vec<Range<usize>>) -> (String, Vec<Range<usize>>) {
    if line.chars().nth(LINE_LENGTH).is_none() {
        return (line, places);
    }
    let place = places.first().map_or(0, |place| place.start);
    let back = line[..place].char_indices().rev().nth(BEFORE - 1);
    let start = back.map_or(0, |(index, _)| index);
    let rest = &line[start..];
    let end = rest.char_indices().nth(LINE_LENGTH);
    let end = end.map_or(line.len(), |(index, _)| start + index);
    let (dots, more) = (
        if start > 0 { "… " } else { "" },
        if end < line.len() { " …" } else { "" },
    );
    let places = places
        .into_iter()
        .filter(|place| place.end <= end)
        .map(|place| place.start - start + dots.len()..place.end - start + dots.len())
        .collect();
    (format!("{dots}{}{more}", &line[start..end]), places)
}

fn load(path: &Path) -> Loaded {
    let look = |look| Loaded::Look(look);
    let nothing = |text: &'static str| look(Look::Nothing(text.into()));
    let read = || {
        let mut start = Vec::new();
        let limit = TEXT_BYTES as u64 + 1;
        File::open(path)?.take(limit).read_to_end(&mut start)?;
        io::Result::Ok(start)
    };
    let start = match path.metadata().map(|m| m.file_attributes()) {
        Ok(attributes) if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 => {
            return nothing(tr!(
                "Folders have no preview. Enter opens it.",
                "Ordner haben keine Vorschau. Enter öffnet ihn."
            ));
        }
        // Looking at it would download it.
        Ok(attributes) if attributes & ONLY_IN_CLOUD != 0 => {
            return nothing(tr!(
                "This file is only in the cloud.",
                "Diese Datei liegt nur in der Cloud."
            ));
        }
        Ok(_) => read(),
        Err(error) => Err(error),
    };
    let start = match start {
        Ok(start) if start.is_empty() => {
            return nothing(tr!("This file is empty.", "Diese Datei ist leer."));
        }
        Ok(start) => start,
        Err(error) => {
            let error = trf!(
                "The file cannot be read: {error}",
                "Die Datei lässt sich nicht lesen: {error}"
            );
            return look(Look::Nothing(error.into()));
        }
    };
    if let Some(text) = decode(&start) {
        return look(lines(&text, start.len() > TEXT_BYTES));
    }
    if start.starts_with(b"%PDF") {
        return match Pdf::open(path) {
            Ok(pdf) => Loaded::Pdf(pdf),
            Err(error) => look(Look::Nothing(error.into())),
        };
    }
    match thumbnail(path) {
        Some(picture) => look(Look::Picture(Arc::new(picture))),
        None => nothing(tr!(
            "There is no preview for this file.",
            "Für diese Datei gibt es keine Vorschau."
        )),
    }
}

fn lines(text: &str, mut cut: bool) -> Look {
    let mut all = text.lines();
    let lines = all.by_ref().take(TEXT_LINES).map(|line| {
        let line = line.replace('\t', TAB);
        match line.char_indices().nth(LINE_LENGTH) {
            Some((end, _)) => format!("{} …", &line[..end]).into(),
            None => line.into(),
        }
    });
    let lines: Arc<[SharedString]> = lines.collect();
    cut |= all.next().is_some();
    Look::Text {
        lines,
        cut,
        found: None,
    }
}

const TAB: &str = "    ";

/// Only with a mark at the start.
fn from_utf16(bytes: &[u8]) -> Option<String> {
    let utf16 = |bytes: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| unit(*b)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => Some(utf16(rest, u16::from_le_bytes)),
        [0xFE, 0xFF, rest @ ..] => Some(utf16(rest, u16::from_be_bytes)),
        _ => None,
    }
}

/// The start of a file as text, or `None` if it is something else.
fn decode(bytes: &[u8]) -> Option<String> {
    if let Some(text) = from_utf16(bytes) {
        return Some(text);
    }
    if bytes.starts_with(b"%PDF") {
        return None;
    }
    let control = |&b: &u8| b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B);
    if bytes.iter().any(control) {
        return None;
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    Some(text_of(bytes))
}

/// The characters older German files store as 0x80 to 0x9F. The others are the
/// same as in Unicode.
pub const FROM_80: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";

/// Decodes UTF-8, or else what older German files use.
pub fn text_of(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        // Cut in the middle of a character.
        Err(e) if e.error_len().is_none() => {
            String::from_utf8_lossy(&bytes[..e.valid_up_to()]).into_owned()
        }
        Err(_) => {
            let special: Vec<char> = FROM_80.chars().collect();
            let char = |&b: &u8| match b {
                0x80..=0x9F => special[usize::from(b - 0x80)],
                _ => b.into(),
            };
            bytes.iter().map(char).collect()
        }
    }
}

/// What Windows Explorer would show: pictures, a frame of videos, the first
/// page of documents, depending on what is installed.
fn thumbnail(path: &Path) -> Option<RenderImage> {
    let size = SIZE {
        cx: PICTURE,
        cy: PICTURE,
    };
    let how = SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY;
    // SAFETY: COM is set up.
    crate::shell::with_com(|| unsafe { shell_picture(path, size, how) })
}

/// # Safety
/// COM has to be set up on this thread.
pub unsafe fn shell_picture(path: &Path, size: SIZE, how: SIIGBF) -> Option<RenderImage> {
    // SAFETY: valid arguments; `pixels` has room for all rows at 4 bytes a
    // pixel, as described in `info`.
    unsafe {
        let item: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).ok()?;
        let bitmap = item.GetImage(size, how);
        let bitmap = Owned::new(bitmap.ok()?);
        let mut about = BITMAP::default();
        let about_size = size_of::<BITMAP>() as i32;
        if GetObjectW((*bitmap).into(), about_size, Some((&raw mut about).cast())) == 0 {
            return None;
        }
        let (width, height) = (about.bmWidth, about.bmHeight.abs());
        let mut pixels = vec![0u8; usize::try_from(width * height * 4).ok()?];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // First row on top.
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let context = CreateCompatibleDC(None);
        let rows = GetDIBits(
            context,
            *bitmap,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(context);
        if rows != height {
            return None;
        }
        fix_alpha(&mut pixels);
        let picture = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
        Some(RenderImage::new(vec![image::Frame::new(picture)]))
    }
}

/// Windows multiplies colors by their opacity, or leaves the opacity at zero
/// for pictures without any.
fn fix_alpha(pixels: &mut [u8]) {
    let opaque = pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        if opaque {
            pixel[3] = 255;
        } else if !matches!(pixel[3], 0 | 255) {
            let alpha = u16::from(pixel[3]);
            for color in &mut pixel[..3] {
                *color = (u16::from(*color) * 255 / alpha).min(255) as u8;
            }
        }
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reveal) {
            self.reveal_place(window);
        }
        let centered = || h_flex().size_full().justify_center();
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let mut hint: SharedString = if self.docked {
            "".into()
        } else {
            tr!(
                "Space closes, arrow keys show the next file, Enter opens",
                "Leertaste schließt, Pfeiltasten zeigen die nächste Datei, Enter öffnet"
            )
            .into()
        };
        let look = match &self.look {
            Look::Loading => div().into_any_element(),
            Look::Picture(picture) => centered()
                .p_4()
                .child(
                    img(picture.clone())
                        .size_full()
                        .object_fit(ObjectFit::ScaleDown),
                )
                .into_any_element(),
            Look::Text { lines, cut, found } => {
                if *cut {
                    hint = match found {
                        Some(_) => tr!(
                            "Only the part around the match is shown.",
                            "Es wird nur der Teil um die Fundstelle gezeigt."
                        ),
                        None => tr!(
                            "Only the beginning of the file is shown.",
                            "Es wird nur der Anfang der Datei gezeigt."
                        ),
                    }
                    .into();
                }
                let found = found.clone();
                let mark = HighlightStyle {
                    background_color: Some(cx.theme().warning.opacity(0.4)),
                    ..Default::default()
                };
                let here = cx.theme().secondary;
                let widest = (0..lines.len()).max_by_key(|&line| lines[line].len());
                let lines = lines.clone();
                let list = uniform_list("lines", lines.len(), move |range, _, _| {
                    let line = |index: usize| {
                        let line = h_flex().px_4().whitespace_nowrap();
                        let Some(found) = &found else {
                            return line.child(lines[index].clone());
                        };
                        let marks = found.marks[index].iter();
                        let marks = marks.map(|place| (place.clone(), mark));
                        line.when(index == found.first, |line| line.bg(here))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .w_16()
                                    .text_color(muted)
                                    .child((found.before + index + 1).to_string()),
                            )
                            .child(StyledText::new(lines[index].clone()).with_highlights(marks))
                    };
                    range.map(line).collect()
                })
                .size_full()
                .py_2()
                .with_width_from_item(widest)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .track_scroll(&self.scroll);
                // The list itself would measure its width in the usual font.
                div()
                    .size_full()
                    .font_family("Consolas")
                    .text_size(rems(TEXT_SIZE))
                    .child(list)
                    .into_any_element()
            }
            Look::Pdf(pdf) => {
                let (page, pages) = pdf.read(cx).place();
                hint = trf!("Page {page} of {pages}", "Seite {page} von {pages}").into();
                pdf.clone().into_any_element()
            }
            Look::Nothing(reason) => centered()
                .p_4()
                .text_color(muted)
                .child(reason.clone())
                .into_any_element(),
        };
        let close = if self.docked {
            tr!(
                "Close preview pane (Alt+P)",
                "Vorschaubereich schließen (Alt+P)"
            )
        } else {
            tr!("Close (Space)", "Schließen (Leertaste)")
        };
        v_flex()
            .map(|view| match self.docked {
                true => view.size_full(),
                false => view.absolute().inset_0().occlude(),
            })
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(self.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(muted)
                            .child(self.details.clone()),
                    )
                    .child(
                        Button::new("close-preview")
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .tooltip(close)
                            .tab_stop(false)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(div().flex_1().min_h_0().overflow_hidden().child(look))
            .when(!hint.is_empty(), |view| {
                view.child(
                    div()
                        .flex_shrink_0()
                        .px_3()
                        .py_1()
                        .border_t_1()
                        .border_color(border)
                        .text_xs()
                        .text_color(muted)
                        .child(hint),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LINE_LENGTH, Loaded, Look, Places, TEXT_BYTES, TEXT_LINES, decode, fix_alpha, load,
        load_places, thumbnail,
    };
    use std::fs;

    #[core::prelude::v1::test]
    fn tells_text_from_other_files() {
        let text = |bytes: &[u8]| decode(bytes);
        assert_eq!(text("Größe\n".as_bytes()).as_deref(), Some("Größe\n"));
        assert_eq!(text(b"\xEF\xBB\xBFa").as_deref(), Some("a"));
        assert_eq!(text(b"Gr\xF6\xDFe \x80").as_deref(), Some("Größe €"));
        assert_eq!(text(b"\xFF\xFEa\0\xF6\0").as_deref(), Some("aö"));
        assert_eq!(text(b"ab\xC3").as_deref(), Some("ab"), "cut character");
        assert_eq!(text(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(text(b"%PDF-1.7"), None);
    }

    #[core::prelude::v1::test]
    fn undoes_multiplied_colors() {
        let mut pixels = [50, 100, 0, 128, 9, 9, 9, 255];
        fix_alpha(&mut pixels);
        assert_eq!(pixels, [99, 199, 0, 128, 9, 9, 9, 255]);
        let mut pixels = [1, 2, 3, 0];
        fix_alpha(&mut pixels);
        assert_eq!(pixels, [1, 2, 3, 255]);
    }

    #[core::prelude::v1::test]
    fn shows_the_place_of_a_text() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-place-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        // Line, whether it is cut, and what is marked in the first line.
        let look = |bytes: &[u8], text: &str| {
            fs::write(&file, bytes).unwrap();
            let Look::Text {
                lines,
                cut,
                found: Some(found),
            } = load_places(&file, text)?
            else {
                panic!("no places");
            };
            let Places {
                before,
                first,
                marks,
            } = &*found;
            assert_eq!(lines.len(), marks.len());
            let line = &lines[*first];
            let marks = marks[*first].iter().map(|m| line[m.clone()].to_owned());
            Some((before + first + 1, cut, marks.collect::<Vec<_>>()))
        };
        let marked = |line, cut, marks: &[&str]| {
            Some((line, cut, marks.iter().map(|&m| m.to_owned()).collect()))
        };
        let found = look("x\r\n\tgröße GRÖßE GRÖSSE\r\n".as_bytes(), "größe");
        assert_eq!(found, marked(2, false, &["größe", "GRÖßE"]));
        assert_eq!(
            look(b"x\nGr\xF6\xDFe", "größe"),
            marked(2, false, &["Größe"])
        );
        let wide: Vec<u8> = "\u{FEFF}x\nZiel"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(look(&wide, "ziel"), marked(2, false, &["Ziel"]));
        assert_eq!(look(b"other", "ziel"), None);
        // Far behind what is shown otherwise, and at the very end.
        let far = format!("{}Ziel\n", "line\n".repeat(300_000));
        assert_eq!(
            look(far.as_bytes(), "ziel"),
            marked(300_001, true, &["Ziel"])
        );
        // Far into a long line.
        let long = format!("{0}Ziel{0}", "ä".repeat(LINE_LENGTH * 5));
        assert_eq!(look(long.as_bytes(), "ziel"), marked(1, false, &["Ziel"]));
        fs::remove_dir_all(&folder).unwrap();
    }

    #[core::prelude::v1::test]
    fn loads_pictures_and_texts() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-look-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        // A bitmap needs no decoder: 2 x 1 pixels, red and blue, 24 bits.
        let mut bitmap = b"BM\x3E\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        for number in [2u32, 1, 0x18_0001, 0, 8, 0, 0, 0, 0] {
            bitmap.extend(number.to_le_bytes());
        }
        bitmap.extend([0, 0, 255, 255, 0, 0, 0, 0]);
        fs::write(folder.join("tiny.bmp"), bitmap).unwrap();
        let picture = thumbnail(&folder.join("tiny.bmp")).unwrap();
        let (width, height) = (picture.size(0).width.0, picture.size(0).height.0);
        assert_eq!(width, height * 2);
        let first = &picture.as_bytes(0).unwrap()[..4];
        assert!(
            first[2] > 200 && first[0] < 60 && first[3] == 255,
            "{first:?}"
        );

        fs::write(folder.join("long.log"), "line\n".repeat(TEXT_BYTES / 4)).unwrap();
        let Loaded::Look(Look::Text {
            lines, cut: true, ..
        }) = load(&folder.join("long.log"))
        else {
            panic!("a long text is cut");
        };
        assert_eq!(lines.len(), TEXT_LINES);
        fs::write(folder.join("odd.bin"), [0, 1, 2]).unwrap();
        for name in ["odd.bin", "missing", "."] {
            assert!(
                matches!(load(&folder.join(name)), Loaded::Look(Look::Nothing(_))),
                "{name}"
            );
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
