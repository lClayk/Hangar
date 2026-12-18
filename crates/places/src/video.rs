//! Video of a Studio window, for `render` with video (Windows only). Windows Graphics Capture takes
//! the window's frames and video_sound what that Studio plays, and Media Foundation's H.264 and AAC
//! encoders write them to an MP4; all come with Windows 10, so Hangar ships no encoder. A recording
//! runs on a thread of its own, within the call that asks for it, or from a call that starts it to
//! one that stops it, at most RECORD_SECS (see `Render::record`), with Studio's window grown to fill
//! the screen meanwhile for one asked full screen (see `fullscreen`). `window_still` takes one frame
//! the same way, for a still Studio cannot capture itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use hangar_control::{RECORD_SECS, Record, Render, Rendered, Video, VideoSound};
use hangar_server::render::{Frame, columns, tile};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIDeviceManager, IMFSinkWriter, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_D3D_MANAGER,
    MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Audio, MFMediaType_Video,
    MFNominalRange_16_235, MFSTARTUP_LITE, MFShutdown, MFStartup, MFVideoFormat_H264, MFVideoFormat_RGB32,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT601,
    MFVideoTransferMatrix_BT709, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetWindowRect, IsIconic, IsWindowVisible};
use windows::core::{BOOL, HSTRING, Interface};

use crate::fullscreen::FullScreen;
use crate::video_sound::{self, CHANNELS, Listener, RATE, Track};

/// Frames a second a video holds.
const FPS: u32 = 60;
/// A video's length when none is asked for, and the longest, in seconds.
const SECONDS: f64 = 5.0;
const MAX_SECONDS: f64 = 30.0;
/// The frames of a video's storyboard when none are asked for, and the most.
pub(crate) const FRAMES: u32 = 9;
pub(crate) const MAX_FRAMES: u32 = 16;
/// A video storyboard's width when none is asked for, and the widest.
pub(crate) const STORYBOARD_WIDTH: u32 = 1200;
pub(crate) const MAX_STORYBOARD_WIDTH: u32 = 1600;
/// 100-nanosecond units a frame lasts, as Media Foundation counts time.
pub(crate) const TICK: i64 = 10_000_000 / FPS as i64;
/// The widest video; a wider viewport is scaled down to this.
pub(crate) const MAX_WIDTH: u32 = 1920;
/// The threads that scale a frame down.
const FIT_THREADS: usize = 4;
/// Videos kept in the videos folder; older ones are deleted as new ones arrive.
const KEPT: usize = 5;
/// How far behind the frames sound is written, in 100 ns units: Windows hands it on a little after
/// it plays, and what is still missing then is written as silence.
const SOUND_LAG: i64 = 2_000_000;
/// The sound's bytes a second once encoded (192 kbit/s, the most Windows' AAC encoder takes).
const SOUND_BYTES: u32 = 24_000;
/// How long Studio's window may take to give its first frame.
const FIRST_FRAME: Duration = Duration::from_secs(3);

/// A rectangle on screen: left, top, right, bottom.
pub(crate) type Rect = (i32, i32, i32, i32);

/// A part of a window's capture, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// What to record: the main window (`window`, its raw handle) and sound of the Studio `pid`, the
/// sound made `gain` times as loud (see `studio_sound::Hush`), with the window grown to fill the
/// screen meanwhile when `fullscreen` (see `fullscreen`).
#[derive(Clone, Copy)]
pub struct Source {
    pub window: isize,
    pub pid: u32,
    pub gain: f32,
    pub fullscreen: bool,
}

/// What a recording made: the MP4 at `path`, `width` x `height`, `millis` long, `bytes` in size;
/// how many of its frames Studio `drawn` new; `stills` for a storyboard; whether it shows the
/// viewport alone rather than all of Studio's window; and what it holds of Studio's `sound`.
struct Recording {
    path: PathBuf,
    width: u32,
    height: u32,
    millis: u32,
    drawn: u32,
    bytes: u64,
    stills: Vec<Frame>,
    viewport: bool,
    sound: VideoSound,
}

/// A recording's controls, shared with the calls that start and stop it: `stop` ends it, and
/// `wait_begun` waits until it has its first frame, or has failed first.
#[derive(Default)]
pub struct Control {
    stop: AtomicBool,
    /// Some(true) once it has its first frame, Some(false) when it ended before.
    begun: (Mutex<Option<bool>>, Condvar),
}

impl Control {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn begin(&self, recording: bool) {
        let mut begun = self.begun.0.lock().unwrap_or_else(|p| p.into_inner());
        if begun.is_none() {
            *begun = Some(recording);
        }
        self.begun.1.notify_all();
    }

    /// Wait at most `longest` for the recording to have its first frame (true) or to fail first.
    pub fn wait_begun(&self, longest: Duration) -> bool {
        let begun = self.begun.0.lock().unwrap_or_else(|p| p.into_inner());
        let waited = self.begun.1.wait_timeout_while(begun, longest, |begun| begun.is_none());
        let (begun, _) = waited.unwrap_or_else(|p| p.into_inner());
        *begun == Some(true)
    }
}

