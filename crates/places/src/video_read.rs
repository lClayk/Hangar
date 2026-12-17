//! A new storyboard of a video `render` saved, for a span of it (see `Render::saved`; Windows
//! only): Media Foundation's source reader decodes the MP4 (its H.264 decoder comes with Windows
//! 10) to NV12, the frames picked are made BGRA here, and the stills are made and tiled as a
//! recording's are. Runs on a thread of its own within the call that asks; nothing of it runs after.

use std::path::Path;
use std::time::SystemTime;

use hangar_control::{Render, Rendered};
use hangar_server::render::{Frame, columns, tile};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer2, IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_PD_DURATION,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF2DBuffer_LockFlags_Read, MFCreateAttributes, MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFNominalRange_0_255, MFVideoFormat_NV12, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface};

use crate::video::{FRAMES, MAX_FRAMES, MAX_STORYBOARD_WIDTH, STORYBOARD_WIDTH, failed, still, with_media};

/// How far ahead the next still may be before the reader seeks to it instead of decoding every
/// frame up to it. A seek decodes from the keyframe before, which Windows' H.264 encoders leave
/// every second or two, so a still nearer than this costs no more to reach by reading on.
const SEEK_AHEAD: i64 = 20_000_000;
/// 100-nanosecond units in a second, as Media Foundation counts time.
const SECOND: f64 = 10_000_000.0;
/// The video stream the reader decodes.
const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// A decoded frame and when it starts, in 100 ns units.
type Timed = (i64, IMFSample);

/// `render` with a saved video: a storyboard of `file`, an MP4, of `call.frames` stills spread
/// evenly from `call.from` to `call.to` seconds into it (all of it by default), tiled into one image
/// `call.width` wide in the data folder's renders. Each still's time is that of the frame it shows.
pub fn storyboard(file: &Path, call: &Render, data_dir: &Path) -> Result<Rendered, String> {
    let count = call.frames.unwrap_or(FRAMES).clamp(2, MAX_FRAMES);
    let width = call.width.unwrap_or(STORYBOARD_WIDTH).clamp(64, MAX_STORYBOARD_WIDTH);
    let each = width / columns(count as usize) as u32;
    let stem = file.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    let stem: String = stem.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').take(40).collect();
    let (read, from, to) = (file.to_path_buf(), call.from, call.to);
    let work = move || with_media(|| stills(&read, from, to, count, each));
    let stills = std::thread::spawn(work).join();
    let stills = stills.unwrap_or_else(|_| Err("Reading the video failed unexpectedly".to_string()))?;
    let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let name = format!("{stem}-board-{at}");
    let (image, board) = tile(&data_dir.join("renders"), &name, &stills, call.format, call.quality)?;
    Ok(Rendered { images: vec![image], files: None, storyboard: Some(board), video: None, window: None })
}

/// The times, in 100 ns units, that `count` stills of a video `length` long show: spread evenly
/// from `from` to `to` seconds into it, its start and end by default, `to` no later than its end.
/// Refused when that span is empty or starts past the end.
fn still_times(length: i64, from: Option<f64>, to: Option<f64>, count: u32) -> Result<Vec<i64>, String> {
    let seconds = length as f64 / SECOND;
    let (from, to) = (from.unwrap_or(0.0).max(0.0), to.map_or(seconds, |to| to.min(seconds)));
    if !from.is_finite() || !to.is_finite() {
        return Err("from and to are seconds into the video".into());
    }
    if from >= seconds {
        return Err(format!("from is past the video's end; it is {seconds:.2} s long"));
    }
    if to <= from {
        return Err("to must come after from".into());
    }
    let (start, end) = ((from * SECOND) as i64, (to * SECOND) as i64);
    let gaps = i64::from(count.saturating_sub(1).max(1));
    Ok((0..i64::from(count)).map(|index| start + (end - start) * index / gaps).collect())
}

