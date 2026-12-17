//! Renders for agents: the bridge captures Studio's viewport (CaptureService) and posts it as
//! base64 RGBA; Hangar saves it as a PNG or JPEG in the data folder's `renders`, keeping the newest
//! few. A storyboard (bridge 21) posts several timed captures, which Hangar tiles into one image.
//! Hangar's app makes some images itself (a still of Studio's window, a video's storyboard), which
//! are saved the same way.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use hangar_control::{ImageFormat, RenderedImage, Storyboard};
use serde_json::Value;

/// Renders kept in the renders folder; older ones are deleted as new ones arrive.
const KEPT: usize = 20;
/// The largest side a bridge may send, and a storyboard may come to.
const MAX_SIDE: u32 = 4096;
/// JPEG quality when none is asked for.
const QUALITY: u8 = 90;
/// Black pixels between a storyboard's frames.
const GAP: u32 = 4;

/// One image: its size, RGBA pixels, label (a device's) and, in a storyboard, when it was taken, in
/// milliseconds after the first. An upload's are checked as they are read; a video's frames are
/// made here.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub label: Option<String>,
    pub at: u32,
}

/// Save a bridge's render upload as `<folder>/<name>.png` (or `.jpg`), then delete all but the
/// newest KEPT renders there. Bridge 18 posts `{"images": [{"width", "height", "rgba", "label"}]}`,
/// one per device; older bridges one image, `{"width", "height", "rgba"}`. Several images are
/// named `<name>-1`, `<name>-2`.
pub fn save(
    folder: &Path,
    name: &str,
    upload: &Value,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<Vec<RenderedImage>, String> {
    let images = images(upload)?;
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let saved = images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let name = if images.len() > 1 { format!("{name}-{}", index + 1) } else { name.to_string() };
            write(folder, &name, &frame(image)?, format, quality.unwrap_or(QUALITY))
        })
        .collect();
    prune(folder);
    saved
}

/// Save an image Hangar made itself (a still of Studio's window) as `<folder>/<name>.png` (or
/// `.jpg`), then delete all but the newest KEPT renders there.
pub fn save_frame(
    folder: &Path,
    name: &str,
    frame: &Frame,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<RenderedImage, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let saved = write(folder, name, frame, format, quality.unwrap_or(QUALITY));
    prune(folder);
    saved
}

/// Save a storyboard upload (bridge 21: images as `save` takes them, each with `at`, seconds after
/// the first) as one image `<folder>/<name>.png` (or `.jpg`): the frames in `columns(count)`
/// columns, left to right then top to bottom, with a black gap between them.
pub fn storyboard(
    folder: &Path,
    name: &str,
    upload: &Value,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<(RenderedImage, Storyboard), String> {
    let frames = images(upload)?.into_iter().map(frame).collect::<Result<Vec<_>, _>>()?;
    tile(folder, name, &frames, format, quality)
}

/// Tile `frames` (a storyboard's, or a video's) into one image `<folder>/<name>.png` (or `.jpg`), as
/// `storyboard` lays them out.
pub fn tile(
    folder: &Path,
    name: &str,
    frames: &[Frame],
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<(RenderedImage, Storyboard), String> {
    if frames.is_empty() || frames.iter().any(|frame| frame.rgba.len() != (frame.width * frame.height * 4) as usize) {
        return Err("A storyboard needs frames whose pixels match their size".into());
    }
    let columns = columns(frames.len());
    let rows = frames.len().div_ceil(columns) as u32;
    let cell_width = frames.iter().map(|frame| frame.width).max().unwrap_or(1);
    let cell_height = frames.iter().map(|frame| frame.height).max().unwrap_or(1);
    let width = cell_width * columns as u32 + GAP * (columns as u32 - 1);
    let height = cell_height * rows + GAP * (rows - 1);
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!("A {width}x{height} storyboard is too large; ask for a smaller width"));
    }
    let mut rgba = [0, 0, 0, 255].repeat((width * height) as usize);
    for (index, frame) in frames.iter().enumerate() {
        let x = (index % columns) as u32 * (cell_width + GAP);
        let y = (index / columns) as u32 * (cell_height + GAP);
        let line = (frame.width * 4) as usize;
        for row in 0..frame.height {
            let from = row as usize * line;
            let to = (((y + row) * width + x) * 4) as usize;
            rgba[to..to + line].copy_from_slice(&frame.rgba[from..from + line]);
        }
    }
    let same = frames.windows(2).all(|pair| pair[0].rgba == pair[1].rgba);
    let at = frames.iter().map(|frame| frame.at).collect();
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let tiled = Frame { width, height, rgba, label: None, at: 0 };
    let image = write(folder, name, &tiled, format, quality.unwrap_or(QUALITY));
    prune(folder);
    Ok((image?, Storyboard { columns: columns as u32, at, same }))
}

/// A storyboard's columns for `count` frames: as close to square as fits them, wider than tall.
pub fn columns(count: usize) -> usize {
    (1..=count.max(1)).find(|columns| columns * columns >= count).unwrap_or(1)
}

/// An upload's images: its `images`, or for bridges before 18 the upload itself.
fn images(upload: &Value) -> Result<Vec<&Value>, String> {
    match upload.get("images").and_then(Value::as_array) {
        Some(images) if !images.is_empty() => Ok(images.iter().collect()),
        Some(_) => Err("Studio sent a render without images".into()),
        None => Ok(vec![upload]),
    }
}

