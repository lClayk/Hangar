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

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui_kit::component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::instructions::Instructions;
use hangar_core::{
    AgentId, Command, Env, Key, PlaceIds, Secret, Skill, SkillScope, SyncMode, WorkspaceId, after_removal, discover,
    skills,
};

use crate::agent::{DiffSheet, FileDiff, diff_sheet};
use crate::hub::KeyCheck;
use crate::imports::{GithubForm, RmForm, SkillUpdate};
use crate::ipc::ToHost;
use crate::places::{SyncSheet, short_path, sync_sheet};
use crate::rojo_view::PullSheet;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, Picked, Section, SkillSave, eid, skills_page};

pub enum Overlay {
    Key(KeyForm),
    Workspace(WorkspaceForm),
    Place(PlaceForm),
    Rename {
        agent: AgentId,
        title: Entity<InputState>,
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
    /// Pull a Rojo place's files from its Studio.
    Pull(PullSheet),
    /// The place's backups of what Rojo removed.
    Backups(String),
    Shortcuts,
    /// The hidden lane Studios of every game (`hidden`).
    Hidden,
    /// New workspace or Edit workspace (`groups`).
    Group(crate::groups::GroupForm),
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
    /// The key's Roblox user, and its group for a group's key, from the last check or the saved key.
    user: Option<u64>,
    group: Option<u64>,
    /// Roblox says it reaches every experience, so games added later too; unchecking one ends it.
    all: bool,
    /// Days until the key expires, empty for never.
    expires: Entity<InputState>,
    /// What `expires` was last set to, so an untouched field keeps the exact expiry, `expires_at`.
    expires_was: String,
    expires_at: Option<SystemTime>,
    reach: Vec<u64>,
    /// The experiences the last check found it reaches, the only ones the form lists; None lists
    /// every game's.
    reachable: Option<Vec<u64>>,
    scopes: Vec<hangar_core::Scope>,
    /// The names of experiences it reaches, from the last check or the saved key.
    experience_names: BTreeMap<u64, String>,
    check: Check,
    /// Counts changes to `check`, so the secret field's status icon fades in once per change.
    check_seq: usize,
    /// The check whose answer the form waits for; 0 for none.
    check_id: u64,
    /// The pending check; a new secret replaces it, which cancels it.
    check_task: Option<Task<()>>,
    /// The user submitted while the check ran: the form saves once its answer fills in the key's
    /// reach and scopes.
    submitted: bool,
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
/// New game. A game's own page edits it in place (`GameFields`).
pub struct WorkspaceForm {
    name: Entity<InputState>,
    live: Entity<InputState>,
    test: Entity<InputState>,
    folder: Option<PathBuf>,
    /// The places found in a new game's folder.
    found: Vec<FoundPlace>,
}

/// A place found in a game folder: its folder, the project file when the folder holds several (a
/// place each), what it suggests, and whether the user keeps it ticked to add.
pub struct FoundPlace {
    folder: PathBuf,
    project: Option<String>,
    found: discover::Found,
    on: bool,
}

impl FoundPlace {
    /// Its name: its project's, else its folder's.
    fn name(&self) -> String {
        let folder = || self.folder.file_name().map(|n| n.to_string_lossy().into_owned());
        self.found.name.clone().or_else(folder).unwrap_or_default()
    }
}

/// The places in game folder `game`: one per project folder, or one per project file in a folder
/// that holds several. Each takes the user's default sync tool; `Found::mode` is only a hint.
pub fn find_places(game: &Path) -> Vec<FoundPlace> {
    let mut places = Vec::new();
    for folder in discover::place_folders(game) {
        let found = discover::project(&folder, Some(game));
        let files = discover::project_files(&folder);
        if files.len() < 2 {
            places.push(FoundPlace { folder, project: None, found, on: true });
            continue;
        }
        for file in files {
            let stem = file.split('.').next().map(str::to_string);
            let name = discover::project_name(&folder, &file).or(stem);
            let found = discover::Found { name, mode: found.mode.clone() };
            places.push(FoundPlace { folder: folder.clone(), project: Some(file), found, on: true });
        }
    }
    places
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
    /// The place's ID in the live and the test experience. Without one, Studio opens a place built
    /// from its files.
    live: Entity<InputState>,
    test: Entity<InputState>,
    folder: Option<PathBuf>,
    /// The project file it syncs from, picked when `folder` holds several (`projects`); None lets
    /// discovery pick.
    project: Option<String>,
    projects: Vec<String>,
    /// The picked sync mode; a Custom one takes its command from `command` on submit.
    mode: SyncMode,
    command: Entity<InputState>,
    /// The tool the picked folder's toolchain file lists, and that file's name, when it has one.
    suggested: Option<(SyncMode, &'static str)>,
}

/// The sync modes a place can pick, in the order the form shows them.
const MODES: [SyncMode; 5] =
    [SyncMode::Hangar, SyncMode::Rojo, SyncMode::Argon, SyncMode::Custom { command: String::new() }, SyncMode::None];

/// A destructive action waiting for the user to confirm it.
#[derive(Clone, Copy)]
pub enum Confirm {
    RemoveKey(usize),
    DeleteWorkspace(usize),
    RemovePlace(usize),
    RemoveAgent(AgentId),
    EndSession(AgentId),
    DeleteSkill(usize),
    ReplaceRojoManager,
    RemovePicture(usize),
    /// Close a hidden lane Studio, or with None every hidden one.
    CloseStudio(Option<crate::hidden::LaneRef>),
    /// End a lane Studio Hangar could not save, losing what lives only there (`LaneStudio::stuck`).
    EndStudio(crate::hidden::LaneRef),
    /// Show a lane Studio, or with None every hidden one, though that ends a playtest there.
    ShowStudio(Option<crate::hidden::LaneRef>),
    /// Restart into the update while agents use Hangar (`Updates::working`).
    Update,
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
    /// Agent `.1` of game `.0`.
    Agent(usize, usize),
    /// A workspace in the switcher, by its index in `Account::groups`; None for All games.
    Group(Option<usize>),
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
/// The Game page's name, universe IDs and workspace (shown in Workspaces mode), edited in place:
/// each saves on Enter or when it loses focus. Made for the current game while its page shows
/// (`sync_game_fields`).
pub struct GameFields {
    workspace: WorkspaceId,
    pub name: Entity<InputState>,
    pub live: Entity<InputState>,
    pub test: Entity<InputState>,
    pub group: Entity<InputState>,
    /// What is wrong with a universe ID the user typed, beside its field until the next save.
    pub problem: Option<(Env, SharedString)>,
    /// Roblox's answers on the typed universe IDs (`IdCheck`).
    ids: IdLookup,
    _events: Vec<Subscription>,
}

pub struct SkillEditor {
    pub index: usize,
    pub name: Entity<InputState>,
    pub summary: Entity<InputState>,
    pub body: Entity<TextareaState>,
    _changes: Vec<Subscription>,
}

const PALETTE_HITS: usize = 12;
/// Palette rows are this tall; the list shows nine before it scrolls.
const HIT: f32 = 36.;
/// Shorter than any Open Cloud key, so typing the first characters never asks Roblox.
const MIN_SECRET: usize = 20;
/// How long after the last edit a skill is written, or a typed secret checked.
pub const SETTLE: Duration = Duration::from_millis(500);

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
/// The ID a field holds: None when it is empty, `problem` unless it is a whole number from 1.
fn number(state: &Entity<InputState>, problem: Problem, cx: &App) -> Result<Option<u64>, Problem> {
    match text(state, cx) {
        value if value.is_empty() => Ok(None),
        value => value.parse().ok().filter(|id| *id > 0).map(Some).ok_or(problem),
    }
}

/// An ID a form holds that Roblox's public lookups check without a key: a universe ID must be an
/// experience's, not a place's, and a place ID a place of the experience its env names. The form
/// saves once Roblox has answered (`IdLookup`); a lookup that fails says nothing, so being offline
/// never stops a save.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum IdCheck {
    Universe {
        field: Field,
        id: u64,
    },
    /// Place `id` must be in `universe`, the game's `env` experience; `other` is the game's other
    /// experience. `place` names it when it is a place of the game checked from a universe field.
    Place {
        field: Field,
        place: Option<String>,
        id: u64,
        env: Env,
        universe: u64,
        other: Option<u64>,
    },
}

/// The experience an ID is a place of, as Roblox's lookup said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PlaceOf {
    Universe(u64),
    /// Roblox knows no place by the ID.
    Nothing,
    /// The lookup failed.
    Unknown,
}

impl IdCheck {
    fn field(&self) -> Field {
        match self {
            IdCheck::Universe { field, .. } | IdCheck::Place { field, .. } => *field,
        }
    }

    /// What is wrong with the ID, from what Roblox said: `experience`, whether games.roblox.com
    /// knows it as an experience (None: not asked, or it failed), and `place_of`.
    fn problem(&self, experience: Option<bool>, place_of: PlaceOf) -> Option<String> {
        match (self, place_of) {
            (IdCheck::Universe { id, .. }, PlaceOf::Universe(universe)) => {
                let place = experience != Some(true) && universe != *id;
                place.then(|| format!("{id} is a place ID. Its universe ID is {universe}."))
            }
            (IdCheck::Place { id, place: None, .. }, PlaceOf::Nothing) => Some(format!("Roblox has no place {id}.")),
            (IdCheck::Place { id, place, env, universe, other, .. }, PlaceOf::Universe(found)) => {
                if found == *universe {
                    return None;
                }
                let whose = match place {
                    Some(place) => format!("{place}'s {} place {id}", env.label().to_lowercase()),
                    None => format!("Place {id}"),
                };
                let other_env = if *env == Env::Live { Env::Test } else { Env::Live };
                Some(match other {
                    Some(other) if *other == found => {
                        format!("{whose} is in this game's {} experience.", other_env.label().to_lowercase())
                    }
                    _ => format!("{whose} is in universe {found}, not {universe}."),
                })
            }
            _ => None,
        }
    }
}

/// Asks Roblox's public APIs about `checks`, in order, blocking: the first problem, by field.
fn look_up(checks: &[IdCheck]) -> Option<(Field, String)> {
    let cloud = hangar_cloud::Client::new();
    checks.iter().find_map(|check| {
        let (id, experience) = match check {
            IdCheck::Universe { id, .. } => (*id, cloud.experiences(&[*id]).ok().map(|found| found.contains_key(id))),
            IdCheck::Place { id, .. } => (*id, None),
        };
        if experience == Some(true) {
            return None;
        }
        let place_of = match cloud.place_universe(id) {
            Ok(universe) => PlaceOf::Universe(universe),
            Err(hangar_cloud::Error::NotFound(_)) => PlaceOf::Nothing,
            Err(_) => PlaceOf::Unknown,
        };
        check.problem(experience, place_of).map(|problem| (check.field(), problem))
    })
}

/// Roblox's answers on a form's IDs (`IdCheck`): the checks that passed, and the lookup on its way.
#[derive(Default)]
pub struct IdLookup {
    passed: Vec<IdCheck>,
    running: Option<(Vec<IdCheck>, Task<()>)>,
}

/// A Game page field saves on Enter, which hands focus back to the window, or when it loses focus.
fn on_game_field(
    this: &mut Hangar,
    _: &Entity<InputState>,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut Context<Hangar>,
) {
    match event {
        InputEvent::PressEnter { .. } => window.focus(&this.focus, cx),
        InputEvent::Blur => this.save_game_fields(window, cx),
        _ => {}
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
        self.id_lookup = IdLookup::default();
        self.menu = None;
        window.focus(&focus.unwrap_or_else(|| self.focus.clone()), cx);
        cx.notify();
    }

    pub fn close_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = None;
        self.form_error = None;
        self.id_lookup = IdLookup::default();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn open_key(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let key = index.and_then(|i| self.account.keys.get(i));
        let expires_was =
            key.and_then(|k| k.days_left(SystemTime::now())).map(|days| days.to_string()).unwrap_or_default();
        let id = key.map_or_else(hangar_core::random_id, |k| k.id.clone());
        let (name, owner, user, reach, scopes, expires_at) = key
            .map_or((String::new(), String::new(), None, Vec::new(), Vec::new(), None), |k| {
                (k.name.clone(), k.owner.clone(), k.user, k.universes.clone(), k.scopes.clone(), k.expires)
            });
        let (group, all) = key.map_or((None, false), |k| (k.group, k.all_universes));
        let experience_names = key.map(|k| k.experience_names.clone()).unwrap_or_default();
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
            owner: input("Filled in from the key", owner, window, cx),
            user,
            group,
            all,
            expires: input("Filled in from the key", expires_was.clone(), window, cx),
            expires_was,
            expires_at,
            reach,
            reachable: None,
            scopes,
            experience_names,
            check: Check::Idle,
            check_seq: 0,
            check_id: 0,
            check_task: None,
            submitted: false,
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

    /// Takes what Roblox now says about a stored key: its reach, scopes, expiry, owner and
    /// experience names, keeping the name the user gave it. A failure goes to the banner.
    pub fn key_rechecked(&mut self, id: String, info: Result<KeyCheck, String>, cx: &mut Context<Self>) {
        self.rechecking.remove(&id);
        let Some(key) = self.account.keys.iter().find(|k| k.id == id).cloned() else { return };
        match info {
            Ok(info) => {
                let expired = info.expired;
                let key = info.update(key, &self.account);
                let name = key.name.clone();
                self.run(Command::SaveKey { key, secret: None });
                if expired {
                    self.show_notice(format!("Roblox says {name} has expired or is turned off. Rotate it under Keys."));
                } else {
                    self.toast(format!("{name} checked with Roblox"), cx);
                }
            }
            Err(error) => self.show_notice(format!("Could not check {} with Roblox: {error}", key.name)),
        }
        cx.notify();
    }

    /// Opens New game.
    pub fn open_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = WorkspaceForm {
            name: input("MyGame", "", window, cx),
            live: input("Optional", "", window, cx),
            test: input("Optional", "", window, cx),
            folder: None,
            found: Vec::new(),
        };
        let focus = form.name.focus_handle(cx);
        self.show(Overlay::Workspace(form), Some(focus), window, cx);
    }

    /// Makes the Game page's fields for the current game while its page shows, and drops them
    /// otherwise. Universe IDs take digits only; Roblox checks them before they save.
    pub fn sync_game_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Game {
            self.game_fields = None;
            return;
        }
        let workspace = self.workspace();
        if self.game_fields.as_ref().is_some_and(|fields| fields.workspace == workspace.id) {
            return;
        }
        let universe = |env| workspace.experience(env).map(|e| e.universe_id.to_string()).unwrap_or_default();
        let (id, name, live, test) = (workspace.id, workspace.name.clone(), universe(Env::Live), universe(Env::Test));
        let name = input("Name", name, window, cx);
        let digits = |value: &str, _: &mut App| value.len() <= 19 && value.bytes().all(|b| b.is_ascii_digit());
        let mut universe = |value: String| {
            cx.new(|cx| InputState::new(window, cx).placeholder("Not set").default_value(value).validate(digits))
        };
        let (live, test) = (universe(live), universe(test));
        let group = input("None", workspace.group.clone().unwrap_or_default(), window, cx);
        let events = [&name, &live, &test, &group].map(|state| cx.subscribe_in(state, window, on_game_field)).into();
        let (problem, ids) = (None, IdLookup::default());
        self.game_fields = Some(GameFields { workspace: id, name, live, test, group, problem, ids, _events: events });
    }

    /// Shows the current game's workspace, as saved, in the Game page's Workspace field.
    pub fn refresh_group_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.workspace().group.clone().unwrap_or_default();
        if let Some(fields) = &self.game_fields {
            fields.group.update(cx, |state, cx| state.set_value(saved, window, cx));
        }
    }