/// How long a `render` with video records, in seconds: one started to run until stopped, at most.
fn seconds(call: &Render) -> f64 {
    match call.record {
        Some(_) => RECORD_SECS as f64,
        None => call.seconds.unwrap_or(SECONDS).clamp(0.5, MAX_SECONDS),
    }
}

/// The longest `render` may take to record what `call` asks: its length, and starting it.
pub fn longest(call: &Render) -> Duration {
    Duration::from_secs_f64(seconds(call)) + starting()
}

/// The longest a recording takes to start: making its encoder, then Studio's first frame.
pub fn starting() -> Duration {
    2 * FIRST_FRAME
}

/// `render` with video (see `Render::video`): a Studio recorded to an MP4 in the data folder's
/// videos, cropped to a viewport `view` in size where that finds it, with a storyboard of its frames
/// in renders. It records as long as the call asks, or with `Record::Start` until `control` stops it.
pub fn render(
    studio: Source,
    view: Option<(u32, u32)>,
    call: &Render,
    data_dir: &Path,
    control: Arc<Control>,
) -> Result<Rendered, String> {
    debug_assert!(call.record != Some(Record::Stop), "a stop ends a recording; it records nothing");
    let frames = call.frames.unwrap_or(FRAMES).clamp(2, MAX_FRAMES);
    let width = call.width.unwrap_or(STORYBOARD_WIDTH).clamp(64, MAX_STORYBOARD_WIDTH);
    let each = width / columns(frames as usize) as u32;
    let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis();
    let name = format!("video-{at}");
    let video = record(studio, view, seconds(call), control, frames, each, &data_dir.join("videos"), &name)?;
    let (image, board) = tile(&data_dir.join("renders"), &name, &video.stills, call.format, call.quality)?;
    let Recording { path, width, height, millis, drawn, bytes, viewport, sound, .. } = video;
    let video = Video { path, width, height, millis, fps: FPS, drawn, bytes, viewport, sound: Some(sound) };
    Ok(Rendered { images: vec![image], files: None, storyboard: Some(board), video: Some(video), window: None })
}

/// Record a Studio for `seconds`, or until `control` stops it, into `<folder>/<name>.mp4`, cropped to the
/// viewport when Studio's `view` size finds it there (see `viewport_area`), keeping `stills` frames
/// spread over it, `still_width` wide, for a storyboard. Blocks while it records; nothing of it runs
/// after. A failed recording leaves no file, and only a good one makes room for itself among the
/// kept videos.
#[allow(clippy::too_many_arguments)]
fn record(
    studio: Source,
    view: Option<(u32, u32)>,
    seconds: f64,
    control: Arc<Control>,
    stills: u32,
    still_width: u32,
    folder: &Path,
    name: &str,
) -> Result<Recording, String> {
    std::fs::create_dir_all(folder).map_err(|e| format!("Could not make {}: {e}", folder.display()))?;
    let path = folder.join(format!("{name}.mp4"));
    let file = path.clone();
    let ended = control.clone();
    let work = move || with_media(|| take(studio, view, seconds, &control, stills, still_width, file));
    let recorded = std::thread::spawn(work).join();
    // Failed before it began, if it had not begun.
    ended.begin(false);
    let recorded = recorded.unwrap_or_else(|_| Err("Recording Studio's window failed unexpectedly".to_string()));
    match &recorded {
        Ok(_) => prune(folder),
        // The thread has ended, so the encoder no longer holds the file open.
        Err(_) => _ = std::fs::remove_file(&path),
    }
    recorded
}

/// Keep COM's multithreaded apartment, which any thread that starts no COM of its own is in, for as
/// long as the process runs.
pub fn mta() {
    // The windows crate keeps WinRT factories (Direct3D11CaptureFramePool's) for the life of the
    // process. Were the multithreaded apartment to end with this thread, COM would unload their DLLs
    // and the next recording would call into freed code (the host crashed with an access violation).
    // So it lives as long as the process; the cookie is never given back.
    static MTA: OnceLock<bool> = OnceLock::new();
    // SAFETY: only adds a use of the apartment, never ended.
    MTA.get_or_init(|| unsafe { CoIncrementMTAUsage() }.is_ok());
}

/// Run `work` with COM started on this thread, and stop it after.
fn with_com<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    mta();
    // SAFETY: starts COM on this thread; CoUninitialize below balances it.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(failed("Starting COM"))?;
    let result = work();
    // SAFETY: balances the CoInitializeEx above.
    unsafe { CoUninitialize() };
    result
}

/// Run `work` with COM and Media Foundation started on this thread, and stop them after.
pub(crate) fn with_media<T>(work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    with_com(|| {
        // SAFETY: MFShutdown balances a start that succeeded.
        match unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) } {
            Ok(()) => {
                let result = work();
                let _ = unsafe { MFShutdown() };
                result
            }
            Err(error) => Err(failed("Starting Media Foundation")(error)),
        }
    })
}