/// `count` stills, `width` wide, of the MP4 at `file` (see `storyboard`): each the frame showing at
/// its time, the newest that started by then. A span too short for that many frames gives fewer,
/// as a frame is shown once. Needs COM and Media Foundation started on this thread.
fn stills(file: &Path, from: Option<f64>, to: Option<f64>, count: u32, width: u32) -> Result<Vec<Frame>, String> {
    let mut reader = Reader::open(file)?;
    let times = still_times(reader.length, from, to, count)?;
    // The newest frame read that started by the time wanted, and one read past it, not yet shown.
    let (mut shown, mut ahead): (Option<Timed>, Option<Timed>) = (None, None);
    let mut stills: Vec<(i64, Frame)> = Vec::new();
    for wanted in times {
        let reached = ahead.as_ref().or(shown.as_ref()).map(|(time, _)| *time);
        if reached.is_none_or(|reached| wanted > reached + SEEK_AHEAD) {
            reader.seek(wanted)?;
            (shown, ahead) = (None, None);
        }
        loop {
            let next = match ahead.take() {
                Some(read) => Some(read),
                None => reader.next()?,
            };
            match next {
                Some((time, sample)) if time <= wanted => shown = Some((time, sample)),
                Some(past) => {
                    ahead = Some(past);
                    break;
                }
                // The end: its last frame shows on.
                None => break,
            }
        }
        // Wanted before the first frame read: the first one shows.
        let Some((time, sample)) = shown.as_ref().or(ahead.as_ref()) else {
            return Err("The video has no frames to show there".into());
        };
        if stills.last().is_none_or(|(last, _)| last != time) {
            let at = (*time / 10_000).clamp(0, i64::from(u32::MAX)) as u32;
            stills.push((*time, reader.still(sample, width, at)?));
        }
    }
    Ok(stills.into_iter().map(|(_, frame)| frame).collect())
}

/// An MP4's video stream, decoded to NV12 frames: `length` long in 100 ns units. NV12 is what
/// Windows' decoders give; converting each frame to RGB in Media Foundation takes some 20 times as
/// long as decoding it (50 ms for one 1920x1080 frame on the CPU), so only the frames picked are,
/// here.
struct Reader {
    reader: IMFSourceReader,
    length: i64,
    layout: Layout,
}

/// How a decoded frame lies in memory and reads as color: a plane of `size` luma bytes (a decoder
/// may pad it), rows `stride` apart unless its buffer says, then a plane of U and V pairs, one for
/// each 2x2 pixels; the top left `shown` pixels are the picture.
#[derive(Clone, Copy)]
struct Layout {
    size: (u32, u32),
    stride: u32,
    shown: (u32, u32),
    colors: Colors,
}

impl Reader {
    fn open(file: &Path) -> Result<Reader, String> {
        let fail = failed("Opening the video");
        let pair = |value: u64| ((value >> 32) as u32, value as u32);
        // SAFETY: Media Foundation calls with valid arguments, on objects made here; the duration is
        // a VT_UI8 PROPVARIANT, which holds nothing to free.
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 1).map_err(&fail)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file), attributes.as_ref()).map_err(&fail)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).map_err(&fail)?;
            reader.SetStreamSelection(STREAM, true).map_err(|_| "That file holds no video")?;
            let wanted = MFCreateMediaType().map_err(&fail)?;
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(&fail)?;
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(&fail)?;
            reader.SetCurrentMediaType(STREAM, None, &wanted).map_err(|_| "Windows cannot decode that video")?;
            let native = reader.GetNativeMediaType(STREAM, 0).map_err(&fail)?;
            let shown = pair(native.GetUINT64(&MF_MT_FRAME_SIZE).map_err(&fail)?);
            let colors = Colors::of(&native, shown.1);
            let duration = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION);
            let length = duration.map_err(&fail)?.Anonymous.Anonymous.Anonymous.uhVal.min(i64::MAX as u64) as i64;
            let layout = layout(&reader, shown, colors)?;
            Ok(Reader { reader, length, layout })
        }
    }

    /// Go to `time`: the next frame read is the keyframe at or before it.
    fn seek(&self, time: i64) -> Result<(), String> {
        let mut at = PROPVARIANT::default();
        // SAFETY: a VT_I8 PROPVARIANT, set as one, which holds nothing to free.
        unsafe {
            (*at.Anonymous.Anonymous).vt = VT_I8;
            (*at.Anonymous.Anonymous).Anonymous.hVal = time;
            self.reader.SetCurrentPosition(&GUID::zeroed(), &at)
        }
        .map_err(failed("Seeking in the video"))
    }

    /// The next frame and when it starts, or None at the video's end.
    fn next(&mut self) -> Result<Option<Timed>, String> {
        loop {
            let (mut flags, mut time, mut sample): (u32, i64, Option<IMFSample>) = (0, 0, None);
            // SAFETY: valid out pointers for the stream's flags, the sample's time and the sample.
            let read = unsafe {
                self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))
            };
            read.map_err(failed("Decoding the video"))?;
            let flagged = |flag: i32| flags & flag as u32 != 0;
            if flagged(MF_SOURCE_READERF_ERROR.0) {
                return Err("Decoding the video failed".into());
            }
            if flagged(MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) {
                self.layout = layout(&self.reader, self.layout.shown, self.layout.colors)?;
            }
            match sample {
                Some(sample) => return Ok(Some((time, sample))),
                None if flagged(MF_SOURCE_READERF_ENDOFSTREAM.0) => return Ok(None),
                // A gap in the stream, with no frame: read on.
                None => {}
            }
        }
    }

    /// A still, `width` wide at most, of a decoded frame, taken `at` milliseconds into the video.
    fn still(&self, sample: &IMFSample, width: u32, at: u32) -> Result<Frame, String> {
        let bgra = self.layout.bgra(sample)?;
        Ok(still(&bgra, self.layout.shown, width, at))
    }
}

