//! What floats over the window: forms that add or edit, a confirm before anything destructive,
//! the command palette, a changed file's diff, a sync's diagnostics, and the shortcut cheat sheet.
//! One overlay is open at a time (`Hangar::overlay`); Escape closes it, Enter (Ctrl+Enter in a
//! multi-line field) submits and Tab moves between its fields and buttons (see `Hangar::on_key`).
//!
//! Every dialog has the same frame (`Hangar::dialog`): a header with its title and a one-line
//! description; the body, its fields labeled above with a line under each for a
//! hint or what is wrong with it (`ui::form_field`); and a footer with a secondary action on the
//! left and Cancel and the primary action on the right. The skill page's fields live here too,
//! written to the skill's file a moment after the last edit.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui_kit::component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{AgentId, Command, Env, Key, PlaceIds, Secret, SkillKind, SyncMode, after_removal, discover, skills};

use crate::agent::{DiffSheet, FileDiff, diff_sheet};
use crate::hub::KeyCheck;
use crate::imports::{GithubForm, RmForm, SkillUpdate};
use crate::ipc::ToHost;
use crate::places::{SyncSheet, short_path, sync_sheet};
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, Section, SkillSave, eid};

pub enum Overlay {
    Key(KeyForm),
    Workspace(WorkspaceForm),
    Place(PlaceForm),
    Task(TaskForm),
    Rename {
        agent: usize,
        title: Entity<InputState>,
    },
    /// Names a new role and gives skill `skill` to it.
    NewRole {
        skill: usize,
        name: Entity<InputState>,
    },
    Confirm(Confirm),
    Palette(Palette),
    Diff(DiffSheet),
    Sync(SyncSheet),
    Import(ImportForm),
    /// Add skills from a GitHub link.
    Github(GithubForm),
    /// A linked skill's new version on GitHub, against the local one.
    SkillUpdate(SkillUpdate),
    /// Import from Rojo Manager: its projects, ticked to become places.
    RojoManager(RmForm),
    Shortcuts,
}

/// Which field a form's problem is about, so it shows under that field; `Form` for one that is
/// about no field, shown in the footer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Name,
    Secret,
    Expires,
    Live,
    Test,
    Folder,
    Command,
    Title,
    Studio,
    Url,
    Form,
}

/// What is wrong with what a form holds, and where.
pub type Problem = (Field, &'static str);

/// Dialog widths: confirms and one-field forms, most forms, and forms with wide controls.
pub const SMALL: f32 = 480.;
pub const DEFAULT: f32 = 560.;
pub const LARGE: f32 = 720.;

/// Adds a key, or edits key `index`. Left empty on edit, the secret field keeps the old secret. A
/// secret pasted or typed is checked with Roblox, which fills in the rest.
pub struct KeyForm {
    index: Option<usize>,
    /// The key's own id on edit, a new one on add; its secret is stored under it.
    id: String,
    name: Entity<InputState>,
    secret: Entity<InputState>,
    owner: Entity<InputState>,
    /// The key's Roblox user, from the last check or the saved key.
    user: Option<u64>,
    /// Days until the key expires, empty for never.
    expires: Entity<InputState>,
    /// What `expires` was last set to, so an untouched field keeps the exact expiry, `expires_at`.
    expires_was: String,
    expires_at: Option<SystemTime>,
    reach: Vec<u64>,
    scopes: Vec<hangar_core::Scope>,
    check: Check,
    /// Counts changes to `check`, so the secret field's status icon fades in once per change.
    check_seq: usize,
    /// The check whose answer the form waits for; 0 for none.
    check_id: u64,
    /// The pending check; a new secret replaces it, which cancels it.
    check_task: Option<Task<()>>,
    _secret_changes: Subscription,
}

/// Where checking the pasted secret with Roblox stands.
#[derive(Clone, PartialEq)]
enum Check {
    Idle,
    Checking,
    Checked,
    Failed(String),
}

impl KeyForm {
    fn set_check(&mut self, check: Check) {
        if self.check != check {
            self.check = check;
            self.check_seq += 1;
        }
    }
}

/// Adds a game, or edits game `index`.
pub struct WorkspaceForm {
    index: Option<usize>,
    name: Entity<InputState>,
    live: Entity<InputState>,
    test: Entity<InputState>,
    folder: Option<PathBuf>,
    /// A new game's place folders found in its folder, with what each suggests and whether the
    /// user keeps it ticked to add.
    found: Vec<(PathBuf, discover::Found, bool)>,
}

/// Makes a project in an empty folder from a place open in Studio, then adds it as a place.
pub struct ImportForm {
    /// The bridge id of the picked Studio (see `Snapshot::open`).
    studio: Option<u64>,
    name: Entity<InputState>,
    folder: Option<PathBuf>,
}

/// What a picked folder is for.
#[derive(Clone, Copy)]
pub enum FolderFor {
    Place,
    WorkspaceForm,
    Import,
    /// The current workspace's game folder, set straight from the Game page.
    Game,
}

/// Adds a place, or edits place `index`, whose name stays (lanes and agents know it by name).
pub struct PlaceForm {
    index: Option<usize>,
    name: Entity<InputState>,
    /// The place's ID in the live and the test experience; at least one.
    live: Entity<InputState>,
    test: Entity<InputState>,
    folder: Option<PathBuf>,
    /// The picked sync mode; a Custom one takes its command from `command` on submit.
    mode: SyncMode,
    command: Entity<InputState>,
    /// The toolchain file the mode was suggested from, when the picked folder had one.
    suggested: Option<&'static str>,
}

/// The sync modes a place can pick, in the order the form shows them.
const MODES: [SyncMode; 5] =
    [SyncMode::Hangar, SyncMode::Rojo, SyncMode::Argon, SyncMode::Custom { command: String::new() }, SyncMode::None];

/// A new agent task: it waits, queued, until an agent connects and takes it. Whichever MCP client
/// claims it is its client. With `edit`, it changes that queued task instead.
pub struct TaskForm {
    edit: Option<AgentId>,
    title: Entity<InputState>,
    goal: Entity<TextareaState>,
    /// Index into the workspace's places.
    place: usize,
    role: Option<String>,
}

/// A destructive action waiting for the user to confirm it.
#[derive(Clone, Copy)]
pub enum Confirm {
    RemoveKey(usize),
    DeleteWorkspace(usize),
    RemovePlace(usize),
    RemoveAgent(usize),
    EndSession(usize),
    DeleteSkill(usize),
    ResetDemo,
}

pub struct Palette {
    query: Entity<InputState>,
    selected: usize,
    /// The row the highlight slides from, and the slide's number; None snaps it (a new query).
    from: Option<(usize, usize)>,
    slides: usize,
    scroll: ScrollHandle,
    _changes: Subscription,
}

impl Palette {
    /// Moves the one highlight to `index`, sliding from where it was.
    fn select(&mut self, index: usize) {
        if index != self.selected {
            self.slides += 1;
            self.from = Some((self.selected, self.slides));
            self.selected = index;
        }
    }
}

/// Where a palette hit goes, or what it opens.
#[derive(Clone, Copy)]
enum Target {
    Page(Page),
    Workspace(usize),
    NewTask,
    AddKey,
    AddPlace,
    NewGame,
}

struct Hit {
    label: String,
    kind: &'static str,
    icon: &'static str,
    target: Target,
}

/// The open skill page's fields; every edit saves into the skill.
pub struct SkillEditor {
    pub index: usize,
    pub name: Entity<InputState>,
    pub summary: Entity<InputState>,
    pub body: Entity<TextareaState>,
    /// The role the skill had last, which it gets back when it goes from General to Role.
    role: String,
    _changes: Vec<Subscription>,
}

const PALETTE_HITS: usize = 12;
/// Palette rows are this tall; the list shows nine before it scrolls.
const HIT: f32 = 36.;
/// Shorter than any Open Cloud key, so typing the first characters never asks Roblox.
const MIN_SECRET: usize = 20;
/// How long after the last edit a skill is written, or a typed secret checked.
const SETTLE: Duration = Duration::from_millis(500);

fn input(
    placeholder: &'static str,
    value: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<Hangar>,
) -> Entity<InputState> {
    let value = value.into();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder).default_value(value))
}

/// A field's text, trimmed.
fn text(state: &Entity<InputState>, cx: &App) -> String {
    state.read(cx).value().trim().to_string()
}

/// An optional number field: empty is None, anything but a whole number is `problem`.
fn number(state: &Entity<InputState>, problem: Problem, cx: &App) -> Result<Option<u64>, Problem> {
    match text(state, cx) {
        value if value.is_empty() => Ok(None),
        value => value.parse().map(Some).map_err(|_| problem),
    }
}

fn on_change<E>(this: &mut Hangar, _: Entity<E>, event: &InputEvent, cx: &mut Context<Hangar>) {
    if matches!(event, InputEvent::Change) {
        this.save_skill(cx);
    }
}

