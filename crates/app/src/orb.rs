//! Agent orbs: each agent's status as a small lit sphere, its mark in the sidebar, lists, menus and
//! its page title. Every status has its own form, so it reads without its color: Queued is an empty
//! glass orb in a dashed ring, Running a half-lit orb, Waiting a lit orb with an alert mark inside
//! a ring, Done a check, Failed a cross, Ended a dash.
//!
//! GPUI draws no radial gradients, so orbs are shaded here, per pixel in linear light with 4x4
//! samples, at the device pixel size they show at. Each (status, size, palette) is shaded once and
//! kept as an image, so a still orb is one cached texture and costs nothing at rest. A status
//! change plays `arrive` once. The running agent's page title shows the one live orb (`LiveOrb`),
//! its light turning at `FPS` while it is on screen in the active window.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::TAU;
use std::mem;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::*;
use hangar_core::Status;
use image::{Frame, RgbaImage};

use crate::theme::c;

/// The live orb's frame rate, and the frames in one turn of its light (3.2 s).
const FPS: u64 = 15;
const FRAMES: usize = 48;

/// The sphere's radius, the alert ring's span, and the queued ring's span, in a box from -1 to 1.
const RADIUS: f32 = 0.76;
const RING: (f32, f32) = (0.88, 1.0);
const DASHED: (f32, f32) = (0.56, 0.76);
/// Samples per pixel along each axis.
const SAMPLES: u32 = 4;

/// How a status shades, apart from its color.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// An empty glass orb in a dashed ring.
    Glass,
    /// Lit from one side, the other in shadow.
    Half,
    /// Lit from the upper left.
    Lit,
}

#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Alert,
    Check,
    Cross,
    Dash,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Layer {
    Body,
    Mark,
}

struct Look {
    color: u32,
    form: Form,
    mark: Option<Mark>,
    /// A ring around the orb: the agent needs you.
    ring: bool,
}

fn look(status: Status) -> Look {
    let p = c();
    let lit = |color, mark| Look { color, form: Form::Lit, mark: Some(mark), ring: false };
    match status {
        Status::Queued => Look { color: p.faint, form: Form::Glass, mark: None, ring: false },
        Status::Running => Look { color: p.yellow, form: Form::Half, mark: None, ring: false },
        Status::Waiting => Look { ring: true, ..lit(p.orange, Mark::Alert) },
        Status::Done => lit(p.violet, Mark::Check),
        Status::Failed => lit(p.red, Mark::Cross),
        Status::Ended => lit(p.faint, Mark::Dash),
    }
}

type Rgb = [f32; 3];
/// A premultiplied color and its coverage.
type Rgba = [f32; 4];

fn linear(color: u32) -> Rgb {
    [16, 8, 0].map(|shift| {
        let v = ((color >> shift) & 0xff) as f32 / 255.;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    })
}

fn encode(v: f32) -> u8 {
    let v = v.clamp(0., 1.);
    let s = if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1. / 2.4) - 0.055 };
    (s * 255.).round() as u8
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * t)
}

fn scale(a: Rgb, k: f32) -> Rgb {
    a.map(|v| v * k)
}

