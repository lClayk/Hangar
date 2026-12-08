//! The setup a first launch opens with: look, agents and Studio, the first game, and what Hangar
//! may send and whether it starts with Windows. It shows until finished once
//! (`Settings::welcomed`); Settings > About runs it again. Skip jumps to the last step, never past it.
//!
//! Its motion plays once and ends: the gate's door rolls up on the first step, each step's parts
//! rise in one after the other, and finishing lifts the whole screen like a hangar door. Windows'
//! "Animation effects" off skips it all (see `ui::span`).

use std::time::Duration;

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{RojoPluginState, SyncMode, Theme};

use crate::connect::{Hookup, Row};
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, TITLE_BAR, eid, game_mark};
use crate::{appearance, backdrop, pages};

/// The privacy policy, linked from the setup and Settings > Privacy.
pub const POLICY: &str = "https://clayk.me/hangar/privacy/";
/// Four theme tiles and their gaps.
const WIDTH: f32 = 674.;
/// How long the finish takes to lift the screen away.
const LIFT: u64 = 700;
const GATE: f32 = 168.;

/// The themes the look step offers; Settings > Appearance has the rest.
const THEMES: [Theme; 8] = [
    Theme::Obsidian,
    Theme::Graphite,
    Theme::VioletDaybreak,
    Theme::AuroraNight,
    Theme::LagoonMorning,
    Theme::SeafoamNoon,
    Theme::EmberDusk,
    Theme::StarRiver,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Welcome,
    Look,
    Connect,
    Game,
    Privacy,
}

impl Step {
    const ALL: [Step; 5] = [Step::Welcome, Step::Look, Step::Connect, Step::Game, Step::Privacy];
}

/// The running setup.
pub struct Setup {
    pub step: Step,
    /// Counts step changes, so each step's motion plays once when it opens.
    seq: usize,
    /// The step opened by going back, so it comes in from the left.
    back: bool,
    /// Finished: the screen is lifting off the app, which already takes input.
    pub leaving: bool,
    /// Start with Windows, as the first setup's last step shows it: applied only when it finishes.
    start: bool,
    /// Rojo is on this computer, a place syncs with Rojo or its plugin is there: the Connect step
    /// shows the Rojo plugin card. Read when the step opens.
    rojo: bool,
}

impl Default for Setup {
    fn default() -> Setup {
        Setup { step: Step::Welcome, seq: 0, back: false, leaving: false, start: true, rojo: false }
    }
}

impl Hangar {
    /// The setup covers the window and takes its input.
    pub fn setting_up(&self) -> bool {
        self.setup.as_ref().is_some_and(|setup| !setup.leaving)
    }

    /// Opens the setup from its start, for Settings > About.
    pub fn open_setup(&mut self, cx: &mut Context<Self>) {
        self.setup = Some(Setup::default());
        cx.notify();
    }

    fn setup_go(&mut self, step: Step, cx: &mut Context<Self>) {
        let Some(setup) = &mut self.setup else { return };
        setup.back = (step as usize) < setup.step as usize;
        setup.step = step;
        setup.seq += 1;
        if step == Step::Connect {
            let mut places = self.account.workspaces.iter().flat_map(|w| &w.places);
            setup.rojo = self.bridge.rojo.state != RojoPluginState::Missing
                || places.any(|p| p.mode == SyncMode::Rojo)
                || hangar_core::find_tool("rojo").is_some();
            self.read_agent_setup(cx);
        }
        cx.notify();
    }

