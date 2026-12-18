//! A full-screen video (`render` with fullscreen, Windows only): Studio's window grows so its
//! viewport fills the monitor the window is on, up to a video's widest, and goes back once the
//! video ends, with Studio's panels off screen meanwhile. It is never brought to the front. A wider
//! viewport would only be scaled down again, and Studio's default emulated screen (HD 1080) is that
//! wide, so its frames then land in the video pixel for pixel. Windows caps a window's height at
//! about the desktop's, so the viewport can fall short of that, keeping the monitor's shape.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
};

use crate::video::{MAX_WIDTH, Rect, failed, viewport_child, window_rect};

/// How often the viewport's rectangle is read while Studio lays it out, how long it must hold
/// still to count as laid out, and the longest that may take.
const POLL: Duration = Duration::from_millis(50);
const HELD: Duration = Duration::from_millis(250);
const SETTLE: Duration = Duration::from_secs(3);
/// How long Studio has to draw at its new size before the recording starts.
const DRAWN: Duration = Duration::from_millis(300);

/// Studio's window grown for a full-screen video, and where it goes back to when dropped.
pub(crate) struct FullScreen {
    window: HWND,
    was: Rect,
}

impl FullScreen {
    /// Grow Studio's `window` so its viewport, the child window `view` in size (see
    /// `viewport_child`), fills the window's monitor up to MAX_WIDTH: first by the size wanted
    /// beyond the viewport's, which Windows may cap, then trimmed to the monitor's shape, then
    /// moved so the viewport sits in the monitor's middle. Answers the viewport's new size. Sets
    /// this thread, the recording's own, to count each monitor's real pixels, as the capture does.
    pub(crate) fn fill(window: HWND, view: Option<(u32, u32)>) -> Result<(FullScreen, (u32, u32)), String> {
        // SAFETY: changes only how this thread counts pixels.
        let _ = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let viewport = view.and_then(|view| viewport_child(window, view)).ok_or(
            "Hangar could not find the viewport in Studio's window, so it can't make it fill the screen. Record \
             without fullscreen.",
        )?;
        let monitor = monitor_of(window).ok_or("Hangar could not tell which screen Studio is on")?;
        let full = FullScreen { window, was: rect_of(window)? };
        let (screen, middle) = (size(monitor), ((monitor.0 + monitor.2) / 2, (monitor.1 + monitor.3) / 2));
        let wanted = fitted((screen.0.min(MAX_WIDTH as i32), screen.1), screen);
        let shown = resize(window, viewport, rect_of(viewport)?, wanted, middle)?;
        // A panel takes the window's shape, while an emulated device's screen keeps its own.
        let (width, height) = size(shown);
        let shaped = fitted((width.min(wanted.0), height.min(wanted.1)), screen);
        let shown = resize(window, viewport, shown, shaped, middle)?;
        put(window, placed(rect_of(window)?, shown, size(shown), middle), SWP_NOSIZE)?;
        std::thread::sleep(DRAWN);
        let (width, height) = size(shown);
        Ok((full, (width.max(1) as u32, height.max(1) as u32)))
    }
}

impl Drop for FullScreen {
    fn drop(&mut self) {
        // A maximized window stays maximized while it grows, so this is all it takes.
        let _ = put(self.window, self.was, SET_WINDOW_POS_FLAGS(0));
    }
}

/// Grow or shrink `window` for its viewport, the child `viewport` now at `shown`, to be `wanted`
/// in size around `middle`, and answer where Studio then lays it out. Nothing when it is that
/// size already.
fn resize(window: HWND, viewport: HWND, shown: Rect, wanted: (i32, i32), middle: (i32, i32)) -> Result<Rect, String> {
    let (width, height) = size(shown);
    if (width - wanted.0).abs() <= 2 && (height - wanted.1).abs() <= 2 {
        return Ok(shown);
    }
    put(window, placed(rect_of(window)?, shown, wanted, middle), SET_WINDOW_POS_FLAGS(0))?;
    settled(viewport, shown)
}