/// What failed, with Windows' reason, as an error message.
pub(crate) fn failed(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |error| format!("{what} failed: {}", error.message())
}

/// The recording itself (see `record`): a frame each slot of 1/FPS seconds from Studio's first,
/// the newest Studio drew, or the one before again when it drew none since. Sound Windows cannot
/// record leaves a video without any.
fn take(
    studio: Source,
    view: Option<(u32, u32)>,
    seconds: f64,
    control: &Control,
    stills: u32,
    still_width: u32,
    path: PathBuf,
) -> Result<Recording, String> {
    let window = HWND(studio.window as *mut _);
    if minimized(window) {
        return Err("Studio's window is minimized, and Windows records nothing of a minimized window. Restore it, \
                    or render with seconds for a storyboard."
            .into());
    }
    // Grown until the capture ends; the viewport is then its new size.
    let (full, view) = match studio.fullscreen {
        true => {
            let (full, size) = FullScreen::fill(window, view)?;
            (Some(full), Some(size))
        }
        false => (None, view),
    };
    let capturing = Capturing::new(window, view, 2)?;
    let area = capturing.area;
    let (width, height) = video_size(area.width, area.height);
    let mut listener = Listener::start(studio.pid, studio.gain).map_err(failed("Recording its sound"));
    // Made first, as it takes about a second, in which the frames captured would go stale.
    let mut encoder = Encoder::create(&path, width, height, listener.is_ok())?;
    capturing.start()?;

    let slots = ((seconds * f64::from(FPS)).ceil() as u32).max(1);
    let mut kept = Stills::new(stills, still_width, slots);
    let (mut pixels, mut first, mut written, mut drawn) = (None::<Vec<u8>>, None::<Instant>, None::<u32>, 0);
    let mut track = Track::new(video_sound::now());
    let begun = Instant::now();
    loop {
        let mut newest = None;
        while let Ok(frame) = capturing.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        if let Some(frame) = newest {
            let taken = capturing.read(&frame)?;
            let size = (area.width, area.height);
            pixels = Some(if size == (width, height) { taken } else { fit(&taken, size, (width, height)) });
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
        let first = *first.get_or_insert_with(|| {
            track = Track::new(video_sound::now());
            Instant::now()
        });
        hear(&mut listener, &mut track);
        let slot = (first.elapsed().as_secs_f64() * f64::from(FPS)) as u32;
        if slot >= slots || (written.is_some() && control.stopped()) {
            break;
        }
        if written != Some(slot) {
            encoder.write(bgra, i64::from(slot) * TICK)?;
            encoder.write_sound(&mut track, i64::from(slot) * TICK - SOUND_LAG)?;
            if written.is_none() {
                control.begin(true);
            }
            written = Some(slot);
            kept.offer(bgra, (width, height), slot);
        }
        let next = first + Duration::from_secs_f64(f64::from(slot + 1) / f64::from(FPS));
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let viewport = capturing.viewport;
    drop(capturing);
    drop(full);
    let last = written.unwrap_or(0);
    // The last of the sound, up to the video's end.
    std::thread::sleep(Duration::from_millis(SOUND_LAG as u64 / 10_000));
    hear(&mut listener, &mut track);
    encoder.write_sound(&mut track, i64::from(last + 1) * TICK)?;
    encoder.finish()?;
    let sound = match listener {
        Err(why) => VideoSound::Missing(why),
        Ok(_) if track.silent() => VideoSound::Silent,
        Ok(_) => VideoSound::Recorded,
    };
    let stills = match &pixels {
        Some(bgra) => kept.spread(bgra, (width, height), last),
        None => Vec::new(),
    };
    let bytes = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    let millis = (last + 1) * 1000 / FPS;
    Ok(Recording { path, width, height, millis, drawn, bytes, stills, viewport, sound })
}

/// A still of Studio's `window` (its raw handle), for a `render` Studio could not capture itself:
/// one frame of it, cropped to the viewport when Studio's `view` size finds it there (see
/// `viewport_area`), `width` wide at most. Answers whether it shows the viewport alone. Taken on a
/// thread of its own, as a recording is; nothing of it runs after.
pub fn window_still(window: isize, view: Option<(u32, u32)>, width: u32) -> Result<(Frame, bool), String> {
    let work = move || with_com(|| grab(HWND(window as *mut _), view, width));
    let taken = std::thread::spawn(work).join();
    taken.unwrap_or_else(|_| Err("Capturing Studio's window failed unexpectedly".to_string()))
}

/// The still itself (see `window_still`): the first frame Windows gives of the window.
fn grab(window: HWND, view: Option<(u32, u32)>, width: u32) -> Result<(Frame, bool), String> {
    if minimized(window) {
        return Err("Studio's window is minimized, and Windows captures nothing of a minimized window".into());
    }
    let capturing = Capturing::new(window, view, 1)?;
    capturing.start()?;
    let begun = Instant::now();
    let frame = loop {
        match capturing.pool.TryGetNextFrame() {
            Ok(frame) => break frame,
            Err(_) if begun.elapsed() > FIRST_FRAME => {
                return Err("Studio's window gave Windows no frame in 3 s; it may be off screen".into());
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let (area, viewport) = (capturing.area, capturing.viewport);
    let bgra = capturing.read(&frame)?;
    Ok((still(&bgra, (area.width, area.height), width, 0), viewport))
}

/// Whether a window is minimized, when Windows gives no frames of it. A closed window reads as not
/// minimized, and fails as it is captured.
fn minimized(window: HWND) -> bool {
    // SAFETY: a plain query.
    unsafe { IsIconic(window) }.as_bool()
}

/// Windows Graphics Capture of a window, set up to read `area` of its frames, which are `capture`
/// in size: the viewport when `viewport`, else all of the window, cropped by any odd pixel (H.264
/// needs even sides). Stops capturing when dropped.
struct Capturing {
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    capture: (u32, u32),
    area: Area,
    viewport: bool,
}

impl Capturing {
    /// Ready to capture `window`, keeping at most `buffers` frames, cropped to the viewport when
    /// Studio's `view` size finds it there (see `viewport_area`). Captures nothing until `start`.
    fn new(window: HWND, view: Option<(u32, u32)>, buffers: i32) -> Result<Capturing, String> {
        let (device, context) = d3d()?;
        let fail = failed("Capturing Studio's window");
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        // SAFETY: `window` is a window handle; a closed one fails.
        let item = interop.and_then(|interop| unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(window) });
        let item = item.map_err(&fail)?;
        let size = item.Size().map_err(&fail)?;
        let capture = (size.Width.max(1) as u32, size.Height.max(1) as u32);
        let found = view.and_then(|view| find_viewport(window, view, capture));
        let area = found.unwrap_or(Area { x: 0, y: 0, width: capture.0, height: capture.1 });
        // Cropped by the odd pixel a video cannot have, so most frames are written as they are read.
        let area = Area { width: even(area.width), height: even(area.height), ..area };
        let staging = staging(&device, area)?;
        let (winrt, format) = (winrt_device(&device).map_err(&fail)?, DirectXPixelFormat::B8G8R8A8UIntNormalized);
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, buffers, size).map_err(&fail)?;
        let session = pool.CreateCaptureSession(&item).map_err(&fail)?;
        // Where Windows lets it: no cursor (Windows 10 2004 on), no yellow border (Windows 11).
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        Ok(Capturing { context, staging, pool, session, capture, area, viewport: found.is_some() })
    }

    fn start(&self) -> Result<(), String> {
        self.session.StartCapture().map_err(failed("Starting the capture"))
    }

    /// A frame's pixels in `area`, as BGRA rows (see `read`).
    fn read(&self, frame: &Direct3D11CaptureFrame) -> Result<Vec<u8>, String> {
        read(&self.context, &self.staging, frame, self.area, self.capture)
    }
}

impl Drop for Capturing {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Lay what Studio played since the last call on `track`; a listener that fails stops listening,
/// with why.
fn hear(listener: &mut Result<Listener, String>, track: &mut Track) {
    if let Ok(working) = listener
        && let Err(error) = working.collect(track)
    {
        *listener = Err(failed("Recording its sound")(error));
    }
}

/// A Direct3D device to copy frames with: the GPU's, or WARP, Direct3D's software one, without.
fn d3d() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let make = |driver| make_device(driver, D3D11_CREATE_DEVICE_BGRA_SUPPORT);
    make(D3D_DRIVER_TYPE_HARDWARE).or_else(|_| make(D3D_DRIVER_TYPE_WARP)).map_err(failed("Starting Direct3D"))
}

/// The GPU, for Media Foundation to convert and encode frames on.
fn gpu() -> windows::core::Result<IMFDXGIDeviceManager> {
    let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
    let (device, _) = make_device(D3D_DRIVER_TYPE_HARDWARE, flags)?;
    let (mut token, mut manager) = (0, None);
    // SAFETY: valid out pointers. Media Foundation uses the device from threads of its own, so it is
    // protected for that.
    unsafe {
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(windows::core::Error::empty)?;
        manager.ResetDevice(&device, token)?;
        Ok(manager)
    }
}

/// A Direct3D device of `driver` and its context.
fn make_device(
    driver: D3D_DRIVER_TYPE,
    flags: D3D11_CREATE_DEVICE_FLAG,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context): (Option<ID3D11Device>, Option<ID3D11DeviceContext>) = (None, None);
    // SAFETY: valid out pointers, with no adapter or software module.
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    device.zip(context).ok_or_else(windows::core::Error::empty)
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
    let (mut bounds, size) = (RECT::default(), size_of::<RECT>() as u32);
    // SAFETY: `bounds` is the RECT DWMWA_EXTENDED_FRAME_BOUNDS writes.
    unsafe { DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut bounds).cast(), size) }.ok()?;
    let children: Vec<Rect> = children(window).into_iter().map(|(_, rect)| rect).collect();
    let bounds = (bounds.left, bounds.top, bounds.right, bounds.bottom);
    viewport_area(bounds, &children, view, dpi_scale(window), capture)
}