    /// Saves the Game page's fields when they differ from the game. An emptied name goes back to
    /// the saved one; an emptied universe ID unlinks that experience; an emptied workspace leaves
    /// it. A new universe ID saves once Roblox has checked it, and one of the game's places with an
    /// ID in that experience (`IdCheck`).
    fn save_game_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &self.game_fields else { return };
        let group = Some(text(&fields.group, cx)).filter(|g| !g.is_empty());
        if group != self.workspace().group {
            self.set_group(self.current, group);
            self.refresh_group_field(window, cx);
            cx.notify();
        }
        let Some(fields) = &self.game_fields else { return };
        let workspace = self.workspace();
        let name = text(&fields.name, cx);
        if name.is_empty() {
            let saved = workspace.name.clone();
            fields.name.update(cx, |state, cx| state.set_value(saved, window, cx));
            return;
        }
        let id = |state: &Entity<InputState>| text(state, cx).parse::<u64>().ok();
        let (live, test) = (id(&fields.live), id(&fields.test));
        let saved = |env| workspace.experience(env).map(|e| e.universe_id);
        let mut problem: Option<(Env, SharedString)> = None;
        let mut checks = Vec::new();
        for (field, env, typed) in [(Field::Live, Env::Live, live), (Field::Test, Env::Test, test)] {
            let Some(id) = typed else { continue };
            if typed == saved(env) || problem.is_some() {
                continue;
            }
            if id == 0 {
                problem = Some((env, "Universe IDs are numbers from 1.".into()));
                continue;
            }
            checks.push(IdCheck::Universe { field, id });
            let other = if env == Env::Live { test } else { live };
            let place = workspace.places.iter().find_map(|p| Some((p.name.clone(), p.ids.get(env)?)));
            if let Some((place, place_id)) = place {
                checks.push(IdCheck::Place { field, place: Some(place), id: place_id, env, universe: id, other });
            }
        }
        let unchanged = name == workspace.name && live == saved(Env::Live) && test == saved(Env::Test);
        let looked_up = checks.is_empty() || checks == fields.ids.passed;
        let (workspace, folder) = (Some(workspace.id), workspace.folder.clone());
        if !looked_up && problem.is_none() {
            return self.look_up_game_ids(checks, window, cx);
        }
        if let Some(fields) = &mut self.game_fields {
            fields.problem = problem.clone();
        }
        if unchanged || problem.is_some() {
            return cx.notify();
        }
        self.run(Command::SaveWorkspace { workspace, name, live, test, folder });
        cx.notify();
    }

    /// Asks Roblox about universe IDs typed on the Game page, off the window's thread: they save
    /// once they pass, or their field says what is wrong.
    fn look_up_game_ids(&mut self, checks: Vec<IdCheck>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &mut self.game_fields else { return };
        if fields.ids.running.as_ref().is_some_and(|(running, _)| *running == checks) {
            return;
        }
        let asked = checks.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let problem = cx.background_spawn(async move { look_up(&asked) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some(fields) = &mut this.game_fields else { return };
                let Some((checks, _)) = fields.ids.running.take() else { return };
                match problem {
                    Some((field, problem)) => {
                        let env = if field == Field::Test { Env::Test } else { Env::Live };
                        fields.problem = Some((env, problem.into()));
                        cx.notify();
                    }
                    None => {
                        fields.ids.passed = checks;
                        this.save_game_fields(window, cx);
                    }
                }
            })
            .ok();
        });
        fields.ids.running = Some((checks, task));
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
        let mode = place.map_or_else(|| self.settings.new_places.mode(), |p| p.mode.clone());
        let folder = place.map(|p| p.folder.clone());
        let projects = folder.as_deref().map(discover::project_files).unwrap_or_default();
        let project = place.and_then(|p| p.project.clone());
        let command = match &mode {
            SyncMode::Custom { command } => command.clone(),
            _ => String::new(),
        };
        let form = PlaceForm {
            index,
            name: input("Lobby", name, window, cx),
            live: input("Optional", id(Env::Live), window, cx),
            test: input("Optional", id(Env::Test), window, cx),
            folder,
            project,
            projects,
            mode,
            command: input("tool serve {project} --port {port}", command, window, cx),
            suggested: None,
        };
        let focus = if index.is_some() { &form.live } else { &form.name }.focus_handle(cx);
        self.show(Overlay::Place(form), Some(focus), window, cx);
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

    pub fn open_rename(&mut self, agent: AgentId, window: &mut Window, cx: &mut Context<Self>) {
        let found = self.agent_index(agent).map(|i| self.workspace().agents[i].title.clone());
        let current = found.unwrap_or_default();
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
            Some(Overlay::Import(form)) => vec![form.name.focus_handle(cx)],
            Some(Overlay::Rename { title, .. }) => vec![title.focus_handle(cx)],
            Some(Overlay::Github(form)) => vec![form.url.focus_handle(cx)],
            Some(Overlay::Palette(palette)) => vec![palette.query.focus_handle(cx)],
            Some(Overlay::Group(form)) => vec![form.name().focus_handle(cx)],
            Some(
                Overlay::Confirm(_)
                | Overlay::Diff(_)
                | Overlay::Sync(_)
                | Overlay::SkillUpdate(_)
                | Overlay::RojoManager(_)
                | Overlay::Pull(_)
                | Overlay::Backups(_)
                | Overlay::Shortcuts
                | Overlay::Hidden,
            )
            | None => Vec::new(),
        };
        focused != self.focus && !fields.contains(&focused)
    }

    /// Submits the open overlay: it closes once its change is made, or stays open with the problem.
    /// The palette closes and goes to its selected hit, which may open another overlay.
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Adding from GitHub asks the host first, so its dialog stays open.
        if matches!(self.overlay, Some(Overlay::Github(_))) {
            return self.github_submit(cx);
        }
        // Nothing to pull keeps the dialog open.
        if matches!(self.overlay, Some(Overlay::Pull(_))) {
            return self.submit_pull(window, cx);
        }
        // A key saved before Roblox answers would reach nothing: it saves with the answer.
        if let Some(Overlay::Key(form)) = &mut self.overlay
            && form.check == Check::Checking
        {
            form.submitted = true;
            self.form_error = Some((Field::Secret, "Checking with Roblox. It saves once that is done.".into()));
            self.form_error_seq += 1;
            return cx.notify();
        }
        // IDs Roblox can check without a key save once it has answered.
        if let Some(checks) = self.id_checks(cx)
            && checks != self.id_lookup.passed
        {
            return self.look_up_ids(checks, window, cx);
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

    /// What Roblox should check in the open New game or place form before it saves: universe IDs,
    /// and place IDs where the game has that env's experience. None when there is nothing.
    fn id_checks(&self, cx: &App) -> Option<Vec<IdCheck>> {
        let id = |state: &Entity<InputState>| text(state, cx).parse::<u64>().ok().filter(|id| *id > 0);
        let fields = [(Field::Live, Env::Live), (Field::Test, Env::Test)];
        let checks: Vec<IdCheck> = match &self.overlay {
            Some(Overlay::Workspace(form)) => {
                let ids = [id(&form.live), id(&form.test)];
                fields
                    .iter()
                    .zip(ids)
                    .filter_map(|(&(field, _), id)| Some(IdCheck::Universe { field, id: id? }))
                    .collect()
            }
            Some(Overlay::Place(form)) => {
                let game = self.workspace();
                let universe = |env| game.experience(env).map(|e| e.universe_id);
                let ids = [id(&form.live), id(&form.test)];
                fields
                    .iter()
                    .zip(ids)
                    .filter_map(|(&(field, env), id)| {
                        let other = universe(if env == Env::Live { Env::Test } else { Env::Live });
                        Some(IdCheck::Place { field, place: None, id: id?, env, universe: universe(env)?, other })
                    })
                    .collect()
            }
            _ => return None,
        };
        (!checks.is_empty()).then_some(checks)
    }

    /// Asks Roblox about the open form's IDs, off the window's thread; the form submits again once
    /// they pass, or shows what is wrong under the field.
    fn look_up_ids(&mut self, checks: Vec<IdCheck>, window: &mut Window, cx: &mut Context<Self>) {
        self.form_error = Some((checks[0].field(), "Checking with Roblox. It saves once that is done.".into()));
        self.form_error_seq += 1;
        cx.notify();
        if self.id_lookup.running.as_ref().is_some_and(|(running, _)| *running == checks) {
            return;
        }
        let asked = checks.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let problem = cx.background_spawn(async move { look_up(&asked) }).await;
            this.update_in(cx, |this, window, cx| {
                let Some((checks, _)) = this.id_lookup.running.take() else { return };
                match problem {
                    Some((field, problem)) => {
                        this.form_error = Some((field, problem.into()));
                        this.form_error_seq += 1;
                        cx.notify();
                    }
                    None => {
                        this.id_lookup.passed = checks;
                        this.submit(window, cx);
                    }
                }
            })
            .ok();
        });
        self.id_lookup.running = Some((checks, task));
    }

    fn apply(&mut self, overlay: &Overlay, cx: &mut Context<Self>) -> Result<(), Problem> {
        match overlay {
            Overlay::Key(form) => self.apply_key(form, cx),
            Overlay::Workspace(form) => {
                let name = text(&form.name, cx);
                if name.is_empty() {
                    return Err((Field::Name, "Give the game a name."));
                }
                let live = number(&form.live, (Field::Live, "Universe IDs are numbers from 1."), cx)?;
                let test = number(&form.test, (Field::Test, "Universe IDs are numbers from 1."), cx)?;
                let folder = form.folder.clone();
                self.run(Command::SaveWorkspace { workspace: None, name, live, test, folder });
                let new = self.account.workspaces.len() - 1;
                // In Workspaces mode the game joins the picked workspace and opens on its Game
                // page, where its setup checklist is.
                if self.grouped() {
                    if let Picked::Group(group) = self.picked.clone() {
                        self.set_group(new, Some(group));
                    }
                    self.open_in(new, Page::Game, cx);
                } else {
                    self.switch_workspace(new, cx);
                }
                // The places the user kept ticked, named by their project files.
                self.add_found_places(form.found.iter().filter(|place| place.on));
                self.toast("Game created", cx);
                Ok(())
            }
            Overlay::Place(form) => {
                let name = text(&form.name, cx);
                if name.is_empty() {
                    return Err((Field::Name, "Give the place a name."));
                }
                let live = number(&form.live, (Field::Live, "Place IDs are numbers from 1."), cx)?;
                let test = number(&form.test, (Field::Test, "Place IDs are numbers from 1."), cx)?;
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
                let (workspace, project) = (self.workspace_id(), form.project.clone());
                match form.index {
                    Some(place) => self.run(Command::EditPlace { workspace, place, ids, folder, project, mode }),
                    None => self.run(self.settings.new_places.add(workspace, name, ids, folder, project, Some(mode))),
                }
                Ok(())
            }
            Overlay::Rename { agent, title } => {
                let title = text(title, cx);
                if title.is_empty() {
                    return Err((Field::Title, "Give the agent a title."));
                }
                self.run(Command::RenameAgent { workspace: self.workspace_id(), agent: *agent, title });
                Ok(())
            }
            Overlay::Confirm(confirm) => {
                self.confirmed(*confirm, cx);
                Ok(())
            }
            Overlay::Group(form) => self.apply_group(form, cx),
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
                let Some(folder) = form.folder.clone() else {
                    return Err((Field::Folder, "Pick an empty folder for the project."));
                };
                self.run(Command::ImportPlace { workspace: self.workspace_id(), studio, name, folder });
                self.toast("Importing the place", cx);
                Ok(())
            }
            // `submit` handles the palette, GitHub and Pull before they get here; the rest only close.
            Overlay::Palette(_)
            | Overlay::Github(_)
            | Overlay::Pull(_)
            | Overlay::Diff(_)
            | Overlay::Sync(_)
            | Overlay::Backups(_)
            | Overlay::Shortcuts
            | Overlay::Hidden => Ok(()),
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
        let submitted = std::mem::take(&mut form.submitted);
        let info = match info {
            Ok(info) => info,
            Err(error) => {
                form.set_check(Check::Failed(error));
                self.form_error = None;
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
        if let Some(owner) = info.owner {
            set(&form.owner, owner, window, cx);
        }
        form.user = info.user;
        form.group = info.group;
        form.all = info.reach.is_none();
        form.experience_names = info.experience_names;
        form.expires_was = info.expires.map(|at| days_until(at, SystemTime::now())).unwrap_or_default();
        form.expires_at = info.expires;
        set(&form.expires, form.expires_was.clone(), window, cx);
        form.reachable = info.reach.clone();
        form.reach = info.reach.unwrap_or(all);
        form.scopes = info.scopes;
        form.set_check(if info.expired {
            Check::Failed("Roblox says this key has expired or is turned off".into())
        } else {
            Check::Checked
        });
        self.form_error = None;
        if submitted && form.check == Check::Checked {
            self.submit(window, cx);
        }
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
            group: form.group,
            universes: form.reach.clone(),
            all_universes: form.all,
            scopes: form.scopes.clone(),
            expires,
            last_used: None,
            experience_names: form.experience_names.clone(),
        };
        // The host stores the secret first and says so if it cannot; the key listed is the answer.
        self.run(Command::SaveKey { key, secret: (!secret.is_empty()).then_some(Secret(secret)) });
        Ok(())
    }

    fn confirmed(&mut self, confirm: Confirm, cx: &mut Context<Self>) {
        match confirm {
            Confirm::RemoveKey(index) if index < self.account.keys.len() => {
                let key = self.account.keys[index].id.clone();
                self.run(Command::RemoveKey { key });
            }
            // The last game may go too: the window then shows its no-game pages.
            Confirm::DeleteWorkspace(index) if index < self.account.workspaces.len() => {
                let next = after_removal(index, self.current)
                    .unwrap_or(index.min(self.account.workspaces.len().saturating_sub(2)));
                self.run(Command::RemoveWorkspace { workspace: self.account.workspaces[index].id });
                self.skill_write = None;
                self.switch_workspace(next, cx);
            }
            Confirm::RemovePlace(index) if index < self.workspace().places.len() => {
                self.run(Command::RemovePlace { workspace: self.workspace_id(), place: index });
                self.toast("Place removed", cx);
            }
            Confirm::RemoveAgent(agent) => {
                let found = self.agent_index(agent).is_some_and(|i| self.workspace().agents[i].removable());
                if found {
                    self.run(Command::RemoveAgent { workspace: self.workspace_id(), agent });
                    self.agent_removed(agent);
                }
            }
            Confirm::EndSession(index) => self.end_session(index, cx),
            Confirm::DeleteSkill(index) if index < self.workspace().skills.len() => {
                self.skill_write = None;
                let skill = self.workspace_mut().skills.remove(index);
                if let Err(error) = skills::delete(self.workspace().folder.as_deref(), &skill) {
                    self.show_notice(format!("Could not delete {}'s folder: {error}", skill.name));
                }
                self.go(skills_page(skill.scope), cx);
            }
            Confirm::ReplaceRojoManager => self.install_rojo_plugin(true, cx),
            Confirm::RemovePicture(index) => self.remove_picture(index, cx),
            Confirm::CloseStudio(Some(lane)) => self.set_lane_studio(lane, hangar_core::Studio::Closed, false, cx),
            Confirm::CloseStudio(None) => self.set_all_hidden(hangar_core::Studio::Closed, false, cx),
            Confirm::EndStudio(lane) => self.set_lane_studio(lane, hangar_core::Studio::Closed, true, cx),
            Confirm::ShowStudio(Some(lane)) => self.set_lane_studio(lane, hangar_core::Studio::Shown, true, cx),
            Confirm::ShowStudio(None) => self.set_all_hidden(hangar_core::Studio::Shown, true, cx),
            Confirm::Update => self.install_update(true, cx),
            _ => {}
        }
    }

    fn go_to(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Target::Page(page) => self.go(page, cx),
            // In Workspaces mode a game opens on its Game page.
            Target::Workspace(index) if self.grouped() => self.open_in(index, Page::Game, cx),
            Target::Workspace(index) => self.switch_workspace(index, cx),
            Target::Agent(w, agent) => {
                if let Some(id) = self.account.workspaces.get(w).and_then(|g| g.agents.get(agent)).map(|a| a.id) {
                    self.open_in(w, Page::Agent(id), cx);
                }
            }
            Target::Group(index) => {
                let group = index.and_then(|i| self.account.groups().get(i).cloned());
                self.pick_workspace(group.map_or(Picked::All, Picked::Group), cx);
            }
            Target::AddKey => self.open_key(None, window, cx),
            Target::AddPlace => self.open_place(None, window, cx),
            Target::NewGame => self.open_workspace(window, cx),
        }
    }

    /// What the palette finds for `query`: pages and actions, then the agents in scope (this
    /// game's, or the picked workspace's), this game's skills and places, then keys, games,
    /// workspaces (Workspaces mode) and settings sections.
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
            ("Default rules", "shield", Page::DefaultRules),
            ("Skills", "book", Page::Skills),
            ("Global skills", "book", Page::GlobalSkills),
        ];
        let mut actions = vec![("Add key", "key", Target::AddKey), ("New game", "plus", Target::NewGame)];
        if !self.account.workspaces.is_empty() {
            actions.push(("Add place", "cube", Target::AddPlace));
        }
        let mut all: Vec<Hit> =
            pages.into_iter().map(|(label, icon, page)| hit(label.into(), "Page", icon, Target::Page(page))).collect();
        all.extend(actions.into_iter().map(|(label, icon, target)| hit(label.into(), "Action", icon, target)));
        let games = &self.account.workspaces;
        all.extend(self.scope().into_iter().flat_map(|w| {
            games[w]
                .agents
                .iter()
                .enumerate()
                .map(move |(i, a)| hit(a.title.clone(), "Agent", "bot", Target::Agent(w, i)))
        }));
        all.extend(workspace.skills.iter().enumerate().map(|(i, s)| {
            let kind = if s.scope == SkillScope::Global { "Global skill" } else { "Skill" };
            hit(skill_name(s), kind, "book", Target::Page(Page::Skill(i)))
        }));
        if workspace.folder.is_some() {
            all.extend(
                Instructions::ALL
                    .map(|f| hit(f.file().into(), "Instructions", "file", Target::Page(Page::Instructions(f)))),
            );
        }
        all.extend(workspace.places.iter().map(|p| hit(p.name.clone(), "Place", "cube", Target::Page(Page::Places))));
        all.extend(self.account.keys.iter().map(|k| hit(k.name.clone(), "Key", "key", Target::Page(Page::Keys))));
        all.extend(
            self.account
                .workspaces
                .iter()
                .enumerate()
                .map(|(i, w)| hit(w.name.clone(), "Game", "gamepad", Target::Workspace(i))),
        );
        if self.grouped() {
            let groups = self.account.groups().into_iter().enumerate().map(|(i, g)| (g, Some(i)));
            all.extend(
                std::iter::once((Picked::All.label().to_string(), None))
                    .chain(groups)
                    .map(|(name, index)| hit(name, "Workspace", "gamepad", Target::Group(index))),
            );
        }
        all.extend(
            Section::all().map(|s| hit(s.label().into(), "Settings", s.icon(), Target::Page(Page::Settings(s)))),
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
        self.skill_editor = Some(SkillEditor { index, name, summary, body, _changes: changes });
    }

    /// Takes out the open skill, and its file if it has one, when it is blank, so leaving it leaves
    /// no "Untitled skill" behind. Returns its index when it did.
    pub fn drop_blank_skill(&mut self) -> Option<usize> {
        let Page::Skill(index) = self.page else { return None };
        let skill = self.workspace().skills.get(index)?;
        if !(skill.name.is_empty() && skill.summary.is_empty() && skill.body.trim().is_empty()) {
            return None;
        }
        self.skill_write = None;
        self.skill_editor = None;
        let skill = self.workspace_mut().skills.remove(index);
        if let Err(error) = skills::delete(self.workspace().folder.as_deref(), &skill) {
            eprintln!("Could not delete the skill's folder: {error}");
        }
        self.page = skills_page(skill.scope);
        Some(index)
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

    pub fn set_skill_save(&mut self, save: SkillSave) {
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
        let workspace = self.workspace_mut();
        let folder = workspace.folder.clone();
        let Some(skill) = workspace.skills.get_mut(index) else { return };
        match skills::save(folder.as_deref(), skill) {
            Ok(()) => self.set_skill_save(SkillSave::Saved),
            Err(error) => {
                let message = format!("Could not write skill {}: {error}", skill.name);
                self.set_skill_save(SkillSave::Failed(error.to_string()));
                self.show_notice(message);
            }
        }
    }

    /// Reads this workspace's skills again, and what other tools keep, as files may have changed
    /// outside Hangar. The open skill stays open; its fields are rebuilt only when its file changed.
    pub fn reload_skills(&mut self, cx: &mut Context<Self>) {
        self.flush_skill();
        let open = match self.page {
            Page::Skill(index) => self.workspace().skills.get(index).cloned(),
            _ => None,
        };
        self.workspace_mut().reload_skills();
        self.find_skills();
        if let Some(open) = open {
            let same = |s: &Skill| !open.file.is_empty() && (s.scope, &s.file) == (open.scope, &open.file);
            match self.workspace().skills.iter().position(same) {
                Some(index) => {
                    let unchanged = self.workspace().skills[index] == open;
                    self.page = Page::Skill(index);
                    match &mut self.skill_editor {
                        Some(editor) if unchanged => editor.index = index,
                        _ => self.skill_editor = None,
                    }
                }
                None => self.go(skills_page(open.scope), cx),
            }
        }
        cx.notify();
    }

    /// Sets this workspace's game folder and reads the skills in it. A game with no places yet
    /// takes the places found in it, as New game does.
    pub fn set_game_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.flush_skill();
        let found = match self.workspace().places.is_empty() {
            true => find_places(&folder),
            false => Vec::new(),
        };
        self.run(Command::SetFolder { workspace: self.workspace_id(), folder });
        if !found.is_empty() {
            self.add_found_places(found.iter());
            let added = match found.len() {
                1 => "Added the place found there".to_string(),
                count => format!("Added {count} places found there"),
            };
            self.toast(added, cx);
        }
        if matches!(self.page, Page::Skill(_)) {
            self.go(Page::Skills, cx);
        }
        cx.notify();
    }

    /// Forgets this game's folder; its files stay.
    pub fn clear_game_folder(&mut self, cx: &mut Context<Self>) {
        self.flush_skill();
        let w = self.workspace();
        let universe = |env| w.experience(env).map(|e| e.universe_id);
        let (live, test) = (universe(Env::Live), universe(Env::Test));
        let (workspace, name) = (Some(w.id), w.name.clone());
        self.run(Command::SaveWorkspace { workspace, name, live, test, folder: None });
        cx.notify();
    }

    /// Adds found places to the current game, with the user's default switches and sync tool.
    fn add_found_places<'a>(&mut self, places: impl Iterator<Item = &'a FoundPlace>) {
        let workspace = self.workspace_id();
        for place in places {
            let (folder, project) = (place.folder.clone(), place.project.clone());
            self.run(self.settings.new_places.add(workspace, place.name(), PlaceIds::default(), folder, project, None));
        }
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
            .child(div().min_w_0().child(h2_text(d.title)).children(d.description.map(|text| {
                div().mt(px(4.)).text_size(TEXT_BASE).line_height(px(20.)).text_color(rgb(c().muted)).child(text)
            })));
        let problem = self.form_error.clone().filter(|(field, _)| *field == Field::Form).map(|(_, problem)| {
            div().truncate().text_size(TEXT_SM).text_color(rgb(c().red)).child(problem).with_animation(
                eid("form-error", self.form_error_seq),
                ease(140),
                |el, t| el.opacity(t),
            )
        });
        let footer = row_with_gap(8.)
            .px(px(16.))
            .py(px(12.))
            .border_t_1()
            .border_color(rgb(c().divider))
            .bg(rgba(c().sunk))
            .children(d.aside)
            .child(flex_cell().children(problem))
            .child(
                tab_stop(with_keys(button("dialog-cancel", "Cancel", Tone::Secondary, None), "Esc", false))
                    .on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))),
            )
            .child(match d.submit {
                Some((label, tone)) => {
                    tab_stop(with_keys(button("dialog-submit", label, tone, None), "↵", tone == Tone::Primary))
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
                // Removing is on the key's menu: here its confirm would replace the dialog and lose
                // unsaved edits.
                let editing = form.index.is_some();
                let dialog =
                    Dialog::new(if editing { "Edit key" } else { "Add key" }, if editing { "Save" } else { "Add key" })
                        .describe(if editing {
                            "Games use it for keyed actions in the experiences it reaches."
                        } else {
                            "Paste an Open Cloud key. Hangar asks Roblox about it and fills in the rest."
                        })
                        .body(self.key_body(form, cx));
                self.dialog(dialog, cx)
            }
            Overlay::Workspace(form) => {
                let ids = div()
                    .flex()
                    .gap(px(12.))
                    .child(form_field("Live universe ID", field(&form.live), self.note(Field::Live, None)).flex_1())
                    .child(form_field("Test universe ID", field(&form.test), self.note(Field::Test, None)).flex_1());
                let mut body = column_with_gap(8.)
                    .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
                    .child(ids)
                    .child(form_field(
                        "Game folder",
                        folder_row(form.folder.as_ref(), FolderFor::WorkspaceForm, "The game's repo", cx),
                        self.note(
                            Field::Folder,
                            Some("Its skills live in its .agents/skills. Places inside it are found."),
                        ),
                    ));
                if !form.found.is_empty() {
                    let on = form.found.iter().filter(|place| place.on).count();
                    body = body
                        .child(section("Places found", Some(format!("{on} of {}", form.found.len()))))
                        .child(found_places(form, self.settings.new_places.mode(), cx));
                }
                let dialog = Dialog::new("New game", "Create game")
                    .describe("A game holds its places, rules, skills and agents.")
                    .body(body);
                self.dialog(dialog, cx)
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
                    format!("{} keeps its name, since agents and lanes use it.", text(&form.name, cx))
                } else {
                    "A Roblox place synced from a project folder.".into()
                };
                let dialog = Dialog::new(title, submit).describe(description).body(self.place_body(form, cx));
                self.dialog(Dialog { aside, ..dialog }, cx)
            }
            Overlay::Rename { title, .. } => {
                let body = form_field("Title", field(title), self.note(Field::Title, None));
                self.dialog(Dialog::new("Rename agent", "Save").width(SMALL).body(body), cx)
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
                // The diff body keeps one height for every file: what fits under the sheet's top, its
                // header and its file switcher (at most 64px, see `diff_sheet`).
                let height = (f32::from(self.height) - 110. - 56. - 64. - 48.).clamp(200., 560.);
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
            Overlay::Pull(sheet) => self.pull_dialog(sheet, cx),
            Overlay::Backups(place) => self.backups_dialog(place, cx),
            Overlay::Shortcuts => self.floating(SMALL, shortcuts_sheet(cx), cx),
            Overlay::Hidden => self.floating(760., crate::hidden::sheet(self, cx), cx),
            Overlay::Group(form) => self.group_dialog(form, cx),
        })
    }

    fn key_body(&self, form: &KeyForm, cx: &mut Context<Self>) -> Div {
        let mut reach = Vec::new();
        let mut on = 0;
        for (index, workspace) in self.account.workspaces.iter().enumerate() {
            for experience in &workspace.experiences {
                let universe = experience.universe_id;
                if form.reachable.as_ref().is_some_and(|found| !found.contains(&universe)) {
                    continue;
                }
                let checked = form.reach.contains(&universe);
                on += usize::from(checked);
                let id = index * 2 + usize::from(experience.env == Env::Test);
                reach.push(
                    choice_row(eid("reach", id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(Overlay::Key(form)) = &mut this.overlay {
                                form.all = false;
                                match form.reach.iter().position(|u| *u == universe) {
                                    Some(at) => _ = form.reach.remove(at),
                                    None => form.reach.push(universe),
                                }
                                cx.notify();
                            }
                        }))
                        .child(check(checked))
                        .child(div().min_w_0().truncate().text_color(rgb(c().text)).child(workspace.name.clone()))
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
            Check::Idle => {
                Note::Hint(format!("Stored in {}, never shown to agents.", hangar_cloud::secrets::STORE).into())
            }
        };
        let total = reach.len();
        // What Roblox says about a new key fills these in; each stays editable.
        let checked = form.index.is_some() || form.check == Check::Checked;
        let never = (checked && form.expires_at.is_none()).then_some("Never expires");
        let count = match checked || total == 0 {
            true => (total > 0).then(|| format!("{on} of {total}")),
            false => Some("Filled in from the key".to_string()),
        };
        let uploads = form.scopes.iter().any(|s| s.name == "asset");
        let empty = match form.reachable {
            Some(_) if uploads => "It reaches no experience. Hangar uses it for uploads.",
            Some(_) => "It reaches none of your games' experiences.",
            None => "No experiences yet. Add universe IDs to a game first.",
        };
        column_with_gap(8.)
            .child(form_field(
                "Secret",
                field(&form.secret).suffix(check_icon(&form.check, form.check_seq)),
                secret_note,
            ))
            .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            .child(
                div().flex().gap(px(12.)).child(form_field("Owner", field(&form.owner), Note::Empty).flex_1()).child(
                    form_field("Expires in days", field(&form.expires), self.note(Field::Expires, never)).w(px(180.)),
                ),
            )
            .child(section("Reaches", count))
            .child(if reach.is_empty() {
                meta(empty).pb(px(12.)).into_any_element()
            } else {
                // Many games' experiences scroll, so the footer stays in the window.
                scroll_rows("reach", 7., reach).pb(px(12.)).into_any_element()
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
        // A suggested Rojo says what it gives up, and Hangar, picked over it, that it reads the same project.
        let sync_hint = match (&form.mode, &form.suggested) {
            (SyncMode::Rojo, Some((SyncMode::Rojo, file))) => {
                format!("{file} suggests it. No two-way sync, sync barrier or journal.")
            }
            (SyncMode::Hangar, Some((SyncMode::Rojo, file))) => {
                format!("{file} lists Rojo. Hangar sync reads the same project.")
            }
            (mode, Some((suggested, file))) if mode == suggested => format!("Suggested by {file}"),
            (SyncMode::Hangar, _) => "Hangar's own two-way sync. No tool to install.".into(),
            (SyncMode::None, _) => "Studio opens the place without syncing files.".into(),
            (SyncMode::Custom { .. }, _) => "A command that serves the project.".into(),
            (SyncMode::Rojo, _) => "Runs Rojo's server. No two-way sync, sync barrier or journal.".into(),
            (mode, _) => format!("Runs {}'s server for this project.", mode.label()),
        };
        let ids = div()
            .flex()
            .gap(px(12.))
            .child(form_field("Live place ID", field(&form.live), self.note(Field::Live, None)).flex_1())
            .child(form_field("Test place ID", field(&form.test), self.note(Field::Test, None)).flex_1());
        column_with_gap(8.)
            .when(form.index.is_none(), |d| {
                d.child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            })
            .child(ids)
            .child(form_field(
                "Project folder",
                folder_row(form.folder.as_ref(), FolderFor::Place, "None picked", cx),
                self.note(Field::Folder, None),
            ))
            .when(form.projects.len() > 1, |body| {
                let on = form.projects.iter().position(|file| form.project.as_ref() == Some(file));
                let items = form.projects.iter().enumerate().map(|(index, file)| {
                    tab_stop(segment(eid("place-project", index), file.clone(), on == Some(index))).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.slide_from("place-project", on);
                            if let Some(Overlay::Place(form)) = &mut this.overlay {
                                form.project = form.projects.get(index).cloned();
                                cx.notify();
                            }
                        }),
                    )
                });
                let picker = div().flex().child(segmented("place-project", items, on, self.slid("place-project")));
                let hint = Note::Hint("Each project can be a place of its own.".into());
                body.child(form_field("Project file", picker, hint))
            })
            .child(form_field("Sync", modes, Note::Hint(sync_hint.into())))
            .when(matches!(form.mode, SyncMode::Custom { .. }), |body| {
                body.child(form_field(
                    "Command",
                    field(&form.command),
                    self.note(Field::Command, Some("{project} and {port} are filled in")),
                ))
            })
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
                    "{} leaves Hangar with its places, rules, skills and agents. Nothing changes on Roblox.{}",
                    name(self.account.workspaces.get(i).map(|w| &w.name)),
                    self.also_closes(i, None)
                ),
                "Delete",
            ),
            Confirm::RemovePlace(i) => (
                "Remove place",
                format!(
                    "{} stops syncing and leaves this game. Its files stay where they are.{}",
                    name(workspace.places.get(i).map(|p| &p.name)),
                    self.also_closes(self.current, Some(i))
                ),
                "Remove",
            ),
            Confirm::RemoveAgent(id) => {
                let agent = workspace.agents.iter().find(|a| a.id == id);
                let text = format!("{} and its activity leave this game.", name(agent.map(|a| &a.title)));
                ("Remove agent", text, "Remove")
            }
            Confirm::EndSession(id) => {
                let agent = workspace.agents.iter().find(|a| a.id == id);
                // Lane 0 works in the user's own Studio, which stays.
                let studio = match agent.map_or(0, |a| a.lane) {
                    0 => "Your Studio stays open.",
                    _ => "Its lane's Studio closes, first saving what no file holds there to .hangar/unsaved.",
                };
                let title = name(agent.map(|a| &a.title));
                let text = format!("{title} loses its tools and anything it waits on is denied. {studio}");
                ("End session", text, "End session")
            }
            Confirm::DeleteSkill(i) => (
                "Delete skill",
                match workspace.skills.get(i) {
                    Some(skill) if skill.scope == SkillScope::Global => format!(
                        "{}'s folder leaves ~/.agents/skills, with everything in it, so no agent reads it any more.",
                        skill.name
                    ),
                    skill => format!(
                        "Agents stop getting {}, and its folder leaves the game's repo.",
                        name(skill.map(|s| &s.name))
                    ),
                },
                "Delete",
            ),
            Confirm::ReplaceRojoManager => (
                "Replace Rojo Manager's plugin",
                "Its plugin leaves Studio, and Hangar's connects Rojo instead. Rojo Manager and agents using it can no longer reach Studio until you install its plugin again there.".into(),
                "Replace",
            ),
            Confirm::RemovePicture(_) => (
                "Remove picture",
                "Hangar deletes its copy. The file you added it from stays where it is.".into(),
                "Remove",
            ),
            Confirm::CloseStudio(Some(lane)) => {
                let game = self.account.workspaces.iter().find(|w| w.id == lane.workspace);
                let found = game.and_then(|g| g.places.get(lane.place));
                let place = name(found.map(|p| &p.name));
                // Only Hangar's own sync tells what no file holds (see `Engine::close_studio`).
                let saves = found.is_some_and(|p| p.mode == SyncMode::Hangar);
                let text = match lane.lane {
                    0 => format!("{place}'s Studio closes. Anything unsaved in it is lost."),
                    n if saves => format!(
                        "{place} lane {n}'s Studio closes. Instances there that no file holds, and changed Terrain, \
                         are saved first in .hangar/unsaved in the lane's folder. An edit no file or model holds (a \
                         service's property, one two-way sync did not write) keeps it open."
                    ),
                    n => format!("{place} lane {n}'s Studio closes. Anything unsaved in it is lost."),
                };
                ("Close Studio", text, "Close")
            }
            Confirm::CloseStudio(None) => (
                "Close hidden Studios",
                "Every hidden lane Studio closes, each first saving what no file holds there to .hangar/unsaved."
                    .into(),
                "Close all",
            ),
            Confirm::EndStudio(lane) => {
                let game = self.account.workspaces.iter().find(|w| w.id == lane.workspace);
                let place = name(game.and_then(|g| g.places.get(lane.place)).map(|p| &p.name));
                let text = format!(
                    "Hangar could not save everything in {place} lane {}'s Studio. Ending it loses what no file holds: \
                     instances there, Terrain edits.",
                    lane.lane
                );
                ("End Studio", text, "End")
            }
            Confirm::ShowStudio(lane) => (
                "Show Studio",
                match lane {
                    Some(_) => "A playtest runs in it. It runs on a desktop of its own, so showing it opens it again, \
                                which ends the playtest."
                        .into(),
                    None => "A playtest runs in one or more of them. Those on a desktop of their own open again to \
                             show, which ends it."
                        .into(),
                },
                "Show",
            ),
            Confirm::Update => {
                let mut names = self.updates.working.clone();
                let count = names.len();
                names.sort();
                names.dedup();
                let listed = match names.split_last() {
                    Some((last, [])) => last.clone(),
                    Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
                    None => String::new(),
                };
                let text = match count {
                    1 => format!("{listed} is using Hangar right now. Restarting interrupts it for a moment."),
                    n => format!(
                        "{n} agents are using Hangar right now: {listed}. Restarting interrupts them for a moment."
                    ),
                };
                ("Restart to update", text, "Restart")
            }
        }
    }

    /// What deleting game `w`, or removing its place `place`, closes too, as a sentence to add to
    /// the confirm: Studios Hangar opened for its places (unsaved work there is lost) and, for a
    /// game, its lane Studios and agent sessions. Empty when none is open.
    fn also_closes(&self, w: usize, place: Option<usize>) -> String {
        let Some(game) = self.account.workspaces.get(w) else { return String::new() };
        let name = place.and_then(|i| game.places.get(i)).map(|p| p.name.as_str());
        let own = self.place_studios.iter().filter(|s| s.workspace == game.id && s.opened);
        let mut studios = own.filter(|s| name.is_none_or(|name| s.place == name)).count();
        let mut sessions: Vec<AgentId> = Vec::new();
        if place.is_none() {
            studios += self.studios.iter().filter(|s| s.workspace == game.id).count();
            let open = game.agents.iter().filter(|a| a.connected || a.live());
            sessions = open.map(|a| a.session.unwrap_or(a.id)).collect();
            sessions.sort();
            sessions.dedup();
        }
        let mut parts = Vec::new();
        match studios {
            0 => {}
            1 => parts.push("1 Studio Hangar opened closes, losing anything unsaved".to_string()),
            n => parts.push(format!("{n} Studios Hangar opened close, losing anything unsaved")),
        }
        match sessions.len() {
            0 => {}
            1 => parts.push("1 agent session ends".to_string()),
            n => parts.push(format!("{n} agent sessions end")),
        }
        match parts.is_empty() {
            true => String::new(),
            false => format!(" {}.", parts.join(", and ")),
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
                    .child(flex_cell().truncate().text_color(rgb(c().text)).child(studio_name(&studio.name)))
                    .child(meta(what).text_color(rgb(c().faint)))
            })
            .collect();
        let count = studios.len();
        let studios = if studios.is_empty() {
            meta("Open the place in Studio first. Studios with Hangar's bridge, in Edit mode, show here.")
                .line_height(px(18.))
                .into_any_element()
        } else {
            column_stack().children(studios).into_any_element()
        };
        let problem = match &self.form_error {
            Some((Field::Studio, problem)) => Some(meta(problem.clone()).text_color(rgb(c().red)).with_animation(
                eid("studio-problem", self.form_error_seq),
                ease(140),
                |el, t| el.opacity(t),
            )),
            _ => None,
        };
        column_with_gap(8.)
            .child(section("Studio", (count > 0).then(|| format!("{count} open"))))
            .child(column_with_gap(4.).pb(px(12.)).child(studios).children(problem))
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
                    let taken: Vec<String> = this.workspace().places.iter().map(|p| p.name.clone()).collect();
                    match (target, &mut this.overlay) {
                        // A new place fills itself in from what the folder holds.
                        (FolderFor::Place, Some(Overlay::Place(form))) => {
                            if form.index.is_none() {
                                let found = discover::project(&folder, game.as_deref());
                                // Shown numbered when the game has the name, as it will be added.
                                let name = found.name.map(|name| hangar_core::unique_name(&name, &taken));
                                if let Some(name) = name.filter(|_| text(&form.name, cx).is_empty()) {
                                    form.name.update(cx, |state, cx| state.set_value(name, window, cx));
                                }
                                // The listed tool replaces Hangar, and the hint says what each gives.
                                if form.mode == SyncMode::Hangar
                                    && let Some((mode, _)) = &found.mode
                                {
                                    form.mode = mode.clone();
                                }
                                form.suggested = found.mode;
                            }
                            // A folder with several projects picks one; discovery's is first.
                            form.projects = discover::project_files(&folder);
                            form.project = match form.projects.len() {
                                0 | 1 => None,
                                _ => discover::project_file(&folder).ok(),
                            };
                            form.folder = Some(folder);
                        }
                        (FolderFor::WorkspaceForm, Some(Overlay::Workspace(form))) => {
                            form.found = find_places(&folder);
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
        let mut list = column_stack()
            .id("palette-hits")
            .relative()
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
                row_with_gap(10.)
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
    centered_row()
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

/// `choice_row`s in a list that scrolls once taller than `rows` 36px rows, so a long one never
/// pushes the dialog's footer out of the window. It is wide enough for the rows' hover fill, which
/// reaches past the labels.
pub fn scroll_rows(id: &'static str, rows: f32, children: impl IntoIterator<Item = impl IntoElement>) -> Stateful<Div> {
    column_stack().id(id).max_h(px(36. * rows)).overflow_y_scroll().mx(px(-12.)).px(px(12.)).children(children)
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
            // A long path is cut short; its tooltip has the whole of it.
            Some(folder) => {
                let path = folder.display().to_string();
                let shown = mono(path.clone()).id(eid(id, 0)).text_color(rgb(c().text)).min_w_0().truncate();
                shown.tip(tip(path)).into_any_element()
            }
            None => div().text_color(rgb(c().faint)).child(empty).into_any_element(),
        });
    row_with_gap(8.).min_w_0().child(well).child(
        tab_stop(button(id, "Choose", Tone::Secondary, Some("folder")))
            .h(px(32.))
            .on_click(cx.listener(move |this, _, window, cx| this.pick_folder(target, window, cx))),
    )
}