/// The viewport's rectangle once Studio has laid it out after its window changed size. Studio
/// sizes the viewport a moment after its window, up to seconds later, so it is read until its size
/// differs from `before`'s and then holds still, for SETTLE at most.
fn settled(viewport: HWND, before: Rect) -> Result<Rect, String> {
    let begun = Instant::now();
    let (mut last, mut since) = (rect_of(viewport)?, Instant::now());
    loop {
        std::thread::sleep(POLL);
        let now = rect_of(viewport)?;
        if size(now) != size(last) {
            since = Instant::now();
        }
        last = now;
        let laid_out = size(last) != size(before) && since.elapsed() >= HELD;
        if laid_out || begun.elapsed() >= SETTLE {
            return Ok(last);
        }
    }
}

/// Where `window` goes for its viewport, now at `viewport`, to become `size` with its middle at
/// `middle`: the window grows or shrinks as much as the viewport, so the panels around it keep
/// their sizes.
fn placed(window: Rect, viewport: Rect, size: (i32, i32), middle: (i32, i32)) -> Rect {
    let (now, around) = (self::size(viewport), self::size(window));
    let (width, height) = (around.0 - now.0 + size.0, around.1 - now.1 + size.1);
    let left = middle.0 - size.0 / 2 - (viewport.0 - window.0);
    let top = middle.1 - size.1 / 2 - (viewport.1 - window.1);
    (left, top, left + width, top + height)
}

/// The largest size of `shape`'s shape that fits in `size`.
fn fitted(size: (i32, i32), shape: (i32, i32)) -> (i32, i32) {
    let (width, height) = (i64::from(size.0), i64::from(size.1));
    let (across, down) = (i64::from(shape.0.max(1)), i64::from(shape.1.max(1)));
    match width * down > height * across {
        true => ((height * across / down) as i32, size.1),
        false => (size.0, (width * down / across) as i32),
    }
}

fn size((left, top, right, bottom): Rect) -> (i32, i32) {
    (right - left, bottom - top)
}

fn rect_of(window: HWND) -> Result<Rect, String> {
    window_rect(window).ok_or_else(|| "Studio's window closed".to_string())
}

/// Move and size `window` to `rect` (`flags` may keep its size), never activating it or changing
/// its place among other windows.
fn put(window: HWND, (left, top, right, bottom): Rect, flags: SET_WINDOW_POS_FLAGS) -> Result<(), String> {
    let flags = flags | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    // SAFETY: a window handle; a closed window fails.
    unsafe { SetWindowPos(window, None, left, top, right - left, bottom - top, flags) }
        .map_err(failed("Resizing Studio's window"))
}

/// The screen rectangle of the monitor most of `window` is on.
fn monitor_of(window: HWND) -> Option<Rect> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries; `info` is the MONITORINFO GetMonitorInfoW fills.
    let found = unsafe { GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut info) };
    let monitor = info.rcMonitor;
    found.as_bool().then_some((monitor.left, monitor.top, monitor.right, monitor.bottom))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_viewport_grows_to_its_monitor_in_the_monitors_shape() {
        // An 841x473 viewport 18 across and 234 down in a 1280x891 window, filling a 2560x1440
        // monitor left of the main one: the window grows by as much, the viewport in the middle.
        let (window, viewport) = ((320, 55, 1600, 946), (338, 289, 1179, 762));
        assert_eq!(placed(window, viewport, (2560, 1440), (-1280, 720)), (-2578, -234, 421, 1624));
        // Windows capped the height, so a panel came out wider than the monitor's shape: trimmed.
        assert_eq!(fitted((2560, 1237), (2560, 1440)), (2199, 1237));
        // Taller than the shape is trimmed in height, and the shape itself is kept.
        assert_eq!(fitted((1920, 1200), (1920, 1080)), (1920, 1080));
        // A monitor wider than a video: as wide as the video, in the monitor's shape.
        assert_eq!(fitted((1920, 1440), (2560, 1440)), (1920, 1080));
        assert_eq!(fitted((2072, 1166), (2560, 1440)), (2072, 1165));
    }
}
