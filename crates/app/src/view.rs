//! The window: title bar with the games menu, the sidebar, and the main panel the pages draw in.

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui_kit::component::TitleBar;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::instructions::Instructions;
use hangar_core::{
    Account, Action, AgentId, BridgeStatus, ColorMode, Command, Decision, Env, EventKind, Key, LaneStudio, Level,
    OpenStudio, OutputLine, PlaceStudio, Rule, Settings, SkillScope, Snapshot, Status, Studio, Switcher, SyncState,
    Upload, Workspace, WorkspaceId,
};

use crate::forms::{Field, GameFields, Overlay, SkillEditor};
use crate::ipc::{Link, Open, ToHost, ToWindow};
use crate::menu::{MenuKind, OpenMenu};
use crate::motion::{Before, Motion, SyncKey, diff};
use crate::overview::{self, Filter, by_attention_in};
use crate::platform::allow_foreground;
use crate::sources::SourceCheck;
use crate::theme;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::{backdrop, pages, status_icon};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Inbox,
    Activity,
    /// The game's places, with the lanes (Studios) agents work in.
    Places,
    /// Every place of the switcher's games, by game (Workspaces mode).
    AllPlaces,
    Rules,
    /// The rules every game follows where it sets none of its own; open with no game.
    DefaultRules,
    /// The game's own skills.
    Skills,
    /// The user's global skills, shared by every game: pinned beside Keys, open with no game.
    GlobalSkills,
    /// One skill, edited in place: an index into the current game's skills, which include the
    /// global ones (see `skills_page`).
    Skill(usize),
    /// One of the game's instruction files, edited in place; listed on its Skills page.
    Instructions(Instructions),
    /// The game itself: its experiences and folder.
    Game,
    /// The keys, shared by every workspace.
    Keys,
    Settings(Section),
    /// An agent's page, by its id: entries move in the list as others start or are removed.
    Agent(AgentId),
}

/// A part of Settings, each with its own page.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Appearance,
    Agents,
    Places,
    Notifications,
    Privacy,
    /// Rokit's global tools: Rojo, Lune, Wally and the like.
    Tools,
    /// Agent guidance, rewritable: near the end, as few need it.
    Advanced,
    /// Beta features, each off until the user turns it on.
    Labs,
    About,
}

impl Section {
    const ALL: [Section; 9] = [
        Section::Appearance,
        Section::Agents,
        Section::Places,
        Section::Notifications,
        Section::Privacy,
        Section::Tools,
        Section::Advanced,
        Section::Labs,
        Section::About,
    ];

    /// The sections this system has: all Labs holds so far is Windows only.
    pub fn all() -> impl Iterator<Item = Section> {
        Section::ALL.into_iter().filter(|section| cfg!(windows) || *section != Section::Labs)
    }

    pub fn label(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Agents => "Agents",
            Section::Places => "Places",
            Section::Notifications => "Notifications",
            Section::Privacy => "Privacy",
            Section::Tools => "Tools",
            Section::Advanced => "Advanced",
            Section::Labs => "Labs",
            Section::About => "About",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Section::Appearance => "contrast",
            Section::Agents => "bot",
            Section::Places => "cube",
            Section::Notifications => "bell",
            Section::Privacy => "lock",
            Section::Tools => "wrench",
            Section::Advanced => "terminal",
            Section::Labs => "flask",
            Section::About => "info",
        }
    }
}

/// What the title bar's switcher picked in Workspaces mode: every game, or one workspace's.
#[derive(Clone, PartialEq, Eq)]
pub enum Picked {
    All,
    Group(String),
}

impl Picked {
    /// Its name in the switcher.
    pub fn label(&self) -> &str {
        match self {
            Picked::All => "All games",
            Picked::Group(name) => name,
        }
    }
}

