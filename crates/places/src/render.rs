//! Renders for agents: the bridge captures Studio's viewport (CaptureService) and posts it as
//! base64 RGBA; Hangar saves it as a PNG in the data folder's `renders`, keeping the newest few.

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde_json::Value;

/// Renders kept in the renders folder; older ones are deleted as new ones arrive.
const KEPT: usize = 20;
/// The largest side a bridge may send.
const MAX_SIDE: u32 = 4096;

/// A saved render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Save a bridge's render upload (`{"width", "height", "rgba"}`) as `<folder>/<name>.png`, then
/// delete all but the newest KEPT renders there.
pub fn save(folder: &Path, name: &str, upload: &Value) -> Result<Rendered, String> {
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
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let path = folder.join(format!("{name}.png"));
    let file = std::fs::File::create(&path).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&rgba))
        .map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    prune(folder);
    Ok(Rendered { path, width, height })
}

/// Delete all but the newest KEPT PNGs in `folder`.
fn prune(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut renders: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "png"))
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
        let saved = save(dir.path(), "door", &json!({"width": 2, "height": 1, "rgba": rgba})).unwrap();
        assert_eq!((saved.width, saved.height), (2, 1));
        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&saved.path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut out = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut out).unwrap();
        assert_eq!(out, pixels);

        let short = json!({"width": 2, "height": 2, "rgba": rgba});
        assert!(save(dir.path(), "short", &short).unwrap_err().contains("8 bytes"));
        assert!(save(dir.path(), "huge", &json!({"width": 99999, "height": 1, "rgba": ""})).is_err());
    }
}
