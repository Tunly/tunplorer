//! The pages of a PDF, drawn by Windows and shown one below the other.

use std::collections::HashMap;
use std::ops::Range;
use std::os::windows::fs::MetadataExt as _;
use std::path::Path;
use std::sync::{Arc, mpsc};

use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, ElementExt as _};
use gpui_kit::*;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::WinRT::{BSOS_DEFAULT, CreateRandomAccessStreamOverStream};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, HRESULT};

/// The whole file is kept in memory. If it were kept open instead, it could
/// neither be renamed nor deleted while it is shown.
const LARGEST: u64 = 100 << 20;
/// Drawing without compression. The usual PNG takes longer.
const BMP: GUID = GUID::from_u128(0x69be8bb4_d66d_47c8_865a_ed1589433782);
/// Windows reports a missing password like this.
const WRONG_PASSWORD: HRESULT = HRESULT(0x8007_052B_u32 as i32);
/// Higher pictures are more than a graphics card takes.
const HIGHEST: f32 = 8192.;
/// Pages do not get wider than this, and have this much space around them.
const WIDEST: f32 = 900.;
const GAP: f32 = 12.;
/// Pages kept before and after those on the screen.
const NEAR: usize = 2;

/// A page, its width in pixels, and where the picture goes.
type Order = (u32, u32, mpsc::Sender<Option<RenderImage>>);

/// An open document. It has a thread of its own, which ends with it.
pub struct Pdf {
    /// Width and height.
    pages: Vec<(f32, f32)>,
    orders: mpsc::Sender<Order>,
}

impl Pdf {
    /// Blocks. The error is meant for the user.
    pub fn open(path: &Path) -> Result<Self, String> {
        let failed = |error: std::io::Error| {
            trf!(
                "The file cannot be read: {error}",
                "Die Datei lässt sich nicht lesen: {error}"
            )
        };
        if path.metadata().map_err(failed)?.file_size() > LARGEST {
            return Err(tr!(
                "This PDF is too large for the preview.",
                "Dieses PDF ist zu groß für die Vorschau."
            )
            .into());
        }
        let bytes = std::fs::read(path).map_err(failed)?;
        let (opened, is_open) = mpsc::channel();
        let (orders, ordered) = mpsc::channel::<Order>();
        std::thread::spawn(move || {
            // SAFETY: released on the same thread, after all of its objects.
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            match document(bytes) {
                Ok((document, pages)) => {
                    let _ = opened.send(Ok(pages));
                    for (page, width, done) in ordered {
                        let _ = done.send(draw(&document, page, width).ok().flatten());
                    }
                }
                Err(error) => {
                    let _ = opened.send(Err(error.code()));
                }
            }
            if com.is_ok() {
                // SAFETY: see above.
                unsafe { CoUninitialize() };
            }
        });
        match is_open.recv() {
            Ok(Ok(pages)) if !pages.is_empty() => Ok(Self { pages, orders }),
            Ok(Err(WRONG_PASSWORD)) => Err(tr!(
                "This PDF is protected by a password.",
                "Dieses PDF ist mit einem Passwort geschützt."
            )
            .into()),
            _ => Err(tr!(
                "This PDF cannot be shown.",
                "Dieses PDF lässt sich nicht anzeigen."
            )
            .into()),
        }
    }

    /// The picture is to be waited for in the background.
    fn draw(&self, page: usize, width: u32) -> mpsc::Receiver<Option<RenderImage>> {
        let (done, picture) = mpsc::channel();
        // Without the thread the picture never comes, which is noticed.
        let _ = self.orders.send((page as u32, width, done));
        picture
    }
}

fn document(bytes: Vec<u8>) -> windows::core::Result<(PdfDocument, Vec<(f32, f32)>)> {
    // SAFETY: it copies the bytes.
    let stream = unsafe { SHCreateMemStream(Some(&bytes)) };
    drop(bytes);
    let stream = stream.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: a valid stream.
    let stream: IRandomAccessStream =
        unsafe { CreateRandomAccessStreamOverStream(&stream, BSOS_DEFAULT)? };
    let document = PdfDocument::LoadFromStreamAsync(&stream)?.join()?;
    let pages = (0..document.PageCount()?).map(|page| {
        let size = document.GetPage(page)?.Size()?;
        Ok((size.Width.max(1.), size.Height.max(1.)))
    });
    let pages = pages.collect::<windows::core::Result<_>>()?;
    Ok((document, pages))
}

