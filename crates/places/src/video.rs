//! Video of a Studio window, for `render` with video (Windows only). Windows Graphics Capture takes
//! the window's frames and Media Foundation's H.264 encoder writes them to an MP4; both come with
//! Windows 10 1903 and later, so Hangar ships no encoder. Nothing runs between calls: a recording
//! starts and ends within the call that asks for it, on a thread of its own.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use hangar_control::{Render, Rendered, Video};
use hangar_server::render::{Frame, columns, tile};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFSinkWriter, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_VERSION, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Video, MFSTARTUP_LITE, MFShutdown, MFStartup,
    MFVideoFormat_H264, MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetWindowRect, IsIconic, IsWindowVisible};
use windows::core::{BOOL, HSTRING, Interface};

/// Frames a second a video holds.
const FPS: u32 = 30;
/// A video's length when none is asked for, and the longest, in seconds.
const SECONDS: f64 = 5.0;
const MAX_SECONDS: f64 = 30.0;
/// The frames of a video's storyboard when none are asked for, and the most.
const FRAMES: u32 = 9;
const MAX_FRAMES: u32 = 16;
/// A video storyboard's width when none is asked for, and the widest.
const STORYBOARD_WIDTH: u32 = 1200;
const MAX_STORYBOARD_WIDTH: u32 = 1600;
/// 100-nanosecond units a frame lasts, as Media Foundation counts time.
const TICK: i64 = 10_000_000 / FPS as i64;
/// The widest video; a wider viewport is scaled down to this.
const MAX_WIDTH: u32 = 1920;
/// Videos kept in the videos folder; older ones are deleted as new ones arrive.
const KEPT: usize = 5;
/// How long Studio's window may take to give its first frame.
const FIRST_FRAME: Duration = Duration::from_secs(3);

/// A rectangle on screen: left, top, right, bottom.
type Rect = (i32, i32, i32, i32);

/// A part of a window's capture, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// What a recording made: the MP4 at `path`, `width` x `height`, `millis` long, `bytes` in size;
/// how many of its frames Studio `drawn` new; `stills` for a storyboard; and whether it shows the
/// viewport alone rather than all of Studio's window.
struct Recording {
    path: PathBuf,
    width: u32,
    height: u32,
    millis: u32,
    drawn: u32,
    bytes: u64,
    stills: Vec<Frame>,
    viewport: bool,
}

/// `render` with video (see `Render::video`): Studio's main window (`window`, its raw handle)
/// recorded to an MP4 in the data folder's videos, cropped to a viewport `view` in size where that
/// finds it, with a storyboard of its frames in renders.
pub fn render(window: isize, view: Option<(u32, u32)>, call: &Render, data_dir: &Path) -> Result<Rendered, String> {
    let seconds = call.seconds.unwrap_or(SECONDS).clamp(0.5, MAX_SECONDS);
    let frames = call.frames.unwrap_or(FRAMES).clamp(2, MAX_FRAMES);
    let width = call.width.unwrap_or(STORYBOARD_WIDTH).clamp(64, MAX_STORYBOARD_WIDTH);
    let each = width / columns(frames as usize) as u32;
    let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let name = format!("video-{at}");
    let video = record(window, view, seconds, frames, each, &data_dir.join("videos"), &name)?;
    let (image, board) = tile(&data_dir.join("renders"), &name, &video.stills, call.format, call.quality)?;
    let Recording { path, width, height, millis, drawn, bytes, viewport, .. } = video;
    let video = Video { path, width, height, millis, fps: FPS, drawn, bytes, viewport };
    Ok(Rendered { images: vec![image], files: None, storyboard: Some(board), video: Some(video) })
}

