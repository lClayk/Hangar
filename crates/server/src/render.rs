//! Renders for agents: the bridge captures Studio's viewport (CaptureService) and posts it as
//! base64 RGBA; Hangar saves it as a PNG or JPEG in the data folder's `renders`, keeping the newest
//! few.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use hangar_control::{ImageFormat, RenderedImage};
use serde_json::Value;

/// Renders kept in the renders folder; older ones are deleted as new ones arrive.
const KEPT: usize = 20;
/// The largest side a bridge may send.
const MAX_SIDE: u32 = 4096;
/// JPEG quality when none is asked for.
const QUALITY: u8 = 90;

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
    let images = match upload.get("images").and_then(Value::as_array) {
        Some(images) if !images.is_empty() => images.iter().collect(),
        Some(_) => return Err("Studio sent a render without images".into()),
        None => vec![upload],
    };
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let saved = images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let name = if images.len() > 1 { format!("{name}-{}", index + 1) } else { name.to_string() };
            save_one(folder, &name, image, format, quality.unwrap_or(QUALITY))
        })
        .collect();
    prune(folder);
    saved
}

fn save_one(
    folder: &Path,
    name: &str,
    upload: &Value,
    format: ImageFormat,
    quality: u8,
) -> Result<RenderedImage, String> {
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
            encoder.write_header().and_then(|mut writer| writer.write_image_data(&rgba)).map_err(|e| e.to_string())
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
    Ok(RenderedImage { path, width, height, label })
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
