//! Small pictures of files, loaded in the background and kept for a while.
//! Windows stores them on disk for good, so getting them again is quick.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::windows::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::*;
use windows::Win32::Foundation::SIZE;
use windows::Win32::UI::Shell::{
    SIIGBF_ICONONLY, SIIGBF_INCACHEONLY, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};

use crate::icons;
use crate::preview::{ONLY_IN_CLOUD, shell_picture};

/// Memory for pictures.
const LIMIT: usize = 64 << 20;
/// What a file costs that has no picture, roughly.
const ENTRY: usize = 300;
/// More hardly help, see the measurements in the requirements.
const AT_ONCE: usize = 4;
/// More rows than any screen shows.
const ON_SCREEN: usize = 150;

#[derive(Clone)]
pub enum Thumb {
    Picture(Arc<RenderImage>),
    /// Getting a picture would download the file.
    Cloud,
    Nothing,
}

/// Loads a picture that fits into a size in pixels. Blocks. Tests put in their
/// own.
#[derive(Clone)]
pub struct PictureSource(Arc<LoadPicture>);

type LoadPicture = dyn Fn(&Path, Size<i32>) -> Thumb + Send + Sync;

impl Global for PictureSource {}

impl PictureSource {
    pub fn new(load: impl Fn(&Path, Size<i32>) -> Thumb + Send + Sync + 'static) -> Self {
        Self(Arc::new(load))
    }

    pub fn windows() -> Self {
        Self::new(load)
    }
}

fn load(path: &Path, room: Size<i32>) -> Thumb {
    let Ok(about) = path.symlink_metadata() else {
        return Thumb::Nothing;
    };
    let in_cloud = about.file_attributes() & ONLY_IN_CLOUD != 0;
    let own_icon = icons::has_own(path);
    if own_icon && in_cloud {
        return Thumb::Cloud;
    }
    let mut how = SIIGBF_RESIZETOFIT;
    how |= if own_icon {
        SIIGBF_ICONONLY
    } else {
        SIIGBF_THUMBNAILONLY
    };
    if in_cloud {
        how |= SIIGBF_INCACHEONLY;
    }
    let size = SIZE {
        cx: room.width,
        cy: room.height,
    };
    let picture = crate::shell::with_com(|| {
        if own_icon && !icons::is_near(path) {
            return None;
        }
        // SAFETY: COM is set up.
        unsafe { shell_picture(path, size, how) }
    });
    match picture {
        Some(picture) => Thumb::Picture(Arc::new(picture)),
        None if in_cloud => Thumb::Cloud,
        None => Thumb::Nothing,
    }
}

/// A file as it is now. After a change it gets a new picture.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Wanted {
    pub path: PathBuf,
    pub modified: u64,
    pub bytes: Option<u64>,
    /// Room for the picture in pixels.
    pub room: Size<i32>,
}

struct Kept {
    thumb: Thumb,
    /// When it was last on the screen.
    used: u64,
}

impl Kept {
    fn memory(&self) -> usize {
        let pixels = match &self.thumb {
            Thumb::Picture(picture) => picture.as_bytes(0).map_or(0, <[u8]>::len),
            _ => 0,
        };
        ENTRY + pixels
    }
}

/// The pictures of all tabs of a window.
pub struct Thumbs {
    kept: HashMap<Wanted, Kept>,
    memory: usize,
    limit: usize,
    now: u64,
    /// What is still missing in each view, the most urgent first. The view
    /// drawn last comes last.
    missing: Vec<(EntityId, VecDeque<Wanted>)>,
    loading: HashSet<Wanted>,
}

impl Thumbs {
    pub fn new() -> Self {
        Self {
            kept: HashMap::new(),
            memory: 0,
            limit: LIMIT,
            now: 0,
            missing: Vec::new(),
            loading: HashSet::new(),
        }
    }

    /// `None` until it is loaded.
    pub fn get(&mut self, wanted: &Wanted) -> Option<Thumb> {
        self.now += 1;
        let kept = self.kept.get_mut(wanted)?;
        kept.used = self.now;
        Some(kept.thumb.clone())
    }

    /// Loads these for a view, in this order, in place of what it asked for
    /// before. Known ones are left out.
    pub fn load(
        &mut self,
        view: EntityId,
        wanted: impl IntoIterator<Item = Wanted>,
        cx: &mut Context<Self>,
    ) {
        self.forget(view);
        let missing: VecDeque<_> = wanted
            .into_iter()
            .filter(|wanted| !self.kept.contains_key(wanted) && !self.loading.contains(wanted))
            .collect();
        if !missing.is_empty() {
            self.missing.push((view, missing));
            self.start(cx);
        }
    }

