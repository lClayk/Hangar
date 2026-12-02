//! What background themes draw behind the window: a gradient or a picture, under a veil that keeps
//! the frame's text readable (`Tint::palette`). A picture decodes once, when its theme is picked,
//! and the window keeps that one texture until the theme changes. Nothing here animates, so a
//! backdrop costs nothing at rest.

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::{fs, mem};

use gpui_kit::*;
use image::imageops::FilterType;
use image::{DynamicImage, Frame, ImageFormat, RgbaImage};

use crate::theme::{blend, rgb};

/// A decoded picture. Decoding takes a moment, so a theme switch does it off the window's thread.
pub struct Picture {
    pub image: Arc<RenderImage>,
    /// An even sample of its colors, for its palette.
    pub colors: Vec<u32>,
    /// The custom picture's thumbnail, for the theme picker.
    thumb: Option<Arc<RenderImage>>,
}

pub enum Backdrop {
    /// Five colors, top to bottom.
    Gradient([u32; 5]),
    /// A picture and where its subject sits, 0 to 1 across and down.
    Image(Arc<RenderImage>, (f32, f32)),
}

/// Embeds assets/backgrounds/<name>.jpg for each name, and its thumbnail for the theme picker.
macro_rules! pictures {
    ($($name:literal),* $(,)?) => {
        fn bytes(name: &str) -> Option<&'static [u8]> {
            match name {
                $($name => Some(include_bytes!(concat!("../assets/backgrounds/", $name, ".jpg"))),)*
                _ => None,
            }
        }

        /// A built-in picture's thumbnail, served at backgrounds/thumbs/<name>.jpg.
        pub fn thumb(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("backgrounds/thumbs/", $name, ".jpg") => {
                    Some(include_bytes!(concat!("../assets/backgrounds/thumbs/", $name, ".jpg")))
                })*
                _ => None,
            }
        }
    };
}

pictures![
    "laurel",
    "aqueduct",
    "athena",
    "frieze",
    "temple",
    "colosseum",
    "nocturne",
    "redshift",
    "ultraviolet",
    "seal",
    "bridge",
    "liberty",
    "gorgon",
    "sun_temple",
    "great_wave",
    "haze_range",
    "joshua_tree",
    "dune",
    "breach",
    "grey_wolf",
    "bull_elk",
    "earthrise",
    "free_flight",
    "deep_space_dish",
    "saturn",
    "liftoff",
    "herakles",
    "jellyfish",
    "synth_grid",
    "circuit",
    "nebula",
    "aurora",
];

/// The file the custom picture is kept in, in the data folder.
const CUSTOM: &str = "background.jpg";
/// Custom pictures are scaled down to fit this on import; larger only costs memory.
const MAX: (u32, u32) = (2560, 1600);

#[derive(Default)]
struct Shown {
    backdrop: Option<(Backdrop, u32)>,
    /// Pictures replaced since the last frame, to free from the GPU.
    retired: Vec<Arc<RenderImage>>,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::default();
    /// The custom picture's thumbnail, made once per picture.
    static CUSTOM_THUMB: RefCell<Option<Arc<RenderImage>>> = const { RefCell::new(None) };
}

/// Shows `backdrop` under its veil (a palette color) from the next frame on.
pub fn show(backdrop: Option<(Backdrop, u32)>) {
    SHOWN.with_borrow_mut(|shown| {
        if let Some((Backdrop::Image(old, _), _)) = mem::replace(&mut shown.backdrop, backdrop) {
            shown.retired.push(old);
        }
    });
}

/// Decodes a built-in picture.
pub fn builtin(name: &str) -> Option<Picture> {
    let image = image::load_from_memory_with_format(bytes(name)?, ImageFormat::Jpeg).ok()?;
    Some(picture(image))
}

/// Decodes the custom picture kept as `name` in the data folder, and makes its thumbnail.
pub fn custom(name: &str) -> Option<Picture> {
    let image = image::open(hangar_core::custom_background(name)?).ok()?;
    let thumb = Some(render(image.thumbnail(256, 256).into_rgba8()));
    Some(Picture { thumb, ..picture(image) })
}

/// Keeps a decoded custom picture's thumbnail for `custom_thumb`; on the window's thread.
pub fn keep_thumb(picture: &Picture) {
    if picture.thumb.is_some() {
        CUSTOM_THUMB.set(picture.thumb.clone());
    }
}