pub struct Hangar {
    /// The host's account as of its last snapshot, with this window's commands applied since.
    pub account: Account,
    /// Stands in for the current game while there is none (see `workspace`). Its id, 0, is never a
    /// real game's, so commands naming it change nothing.
    no_game: Workspace,
    /// The way to the host, which owns and saves the account (see `run`).
    pub link: Arc<Link>,
    /// The lane Studios the host's engine runs.
    pub studios: Vec<LaneStudio>,
    /// Studios with an active Hangar bridge in Edit mode, which Import place reads from.
    pub open: Vec<OpenStudio>,
    /// The ones of `open` that sync a place themselves.
    pub place_studios: Vec<PlaceStudio>,
    /// The last thing that went wrong, in the host or here; a banner until dismissed.
    pub notice: Option<String>,
    /// Approvals whose whole call the user unfolded, as (agent, event).
    pub details: HashSet<(AgentId, usize)>,
    /// Hangar's Studio bridge plugin, for Settings.
    pub bridge: BridgeStatus,
    /// Numbers key checks, so a late answer for an older secret is ignored.
    pub key_check: u64,
    pub current: usize,
    /// The workspace the switcher picked; only Workspaces mode reads it (see `scope`).
    pub picked: Picked,
    pub page: Page,
    pub settings: Settings,
    /// App updates and the unclean-exit banner (`update_view`).
    pub updates: crate::update_view::Updates,
    /// The window's width at the last render, for layouts that change with it.
    pub width: Pixels,
    pub height: Pixels,
    /// Overview lists finished agents too, under their fold.
    pub show_finished: bool,
    /// The Inbox lists every game's approvals, not only this game's (Games mode; in Workspaces
    /// mode the switcher picks the games).
    pub inbox_all: bool,
    /// The Inbox card J and K move to, which the approval shortcuts answer.
    pub inbox_focus: usize,
    /// The Inbox shows its recently decided approvals.
    pub decided_open: bool,
    pub activity: Filter,
    /// How many of Activity's newest events show (see `overview::ACTIVITY_PAGE`).
    pub activity_shown: usize,
    /// Activity's rows and its list, which lays out only the rows in view (`prepare_activity`).
    pub activity_rows: overview::ActivityRows,
    pub activity_list: ListState,
    /// How many of the open agent's newest timeline entries show (see `agent::TIMELINE_PAGE`).
    pub timeline_shown: usize,
    /// Folded timeline runs and file lists the user opened, by (agent, first event).
    pub unfolded: HashSet<(AgentId, usize)>,
    /// The agent page's Output drawer is open, showing only `output_filter`'s level when set, with
    /// the lines in `output_lines` unfolded.
    pub output_open: bool,
    pub output_filter: Option<Level>,
    pub output_lines: HashSet<usize>,
    /// The Output lines selected for copying.
    pub output_selection: crate::agent::LineSelection,
    /// The Output drawer's list, which lays out only the lines in view (`prepare_output`).
    pub output_list: ListState,
    /// The agent page's list: its head, then the timeline (`prepare_timeline`).
    pub timeline_list: ListState,
    pub timeline_rows: crate::agent::TimelineRows,
    pub output_rows: crate::agent::OutputRows,
    /// G was pressed: the next key picks a page (see `on_key`).
    chord: bool,
    /// Numbers diff requests to the host (see `open_diff`).
    pub diff_seq: u64,
    /// Where Settings' Back returns to.
    pub back: Page,
    /// The open menu, if any (see `menu.rs`).
    pub menu: Option<OpenMenu>,
    /// The dialog or palette floating over the window.
    pub overlay: Option<Overlay>,
    /// Counts overlays and menus opening, so each drops in once.
    pub overlay_seq: usize,
    /// What is wrong with what the open form holds, and which field it is about.
    pub form_error: Option<(Field, SharedString)>,
    /// Counts failed submits, so each one's problem fades in.
    pub form_error_seq: usize,
    /// What Roblox said about the open form's IDs (`forms::IdCheck`).
    pub id_lookup: crate::forms::IdLookup,
    pub skill_editor: Option<SkillEditor>,
    pub game_fields: Option<GameFields>,
    /// What Settings shows from disk and PATH, read when it opens (`read_disk`).
    pub disk: pages::DiskReads,
    /// What each lane Studio used when the Studio list last opened, and that request's number.
    pub lane_memory: crate::hidden::LaneMemory,
    pub memory_seq: u64,
    pub guidance_editor: Option<crate::guidance_view::GuidanceEditor>,
    pub instructions_editor: Option<crate::instructions::InstructionsEditor>,
    /// Numbers Add from GitHub's requests to the host, so a late answer is ignored.
    pub github_seq: u64,
    /// What the last checks of linked skills found, by source URL.
    pub skill_checks: HashMap<String, SourceCheck>,
    /// Places whose sync the user just started (true) or stopped (false), by game and place name,
    /// until a snapshot shows it (see `set_sync`). Starting a sync can take a few seconds.
    pub sync_pending: HashMap<(WorkspaceId, String), bool>,
    /// Studios the user just showed, hid or closed, by game, place and lane, until a snapshot shows
    /// it (see `set_studio`). Opening one can take minutes.
    pub studio_pending: HashMap<(WorkspaceId, String, u8), Studio>,
    /// Agents whose Studio changes are being reverted, until the host answers.
    pub reverting: HashSet<AgentId>,
    /// Rojo's Accept, Abort or Connect on their way, by request id, as (game, place, lane), until
    /// the host answers (see `rojo_view::buttons`).
    pub rojo_busy: HashMap<u64, (WorkspaceId, String, u8)>,
    /// Keep files or Keep Studio on its way, by request id, as (game, place, lane), until the host
    /// answers (see `places::divergences`).
    pub resolving: HashMap<u64, (WorkspaceId, String, Option<u8>)>,
    /// Skills Claude Code and Codex keep that the current game's list lacks (`skills::find`).
    pub found: Vec<hangar_core::skills::Found>,
    /// A Check for updates is on its way.
    pub checking: bool,
    /// Whether the GitHub CLI is installed and signed in, as Settings > Agents last found it; None
    /// while it looks.
    pub gh: Option<crate::gh::GhState>,
    /// Connect an agent's rows, one per client in `connect::Client::ALL` order.
    pub hookups: [crate::connect::Row; 2],
    /// The open skill's pending write to its file, a short while after the last edit.
    pub skill_write: Option<Task<()>>,
    /// The setup line the user just copied, so its button shows a check, and the copy's number,
    /// so the check fades in once.
    pub copied: Option<(&'static str, usize)>,
    pub copy_seq: usize,
    /// Keys being checked with Roblox again, by id (see `recheck_key`).
    pub rechecking: HashSet<String>,
    /// Where writing the open skill's or instruction file's edits stands, and the change's number
    /// for its fade.
    pub skill_save: Option<(SkillSave, usize)>,
    pub skill_save_seq: usize,
    /// What the user, agents and the host just changed, settling in once; cleared on navigation.
    pub motion: Motion,
    /// The switch the user just flipped (a setting, a place's), so its knob slides.
    pub flipped: Option<SharedString>,
    /// Whether this Hangar starts with Windows, read from the registry when the window opens and
    /// after each change; None in an isolated profile, which cannot.
    pub startup: Option<bool>,
    /// Settings' Restart Hangar was clicked; the host is on its way out.
    pub restarting: bool,
    /// The segmented control the user just moved, as (key, from, seq), so its thumb slides.
    slid: Option<(SharedString, usize, usize)>,
    slide_seq: usize,
    /// The quiet confirmation at the bottom, and the timer that sends it away.
    toast: Option<Toast>,
    /// The tooltip layer, drawn over everything.
    tips: Entity<crate::tips::Tips>,
    toast_timer: Option<Task<()>>,
    toast_seq: usize,
    /// Counts groups folding or unfolding, so their items fade in and the chevron turns once.
    unfolds: usize,
    /// The group the user last folded or unfolded.
    last_fold: Option<Group>,
    /// Sidebar groups the user folded away.
    collapsed: Vec<Group>,
    /// The settled agents are unfolded under the sidebar's agents, as Earlier.
    earlier_open: bool,
    /// Draws the window again when the next agent at work goes quiet, and when (`settle_later`).
    quiet_timer: Option<(SystemTime, Task<()>)>,
    pub focus: FocusHandle,
    /// Hangar's shortcuts, seen before any focused input (see `on_key`).
    _keys: Subscription,
    /// The first launch's setup, while it runs (see `setup.rs`).
    pub setup: Option<crate::setup::Setup>,
    /// Skills reload when the window comes back to the front, and save when it leaves.
    _activation: Subscription,
    /// A System color mode redraws when the system switches between light and dark.
    _appearance: Subscription,
}

/// Where writing the open skill's or instruction file's edits stands, shown in its panel.
#[derive(Clone, PartialEq)]
pub enum SkillSave {
    /// An edit waits to be written.
    Pending,
    Saved,
    Failed(String),
}

/// A quiet success note at the bottom of the window (see `Hangar::toast`).
struct Toast {
    text: SharedString,
    seq: usize,
    leaving: bool,
}

/// How long a toast stays before it fades.
const TOAST: Duration = Duration::from_millis(2000);
/// How long a Studio shows as on its way at most: as long as Hangar waits for one to open.
const STUDIO_PENDING: Duration = Duration::from_secs(180);

const SIDEBAR: f32 = 242.;
pub const TITLE_BAR: f32 = 40.;
/// Space before the title bar's content, past the traffic lights on macOS.
pub const TITLE_INSET: f32 = if cfg!(target_os = "macos") { 84. } else { 18. };

/// Agents as (game, agent).
type Agents = Vec<(usize, usize)>;

/// The page listing skills of `scope`: the game's Skills, or Global skills.
pub fn skills_page(scope: SkillScope) -> Page {
    match scope {
        SkillScope::Game => Page::Skills,
        SkillScope::Global => Page::GlobalSkills,
    }
}

/// A numbered element id, for rows built from lists.
pub fn eid(name: &'static str, index: usize) -> ElementId {
    ElementId::NamedInteger(name.into(), index as u64)
}

impl Hangar {
    pub fn new(snapshot: Snapshot, link: Arc<Link>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        let mut account = snapshot.account;
        account.reload_skills();
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.read_disk();
                this.reload_skills(cx);
                this.reload_instructions();
                this.check_skills(false, cx);
                // Back from signing in to GitHub or installing a CLI, Settings > Agents shows it.
                let connecting = this.setup.as_ref().is_some_and(|s| s.step == crate::setup::Step::Connect);
                if this.page == Page::Settings(Section::Agents) || connecting {
                    this.read_agent_setup(cx);
                }
            } else {
                this.flush_skill();
                this.flush_guidance(cx);
                this.flush_instructions();
            }
        });
        let appearance = cx.observe_window_appearance(window, |this, _, cx| {
            if this.settings.mode == ColorMode::System {
                this.apply_theme(cx);
                cx.notify();
            }
        });
        theme::apply(&settings, theme::picture(&settings), cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let this = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            crate::tips::dismiss(cx);
            if let Some(this) = this.upgrade() {
                this.update(cx, |this, cx| this.on_key(&event.keystroke, window, cx));
            }
        });
        let mut hangar = Hangar {
            account,
            no_game: Workspace {
                // The global skills, for their page while there is no game.
                skills: hangar_core::skills::load(None),
                ..Workspace::new(WorkspaceId(0), "No game".into(), None, None)
            },
            link,
            studios: snapshot.studios,
            open: snapshot.open,
            place_studios: snapshot.places,
            notice: snapshot.notice,
            details: HashSet::new(),
            bridge: snapshot.bridge,
            key_check: 0,
            skill_write: None,
            setup: (!settings.welcomed).then(Default::default),
            _activation: activation,
            _appearance: appearance,
            collapsed: Vec::new(),
            earlier_open: false,
            quiet_timer: None,
            motion: Motion::default(),
            flipped: None,
            startup: crate::startup::enabled(),
            restarting: false,
            slid: None,
            slide_seq: 0,
            updates: Default::default(),
            toast: None,
            tips: crate::tips::Tips::install(cx),
            toast_timer: None,
            toast_seq: 0,
            last_fold: None,
            unfolds: 0,
            current: 0,
            picked: Picked::All,
            page: Page::Overview,
            width: px(0.),
            height: px(0.),
            show_finished: false,
            inbox_all: false,
            inbox_focus: 0,
            decided_open: false,
            activity: Filter::default(),
            activity_shown: overview::ACTIVITY_PAGE,
            activity_rows: Default::default(),
            activity_list: list_state(overview::ACTIVITY_SPACE),
            timeline_shown: crate::agent::TIMELINE_PAGE,
            unfolded: HashSet::new(),
            output_open: true,
            output_filter: None,
            output_lines: HashSet::new(),
            output_selection: Default::default(),
            output_list: list_state(0),
            timeline_list: list_state(0),
            timeline_rows: Default::default(),
            output_rows: Default::default(),
            chord: false,
            diff_seq: 0,
            menu: None,
            overlay: None,
            overlay_seq: 0,
            form_error: None,
            form_error_seq: 0,
            id_lookup: Default::default(),
            skill_editor: None,
            game_fields: None,
            disk: Default::default(),
            lane_memory: Default::default(),
            memory_seq: 0,
            guidance_editor: None,
            instructions_editor: None,
            github_seq: 0,
            skill_checks: HashMap::new(),
            sync_pending: HashMap::new(),
            studio_pending: HashMap::new(),
            reverting: HashSet::new(),
            rojo_busy: HashMap::new(),
            resolving: HashMap::new(),
            found: Vec::new(),
            checking: false,
            gh: None,
            hookups: Default::default(),
            copied: None,
            copy_seq: 0,
            rechecking: HashSet::new(),
            skill_save: None,
            skill_save_seq: 0,
            back: Page::Overview,
            settings,
            focus,
            _keys: keys,
        };
        hangar.settle_later(cx);
        hangar
    }

    /// Hangar's keys. They are seen before the focused input, since inputs keep Enter and the
    /// arrows to themselves; a key handled here goes no further.
    fn on_key(&mut self, keys: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        // The setup takes the keys, except while a dialog is open over it.
        if self.setting_up() && self.overlay.is_none() {
            if !self.focus_on_button(window, cx) && self.setup_key(&keys.key, cx) {
                cx.stop_propagation();
            }
            return;
        }
        let ctrl = keys.modifiers.control || keys.modifiers.platform;
        let palette = matches!(self.overlay, Some(Overlay::Palette(_)));
        // Shortcuts that act on the page, while nothing floats over it.
        let free = self.overlay.is_none();
        let ctrl_shift = ctrl && keys.modifiers.shift;
        let menu = self.menu.is_some() && self.overlay.is_none();
        // Single keys, while nothing floats over the page and no field has the caret.
        // [, ] and ? take AltGr or Shift on some layouts, so those keys count with any modifier.
        let unmodified = !ctrl && !keys.modifiers.alt;
        let bare = free && self.menu.is_none() && !self.typing(window, cx);
        let plain = bare && unmodified;
        if plain && std::mem::take(&mut self.chord) {
            if let Some(page) = chord_page(&keys.key) {
                self.go(page, cx);
            }
            return cx.stop_propagation();
        }
        let question = keys.key == "?" || (keys.key == "/" && keys.modifiers.shift);
        match keys.key.as_str() {
            "escape" if self.overlay.is_some() => self.close_overlay(window, cx),
            "escape" if self.menu.is_some() => self.close_menu(cx),
            "escape" if self.updates.open => self.close_updates(cx),
            // A field with the caret lets go of it first (which saves it); the next Escape leaves.
            "escape" if matches!(self.page, Page::Settings(_)) && self.typing(window, cx) => {
                window.focus(&self.focus, cx)
            }
            "escape" if matches!(self.page, Page::Settings(_)) => self.go(self.back, cx),
            "escape" if free && self.output_selection.any() => {
                self.output_selection.clear();
                cx.notify();
            }
            "up" if menu => self.menu_step(-1, cx),
            "down" if menu => self.menu_step(1, cx),
            "enter" if menu => self.menu_enter(window, cx),
            // A dialog button with keyboard focus takes Enter itself.
            "enter" if self.overlay.is_some() && self.focus_on_button(window, cx) => return,
            "enter" if self.overlay.is_some() => self.submit(window, cx),
            "tab" if self.overlay.is_some() && !palette => {
                if keys.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
            }
            "up" if palette => self.palette_step(-1, cx),
            "down" if palette => self.palette_step(1, cx),
            "k" if ctrl && !self.setting_up() => self.open_palette(window, cx),
            "c" if ctrl && bare && self.output_selection.any() => match self.page {
                Page::Agent(id) => match self.agent_index(id) {
                    Some(index) => self.copy_output(index, cx),
                    None => return,
                },
                _ => return,
            },
            "," if ctrl && !self.setting_up() => self.go(Page::Settings(Section::Appearance), cx),
            "a" if free && ctrl_shift => self.decide_top(Decision::Allow, cx),
            "d" if free && ctrl_shift => self.decide_top(Decision::Deny, cx),
            "up" if free && keys.modifiers.alt => self.step_agent(-1, cx),
            "down" if free && keys.modifiers.alt => self.step_agent(1, cx),
            _ if bare && question => self.open_shortcuts(window, cx),
            "g" if plain && !keys.modifiers.shift => {
                self.chord = true;
                cx.notify();
            }
            "[" if bare => self.step_agent(-1, cx),
            "]" if bare => self.step_agent(1, cx),
            "j" if plain && self.page == Page::Inbox => self.step_inbox(1, cx),
            "k" if plain && self.page == Page::Inbox => self.step_inbox(-1, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The current game; `no_game` while the account has none.
    pub fn workspace(&self) -> &Workspace {
        self.account.workspaces.get(self.current).unwrap_or(&self.no_game)
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        self.account.workspaces.get_mut(self.current).unwrap_or(&mut self.no_game)
    }

    /// The page the sidebar marks as open: for a skill or instruction file, the list it sits on.
    fn nav_page(&self) -> Page {
        match self.page {
            Page::Skill(index) => self.workspace().skills.get(index).map_or(Page::Skills, |s| skills_page(s.scope)),
            Page::Instructions(_) => Page::Skills,
            page => page,
        }
    }

    pub fn go(&mut self, page: Page, cx: &mut Context<Self>) {
        let page = match (self.drop_blank_skill(), page) {
            (Some(dropped), Page::Skill(index)) if index > dropped => Page::Skill(index - 1),
            (_, page) => page,
        };
        if !matches!(self.page, Page::Settings(_)) {
            self.back = self.page;
        }
        if page != self.page {
            self.forget_activity();
            self.forget_timeline();
        }
        if self.settings.usage_data && page != self.page {
            self.link.send(&ToHost::Track { event: crate::telemetry::Usage::PageViewed { page: page.into() } });
        }
        self.page = page;
        self.motion.clear();
        self.timeline_shown = crate::agent::TIMELINE_PAGE;
        self.output_lines.clear();
        self.output_selection.clear();
        self.forget_output();
        self.flipped = None;
        self.slid = None;
        self.copied = None;
        self.menu = None;
        if matches!(page, Page::Skills | Page::GlobalSkills | Page::Skill(_)) {
            self.check_skills(false, cx);
        }
        if matches!(page, Page::Skills | Page::GlobalSkills) {
            self.find_skills();
        }
        if page == Page::Settings(Section::Agents) {
            self.read_agent_setup(cx);
        }
        self.read_disk();
        cx.notify();
    }

    /// Notes that the user is moving segmented control `key` off segment `from`, so its thumb
    /// slides to the new one (see `ui::segmented`).
    pub fn slide_from(&mut self, key: impl Into<SharedString>, from: Option<usize>) {
        self.slide_seq += 1;
        self.slid = from.map(|from| (key.into(), from, self.slide_seq));
    }

    /// The segment control `key` is sliding from, and the slide's number; for `ui::segmented`.
    pub fn slid(&self, key: &str) -> Option<(usize, usize)> {
        self.slid.as_ref().filter(|(k, ..)| k == key).map(|(_, from, seq)| (*from, *seq))
    }

    /// Shows a quiet success note at the bottom for a moment, replacing any still showing. Only
    /// for confirmations; problems go to the notice banner.
    pub fn toast(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.toast_seq += 1;
        let seq = self.toast_seq;
        self.toast = Some(Toast { text: text.into(), seq, leaving: false });
        // One timer per toast; the next toast drops this one, which cancels it.
        self.toast_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST).await;
            this.update(cx, |this, cx| {
                if let Some(toast) = this.toast.as_mut().filter(|t| t.seq == seq) {
                    toast.leaving = true;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// The agents the sidebar shows, as (game, agent), in its order: those of the games in `scope`
    /// at work (see `Workspace::at_work`), then the settled ones while Earlier is unfolded, or the
    /// open one.
    pub fn visible_agents(&self) -> Vec<(usize, usize)> {
        let (mut visible, settled) = self.sidebar_agents();
        visible.extend(settled.into_iter().filter(|&(w, i)| self.earlier_shows(w, i)));
        visible
    }

    /// Whether settled agent `i` of game `w` shows under Earlier: it is unfolded, or the agent is
    /// open, which keeps its place.
    fn earlier_shows(&self, w: usize, i: usize) -> bool {
        self.earlier_open || self.is_open(w, self.agent_page(w, i))
    }

    /// `visible_agents`, and the settled agents of the games in `scope`, both in Overview's order.
    pub fn sidebar_agents(&self) -> (Agents, Agents) {
        let at_work = self.at_work();
        // A settled one lists under Earlier, even while open.
        by_attention_in(&self.account, &self.scope()).into_iter().partition(|&(w, i)| at_work[w][i])
    }

    /// Which agents of each game are at work now (see `Workspace::at_work`), by game, then agent.
    pub fn at_work(&self) -> Vec<Vec<bool>> {
        let now = SystemTime::now();
        self.account.workspaces.iter().map(|w| w.at_work(now)).collect()
    }

    /// Draws the window again when the next agent at work goes quiet, so it settles then: one
    /// timer for that moment, never one that ticks. A timer stays with Windows until it is due even
    /// once its task is dropped, so a snapshot replaces it only when it must fire sooner; one that
    /// fires early just looks again.
    fn settle_later(&mut self, cx: &mut Context<Self>) {
        let now = SystemTime::now();
        let next = self.account.workspaces.iter().filter_map(|w| w.next_quiet(now)).min();
        let Some(at) = next.filter(|next| self.quiet_timer.as_ref().is_none_or(|(due, _)| next < due)) else {
            return;
        };
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(at.duration_since(SystemTime::now()).unwrap_or_default()).await;
            this.update(cx, |this, cx| {
                this.quiet_timer = None;
                this.settle_later(cx);
                cx.notify();
            })
            .ok();
        });
        self.quiet_timer = Some((at, timer));
    }

    /// Whether `page` of game `w` is the one showing.
    pub fn is_open(&self, w: usize, page: Page) -> bool {
        w == self.current && self.page == page
    }

    /// Whether the switcher picks workspaces (Settings > Appearance): Overview, Inbox, Activity and
    /// the sidebar then cover the picked workspace's games, and a game's own pages open from it.
    pub fn grouped(&self) -> bool {
        self.settings.switcher == Switcher::Workspaces
    }

    /// The games Overview, Inbox, Activity and the sidebar's agents cover: the picked workspace's
    /// in Workspaces mode, else the current game.
    pub fn scope(&self) -> Vec<usize> {
        let games = &self.account.workspaces;
        match (self.grouped(), &self.picked) {
            (false, _) => (0..games.len()).filter(|&w| w == self.current).collect(),
            (true, Picked::All) => (0..games.len()).collect(),
            (true, Picked::Group(name)) => {
                (0..games.len()).filter(|&w| games[w].group.as_ref() == Some(name)).collect()
            }
        }
    }

    /// `games` with the most recently active first, by their agents' last event; games no agent
    /// has worked in keep their order, last.
    pub fn by_recent(&self, games: &[usize]) -> Vec<usize> {
        let last =
            |w: usize| self.account.workspaces[w].agents.iter().filter_map(|a| a.events.last()).map(|e| e.at).max();
        let mut order = games.to_vec();
        order.sort_by_key(|&w| std::cmp::Reverse(last(w)));
        order
    }

    /// Picks `picked` in the switcher and shows its Overview. The current game moves to its most
    /// recently active game when it is not one of them, so game shortcuts stay inside it.
    pub fn pick_workspace(&mut self, picked: Picked, cx: &mut Context<Self>) {
        self.picked = picked;
        let scope = self.scope();
        if let Some(&first) = self.by_recent(&scope).first()
            && !scope.contains(&self.current)
        {
            self.select_game(first);
        }
        self.inbox_focus = 0;
        self.go(Page::Overview, cx);
    }

    /// Keeps game `w` in the switcher's pick: when the picked workspace lacks it, picks the game's
    /// own workspace, or All games. Games mode has nothing to keep.
    fn reveal(&mut self, w: usize) {
        if self.grouped() && !self.scope().contains(&w) {
            let group = self.account.workspaces.get(w).and_then(|g| g.group.clone());
            self.picked = group.map_or(Picked::All, Picked::Group);
        }
    }

    /// Puts game `w` in workspace `group`, or none. When that empties the picked workspace, the
    /// switcher follows the game: a workspace renamed from a game's page stays picked.
    pub fn set_group(&mut self, w: usize, group: Option<String>) {
        let Some(game) = self.account.workspaces.get(w) else { return };
        let (id, was) = (game.id, game.group.clone());
        self.run(Command::SetGroup { workspace: id, group });
        let games = &self.account.workspaces;
        let emptied = matches!(&self.picked, Picked::Group(name)
            if was.as_ref() == Some(name) && !games.iter().any(|w| w.group.as_ref() == Some(name)));
        if emptied {
            self.picked = games[w].group.clone().map_or(Picked::All, Picked::Group);
        }
    }

    /// Whether a text field has the caret, so single-key shortcuts leave it be.
    fn typing(&self, window: &Window, cx: &App) -> bool {
        window.focused(cx).is_some_and(|focused| focused != self.focus)
    }

    /// Moves the Inbox's focus ring `step` cards, staying within them.
    fn step_inbox(&mut self, step: isize, cx: &mut Context<Self>) {
        let last = overview::pending(self).len().saturating_sub(1);
        self.inbox_focus = self.inbox_focus.min(last).saturating_add_signed(step).min(last);
        cx.notify();
    }

    /// The agent of `visible` (`visible_agents`) `step` places from the open one, as (game, agent),
    /// wrapping around; from any other page, the first or last.
    pub fn agent_after(&self, visible: &[(usize, usize)], step: isize) -> Option<(usize, usize)> {
        let count = visible.len() as isize;
        let at = match self.page {
            Page::Agent(id) => {
                let games = &self.account.workspaces;
                visible.iter().position(|&(w, i)| w == self.current && games[w].agents[i].id == id)
            }
            _ => None,
        };
        let next = match at {
            Some(at) => (at as isize + step).rem_euclid(count),
            None if step > 0 => 0,
            None => count - 1,
        };
        visible.get(usize::try_from(next).ok()?).copied()
    }

    fn step_agent(&mut self, step: isize, cx: &mut Context<Self>) {
        if let Some((w, agent)) = self.agent_after(&self.visible_agents(), step) {
            let id = self.account.workspaces[w].agents[agent].id;
            self.open_in(w, Page::Agent(id), cx);
        }
    }

    /// The approval the shortcuts answer, as (game, agent, event): the Inbox's focused one, the
    /// open agent's oldest, or else the first in `scope`'s games.
    pub fn top_approval(&self) -> Option<(usize, usize, usize)> {
        let games = &self.account.workspaces;
        let mut pending =
            self.scope().into_iter().flat_map(|w| games[w].pending().map(move |(agent, event)| (w, agent, event)));
        match self.page {
            Page::Inbox => {
                let items = overview::pending(self);
                items.get(self.inbox_focus.min(items.len().saturating_sub(1))).copied()
            }
            Page::Agent(id) => pending.find(|&(w, a, _)| w == self.current && games[w].agents[a].id == id),
            _ => pending.next(),
        }
    }

    fn decide_top(&mut self, decision: Decision, cx: &mut Context<Self>) {
        if let Some((w, agent, event)) = self.top_approval() {
            self.decide_in(w, agent, event, decision, cx);
        }
    }

    /// Opens `page` of game `w`, switching games first when it is another.
    pub fn open_in(&mut self, w: usize, page: Page, cx: &mut Context<Self>) {
        if w != self.current {
            self.switch_workspace(w, cx);
        }
        self.go(page, cx);
    }

    /// Makes game `index` the current one, which its pages and agent pages show, without leaving
    /// the page.
    pub fn select_game(&mut self, index: usize) {
        self.drop_blank_skill();
        self.flush_skill();
        self.current = index;
        self.workspace_mut().reload_skills();
        self.read_disk();
    }

    /// Switches to game `index` and its Overview; in Workspaces mode the switcher keeps it picked.
    pub fn switch_workspace(&mut self, index: usize, cx: &mut Context<Self>) {
        self.select_game(index);
        self.reveal(index);
        self.page = Page::Overview;
        self.motion.clear();
        self.menu = None;
        cx.notify();
    }

    /// Opens menu `kind` of game `w` (an agent's) at `at`. Its rows act on the current game, so
    /// another game's becomes current: in place on pages that cover several games, else switching
    /// to it as a click on the row would.
    pub fn menu_in(&mut self, w: usize, kind: MenuKind, at: Point<Pixels>, cx: &mut Context<Self>) {
        if w != self.current {
            let shared = matches!(
                self.page,
                Page::Overview
                    | Page::Inbox
                    | Page::Activity
                    | Page::AllPlaces
                    | Page::Keys
                    | Page::GlobalSkills
                    | Page::DefaultRules
            );
            match shared {
                true => self.select_game(w),
                false => self.switch_workspace(w, cx),
            }
        }
        self.open_menu(kind, at, Anchor::TopLeft, cx);
    }

    /// Makes a change: to this window's copy at once, so the page follows, and through the host,
    /// which applies it to the real account, saves it, and sends back a snapshot.
    pub fn run(&mut self, command: Command) {
        command.apply(&mut self.account, SystemTime::now());
        self.link.send(&ToHost::Command { command });
    }

    /// A state from the host, decoded (see `window::Incoming`). Changes play their motion only while
    /// the window is active: with the user in another app, they show in one frame.
    pub fn on_state(&mut self, snapshot: serde_json::Result<Snapshot>, window: &mut Window, cx: &mut Context<Self>) {
        match snapshot {
            Ok(snapshot) => self.apply_snapshot(snapshot, window.is_window_active(), cx),
            Err(error) => {
                eprintln!("Unreadable state from Hangar: {error}");
                self.link.send(&ToHost::Resync);
            }
        }
    }

    /// A message from the host.
    pub fn on_message(&mut self, message: ToWindow, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            ToWindow::State { snapshot } => self.on_state(Snapshot::decode(snapshot), window, cx),
            ToWindow::KeyChecked { id, result } => self.key_checked(id, result, window, cx),
            ToWindow::Diff { id, result, path } => self.diff_answer(id, result, path, cx),
            ToWindow::Rojo { id, result } => self.rojo_answer(id, result, cx),
            ToWindow::Resolved { id, result } => self.resolve_answer(id, result, cx),
            ToWindow::SyncLog { id, lines } => self.sync_log_answer(id, lines, cx),
            ToWindow::LaneMemory { id, memory } => self.lane_memory_answer(id, memory, cx),
            ToWindow::Reverted { result } => {
                self.reverting.clear();
                match result {
                    Ok(done) => self.toast(done, cx),
                    Err(why) => {
                        self.show_notice(why);
                        cx.notify();
                    }
                }
            }
            ToWindow::KeyRechecked { key, result } => self.key_rechecked(key, result, cx),
            ToWindow::SkillChecks { checks } => self.skill_checks_answer(checks, cx),
            ToWindow::GithubOffered { id, result } => self.github_offered(id, result, cx),
            ToWindow::GithubFetched { id, result } => self.github_fetched(id, result, window, cx),
            ToWindow::Settings { settings } => self.take_settings(*settings, cx),
            ToWindow::Updates { state } => {
                self.updates.state = state;
                cx.notify();
            }
            ToWindow::Unclean { what } => {
                self.updates.unclean = Some(what);
                cx.notify();
            }
            ToWindow::AgentsWorking { names } => self.agents_working(names, window, cx),
            ToWindow::Show { open } => {
                // macOS brings a window forward only with its app.
                #[cfg(target_os = "macos")]
                cx.activate(true);
                window.activate_window();
                let games = &self.account.workspaces;
                match open {
                    Some(Open::Inbox(id)) => {
                        if let Some(index) = games.iter().position(|w| w.id == id) {
                            if self.grouped() {
                                self.reveal(index);
                            } else if index != self.current {
                                self.switch_workspace(index, cx);
                            }
                            self.go(Page::Inbox, cx);
                        }
                    }
                    Some(Open::Agent(id)) => {
                        if let Some(index) = games.iter().position(|w| w.agents.iter().any(|a| a.id == id)) {
                            self.reveal(index);
                            self.open_in(index, Page::Agent(id), cx);
                        }
                    }
                    Some(Open::Keys) => self.go(Page::Keys, cx),
                    None => {}
                }
            }
        }
    }

    /// Takes the host's state. The current workspace stays the same one; skills, which the host
    /// leaves out, are kept, or read for a workspace that is new or has a new folder. The events
    /// this copy already has move over from it (`Snapshot::merge`); when some are missing, the host
    /// sends them all again. What changed plays its motion when `animate`.
    fn apply_snapshot(&mut self, mut snapshot: Snapshot, animate: bool, cx: &mut Context<Self>) {
        let current: Option<WorkspaceId> = self.account.workspaces.get(self.current).map(|w| w.id);
        let before = Before::of(&self.account, &self.studios);
        // Merging a delta moves the retained lines out of the old account.
        let (len, last) = match self.page {
            Page::Agent(id) => {
                self.workspace().agents.iter().find(|a| a.id == id).map(|a| (a.output.len(), a.output.back().cloned()))
            }
            _ => None,
        }
        .unwrap_or_default();
        if !snapshot.merge(&mut self.account) {
            self.link.send(&ToHost::Resync);
            return;
        }
        let mut account = snapshot.account;
        // The last game left: `no_game` stands in again, with the global skills as they are now.
        if account.workspaces.is_empty() && !self.account.workspaces.is_empty() {
            self.no_game.reload_skills();
        }
        for workspace in &mut account.workspaces {
            match self.account.workspaces.iter_mut().find(|w| w.id == workspace.id && w.folder == workspace.folder) {
                Some(old) => workspace.skills = std::mem::take(&mut old.skills),
                None => workspace.reload_skills(),
            }
        }
        self.motion.add(diff(&before, &account, &snapshot.studios), animate);
        self.account = account;
        self.settle_later(cx);
        // A place stays starting or stopping until its sync is on or off.
        let account = &self.account;
        self.sync_pending.retain(|(id, name), starting| {
            let place =
                account.workspaces.iter().find(|w| w.id == *id).and_then(|w| w.places.iter().find(|p| &p.name == name));
            place.is_some_and(|p| (p.sync.state == SyncState::Off) == *starting)
        });
        self.studios = snapshot.studios;
        self.open = snapshot.open;
        self.place_studios = snapshot.places;
        // A lane's Studio stays pending until it is as asked, or a new notice says why it is not.
        let failed = snapshot.notice.is_some() && snapshot.notice != self.notice;
        let studios = &self.studios;
        self.studio_pending.retain(|(id, place, lane), asked| {
            let lane = studios.iter().find(|s| s.workspace == *id && &s.place == place && s.lane == *lane);
            !failed && lane.map_or(Studio::Closed, |s| s.studio) != *asked
        });
        self.notice = snapshot.notice;
        self.bridge = snapshot.bridge;
        let found = current.and_then(|id| self.account.workspaces.iter().position(|w| w.id == id));
        self.current = found.unwrap_or(self.current).min(self.account.workspaces.len().saturating_sub(1));
        // A workspace whose last game left it is gone.
        if let Picked::Group(name) = &self.picked
            && !self.account.workspaces.iter().any(|w| w.group.as_ref() == Some(name))
        {
            self.picked = Picked::All;
        }
        if let Page::Agent(id) = self.page
            && let Some(output) = self.workspace().agents.iter().find(|a| a.id == id).map(|a| &a.output)
        {
            let same = |a: &OutputLine, b: &OutputLine| a.at == b.at && a.text == b.text;
            // Past its cap the host drops lines from the front: unfolded and selected lines keep
            // to theirs.
            let at = last.as_ref().and_then(|old| output.iter().rposition(|l| same(l, old)));
            let dropped = at.map_or(0, |at| len.saturating_sub(1 + at));
            if dropped > 0 {
                self.output_lines = self.output_lines.iter().filter_map(|i| i.checked_sub(dropped)).collect();
                self.output_selection.shift(dropped);
            }
        }
        self.refresh_sync_log();
        // A place new since the Places page opened gets its toolchain note.
        if matches!(self.page, Page::Places | Page::AllPlaces) {
            self.read_toolchains();
        }
        cx.notify();
    }

    /// The current workspace's id, which commands name.
    pub fn workspace_id(&self) -> WorkspaceId {
        self.workspace().id
    }

    /// Answers approval `event` of agent `agent` of game `w`.
    pub fn decide_in(&mut self, w: usize, agent: usize, event: usize, decision: Decision, cx: &mut Context<Self>) {
        let Some(workspace) = self.account.workspaces.get(w) else { return };
        // With Refuse changed uploads on, a file changed since the agent asked is only denied; the
        // host refuses it too, should it change after this.
        let upload = workspace.agents.get(agent).and_then(|a| match &a.events.get(event)?.kind {
            EventKind::Approval(approval) => approval.upload.as_ref(),
            _ => None,
        });
        if decision != Decision::Deny && self.settings.refuse_changed_uploads && upload.is_some_and(Upload::changed) {
            return;
        }
        if let Some(id) = workspace.agents.get(agent).map(|a| a.id) {
            self.run(Command::Decide { workspace: workspace.id, agent: id, event, decision });
            self.motion.decide(id, event);
        }
        cx.notify();
    }

    /// Unfolds or folds the whole call of the approval at `event` of agent `agent`.
    pub fn toggle_detail(&mut self, agent: AgentId, event: usize, cx: &mut Context<Self>) {
        if !self.details.remove(&(agent, event)) {
            self.details.insert((agent, event));
        }
        cx.notify();
    }

    /// Shows a problem the window ran into in the banner; the host keeps it like its own.
    pub fn show_notice(&mut self, message: String) {
        self.notice = Some(message.clone());
        self.link.send(&ToHost::Command { command: Command::Notice { message } });
    }

    pub fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        self.run(Command::ClearNotice);
        cx.notify();
    }

    pub fn end_session(&mut self, agent: AgentId, cx: &mut Context<Self>) {
        self.run(Command::EndSession { workspace: self.workspace_id(), agent });
        if let Some(index) = self.agent_index(agent) {
            let last = self.workspace().agents[index].events.len().saturating_sub(1);
            self.mark_fresh(index, last);
        }
        cx.notify();
    }

    /// The page of agent `index` of game `w`.
    pub fn agent_page(&self, w: usize, index: usize) -> Page {
        Page::Agent(self.account.workspaces[w].agents[index].id)
    }

    /// Where agent `id` sits in the current game's list, which shifts as entries start or go.
    pub fn agent_index(&self, id: AgentId) -> Option<usize> {
        self.workspace().agents.iter().position(|a| a.id == id)
    }

    /// Leaves the page of agent `removed`, which was just taken out, and closes its menu.
    pub fn agent_removed(&mut self, removed: AgentId) {
        let fix = |page: Page| if page == Page::Agent(removed) { Page::Overview } else { page };
        self.page = fix(self.page);
        self.back = fix(self.back);
        self.menu = None;
    }

    /// Marks event `event` of agent `agent` as just made by the user, so it and the agent's status
    /// settle in.
    pub fn mark_fresh(&mut self, agent: usize, event: usize) {
        if let Some(id) = self.workspace().agents.get(agent).map(|a| a.id) {
            self.motion.mark(id, event);
        }
    }

    /// The status icon of agent `agent` of the current game (see `glyph_in`).
    pub fn glyph(&self, agent: usize, status: Status, size: f32) -> AnyElement {
        self.glyph_in(self.current, agent, status, size)
    }

    /// The status icon of agent `agent` of game `w`. When its status just changed, by the user or
    /// not, the new icon arrives once (`status_icon::arrive`).
    pub fn glyph_in(&self, w: usize, agent: usize, status: Status, size: f32) -> AnyElement {
        let agent = self.account.workspaces.get(w).and_then(|g| g.agents.get(agent));
        match agent.and_then(|a| self.motion.status(a.id)) {
            Some(seq) => status_icon::arrive(status, size, seq).into_any_element(),
            None => status_icon::icon(status, size).into_any_element(),
        }
    }

    /// Fades an activity entry in and lifts it into place when it just appeared or changed.
    pub fn settle(&self, agent: AgentId, event: usize, entry: AnyElement) -> AnyElement {
        match self.motion.event(agent, event) {
            Some(seq) => div()
                .relative()
                .child(entry)
                .with_animation(eid("settle", seq * 1000 + event), ease(360), |el, t| {
                    el.opacity(t).top(px(6. * (1. - t)))
                })
                .into_any_element(),
            None => entry,
        }
    }

    /// Brings a new approval card in on Overview and Inbox: it fades up from 8 px below.
    pub fn enter(&self, agent: AgentId, event: usize, card: AnyElement) -> AnyElement {
        match self.motion.event(agent, event) {
            Some(seq) => div()
                .relative()
                .child(card)
                .with_animation(eid("enter", seq * 1000 + event), ease(240), |el, t| {
                    el.opacity(t).top(px(8. * (1. - t)))
                })
                .into_any_element(),
            None => card,
        }
    }

    /// The sync dot of lane `lane` (0 for the place's own) of `place` in this game (see
    /// `sync_dot_in`).
    pub fn sync_dot(&self, place: &str, lane: u8, state: SyncState) -> AnyElement {
        self.sync_dot_in(self.workspace_id(), place, lane, state)
    }

    /// The sync dot of lane `lane` (0 for the place's own) of `place` in game `game`, fading in
    /// when its state just changed.
    pub fn sync_dot_in(&self, game: WorkspaceId, place: &str, lane: u8, state: SyncState) -> AnyElement {
        let key: SyncKey = (game, place.to_string(), lane);
        let dot = sync_dot(state);
        match self.motion.sync(&key) {
            Some(seq) => {
                let id = ElementId::NamedInteger(format!("sync-{place}-{lane}").into(), seq as u64);
                dot.with_animation(id, ease(200), |el, t| el.opacity(t)).into_any_element()
            }
            None => dot.into_any_element(),
        }
    }

    /// Installs or updates the bridge plugin; Settings and Places follow it in snapshots.
    pub fn install_bridge(&mut self, cx: &mut Context<Self>) {
        self.bridge.installing = true;
        self.bridge.last = None;
        self.run(Command::InstallBridge);
        cx.notify();
    }

    /// Installs or updates the Rojo plugin Hangar connects by itself; Settings follows it in snapshots.
    /// `replace` removes Rojo Manager's for it. Without Rojo, a console installs that first.
    pub fn install_rojo_plugin(&mut self, replace: bool, cx: &mut Context<Self>) {
        if hangar_core::find_tool("rojo").is_none() {
            self.console(crate::rojo::install_rojo(), cx);
            self.bridge.rojo.last = Some(Err("Rojo is being installed. Click again once it is.".into()));
            return cx.notify();
        }
        self.bridge.rojo.installing = true;
        self.bridge.rojo.last = None;
        self.run(Command::InstallRojoPlugin { replace });
        cx.notify();
    }

    /// Shows, hides or closes the Studio of lane `lane` of `place` in this game (see `studio_to`).
    pub fn set_studio(&mut self, place: String, lane: u8, studio: Studio, window: &mut Window, cx: &mut Context<Self>) {
        match self.place_ref(self.workspace_id(), &place, lane) {
            Some(lane) => self.set_lane_studio_or_ask(lane, studio, window, cx),
            None => self.studio_to(self.workspace_id(), place, lane, studio, false, cx),
        }
    }

    /// Shows, hides or closes a Studio of game `workspace`; the host's engine does it, and the
    /// change comes back in a snapshot. A lane's buttons wait until one shows it so (or
    /// `STUDIO_PENDING` passes); lane 0 is the user's own Studio, which may never report back.
    /// `confirmed`: see `Command::Studio`.
    pub fn studio_to(
        &mut self,
        workspace: WorkspaceId,
        place: String,
        lane: u8,
        studio: Studio,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (workspace, place.clone(), lane);
        if studio == Studio::Shown {
            // The host brings it to the front.
            allow_foreground();
            if self.studio_at(workspace, &place, lane).is_some_and(|s| s.reopens) {
                self.toast(format!("Opening {place} lane {lane} again to show it"), cx);
            }
        }
        self.run(Command::Studio { workspace, place, lane, studio, confirmed });
        cx.notify();
        if lane == 0 {
            return;
        }
        self.studio_pending.insert(key.clone(), studio);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STUDIO_PENDING).await;
            this.update(cx, |this, cx| {
                if this.studio_pending.get(&key) == Some(&studio) {
                    this.studio_pending.remove(&key);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether a Studio's show, hide or close is on its way (see `studio_to`).
    pub fn studio_pending(&self, workspace: WorkspaceId, place: &str, lane: u8) -> bool {
        self.studio_pending.contains_key(&(workspace, place.to_string(), lane))
    }

    /// The game whose rules the page shows: None on Default rules.
    pub fn ruled(&self) -> Option<WorkspaceId> {
        (self.page != Page::DefaultRules).then(|| self.workspace_id())
    }

    /// Sets a rule on the page's rules; None goes back to the default one.
    pub fn set_rule(&mut self, env: Env, action: Action, rule: Option<Rule>, cx: &mut Context<Self>) {
        self.run(Command::SetRule { workspace: self.ruled(), env, action, rule });
        cx.notify();
    }

    /// The experiences `key` reaches, by game: "MyGame live, Obby Rush live".
    pub fn reach(&self, key: &Key) -> String {
        let names: Vec<String> = self
            .account
            .workspaces
            .iter()
            .flat_map(|w| {
                w.experiences
                    .iter()
                    .filter(|e| key.reaches(e.universe_id))
                    .map(move |e| format!("{} {}", w.name, e.env.label().to_lowercase()))
            })
            .collect();
        if names.is_empty() { "None of your games".into() } else { names.join(", ") }
    }

    fn toggle_group(&mut self, group: Group, cx: &mut Context<Self>) {
        match self.collapsed.iter().position(|g| *g == group) {
            Some(index) => _ = self.collapsed.remove(index),
            None => self.collapsed.push(group),
        }
        self.unfolds += 1;
        self.last_fold = Some(group);
        cx.notify();
    }

    /// A sidebar group heading that folds its items away when clicked.
    fn group(&self, group: Group, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = !self.collapsed.contains(&group);
        div()
            .id(match group {
                Group::Workspace => "group-workspace",
                Group::Agents => "group-agents",
                Group::Games => "group-games",
            })
            .flex()
            .items_center()
            .gap(px(4.))
            .flex_shrink_0()
            .mt(px(20.))
            .mb(px(2.))
            .px(px(8.))
            .mx(px(-8.))
            .h(px(24.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(TEXT_SM)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(c().muted))
            .hover(|s| s.text_color(rgb(c().text)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group, cx)))
            .child(match group {
                Group::Workspace => "Game",
                Group::Agents => "Agents",
                Group::Games => "Games",
            })
            .child({
                // The chevron points right while folded and turns down to open, over 140 ms.
                let chevron = icon("chevron-right", 12., c().muted);
                let (from, to) = if open { (0., FRAC_PI_2) } else { (FRAC_PI_2, 0.) };
                if self.last_fold == Some(group) {
                    chevron
                        .with_animation(eid("fold-turn", self.unfolds), ease(140), move |svg, t| {
                            svg.with_transformation(Transformation::rotate(radians(from + (to - from) * t)))
                        })
                        .into_any_element()
                } else {
                    chevron.with_transformation(Transformation::rotate(radians(to))).into_any_element()
                }
            })
    }

    /// Changes settings, saves them for the next launch, and tells the host, which acts on some
    /// (idle close, unanswered approvals, notifications, new Studios).
    pub fn update_settings(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let look = (self.settings.theme, self.settings.mode, self.settings.background.clone());
        change(&mut self.settings);
        self.read_disk();
        if (self.settings.theme, self.settings.mode, self.settings.background.clone()) != look {
            self.apply_theme(cx);
        }
        if let Err(error) = self.settings.save() {
            eprintln!("Could not save settings: {error}");
        }
        self.run(Command::Settings(self.settings.clone()));
        cx.notify();
    }

    /// Takes settings an agent changed; the host saved them and acts on them already.
    fn take_settings(&mut self, settings: Settings, cx: &mut Context<Self>) {
        let old = std::mem::replace(&mut self.settings, settings);
        let look = |s: &Settings| (s.theme, s.mode, s.background.clone());
        if look(&old) != look(&self.settings) {
            self.apply_theme(cx);
        }
        // Its fields hold the old text, which would save over the new.
        if old.guidance != self.settings.guidance {
            self.guidance_editor = None;
        }
        self.startup = crate::startup::enabled();
        self.read_disk();
        cx.notify();
    }

    /// Switches to the settings' theme. A picture decodes off the window's thread first, and is dropped
    /// when another theme was picked meanwhile.
    pub fn apply_theme(&mut self, cx: &mut Context<Self>) {
        let settings = self.settings.clone();
        if matches!(look(settings.theme), Look::Solid(_) | Look::Gradient(_)) {
            return theme::apply(&settings, None, cx);
        }
        cx.spawn(async move |this, cx| {
            let wanted = settings.clone();
            let picture = cx.background_spawn(async move { theme::picture(&wanted) }).await;
            this.update(cx, |this, cx| {
                if (this.settings.theme, &this.settings.background) == (settings.theme, &settings.background) {
                    theme::apply(&settings, picture, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Workspaces mode names the picked workspace: a letter tile, or for All games a gamepad.
        let (name, mark) = match self.grouped() {
            false => {
                let w = self.workspace();
                (w.name.clone(), game_mark(&w.name, w.icon.as_deref(), 20.))
            }
            true if self.picked == Picked::All => (self.picked.label().to_string(), all_games_mark(20.)),
            true => (self.picked.label().to_string(), game_mark(self.picked.label(), None, 20.)),
        };
        TitleBar::new().h(px(TITLE_BAR)).child(
            centered_row()
                .w(px(SIDEBAR))
                .pl(px(TITLE_INSET))
                .pr(px(14.))
                .gap(px(6.))
                .child(
                    // Clicks here are the app's, not the title bar's window drag. A long name
                    // truncates, so the search button stays in the bar.
                    hover_fill(div().id("games"), c().lift, c().lift_press)
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .h(px(28.))
                        .px(px(6.))
                        .ml(px(-6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(self.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Games), |d| d.bg(rgb(c().nav_on)))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open_menu(MenuKind::Games, Hangar::games_menu_at(), Anchor::TopLeft, cx)
                        }))
                        .child(
                            div()
                                .relative()
                                .child(mark)
                                // A game outside the switcher's pick has approvals waiting.
                                .when(self.others_waiting() > 0, |d| {
                                    d.child(
                                        div()
                                            .absolute()
                                            .top(px(-2.))
                                            .right(px(-2.))
                                            .size(px(7.))
                                            .rounded_full()
                                            .border_1()
                                            .border_color(rgb(c().frame))
                                            .bg(rgb(c().orange)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(c().title))
                                .child(name),
                        )
                        .child(icon("chevron-down", 14., c().muted)),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .gap(px(2.))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .children(crate::hidden::eye(self, cx))
                        .child(
                            tool_button("search", "search")
                                .tip(tip_keys("Search", "Ctrl K"))
                                .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
                        ),
                ),
        )
    }

    /// In Settings, the sidebar lists its sections under a way back to the app.
    fn render_settings_sidebar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let back = self.back;
        let mut sidebar = sidebar_frame().child(
            row_with_gap(10.)
                .id("settings-back")
                .flex_shrink_0()
                .h(px(28.))
                .px(px(8.))
                .mx(px(-8.))
                .mb(px(12.))
                .rounded(px(6.))
                .cursor_pointer()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(c().nav))
                .hover(|s| s.text_color(rgb(c().title)))
                .on_click(cx.listener(move |this, _, _, cx| this.go(back, cx)))
                .child(icon("arrow-left", 16., c().muted))
                .child("Back to app"),
        );
        for (index, section) in Section::all().enumerate() {
            sidebar = sidebar.child(self.nav(
                format!("nav-section-{index}"),
                NavLead::Icon(section.icon()),
                section.label(),
                Page::Settings(section),
                None,
                cx,
            ));
        }
        sidebar
    }

    /// Approvals waiting in the games outside `scope`: other than this one, or than the picked
    /// workspace's.
    pub fn others_waiting(&self) -> usize {
        let scope = self.scope();
        let others = self.account.workspaces.iter().enumerate().filter(|(w, _)| !scope.contains(w));
        others.map(|(_, w)| w.pending().count()).sum()
    }

    fn render_sidebar(&self, now: SystemTime, cx: &mut Context<Self>) -> Div {
        if matches!(self.page, Page::Settings(_)) {
            return div().flex().child(self.render_settings_sidebar(cx).h_full());
        }
        let scope = self.scope();
        let games = &self.account.workspaces;
        // The Inbox lists expiring keys beside approvals, and its badge counts both.
        let waiting = scope.iter().map(|&w| games[w].pending().count()).sum::<usize>()
            + overview::expiring(self, false, now).len();
        let mut agents = column_stack().flex_shrink_0();
        if scope.iter().all(|&w| games[w].agents.is_empty()) {
            agents = agents
                .child(centered_row().flex_shrink_0().h(px(28.)).text_color(rgb(c().faint)).child("No agents yet"));
        }
        let row = |this: &Self, (w, index): (usize, usize), cx: &mut Context<Self>| {
            let agent = &games[w].agents[index];
            // In Workspaces mode each agent names its game, faint, after its title.
            let label = match self.grouped() {
                false => agent.title.clone().into_any_element(),
                true => div()
                    .flex()
                    .min_w_0()
                    .gap(px(6.))
                    .child(div().min_w_0().truncate().child(agent.title.clone()))
                    // The game's name gives way first, so the title keeps most of the row.
                    .child(
                        div()
                            .flex_shrink(6.)
                            .min_w(px(36.))
                            .truncate()
                            .text_size(TEXT_SM)
                            .text_color(rgb(c().faint))
                            .child(games[w].name.clone()),
                    )
                    .into_any_element(),
            };
            this.nav_row(
                format!("nav-agent-{w}-{index}"),
                NavLead::Glyph(this.glyph_in(w, index, agent.status(), 16.)),
                label,
                (w, Page::Agent(agent.id)),
                None,
                agent.events.last().map(|e| time(short_ago(e.at, now)).into_any_element()),
                Some(MenuKind::Agent(agent.id)),
                cx,
            )
        };
        let (visible, settled) = self.sidebar_agents();
        for found in visible {
            agents = agents.child(row(self, found, cx));
        }
        // Settled agents wait folded at the end, a click away.
        if !settled.is_empty() {
            // Folded, it still lists the agent of it that is open, so that one keeps its place.
            let open = self.earlier_open;
            agents = agents.child(
                row_with_gap(4.)
                    .id("nav-earlier")
                    .flex_shrink_0()
                    .h(px(28.))
                    .cursor_pointer()
                    .text_size(TEXT_SM)
                    .text_color(rgb(c().faint))
                    .hover(|s| s.text_color(rgb(c().text)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.earlier_open = !this.earlier_open;
                        cx.notify();
                    }))
                    .child(format!("Earlier {}", settled.len()))
                    .child(icon(if open { "chevron-down" } else { "chevron-right" }, 12., c().faint)),
            );
            for found in settled.into_iter().filter(|&(w, i)| self.earlier_shows(w, i)) {
                agents = agents.child(row(self, found, cx));
            }
        }
        let unfold = |group: Group, items: Div| {
            let key = match group {
                Group::Workspace => "unfold-workspace",
                Group::Agents => "unfold-agents",
                Group::Games => "unfold-games",
            };
            (!self.collapsed.contains(&group))
                .then(|| items.with_animation(eid(key, self.unfolds), ease(180), |el, t| el.opacity(t)))
        };
        let top = sidebar_frame()
            .flex_1()
            .min_h_0()
            .child(self.nav("nav-overview", NavLead::Icon("home"), "Overview", Page::Overview, None, cx))
            .child(self.nav(
                "nav-inbox",
                NavLead::Icon("inbox"),
                "Inbox",
                Page::Inbox,
                (waiting > 0).then_some(waiting),
                cx,
            ))
            .child(self.nav("nav-activity", NavLead::Icon("pulse"), "Activity", Page::Activity, None, cx))
            .when(self.grouped(), |d| {
                d.child(self.nav("nav-all-places", NavLead::Icon("cube"), "Places", Page::AllPlaces, None, cx))
            });
        // Games mode: the game's pages, then its agents. Workspaces mode: the workspace's agents,
        // then its games, each opening onto its own pages.
        let scroll = if self.grouped() {
            top.child(self.group(Group::Agents, cx))
                .children(unfold(Group::Agents, agents))
                .child(self.group(Group::Games, cx))
                .children(unfold(Group::Games, column_stack().flex_shrink_0().children(self.games_nav(&scope, cx))))
        } else {
            top.child(self.group(Group::Workspace, cx))
                .children(unfold(Group::Workspace, column_stack().flex_shrink_0().children(self.workspace_nav(cx))))
                .child(self.group(Group::Agents, cx))
                .children(unfold(Group::Agents, agents))
        }
        .child(div().flex_shrink_0().h(px(12.)));
        // Global skills and keys belong to the account, not the game, so they sit apart at the bottom.
        column_stack().w(px(SIDEBAR)).flex_shrink_0().child(scroll).child(
            column_stack()
                .pl(px(18.))
                .pr(px(14.))
                .pt(px(6.))
                .pb(px(2.))
                .border_t_1()
                .border_color(rgb(c().divider))
                .child(self.nav(
                    "nav-global-skills",
                    NavLead::Icon("book"),
                    "Global skills",
                    Page::GlobalSkills,
                    None,
                    cx,
                ))
                // The row's fill reaches 8px past its cell, so 12px leaves 4px before the button.
                .child(
                    row_with_gap(12.)
                        .child(flex_cell().child(self.nav(
                            "nav-keys",
                            NavLead::Icon("key"),
                            "Keys",
                            Page::Keys,
                            None,
                            cx,
                        )))
                        .children(crate::update_view::sidebar_button(self, cx)),
                ),
        )
    }

    fn workspace_nav(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        [
            ("nav-game", "gamepad", "Game", Page::Game),
            ("nav-places", "cube", "Places", Page::Places),
            ("nav-rules", "shield", "Rules", Page::Rules),
            ("nav-skills", "book", "Skills", Page::Skills),
        ]
        .into_iter()
        .map(|(key, name, label, page)| self.nav(key, NavLead::Icon(name), label, page, None, cx))
        .collect()
    }

    /// Workspaces mode's Games: the picked workspace's games in the account's order, which a drag
    /// changes, each row opening its Game page, with a dot while one of its agents waits (orange)
    /// or runs. The open game's other pages sit indented under it.
    fn games_nav(&self, scope: &[usize], cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        for &w in scope {
            let game = &self.account.workspaces[w];
            let statuses: Vec<Status> = game.agents.iter().map(|a| a.status()).collect();
            let dot = [(Status::Waiting, c().orange), (Status::Running, c().yellow)]
                .into_iter()
                .find(|(status, _)| statuses.contains(status))
                .map(|(_, color)| {
                    let dot = div().size(px(7.)).rounded_full().bg(rgb(color));
                    centered_row().size(px(16.)).justify_center().child(dot).into_any_element()
                });
            let row = self.nav_row(
                format!("nav-game-{w}"),
                NavLead::Glyph(game_mark(&game.name, game.icon.as_deref(), 16.)),
                game.name.clone(),
                (w, Page::Game),
                None,
                dot,
                None,
                cx,
            );
            rows.push(self.draggable_game(w, row, cx));
            let open =
                w == self.current && matches!(self.nav_page(), Page::Game | Page::Places | Page::Rules | Page::Skills);
            if open {
                let pages = [
                    ("places", "cube", "Places", Page::Places),
                    ("rules", "shield", "Rules", Page::Rules),
                    ("skills", "book", "Skills", Page::Skills),
                ];
                for (key, name, label, page) in pages {
                    let row = self.nav_row(
                        format!("nav-game-{w}-{key}"),
                        NavLead::Icon(name),
                        label,
                        (w, page),
                        None,
                        None,
                        None,
                        cx,
                    );
                    rows.push(div().pl(px(18.)).child(row).into_any_element());
                }
            }
        }
        rows
    }

    /// Game `w`'s sidebar row, made draggable: dropped on another game's row, it takes that row's
    /// place (`Command::MoveWorkspace`). The row it would land on shows a line on the side it
    /// lands.
    fn draggable_game(&self, w: usize, row: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let game = &self.account.workspaces[w];
        let dragged = DraggedGame { id: game.id, index: w, name: game.name.clone().into(), icon: game.icon.clone() };
        let target = game.id;
        div()
            .id(eid("drag-game", w))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            // The border takes the margin's room, so nothing moves while it shows.
            .drag_over::<DraggedGame>(move |style, dragged, _, _| match dragged.index.cmp(&w) {
                std::cmp::Ordering::Greater => style.border_t_2().mt(px(-2.)).border_color(rgb(c().focus)),
                std::cmp::Ordering::Less => style.border_b_2().mb(px(-2.)).border_color(rgb(c().focus)),
                std::cmp::Ordering::Equal => style,
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedGame, _, cx| this.move_game(dragged.id, target, cx)))
            .child(row)
            .into_any_element()
    }

    /// Moves game `id` to where game `to` is, keeping the current game current.
    fn move_game(&mut self, id: WorkspaceId, to: WorkspaceId, cx: &mut Context<Self>) {
        let current = self.workspace_id();
        self.run(Command::MoveWorkspace { workspace: id, to });
        self.current = self.account.workspaces.iter().position(|w| w.id == current).unwrap_or(self.current);
        cx.notify();
    }

    /// A sidebar row. Its label is `nav` and its icon muted, both `title` while its page is open;
    /// `badge` is the Inbox count, in orange, rising in when it grows. Its tooltip names the
    /// page's shortcut, if it has one.
    fn nav(
        &self,
        key: impl Into<SharedString>,
        lead: NavLead,
        label: impl Into<SharedString>,
        page: Page,
        badge: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.nav_row(key, lead, label.into(), (self.current, page), badge, None, None, cx)
    }

    /// A sidebar row as `nav` draws it, opening page `to.1` of game `to.0`, with `trail` (an
    /// agent's last activity, a game's status dot) at the right, and `menu` opening on right-click.
    #[allow(clippy::too_many_arguments)]
    fn nav_row(
        &self,
        key: impl Into<SharedString>,
        lead: NavLead,
        label: impl IntoElement,
        (w, page): (usize, Page),
        badge: Option<usize>,
        trail: Option<AnyElement>,
        menu: Option<MenuKind>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key: SharedString = key.into();
        let on = w == self.current && self.nav_page() == page;
        let lead = match lead {
            NavLead::Icon(name) => icon(name, 16., if on { c().title } else { c().muted }).into_any_element(),
            NavLead::Glyph(glyph) => glyph,
        };
        let grew = self.motion.inbox(self.workspace_id());
        let row = div()
            .id(key.clone())
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(10.))
            .h(px(28.))
            .px(px(8.))
            .mx(px(-8.))
            .rounded(px(6.))
            .cursor_pointer()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if on { c().title } else { c().nav }))
            .on_click(cx.listener(move |this, _, _, cx| this.open_in(w, page, cx)))
            .when_some(chord_key(page), |d, (name, keys)| d.tip(tip_keys(name, keys).right()))
            .when_some(menu, |d, menu| {
                d.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| this.menu_in(w, menu, e.position, cx)),
                )
            })
            .child(lead)
            .child(flex_cell().truncate().child(label))
            .children(trail)
            .when_some(badge, |d, count| {
                let badge = div()
                    .relative()
                    .min_w(px(16.))
                    .flex()
                    .justify_end()
                    .text_size(TEXT_SM)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(c().orange))
                    .child(count.to_string());
                d.child(match grew {
                    Some(seq) => badge
                        .with_animation(eid("badge-in", seq), ease(200), |el, t| el.opacity(t).top(px(4. * (1. - t))))
                        .into_any_element(),
                    None => badge.into_any_element(),
                })
            });
        // The open page's row is filled a step; the others fade a fill in under the pointer.
        if on {
            row.bg(rgb(c().nav_on)).into_any_element()
        } else {
            hover_fill(row, c().lift, c().lift_press).into_any_element()
        }
    }
}

impl Render for Hangar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_skill_editor(window, cx);
        self.sync_game_fields(window, cx);
        self.sync_guidance_editor(window, cx);
        self.sync_instructions_editor(window, cx);
        self.prepare_activity();
        self.prepare_output();
        self.prepare_timeline();
        self.width = window.viewport_size().width;
        self.height = window.viewport_size().height;
        let now = SystemTime::now();
        let root = div()
            .id("root")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(c().frame))
            .font_family(FONT)
            .text_size(TEXT_BASE)
            .text_color(rgb(c().text))
            .children(backdrop::layer(window));
        // Under the setup there is nothing to draw until it leaves. A toast rises above the notice
        // banner while one floats at the foot of the page, so neither covers the other.
        let toast_at = if self.notice.is_some() && !self.setting_up() { 80. } else { 20. };
        let root = if self.setting_up() { root } else { self.render_app(root, now, cx) }
            .children(crate::setup::layer(self, window, cx))
            .children(self.render_overlay(cx))
            .children(self.toast.as_ref().map(|t| toast(t.text.clone(), t.seq, t.leaving, toast_at)))
            .child(self.tips.clone())
            .into_any_element();
        end_frame(window);
        root
    }
}

