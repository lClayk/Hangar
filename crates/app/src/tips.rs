//! Hangar's tooltips. A tooltip sits next to the control it names (below it, or right of a sidebar
//! row) instead of under the pointer. The first one shows once the pointer rests on a control for
//! `REST`; moving straight on to another control shows its tooltip after `MOVE`, the last one
//! staying up until then, so scanning a row of icons reads quickly without blinking. Attach one
//! with `.tip(ui::tip("Copy"))`; `Tips`, drawn once over the window, shows it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::base::{Placement, Positioner};
use gpui_kit::*;

use crate::theme::{FONT, c, rgb};
use crate::ui::float_shadow;

/// How long the pointer rests on a control before its tooltip shows.
const REST: Duration = Duration::from_millis(450);
/// How long it takes when another tooltip is up, or was a moment ago (`WARM`).
const MOVE: Duration = Duration::from_millis(90);
/// How long after a tooltip hides the next one still shows after `MOVE`.
const WARM: Duration = Duration::from_millis(400);
/// How long a tooltip stays after the pointer leaves its control; longer than `MOVE`, so moving to
/// a neighbor swaps one tooltip for the other.
const LINGER: Duration = Duration::from_millis(140);
/// The fade-in of a tooltip that shows from nothing; a swap shows at once.
const FADE: Duration = Duration::from_millis(110);

/// What a tooltip says and which side of its control it prefers.
#[derive(Clone)]
pub struct Tip {
    content: Rc<dyn Fn() -> AnyElement>,
    side: Placement,
    quick: bool,
}

impl Tip {
    pub fn new<E: IntoElement>(content: impl Fn() -> E + 'static) -> Self {
        Tip { content: Rc::new(move || content().into_any_element()), side: Placement::Bottom, quick: false }
    }

    /// Shows after `MOVE` even from nothing, for a mark that is only there to explain.
    pub fn quick(self) -> Self {
        Tip { quick: true, ..self }
    }

    /// To the right of its control, for sidebar rows.
    pub fn right(self) -> Self {
        Tip { side: Placement::Right, ..self }
    }

    /// The tooltip's box, also drawn by GPUI's own tooltips where text needs one (`TipView`).
    fn body(&self) -> Div {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(c().border_2))
            .bg(rgb(c().pop))
            .shadow(float_shadow())
            .font_family(FONT)
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(rgb(c().text))
            .child((self.content)())
    }
}

/// A `Tip` as a GPUI tooltip view, for elements with their own tooltip API (`InteractiveText`).
pub struct TipView(pub Tip);

impl Render for TipView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.body()
    }
}

thread_local! {
    static LAYER: RefCell<Option<Entity<Tips>>> = const { RefCell::new(None) };
}

/// The window's tooltip, drawn over everything. Make one with `Tips::install` and draw it as a
/// child of the root.
#[derive(Default)]
pub struct Tips {
    shown: Option<(Bounds<Pixels>, Tip)>,
    /// Counts tooltips shown from nothing, so each fades in once.
    shows: usize,
    faded: bool,
    hid_at: Option<Instant>,
    /// The control under the pointer.
    on: Option<Bounds<Pixels>>,
    /// The control a tooltip is waiting to show for.
    pending: Option<Bounds<Pixels>>,
    show: Option<Task<()>>,
    hide: Option<Task<()>>,
    /// A control clicked since the pointer came onto it: its tooltip stays away until it leaves.
    pressed: Option<Bounds<Pixels>>,
}

impl Tips {
    pub fn install(cx: &mut App) -> Entity<Tips> {
        let layer = cx.new(|_| Tips::default());
        LAYER.set(Some(layer.clone()));
        layer
    }