fn draw(
    document: &PdfDocument,
    page: u32,
    width: u32,
) -> windows::core::Result<Option<RenderImage>> {
    let page = document.GetPage(page)?;
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(width)?;
    options.SetBitmapEncoderId(BMP)?;
    options.SetIsIgnoringHighContrast(true)?;
    let picture = InMemoryRandomAccessStream::new()?;
    page.RenderWithOptionsToStreamAsync(&picture, &options)?
        .join()?;
    let mut bytes = vec![0; picture.Size()? as usize];
    let reader = DataReader::CreateDataReader(&picture.GetInputStreamAt(0)?)?;
    reader.LoadAsync(bytes.len() as u32)?.join()?;
    reader.ReadBytes(&mut bytes)?;
    Ok(from_bmp(&bytes))
}

/// Only as Windows writes it here: without compression, 24 or 32 bits.
fn from_bmp(bytes: &[u8]) -> Option<RenderImage> {
    let number = |at: usize| Some(i32::from_le_bytes(*bytes.get(at..)?.first_chunk()?));
    let start = usize::try_from(number(10)?).ok()?;
    let width = usize::try_from(number(18)?).ok()?;
    let rows = number(22)?;
    let height = rows.unsigned_abs() as usize;
    let depth = match number(28)? & 0xFFFF {
        24 => 3,
        32 => 4,
        _ => return None,
    };
    let row_bytes = (width * depth).next_multiple_of(4);
    let data = bytes.get(start..start.checked_add(row_bytes * height)?)?;
    let mut pixels = Vec::with_capacity(width * height * 4);
    let mut add = |row: &[u8]| {
        let row = row[..width * depth].chunks_exact(depth);
        // GPUI has the colors in the same order.
        pixels.extend(row.flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255]));
    };
    if row_bytes == 0 {
        return None;
    }
    if rows > 0 {
        data.chunks_exact(row_bytes).rev().for_each(&mut add);
    } else {
        data.chunks_exact(row_bytes).for_each(&mut add);
    }
    let picture = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
    Some(RenderImage::new(vec![image::Frame::new(picture)]))
}

/// Where each page is for the room there is.
#[derive(Default)]
struct Layout {
    room: Size<Pixels>,
    width: f32,
    /// Top and height of each page.
    pages: Vec<(f32, f32)>,
}

impl Layout {
    fn new(room: Size<Pixels>, pages: &[(f32, f32)]) -> Self {
        let width = (f32::from(room.width) - 2. * GAP).clamp(1., WIDEST);
        let mut top = GAP;
        let pages = pages.iter().map(|(page_width, page_height)| {
            let height = width * page_height / page_width;
            let place = (top, height);
            top += height + GAP;
            place
        });
        Self {
            room,
            width,
            pages: pages.collect(),
        }
    }

    fn height(&self) -> f32 {
        let last = self.pages.last();
        last.map_or(0., |(top, height)| top + height + GAP)
    }

    /// Pages at least partly on the screen.
    fn visible(&self, scrolled: f32) -> Range<usize> {
        let bottom = scrolled + f32::from(self.room.height);
        let first = self.pages.partition_point(|(top, h)| top + h <= scrolled);
        let end = self.pages.partition_point(|(top, _)| *top < bottom);
        first..end.max(first)
    }

    /// The page that takes the upper part of the screen.
    fn current(&self, scrolled: f32) -> usize {
        let at = scrolled + f32::from(self.room.height) / 3.;
        let after = self.pages.partition_point(|(top, _)| *top <= at);
        after.saturating_sub(1)
    }
}

pub struct PdfView {
    pdf: Pdf,
    layout: Layout,
    scroll: ScrollHandle,
    /// With their width in pixels. Without a picture if drawing failed.
    drawn: HashMap<usize, (u32, Option<Arc<RenderImage>>)>,
    /// One at a time, so that pages scrolled past are never drawn.
    drawing: Option<Task<()>>,
    _release: Subscription,
}

impl PdfView {
    pub fn new(pdf: Pdf, cx: &mut Context<Self>) -> Self {
        Self {
            pdf,
            layout: Layout::default(),
            scroll: ScrollHandle::new(),
            drawn: HashMap::new(),
            drawing: None,
            _release: cx.on_release(|this, cx| this.keep(0..0, cx)),
        }
    }