/// Record Studio's main window (`window`, its raw handle) for `seconds` into `<folder>/<name>.mp4`,
/// cropped to the viewport when Studio's `view` size finds it there (see `viewport_area`), keeping
/// `stills` frames spread evenly over it, `still_width` wide, for a storyboard. Blocks while it
/// records; nothing of it runs after. A failed recording leaves no file, and only a good one makes
/// room for itself among the kept videos.
fn record(
    window: isize,
    view: Option<(u32, u32)>,
    seconds: f64,
    stills: u32,
    still_width: u32,
    folder: &Path,
    name: &str,
) -> Result<Recording, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let path = folder.join(format!("{name}.mp4"));
    let file = path.clone();
    let work = move || with_media(|| take(HWND(window as *mut _), view, seconds, stills, still_width, file));
    let recorded = std::thread::spawn(work).join();
    let recorded = recorded.unwrap_or_else(|_| Err("Recording Studio's window failed unexpectedly".to_string()));
    match &recorded {
        Ok(_) => prune(folder),
        // The thread has ended, so the encoder no longer holds the file open.
        Err(_) => _ = std::fs::remove_file(&path),
    }
    recorded
}

/// Run `work` with COM and Media Foundation started on this thread, and stop them after.
fn with_media<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    // The windows crate keeps WinRT factories (Direct3D11CaptureFramePool's) for the life of the
    // process. Were the multithreaded apartment to end with this thread, COM would unload their DLLs
    // and the next recording would call into freed code (the host crashed with an access violation).
    // So it lives as long as the process; the cookie is never given back.
    static MTA: OnceLock<bool> = OnceLock::new();
    // SAFETY: only adds a use of the apartment, never ended.
    MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }.is_ok());
    // SAFETY: starts COM on this thread; CoUninitialize below balances it.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(failed("Starting COM"))?;
    // SAFETY: MFShutdown balances a start that succeeded.
    let result = match unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
        Ok(()) => {
            let result = work();
            let _ = unsafe { MFShutdown() };
            result
        }
        Err(error) => Err(failed("Starting Media Foundation")(error)),
    };
    // SAFETY: balances the CoInitializeEx above.
    unsafe { CoUninitialize() };
    result
}

/// What failed, with Windows' reason, as an error message.
fn failed(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |error| format!("{what} failed: {}", error.message())
}

/// The recording itself (see `record`): a frame each slot of 1/FPS seconds from Studio's first,
/// the newest Studio drew, or the one before again when it drew none since.
fn take(
    window: HWND,
    view: Option<(u32, u32)>,
    seconds: f64,
    stills: u32,
    still_width: u32,
    path: PathBuf,
) -> Result<Recording, String> {
    // SAFETY: a plain query; a closed window reads as not minimized and fails below.
    if unsafe { IsIconic(window) }.as_bool() {
        return Err("Studio's window is minimized, and Windows records nothing of a minimized window. Restore it, \
                    or render with seconds for a storyboard."
            .into());
    }
    let (device, context) = d3d()?;
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
    // SAFETY: `window` is a window handle; a closed one fails.
    let item = interop.and_then(|interop| unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(window) });
    let item = item.map_err(failed("Recording Studio's window"))?;
    let size = item.Size().map_err(failed("Recording Studio's window"))?;
    let capture = (size.Width.max(1) as u32, size.Height.max(1) as u32);
    let found = view.and_then(|view| find_viewport(window, view, capture));
    let area = found.unwrap_or(Area { x: 0, y: 0, width: capture.0, height: capture.1 });
    let (width, height) = video_size(area.width, area.height);
    let staging = staging(&device, area)?;
    let start = failed("Starting the capture");
    let (winrt, format) = (winrt_device(&device).map_err(&start)?, DirectXPixelFormat::B8G8R8A8UIntNormalized);
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, 2, size).map_err(&start)?;
    let session = pool.CreateCaptureSession(&item).map_err(&start)?;
    // Where Windows lets it: no cursor (Windows 10 2004 on), no yellow border (Windows 11).
    let _ = session.SetIsCursorCaptureEnabled(false);
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture().map_err(&start)?;

    let slots = ((seconds * f64::from(FPS)).ceil() as u32).max(1);
    let wanted = still_slots(slots, stills);
    let mut kept = Vec::new();
    let (mut pixels, mut first, mut written, mut drawn) = (None::<Vec<u8>>, None::<Instant>, None::<u32>, 0);
    // Made with the first frame, so a window that gives none leaves no file.
    let mut encoder = None::<Encoder>;
    let begun = Instant::now();
    loop {
        let mut newest = None;
        while let Ok(frame) = pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        if let Some(frame) = newest {
            let taken = read(&context, &staging, &frame, area, capture)?;
            pixels = Some(fit(&taken, (area.width, area.height), (width, height)));
            drawn += 1;
        }
        let Some(bgra) = &pixels else {
            if begun.elapsed() > FIRST_FRAME {
                return Err("Studio's window gave Windows no frame to record in 3 s; it may be off screen. Render \
                            with seconds for a storyboard."
                    .into());
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        };
        let encoder = match &mut encoder {
            Some(encoder) => &*encoder,
            none => &*none.insert(Encoder::create(&path, width, height)?),
        };
        let first = *first.get_or_insert_with(Instant::now);
        let slot = (first.elapsed().as_secs_f64() * f64::from(FPS)) as u32;
        if slot >= slots {
            break;
        }
        if written != Some(slot) {
            encoder.write(bgra, i64::from(slot) * TICK)?;
            written = Some(slot);
            if wanted.get(kept.len()).is_some_and(|due| slot >= *due) {
                kept.push(still(bgra, (width, height), still_width, slot));
            }
        }
        let next = first + Duration::from_secs_f64(f64::from(slot + 1) / f64::from(FPS));
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let _ = session.Close();
    let _ = pool.Close();
    encoder.ok_or("Studio's window gave Windows no frame to record")?.finish()?;
    // A storyboard's last stills, when the last slots went by while a frame was encoded.
    let last = written.unwrap_or(0);
    if let Some(bgra) = &pixels {
        while kept.len() < wanted.len() {
            kept.push(still(bgra, (width, height), still_width, last));
        }
    }
    let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    let millis = (last + 1) * 1000 / FPS;
    Ok(Recording { path, width, height, millis, drawn, bytes, stills: kept, viewport: found.is_some() })
}

/// A Direct3D device to copy frames with: the GPU's, or WARP, Direct3D's software one, without.
fn d3d() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let make = |driver: D3D_DRIVER_TYPE| {
        let (mut device, mut context): (Option<ID3D11Device>, Option<ID3D11DeviceContext>) = (None, None);
        // SAFETY: valid out pointers, with no adapter or software module.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }?;
        Ok::<_, windows::core::Error>((device, context))
    };
    match make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP)) {
        Ok((Some(device), Some(context))) => Ok((device, context)),
        Ok(_) => Err("Starting Direct3D failed".into()),
        Err(error) => Err(failed("Starting Direct3D")(error)),
    }
}