    /// Enter goes on, Escape goes back, and closes a setup run again from its first step. The privacy
    /// step wants a click on one of its answers.
    pub fn setup_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(setup) = &self.setup else { return false };
        let at = setup.step as usize;
        if key == "escape" && at == 0 && self.settings.welcomed {
            self.setup = None;
            cx.notify();
            return true;
        }
        let to = match key {
            "enter" if setup.step != Step::Privacy => at + 1,
            "escape" if at > 0 => at - 1,
            _ => return false,
        };
        self.setup_go(Step::ALL[to], cx);
        true
    }

    /// Ends the setup with the privacy switches as they stand, or all of them on. The first one
    /// also applies its Start with Windows choice, unless run from inside the ZIP.
    fn setup_finish(&mut self, share_all: bool, cx: &mut Context<Self>) {
        let start = self.setup.as_ref().map(|setup| setup.start);
        if let Some(start) = start.filter(|_| !self.settings.welcomed && self.startup.is_some())
            && (!start || crate::connect::extracted())
        {
            if let Err(error) = crate::startup::set(start) {
                self.show_notice(format!(
                    "Could not change Start with Windows: {error}. Settings > About has its switch."
                ));
            }
            self.startup = crate::startup::enabled();
        }
        self.update_settings(
            |s| {
                if share_all {
                    (s.count_installs, s.usage_data, s.crash_reports) = (true, true, true);
                }
                s.welcomed = true;
            },
            cx,
        );
        let Some(setup) = &mut self.setup else { return };
        setup.leaving = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(span(LIFT) + Duration::from_millis(50)).await;
            this.update(cx, |this, cx| {
                // Unless it was opened again meanwhile.
                if !this.setting_up() {
                    this.setup = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

/// The setup's screen over the whole window. While it leaves, it slides up off the app.
pub fn layer(view: &Hangar, window: &mut Window, cx: &mut Context<Hangar>) -> Option<AnyElement> {
    let setup = view.setup.as_ref()?;
    let screen = div()
        .id("setup")
        .absolute()
        .left_0()
        .top_0()
        .size_full()
        .flex()
        .flex_col()
        .bg(rgb(c().frame))
        .children(backdrop::layer(window))
        .child(TitleBar::new().h(px(TITLE_BAR)))
        .child(
            div()
                .id(eid("setup-scroll", setup.seq))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .child(div().flex_1())
                .child(div().w(px(WIDTH)).flex_shrink_0().py(px(16.)).child(step(view, setup, cx)))
                .child(div().flex_1()),
        )
        .when(setup.step != Step::Welcome, |d| d.child(footer(view, setup, cx)));
    if !setup.leaving {
        return Some(screen.occlude().into_any_element());
    }
    // A hangar door: its slats and lit lower edge show as it goes up.
    let height = view.height;
    let slats = div()
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(120.))
        .flex()
        .flex_col()
        .children((0..5).map(|_| div().flex_1().border_t_1().border_color(rgb(alpha(0xffffff, 0.06)))))
        .child(div().h(px(2.)).bg(rgb(alpha(0xffffff, 0.35))));
    let lift = Animation::new(span(LIFT)).with_easing(ease_in_out);
    Some(
        screen
            .child(slats)
            .with_animation("setup-lift", lift, move |el, t| el.top(height * -t).h(height))
            .into_any_element(),
    )
}

/// `el` fading in and settling into place `delay` ms after its step opened, from below or, going
/// between steps, from the side the step comes from.
fn rise(setup: &Setup, index: usize, el: impl IntoElement) -> AnyElement {
    // The lift wraps the screen in its own animation, under which this one would start over.
    if setup.leaving {
        return el.into_any_element();
    }
    let from = if setup.back { -14. } else { 14. };
    let sideways = setup.seq > 0;
    div()
        .relative()
        .child(el)
        .with_animation(
            ElementId::NamedInteger("setup-rise".into(), (setup.seq * 16 + index) as u64),
            ease_after(index as u64 * 60, 320),
            move |el, t| {
                let off = px(from * (1. - t));
                let el = el.opacity(t);
                if sideways { el.left(off) } else { el.top(off) }
            },
        )
        .into_any_element()
}

fn step(view: &Hangar, setup: &Setup, cx: &mut Context<Hangar>) -> AnyElement {
    if setup.step == Step::Welcome {
        return welcome(setup, cx);
    }
    let (title, line, parts) = match setup.step {
        Step::Welcome => unreachable!("drawn above"),
        Step::Look => (
            "Pick a look",
            "Settings > Appearance has more, and your own picture.",
            vec![appearance::picks(view, &THEMES, cx)],
        ),
        Step::Connect => (
            "Connect your tools",
            "Agents reach Hangar over MCP, and Hangar reaches Studio through its plugin.",
            [pages::connect(view, cx), pages::bridge(view, cx)]
                .into_iter()
                .chain(setup.rojo.then(|| pages::rojo_plugin(view, cx)))
                .map(IntoElement::into_any_element)
                .collect(),
        ),
        Step::Game => ("Add your game", "An agent's work lands in the game whose folder it runs in.", games(view, cx)),
        Step::Privacy => (
            "Choose what Hangar sends",
            match view.settings.welcomed {
                false => "Nothing is sent until you finish. Settings > Privacy changes it any time.",
                true => "Settings > Privacy changes it any time.",
            },
            vec![
                card(pages::sharing(view, cx)).into_any_element(),
                card([startup(view, setup, cx)]).into_any_element(),
            ],
        ),
    };
    let head = div().mb(px(4.)).child(h1(title)).child(muted(line).mt(px(4.)));
    let parts = parts.into_iter().enumerate().map(|(i, part)| rise(setup, i + 1, part));
    div().flex().flex_col().gap(px(16.)).child(rise(setup, 0, head)).children(parts).into_any_element()
}

fn welcome(setup: &Setup, cx: &mut Context<Hangar>) -> AnyElement {
    let next = button("setup-start", "Set up Hangar", Tone::Primary, None)
        .on_click(cx.listener(|this, _, _, cx| this.setup_go(Step::Look, cx)));
    let skip = button("setup-skip", "Skip", Tone::Ghost, None)
        .on_click(cx.listener(|this, _, _, cx| this.setup_go(Step::Privacy, cx)));
    // Under a second and a half, the parts below the gate following it.
    let gate =
        div()
            .size(px(GATE))
            .with_animation(eid("setup-gate", setup.seq), Animation::new(span(1400)), |el, t| el.child(gate(t)));
    div()
        .flex()
        .flex_col()
        .items_center()
        .child(gate)
        .child(rise(setup, 5, h1("Welcome to Hangar").mt(px(20.))))
        .child(rise(setup, 7, muted("Your coding agents, Roblox games and Studio in one place.").mt(px(6.))))
        .child(rise(setup, 9, div().mt(px(24.)).flex().gap(px(8.)).child(skip).child(next)))
        .into_any_element()
}

/// Start with Windows. The first setup only records the choice, so nothing is registered before
/// it finishes; a setup run again, or an isolated profile, shows Settings' own row.
fn startup(view: &Hangar, setup: &Setup, cx: &mut Context<Hangar>) -> AnyElement {
    if view.settings.welcomed || view.startup.is_none() {
        return pages::startup_row(view, cx).into_any_element();
    }
    let (id, on) = ("setup-start-with-windows", setup.start);
    let control = div()
        .id(id)
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.flipped = Some(id.into());
            if let Some(setup) = &mut this.setup {
                setup.start = !on;
            }
            cx.notify();
        }))
        .child(switch(on, (view.flipped.as_deref() == Some(id)).then(|| eid("switch-slide", on as usize))));
    setting("Start with Windows", Some(pages::STARTUP_HINT), control).into_any_element()
}