/// A Studio's place name without a place file's extension.
fn studio_name(name: &str) -> String {
    name.trim_end_matches(".rbxlx").trim_end_matches(".rbxl").to_string()
}

/// New game's found places, each ticked to add, synced in the user's default tool `mode`; a
/// toolchain file's tool shows as a hint, since the place's menu can switch it later. A long list
/// scrolls.
fn found_places(form: &WorkspaceForm, mode: SyncMode, cx: &mut Context<Hangar>) -> Stateful<Div> {
    let game = form.folder.as_deref();
    let rows = form.found.iter().enumerate().map(|(i, place)| {
        let path = match &place.project {
            Some(file) => short_path(game, &place.folder.join(file)),
            None => short_path(game, &place.folder),
        };
        let hint = place
            .found
            .mode
            .as_ref()
            .filter(|(suggested, _)| *suggested != mode)
            .map(|(suggested, file)| format!("{file} lists {}", suggested.label()));
        choice_row(eid("found-place", i))
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(Overlay::Workspace(form)) = &mut this.overlay
                    && let Some(found) = form.found.get_mut(i)
                {
                    found.on = !found.on;
                    cx.notify();
                }
            }))
            .child(check(place.on))
            .child(div().min_w_0().truncate().text_color(rgb(c().text)).child(place.name()))
            .child(mono(path).flex_1().min_w_0().truncate().text_color(rgb(c().faint)))
            .children(hint.map(|hint| meta(hint).flex_shrink_0().text_color(rgb(c().faint))))
            .child(tag(mode.label()))
    });
    scroll_rows("found-places", 6., rows)
}