fn unit(v: [f32; 3]) -> [f32; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    v.map(|x| x / len)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn smoothstep(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// `color` at `alpha` laid over `under`.
fn over(under: Rgba, color: Rgb, alpha: f32) -> Rgba {
    let keep = 1. - alpha;
    [
        color[0] * alpha + under[0] * keep,
        color[1] * alpha + under[1] * keep,
        color[2] * alpha + under[2] * keep,
        alpha + under[3] * keep,
    ]
}

/// The sphere's color and coverage at surface normal `n`, `inside` device pixels in from its
/// edge, its light turned `turn` (0 to 1) for a half orb. Shading stays in the status's own hue,
/// deepening away from the light, like glass: a lit top edge as on Hangar's raised surfaces,
/// and light gathered on the far inner edge, never a glossy highlight.
fn shade(look: &Look, base: Rgb, n: [f32; 3], inside: f32, turn: f32) -> (Rgb, f32) {
    let white = [1.; 3];
    let above = unit([-0.35, 0.75, 0.55]);
    // A one pixel rim along the top edge, catching light from above.
    let rim = (1. - inside).clamp(0., 1.) * smoothstep(0., 0.9, n[1]);
    let body = || {
        // Brightest toward the light, deepening to a darker limb.
        let wrap = (dot(n, above) + 1.) / 2.;
        let core = mix(scale(base, 1.1), white, 0.1 * smoothstep(0.85, 1., wrap));
        let mut color = mix(scale(base, 0.4), core, smoothstep(0.15, 1., wrap));
        // Light passing through the glass gathers on the far inner edge.
        let toward = -(n[0] * above[0] + n[1] * above[1]) / (n[0] * n[0] + n[1] * n[1]).sqrt().max(1e-3);
        let caustic = smoothstep(0.3, 1., toward) * smoothstep(0.35, 0.8, 1. - n[2]) * smoothstep(0.6, 2., inside);
        color = mix(color, scale(base, 0.95), 0.55 * caustic);
        color = scale(color, 0.8 + 0.2 * smoothstep(0., 1.5, inside));
        mix(color, white, 0.42 * rim)
    };
    match look.form {
        Form::Lit => (body(), 1.),
        Form::Half => {
            // Light from the side, square to the view: the terminator always halves the orb, and
            // turning the light turns the line, clockwise.
            let angle = -turn * TAU;
            let side = n[0] * angle.cos() + n[1] * angle.sin();
            let day = smoothstep(-0.07, 0.07, side);
            let lit = mix(
                scale(base, 0.5),
                mix(scale(base, 1.1), white, 0.08 * smoothstep(0.8, 1., side)),
                side.max(0.).powf(0.6),
            );
            let edge = (1. - inside).clamp(0., 1.);
            let night = scale(base, 0.12 + 0.14 * edge);
            let color = scale(mix(night, lit, day), 0.8 + 0.2 * smoothstep(0., 1.5, inside));
            (mix(color, white, 0.42 * rim * day), 1.)
        }
        // Empty: only a breath of the color inside its dashed ring.
        Form::Glass => (base, 0.08),
    }
}

/// Distance from `p` to the segment `a`-`b`.
fn segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (ab, ap) = ([b[0] - a[0], b[1] - a[1]], [p[0] - a[0], p[1] - a[1]]);
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / (ab[0] * ab[0] + ab[1] * ab[1])).clamp(0., 1.);
    let (dx, dy) = (ap[0] - ab[0] * t, ap[1] - ab[1] * t);
    (dx * dx + dy * dy).sqrt()
}

/// Whether box point `p` is inside `mark`. Marks are drawn on a 16 unit grid like the icons, and
/// fit the sphere.
fn inks(mark: Mark, p: [f32; 2]) -> bool {
    let k = RADIUS / 0.8;
    let at = |x: f32, y: f32| [(x - 8.) / 8. * k, (y - 8.) / 8. * k];
    let stroke =
        |width: f32, lines: &[([f32; 2], [f32; 2])]| lines.iter().any(|&(a, b)| segment(p, a, b) <= width / 16. * k);
    match mark {
        Mark::Check => stroke(1.7, &[(at(5.3, 8.2), at(7.1, 10.)), (at(7.1, 10.), at(10.7, 6.2))]),
        Mark::Cross => stroke(1.7, &[(at(5.75, 5.75), at(10.25, 10.25)), (at(10.25, 5.75), at(5.75, 10.25))]),
        Mark::Dash => stroke(1.7, &[(at(5.4, 8.), at(10.6, 8.))]),
        Mark::Alert => {
            stroke(1.8, &[(at(8., 4.6), at(8., 8.7))]) || {
                let dot = at(8., 11.1);
                ((p[0] - dot[0]).powi(2) + (p[1] - dot[1]).powi(2)).sqrt() <= 1.05 / 8. * k
            }
        }
    }
}

/// One sample of `layer` at box point `p` (-1 to 1, y down).
/// `pixel` is one device pixel in box units.
fn sample(look: &Look, base: Rgb, layer: Layer, p: [f32; 2], pixel: f32, turn: f32) -> Rgba {
    let r = (p[0] * p[0] + p[1] * p[1]).sqrt();
    let mut out = [0.; 4];
    match layer {
        Layer::Body => {
            if look.ring && (RING.0..=RING.1).contains(&r) {
                out = over(out, base, 1.);
            }
            if look.form == Form::Glass && (DASHED.0..=DASHED.1).contains(&r) {
                let around = (p[1].atan2(p[0]) / TAU + 1.).fract();
                if (around * 10.).fract() < 0.6 {
                    out = over(out, base, 1.);
                }
            } else if r < if look.form == Form::Glass { DASHED.0 } else { RADIUS } {
                let (x, y) = (p[0] / RADIUS, -p[1] / RADIUS);
                let n = [x, y, (1. - x * x - y * y).max(0.).sqrt()];
                let (color, alpha) = shade(look, base, n, (RADIUS - r) / pixel, turn);
                out = over(out, color, alpha);
            }
        }
        Layer::Mark => {
            if look.mark.is_some_and(|mark| inks(mark, p)) {
                out = over(out, scale(base, 0.09), 1.);
            }
        }
    }
    out
}