/// The child window of Studio's `window` that is its viewport, `view` in size (see `viewport_rect`).
pub(crate) fn viewport_child(window: HWND, view: (u32, u32)) -> Option<HWND> {
    let children = children(window);
    let rects: Vec<Rect> = children.iter().map(|(_, rect)| *rect).collect();
    let found = viewport_rect(&rects, view, dpi_scale(window))?;
    // Of Qt's windows nested in each other, one size, the outermost.
    children.into_iter().find(|(_, rect)| *rect == found).map(|(child, _)| child)
}

/// A window's rectangle on screen.
pub(crate) fn window_rect(window: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: a plain query; a destroyed window fails.
    unsafe { GetWindowRect(window, &mut rect) }.ok()?;
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// The child windows of `window` on screen, parents before their children, with their rectangles.
fn children(window: HWND) -> Vec<(HWND, Rect)> {
    unsafe extern "system" fn each(child: HWND, found: LPARAM) -> BOOL {
        // SAFETY: a plain query, and `found` is the Vec passed to EnumChildWindows below, alive for
        // the whole call.
        unsafe {
            if IsWindowVisible(child).as_bool()
                && let Some(rect) = window_rect(child)
            {
                (*(found.0 as *mut Vec<(HWND, Rect)>)).push((child, rect));
            }
        }
        BOOL(1)
    }
    let mut children: Vec<(HWND, Rect)> = Vec::new();
    let found = LPARAM(&mut children as *mut Vec<(HWND, Rect)> as isize);
    // SAFETY: the callback only pushes to `children`, which outlives the call.
    let _ = unsafe { EnumChildWindows(Some(window), Some(each), found) };
    children
}

/// The window's DPI scale, 1.0 at 96 DPI.
fn dpi_scale(window: HWND) -> f64 {
    // SAFETY: a plain query; 0 when it fails.
    let dpi = unsafe { GetDpiForWindow(window) };
    if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
}

/// Where the viewport sits in a `capture` (its size in pixels) of Studio's window, whose screen
/// rectangle is `window`: the child `viewport_rect` finds, mapped into the capture's pixels.
fn viewport_area(window: Rect, children: &[Rect], view: (u32, u32), scale: f64, capture: (u32, u32)) -> Option<Area> {
    let (left, top, right, bottom) = viewport_rect(children, view, scale)?;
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

/// The viewport's rectangle among a Studio window's `children`: the one child `view` viewport
/// pixels in size. Studio may count those scaled or not, and Hangar's own DPI awareness may scale
/// the rectangles, so a size `scale` (the window's DPI scale) times larger or smaller matches too.
/// Studio may also draw a larger screen than fits (1920 x 1080 pixels in a panel 841 wide), so
/// without a match by size, a child of the same shape counts. None when no child, or several
/// apart, match.
fn viewport_rect(children: &[Rect], view: (u32, u32), scale: f64) -> Option<Rect> {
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
    let [rect] = found[..] else { return None };
    Some(rect)
}

/// A video's size for a viewport `width` x `height`: no wider than MAX_WIDTH, keeping its shape,
/// with even sides, as H.264 needs.
fn video_size(width: u32, height: u32) -> (u32, u32) {
    let (width, height) = match width > MAX_WIDTH {
        true => (MAX_WIDTH, (u64::from(height) * u64::from(MAX_WIDTH) / u64::from(width)) as u32),
        false => (width, height),
    };
    (even(width), even(height))
}

/// `side` without its odd pixel: H.264 needs even sides.
fn even(side: u32) -> u32 {
    (side & !1).max(2)
}

/// `pixels` (4 bytes each), `from` in size, averaged down to `to` in size. On a few threads, as a
/// 4K viewport would take most of a frame's time on one.
fn fit(pixels: &[u8], from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
    let (from_width, from_height) = (from.0 as usize, from.1 as usize);
    let (to_width, to_height) = (to.0 as usize, to.1 as usize);
    let columns: Vec<(usize, usize)> = (0..to_width).map(|x| span(x, from_width, to_width)).collect();
    let fit_row = |y: usize, line: &mut [u8], sums: &mut [[u32; 4]]| {
        let (top, bottom) = span(y, from_height, to_height);
        sums.fill([0; 4]);
        for row in pixels.chunks_exact(from_width * 4).take(bottom).skip(top) {
            let row = row.as_chunks::<4>().0;
            for (sum, (left, right)) in sums.iter_mut().zip(&columns) {
                for pixel in &row[*left..*right] {
                    for (total, value) in sum.iter_mut().zip(pixel) {
                        *total += u32::from(*value);
                    }
                }
            }
        }
        for ((pixel, sum), (left, right)) in line.as_chunks_mut::<4>().0.iter_mut().zip(sums).zip(&columns) {
            let count = ((bottom - top) * (right - left)) as u32;
            *pixel = sum.map(|total| (total / count) as u8);
        }
    };
    let mut fitted = vec![0; to_width * to_height * 4];
    let band = to_height.div_ceil(FIT_THREADS);
    std::thread::scope(|scope| {
        for (index, lines) in fitted.chunks_mut(band * to_width * 4).enumerate() {
            let fit_row = &fit_row;
            scope.spawn(move || {
                let mut sums = vec![[0u32; 4]; to_width];
                for (row, line) in lines.chunks_exact_mut(to_width * 4).enumerate() {
                    fit_row(index * band + row, line, &mut sums);
                }
            });
        }
    });
    fitted
}

/// The source pixels, of `from`, that pixel `at` of `to` covers: at least one.
fn span(at: usize, from: usize, to: usize) -> (usize, usize) {
    let start = at * from / to;
    (start, ((at + 1) * from / to).clamp(start + 1, from))
}

/// A storyboard's stills, kept as a video records, `width` wide, without knowing where it ends: one
/// every `step` slots from the first, and once there are twice `count`, every other one is dropped
/// and `step` doubled, so however long it runs they stay spread over it and few.
struct Stills {
    count: u32,
    width: u32,
    step: u32,
    kept: Vec<(u32, Frame)>,
}

impl Stills {
    /// For a video at most `slots` long: a still every tenth of a second, or more often when that
    /// would give fewer than twice `count` (a short video).
    fn new(count: u32, width: u32, slots: u32) -> Self {
        let step = (FPS / 10).min(slots / (2 * count.max(1))).max(1);
        Stills { count, width, step, kept: Vec::new() }
    }

    /// Keep frame `slot` (BGRA, `size`) when a still is due.
    fn offer(&mut self, bgra: &[u8], size: (u32, u32), slot: u32) {
        if self.kept.last().is_some_and(|(last, _)| slot < last + self.step) {
            return;
        }
        self.kept.push((slot, still(bgra, size, self.width, slot * 1000 / FPS)));
        if self.kept.len() >= 2 * self.count as usize {
            self.kept = std::mem::take(&mut self.kept).into_iter().step_by(2).collect();
            self.step *= 2;
        }
    }

    /// `count` stills spread from the first to the video's `last` slot (its frame `bgra`), fewer
    /// when it was too short for that many.
    fn spread(mut self, bgra: &[u8], size: (u32, u32), last: u32) -> Vec<Frame> {
        if self.kept.last().is_none_or(|(slot, _)| *slot < last) {
            self.kept.push((last, still(bgra, size, self.width, last * 1000 / FPS)));
        }
        let picked = still_slots(self.kept.len() as u32, self.count);
        let kept = self.kept.into_iter().enumerate();
        kept.filter(|(index, _)| picked.contains(&(*index as u32))).map(|(_, (_, frame))| frame).collect()
    }
}

/// The slots, of a video `slots` frames long, a storyboard of `count` stills takes: spread evenly
/// from the first to the last.
fn still_slots(slots: u32, count: u32) -> Vec<u32> {
    let last = u64::from(slots.saturating_sub(1));
    let gaps = u64::from(count.saturating_sub(1)).max(1);
    (0..u64::from(count)).map(|index| (index * last / gaps) as u32).collect()
}

/// A still of a frame (BGRA, `size`), `width` wide at most, taken `at` milliseconds into its video.
pub(crate) fn still(bgra: &[u8], size: (u32, u32), width: u32, at: u32) -> Frame {
    let width = width.clamp(1, size.0);
    let height = ((u64::from(size.1) * u64::from(width) / u64::from(size.0)) as u32).max(1);
    let fitted = fit(bgra, size, (width, height));
    let rgba = fitted.as_chunks::<4>().0.iter().flat_map(|[b, g, r, _]| [*r, *g, *b, 255]).collect();
    Frame { width, height, rgba, label: None, at }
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
/// second, and its AAC encoder from the sound of a track. Needs COM and Media Foundation started on
/// its thread (see `with_media`).
pub(crate) struct Encoder {
    writer: IMFSinkWriter,
    stream: u32,
    width: u32,
    height: u32,
    /// The sound's stream, when it has one, and how many samples of it are written.
    sound: Option<(u32, usize)>,
}

impl Encoder {
    /// Start writing `path`, `width` x `height`, both even, with `sound` or without: on the GPU, or
    /// where it cannot, on the CPU.
    pub(crate) fn create(path: &Path, width: u32, height: u32, sound: bool) -> Result<Encoder, String> {
        let start = |gpu| Encoder::start(path, width, height, sound, gpu);
        gpu().ok().and_then(|gpu| start(Some(gpu)).ok()).map_or_else(|| start(None), Ok)
    }

    fn start(
        path: &Path,
        width: u32,
        height: u32,
        sound: bool,
        gpu: Option<IMFDXGIDeviceManager>,
    ) -> Result<Encoder, String> {
        let fail = failed("Starting the video encoder");
        let pair = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        // About a tenth of a bit a pixel: plenty for a game's view.
        let bitrate = (u64::from(width) * u64::from(height) * u64::from(FPS) / 10).clamp(1_000_000, 20_000_000) as u32;
        // SAFETY: Media Foundation calls with valid arguments; the writer keeps what it needs.
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 2).map_err(&fail)?;
            let attributes = attributes.ok_or("Starting the video encoder failed")?;
            attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).map_err(&fail)?;
            if let Some(gpu) = gpu {
                attributes.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, &gpu).map_err(&fail)?;
            }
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
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32).map_err(&fail)?;
            // Named in the file, as players guess other colors for a video less than 720 high. The
            // converter Media Foundation puts before the encoder turns RGB into YUV by BT.601 below
            // 720 lines and BT.709 from there, whatever the types say, so the file names that.
            let matrix = if height < 720 { MFVideoTransferMatrix_BT601 } else { MFVideoTransferMatrix_BT709 };
            output.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32).map_err(&fail)?;
            output.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32).map_err(&fail)?;
            output.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32).map_err(&fail)?;
            output.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32).map_err(&fail)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(&fail)?;
            // Rows top to bottom; RGB in Media Foundation is bottom to top unless told.
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width * 4).map_err(&fail)?;
            let stream = writer.AddStream(&output).map_err(&fail)?;
            writer.SetInputMediaType(stream, &input, None).map_err(&fail)?;
            let sound = match sound {
                true => Some((add_sound(&writer).map_err(failed("Starting the sound encoder"))?, 0)),
                false => None,
            };
            writer.BeginWriting().map_err(&fail)?;
            Ok(Encoder { writer, stream, width, height, sound })
        }
    }

    /// Add a frame of BGRA pixels at `time`, in 100 ns units from the start.
    pub(crate) fn write(&self, bgra: &[u8], time: i64) -> Result<(), String> {
        let fail = failed("Encoding a frame");
        let length = self.width * self.height * 4;
        if bgra.len() != length as usize {
            return Err(format!("A frame of {} bytes for a {}x{} video", bgra.len(), self.width, self.height));
        }
        self.add(self.stream, bgra, time, TICK).map_err(fail)
    }

    /// Add what `track` holds since the last call, up to `time` in 100 ns units from the start.
    fn write_sound(&mut self, track: &mut Track, time: i64) -> Result<(), String> {
        let Some((stream, written)) = self.sound else { return Ok(()) };
        let ticks = |samples: usize| samples as i64 * 10_000_000 / i64::from(RATE);
        let end = (time.max(0) * i64::from(RATE) / 10_000_000) as usize;
        if end <= written {
            return Ok(());
        }
        let pcm = track.span(written, end).iter().flatten();
        let pcm: Vec<u8> = pcm.flat_map(|side| ((side * 32_767.0) as i16).to_le_bytes()).collect();
        let (start, length) = (ticks(written), ticks(end) - ticks(written));
        self.add(stream, &pcm, start, length).map_err(failed("Encoding the sound"))?;
        self.sound = Some((stream, end));
        Ok(())
    }

    /// Add `data` to `stream`, at `time` for `length`, both in 100 ns units.
    fn add(&self, stream: u32, data: &[u8], time: i64, length: i64) -> windows::core::Result<()> {
        // SAFETY: the buffer is locked, as long as `data`, while that is copied into it.
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut to: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut to, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), to, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(length)?;
            self.writer.WriteSample(stream, &sample)
        }
    }

    /// Finish the file.
    pub(crate) fn finish(self) -> Result<(), String> {
        // SAFETY: a plain call on a live writer.
        unsafe { self.writer.Finalize() }.map_err(failed("Finishing the video"))
    }
}