/// The custom picture's thumbnail, decoding the picture the first time it is asked for.
pub fn custom_thumb(name: &str) -> Option<Arc<RenderImage>> {
    if let Some(thumb) = CUSTOM_THUMB.with_borrow(Clone::clone) {
        return Some(thumb);
    }
    let image = image::open(hangar_core::custom_background(name)?).ok()?;
    let thumb = render(image.thumbnail(256, 256).into_rgba8());
    CUSTOM_THUMB.set(Some(thumb.clone()));
    Some(thumb)
}

/// Keeps a copy of the picture at `source` in the data folder as the custom background, scaled
/// to fit `MAX`, and returns its file name for `Settings::background`. The next `custom` reads it.
pub fn import(source: &Path) -> Result<String, String> {
    let image = image::open(source).map_err(|_| "Hangar can't read that file as a picture.".to_string())?;
    let image = match image.width() > MAX.0 || image.height() > MAX.1 {
        true => image.resize(MAX.0, MAX.1, FilterType::Lanczos3),
        false => image,
    };
    let path = hangar_core::custom_background(CUSTOM).ok_or("Hangar has no data folder.")?;
    let saved = (|| {
        fs::create_dir_all(path.parent().ok_or_else(|| std::io::Error::other("no data folder"))?)?;
        let temp = path.with_extension("jpg.tmp");
        DynamicImage::ImageRgb8(image.into_rgb8())
            .save_with_format(&temp, ImageFormat::Jpeg)
            .map_err(std::io::Error::other)?;
        fs::rename(temp, &path)
    })();
    saved.map_err(|error| format!("Could not keep a copy of the picture: {error}"))?;
    CUSTOM_THUMB.set(None);
    Ok(CUSTOM.into())
}

/// A picture as GPUI draws it, with an even sample of about 4,000 of its colors.
fn picture(image: DynamicImage) -> Picture {
    let image = image.into_rgba8();
    let step = ((image.width() * image.height()) as f32 / 4096.).sqrt().max(1.) as usize;
    let colors = (0..image.height())
        .step_by(step)
        .flat_map(|y| (0..image.width()).step_by(step).map(move |x| (x, y)))
        .map(|(x, y)| {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            (r as u32) << 16 | (g as u32) << 8 | b as u32
        })
        .collect();
    Picture { image: render(image), colors, thumb: None }
}

/// GPUI draws BGRA.
fn render(mut image: RgbaImage) -> Arc<RenderImage> {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(image)]))
}

/// An even sample along a five stop gradient, for its palette.
pub fn gradient_colors(stops: [u32; 5]) -> Vec<u32> {
    (0..=64)
        .map(|step| {
            let at = step as f32 / 16.;
            let segment = (at as usize).min(3);
            blend(stops[segment], stops[segment + 1], at - segment as f32)
        })
        .collect()
}

/// Five stops top to bottom, as four stacked two-stop gradients blending in Oklab. Each overlaps
/// the next by a pixel, so no seam shows between them.
pub fn gradient(stops: [u32; 5]) -> Div {
    let mut column = div().flex().flex_col().overflow_hidden();
    for pair in stops.windows(2) {
        let fill = linear_gradient(180., linear_color_stop(rgb(pair[0]), 0.), linear_color_stop(rgb(pair[1]), 1.));
        column = column.child(div().flex_1().mb(px(-1.)).bg(fill.color_space(ColorSpace::Oklab)));
    }
    column
}

/// The backdrop and its veil, filling the window beneath everything else; none for solid themes.
/// A picture covers the window, cropped around its subject.
pub fn layer(window: &mut Window) -> Option<AnyElement> {
    SHOWN.with_borrow_mut(|shown| {
        for image in shown.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        let (backdrop, veil) = shown.backdrop.as_ref()?;
        let fill = match backdrop {
            Backdrop::Gradient(stops) => gradient(*stops).size_full().into_any_element(),
            Backdrop::Image(image, (across, down)) => {
                let view = window.viewport_size();
                let size = image.size(0);
                let (width, height) = (px(size.width.0 as f32), px(size.height.0 as f32));
                let scale = (view.width / width).max(view.height / height);
                let (width, height) = (width * scale, height * scale);
                img(image.clone())
                    .absolute()
                    .left((view.width - width) * *across)
                    .top((view.height - height) * *down)
                    .w(width)
                    .h(height)
                    .object_fit(ObjectFit::Fill)
                    .into_any_element()
            }
        };
        let veil = div().absolute().inset_0().bg(rgb(*veil));
        Some(div().absolute().inset_0().overflow_hidden().child(fill).child(veil).into_any_element())
    })
}