impl Hangar {
    /// The title bar, sidebar, page and what floats over them, in `root`.
    fn render_app(&self, root: Stateful<Div>, now: SystemTime, cx: &mut Context<Self>) -> Stateful<Div> {
        root.child(self.render_title_bar(cx))
            .child(
                div().flex().flex_1().min_h_0().pr(px(8.)).pb(px(8.)).child(self.render_sidebar(now, cx)).child(
                    column_stack()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(rgb(c().border))
                        .bg(rgb(c().panel))
                        .overflow_hidden()
                        .children(crate::update_view::unclean_banner(self, cx))
                        .child(pages::render(self, now, cx))
                        .children(pages::notice_banner(self, cx)),
                ),
            )
            .children(self.render_menu(cx))
            .children(crate::update_view::popover(self, cx))
    }
}

/// A round gray letter mark for a game.
pub fn avatar(name: &str, size: f32) -> Div {
    let letter: String = name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    centered_row()
        .size(px(size))
        .flex_shrink_0()
        .justify_center()
        .rounded_full()
        .bg(rgb(c().border_2))
        .text_size(px(size * 0.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(c().title))
        .child(letter)
}

/// A game's mark: its icon, or else its first letter on a tile; rounded to a quarter of `size`.
pub fn game_mark(name: &str, icon: Option<&str>, size: f32) -> AnyElement {
    match icon.and_then(hangar_core::custom_background) {
        Some(path) => img(path)
            .size(px(size))
            .flex_shrink_0()
            .rounded(px(size / 4.))
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => avatar(name, size).rounded(px(size / 4.)).into_any_element(),
    }
}

/// A game dragged in the sidebar's Games, drawn under the pointer as its row.
#[derive(Clone)]
struct DraggedGame {
    id: WorkspaceId,
    /// Its index in the account when the drag began, to tell up from down.
    index: usize,
    name: SharedString,
    icon: Option<String>,
}

impl Render for DraggedGame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // Drawn outside the window's root, so it sets its own text; the row's -8 margin is left out.
        row_with_gap(10.)
            .w(px(SIDEBAR - 16.))
            .h(px(28.))
            .px(px(8.))
            .ml(px(-8.))
            .rounded(px(6.))
            .bg(rgb(c().nav_on))
            .font_family(FONT)
            .text_size(TEXT_BASE)
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(c().title))
            .child(game_mark(&self.name, self.icon.as_deref(), 16.))
            .child(flex_cell().truncate().child(self.name.clone()))
    }
}