/// How the reader's current frames lie (see `Layout`), showing `shown` of each at most.
fn layout(reader: &IMFSourceReader, shown: (u32, u32), colors: Colors) -> Result<Layout, String> {
    let fail = failed("Reading the video's format");
    // SAFETY: plain reads of the reader's current media type.
    let (size, stride) = unsafe {
        let kind = reader.GetCurrentMediaType(STREAM).map_err(&fail)?;
        let size = kind.GetUINT64(&MF_MT_FRAME_SIZE).map_err(&fail)?;
        (((size >> 32) as u32, size as u32), kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).ok())
    };
    let stride = stride.map_or(size.0, |stride| (stride as i32).unsigned_abs());
    let shown = (shown.0.min(size.0).max(1), shown.1.min(size.1).max(1));
    Ok(Layout { size, stride, shown, colors })
}

impl Layout {
    /// The picture of a decoded frame as BGRA rows, top to bottom.
    fn bgra(&self, sample: &IMFSample) -> Result<Vec<u8>, String> {
        let fail = failed("Reading a frame");
        // SAFETY: a plain call on a live sample.
        let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(&fail)?;
        let (rows, wide) = (self.size.1 as usize, self.size.0 as usize);
        let planes = |stride: usize| stride * (rows + rows.div_ceil(2));
        let convert = |data: *const u8, length: usize, stride: usize| {
            if stride < wide.next_multiple_of(2) || length < planes(stride) {
                return Err(format!("A decoded frame of {length} bytes for a {wide}x{rows} video"));
            }
            // SAFETY: `data` is locked for `length` bytes.
            let planes = unsafe { std::slice::from_raw_parts(data, planes(stride)) };
            Ok(nv12_bgra(planes, stride, rows, self.shown, self.colors))
        };
        // Its own rows' pitch where the buffer says (a 2D buffer), else the type's.
        if let Ok(two) = buffer.cast::<IMF2DBuffer2>() {
            let (mut first, mut pitch, mut start, mut length) = (std::ptr::null_mut(), 0, std::ptr::null_mut(), 0);
            // SAFETY: valid out pointers; unlocked below.
            unsafe { two.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut first, &mut pitch, &mut start, &mut length) }
                .map_err(&fail)?;
            let left = (length as usize).saturating_sub((first as usize).saturating_sub(start as usize));
            let converted = match usize::try_from(pitch) {
                Ok(pitch) => convert(first, left, pitch),
                Err(_) => Err("A decoded frame upside down".into()),
            };
            // SAFETY: locked above.
            let _ = unsafe { two.Unlock2D() };
            return converted;
        }
        let (mut data, mut length) = (std::ptr::null_mut(), 0u32);
        // SAFETY: valid out pointers; unlocked below.
        unsafe { buffer.Lock(&mut data, None, Some(&mut length)) }.map_err(&fail)?;
        let converted = convert(data, length as usize, self.stride as usize);
        // SAFETY: locked above.
        let _ = unsafe { buffer.Unlock() };
        converted
    }
}