    #[cfg(test)]
    pub fn room(&self) -> Size<Pixels> {
        self.layout.room
    }

    fn scrolled(&self) -> f32 {
        -f32::from(self.scroll.offset().y)
    }

    /// The page being read, counted from 1, and how many there are.
    pub fn place(&self) -> (usize, usize) {
        let current = self.layout.current(self.scrolled());
        (current + 1, self.pdf.pages.len())
    }

    /// Stays at the same place when the width changes.
    fn fit(&mut self, room: Size<Pixels>, cx: &mut Context<Self>) {
        if room == self.layout.room {
            return;
        }
        let layout = Layout::new(room, &self.pdf.pages);
        let old = std::mem::replace(&mut self.layout, layout);
        if old.width > 0. && old.width != self.layout.width {
            let scrolled = self.scrolled();
            let page = old.current(scrolled);
            let ((old_top, _), (top, _)) = (old.pages[page], self.layout.pages[page]);
            let within = (scrolled - old_top) * self.layout.width / old.width;
            self.scroll.set_offset(point(px(0.), px(-(top + within))));
        }
        cx.notify();
    }

    /// Frees the graphics memory of all other pages.
    fn keep(&mut self, pages: Range<usize>, cx: &mut App) {
        self.drawn.retain(|page, (_, picture)| {
            let keep = pages.contains(page);
            if !keep && let Some(picture) = picture.take() {
                cx.drop_image(picture, None);
            }
            keep
        });
    }

    /// Orders the most urgent page that is missing.
    fn draw_next(&mut self, scale: f32, cx: &mut Context<Self>) {
        let count = self.pdf.pages.len();
        let visible = self.layout.visible(self.scrolled());
        let near = visible.start.saturating_sub(NEAR)..(visible.end + NEAR).min(count);
        self.keep(near.clone(), cx);
        if self.drawing.is_some() || visible.is_empty() {
            return;
        }
        let pixels = |page: usize| {
            let (width, height) = self.pdf.pages[page];
            (self.layout.width * scale)
                .min(HIGHEST * width / height)
                .max(1.) as u32
        };
        let after = visible.end..near.end;
        let before = near.start..visible.start;
        let mut urgent = visible.chain(after).chain(before.rev());
        let missing = |page: &usize| {
            self.drawn
                .get(page)
                .is_none_or(|(w, _)| *w != pixels(*page))
        };
        let Some(page) = urgent.find(missing) else {
            return;
        };
        let width = pixels(page);
        let picture = self.pdf.draw(page, width);
        self.drawing = Some(cx.spawn(async move |this, cx| {
            // Not woken by the thread of the document: GPUI's tasks may only
            // be woken by its own threads.
            let picture = cx
                .background_executor()
                .spawn(async move { picture.recv().ok().flatten().map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.drawing = None;
                let old = this.drawn.insert(page, (width, picture));
                if let Some((_, Some(old))) = old {
                    cx.drop_image(old, None);
                }
                cx.notify();
            });
        }));
    }
}