    /// A picture for a view that asks one by one while it is drawn. The one
    /// asked for last comes first.
    pub fn get_or_load(
        &mut self,
        view: EntityId,
        wanted: Wanted,
        cx: &mut Context<Self>,
    ) -> Option<Thumb> {
        if let Some(known) = self.get(&wanted) {
            return Some(known);
        }
        if !self.loading.contains(&wanted) {
            let place = self.missing.iter().position(|(other, _)| *other == view);
            let mut missing = place.map_or_else(VecDeque::new, |at| self.missing.remove(at).1);
            missing.retain(|other| *other != wanted);
            missing.push_front(wanted);
            // Others were scrolled past.
            missing.truncate(ON_SCREEN);
            self.missing.push((view, missing));
            self.start(cx);
        }
        None
    }

    /// For views that are gone.
    pub fn forget(&mut self, view: EntityId) {
        self.missing.retain(|(other, _)| *other != view);
    }

    pub fn is_idle(&self) -> bool {
        self.missing.is_empty() && self.loading.is_empty()
    }

    pub fn count(&self) -> usize {
        let pictures = self.kept.values();
        pictures
            .filter(|kept| matches!(kept.thumb, Thumb::Picture(_)))
            .count()
    }

    fn next(&mut self) -> Option<Wanted> {
        loop {
            let (_, missing) = self.missing.last_mut()?;
            match missing.pop_front() {
                None => {
                    self.missing.pop();
                }
                // Two views may show the same folder.
                Some(next) if self.kept.contains_key(&next) || self.loading.contains(&next) => {}
                next => return next,
            }
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        while self.loading.len() < AT_ONCE {
            let Some(next) = self.next() else {
                return;
            };
            self.loading.insert(next.clone());
            let PictureSource(source) = cx.global::<PictureSource>().clone();
            let (path, room) = (next.path.clone(), next.room);
            let work = cx
                .background_executor()
                .spawn(async move { source(&path, room) });
            cx.spawn(async move |this, cx| {
                let thumb = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.loading.remove(&next);
                    this.keep(next, thumb, cx);
                    this.start(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn keep(&mut self, wanted: Wanted, thumb: Thumb, cx: &mut App) {
        self.now += 1;
        let used = self.now;
        let kept = Kept { thumb, used };
        self.memory += kept.memory();
        self.kept.insert(wanted, kept);
        if self.memory <= self.limit {
            return;
        }
        // Some more than necessary, so that this does not happen every time.
        let mut oldest: Vec<_> = self.kept.iter().map(|(w, k)| (k.used, w.clone())).collect();
        oldest.sort_unstable_by_key(|(used, _)| *used);
        for (_, wanted) in oldest {
            if self.memory <= self.limit / 10 * 9 {
                break;
            }
            self.remove(&wanted, cx);
        }
    }

    fn remove(&mut self, wanted: &Wanted, cx: &mut App) {
        if let Some(kept) = self.kept.remove(wanted) {
            self.memory -= kept.memory();
            // Frees the graphics memory as well.
            if let Thumb::Picture(picture) = kept.thumb {
                cx.drop_image(picture, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ENTRY, LIMIT, PictureSource, Thumb, Thumbs, Wanted, load};
    use gpui_kit::{AppContext as _, EntityId, RenderImage, TestAppContext, size};
    use std::fs;
    use std::sync::{Arc, Mutex};

    fn picture(width: u32) -> Thumb {
        let pixels = image::RgbaImage::new(width, 1);
        Thumb::Picture(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
    }

    fn wanted(number: usize) -> Wanted {
        Wanted {
            path: number.to_string().into(),
            modified: 0,
            bytes: None,
            room: size(1, 1),
        }
    }

    #[gpui_kit::test]
    fn loads_what_is_seen_and_forgets_the_oldest(cx: &mut TestAppContext) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        cx.update(|cx| {
            cx.set_global(PictureSource::new(move |path, _| {
                let number: usize = path.to_str().unwrap().parse().unwrap();
                log.lock().unwrap().push(number);
                if number == 3 {
                    Thumb::Nothing
                } else {
                    picture(100)
                }
            }));
        });
        let asked = || {
            let mut asked = std::mem::take(&mut *asked.lock().unwrap());
            asked.sort_unstable();
            asked
        };
        let thumbs = cx.new(|_| Thumbs::new());
        let (one, other) = (EntityId::from(1), EntityId::from(2));
        // Scrolled on before loading got far: only four had been started.
        thumbs.update(cx, |thumbs, cx| {
            thumbs.load(one, (0..50).map(wanted), cx);
            thumbs.load(one, (100..110).map(wanted), cx);
            thumbs.load(other, (105..107).map(wanted), cx);
        });
        cx.run_until_parked();
        let expected: Vec<_> = (0..4).chain(100..110).collect();
        assert_eq!(asked(), expected, "each once");
        thumbs.update(cx, |thumbs, cx| {
            assert!(thumbs.is_idle());
            assert!(matches!(thumbs.get(&wanted(3)), Some(Thumb::Nothing)));
            assert!(thumbs.get(&wanted(4)).is_none());
            thumbs.load(one, [3, 105].map(wanted), cx);
            // A changed file.
            let changed = Wanted {
                modified: 1,
                ..wanted(105)
            };
            thumbs.load(one, [changed], cx);
        });
        cx.run_until_parked();
        assert_eq!(asked(), [105]);

        // Room for ten.
        thumbs.update(cx, |thumbs, _| {
            thumbs.limit = 10 * (400 + ENTRY);
            thumbs.get(&wanted(0)); // Just seen.
        });
        thumbs.update(cx, |thumbs, cx| thumbs.load(one, [wanted(200)], cx));
        cx.run_until_parked();
        thumbs.update(cx, |thumbs, _| {
            assert!(thumbs.memory <= thumbs.limit);
            assert_eq!(thumbs.count(), 8, "and the one without a picture");
            let sum: usize = thumbs.kept.values().map(|kept| kept.memory()).sum();
            assert_eq!(sum, thumbs.memory);
            assert!(thumbs.get(&wanted(0)).is_some() && thumbs.get(&wanted(200)).is_some());
            assert!(thumbs.get(&wanted(1)).is_none());
        });
        assert_eq!(LIMIT, 64 * 1024 * 1024);
    }

    #[gpui_kit::test]
    fn loads_one_by_one(cx: &mut TestAppContext) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        cx.update(|cx| {
            cx.set_global(PictureSource::new(move |path, _| {
                log.lock().unwrap().push(path.to_owned());
                picture(1)
            }));
        });
        let thumbs = cx.new(|_| Thumbs::new());
        let view = EntityId::from(1);
        for _ in 0..2 {
            thumbs.update(cx, |thumbs, cx| {
                for number in 0..300 {
                    let known = thumbs.get_or_load(view, wanted(number), cx);
                    assert!(known.is_none());
                }
            });
        }
        cx.run_until_parked();
        let count = asked.lock().unwrap().len();
        assert_eq!(count, super::ON_SCREEN + 4, "four had been started");
        thumbs.update(cx, |thumbs, cx| {
            assert!(thumbs.get_or_load(view, wanted(299), cx).is_some());
            assert!(thumbs.is_idle());
        });
    }

    #[core::prelude::v1::test]
    fn asks_windows() {
        let folder =
            crate::change::temp_dir().join(format!("explorer-thumb-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        // 400 x 200 pixels, 24 bits.
        let mut bitmap = b"BM\x36\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        for number in [400u32, 200, 0x18_0001, 0, 240_000, 0, 0, 0, 0] {
            bitmap.extend(number.to_le_bytes());
        }
        bitmap.resize(54 + 240_000, 200);
        fs::write(folder.join("a.bmp"), &bitmap).unwrap();
        fs::write(folder.join("a.lnk"), &bitmap).unwrap();
        fs::write(folder.join("a.xyz"), "x").unwrap();
        let load = |name: &str| load(&folder.join(name), size(160, 120));
        let Thumb::Picture(picture) = load("a.bmp") else {
            panic!("no picture");
        };
        let size = picture.size(0);
        assert_eq!((size.width.0, size.height.0), (160, 80));
        // A program has an icon, with transparent corners.
        let program = std::path::Path::new(r"C:\Windows\regedit.exe");
        let Thumb::Picture(icon) = super::load(program, gpui_kit::size(16, 16)) else {
            panic!("no icon");
        };
        assert_eq!(icon.size(0).width.0, 16);
        let pixels = icon.as_bytes(0).unwrap().as_chunks::<4>().0;
        assert!(pixels.iter().any(|p| p[3] == 0) && pixels.iter().any(|p| p[3] == 255));
        for name in ["a.lnk", "a.xyz", "missing"] {
            assert!(matches!(load(name), Thumb::Nothing), "{name}");
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