/// The top left `shown` pixels of an NV12 frame as BGRA rows: `planes` holds `rows` rows of luma,
/// then half as many of U and V pairs, each row `stride` bytes apart.
fn nv12_bgra(planes: &[u8], stride: usize, rows: usize, shown: (u32, u32), colors: Colors) -> Vec<u8> {
    let (width, height) = (shown.0 as usize, shown.1 as usize);
    let (luma, chroma) = planes.split_at(stride * rows);
    let mut bgra = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        let line = &luma[y * stride..y * stride + width];
        let pairs = &chroma[y / 2 * stride..];
        for (x, luma) in line.iter().enumerate() {
            bgra.extend(colors.bgra(*luma, pairs[x & !1], pairs[x | 1]));
        }
    }
    bgra
}

/// How a video's YUV reads as RGB: its matrix's weights (V to red, U and V to green, U to blue),
/// and whether its levels take the full 0 to 255 rather than 16 to 235 (240 for U and V).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Colors {
    weights: [f32; 4],
    full: bool,
}

impl Colors {
    const BT709: [f32; 4] = [1.5748, 0.1873, 0.4681, 1.8556];
    const BT601: [f32; 4] = [1.402, 0.344_136, 0.714_136, 1.772];

    /// As a video's type names them, or as players guess when it does not: BT.709 for 720 lines
    /// and more, BT.601 below, in 16 to 235. Hangar's own videos name BT.709 in 16 to 235.
    fn of(kind: &IMFMediaType, height: u32) -> Colors {
        // SAFETY: plain reads of a media type.
        let (matrix, range) =
            unsafe { (kind.GetUINT32(&MF_MT_YUV_MATRIX), kind.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)) };
        let weights = match matrix.map(|matrix| matrix as i32) {
            Ok(matrix) if matrix == MFVideoTransferMatrix_BT601.0 => Colors::BT601,
            Ok(matrix) if matrix == MFVideoTransferMatrix_BT709.0 => Colors::BT709,
            _ if height < 720 => Colors::BT601,
            _ => Colors::BT709,
        };
        Colors { weights, full: range.is_ok_and(|range| range as i32 == MFNominalRange_0_255.0) }
    }

    /// One pixel as BGRA.
    fn bgra(&self, y: u8, u: u8, v: u8) -> [u8; 4] {
        let [red_v, green_u, green_v, blue_u] = self.weights;
        let (y, u, v) = (f32::from(y), f32::from(u) - 128.0, f32::from(v) - 128.0);
        let (y, u, v) = match self.full {
            true => (y, u, v),
            false => ((y - 16.0) * 255.0 / 219.0, u * 255.0 / 224.0, v * 255.0 / 224.0),
        };
        let level = |value: f32| value.round().clamp(0.0, 255.0) as u8;
        [level(y + blue_u * u), level(y - green_u * u - green_v * v), level(y + red_v * v), 255]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{Encoder, TICK};
    use windows::Win32::Media::MediaFoundation::{MFNominalRange, MFVideoTransferMatrix};

    #[test]
    fn a_storyboard_spreads_its_stills_over_the_span_asked() {
        let second = SECOND as i64;
        // Five seconds, nine stills: one every five eighths of a second, the last at the end.
        let all = still_times(5 * second, None, None, 9).unwrap();
        assert_eq!((all.len(), all[0], all[1], all[8]), (9, 0, 5 * second / 8, 5 * second));
        let quarters: Vec<i64> = (0..5).map(|index| 2 * second + second * index / 4).collect();
        assert_eq!(still_times(5 * second, Some(2.0), Some(3.0), 5).unwrap(), quarters);
        // A `to` past the end stops at the end.
        assert_eq!(still_times(5 * second, Some(4.0), Some(9.0), 2).unwrap(), [4 * second, 5 * second]);
        assert!(still_times(5 * second, Some(5.0), None, 2).unwrap_err().contains("5.00 s long"));
        assert!(still_times(5 * second, Some(3.0), Some(2.0), 2).unwrap_err().contains("after from"));
    }

    #[test]
    fn yuv_reads_as_the_matrix_and_range_a_video_names() {
        let near =
            |seen: [u8; 4], want: [u8; 3]| seen[..3].iter().zip(want).all(|(seen, want)| seen.abs_diff(want) <= 2);
        let (bt709, bt601) =
            (Colors { weights: Colors::BT709, full: false }, Colors { weights: Colors::BT601, full: false });
        // Pure red, as BGRA, in each matrix's 16 to 235 levels.
        assert!(near(bt709.bgra(63, 102, 240), [0, 0, 255]), "{:?}", bt709.bgra(63, 102, 240));
        assert!(near(bt601.bgra(81, 90, 240), [0, 0, 255]), "{:?}", bt601.bgra(81, 90, 240));
        assert_eq!(bt709.bgra(235, 128, 128), [255, 255, 255, 255]);
        assert_eq!(Colors { full: true, ..bt709 }.bgra(235, 128, 128), [235, 235, 235, 255]);
        let named = |matrix: Option<MFVideoTransferMatrix>, range: Option<MFNominalRange>, height| {
            with_media(|| {
                // SAFETY: plain calls on a media type made here.
                unsafe {
                    let kind = MFCreateMediaType().unwrap();
                    if let Some(matrix) = matrix {
                        kind.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32).unwrap();
                    }
                    if let Some(range) = range {
                        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range.0 as u32).unwrap();
                    }
                    Ok(Colors::of(&kind, height))
                }
            })
            .unwrap()
        };
        assert_eq!(named(Some(MFVideoTransferMatrix_BT601), None, 1080), bt601);
        assert_eq!(named(None, None, 1080), bt709, "HD without a name");
        assert_eq!(named(None, None, 480), bt601, "SD without a name");
        assert_eq!(
            named(Some(MFVideoTransferMatrix_BT709), Some(MFNominalRange_0_255), 480),
            Colors { full: true, ..bt709 }
        );
    }

    #[test]
    fn a_saved_video_is_read_back_at_the_times_asked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("colors.mp4");
        // Six seconds, 90 high (which H.264 pads to 96), each second its own color, as BGRA; the
        // left half of each a darker shade, so the chroma rows must line up with the luma.
        let (width, height) = (160u32, 90u32);
        let colors = [[0u8, 0, 255], [0, 255, 0], [255, 0, 0], [255, 255, 255], [40, 40, 40], [0, 255, 255]];
        let frame = |[b, g, r]: [u8; 3]| {
            let pixel = |x: u32| if x < width / 2 { [b / 2, g / 2, r / 2, 255] } else { [b, g, r, 255] };
            (0..height).flat_map(|_| (0..width).flat_map(pixel)).collect::<Vec<u8>>()
        };
        let picked = with_media(|| {
            let encoder = Encoder::create(&path, width, height, false)?;
            for slot in 0..6 * 60 {
                encoder.write(&frame(colors[slot / 60]), slot as i64 * TICK)?;
            }
            encoder.finish()?;
            // Read on from one to the next, then seek far ahead.
            Ok((stills(&path, Some(0.5), Some(5.5), 6, 80)?, stills(&path, Some(0.5), Some(5.5), 2, 80)?))
        })
        .unwrap();
        let (each_second, far) = picked;
        let rgb = |frame: &Frame, x: u32| {
            let at = ((frame.height * 3 / 4 * frame.width + x) * 4) as usize;
            [frame.rgba[at], frame.rgba[at + 1], frame.rgba[at + 2]]
        };
        // Near enough: H.264 is lossy, and a GPU encoder was seen to convert with BT.601 what the
        // file names BT.709, which moves a pure green by 39 (`Colors` is checked on its own above).
        // Planes or U and V mixed up would move them much further.
        let near = |seen: [u8; 3], [b, g, r]: [u8; 3]| {
            seen.iter().zip([r, g, b]).all(|(seen, want)| seen.abs_diff(want) <= 45)
        };
        // The frame showing at `wanted` ms: the newest that started by then, a 60th of a second long.
        let shows = |frame: &Frame, wanted: u32| frame.at <= wanted && wanted - frame.at <= 17;
        assert_eq!(each_second.len(), 6);
        for (index, frame) in each_second.iter().enumerate() {
            assert_eq!((frame.width, frame.height), (80, 45), "the picture without the decoder's padding");
            let ([b, g, r], (left, right)) = (colors[index], (rgb(frame, 10), rgb(frame, 70)));
            assert!(near(right, [b, g, r]) && near(left, [b / 2, g / 2, r / 2]), "second {index}: {left:?} {right:?}");
            assert!(shows(frame, 500 + 1000 * index as u32), "second {index}: {} ms", frame.at);
        }
        let times: Vec<u32> = far.iter().map(|frame| frame.at).collect();
        assert!(far.len() == 2 && shows(&far[0], 500) && shows(&far[1], 5500), "{times:?}");
        assert!(near(rgb(&far[1], 70), colors[5]), "{:?}", rgb(&far[1], 70));
    }
}