/// The user's games, and a way to add one.
fn games(view: &Hangar, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let own = &view.account.workspaces;
    let create = |label, tone| {
        button("setup-game", label, tone, Some("plus"))
            .on_click(cx.listener(|this, _, window, cx| this.open_workspace(window, cx)))
    };
    let mut rows: Vec<AnyElement> = own
        .iter()
        .map(|w| {
            let places = match w.places.len() {
                1 => "1 place".to_string(),
                count => format!("{count} places"),
            };
            card_row()
                .child(game_mark(&w.name, w.icon.as_deref(), 20.))
                .child(row_title(w.name.clone()).flex_1().min_w_0().truncate())
                .child(meta(places))
                .child(icon("status-check", 14., c().green))
                .into_any_element()
        })
        .collect();
    rows.push(match own.is_empty() {
        true => setting(
            "Your game",
            Some("Its name, repo folder and universe IDs. Places in the folder are found for you."),
            create("Create game", Tone::Primary),
        )
        .into_any_element(),
        false => setting("Another game", None, create("Create game", Tone::Secondary)).into_any_element(),
    });
    // Rojo Manager's projects come with their places and games.
    if crate::imports::rojo_manager_config().is_some() {
        let import = button("setup-rojo-manager", "Import", Tone::Secondary, Some("arrow-down"))
            .on_click(cx.listener(|this, _, window, cx| this.open_rojo_manager(window, cx)));
        rows.push(setting("From Rojo Manager", Some("Its projects become places."), import).into_any_element());
    }
    vec![card(rows).into_any_element()]
}

/// Back, how far along, and the way on. The last step's two answers look the same, so neither is
/// the pushed one.
fn footer(view: &Hangar, setup: &Setup, cx: &mut Context<Hangar>) -> Div {
    let at = setup.step as usize;
    let back = button("setup-back", "Back", Tone::Ghost, Some("arrow-left"))
        .on_click(cx.listener(move |this, _, _, cx| this.setup_go(Step::ALL[at - 1], cx)));
    // The step's own actions are the light buttons while one of them is left to do.
    let todo = match setup.step {
        Step::Connect => {
            let open = |row: &Row| matches!(row.hookup, Some(Hookup::NotAdded | Hookup::Elsewhere(_)));
            !view.bridge.current() || view.hookups.iter().any(open)
        }
        Step::Game => view.account.workspaces.is_empty(),
        _ => false,
    };
    let next = div().flex().justify_end().gap(px(8.));
    let next = match setup.step {
        Step::Privacy => next
            .child(button("setup-policy", "Privacy policy", Tone::Ghost, None).on_click(|_, _, cx| cx.open_url(POLICY)))
            .child(
                button("setup-all", "Share all", Tone::Secondary, None)
                    .on_click(cx.listener(|this, _, _, cx| this.setup_finish(true, cx))),
            )
            .child(
                button("setup-finish", "Finish", Tone::Secondary, None)
                    .on_click(cx.listener(|this, _, _, cx| this.setup_finish(false, cx))),
            ),
        _ => next.child(
            button("setup-next", "Continue", if todo { Tone::Secondary } else { Tone::Primary }, None)
                .on_click(cx.listener(move |this, _, _, cx| this.setup_go(Step::ALL[at + 1], cx))),
        ),
    };
    // One bar per step after the welcome; the one just reached fills.
    let bars = (1..Step::ALL.len()).map(|step| {
        let bar = div().h_full().rounded_full().bg(rgb(c().title));
        let fill = match step {
            _ if step == at && !setup.back && !setup.leaving => {
                bar.with_animation(eid("setup-bar", setup.seq), ease(420), |el, t| el.w(px(28. * t))).into_any_element()
            }
            _ if step <= at => bar.w_full().into_any_element(),
            _ => div().into_any_element(),
        };
        div().w(px(28.)).h(px(3.)).rounded_full().overflow_hidden().bg(rgb(c().border_2)).child(fill)
    });
    div().flex_shrink_0().flex().justify_center().py(px(20.)).child(
        div()
            .w(px(WIDTH))
            .flex()
            .items_center()
            .child(div().flex_1().flex().ml(px(-10.)).child(back))
            .child(div().flex().gap(px(6.)).children(bars))
            .child(next.flex_1()),
    )
}