/// `layer` of `look`, shaded into a `size` pixel square, straight alpha RGBA.
fn paint(look: &Look, size: u32, layer: Layer, turn: f32) -> RgbaImage {
    let base = linear(look.color);
    let count = (SAMPLES * SAMPLES) as f32;
    RgbaImage::from_fn(size, size, |x, y| {
        let mut sum = [0.; 4];
        for sy in 0..SAMPLES {
            for sx in 0..SAMPLES {
                let at = |pixel: u32, sub: u32| {
                    ((pixel as f32 + (sub as f32 + 0.5) / SAMPLES as f32) / size as f32) * 2. - 1.
                };
                let s = sample(look, base, layer, [at(x, sx), at(y, sy)], 2. / size as f32, turn);
                for (total, v) in sum.iter_mut().zip(s) {
                    *total += v;
                }
            }
        }
        let alpha = sum[3] / count;
        match sum[3] > 0. {
            true => image::Rgba([
                encode(sum[0] / sum[3]),
                encode(sum[1] / sum[3]),
                encode(sum[2] / sum[3]),
                (alpha * 255.).round() as u8,
            ]),
            false => image::Rgba([0; 4]),
        }
    })
}

/// (status, device pixels, live frame or 0, layer).
type Key = (u8, u32, u8, Layer);

#[derive(Default)]
struct Cache {
    /// The status colors the images were shaded in.
    colors: [u32; 5],
    images: HashMap<Key, Arc<RenderImage>>,
    /// Images of an older palette, to free from the GPU.
    retired: Vec<Arc<RenderImage>>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
    static SCALE: Cell<f32> = const { Cell::new(1.) };
}

/// Notes the window's scale for the orbs drawn this frame, and frees the images of a palette left
/// since the last one. Call before drawing any.
pub fn begin_frame(window: &mut Window) {
    SCALE.set(window.scale_factor());
    let retired = CACHE.with_borrow_mut(|cache| mem::take(&mut cache.retired));
    for image in retired {
        let _ = window.drop_image(image);
    }
}

/// `layer` of `status` at `size` px, shaded on first use. `frame` turns a running orb's light.
fn image(status: Status, size: f32, layer: Layer, frame: usize) -> Arc<RenderImage> {
    let pixels = (size * SCALE.get()).round().max(1.) as u32;
    let p = c();
    let colors = [p.faint, p.yellow, p.orange, p.violet, p.red];
    CACHE.with_borrow_mut(|cache| {
        if cache.colors != colors {
            cache.colors = colors;
            let old = mem::take(&mut cache.images);
            cache.retired.extend(old.into_values());
        }
        let key = (status as u8, pixels, frame as u8, layer);
        let turn = frame as f32 / FRAMES as f32;
        cache
            .images
            .entry(key)
            .or_insert_with(|| {
                let mut rgba = paint(&look(status), pixels, layer, turn);
                // GPUI draws BGRA.
                for pixel in rgba.pixels_mut() {
                    pixel.0.swap(0, 2);
                }
                Arc::new(RenderImage::new(vec![Frame::new(rgba)]))
            })
            .clone()
    })
}

fn fill(image: Arc<RenderImage>) -> Img {
    img(image).absolute().top_0().left_0().size_full()
}

fn frame_of(status: Status, size: f32, frame: usize) -> Div {
    let body = fill(image(status, size, Layer::Body, frame));
    let mark = look(status).mark.map(|_| fill(image(status, size, Layer::Mark, 0)));
    div().relative().flex_shrink_0().size(px(size)).child(body).children(mark)
}

/// `status`'s orb, `size` px square, still.
pub fn orb(status: Status, size: f32) -> Div {
    frame_of(status, size, 0)
}