/// The `?` cheat sheet: every shortcut, its keys as keycaps.
fn shortcuts_sheet(cx: &mut Context<Hangar>) -> Div {
    let rows = crate::view::shortcuts().into_iter().map(|(combo, label)| {
        centered_row()
            .h(px(32.))
            .px(px(20.))
            .child(div().flex_1().text_color(rgb(c().text)).child(label))
            .child(keycaps(combo))
    });
    div().child(sheet_header("Shortcuts", "shortcuts-close", cx)).child(div().py(px(8.)).children(rows))
}

/// A sheet's title, with a close button.
pub fn sheet_header(title: &'static str, close: &'static str, cx: &mut Context<Hangar>) -> Div {
    row_with_gap(8.)
        .pl(px(20.))
        .pr(px(12.))
        .pt(px(16.))
        .pb(px(14.))
        .border_b_1()
        .border_color(rgb(c().divider))
        .child(h2_text(title).flex_1())
        .child(close_button(close).on_click(cx.listener(|this, _, window, cx| this.close_overlay(window, cx))))
}

#[cfg(test)]
mod tests {
    use hangar_core::Env;

    // Not `super::*`: GPUI's own `test` attribute would come with it.
    use super::{Field, IdCheck, PlaceOf};

    #[test]
    fn ids_roblox_places_elsewhere_are_refused() {
        let universe = IdCheck::Universe { field: Field::Live, id: 654321 };
        assert_eq!(universe.problem(Some(true), PlaceOf::Unknown), None);
        let typo = "654321 is a place ID. Its universe ID is 123456.";
        assert_eq!(universe.problem(Some(false), PlaceOf::Universe(123456)).as_deref(), Some(typo));
        assert_eq!(universe.problem(None, PlaceOf::Nothing), None, "a lookup that tells nothing passes");

        let place = |place: Option<&str>| IdCheck::Place {
            field: Field::Test,
            place: place.map(String::from),
            id: 777,
            env: Env::Test,
            universe: 2,
            other: Some(1),
        };
        assert_eq!(place(None).problem(None, PlaceOf::Universe(2)), None);
        let swapped = place(None).problem(None, PlaceOf::Universe(1));
        assert_eq!(swapped.as_deref(), Some("Place 777 is in this game's live experience."));
        let elsewhere = place(Some("Lobby")).problem(None, PlaceOf::Universe(9));
        assert_eq!(elsewhere.as_deref(), Some("Lobby's test place 777 is in universe 9, not 2."));
        assert_eq!(place(None).problem(None, PlaceOf::Nothing).as_deref(), Some("Roblox has no place 777."));
        assert_eq!(place(None).problem(None, PlaceOf::Unknown), None);
    }
}
