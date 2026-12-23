//! Icons for types of files, from the Material Icon Theme.
//!
//! `tools/file-icons.py` packs them into one file. They are drawn when first
//! needed, in the size in which they are shown, so that small ones stay sharp.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use serde::Deserialize;

type Names = HashMap<String, String>;

#[derive(Deserialize)]
struct Set {
    /// Icon -> SVG.
    icons: Names,
    /// Icon of all other files.
    other: String,
    /// File endings, some with a dot within like `test.ts`, -> icon.
    endings: Names,
    /// Whole file names -> icon.
    names: Names,
    /// Other icons for the light mode.
    light_endings: Names,
    light_names: Names,
}

static SET: LazyLock<Set> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../assets/file-icons.json")).expect("checked by a test")
});

/// Which icon a file gets. The longest known ending counts.
fn icon_of(name: &str, dark: bool) -> &'static str {
    let set = &*SET;
    let name = name.to_lowercase();
    let find = |icons: &'static Names, light: &'static Names, key: &str| {
        let light = light.get(key).filter(|_| !dark);
        light.or_else(|| icons.get(key))
    };
    find(&set.names, &set.light_names, &name)
        .or_else(|| {
            name.match_indices('.')
                .find_map(|(dot, _)| find(&set.endings, &set.light_endings, &name[dot + 1..]))
        })
        .unwrap_or(&set.other)
}

/// Few enough to be kept for good.
#[derive(Default)]
struct Drawn(HashMap<(&'static str, i32), Option<Arc<RenderImage>>>);

impl Global for Drawn {}

/// The icon for a file name, `pixels` wide and high.
pub fn get(name: &str, pixels: i32, cx: &mut App) -> Option<Arc<RenderImage>> {
    let icon = icon_of(name, cx.theme().is_dark());
    if let Some(drawn) = cx.default_global::<Drawn>().0.get(&(icon, pixels)) {
        return drawn.clone();
    }
    let drawn = draw(icon, pixels, &cx.svg_renderer());
    let all = &mut cx.default_global::<Drawn>().0;
    all.insert((icon, pixels), drawn.clone());
    drawn
}

fn draw(icon: &str, pixels: i32, renderer: &SvgRenderer) -> Option<Arc<RenderImage>> {
    let svg = renderer.parse_svg(SET.icons.get(icon)?.as_bytes()).ok()?;
    let side = DevicePixels(pixels);
    let size = SvgSize::ExactSize(size(side, side));
    renderer.render_parsed(&svg, size).ok()
}

#[cfg(test)]
mod tests {
    use super::{SET, draw, icon_of};
    use gpui_kit::SvgRenderer;
    use std::sync::Arc;

    #[test]
    fn finds_the_icon_for_a_name() {
        for (name, icon) in [
            ("a.cs", "csharp"),
            ("GRÖSSE.PNG", "image"),
            ("package.json", "nodejs"),
            ("other.json", "json"),
            ("a.b.zip", "zip"),
            ("Player.prefab", "unity"),
            ("car.ydr", "3d"),
            (".gitignore", "git"),
            ("no ending", "file"),
            ("a.unknown-ending", "file"),
            ("", "file"),
            ("dot.", "file"),
        ] {
            assert_eq!(icon_of(name, true), icon, "{name}");
        }
        assert_eq!(icon_of("a.toml", false), "toml_light");
        assert_eq!(icon_of("a.cs", false), "csharp");
    }

    #[test]
    fn all_icons_can_be_drawn() {
        let set = &*SET;
        let renderer = SvgRenderer::new(Arc::new(()));
        let all = [
            &set.names,
            &set.endings,
            &set.light_names,
            &set.light_endings,
        ];
        let used = all.iter().flat_map(|names| names.values());
        for icon in used.chain([&set.other]) {
            assert!(set.icons.contains_key(icon), "{icon} is missing");
        }
        for icon in set.icons.keys() {
            let picture = draw(icon, 16, &renderer).unwrap_or_else(|| panic!("{icon}"));
            let size = picture.size(0);
            assert_eq!((size.width.0, size.height.0), (16, 16), "{icon}");
            let bytes = picture.as_bytes(0).unwrap();
            assert!(bytes.chunks(4).any(|pixel| pixel[3] > 100), "{icon}");
        }
    }
}
