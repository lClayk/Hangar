//! What background themes draw behind the window: a gradient or a picture, under a veil that keeps
//! the frame's text readable (`Tint::palette`). A picture decodes once, when its theme is picked,
//! and the window keeps that one texture until the theme changes. Nothing here animates, so a
//! backdrop costs nothing at rest.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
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
}

pub enum Backdrop {
    /// Five colors, top to bottom.
    Gradient([u32; 5]),
    Image(Arc<RenderImage>),
}

/// Pictures are scaled down to fit this on import; larger only costs memory.
const MAX: (u32, u32) = (2560, 1600);

#[derive(Default)]
struct Shown {
    backdrop: Option<(Backdrop, u32)>,
    /// Pictures replaced since the last frame, to free from the GPU.
    retired: Vec<Arc<RenderImage>>,
}

thread_local! {
    static SHOWN: RefCell<Shown> = RefCell::default();
    /// Pictures' thumbnails, made once per window; None while one is being made, or when its
    /// picture can't be read.
    static THUMBS: RefCell<HashMap<Thumb, Option<Arc<RenderImage>>>> = RefCell::default();
}

/// Shows `backdrop` under its veil (a palette color) from the next frame on.
pub fn show(backdrop: Option<(Backdrop, u32)>) {
    SHOWN.with_borrow_mut(|shown| {
        if let Some((Backdrop::Image(old), _)) = mem::replace(&mut shown.backdrop, backdrop) {
            shown.retired.push(old);
        }
    });
}

/// Decodes the picture kept as `name` in the data folder.
pub fn custom(name: &str) -> Option<Picture> {
    Some(picture(image::open(hangar_core::custom_background(name)?).ok()?))
}

/// The halftone themes' pictures, built into the app.
fn builtin_bytes(name: &str) -> Option<&'static [u8]> {
    macro_rules! halftones {
        ($($name:literal),*) => {
            match name {
                $($name => Some(include_bytes!(concat!("../assets/halftone/", $name, ".jpg")).as_slice()),)*
                _ => None,
            }
        };
    }
    halftones!("paris", "great-wall", "rome", "liberty", "fuji", "london", "dubai", "berlin")
}

/// Decodes the built-in picture `name` (see `Look::Halftone`).
pub fn builtin(name: &str) -> Option<Picture> {
    Some(picture(decode_builtin(name)?))
}

fn decode_builtin(name: &str) -> Option<DynamicImage> {
    image::load_from_memory_with_format(builtin_bytes(name)?, ImageFormat::Jpeg).ok()
}

/// A picture a tile shows a thumbnail of.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Thumb {
    /// One of the user's saved pictures, by file name.
    Saved(String),
    /// A built-in picture, by name.
    Builtin(&'static str),
}

/// A picture's thumbnail. The first call makes it off the window's thread and redraws then.
pub fn thumb<T: 'static>(of: Thumb, cx: &mut Context<T>) -> Option<Arc<RenderImage>> {
    if let Some(thumb) = THUMBS.with_borrow(|thumbs| thumbs.get(&of).cloned()) {
        return thumb;
    }
    THUMBS.with_borrow_mut(|thumbs| thumbs.insert(of.clone(), None));
    cx.spawn(async move |this, cx| {
        let wanted = of.clone();
        let made = cx.background_spawn(async move {
            let image = match wanted {
                Thumb::Saved(file) => image::open(hangar_core::custom_background(&file)?).ok()?,
                Thumb::Builtin(name) => decode_builtin(name)?,
            };
            Some(render(image.thumbnail(256, 256).into_rgba8()))
        });
        let made = made.await;
        THUMBS.with_borrow_mut(|thumbs| thumbs.insert(of, made));
        this.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
    None
}

/// Keeps a copy of the picture at `source` in the data folder, scaled to fit `MAX`, and returns
/// its file name for `Settings::pictures`.
pub fn import(source: &Path) -> Result<String, String> {
    let image = image::open(source).map_err(|_| "Hangar can't read that file as a picture.".to_string())?;
    let image = match image.width() > MAX.0 || image.height() > MAX.1 {
        true => image.resize(MAX.0, MAX.1, FilterType::Lanczos3),
        false => image,
    };
    let taken = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("background-{taken}.jpg");
    let path = hangar_core::custom_background(&name).ok_or("Hangar has no data folder.")?;
    let saved = (|| {
        fs::create_dir_all(path.parent().ok_or_else(|| std::io::Error::other("no data folder"))?)?;
        let temp = path.with_extension("jpg.tmp");
        DynamicImage::ImageRgb8(image.into_rgb8())
            .save_with_format(&temp, ImageFormat::Jpeg)
            .map_err(std::io::Error::other)?;
        fs::rename(temp, &path)
    })();
    saved.map_err(|error| format!("Could not keep a copy of the picture: {error}"))?;
    Ok(name)
}

/// Keeps a copy of the picture at `source` in the data folder as a game's icon, cropped square
/// around its middle and scaled to 128 pixels, and returns its file name for `Workspace::icon`.
pub fn import_icon(source: &Path) -> Result<String, String> {
    let image = image::open(source).map_err(|_| "Hangar can't read that file as a picture.".to_string())?;
    let side = image.width().min(image.height());
    let square = image.crop_imm((image.width() - side) / 2, (image.height() - side) / 2, side, side);
    let icon = square.resize_exact(128, 128, FilterType::Lanczos3);
    let taken = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let name = format!("icon-{taken}.png");
    let path = hangar_core::custom_background(&name).ok_or("Hangar has no data folder.")?;
    let saved = (|| {
        fs::create_dir_all(path.parent().ok_or_else(|| std::io::Error::other("no data folder"))?)?;
        let temp = path.with_extension("png.tmp");
        icon.save_with_format(&temp, ImageFormat::Png).map_err(std::io::Error::other)?;
        fs::rename(temp, &path)
    })();
    saved.map_err(|error| format!("Could not keep a copy of the picture: {error}"))?;
    Ok(name)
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
    Picture { image: render(image), colors }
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
/// A picture covers the window, cropped around its middle.
pub fn layer(window: &mut Window) -> Option<AnyElement> {
    SHOWN.with_borrow_mut(|shown| {
        for image in shown.retired.drain(..) {
            let _ = window.drop_image(image);
        }
        let (backdrop, veil) = shown.backdrop.as_ref()?;
        let fill = match backdrop {
            Backdrop::Gradient(stops) => gradient(*stops).size_full().into_any_element(),
            Backdrop::Image(image) => img(image.clone()).size_full().object_fit(ObjectFit::Cover).into_any_element(),
        };
        let veil = div().absolute().inset_0().bg(rgb(*veil));
        Some(div().absolute().inset_0().overflow_hidden().child(fill).child(veil).into_any_element())
    })
}