/// Checks a secret with Roblox once the user stops typing; a paste arrives as one change.
fn on_secret(
    this: &mut Hangar,
    state: &Entity<InputState>,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut Context<Hangar>,
) {
    if !matches!(event, InputEvent::Change) {
        return;
    }
    let secret = state.read(cx).value().trim().to_string();
    let Some(Overlay::Key(form)) = &mut this.overlay else { return };
    if secret.len() < MIN_SECRET {
        form.set_check(Check::Idle);
        form.check_id = 0;
        form.check_task = None;
        cx.notify();
        return;
    }
    form.set_check(Check::Checking);
    // The host asks Roblox; its answer comes back as `key_checked`.
    form.check_task = Some(cx.spawn_in(window, async move |this, cx| {
        cx.background_executor().timer(SETTLE).await;
        this.update(cx, |this, _| {
            this.key_check += 1;
            let id = this.key_check;
            if let Some(Overlay::Key(form)) = &mut this.overlay {
                form.check_id = id;
            }
            this.link.send(&ToHost::CheckKey { id, secret });
        })
        .ok();
    }));
    cx.notify();
}

/// Whole days from `now` until `at`, as the expiry field shows them.
fn days_until(at: SystemTime, now: SystemTime) -> String {
    (at.duration_since(now).unwrap_or_default().as_secs() / 86_400).to_string()
}

impl Hangar {
    /// Opens `overlay` and focuses `focus` (its first field), or the window for a confirm.
    pub fn show(&mut self, overlay: Overlay, focus: Option<FocusHandle>, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = Some(overlay);
        self.overlay_seq += 1;
        self.form_error = None;
        self.menu = None;
        window.focus(&focus.unwrap_or_else(|| self.focus.clone()), cx);
        cx.notify();
    }