    fn enter(&mut self, at: Bounds<Pixels>, tip: Tip, window: &mut Window, cx: &mut Context<Self>) {
        self.on = Some(at);
        self.hide = None;
        if self.pressed == Some(at) || self.shown.as_ref().is_some_and(|(shown, _)| *shown == at) {
            return;
        }
        let warm = self.shown.is_some() || self.hid_at.is_some_and(|hid| hid.elapsed() < WARM);
        let delay = if warm || tip.quick { MOVE } else { REST };
        self.pending = Some(at);
        self.show = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.faded = this.shown.is_some();
                if !this.faded {
                    this.shows += 1;
                }
                this.shown = Some((at, tip));
                (this.pending, this.show, this.hide) = (None, None, None);
                cx.notify();
            });
        }));
    }

    fn leave(&mut self, at: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.pressed == Some(at) {
            self.pressed = None;
        }
        if self.on == Some(at) {
            self.on = None;
        }
        if self.pending == Some(at) {
            (self.pending, self.show) = (None, None);
        }
        // A tooltip whose control the pointer left goes after `LINGER`, unless the one for the
        // control the pointer moved onto replaces it first.
        let left = self.shown.as_ref().is_some_and(|(shown, _)| self.on != Some(*shown));
        if left && self.pending.is_none() && self.hide.is_none() {
            self.hide = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(LINGER).await;
                let _ = this.update(cx, |this, cx| this.clear(cx));
            }));
        }
    }

    /// A click or scroll on a control: its tooltip goes now, and stays away until the pointer
    /// leaves the control.
    fn press(&mut self, at: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.pressed = Some(at);
        self.clear(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        if self.shown.take().is_some() {
            self.hid_at = Some(Instant::now());
            cx.notify();
        }
        (self.pending, self.show, self.hide) = (None, None, None);
    }
}

impl Render for Tips {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let Some((at, tip)) = &self.shown else { return div().into_any_element() };
        let body = tip.body();
        let body = if self.faded {
            body.into_any_element()
        } else {
            let fade = Animation::new(FADE).with_easing(ease_out_quint());
            body.with_animation(("tip", self.shows), fade, |el, t| el.opacity(t)).into_any_element()
        };
        let place = Positioner::side(*at).placement(tip.side).offset(px(6.)).margin(px(8.)).child(body);
        deferred(place).with_priority(200).into_any_element()
    }
}

/// Takes the tooltip away at once, as a key press does: it may have moved the page under it.
pub fn dismiss(cx: &mut App) {
    if let Some(layer) = LAYER.with_borrow(|layer| layer.clone()) {
        layer.update(cx, |tips, cx| tips.clear(cx));
    }
}

fn with_layer(window: &mut Window, cx: &mut App, f: impl FnOnce(&mut Tips, &mut Window, &mut Context<Tips>)) {
    if let Some(layer) = LAYER.with_borrow(|layer| layer.clone()) {
        layer.update(cx, |tips, cx| f(tips, window, cx));
    }
}

/// `.tip(...)` on an element with an id, which scopes the zone it adds.
pub trait Tipped: ParentElement + Styled + Sized {
    /// Shows `tip` beside this element on hover. It draws a transparent zone over the element to
    /// track the pointer, so the element keeps its own hover listener; an element that isn't
    /// positioned already becomes `relative` for it.
    fn tip(mut self, tip: Tip) -> Self {
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let (track, hover, down, wheel) = (bounds.clone(), bounds.clone(), bounds.clone(), bounds);
        let zone = div()
            .id("tip-zone")
            .absolute()
            .inset_0()
            .child(canvas(move |at, _, _| track.set(at), |_, _, _, _| {}).size_full())
            .on_hover(move |on, window, cx| {
                let at = hover.get();
                let tip = tip.clone();
                with_layer(window, cx, |tips, window, cx| match on {
                    true => tips.enter(at, tip, window, cx),
                    false => tips.leave(at, window, cx),
                })
            })
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                with_layer(window, cx, |tips, _, cx| tips.press(down.get(), cx))
            })
            .on_scroll(move |_, window, cx| with_layer(window, cx, |tips, _, cx| tips.press(wheel.get(), cx)));
        if self.style().position.is_none() {
            self = self.relative();
        }
        self.child(zone)
    }
}

impl Tipped for Stateful<Div> {}