/// `device` as the WinRT device a capture frame pool takes.
fn winrt_device(device: &ID3D11Device) -> windows::core::Result<IDirect3DDevice> {
    let dxgi: IDXGIDevice = device.cast()?;
    // SAFETY: `dxgi` is a live DXGI device.
    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }?.cast()
}

/// A texture the CPU reads frames from, `area` in size.
fn staging(device: &ID3D11Device, area: Area) -> Result<ID3D11Texture2D, String> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: area.width,
        Height: area.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut texture: Option<ID3D11Texture2D> = None;
    // SAFETY: `desc` is fully set and `texture` a valid out pointer.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.map_err(failed("Making a frame buffer"))?;
    texture.ok_or_else(|| "Making a frame buffer failed".into())
}

/// A frame's pixels in `area` of the window's `capture`, as BGRA rows. What the frame lacks there,
/// as when the window shrank since the recording started, stays black.
fn read(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    frame: &Direct3D11CaptureFrame,
    area: Area,
    capture: (u32, u32),
) -> Result<Vec<u8>, String> {
    let fail = failed("Reading a frame");
    let access = frame.Surface().and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>());
    // SAFETY: the surface of a live frame.
    let texture = access.and_then(|access| unsafe { access.GetInterface::<ID3D11Texture2D>() }).map_err(&fail)?;
    let content = frame.ContentSize().map_err(&fail)?;
    // The pool's textures keep the window's size at the start; a resized window fills what fits.
    let right = (area.x + area.width).min(content.Width.max(0) as u32).min(capture.0);
    let bottom = (area.y + area.height).min(content.Height.max(0) as u32).min(capture.1);
    let line = (area.width * 4) as usize;
    let mut pixels = vec![0; line * area.height as usize];
    if right <= area.x || bottom <= area.y {
        return Ok(pixels);
    }
    let region = D3D11_BOX { left: area.x, top: area.y, front: 0, right, bottom, back: 1 };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: both textures are alive, `region` lies within the frame's texture, and the staging
    // texture is `area` in size, so the copy fits it.
    unsafe {
        context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&region));
        context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(&fail)?;
    }
    let copied = ((right - area.x) * 4) as usize;
    for row in 0..(bottom - area.y) as usize {
        // SAFETY: the mapped texture holds `area.height` rows `RowPitch` bytes apart, each at least
        // `line` bytes long.
        let from = unsafe {
            std::slice::from_raw_parts((mapped.pData as *const u8).add(row * mapped.RowPitch as usize), copied)
        };
        pixels[row * line..row * line + copied].copy_from_slice(from);
    }
    // SAFETY: mapped above.
    unsafe { context.Unmap(staging, 0) };
    Ok(pixels)
}