    pub fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.form_error = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn open_key(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let key = index.and_then(|i| self.account.keys.get(i));
        let expires_was =
            key.and_then(|k| k.days_left(SystemTime::now())).map(|days| days.to_string()).unwrap_or_default();
        let id = key.map_or_else(hangar_core::random_id, |k| k.id.clone());
        let (name, owner, user, reach, scopes, expires_at) = key
            .map_or((String::new(), "You".into(), None, Vec::new(), Vec::new(), None), |k| {
                (k.name.clone(), k.owner.clone(), k.user, k.universes.clone(), k.scopes.clone(), k.expires)
            });
        let hint = if index.is_some() {
            "Secret set. Paste a new one to replace it"
        } else {
            "Paste the key from Creator Hub"
        };
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder(hint));
        let secret_changes = cx.subscribe_in(&secret, window, on_secret);
        let form = KeyForm {
            index,
            id,
            name: input("Main key", name, window, cx),
            secret,
            owner: input("You, a user, or a group", owner, window, cx),
            user,
            expires: input("Never", expires_was.clone(), window, cx),
            expires_was,
            expires_at,
            reach,
            scopes,
            check: Check::Idle,
            check_seq: 0,
            check_id: 0,
            check_task: None,
            _secret_changes: secret_changes,
        };
        // A new key starts at its secret, which fills in the rest.
        let focus = if index.is_some() { &form.name } else { &form.secret }.focus_handle(cx);
        self.show(Overlay::Key(form), Some(focus), window, cx);
    }

    /// Opens key `index` for a new secret, the field focused: for a key about to expire.
    pub fn rotate_key(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.open_key(Some(index), window, cx);
        if let Some(Overlay::Key(form)) = &self.overlay {
            let secret = form.secret.focus_handle(cx);
            window.focus(&secret, cx);
        }
    }

    /// Asks the host to check key `index`'s stored secret with Roblox again; the answer comes
    /// back as `key_rechecked`. The secret itself never reaches the window.
    pub fn recheck_key(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(key) = self.account.keys.get(index).map(|k| k.id.clone()) else { return };
        if self.rechecking.insert(key.clone()) {
            self.link.send(&ToHost::RecheckKey { key });
        }
        cx.notify();
    }

    /// Takes what Roblox now says about a stored key: its reach, scopes and expiry, keeping the
    /// name the user gave it. A failure goes to the banner.
    pub fn key_rechecked(&mut self, id: String, info: Result<KeyCheck, String>, cx: &mut Context<Self>) {
        self.rechecking.remove(&id);
        let Some(key) = self.account.keys.iter().find(|k| k.id == id).cloned() else { return };
        match info {
            Ok(info) => {
                let all = self.account.workspaces.iter().flat_map(|w| w.experiences.iter().map(|e| e.universe_id));
                let universes = info.reach.unwrap_or_else(|| all.collect());
                let key = Key { user: info.user, universes, scopes: info.scopes, expires: info.expires, ..key };
                let name = key.name.clone();
                self.run(Command::SaveKey { key, secret: None });
                if info.expired {
                    self.show_notice(format!("Roblox says {name} has expired. Rotate it under Keys."));
                } else {
                    self.toast(format!("{name} checked with Roblox"), cx);
                }
            }
            Err(error) => self.show_notice(format!("Could not check {} with Roblox: {error}", key.name)),
        }
        cx.notify();
    }

    pub fn open_workspace(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = index.and_then(|i| self.account.workspaces.get(i));
        let name = workspace.map(|w| w.name.clone()).unwrap_or_default();
        let id = |env| workspace.and_then(|w| w.experience(env)).map(|e| e.universe_id.to_string()).unwrap_or_default();
        let (live, test) = (id(Env::Live), id(Env::Test));
        let form = WorkspaceForm {
            index,
            name: input("MyGame", name, window, cx),
            live: input("Optional", live, window, cx),
            test: input("Optional", test, window, cx),
            folder: workspace.and_then(|w| w.folder.clone()),
            found: Vec::new(),
        };
        let focus = form.name.focus_handle(cx);
        self.show(Overlay::Workspace(form), Some(focus), window, cx);
    }

    /// Opens Import place, with the Studio picked when only one is open.
    pub fn open_import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let only = (self.open.len() == 1).then(|| &self.open[0]);
        let name = only.map(|s| studio_name(&s.name)).unwrap_or_default();
        let form = ImportForm { studio: only.map(|s| s.bridge), name: input("Lobby", name, window, cx), folder: None };
        let focus = form.name.focus_handle(cx);
        self.show(Overlay::Import(form), Some(focus), window, cx);
    }

    pub fn open_place(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let place = index.and_then(|i| self.workspace().places.get(i));
        let name = place.map(|p| p.name.clone()).unwrap_or_default();
        let id = |env| place.and_then(|p| p.ids.get(env)).map(|id| id.to_string()).unwrap_or_default();
        let (folder, mode) = (place.map(|p| p.folder.clone()), place.map(|p| p.mode.clone()).unwrap_or_default());
        let command = match &mode {
            SyncMode::Custom { command } => command.clone(),
            _ => String::new(),
        };
        let form = PlaceForm {
            index,
            name: input("Lobby", name, window, cx),
            live: input("123456", id(Env::Live), window, cx),
            test: input("Optional", id(Env::Test), window, cx),
            folder,
            mode,
            command: input("tool serve {project} --port {port}", command, window, cx),
            suggested: None,
        };
        let focus = if index.is_some() { &form.live } else { &form.name }.focus_handle(cx);
        self.show(Overlay::Place(form), Some(focus), window, cx);
    }

    pub fn open_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let goal = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("What should the agent do, and how will it know it's done?")
        });
        let form =
            TaskForm { edit: None, title: input("Fix the shop purchase", "", window, cx), goal, place: 0, role: None };
        let focus = form.title.focus_handle(cx);
        self.show(Overlay::Task(form), Some(focus), window, cx);
    }

    /// The task form filled from agent `index`: to edit it while queued (`edit`), or to run its
    /// task again as a new one.
    pub fn open_task_from(&mut self, index: usize, edit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace();
        let Some(agent) = workspace.agents.get(index) else { return };
        let (title, goal, id) = (agent.title.clone(), agent.goal.clone(), agent.id);
        let place = workspace.places.iter().position(|p| p.name == agent.place).unwrap_or(0);
        // The role whose skills the agent got, if any.
        let role = workspace.roles().into_iter().find(|role| {
            workspace.skills.iter().any(|s| s.kind == SkillKind::Role(role.clone()) && agent.skills.contains(&s.name))
        });
        let goal = cx.new(|cx| TextareaState::new(window, cx).default_value(goal));
        let title = input("Fix the shop purchase", title, window, cx);
        let form = TaskForm { edit: edit.then_some(id), title, goal, place, role };
        let focus = form.title.focus_handle(cx);
        self.show(Overlay::Task(form), Some(focus), window, cx);
    }

    /// Opens the diff sheet on file `selected` of `files`, which agent `index` changed.
    pub fn open_diff(
        &mut self,
        index: usize,
        files: Vec<String>,
        selected: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(agent) = self.workspace().agents.get(index).map(|a| a.id) else { return };
        let sheet = DiffSheet { agent, files, selected, request: 0, loaded: HashMap::new(), shown: selected };
        self.show(Overlay::Diff(sheet), None, window, cx);
        self.select_diff(selected, cx);
    }

    /// Shows file `index` in the open diff sheet, asking the host for its diff. A file read before
    /// shows at once; otherwise the sheet keeps the last diff until the answer comes.
    pub fn select_diff(&mut self, index: usize, cx: &mut Context<Self>) {
        self.diff_seq += 1;
        let (id, workspace) = (self.diff_seq, self.workspace_id());
        let Some(Overlay::Diff(sheet)) = &mut self.overlay else { return };
        let Some(file) = sheet.files.get(index).cloned() else { return };
        (sheet.selected, sheet.request) = (index, id);
        if sheet.loaded.contains_key(&index) {
            sheet.shown = index;
        }
        let agent = sheet.agent;
        self.link.send(&ToHost::Diff { id, workspace, agent, file });
        cx.notify();
    }

    /// The host's answer to diff request `id`: a diff, None outside a git repository, or an
    /// error. One for a file no longer picked is dropped.
    pub fn diff_answer(
        &mut self,
        id: u64,
        result: Result<Option<String>, String>,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if let Some(Overlay::Diff(sheet)) = &mut self.overlay
            && sheet.request == id
        {
            sheet.loaded.insert(sheet.selected, (FileDiff::from_answer(result), path));
            sheet.shown = sheet.selected;
            cx.notify();
        }
    }

    pub fn open_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Overlay::Shortcuts, None, window, cx);
    }

    pub fn open_rename(&mut self, agent: usize, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.workspace().agents.get(agent).map(|a| a.title.clone()).unwrap_or_default();
        let title = input("Title", current, window, cx);
        let focus = title.focus_handle(cx);
        self.show(Overlay::Rename { agent, title }, Some(focus), window, cx);
    }

    pub fn confirm(&mut self, confirm: Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Overlay::Confirm(confirm), None, window, cx);
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = input("Search pages, agents, keys, skills and places", "", window, cx);
        let changes = cx.subscribe(&query, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(Overlay::Palette(palette)) = &mut this.overlay {
                    palette.selected = 0;
                    palette.from = None;
                    palette.scroll.scroll_to_item(0);
                }
                cx.notify();
            }
        });
        let focus = query.focus_handle(cx);
        let palette =
            Palette { query, selected: 0, from: None, slides: 0, scroll: ScrollHandle::new(), _changes: changes };
        self.show(Overlay::Palette(palette), Some(focus), window, cx);
    }

    /// Moves the palette's selection by `step`, wrapping around.
    pub fn palette_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let Some(Overlay::Palette(palette)) = &self.overlay else { return };
        let count = self.hits(&text(&palette.query, cx)).len();
        if let Some(Overlay::Palette(palette)) = &mut self.overlay
            && count > 0
        {
            palette.select((palette.selected as isize + step).rem_euclid(count as isize) as usize);
            // The list's first child is the highlight, so row `i` is child `i + 1`.
            palette.scroll.scroll_to_item(palette.selected + 1);
            cx.notify();
        }
    }

    /// Whether keyboard focus is on a dialog button rather than a field (or nowhere), so Enter
    /// clicks that button instead of submitting.
    pub fn focus_on_button(&self, window: &Window, cx: &App) -> bool {
        let Some(focused) = window.focused(cx) else { return false };
        let fields: Vec<FocusHandle> = match &self.overlay {
            Some(Overlay::Key(form)) => {
                [&form.name, &form.secret, &form.owner, &form.expires].into_iter().map(|f| f.focus_handle(cx)).collect()
            }
            Some(Overlay::Workspace(form)) => {
                [&form.name, &form.live, &form.test].into_iter().map(|f| f.focus_handle(cx)).collect()
            }
            Some(Overlay::Place(form)) => {
                [&form.name, &form.live, &form.test, &form.command].into_iter().map(|f| f.focus_handle(cx)).collect()
            }
            Some(Overlay::Task(form)) => vec![form.title.focus_handle(cx), form.goal.focus_handle(cx)],
            Some(Overlay::Import(form)) => vec![form.name.focus_handle(cx)],
            Some(Overlay::Rename { title, .. }) => vec![title.focus_handle(cx)],
            Some(Overlay::NewRole { name, .. }) => vec![name.focus_handle(cx)],
            Some(Overlay::Github(form)) => vec![form.url.focus_handle(cx)],
            Some(Overlay::Palette(palette)) => vec![palette.query.focus_handle(cx)],
            Some(
                Overlay::Confirm(_)
                | Overlay::Diff(_)
                | Overlay::Sync(_)
                | Overlay::SkillUpdate(_)
                | Overlay::RojoManager(_)
                | Overlay::Shortcuts,
            )
            | None => Vec::new(),
        };
        focused != self.focus && !fields.contains(&focused)
    }

    /// Whether the open dialog has a field that takes Enter as a new line.
    fn takes_lines(&self) -> bool {
        matches!(&self.overlay, Some(Overlay::Task(_)))
    }

    /// Whether the focused field takes Enter as a new line.
    pub fn typing_lines(&self, window: &Window, cx: &App) -> bool {
        matches!(&self.overlay, Some(Overlay::Task(form)) if form.goal.focus_handle(cx).is_focused(window))
    }

    /// Submits the open overlay: it closes once its change is made, or stays open with the problem.
    /// The palette closes and goes to its selected hit, which may open another overlay.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Adding from GitHub asks the host first, so its dialog stays open.
        if matches!(self.overlay, Some(Overlay::Github(_))) {
            return self.github_submit(cx);
        }
        if let Some(Overlay::Palette(palette)) = &self.overlay {
            let target = self.hits(&text(&palette.query, cx)).get(palette.selected).map(|hit| hit.target);
            self.close_overlay(window, cx);
            if let Some(target) = target {
                self.go_to(target, window, cx);
            }
            return;
        }
        let Some(overlay) = self.overlay.take() else { return };
        match self.apply(&overlay, cx) {
            Ok(()) => self.close_overlay(window, cx),
            Err(problem) => {
                self.overlay = Some(overlay);
                self.form_error = Some((problem.0, problem.1.into()));
                self.form_error_seq += 1;
                cx.notify();
            }
        }
    }

    fn apply(&mut self, overlay: &Overlay, cx: &mut Context<Self>) -> Result<(), Problem> {
        match overlay {
            Overlay::Key(form) => self.apply_key(form, cx),
            Overlay::Workspace(form) => {
                let name = text(&form.name, cx);
                if name.is_empty() {
                    return Err((Field::Name, "Give the game a name."));
                }
                let live = number(&form.live, (Field::Live, "Universe IDs are numbers."), cx)?;
                let test = number(&form.test, (Field::Test, "Universe IDs are numbers."), cx)?;
                let folder = form.folder.clone();
                match form.index {
                    Some(index) if index < self.account.workspaces.len() => {
                        let moved = self.account.workspaces[index].folder != form.folder;
                        if moved {
                            self.flush_skill();
                        }
                        let workspace = Some(self.account.workspaces[index].id);
                        self.run(Command::SaveWorkspace { workspace, name, live, test, folder });
                        if moved && index == self.current && matches!(self.page, Page::Skill(_)) {
                            self.go(Page::Skills, cx);
                        }
                    }
                    _ => {
                        self.run(Command::SaveWorkspace { workspace: None, name, live, test, folder });
                        self.switch_workspace(self.account.workspaces.len() - 1, cx);
                        // The place folders the user kept ticked, named by their project files.
                        let workspace = self.workspace_id();
                        for (folder, found, on) in &form.found {
                            let name = found
                                .name
                                .clone()
                                .or_else(|| folder.file_name().map(|n| n.to_string_lossy().into_owned()));
                            let Some(name) = name.filter(|_| *on) else { continue };
                            if self.workspace().places.iter().any(|p| p.name == name) {
                                continue;
                            }
                            let mode = found.mode.clone().map(|(mode, _)| mode).unwrap_or_default();
                            let (ids, folder) = (PlaceIds::default(), folder.clone());
                            self.run(Command::AddPlace { workspace, name, ids, folder, mode });
                        }
                        self.toast("Game created", cx);
                    }
                }
                Ok(())
            }
            Overlay::Place(form) => {
                let name = text(&form.name, cx);
                if name.is_empty() {
                    return Err((Field::Name, "Give the place a name."));
                }
                let live = number(&form.live, (Field::Live, "Place IDs are numbers."), cx)?;
                let test = number(&form.test, (Field::Test, "Place IDs are numbers."), cx)?;
                if live.is_none() && test.is_none() {
                    return Err((Field::Live, "Enter the place's live or test ID."));
                }
                let ids = PlaceIds { live, test };
                let Some(folder) = form.folder.clone() else { return Err((Field::Folder, "Pick the project folder.")) };
                let mode = match &form.mode {
                    SyncMode::Custom { .. } => match text(&form.command, cx) {
                        command if command.is_empty() => {
                            return Err((Field::Command, "Enter the command that serves the project."));
                        }
                        command => SyncMode::Custom { command },
                    },
                    mode => mode.clone(),
                };
                let workspace = self.workspace_id();
                match form.index {
                    Some(place) => self.run(Command::EditPlace { workspace, place, ids, folder, mode }),
                    None if self.workspace().places.iter().any(|p| p.name == name) => {
                        return Err((Field::Name, "A place with this name exists."));
                    }
                    None => self.run(Command::AddPlace { workspace, name, ids, folder, mode }),
                }
                Ok(())
            }
            Overlay::Task(form) => {
                let title = text(&form.title, cx);
                if title.is_empty() {
                    return Err((Field::Title, "Give the task a title."));
                }
                let goal = form.goal.read(cx).value().trim().to_string();
                let workspace = self.workspace();
                let Some(place) = workspace.places.get(form.place) else {
                    return Err((Field::Form, "Add a place to this game first."));
                };
                let skills = workspace.skills_for(form.role.as_deref());
                let place = place.name.clone();
                if let Some(agent) = form.edit {
                    self.run(Command::EditTask { workspace: self.workspace_id(), agent, title, goal, place, skills });
                    self.toast("Task saved", cx);
                    return Ok(());
                }
                self.run(Command::QueueTask { workspace: self.workspace_id(), title, goal, place, skills });
                let index = self.workspace().agents.len() - 1;
                self.go(Page::Agent(index), cx);
                self.mark_fresh(index, 0);
                Ok(())
            }
            Overlay::Rename { agent, title } => {
                let title = text(title, cx);
                if title.is_empty() {
                    return Err((Field::Title, "Give the agent a title."));
                }
                if let Some(id) = self.workspace().agents.get(*agent).map(|a| a.id) {
                    self.run(Command::RenameAgent { workspace: self.workspace_id(), agent: id, title });
                }
                Ok(())
            }
            Overlay::NewRole { skill, name } => {
                let role = text(name, cx);
                if role.is_empty() {
                    return Err((Field::Name, "Give the role a name."));
                }
                self.pick_role(*skill, role, cx);
                Ok(())
            }
            Overlay::Confirm(confirm) => {
                self.confirmed(*confirm, cx);
                Ok(())
            }
            Overlay::SkillUpdate(update) => self.take_update(update, cx),
            Overlay::RojoManager(form) => self.import_rojo_manager(form, cx),
            Overlay::Import(form) => {
                let Some(studio) = form.studio.filter(|id| self.open.iter().any(|s| s.bridge == *id)) else {
                    return Err((Field::Studio, "Pick the Studio to import from."));
                };
                let name = text(&form.name, cx);
                if name.is_empty() {
                    return Err((Field::Name, "Give the place a name."));
                }
                if self.workspace().places.iter().any(|p| p.name == name) {
                    return Err((Field::Name, "A place with this name exists."));
                }
                let Some(folder) = form.folder.clone() else {
                    return Err((Field::Folder, "Pick an empty folder for the project."));
                };
                self.run(Command::ImportPlace { workspace: self.workspace_id(), studio, name, folder });
                self.toast("Importing the place", cx);
                Ok(())
            }
            // `submit` handles the palette and GitHub before they get here; the rest only close.
            Overlay::Palette(_) | Overlay::Github(_) | Overlay::Diff(_) | Overlay::Sync(_) | Overlay::Shortcuts => {
                Ok(())
            }
        }
    }

    /// Fills the key form from what Roblox says about the pasted secret, or says it could not.
    /// An answer for a secret the form no longer holds is ignored.
    pub fn key_checked(
        &mut self,
        id: u64,
        info: Result<KeyCheck, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let all: Vec<u64> =
            self.account.workspaces.iter().flat_map(|w| w.experiences.iter().map(|e| e.universe_id)).collect();
        let Some(Overlay::Key(form)) = &mut self.overlay else { return };
        if form.check_id != id {
            return;
        }
        let info = match info {
            Ok(info) => info,
            Err(error) => {
                form.set_check(Check::Failed(error));
                cx.notify();
                return;
            }
        };
        let set = |state: &Entity<InputState>, value: String, window: &mut Window, cx: &mut Context<Self>| {
            state.update(cx, |state, cx| state.set_value(value, window, cx));
        };
        if text(&form.name, cx).is_empty() && !info.name.is_empty() {
            set(&form.name, info.name.clone(), window, cx);
        }
        if let Some(user) = info.user {
            set(&form.owner, format!("User {user}"), window, cx);
        }
        form.user = info.user;
        form.expires_was = info.expires.map(|at| days_until(at, SystemTime::now())).unwrap_or_default();
        form.expires_at = info.expires;
        set(&form.expires, form.expires_was.clone(), window, cx);
        form.reach = info.reach.unwrap_or(all);
        form.scopes = info.scopes;
        form.set_check(if info.expired {
            Check::Failed("Roblox says this key has expired".into())
        } else {
            Check::Checked
        });
        cx.notify();
    }

    fn apply_key(&mut self, form: &KeyForm, cx: &mut Context<Self>) -> Result<(), Problem> {
        let name = text(&form.name, cx);
        let secret = text(&form.secret, cx);
        let owner = text(&form.owner, cx);
        let days = text(&form.expires, cx);
        if form.index.is_none() && secret.is_empty() {
            return Err((Field::Secret, "Paste the key's secret."));
        }
        if name.is_empty() {
            return Err((Field::Name, "Give the key a name."));
        }
        let expires = match days.as_str() {
            days if days == form.expires_was => form.expires_at,
            "" => None,
            days => match days.parse::<u64>() {
                Ok(days) if days > 0 => Some(SystemTime::now() + Duration::from_secs(days * 86_400)),
                _ => return Err((Field::Expires, "A number of days, or empty for never.")),
            },
        };
        let owner = if owner.is_empty() { "You".into() } else { owner };
        let key = Key {
            id: form.id.clone(),
            name,
            owner,
            user: form.user,
            universes: form.reach.clone(),
            scopes: form.scopes.clone(),
            expires,
            last_used: None,
        };
        // The host stores the secret in Credential Manager before it lists the key.
        self.run(Command::SaveKey { key, secret: (!secret.is_empty()).then_some(Secret(secret)) });
        if form.index.is_none() {
            self.toast("Key added", cx);
        }
        Ok(())
    }

    fn confirmed(&mut self, confirm: Confirm, cx: &mut Context<Self>) {
        match confirm {
            Confirm::RemoveKey(index) if index < self.account.keys.len() => {
                let key = self.account.keys[index].id.clone();
                self.run(Command::RemoveKey { key });
            }
            Confirm::DeleteWorkspace(index)
                if index < self.account.workspaces.len() && self.account.workspaces.len() > 1 =>
            {
                let next = after_removal(index, self.current).unwrap_or(index.min(self.account.workspaces.len() - 2));
                self.run(Command::RemoveWorkspace { workspace: self.account.workspaces[index].id });
                self.skill_write = None;
                self.switch_workspace(next, cx);
            }
            Confirm::RemovePlace(index) if index < self.workspace().places.len() => {
                self.run(Command::RemovePlace { workspace: self.workspace_id(), place: index });
                self.toast("Place removed", cx);
            }
            Confirm::RemoveAgent(index) => {
                let found = self.workspace().agents.get(index).filter(|a| a.removable()).map(|a| a.id);
                if let Some(agent) = found {
                    self.run(Command::RemoveAgent { workspace: self.workspace_id(), agent });
                    self.agent_removed(index);
                }
            }
            Confirm::EndSession(index) => self.end_session(index, cx),
            Confirm::DeleteSkill(index) if index < self.workspace().skills.len() => {
                self.skill_write = None;
                let skill = self.workspace_mut().skills.remove(index);
                if let Some(folder) = self.workspace().folder.clone()
                    && let Err(error) = skills::delete(&folder, &skill)
                {
                    self.show_notice(format!("Could not delete {}'s file: {error}", skill.name));
                }
                self.go(Page::Skills, cx);
            }
            Confirm::ResetDemo => {
                // The host throws everything away and sends the demo back.
                self.run(Command::ResetDemo);
                self.skill_write = None;
                self.current = 0;
                self.back = Page::Overview;
                self.motion.clear();
            }
            _ => {}
        }
    }

    fn go_to(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Page(page) => self.go(page, cx),
            Target::Workspace(index) => self.switch_workspace(index, cx),
            Target::NewTask => self.open_task(window, cx),
            Target::AddKey => self.open_key(None, window, cx),
            Target::AddPlace => self.open_place(None, window, cx),
            Target::NewGame => self.open_workspace(None, window, cx),
        }
    }

    /// What the palette finds for `query`: pages and actions, then this game's agents, skills and
    /// places, then keys, games and settings sections.
    fn hits(&self, query: &str) -> Vec<Hit> {
        let workspace = self.workspace();
        let hit = |label: String, kind, icon, target| Hit { label, kind, icon, target };
        let pages = [
            ("Overview", "home", Page::Overview),
            ("Inbox", "inbox", Page::Inbox),
            ("Activity", "pulse", Page::Activity),
            ("Keys", "key", Page::Keys),
            ("Game", "gamepad", Page::Game),
            ("Places", "cube", Page::Places),
            ("Rules", "shield", Page::Rules),
            ("Skills", "book", Page::Skills),
        ];
        let actions = [
            ("New task", "compose", Target::NewTask),
            ("Add key", "key", Target::AddKey),
            ("Add place", "cube", Target::AddPlace),
            ("New game", "plus", Target::NewGame),
        ];
        let mut all: Vec<Hit> =
            pages.into_iter().map(|(label, icon, page)| hit(label.into(), "Page", icon, Target::Page(page))).collect();
        all.extend(actions.into_iter().map(|(label, icon, target)| hit(label.into(), "Action", icon, target)));
        all.extend(
            workspace
                .agents
                .iter()
                .enumerate()
                .map(|(i, a)| hit(a.title.clone(), "Agent", "bot", Target::Page(Page::Agent(i)))),
        );
        all.extend(
            workspace
                .skills
                .iter()
                .enumerate()
                .map(|(i, s)| hit(skill_name(s), "Skill", "book", Target::Page(Page::Skill(i)))),
        );
        all.extend(workspace.places.iter().map(|p| hit(p.name.clone(), "Place", "cube", Target::Page(Page::Places))));
        all.extend(self.account.keys.iter().map(|k| hit(k.name.clone(), "Key", "key", Target::Page(Page::Keys))));
        all.extend(
            self.account
                .workspaces
                .iter()
                .enumerate()
                .map(|(i, w)| hit(w.name.clone(), "Game", "gamepad", Target::Workspace(i))),
        );
        all.extend(
            Section::shown().map(|s| hit(s.label().into(), "Settings", s.icon(), Target::Page(Page::Settings(s)))),
        );
        let query = query.to_lowercase();
        all.retain(|h| h.label.to_lowercase().contains(&query));
        all.truncate(PALETTE_HITS);
        all
    }

    /// Builds the skill page's fields when it opens, and drops them once it closes.
    pub fn sync_skill_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = match self.page {
            Page::Skill(index) if index < self.workspace().skills.len() => index,
            _ => {
                self.flush_skill();
                self.skill_editor = None;
                return;
            }
        };
        if self.skill_editor.as_ref().is_some_and(|editor| editor.index == index) {
            return;
        }
        self.flush_skill();
        self.skill_save = None;
        let workspace = self.workspace();
        let skill = &workspace.skills[index];
        let new = skill.file.is_empty();
        let (name, summary, body) = (skill.name.clone(), skill.summary.clone(), skill.body.clone());
        let role = match &skill.kind {
            SkillKind::Role(role) => role.clone(),
            SkillKind::General => workspace.roles().into_iter().next().unwrap_or_default(),
        };
        let name = input("Untitled skill", name, window, cx);
        let summary = input("Add a one-line summary", summary, window, cx);
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write the instructions agents get, in markdown")
                .default_value(body)
        });
        let changes =
            vec![cx.subscribe(&name, on_change), cx.subscribe(&summary, on_change), cx.subscribe(&body, on_change)];
        // A skill just added starts at its name.
        if new {
            window.focus(&name.focus_handle(cx), cx);
        }
        self.skill_editor = Some(SkillEditor { index, name, summary, body, role, _changes: changes });
    }

    /// Takes out the open skill, and its file if it has one, when it is blank, so leaving it leaves
    /// no "Untitled skill" behind. Returns its index when it did.
    pub fn drop_blank_skill(&mut self) -> Option<usize> {
        let Page::Skill(index) = self.page else { return None };
        let skill = self.workspace().skills.get(index)?;
        let no_role = match &skill.kind {
            SkillKind::General => true,
            SkillKind::Role(role) => role.is_empty(),
        };
        if !(no_role && skill.name.is_empty() && skill.summary.is_empty() && skill.body.trim().is_empty()) {
            return None;
        }
        self.skill_write = None;
        self.skill_editor = None;
        let skill = self.workspace_mut().skills.remove(index);
        if let Some(folder) = &self.workspace().folder
            && !skill.file.is_empty()
            && let Err(error) = skills::delete(folder, &skill)
        {
            eprintln!("Could not delete the skill's file: {error}");
        }
        self.page = Page::Skills;
        Some(index)
    }

    /// Gives skill `index` to `role`, making it a role skill: the role menu's pick, or New role.
    pub fn pick_role(&mut self, index: usize, role: String, cx: &mut Context<Self>) {
        if let Some(editor) = self.skill_editor.as_mut().filter(|e| e.index == index) {
            editor.role = role.clone();
        }
        if let Some(skill) = self.workspace_mut().skills.get_mut(index) {
            skill.kind = SkillKind::Role(role);
        }
        self.write_skill_soon(cx);
        cx.notify();
    }

    /// Opens New role, which names a role for skill `index`.
    pub fn open_new_role(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let name = input("UI, Data, Building", "", window, cx);
        let focus = name.focus_handle(cx);
        self.show(Overlay::NewRole { skill: index, name }, Some(focus), window, cx);
    }

    /// Copies the skill page's fields into the skill, and writes its file once edits settle.
    fn save_skill(&mut self, cx: &mut Context<Self>) {
        let Some(editor) = &self.skill_editor else { return };
        let index = editor.index;
        let name = text(&editor.name, cx);
        let summary = text(&editor.summary, cx);
        let body = editor.body.read(cx).value().to_string();
        if let Some(skill) = self.workspace_mut().skills.get_mut(index) {
            skill.name = name;
            skill.summary = summary;
            skill.body = body;
        }
        self.write_skill_soon(cx);
        cx.notify();
    }

    /// Makes skill `index` general, or a role skill for the role it had last.
    pub fn set_skill_kind(&mut self, index: usize, general: bool, cx: &mut Context<Self>) {
        let editor = self.skill_editor.as_mut().filter(|e| e.index == index);
        let current = self.account.workspaces[self.current].skills.get(index).map(|s| s.kind.clone());
        let role = match (editor, current) {
            (Some(editor), Some(SkillKind::Role(role))) => {
                editor.role = role.clone();
                role
            }
            (Some(editor), _) => editor.role.clone(),
            (None, _) => String::new(),
        };
        if let Some(skill) = self.workspace_mut().skills.get_mut(index) {
            skill.kind = if general { SkillKind::General } else { SkillKind::Role(role) };
        }
        self.write_skill_soon(cx);
        cx.notify();
    }

    /// Writes the open skill's file `SETTLE` after the last call; each call restarts the wait.
    fn write_skill_soon(&mut self, cx: &mut Context<Self>) {
        self.set_skill_save(SkillSave::Pending);
        self.skill_write = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            this.update(cx, |this, cx| {
                this.flush_skill();
                cx.notify();
            })
            .ok();
        }));
    }

    fn set_skill_save(&mut self, save: SkillSave) {
        if self.skill_save.as_ref().map(|(s, _)| s) != Some(&save) {
            self.skill_save_seq += 1;
            self.skill_save = Some((save, self.skill_save_seq));
        }
    }

    /// Writes the open skill's file now if an edit is waiting: before the page, workspace or
    /// skills change, and when the window loses focus.
    pub fn flush_skill(&mut self) {
        if self.skill_write.take().is_none() {
            return;
        }
        let Some(index) = self.skill_editor.as_ref().map(|editor| editor.index) else { return };
        let workspace = &mut self.account.workspaces[self.current];
        let (Some(folder), Some(skill)) = (&workspace.folder, workspace.skills.get_mut(index)) else { return };
        match skills::save(folder, skill) {
            Ok(()) => self.set_skill_save(SkillSave::Saved),
            Err(error) => {
                let message = format!("Could not write skill {}: {error}", skill.name);
                self.set_skill_save(SkillSave::Failed(error.to_string()));
                self.show_notice(message);
            }
        }
    }

    /// Reads this workspace's skills again, as files may have changed outside Hangar. The open
    /// skill stays open; its fields are rebuilt only when its file changed.
    pub fn reload_skills(&mut self, cx: &mut Context<Self>) {
        self.flush_skill();
        let open = match self.page {
            Page::Skill(index) => self.workspace().skills.get(index).cloned(),
            _ => None,
        };
        self.workspace_mut().reload_skills();
        if let Some(open) = open {
            match self.workspace().skills.iter().position(|s| !open.file.is_empty() && s.file == open.file) {
                Some(index) => {
                    let unchanged = self.workspace().skills[index] == open;
                    self.page = Page::Skill(index);
                    match &mut self.skill_editor {
                        Some(editor) if unchanged => editor.index = index,
                        _ => self.skill_editor = None,
                    }
                }
                None => self.go(Page::Skills, cx),
            }
        }
        cx.notify();
    }

    /// Sets this workspace's game folder and reads the skills in it.
    pub fn set_game_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.flush_skill();
        self.run(Command::SetFolder { workspace: self.workspace_id(), folder });
        if matches!(self.page, Page::Skill(_)) {
            self.go(Page::Skills, cx);
        }
        cx.notify();
    }

    /// A floating panel over a scrim; clicking the scrim closes it. Each time it opens, the panel
    /// drops in and the scrim fades up with it.
    pub fn floating(&self, width: f32, panel: Div, cx: &mut Context<Self>) -> AnyElement {
        let scrim = Hsla::from(rgba(c().scrim));
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(110.))
            .child(
                div()
                    .id("scrim")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_overlay(window, cx)))
                    .with_animation(eid("scrim-in", self.overlay_seq), ease(120), move |el, t| el.bg(scrim.opacity(t))),
            )
            .child(
                floating_surface(panel)
                    .shadow(dialog_shadow())
                    .id("floating")
                    .relative()
                    .w(px(width))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .occlude()
                    .with_animation(eid("floating-in", self.overlay_seq), ease(160), |el, t| {
                        el.opacity(t).top(px(-6. * (1. - t)))
                    }),
            )
            .into_any_element()
    }

    /// What the line under field `field` says: the form's problem when it is about this field,
    /// else `hint`.
    pub fn note(&self, field: Field, hint: Option<&str>) -> Note {
        match &self.form_error {
            Some((at, problem)) if *at == field => Note::Problem(problem.clone(), self.form_error_seq),
            _ => hint.map_or(Note::Empty, |hint| Note::Hint(hint.to_string().into())),
        }
    }

    /// A dialog in the shared frame (see the module doc). A problem about no field fades in on the
    /// footer's left, beside `aside`.
    pub fn dialog(&self, d: Dialog, cx: &mut Context<Self>) -> AnyElement {
        // No close button: Cancel, with its Esc keycap, is the one way out.
        let header = div()
            .px(px(20.))
            .pt(px(19.))
            .pb(px(14.))
            .when(d.body.is_some(), |h| h.border_b_1().border_color(rgb(c().divider)))
            .child(
                div()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(15.))
                            .line_height(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(c().title))
                            .child(d.title),
                    )
                    .children(d.description.map(|text| {
                        div()
                            .mt(px(4.))
                            .text_size(TEXT_BASE)
                            .line_height(px(20.))
                            .text_color(rgb(c().muted))
                            .child(text)
                    })),
            );
        let problem = self.form_error.clone().filter(|(field, _)| *field == Field::Form).map(|(_, problem)| {
            div().truncate().text_size(TEXT_SM).text_color(rgb(c().red)).child(problem).with_animation(
                eid("form-error", self.form_error_seq),
                ease(140),
                |el, t| el.opacity(t),
            )
        });
        let footer = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(16.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgb(c().divider))
            .bg(rgba(c().sunk))
            .children(d.aside)
            .child(div().flex_1().min_w_0().children(problem))
            .child(
                tab_stop(with_keys(button("dialog-cancel", "Cancel", Tone::Secondary, None), "Esc", false))
                    .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
            )
            .child(match d.submit {
                Some((label, tone)) => {
                    // Enter submits, except in a field that takes lines, where Ctrl Enter does.
                    let keys = if self.takes_lines() { "Ctrl ↵" } else { "↵" };
                    tab_stop(with_keys(button("dialog-submit", label, tone, None), keys, tone == Tone::Primary))
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
                        .into_any_element()
                }
                None => div().into_any_element(),
            });
        let body = d.body.map(|body| match d.flush {
            true => div().child(body),
            false => div().px(px(20.)).pt(px(18.)).pb(px(8.)).child(body),
        });
        self.floating(d.width, div().child(header).children(body).child(footer), cx)
    }

    pub fn render_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let overlay = self.overlay.as_ref()?;
        Some(match overlay {
            Overlay::Key(form) => {
                let editing = form.index.is_some();
                let aside = form.index.map(|index| {
                    button("dialog-remove", "Remove", Tone::Danger, Some("trash")).on_click(
                        cx.listener(move |this, _, window, cx| this.confirm(Confirm::RemoveKey(index), window, cx)),
                    )
                });
                let dialog =
                    Dialog::new(if editing { "Edit key" } else { "Add key" }, if editing { "Save" } else { "Add key" })
                        .describe(if editing {
                            "Games use it for keyed actions in the experiences it reaches."
                        } else {
                            "Paste an Open Cloud key. Hangar asks Roblox about it and fills in the rest."
                        })
                        .body(self.key_body(form, cx));
                self.dialog(Dialog { aside, ..dialog }, cx)
            }
            Overlay::Workspace(form) => {
                let editing = form.index.is_some();
                let aside =
                    form.index.filter(|_| self.account.workspaces.len() > 1).map(|index| {
                        button("dialog-remove", "Delete", Tone::Danger, Some("trash")).on_click(cx.listener(
                            move |this, _, window, cx| this.confirm(Confirm::DeleteWorkspace(index), window, cx),
                        ))
                    });
                let ids = div()
                    .flex()
                    .gap(px(12.))
                    .child(form_field("Live universe ID", field(&form.live), self.note(Field::Live, None)).flex_1())
                    .child(form_field("Test universe ID", field(&form.test), self.note(Field::Test, None)).flex_1());
                let mut body = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
                    .child(ids)
                    .child(form_field(
                        "Game folder",
                        folder_row(form.folder.as_ref(), FolderFor::WorkspaceForm, "The game's repo", cx),
                        self.note(
                            Field::Folder,
                            Some("Skills live in its .hangar/skills. Places inside it are found."),
                        ),
                    ));
                if !form.found.is_empty() {
                    let on = form.found.iter().filter(|(.., on)| *on).count();
                    body = body
                        .child(section("Places found", Some(format!("{on} of {}", form.found.len()))))
                        .child(found_places(form, cx));
                }
                let (title, submit) = if editing { ("Edit game", "Save") } else { ("New game", "Create game") };
                let description = if editing {
                    "Its experiences and repo."
                } else {
                    "A game holds its places, rules, skills and agents."
                };
                self.dialog(Dialog { aside, ..Dialog::new(title, submit).describe(description).body(body) }, cx)
            }
            Overlay::Place(form) => {
                let editing = form.index.is_some();
                let aside = match form.index {
                    Some(index) => Some(
                        button("dialog-remove", "Remove", Tone::Danger, Some("trash"))
                            .on_click(cx.listener(move |this, _, window, cx| this.remove_place(index, window, cx))),
                    ),
                    // Someone coming from Rojo Manager brings every project at once.
                    None => crate::imports::rojo_manager_config().map(|_| {
                        button("dialog-rojo-manager", "Import from Rojo Manager", Tone::Ghost, Some("arrow-down"))
                            .on_click(cx.listener(|this, _, window, cx| this.open_rojo_manager(window, cx)))
                    }),
                };
                let (title, submit) = if editing { ("Edit place", "Save") } else { ("Add place", "Add place") };
                let description = if editing {
                    format!("{} keeps its name; agents and lanes know it by it.", text(&form.name, cx))
                } else {
                    "A Roblox place synced from a project folder.".into()
                };
                let dialog = Dialog::new(title, submit).describe(description).body(self.place_body(form, cx));
                self.dialog(Dialog { aside, ..dialog }, cx)
            }
            Overlay::Task(form) => {
                let editing = form.edit.is_some();
                let aside =
                    form.edit.and_then(|id| self.workspace().agents.iter().position(|a| a.id == id)).map(|index| {
                        button("dialog-remove", "Remove task", Tone::Danger, Some("trash")).on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.confirm(Confirm::RemoveAgent(index), window, cx)
                            }),
                        )
                    });
                let (title, submit) = if editing { ("Edit task", "Save") } else { ("New task", "Create task") };
                let dialog = Dialog::new(title, submit)
                    .describe("It waits in the queue until an agent connects and claims it.")
                    .width(LARGE)
                    .body(self.task_body(form, cx));
                self.dialog(Dialog { aside, ..dialog }, cx)
            }
            Overlay::Rename { title, .. } => {
                let body = form_field("Title", field(title), self.note(Field::Title, None));
                self.dialog(Dialog::new("Rename agent", "Save").width(SMALL).body(body), cx)
            }
            Overlay::NewRole { name, .. } => {
                let body = form_field("Name", field(name), self.note(Field::Name, None));
                let dialog = Dialog::new("New role", "Add role")
                    .describe("Agents working in this role get its skills.")
                    .width(SMALL)
                    .body(body);
                self.dialog(dialog, cx)
            }
            // Every confirm is for something destructive.
            Overlay::Confirm(confirm) => {
                let (title, message, submit) = self.confirm_text(*confirm);
                let dialog = Dialog {
                    submit: Some((submit.into(), Tone::Danger)),
                    ..Dialog::new(title, submit).describe(message).width(SMALL)
                };
                self.dialog(dialog, cx)
            }
            Overlay::Palette(palette) => self.palette(palette, cx),
            Overlay::Diff(sheet) => {
                // The diff body keeps one height for every file: what fits under the sheet's top.
                let height = (f32::from(self.height) - 110. - 56. - 36. - 48.).clamp(200., 560.);
                self.floating(820., diff_sheet(sheet, height, cx), cx)
            }
            Overlay::Sync(sheet) => self.floating(640., sync_sheet(self, sheet, cx), cx),
            Overlay::Import(form) => {
                let dialog = Dialog::new("Import place", "Import")
                    .describe("Writes a project from a place open in Studio, then syncs it.")
                    .body(self.import_body(form, cx));
                self.dialog(dialog, cx)
            }
            Overlay::Github(form) => self.github_dialog(form, cx),
            Overlay::SkillUpdate(update) => self.update_sheet(update, cx),
            Overlay::RojoManager(form) => self.rm_dialog(form, cx),
            Overlay::Shortcuts => self.floating(SMALL, shortcuts_sheet(cx), cx),
        })
    }

    fn key_body(&self, form: &KeyForm, cx: &mut Context<Self>) -> Div {
        let mut reach = Vec::new();
        for (index, workspace) in self.account.workspaces.iter().enumerate() {
            for experience in &workspace.experiences {
                let universe = experience.universe_id;
                let on = form.reach.contains(&universe);
                let id = index * 2 + usize::from(experience.env == Env::Test);
                reach.push(
                    choice_row(eid("reach", id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(Overlay::Key(form)) = &mut this.overlay {
                                match form.reach.iter().position(|u| *u == universe) {
                                    Some(at) => _ = form.reach.remove(at),
                                    None => form.reach.push(universe),
                                }
                                cx.notify();
                            }
                        }))
                        .child(check(on))
                        .child(div().text_color(rgb(c().text)).child(workspace.name.clone()))
                        .child(meta(experience.env.label()).text_color(rgb(c().faint)))
                        .child(div().flex_1())
                        .child(mono(universe.to_string()).text_color(rgb(c().faint))),
                );
            }
        }
        let secret_note = match &form.check {
            _ if matches!(self.form_error, Some((Field::Secret, _))) => self.note(Field::Secret, None),
            Check::Failed(problem) => Note::Problem(
                format!("Could not check it: {}. Fill in the rest yourself.", problem.trim_end_matches('.')).into(),
                form.check_seq,
            ),
            Check::Checking => Note::Hint("Checking with Roblox".into()),
            Check::Checked => Note::Hint("Checked with Roblox".into()),
            Check::Idle if form.index.is_some() => Note::Hint("Left empty, the key keeps its secret.".into()),
            Check::Idle => Note::Hint("Stored in Windows Credential Manager, never shown to agents.".into()),
        };
        let total = reach.len();
        let on = form.reach.len().min(total);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(form_field(
                "Secret",
                field(&form.secret).suffix(check_icon(&form.check, form.check_seq)),
                secret_note,
            ))
            .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            .child(
                div().flex().gap(px(12.)).child(form_field("Owner", field(&form.owner), Note::Empty).flex_1()).child(
                    form_field("Expires in days", field(&form.expires), self.note(Field::Expires, None)).w(px(180.)),
                ),
            )
            .child(section("Reaches", (total > 0).then(|| format!("{on} of {total}"))))
            .child(if reach.is_empty() {
                meta("No experiences yet. Add universe IDs to a game first.").pb(px(12.))
            } else {
                div().flex().flex_col().pb(px(12.)).children(reach)
            })
    }

    fn place_body(&self, form: &PlaceForm, cx: &mut Context<Self>) -> Div {
        let current = MODES.iter().position(|m| std::mem::discriminant(m) == std::mem::discriminant(&form.mode));
        let items = (0..MODES.len()).map(|index| {
            tab_stop(segment(eid("place-mode", index), MODES[index].label(), current == Some(index))).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.slide_from("place-mode", current);
                    if let Some(Overlay::Place(form)) = &mut this.overlay {
                        form.mode = MODES[index].clone();
                        cx.notify();
                    }
                }),
            )
        });
        let modes = div().flex().child(segmented("place-mode", items, current, self.slid("place-mode")));
        let sync_hint = match (&form.mode, form.suggested) {
            (_, Some(file)) => format!("Suggested by {file}"),
            (SyncMode::Hangar, None) => "Hangar's own two-way sync. No tool to install.".into(),
            (SyncMode::None, None) => "Studio opens the place without syncing files.".into(),
            (SyncMode::Custom { .. }, None) => "A command that serves the project.".into(),
            (mode, None) => format!("Runs {}'s server for this project.", mode.label()),
        };
        let ids = div()
            .flex()
            .gap(px(12.))
            .child(form_field("Live place ID", field(&form.live), self.note(Field::Live, None)).flex_1())
            .child(form_field("Test place ID", field(&form.test), self.note(Field::Test, None)).flex_1());
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(form.index.is_none(), |d| {
                d.child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            })
            .child(ids)
            .child(form_field(
                "Project folder",
                folder_row(form.folder.as_ref(), FolderFor::Place, "None picked", cx),
                self.note(Field::Folder, None),
            ))
            .child(form_field("Sync", modes, Note::Hint(sync_hint.into())))
            .when(matches!(form.mode, SyncMode::Custom { .. }), |body| {
                body.child(form_field(
                    "Command",
                    field(&form.command),
                    self.note(Field::Command, Some("{project} and {port} are filled in")),
                ))
            })
    }

    fn task_body(&self, form: &TaskForm, cx: &mut Context<Self>) -> Div {
        let workspace = self.workspace();
        let current = form.place;
        let places = segmented(
            "task-place",
            workspace.places.iter().enumerate().map(|(index, place)| {
                tab_stop(segment(eid("task-place", index), place.name.clone(), current == index)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.slide_from("task-place", Some(current));
                        if let Some(Overlay::Task(form)) = &mut this.overlay {
                            form.place = index;
                            cx.notify();
                        }
                    },
                ))
            }),
            Some(current),
            self.slid("task-place"),
        );
        let options: Vec<Option<String>> =
            std::iter::once(None).chain(workspace.roles().into_iter().map(Some)).collect();
        let on_role = options.iter().position(|role| *role == form.role);
        let roles = segmented(
            "task-role",
            options.into_iter().enumerate().map(|(index, role)| {
                let label = role.clone().unwrap_or_else(|| "None".into());
                tab_stop(segment(eid("task-role", index), label, on_role == Some(index))).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.slide_from("task-role", on_role);
                        if let Some(Overlay::Task(form)) = &mut this.overlay {
                            form.role = role.clone();
                            cx.notify();
                        }
                    },
                ))
            }),
            on_role,
            self.slid("task-role"),
        );
        let place = if workspace.places.is_empty() {
            meta("No places yet").h(px(28.)).flex().items_center().into_any_element()
        } else {
            div().flex().child(places).into_any_element()
        };
        let skills = workspace.skills_for(form.role.as_deref()).len();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(form_field("Title", field(&form.title), self.note(Field::Title, None)))
            .child(form_field("Goal", text_area(&form.goal, px(120.)).line_height(px(20.)), Note::Empty))
            .child(div().flex().gap(px(24.)).child(form_field("Place", place, Note::Empty)).child(form_field(
                "Role",
                div().flex().child(roles),
                Note::Hint(format!("{skills} skill{} given", if skills == 1 { "" } else { "s" }).into()),
            )))
    }

    fn confirm_text(&self, confirm: Confirm) -> (&'static str, String, &'static str) {
        let workspace = self.workspace();
        let name = |name: Option<&String>| name.cloned().unwrap_or_default();
        match confirm {
            Confirm::RemoveKey(i) => (
                "Remove key",
                format!(
                    "{} leaves Hangar. Games it reached need another key for keyed actions.",
                    name(self.account.keys.get(i).map(|k| &k.name))
                ),
                "Remove",
            ),
            Confirm::DeleteWorkspace(i) => (
                "Delete game",
                format!(
                    "{} leaves Hangar with its places, rules, skills and agents. Nothing changes on Roblox.",
                    name(self.account.workspaces.get(i).map(|w| &w.name))
                ),
                "Delete",
            ),
            Confirm::RemovePlace(i) => (
                "Remove place",
                format!(
                    "{} stops syncing and leaves this game. Its files stay where they are.",
                    name(workspace.places.get(i).map(|p| &p.name))
                ),
                "Remove",
            ),
            Confirm::RemoveAgent(i) => (
                "Remove agent",
                format!("{} and its activity leave this game.", name(workspace.agents.get(i).map(|a| &a.title))),
                "Remove",
            ),
            Confirm::EndSession(i) => (
                "End session",
                format!(
                    "{} loses its tools, anything it waits on is denied, and its Studio closes.",
                    name(workspace.agents.get(i).map(|a| &a.title))
                ),
                "End session",
            ),
            Confirm::DeleteSkill(i) => (
                "Delete skill",
                format!(
                    "Agents stop getting {}, and its file leaves the game's repo.",
                    name(workspace.skills.get(i).map(|s| &s.name))
                ),
                "Delete",
            ),
            Confirm::ResetDemo => (
                "Reset demo data",
                "Every game, key and agent leaves Hangar, keys leave Credential Manager, and the demo comes back. Settings stay.".into(),
                "Reset",
            ),
        }
    }

    /// Import place: the open Studios to pick from, the place's name and the empty folder.
    fn import_body(&self, form: &ImportForm, cx: &mut Context<Self>) -> Div {
        let studios: Vec<Stateful<Div>> = self
            .open
            .iter()
            .enumerate()
            .map(|(i, studio)| {
                let (id, name) = (studio.bridge, studio_name(&studio.name));
                let what = match (studio.place_id, &studio.syncs) {
                    (_, Some(syncs)) => format!("Syncs {syncs}"),
                    (0, None) => "Place file".to_string(),
                    (place, None) => format!("Place {place}"),
                };
                choice_row(eid("import-studio", i))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let Some(Overlay::Import(form)) = &mut this.overlay else { return };
                        form.studio = Some(id);
                        if text(&form.name, cx).is_empty() {
                            let name = name.clone();
                            form.name.update(cx, |state, cx| state.set_value(name, window, cx));
                        }
                        cx.notify();
                    }))
                    .child(radio(form.studio == Some(id)))
                    .child(
                        div().flex_1().min_w_0().truncate().text_color(rgb(c().text)).child(studio_name(&studio.name)),
                    )
                    .child(meta(what).text_color(rgb(c().faint)))
            })
            .collect();
        let count = studios.len();
        let studios = if studios.is_empty() {
            meta("Open the place in Studio first. Studios with Hangar's bridge, in Edit mode, show here.")
                .line_height(px(18.))
                .into_any_element()
        } else {
            div().flex().flex_col().children(studios).into_any_element()
        };
        let problem = match &self.form_error {
            Some((Field::Studio, problem)) => Some(meta(problem.clone()).text_color(rgb(c().red)).with_animation(
                eid("studio-problem", self.form_error_seq),
                ease(140),
                |el, t| el.opacity(t),
            )),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(section("Studio", (count > 0).then(|| format!("{count} open"))))
            .child(div().flex().flex_col().gap(px(4.)).pb(px(12.)).child(studios).children(problem))
            .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            .child(form_field(
                "Project folder",
                folder_row(form.folder.as_ref(), FolderFor::Import, "An empty folder", cx),
                self.note(Field::Folder, Some("Hangar writes the project there")),
            ))
    }

    /// Asks Windows for a folder, for `target`.
    pub fn pick_folder(&mut self, target: FolderFor, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Use folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = picked.await
                && let Some(folder) = paths.pop()
            {
                this.update_in(cx, |this, window, cx| {
                    let game = this.workspace().folder.clone();
                    match (target, &mut this.overlay) {
                        // A new place fills itself in from what the folder holds.
                        (FolderFor::Place, Some(Overlay::Place(form))) => {
                            if form.index.is_none() {
                                let found = discover::project(&folder, game.as_deref());
                                if let Some(name) = found.name.filter(|_| text(&form.name, cx).is_empty()) {
                                    form.name.update(cx, |state, cx| state.set_value(name, window, cx));
                                }
                                if let Some((mode, file)) = found.mode.filter(|_| form.mode == SyncMode::Hangar) {
                                    (form.mode, form.suggested) = (mode, Some(file));
                                }
                            }
                            form.folder = Some(folder);
                        }
                        (FolderFor::WorkspaceForm, Some(Overlay::Workspace(form))) => {
                            if form.index.is_none() {
                                form.found = discover::place_folders(&folder)
                                    .into_iter()
                                    .map(|f| {
                                        let found = discover::project(&f, Some(&folder));
                                        (f, found, true)
                                    })
                                    .collect();
                            }
                            form.folder = Some(folder);
                        }
                        (FolderFor::Import, Some(Overlay::Import(form))) => form.folder = Some(folder),
                        (FolderFor::Game, _) => this.set_game_folder(folder, cx),
                        _ => {}
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn palette(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let hits = self.hits(&text(&palette.query, cx));
        // One highlight behind the rows, sliding 120 ms between them; the list's first child.
        let at = |row: usize| 4. + HIT * row as f32;
        let highlight = div().absolute().left(px(4.)).right(px(4.)).h(px(HIT)).rounded(px(6.)).bg(rgba(c().lift_hover));
        let highlight = match palette.from {
            Some((from, seq)) => {
                let (from, to) = (at(from), at(palette.selected));
                highlight
                    .with_animation(eid("palette-slide", seq), ease(120), move |el, t| {
                        el.top(px(from + (to - from) * t))
                    })
                    .into_any_element()
            }
            None => highlight.top(px(at(palette.selected))).into_any_element(),
        };
        let mut list = div()
            .id("palette-hits")
            .relative()
            .flex()
            .flex_col()
            .p(px(4.))
            .max_h(px(HIT * 9. + 8.))
            .overflow_y_scroll()
            .track_scroll(&palette.scroll)
            .when(!hits.is_empty(), |d| d.child(highlight));
        if hits.is_empty() {
            list = list.child(muted("No matches").px(px(10.)).py(px(8.)));
        }
        for (index, hit) in hits.into_iter().enumerate() {
            let target = hit.target;
            list = list.child(
                div()
                    .id(eid("hit", index))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(10.))
                    .h(px(HIT))
                    .px(px(12.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    // The pointer moves the one highlight, so hover and keys never light two rows.
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if let (true, Some(Overlay::Palette(palette))) = (*hovered, &mut this.overlay) {
                            palette.select(index);
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.close_overlay(window, cx);
                        this.go_to(target, window, cx);
                    }))
                    .child(icon(hit.icon, 16., c().muted))
                    .child(row_title(hit.label).flex_1().min_w_0().truncate())
                    .child(time(hit.kind)),
            );
        }
        let panel = div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(16.))
                    .h(px(52.))
                    .border_b_1()
                    .border_color(rgb(c().border_2))
                    .child(icon("search", 16., c().muted))
                    .child(Input::new(&palette.query).appearance(false).text_size(px(15.)))
                    .child(kbd("Esc")),
            )
            .child(list);
        self.floating(560., panel, cx)
    }
}

/// A dialog in the shared frame, built with `Dialog::new(title, submit)` and its setters.
pub struct Dialog {
    pub title: SharedString,
    /// One line under the title saying what the dialog does.
    pub description: Option<SharedString>,
    pub width: f32,
    pub body: Option<AnyElement>,
    /// Draws the body edge to edge, for a diff.
    pub flush: bool,
    /// The primary action and its tone; None for a dialog with only Cancel.
    pub submit: Option<(SharedString, Tone)>,
    /// A secondary action on the footer's left, such as Remove.
    pub aside: Option<Stateful<Div>>,
}

impl Dialog {
    pub fn new(title: impl Into<SharedString>, submit: impl Into<SharedString>) -> Dialog {
        Dialog {
            title: title.into(),
            description: None,
            width: DEFAULT,
            body: None,
            flush: false,
            submit: Some((submit.into(), Tone::Primary)),
            aside: None,
        }
    }

    pub fn describe(self, text: impl Into<SharedString>) -> Dialog {
        Dialog { description: Some(text.into()), ..self }
    }

    pub fn width(self, width: f32) -> Dialog {
        Dialog { width, ..self }
    }

    pub fn body(self, body: impl IntoElement) -> Dialog {
        Dialog { body: Some(body.into_any_element()), ..self }
    }
}

/// A heading over a group of rows in a dialog, with a faint count or note on its right.
pub fn section(label: &'static str, note: Option<String>) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(16.))
        .mt(px(4.))
        .mb(px(2.))
        .child(meta(label).font_weight(FontWeight::MEDIUM).flex_1())
        .children(note.map(time))
}

/// A row to tick or pick in a dialog's list: a `link_row` whose content lines up with the labels.
pub fn choice_row(id: impl Into<ElementId>) -> Stateful<Div> {
    link_row(id).mx(px(-12.))
}

/// A dialog button with its shortcut as keycaps after the label, tinted to sit on `primary`'s
/// light fill.
fn with_keys(button: Stateful<Div>, combo: &str, primary: bool) -> Stateful<Div> {
    let caps = combo.split_whitespace().map(|key| {
        let cap = kbd(key.to_string());
        if primary {
            cap.bg(rgb(alpha(c().frame, 0.08)))
                .border_color(rgb(alpha(c().frame, 0.14)))
                .text_color(rgb(alpha(c().frame, 0.6)))
        } else {
            cap
        }
    });
    button.pr(px(5.)).child(div().flex().gap(px(3.)).ml(px(2.)).children(caps))
}

/// The key secret field's status: a dashed ring while Roblox checks it, a green check once it
/// did, a red x when it could not; each fades in when it changes.
fn check_icon(check: &Check, seq: usize) -> AnyElement {
    let (name, color) = match check {
        Check::Idle => return div().into_any_element(),
        Check::Checking => ("status-queued", c().faint),
        Check::Checked => ("check", c().green),
        Check::Failed(_) => ("x", c().red),
    };
    icon(name, 14., color).with_animation(eid("key-check", seq), ease(160), |el, t| el.opacity(t)).into_any_element()
}

/// A picked folder, or `empty` when there is none, with a Choose button that picks one for `target`.
pub fn folder_row(folder: Option<&PathBuf>, target: FolderFor, empty: &'static str, cx: &mut Context<Hangar>) -> Div {
    let id = match target {
        FolderFor::Place => "pick-place-folder",
        FolderFor::WorkspaceForm => "pick-workspace-folder",
        FolderFor::Import => "pick-import-folder",
        FolderFor::Game => "pick-game-folder",
    };
    let well = div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .h(px(32.))
        .px(px(10.))
        .rounded(px(6.))
        .border_1()
        .border_color(rgb(c().border_2))
        .bg(rgba(c().well))
        .child(match folder {
            Some(folder) => mono(folder.display().to_string()).text_color(rgb(c().text)).min_w_0().truncate(),
            None => div().text_color(rgb(c().faint)).child(empty),
        });
    div().flex().items_center().gap(px(8.)).min_w_0().child(well).child(
        tab_stop(button(id, "Choose", Tone::Secondary, Some("folder")))
            .h(px(32.))
            .on_click(cx.listener(move |this, _, window, cx| this.pick_folder(target, window, cx))),
    )
}

/// A Studio's place name without a place file's extension.
fn studio_name(name: &str) -> String {
    name.trim_end_matches(".rbxlx").trim_end_matches(".rbxl").to_string()
}

/// New game's place folders found in the picked folder, each ticked to add: its name, where it is
/// and the sync it suggests.
fn found_places(form: &WorkspaceForm, cx: &mut Context<Hangar>) -> Div {
    let game = form.folder.as_deref();
    div().flex().flex_col().children(form.found.iter().enumerate().map(|(i, (folder, found, on))| {
        let name = found
            .name
            .clone()
            .or_else(|| folder.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let mode = found.mode.as_ref().map(|(mode, _)| mode.label()).unwrap_or(SyncMode::Hangar.label());
        choice_row(eid("found-place", i))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(Overlay::Workspace(form)) = &mut this.overlay
                    && let Some(found) = form.found.get_mut(i)
                {
                    found.2 = !found.2;
                    cx.notify();
                }
            }))
            .child(check(*on))
            .child(div().text_color(rgb(c().text)).child(name))
            .child(mono(short_path(game, folder)).flex_1().min_w_0().truncate().text_color(rgb(c().faint)))
            .child(tag(mode))
    }))
}

/// The `?` cheat sheet: every shortcut, its keys as keycaps.
fn shortcuts_sheet(cx: &mut Context<Hangar>) -> Div {
    let rows = crate::view::shortcuts().into_iter().map(|(combo, label)| {
        div()
            .flex()
            .items_center()
            .h(px(32.))
            .px(px(20.))
            .child(div().flex_1().text_color(rgb(c().text)).child(label))
            .child(keycaps(combo))
    });
    div()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .pl(px(20.))
                .pr(px(12.))
                .pt(px(16.))
                .pb(px(14.))
                .border_b_1()
                .border_color(rgb(c().divider))
                .child(
                    div()
                        .flex_1()
                        .text_size(px(15.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(c().title))
                        .child("Shortcuts"),
                )
                .child(
                    close_button("shortcuts-close")
                        .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
                ),
        )
        .child(div().py(px(8.)).children(rows))
}