/// All games' mark in the Workspaces switcher: a gamepad on a tile, as round as `game_mark`'s.
pub fn all_games_mark(size: f32) -> AnyElement {
    centered_row()
        .size(px(size))
        .flex_shrink_0()
        .justify_center()
        .rounded(px(size / 4.))
        .bg(rgb(c().border_2))
        .child(icon("gamepad", size * 0.7, c().title))
        .into_any_element()
}

/// The sidebar's scrolling column. Everything in it is `flex_shrink_0`: once it overflows, a
/// column would first squeeze rows down to their text, moving everything when a group unfolds,
/// before it scrolls.
fn sidebar_frame() -> Stateful<Div> {
    column_stack().id("sidebar").w(px(SIDEBAR)).flex_shrink_0().pt(px(8.)).pl(px(18.)).pr(px(14.)).overflow_y_scroll()
}

/// "now", "40s", "14m", "3h", "2d": an agent's last activity in the sidebar.
fn short_ago(at: SystemTime, now: SystemTime) -> String {
    let secs = now.duration_since(at).unwrap_or_default().as_secs();
    match secs {
        0..10 => "now".into(),
        10..60 => format!("{secs}s"),
        60..3_600 => format!("{}m", secs / 60),
        3_600..86_400 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// The pages G then a key opens, with each one's name and shortcut for tooltips and the cheat
/// sheet. Lanes are on Places (P).
const CHORDS: [(&str, Page, &str, &str); 7] = [
    ("o", Page::Overview, "Overview", "G O"),
    ("i", Page::Inbox, "Inbox", "G I"),
    ("a", Page::Activity, "Activity", "G A"),
    ("k", Page::Keys, "Keys", "G K"),
    ("p", Page::Places, "Places", "G P"),
    ("s", Page::Skills, "Skills", "G S"),
    ("r", Page::Rules, "Rules", "G R"),
];

/// The page G then `key` opens.
fn chord_page(key: &str) -> Option<Page> {
    CHORDS.iter().find(|(k, ..)| *k == key).map(|(_, page, ..)| *page)
}

/// A page's name and its G shortcut, when it has one.
fn chord_key(page: Page) -> Option<(&'static str, &'static str)> {
    CHORDS.iter().find(|(_, p, ..)| *p == page).map(|(_, _, name, keys)| (*name, *keys))
}

/// Every shortcut, as (keys, what it does), for the `?` cheat sheet.
pub fn shortcuts() -> Vec<(&'static str, &'static str)> {
    let mut all = vec![
        ("Ctrl K", "Search"),
        ("[  ]", "Previous or next agent"),
        ("J  K", "Move between approvals in the Inbox"),
        ("Ctrl Shift A", "Allow the approval in focus"),
        ("Ctrl Shift D", "Deny the approval in focus"),
        ("Ctrl ,", "Settings"),
        ("Ctrl C", "Copy the selected Output lines"),
        ("?", "These shortcuts"),
    ];
    all.extend(CHORDS.iter().map(|(_, _, name, keys)| (*keys, *name)));
    all
}

/// A foldable sidebar group.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    /// The current game's pages (Games mode).
    Workspace,
    Agents,
    /// The picked workspace's games (Workspaces mode).
    Games,
}

/// What leads a sidebar row: an icon the row colors, or an agent's status icon.
enum NavLead {
    Icon(&'static str),
    Glyph(AnyElement),
}