/// The viewport in a `capture` of Studio's `window` (see `viewport_area`), from the window's child
/// windows on screen.
fn find_viewport(window: HWND, view: (u32, u32), capture: (u32, u32)) -> Option<Area> {
    unsafe extern "system" fn each(child: HWND, found: LPARAM) -> BOOL {
        let mut rect = RECT::default();
        // SAFETY: plain queries, and `found` is the Vec passed to EnumChildWindows below, alive for
        // the whole call.
        unsafe {
            if IsWindowVisible(child).as_bool() && GetWindowRect(child, &mut rect).is_ok() {
                (*(found.0 as *mut Vec<Rect>)).push((rect.left, rect.top, rect.right, rect.bottom));
            }
        }
        BOOL(1)
    }
    let (mut bounds, size) = (RECT::default(), size_of::<RECT>() as u32);
    // SAFETY: `bounds` is the RECT DWMWA_EXTENDED_FRAME_BOUNDS writes.
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut bounds).cast(), size) }.ok()?;
    let mut children: Vec<Rect> = Vec::new();
    // SAFETY: the callback only pushes to `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(window), Some(each), LPARAM(&mut children as *mut Vec<Rect> as isize)) };
    // SAFETY: a plain query; 0 when it fails.
    let dpi = unsafe { GetDpiForWindow(window) };
    let scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
    viewport_area((bounds.left, bounds.top, bounds.right, bounds.bottom), &children, view, scale, capture)
}

/// Where the viewport sits in a `capture` (its size in pixels) of Studio's window, whose screen
/// rectangle is `window`: the one child, of `children`, `view` viewport pixels in size. Studio may
/// count those scaled or not, and Hangar's own DPI awareness may scale the rectangles, so a size
/// `scale` (the window's DPI scale) times larger or smaller matches too. Studio may also draw a
/// larger screen than fits (1920 x 1080 pixels in a panel 841 wide), so without a match by size, a
/// child of the same shape counts. None when no child, or several apart, match.
fn viewport_area(window: Rect, children: &[Rect], view: (u32, u32), scale: f64, capture: (u32, u32)) -> Option<Area> {
    let close = |side: i32, viewed: u32| {
        [1.0, scale, 1.0 / scale].iter().any(|by| (f64::from(side) - f64::from(viewed) * by).abs() <= 2.0)
    };
    // Both sides are whole pixels, so the shape is off by up to one and a half.
    let shaped = |width: i32, height: i32| {
        let wanted = f64::from(width) * f64::from(view.1) / f64::from(view.0.max(1));
        width >= 64 && (f64::from(height) - wanted).abs() <= 1.5
    };
    let matching = |fits: &dyn Fn(i32, i32) -> bool| {
        let fitting = children.iter().copied().filter(|(left, top, right, bottom)| fits(right - left, bottom - top));
        let mut found: Vec<Rect> = fitting.collect();
        // Qt nests windows of one size in each other.
        found.sort_unstable();
        found.dedup();
        found
    };
    let mut found = matching(&|width, height| close(width, view.0) && close(height, view.1));
    if found.is_empty() {
        found = matching(&shaped);
    }
    let [(left, top, right, bottom)] = found[..] else { return None };
    let (width, height) = (i64::from(window.2 - window.0), i64::from(window.3 - window.1));
    if width <= 0 || height <= 0 {
        return None;
    }
    // From the window's rectangle to the capture's pixels, which may differ in scale.
    let x = |at: i32| (i64::from(at - window.0) * i64::from(capture.0) / width).clamp(0, i64::from(capture.0)) as u32;
    let y = |at: i32| (i64::from(at - window.1) * i64::from(capture.1) / height).clamp(0, i64::from(capture.1)) as u32;
    let area = Area {
        x: x(left),
        y: y(top),
        width: x(right).saturating_sub(x(left)),
        height: y(bottom).saturating_sub(y(top)),
    };
    (area.width >= 16 && area.height >= 16).then_some(area)
}

