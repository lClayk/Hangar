//! What the Inbox shows of a file an agent asks to upload: its size, an image's or video's pixels
//! and a sound's or video's length, read from the file's header when the agent asks. Formats whose
//! length needs decoding (mp3, ogg) show none.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use hangar_core::{Upload, UploadKind};

/// The most of an mp4's `moov` box read for its length and pixels; it is usually a few KB.
const MOOV_MAX: u64 = 16 << 20;

/// A file's pixels and length in ms, as far as its header says.
type Facts = (Option<(u32, u32)>, Option<u64>);

/// `path` as it is now, for an approval to preview; None when it can't be read.
pub fn read(path: &Path, kind: UploadKind) -> Option<Upload> {
    let (size, modified) = Upload::stamp(path)?;
    let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let (pixels, length_ms) = match (kind, extension.as_str()) {
        (UploadKind::Image, _) => (image::image_dimensions(path).ok(), None),
        (UploadKind::Audio, "wav") => (None, read_head(path, 1 << 16).and_then(|head| wav_length(&head))),
        (UploadKind::Audio, "flac") => (None, read_head(path, 64).and_then(|head| flac_length(&head))),
        (UploadKind::Video, "mp4" | "mov") => mp4_facts(path).unwrap_or_default(),
        _ => (None, None),
    };
    Some(Upload { path: path.to_path_buf(), kind, size, modified, pixels, length_ms, to: None })
}

fn read_head(path: &Path, len: u64) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    File::open(path).ok()?.take(len).read_to_end(&mut head).ok()?;
    Some(head)
}

fn u32_be(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_be(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// A WAV's length: its `data` chunk's size over the byte rate in its `fmt ` chunk.
fn wav_length(head: &[u8]) -> Option<u64> {
    if head.get(0..4)? != b"RIFF" || head.get(8..12)? != b"WAVE" {
        return None;
    }
    let (mut at, mut byte_rate) = (12, None);
    while at + 8 <= head.len() {
        let size = u32_le(head, at + 4)? as usize;
        match head.get(at..at + 4)? {
            b"fmt " => byte_rate = Some(u32_le(head, at + 16)?),
            b"data" => return Some(size as u64 * 1000 / u64::from(byte_rate?.max(1))),
            _ => {}
        }
        at += 8 + size + size % 2;
    }
    None
}

/// A FLAC's length, from the sample rate and sample count in its STREAMINFO block.
fn flac_length(head: &[u8]) -> Option<u64> {
    if head.get(0..4)? != b"fLaC" {
        return None;
    }
    let info = head.get(8..8 + 18)?;
    let rate = (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let samples = (u64::from(info[13] & 0x0f) << 32) | u64::from(u32_be(info, 14)?);
    (rate > 0 && samples > 0).then(|| samples * 1000 / u64::from(rate))
}

/// An mp4's or mov's pixels and length, from its `moov` box: the length in `mvhd`, the pixels in
/// the first track header with a picture.
fn mp4_facts(path: &Path) -> Option<Facts> {
    let mut file = File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let mut at = 0;
    // Top-level boxes, skipped over until `moov`, which may come after the media.
    while end.saturating_sub(at) >= 8 {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut header = [0; 16];
        file.read_exact(&mut header[..8]).ok()?;
        let (mut size, mut head) = (u64::from(u32_be(&header, 0)?), 8);
        if size == 1 {
            file.read_exact(&mut header[8..]).ok()?;
            (size, head) = (u64_be(&header, 8)?, 16);
        } else if size == 0 {
            size = end - at;
        }
        if size < head {
            return None;
        }
        if &header[4..8] == b"moov" {
            let mut moov = Vec::new();
            (&mut file).take((size - head).min(MOOV_MAX)).read_to_end(&mut moov).ok()?;
            return Some(moov_facts(&moov));
        }
        // A 64-bit size near the top would wrap back to a box already read, and loop for good.
        at = at.checked_add(size)?;
    }
    None
}

/// The boxes directly in `data`, as (type, contents).
fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let size = u32_be(data, at)? as usize;
        let kind = data.get(at + 4..at + 8)?;
        let body = data.get(at + 8..at + size.max(8))?;
        at += size.max(8);
        Some((kind, body))
    })
}

fn moov_facts(moov: &[u8]) -> Facts {
    let (mut pixels, mut length) = (None, None);
    for (kind, body) in boxes(moov) {
        match kind {
            b"mvhd" => {
                // Version 1 has 64-bit times and length.
                let (scale, duration) = match body.first() {
                    Some(1) => (u32_be(body, 20), u64_be(body, 24)),
                    _ => (u32_be(body, 12), u32_be(body, 16).map(u64::from)),
                };
                if let (Some(scale @ 1..), Some(duration)) = (scale, duration) {
                    length = duration.checked_mul(1000).map(|ms| ms / u64::from(scale));
                }
            }
            b"trak" if pixels.is_none() => {
                let tkhd = boxes(body).find(|(kind, _)| *kind == b"tkhd").map(|(_, body)| body);
                let at = if tkhd.and_then(|b| b.first()) == Some(&1) { 88 } else { 76 };
                // Width and height are 16.16 fixed point; a sound track's are zero.
                let size = tkhd.and_then(|b| Some((u32_be(b, at)? >> 16, u32_be(b, at + 4)? >> 16)));
                pixels = size.filter(|&(w, h)| w > 0 && h > 0);
            }
            _ => {}
        }
    }
    (pixels, length)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn reads_lengths_and_pixels_from_headers() {
        // 1.5 s of 16-bit mono at 8 kHz, after a chunk to skip.
        let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
        wav.extend(b"LIST\x03\0\0\0abc\0");
        wav.extend(b"fmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0");
        wav.extend(b"data\xc0\x5d\0\0");
        assert_eq!(wav_length(&wav), Some(1500));

        // 2.5 s at a timescale of 600, and a sound track before a 1280 x 720 picture.
        let mut mvhd = vec![0; 100];
        mvhd[12..16].copy_from_slice(&600u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&1500u32.to_be_bytes());
        let tkhd = |w: u32, h: u32| {
            let mut body = vec![0; 84];
            body[76..80].copy_from_slice(&(w << 16).to_be_bytes());
            body[80..84].copy_from_slice(&(h << 16).to_be_bytes());
            bx(b"trak", &bx(b"tkhd", &body))
        };
        let moov = [bx(b"mvhd", &mvhd), tkhd(0, 0), tkhd(1280, 720)].concat();
        assert_eq!(moov_facts(&moov), (Some((1280, 720)), Some(2500)));
    }

    #[test]
    fn a_box_size_that_wraps_around_ends_the_read() {
        // A 64-bit size that would carry the next box's offset past the end, back to the start.
        let mut mp4 = bx(b"free", &[0; 8]);
        mp4.extend([0, 0, 0, 1]);
        mp4.extend(b"mdat");
        mp4.extend((u64::MAX - 15).to_be_bytes());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        std::fs::write(&path, mp4).unwrap();
        assert_eq!(mp4_facts(&path), None);
    }
}