/// `status`'s orb arriving, once per `seq`: the sphere grows in from 60% as it brightens, then
/// its mark settles in from a size larger. 380 ms in all; then it is the still orb.
pub fn arrive(status: Status, size: f32, seq: usize) -> Div {
    let id = |name: &'static str| ElementId::NamedInteger(name.into(), seq as u64);
    let grow = move |el: Img, t: f32, from: f32| {
        let s = from + (1. - from) * t;
        let inset = px(size * (1. - s) / 2.);
        el.size(px(size * s)).top(inset).left(inset)
    };
    let body = fill(image(status, size, Layer::Body, 0)).with_animation(
        id("orb-in"),
        Animation::new(Duration::from_millis(260)).with_easing(ease_out_quint()),
        move |el, t| grow(el, t, 0.6).opacity(0.15 + 0.85 * t),
    );
    let mark = look(status).mark.map(|_| {
        fill(image(status, size, Layer::Mark, 0)).with_animation(
            id("orb-mark-in"),
            Animation::new(Duration::from_millis(380)),
            move |el, t| {
                let t = (t - 0.35) / 0.65;
                let eased = 1. - (1. - t.clamp(0., 1.)).powi(3);
                grow(el, eased, 1.4).opacity(eased)
            },
        )
    });
    div().relative().flex_shrink_0().size(px(size)).child(body).children(mark)
}

/// Where the live orb shows: its box and the visible area around it. Hangar clears it each time
/// it draws, and `live_slot` sets it when the running agent's title is painted.
pub type Slot = Rc<Cell<Option<(Bounds<Pixels>, Bounds<Pixels>)>>>;

/// The live orb's place in the running agent's page title: an empty `size` px box that tells the
/// live layer where to draw.
pub fn live_slot(slot: &Slot, size: f32) -> Div {
    let slot = slot.clone();
    let mark = canvas(|_, _, _| (), move |bounds, _, window, _| slot.set(Some((bounds, window.content_mask().bounds))));
    div().flex_shrink_0().size(px(size)).child(mark.size_full())
}

/// The live orb: a layer over the cached Hangar view that draws the running agent's orb into its
/// `Slot`, its light turning at `FPS`. A tick repaints only this layer, never Hangar. It ticks only
/// while it drew since the last tick: once the agent stops running, the window goes to the back
/// or the page changes, Hangar draws the still orb and no slot, and the next tick stops.
pub struct LiveOrb {
    slot: Slot,
    size: f32,
    /// When the light started turning from the still orb's angle.
    start: Instant,
    ticking: bool,
    /// Set when the orb paints inside the visible area, cleared by each tick.
    drew: Rc<Cell<bool>>,
}

impl LiveOrb {
    pub fn new(slot: Slot, size: f32) -> Self {
        LiveOrb { slot, size, start: Instant::now(), ticking: false, drew: Rc::default() }
    }
}

impl Render for LiveOrb {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.ticking {
            self.ticking = true;
            self.start = Instant::now();
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(1000 / FPS)).await;
                    let more = this.update(cx, |this, cx| {
                        this.ticking = this.drew.replace(false);
                        if this.ticking {
                            cx.notify();
                        }
                        this.ticking
                    });
                    if !matches!(more, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
        let frame = (self.start.elapsed().as_millis() as u64 * FPS / 1000) as usize % FRAMES;
        let image = image(Status::Running, self.size, Layer::Body, frame);
        let (slot, drew) = (self.slot.clone(), self.drew.clone());
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let Some((bounds, visible)) = slot.get() else { return };
                if !visible.intersects(&bounds) {
                    return;
                }
                drew.set(true);
                window.with_content_mask(Some(ContentMask { bounds: visible }), |window| {
                    let _ = window.paint_image(bounds, bounds, Corners::default(), image, 0, false);
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob brings its own `test` attribute.
    use super::{Layer, Look, look, paint};
    use hangar_core::Status;

    /// Statuses must differ in form, not only color: their marks and rings set them apart even
    /// shaded in one gray.
    #[test]
    fn statuses_read_without_color() {
        let gray = 0x808080;
        let shapes: Vec<Vec<u8>> =
            [Status::Queued, Status::Running, Status::Waiting, Status::Done, Status::Failed, Status::Ended]
                .into_iter()
                .map(|status| {
                    let look = Look { color: gray, ..look(status) };
                    let mut alpha = paint(&look, 32, Layer::Body, 0.).pixels().map(|p| p.0[3] / 64).collect::<Vec<_>>();
                    alpha.extend(paint(&look, 32, Layer::Mark, 0.).pixels().map(|p| p.0[3] / 64));
                    alpha
                })
                .collect();
        for (i, a) in shapes.iter().enumerate() {
            for b in &shapes[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