/// A video's size for a viewport `width` x `height`: no wider than MAX_WIDTH, keeping its shape,
/// with even sides, as H.264 needs.
fn video_size(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = match width > MAX_WIDTH {
        true => (MAX_WIDTH, (u64::from(height) * u64::from(MAX_WIDTH) / u64::from(width)) as u32),
        false => (width, height),
    };
    ((width & !1).max(2), (height & !1).max(2))
}

/// `pixels` (4 bytes each), `from` in size, made `to` in size: cropped by the odd pixel
/// `video_size` drops, or else averaged down.
fn fit(pixels: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let (from_width, from_height) = (from.0 as usize, from.1 as usize);
    let (to_width, to_height) = (to.0 as usize, to.1 as usize);
    let even = |side: u32| [side, side & !1];
    if even(from.0).contains(&to.0) && even(from.1).contains(&to.1) {
        let row = |row: usize| pixels[row * from_width * 4..(row * from_width + to_width) * 4].iter().copied();
        return (0..to_height).flat_map(row).collect();
    }
    let mut fitted = vec![0; to_width * to_height * 4];
    for y in 0..to_height {
        let (top, bottom) = span(y, from_height, to_height);
        for x in 0..to_width {
            let (left, right) = span(x, from_width, to_width);
            let mut sum = [0u32; 4];
            for row in top..bottom {
                for pixel in pixels[(row * from_width + left) * 4..(row * from_width + right) * 4].as_chunks::<4>().0 {
                    for (total, value) in sum.iter_mut().zip(pixel) {
                        *total += u32::from(*value);
                    }
                }
            }
            let count = ((bottom - top) * (right - left)) as u32;
            let at = (y * to_width + x) * 4;
            for (channel, total) in fitted[at..at + 4].iter_mut().zip(sum) {
                *channel = (total / count) as u8;
            }
        }
    }
    fitted
}

/// The source pixels, of `from`, that pixel `at` of `to` covers: at least one.
fn span(at: usize, from: usize, to: usize) -> (usize, usize) {
    let start = at * from / to;
    (start, ((at + 1) * from / to).clamp(start + 1, from))
}

/// The slots, of a video `slots` frames long, a storyboard of `count` stills takes: spread evenly
/// from the first to the last.
fn still_slots(slots: u32, count: u32) -> Vec<u32> {
    let last = u64::from(slots.saturating_sub(1));
    let gaps = u64::from(count.saturating_sub(1)).max(1);
    (0..u64::from(count)).map(|index| (index * last / gaps) as u32).collect()
}

/// A storyboard still of a video frame (BGRA, `size`), `width` wide at most, taken at `slot`.
fn still(bgra: &[u8], size: (u32, u32), width: u32, slot: u32) -> Frame {
    let width = width.clamp(1, size.0);
    let height = ((u64::from(size.1) * u64::from(width) / u64::from(size.0)) as u32).max(1);
    let fitted = fit(bgra, size, (width, height));
    let rgba = fitted.as_chunks::<4>().0.iter().flat_map(|[b, g, r, _]| [*r, *g, *b, 255]).collect();
    Frame { width, height, rgba, label: None, at: slot * 1000 / FPS }
}

/// Delete all but the newest KEPT videos in `folder`.
fn prune(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut videos: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "mp4"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    videos.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    for (_, path) in videos.into_iter().skip(KEPT) {
        let _ = std::fs::remove_file(path);
    }
}

/// An MP4 being written by Media Foundation's H.264 encoder from BGRA frames, at FPS frames a
/// second. Needs COM and Media Foundation started on its thread (see `with_media`).
struct Encoder {
    writer: IMFSinkWriter,
    stream: u32,
    width: u32,
    height: u32,
}