impl Render for PdfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.draw_next(window.scale_factor(), cx);
        let width = self.layout.width;
        let left = (f32::from(self.layout.room.width) - width) / 2.;
        let pages = self.layout.visible(self.scrolled()).map(|page| {
            let (top, height) = self.layout.pages[page];
            let picture = self
                .drawn
                .get(&page)
                .and_then(|(_, picture)| picture.clone());
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .h(px(height))
                .bg(white())
                .children(picture.map(|picture| img(picture).size_full()))
        });
        let view = cx.weak_entity();
        div()
            .relative()
            .size_full()
            .bg(cx.theme().secondary)
            .on_prepaint(move |bounds, _, cx| {
                let _ = view.update(cx, |this, cx| this.fit(bounds.size, cx));
            })
            .child(
                div()
                    .id("pages")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(px(self.layout.height()))
                            .children(pages),
                    ),
            )
            .vertical_scrollbar(&self.scroll)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Pages with a colored left half, each 100 wide and as high as given.
    pub fn sample(heights: &[u32]) -> Vec<u8> {
        let mut objects = vec!["<</Type/Catalog/Pages 2 0 R>>".to_owned()];
        let kids: Vec<_> = (0..heights.len())
            .map(|n| format!("{} 0 R", 3 + 2 * n))
            .collect();
        let (kids, count) = (kids.join(" "), heights.len());
        objects.push(format!("<</Type/Pages/Kids[{kids}]/Count {count}>>"));
        for (n, height) in heights.iter().enumerate() {
            let content = 4 + 2 * n;
            objects.push(format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 100 {height}]/Contents {content} 0 R>>"
            ));
            let draw = format!("1 0 0 rg 0 0 50 {height} re f");
            objects.push(format!(
                "<</Length {}>>stream\n{draw}\nendstream",
                draw.len()
            ));
        }
        let mut out = "%PDF-1.4\n".to_owned();
        let mut places = Vec::new();
        for (n, object) in objects.iter().enumerate() {
            places.push(out.len());
            out += &format!("{} 0 obj{object}endobj\n", n + 1);
        }
        let (table, size) = (out.len(), objects.len() + 1);
        out += &format!("xref\n0 {size}\n0000000000 65535 f \n");
        for place in places {
            out += &format!("{place:010} 00000 n \n");
        }
        out += &format!("trailer<</Size {size}/Root 1 0 R>>\nstartxref\n{table}\n%%EOF");
        out.into_bytes()
    }

    #[core::prelude::v1::test]
    fn draws_pages() {
        let folder = crate::change::temp_dir().join(format!("explorer-pdf-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("a.pdf");
        std::fs::write(&file, sample(&[200, 50])).unwrap();
        let pdf = Pdf::open(&file).unwrap();
        // The file is free again while it is shown.
        std::fs::rename(&file, folder.join("b.pdf")).unwrap();
        let shapes: Vec<_> = pdf.pages.iter().map(|(w, h)| h / w).collect();
        assert_eq!(shapes, [2., 0.5]);
        let picture = pdf.draw(0, 60).recv().unwrap().unwrap();
        let size = picture.size(0);
        assert_eq!((size.width.0, size.height.0), (60, 120));
        // Blue, green, red, opacity.
        let pixels = picture.as_bytes(0).unwrap().as_chunks::<4>().0;
        assert_eq!((pixels[10], pixels[50]), ([0, 0, 255, 255], [255; 4]));

        std::fs::write(&file, "%PDF-1.4 broken").unwrap();
        assert!(Pdf::open(&file).is_err());
        assert!(Pdf::open(&folder.join("missing.pdf")).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Times for the files in `EXPLORER_FOLDER`.
    #[core::prelude::v1::test]
    #[ignore]
    fn real_pdfs() {
        let folder = std::env::var_os("EXPLORER_FOLDER").unwrap();
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let start = std::time::Instant::now();
            let pdf = match Pdf::open(&path) {
                Ok(pdf) => pdf,
                Err(error) => {
                    println!("{}: {error}", path.display());
                    continue;
                }
            };
            let opened = start.elapsed().as_millis();
            let mut times = Vec::new();
            for page in (0..pdf.pages.len()).step_by(pdf.pages.len().div_ceil(30)) {
                let start = std::time::Instant::now();
                pdf.draw(page, 900).recv().unwrap().unwrap();
                times.push(start.elapsed().as_millis());
            }
            times.sort_unstable();
            let (middle, longest) = (times[times.len() / 2], times[times.len() - 1]);
            let pages = pdf.pages.len();
            println!(
                "{}: {pages} pages, open {opened} ms, page {middle} ms, longest {longest} ms",
                path.display()
            );
        }
    }

    #[core::prelude::v1::test]
    fn knows_what_is_visible() {
        let room = size(px(124.), px(150.));
        // Tops at 12, 224, 286, 498.
        let layout = Layout::new(room, &[(1., 2.), (2., 1.), (1., 2.), (1., 1.)]);
        assert_eq!((layout.width, layout.height()), (100., 610.));
        assert_eq!(layout.visible(0.), 0..1);
        assert_eq!(layout.visible(100.), 0..2);
        assert_eq!(layout.visible(212.), 1..3);
        assert_eq!(layout.visible(460.), 2..4);
        assert_eq!(
            [0., 180., 240., 460.].map(|at| layout.current(at)),
            [0, 1, 2, 3]
        );
        let wide = Layout::new(size(px(3000.), px(10.)), &[(1., 1.)]);
        assert_eq!(wide.width, WIDEST);
        // Not laid out yet.
        assert!(Layout::default().visible(0.).is_empty());
        assert_eq!(Layout::default().current(0.), 0);
    }
}