/// One image of an upload, refused when its size and pixels disagree. Untrusted: it came over the
/// bridge port.
fn frame(upload: &Value) -> Result<Frame, String> {
    let side = |key: &str| {
        let side = upload.get(key).and_then(Value::as_u64).filter(|side| (1..=MAX_SIDE as u64).contains(side));
        side.map(|side| side as u32).ok_or_else(|| format!("Studio sent a render without a valid {key}"))
    };
    let (width, height) = (side("width")?, side("height")?);
    let rgba = upload.get("rgba").and_then(Value::as_str).ok_or("Studio sent a render without pixels")?;
    let rgba =
        base64::engine::general_purpose::STANDARD.decode(rgba).map_err(|e| format!("Studio sent bad pixels: {e}"))?;
    if rgba.len() != (width * height * 4) as usize {
        return Err(format!("Studio sent {} bytes of pixels for a {width}x{height} render", rgba.len()));
    }
    let label = upload.get("label").and_then(Value::as_str).map(|label| label.chars().take(80).collect());
    let seconds = upload.get("at").and_then(Value::as_f64).filter(|at| at.is_finite() && *at >= 0.0);
    let at = seconds.map_or(0, |seconds| (seconds * 1000.0).round().min(f64::from(u32::MAX)) as u32);
    Ok(Frame { width, height, rgba, label, at })
}

fn write(folder: &Path, name: &str, frame: &Frame, format: ImageFormat, quality: u8) -> Result<RenderedImage, String> {
    let Frame { width, height, rgba, label, .. } = frame;
    let (width, height) = (*width, *height);
    let extension = match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
    };
    let path = folder.join(format!("{name}.{extension}"));
    let file = std::fs::File::create(&path).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    let writer = std::io::BufWriter::new(file);
    let written = match format {
        ImageFormat::Png => {
            let mut encoder = png::Encoder::new(writer, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().and_then(|mut writer| writer.write_image_data(rgba)).map_err(|e| e.to_string())
        }
        ImageFormat::Jpeg => {
            // JPEG has no alpha; Studio's viewport is opaque anyway.
            let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|[r, g, b, _]| [*r, *g, *b]).collect();
            image::codecs::jpeg::JpegEncoder::new_with_quality(writer, quality.clamp(1, 100))
                .encode(&rgb, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|e| e.to_string())
        }
    };
    written.map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    Ok(RenderedImage { path, width, height, label: label.clone() })
}

/// Delete all but the newest KEPT renders in `folder`.
fn prune(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut renders: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "png" || e == "jpg"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    renders.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (_, path) in renders.into_iter().skip(KEPT) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_render_upload_becomes_a_png_and_bad_ones_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let pixels = [255u8, 0, 0, 255, 0, 255, 0, 255];
        let rgba = base64::engine::general_purpose::STANDARD.encode(pixels);
        let saved = save(dir.path(), "door", &json!({"width": 2, "height": 1, "rgba": rgba}), ImageFormat::Png, None)
            .unwrap()
            .remove(0);
        assert_eq!((saved.width, saved.height), (2, 1));
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&saved.path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, pixels);

        let short = json!({"width": 2, "height": 2, "rgba": rgba});
        assert!(save(dir.path(), "short", &short, ImageFormat::Png, None).unwrap_err().contains("8 bytes"));
        let huge = json!({"width": 99999, "height": 1, "rgba": ""});
        assert!(save(dir.path(), "huge", &huge, ImageFormat::Png, None).is_err());
    }

    #[test]
    fn a_storyboard_tiles_its_frames_in_order_with_their_times() {
        let dir = tempfile::tempdir().unwrap();
        let shot = |color: u8, at: f64| {
            let rgba = base64::engine::general_purpose::STANDARD.encode([color, 0, 0, 255, color, 0, 0, 255]);
            json!({"width": 2, "height": 1, "rgba": rgba, "at": at})
        };
        let upload = json!({"images": [shot(10, 0.0), shot(20, 0.5), shot(30, 1.2504)]});
        let (image, board) = storyboard(dir.path(), "walk", &upload, ImageFormat::Png, None).unwrap();
        // Three frames take two columns and two rows, with a gap between them.
        assert_eq!((image.width, image.height, board.columns), (2 * 2 + GAP, 2 + GAP, 2));
        assert_eq!((board.at, board.same), (vec![0, 500, 1250], false));
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&image.path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        let pixel = |x: u32, y: u32| out[((y * image.width + x) * 4) as usize];
        assert_eq!((pixel(1, 0), pixel(2, 0), pixel(2 + GAP, 0), pixel(0, 1 + GAP)), (10, 0, 20, 30));

        let still = json!({"images": [shot(10, 0.0), shot(10, 1.0)]});
        assert!(storyboard(dir.path(), "still", &still, ImageFormat::Png, None).unwrap().1.same);
        assert_eq!([1, 2, 4, 9, 10].map(columns), [1, 2, 2, 3, 4]);
    }

    #[test]
    fn a_device_render_saves_each_image_with_its_label_and_jpeg_drops_alpha() {
        let dir = tempfile::tempdir().unwrap();
        let rgba = base64::engine::general_purpose::STANDARD.encode([10u8, 20, 30, 255]);
        let images = json!({"images": [{"width": 1, "height": 1, "rgba": rgba, "label": "Phone"},
            {"width": 1, "height": 1, "rgba": rgba}]});
        let saved = save(dir.path(), "view", &images, ImageFormat::Jpeg, Some(80)).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].label.as_deref(), Some("Phone"));
        assert!(saved[1].path.ends_with("view-2.jpg"));
        assert_eq!(&std::fs::read(&saved[0].path).unwrap()[..2], &[0xFF, 0xD8], "a JPEG");
    }
}