impl Encoder {
    /// Start writing `path`, `width` x `height`, both even.
    fn create(path: &Path, width: u32, height: u32) -> Result<Encoder, String> {
        let fail = failed("Starting the video encoder");
        let pair = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        // About a tenth of a bit a pixel: plenty for a game's view.
        let bitrate = (u64::from(width) * u64::from(height) * u64::from(FPS) / 10).clamp(1_000_000, 20_000_000) as u32;
        // SAFETY: Media Foundation calls with valid arguments; the writer keeps what it needs.
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 1).map_err(&fail)?;
            let attributes = attributes.ok_or("Starting the video encoder failed")?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(&fail)?;
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, &attributes).map_err(&fail)?;
            let output = MFCreateMediaType().map_err(&fail)?;
            let input = MFCreateMediaType().map_err(&fail)?;
            for kind in [&output, &input] {
                kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(&fail)?;
                kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(&fail)?;
                kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height)).map_err(&fail)?;
                kind.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1)).map_err(&fail)?;
                kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1)).map_err(&fail)?;
            }
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(&fail)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(&fail)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(&fail)?;
            // Rows top to bottom; RGB in Media Foundation is bottom to top unless told.
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4).map_err(&fail)?;
            let stream = writer.AddStream(&output).map_err(&fail)?;
            writer.SetInputMediaType(stream, &input, None).map_err(&fail)?;
            writer.BeginWriting().map_err(&fail)?;
            Ok(Encoder { writer, stream, width, height })
        }
    }

    /// Add a frame of BGRA pixels at `time`, in 100 ns units from the start.
    fn write(&self, bgra: &[u8], time: i64) -> Result<(), String> {
        let fail = failed("Encoding a frame");
        let length = self.width * self.height * 4;
        if bgra.len() != length as usize {
            return Err(format!("A frame of {} bytes for a {}x{} video", bgra.len(), self.width, self.height));
        }
        // SAFETY: the buffer is locked for `length` bytes while the frame is copied into it.
        unsafe {
            let buffer = MFCreateMemoryBuffer(length).map_err(&fail)?;
            let mut data: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).map_err(&fail)?;
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), data, bgra.len());
            buffer.Unlock().map_err(&fail)?;
            buffer.SetCurrentLength(length).map_err(&fail)?;
            let sample = MFCreateSample().map_err(&fail)?;
            sample.AddBuffer(&buffer).map_err(&fail)?;
            sample.SetSampleTime(time).map_err(&fail)?;
            sample.SetSampleDuration(TICK).map_err(&fail)?;
            self.writer.WriteSample(self.stream, &sample).map_err(&fail)
        }
    }

    /// Finish the file.
    fn finish(self) -> Result<(), String> {
        // SAFETY: a plain call on a live writer.
        unsafe { self.writer.Finalize() }.map_err(failed("Finishing the video"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::MediaFoundation::{
        IMFSample, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
        MFCreateSourceReaderFromURL,
    };

    #[test]
    fn the_viewport_is_the_one_child_its_size_at_any_scale() {
        // A window with a 600x400 viewport at (100, 200) in it, nested twice, beside a panel.
        let window = (50, 50, 1050, 850);
        let viewport = (150, 250, 750, 650);
        let children = [viewport, viewport, (750, 250, 1050, 650)];
        let area = |x, y, width, height| Some(Area { x, y, width, height });
        assert_eq!(viewport_area(window, &children, (600, 400), 1.0, (1000, 800)), area(100, 200, 600, 400));
        // Studio counting scaled pixels at 150%, in a capture twice the rectangles' scale.
        assert_eq!(viewport_area(window, &children, (400, 267), 1.5, (2000, 1600)), area(200, 400, 1200, 800));
        // A 1920 x 1079 screen drawn to fit a panel, as Studio lays it out.
        let panels = [(0, 0, 871, 609), (338, 319, 1179, 792), (338, 319, 438, 349), (1196, 182, 1600, 686)];
        let fitted = viewport_area((320, 55, 1600, 946), &panels, (1920, 1079), 1.0, (1280, 891));
        assert_eq!(fitted, area(18, 264, 841, 473));
        // No child that size or shape, or two apart: no viewport, so the whole window.
        assert_eq!(viewport_area(window, &children, (500, 400), 1.0, (1000, 800)), None);
        let twins = [viewport, (160, 250, 760, 650)];
        assert_eq!(viewport_area(window, &twins, (600, 400), 1.0, (1000, 800)), None);
    }

    #[test]
    fn a_video_has_even_sides_no_wider_than_most_and_frames_fit_it() {
        assert_eq!((video_size(1281, 721), video_size(3840, 2161)), ((1280, 720), (1920, 1080)));
        // The odd pixel is cropped, the rest kept as it was.
        let pixels: Vec<u8> = (0..3 * 3 * 4).map(|i| i as u8).collect();
        assert_eq!(fit(&pixels, (3, 3), (2, 2)), [&pixels[0..8], &pixels[12..20]].concat());
        // Halving averages each 2x2 block.
        let block = [0u8, 0, 0, 0, 4, 4, 4, 4, 8, 8, 8, 8, 12, 12, 12, 12];
        assert_eq!(fit(&block, (2, 2), (1, 1)), [6, 6, 6, 6]);
        assert_eq!(still_slots(150, 9), [0, 18, 37, 55, 74, 93, 111, 130, 149]);
    }

    #[test]
    fn a_failed_recording_leaves_no_file_and_deletes_no_video() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..=KEPT {
            std::fs::write(dir.path().join(format!("video-{index}.mp4")), b"kept").unwrap();
        }
        // No window to record, so it fails.
        assert!(record(0, None, 0.5, 2, 64, dir.path(), "video-new").is_err());
        assert!(!dir.path().join("video-new.mp4").exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), KEPT + 1);
    }

    #[test]
    fn the_encoder_writes_an_mp4_that_plays_the_right_way_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("halves.mp4");
        let (width, height) = (160u32, 96u32);
        // The top half red, the bottom half blue, as BGRA.
        let half = |y| if y < height / 2 { [0u8, 0, 255, 255] } else { [255, 0, 0, 255] };
        let frame: Vec<u8> = (0..height).flat_map(|y| half(y).repeat(width as usize)).collect();
        let (top, bottom) = with_media(|| {
            let encoder = Encoder::create(&path, width, height)?;
            for index in 0..10 {
                encoder.write(&frame, index * TICK)?;
            }
            encoder.finish()?;
            Ok(first_frame(&path, width, height))
        })
        .unwrap();
        assert_eq!(&std::fs::read(&path).unwrap()[4..8], b"ftyp", "an MP4");
        // H.264 is lossy, so near enough.
        assert!(top[2] > 200 && top[0] < 60, "the top is red: {top:?}");
        assert!(bottom[0] > 200 && bottom[2] < 60, "the bottom is blue: {bottom:?}");
    }

    /// The BGR of a pixel a quarter from the top and one a quarter from the bottom of an MP4's first
    /// frame, decoded with Media Foundation's source reader.
    fn first_frame(path: &Path, width: u32, height: u32) -> ([u8; 3], [u8; 3]) {
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 1).unwrap();
            let attributes = attributes.unwrap();
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).unwrap();
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), &attributes).unwrap();
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let wanted = MFCreateMediaType().unwrap();
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).unwrap();
            reader.SetCurrentMediaType(stream, None, &wanted).unwrap();
            // Read wants somewhere to put the stream's flags and the sample's time.
            let (mut sample, mut flags, mut time): (Option<IMFSample>, u32, i64) = (None, 0, 0);
            for _ in 0..5 {
                reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)).unwrap();
                if sample.is_some() {
                    break;
                }
            }
            let buffer = sample.expect("a first frame").ConvertToContiguousBuffer().unwrap();
            // Rows bottom to top when the decoder names no stride, as RGB goes in Media Foundation.
            let kind = reader.GetCurrentMediaType(stream).unwrap();
            let stride = kind.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(-(width as i32 * 4), |stride| stride as i32);
            let mut data: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None).unwrap();
            let top = if stride < 0 { data.offset((height as isize - 1) * -stride as isize) } else { data };
            let pixel = |y: u32| {
                let at = top.offset(y as isize * stride as isize + (width / 2 * 4) as isize);
                [*at, *at.add(1), *at.add(2)]
            };
            let found = (pixel(height / 4), pixel(height * 3 / 4));
            buffer.Unlock().unwrap();
            found
        }
    }
}