/// Give `writer` a stream of sound: AAC in the file, from samples as a `Track` holds them.
fn add_sound(writer: &IMFSinkWriter) -> windows::core::Result<u32> {
    let align = u32::from(CHANNELS) * 2;
    let kind = |format, bytes: u32| {
        // SAFETY: plain calls on a media type made here.
        unsafe {
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
            kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
            kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(CHANNELS))?;
            kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            kind.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
            Ok::<_, windows::core::Error>(kind)
        }
    };
    let (output, input) = (kind(MFAudioFormat_AAC, SOUND_BYTES)?, kind(MFAudioFormat_PCM, RATE * align)?);
    // SAFETY: plain calls on live objects, before the writer begins.
    unsafe {
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, align)?;
        let stream = writer.AddStream(&output)?;
        writer.SetInputMediaType(stream, &input, None)?;
        Ok(stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video_sound::Sample;
    use windows::Win32::Media::MediaFoundation::{
        IMFSample, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
        MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFCreateSourceReaderFromURL,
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
        // Halving averages each 2x2 block.
        let block = [0u8, 0, 0, 0, 4, 4, 4, 4, 8, 8, 8, 8, 12, 12, 12, 12];
        assert_eq!(fit(&block, (2, 2), (1, 1)), [6, 6, 6, 6]);
        // Rows of 3 pixels into 2: the first covers one, the second the two after it.
        let rows = [[0u8; 4], [10; 4], [20; 4], [40; 4], [50; 4], [70; 4]].concat();
        assert_eq!(fit(&rows, (3, 2), (2, 1)), [[20; 4], [37; 4]].concat());
        assert_eq!(still_slots(150, 9), [0, 18, 37, 55, 74, 93, 111, 130, 149]);
    }

    #[test]
    fn a_storyboard_spreads_over_however_long_a_video_ran() {
        let pixels = [0u8; 16];
        // Half a second asked for, and a recording that could run 2 minutes stopped early or not.
        for (slots, ran) in [(30, 30), (7200, 100), (7200, 7200)] {
            let mut stills = Stills::new(9, 2, slots);
            (0..ran).for_each(|slot| stills.offer(&pixels, (2, 2), slot));
            let at: Vec<u32> = stills.spread(&pixels, (2, 2), ran - 1).iter().map(|still| still.at).collect();
            assert_eq!((at.len(), at[0], at[8]), (9, 0, (ran - 1) * 1000 / FPS));
            let even = at[8] / 8;
            let spread = at.windows(2).all(|pair| pair[1] > pair[0] && pair[1] - pair[0] <= 2 * even + 1000 / FPS);
            assert!(spread, "{at:?}");
        }
    }

    #[test]
    fn a_failed_recording_leaves_no_file_and_deletes_no_video() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..=KEPT {
            std::fs::write(dir.path().join(format!("video-{index}.mp4")), b"kept").unwrap();
        }
        // No window to record, so it fails.
        let control = Arc::new(Control::default());
        let failed = record(
            Source { window: 0, pid: 0, gain: 1.0, fullscreen: false },
            None,
            0.5,
            control,
            2,
            64,
            dir.path(),
            "video-new",
        );
        assert!(failed.is_err());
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
            let encoder = Encoder::create(&path, width, height, false)?;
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

    #[test]
    fn a_video_holds_the_sound_where_it_played() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tone.mp4");
        // Two seconds of black with a 440 Hz tone on the left from 1 s to 1.5 s.
        let (slots, tone) = (2 * FPS, RATE as usize..RATE as usize * 3 / 2);
        let wave = |at: usize| (f64::from(at as u32) * 440.0 * std::f64::consts::TAU / f64::from(RATE)).sin();
        let tone: Vec<Sample> = tone.map(|at| [(wave(at) * 0.3) as f32, 0.0]).collect();
        let heard = with_media(|| {
            let mut track = Track::new(0);
            track.add(Some(10_000_000), &tone);
            let mut encoder = Encoder::create(&path, 160, 96, true)?;
            for slot in 0..slots {
                encoder.write(&[0; 160 * 96 * 4], i64::from(slot) * TICK)?;
                encoder.write_sound(&mut track, i64::from(slot) * TICK - SOUND_LAG)?;
            }
            encoder.write_sound(&mut track, i64::from(slots) * TICK)?;
            encoder.finish()?;
            Ok(samples(&path))
        })
        .unwrap();
        let loud = |side: usize| heard.iter().position(|sample| sample[side].unsigned_abs() > 5_000);
        let start = loud(0).expect("a tone") as f64 / f64::from(RATE);
        let end = heard.iter().rposition(|sample| sample[0].unsigned_abs() > 5_000).unwrap() as f64 / f64::from(RATE);
        assert!((start - 1.0).abs() < 0.01 && (end - 1.5).abs() < 0.01, "heard from {start} s to {end} s");
        assert_eq!(loud(1), None, "the right side is silent");
        let length = heard.len() as f64 / f64::from(RATE);
        assert!((length - 2.0).abs() < 0.1, "as long as the video: {length} s");
    }

    /// The sound of an MP4, decoded with Media Foundation's source reader.
    fn samples(path: &Path) -> Vec<[i16; 2]> {
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path), None).unwrap();
            let stream = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
            let wanted = MFCreateMediaType().unwrap();
            wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).unwrap();
            wanted.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).unwrap();
            reader.SetCurrentMediaType(stream, None, &wanted).unwrap();
            let mut found = Vec::new();
            loop {
                let (mut sample, mut flags, mut time): (Option<IMFSample>, u32, i64) = (None, 0, 0);
                reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)).unwrap();
                let Some(sample) = sample else { break };
                let buffer = sample.ConvertToContiguousBuffer().unwrap();
                let (mut data, mut length) = (std::ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut length)).unwrap();
                found.extend_from_slice(std::slice::from_raw_parts(data as *const [i16; 2], length as usize / 4));
                buffer.Unlock().unwrap();
            }
            found
        }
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