/// The Gate icon (`assets/brand/gate.svg`) `t` of the way through its opening: the tile and arch
/// appear, the door rolls up, and light spreads over the floor.
fn gate(t: f32) -> impl IntoElement {
    let part = |from: f32, to: f32| ease_in_out(((t - from) / (to - from)).clamp(0., 1.));
    let (shown, open) = (part(0., 0.25), part(0.25, 0.85));
    let tile = linear_gradient(180., linear_color_stop(rgb(0x232933), 0.), linear_color_stop(rgb(0x0b0e13), 1.));
    let art = canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let scale = bounds.size.width / 256.;
            let at = |x: f32, y: f32| point(bounds.origin.x + scale * x, bounds.origin.y + scale * y);
            let polygon = |points: &[(f32, f32)]| {
                let mut path = PathBuilder::fill();
                path.add_polygon(&points.iter().map(|&(x, y)| at(x, y)).collect::<Vec<_>>(), true);
                path.build().ok()
            };
            let fade = |top: f32, bottom: f32| {
                linear_gradient(
                    180.,
                    linear_color_stop(rgb(alpha(0xfff4dc, top)), 0.),
                    linear_color_stop(rgb(alpha(0xfff4dc, bottom)), 1.),
                )
            };
            // Inside, lit; then the floor in front of it.
            if let Some(inside) = polygon(&[(78., 133.), (178., 133.), (178., 171.5), (78., 171.5)]) {
                window.paint_path(inside, fade(0.55 * open, 0.95 * open));
            }
            let spread = 22. * open;
            if let Some(floor) = polygon(&[(79., 171.), (177., 171.), (177. + spread, 232.), (79. - spread, 232.)]) {
                window.paint_path(floor, fade(0.8 * open, 0.));
            }
            // The door: four slats, rolling up behind the lintel.
            let drop = 37. * (1. - open);
            for slat in 0..4 {
                let bottom = 134. + drop - 9.25 * slat as f32;
                let top = (bottom - 8.25).max(134.);
                if bottom <= top {
                    break;
                }
                if let Some(slat) = polygon(&[(79., top), (177., top), (177., bottom), (79., bottom)]) {
                    window.paint_path(slat, rgb(0x4a5361));
                }
            }
            let mut arch = PathBuilder::fill();
            arch.move_to(at(55., 171.));
            arch.line_to(at(55., 133.));
            arch.cubic_bezier_to(at(128., 89.), at(74., 108.), at(100., 89.));
            arch.cubic_bezier_to(at(201., 133.), at(156., 89.), at(182., 108.));
            for (x, y) in [(201., 171.), (177., 171.), (177., 134.), (79., 134.), (79., 171.)] {
                arch.line_to(at(x, y));
            }
            arch.close();
            if let Ok(arch) = arch.build() {
                let ink =
                    linear_gradient(180., linear_color_stop(rgb(0xfbfcfd), 0.), linear_color_stop(rgb(0xc4cbd3), 1.));
                window.paint_path(arch, ink);
            }
        },
    )
    .absolute()
    .inset_0();
    div()
        .relative()
        .size_full()
        .top(px(10. * (1. - shown)))
        .opacity(shown)
        .child(
            div()
                .absolute()
                .inset(px(GATE * 8. / 256.))
                .rounded(px(GATE * 0.25))
                .border_1()
                .border_color(rgb(alpha(0xa1b0c5, 0.25)))
                .bg(tile),
        )
        .child(art)
}
