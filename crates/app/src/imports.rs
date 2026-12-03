//! Skills from GitHub, in the window: Add from GitHub, what update checks found, and the update
//! sheet. The host does the asking (`sources.rs`); the window writes skill files, as it does for
//! every skill edit. Checks are asked for when the Skills pages open, when the window comes to the
//! front, and by Check for updates; the host answers from its last hour when it can.
//!
//! Also the skills Claude Code and Codex keep in their own folders (`skills::find`), which the
//! Skills page offers to copy in.
//!
//! Also Import from Rojo Manager: the projects in Rojo Manager's config.json, read and never
//! written, become this game's places.

use std::path::{Path, PathBuf};

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::skills::{self, GithubLink, Remote, Update};
use hangar_core::{Choice, Command, Env, PlaceIds, Skill, SkillScope, Workspace};
use serde::Deserialize;

use crate::agent::diff_lines;
use crate::forms::{DEFAULT, Dialog, Field, LARGE, Overlay, Problem, choice_row, section};
use crate::ipc::ToHost;
use crate::sources::{Offered, SourceCheck};
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, eid};

/// Add from GitHub: a link, then the skill files it offers, ticked to import.
pub struct GithubForm {
    pub url: Entity<InputState>,
    /// Where the imported skills go.
    scope: SkillScope,
    offered: Vec<(Offered, bool)>,
    /// The host request the form waits on, and for what; None while it waits on nothing.
    waiting: Option<(u64, Wait)>,
    _changes: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wait {
    Finding,
    Importing,
}

/// A linked skill's new version, shown against the local one before the user takes it.
pub struct SkillUpdate {
    /// The skill's index in the current workspace.
    skill: usize,
    remote: Remote,
    /// The skill was edited here since its last sync, so updating overwrites those edits.
    local_edited: bool,
}

/// Where a linked skill stands against GitHub, as the window shows it.
#[derive(Clone, PartialEq, Eq)]
pub enum SourceState {
    /// Not checked since the window opened.
    Unchecked,
    /// A Check for updates is on its way.
    Checking,
    Current,
    Available {
        local_edited: bool,
    },
    /// The last check could not say, and why.
    Failed(String),
}

/// What to call an offered file: its folder's name for a `SKILL.md`, else its own.
fn offered_name(path: &str) -> String {
    let mut parts = path.rsplit('/');
    let file = parts.next().unwrap_or(path);
    match file.eq_ignore_ascii_case("SKILL.md") {
        true => parts.next().unwrap_or(file).to_string(),
        false => file.trim_end_matches(".md").to_string(),
    }
}

/// A skill as the diff sheet compares it: name, summary, then the body.
fn compared(name: &str, summary: &str, body: &str) -> String {
    format!("# {name}\n{summary}\n\n{body}")
}

/// A source link as the update sheet shows it: owner/repo and the file's path.
pub fn short_source(url: &str) -> String {
    match GithubLink::parse(url) {
        Some(link) => format!("{}/{} {}", link.owner, link.repo, link.path),
        None => url.to_string(),
    }
}

/// A source link's repository, owner/repo, as the properties panel shows it.
pub fn source_repo(url: &str) -> String {
    GithubLink::parse(url).map_or_else(|| url.to_string(), |link| format!("{}/{}", link.owner, link.repo))
}

impl Hangar {
    pub fn open_github(&mut self, scope: SkillScope, window: &mut Window, cx: &mut Context<Self>) {
        let url =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://github.com/owner/repo/tree/main/skills"));
        // A new link drops what the old one offered.
        let changes = cx.subscribe(&url, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(Overlay::Github(form)) = &mut this.overlay
                && form.waiting.is_none()
                && !form.offered.is_empty()
            {
                form.offered.clear();
                cx.notify();
            }
        });
        let focus = url.focus_handle(cx);
        let form = GithubForm { url, scope, offered: Vec::new(), waiting: None, _changes: changes };
        self.show(Overlay::Github(form), Some(focus), window, cx);
    }

    fn github_problem(&mut self, problem: Problem, cx: &mut Context<Self>) {
        self.form_error = Some((problem.0, problem.1.into()));
        self.form_error_seq += 1;
        cx.notify();
    }

    /// Add from GitHub's primary action: asks the host what the link offers, then imports the
    /// ticked files.
    pub fn github_submit(&mut self, cx: &mut Context<Self>) {
        let Some(Overlay::Github(form)) = &self.overlay else { return };
        if form.waiting.is_some() {
            return;
        }
        let picked: Vec<String> = form.offered.iter().filter(|(_, on)| *on).map(|(o, _)| o.url.clone()).collect();
        let url = form.url.read(cx).value().trim().to_string();
        let ask = match form.offered.is_empty() {
            false if picked.is_empty() => return self.github_problem((Field::Form, "Tick the skills to import."), cx),
            false => Err(picked),
            true if GithubLink::parse(&url).is_none() => {
                return self.github_problem((Field::Url, "Paste a link to a file or folder on github.com"), cx);
            }
            true => Ok(url),
        };
        self.github_seq += 1;
        let id = self.github_seq;
        let (wait, message) = match ask {
            Ok(url) => (Wait::Finding, ToHost::GithubOffered { id, url }),
            Err(urls) => (Wait::Importing, ToHost::GithubFetch { id, urls }),
        };
        if let Some(Overlay::Github(form)) = &mut self.overlay {
            form.waiting = Some((id, wait));
        }
        self.form_error = None;
        self.link.send(&message);
        cx.notify();
    }

    /// The host's answer to what a link offers. One file comes ticked; from a folder the user picks.
    pub fn github_offered(&mut self, id: u64, result: Result<Vec<Offered>, String>, cx: &mut Context<Self>) {
        let Some(Overlay::Github(form)) = &mut self.overlay else { return };
        if form.waiting.map(|(waiting, _)| waiting) != Some(id) {
            return;
        }
        form.waiting = None;
        match result {
            Ok(offered) => {
                let one = offered.len() == 1;
                form.offered = offered.into_iter().map(|o| (o, one)).collect();
            }
            Err(error) => {
                self.form_error = Some((Field::Url, error.into()));
                self.form_error_seq += 1;
            }
        }
        cx.notify();
    }

    /// The host's answer with the files to import: each becomes a skill file, linked to its source.
    pub fn github_fetched(
        &mut self,
        id: u64,
        result: Result<Vec<Remote>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Overlay::Github(form)) = &mut self.overlay else { return };
        if form.waiting.map(|(waiting, _)| waiting) != Some(id) {
            return;
        }
        form.waiting = None;
        let scope = form.scope;
        let remotes = match result {
            Ok(remotes) => remotes,
            Err(error) => {
                self.form_error = Some((Field::Form, error.into()));
                self.form_error_seq += 1;
                return cx.notify();
            }
        };
        let folder = self.workspace().folder.clone();
        let mut added = Vec::new();
        for remote in &remotes {
            let mut skill = remote.to_skill(scope);
            match skills::save(folder.as_deref(), &mut skill) {
                Ok(()) => {
                    self.skill_checks.insert(
                        remote.url.clone(),
                        SourceCheck { url: remote.url.clone(), remote: Some(remote.clone()), error: None },
                    );
                    self.workspace_mut().skills.push(skill);
                    added.push(self.workspace().skills.len() - 1);
                }
                Err(error) => self.show_notice(format!("Could not write skill {}: {error}", remote.name)),
            }
        }
        self.close_overlay(window, cx);
        match added.as_slice() {
            [] => {}
            [one] => {
                self.toast("Skill imported", cx);
                self.go(Page::Skill(*one), cx);
            }
            many => {
                self.toast(format!("{} skills imported", many.len()), cx);
                self.go(Page::Skills, cx);
            }
        }
    }

    /// Looks again for skills Claude Code and Codex keep that this game's list lacks.
    pub fn find_skills(&mut self) {
        let workspace = self.workspace();
        self.found = skills::find(workspace.folder.as_deref(), &workspace.skills);
    }

    /// Copies found skill `index` in, and shows it in its list.
    pub fn add_found(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(found) = self.found.get(index).cloned() else { return };
        match skills::copy_in(self.workspace().folder.as_deref(), &found) {
            Ok(skill) => {
                self.workspace_mut().skills.push(skill);
                self.toast(format!("Added {}", found.skill.name), cx);
            }
            Err(error) => self.show_notice(format!("Could not copy {}: {error}", found.skill.name)),
        }
        self.find_skills();
        cx.notify();
    }

    /// Asks the host to check this game's linked skills: those not checked within the hour, or all
    /// with `force` (Check for updates). Nothing is asked when no skill is linked.
    pub fn check_skills(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.workspace().skills.iter().any(|s| s.source.is_some()) {
            return;
        }
        self.checking |= force;
        self.link.send(&ToHost::CheckSkills { workspace: self.workspace_id(), force });
        cx.notify();
    }

    pub fn skill_checks_answer(&mut self, checks: Vec<SourceCheck>, cx: &mut Context<Self>) {
        self.checking = false;
        for check in checks {
            self.skill_checks.insert(check.url.clone(), check);
        }
        cx.notify();
    }

    /// Where `skill` stands against its source, from the last check.
    pub fn source_state(&self, skill: &Skill) -> Option<SourceState> {
        let source = skill.source.as_ref()?;
        let check = self.skill_checks.get(&source.url);
        let available = check
            .and_then(|c| c.remote.as_ref())
            .and_then(|remote| skills::update(skill, &remote.hash()))
            .filter(|update| *update != Update::Current);
        Some(match (available, check) {
            (Some(Update::Available { local_edited }), _) => SourceState::Available { local_edited },
            _ if self.checking => SourceState::Checking,
            (_, Some(SourceCheck { error: Some(error), .. })) => SourceState::Failed(error.clone()),
            (_, Some(SourceCheck { remote: Some(_), .. })) => SourceState::Current,
            _ => SourceState::Unchecked,
        })
    }

    /// Opens the update sheet for skill `index`, from what the last check fetched.
    pub fn open_skill_update(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(skill) = self.workspace().skills.get(index) else { return };
        let Some(Some(remote)) =
            skill.source.as_ref().map(|s| self.skill_checks.get(&s.url).and_then(|c| c.remote.clone()))
        else {
            return;
        };
        let local_edited = skills::edited_since_sync(skill);
        self.show(Overlay::SkillUpdate(SkillUpdate { skill: index, remote, local_edited }), None, window, cx);
    }

    /// Writes skill `index`'s file now, after any edit still waiting. A failure goes to the banner.
    fn write_skill_now(&mut self, index: usize) {
        self.flush_skill();
        let workspace = self.workspace_mut();
        let folder = workspace.folder.clone();
        let Some(skill) = workspace.skills.get_mut(index) else { return };
        if let Err(error) = skills::save(folder.as_deref(), skill) {
            let message = format!("Could not write skill {}: {error}", skill.name);
            self.show_notice(message);
        }
    }

    /// Takes the update: the new version replaces the skill's name, summary and body, and is
    /// recorded as synced. Local edits it overwrites are kept in `SKILL.md.bak` first.
    pub fn take_update(&mut self, update: &SkillUpdate, cx: &mut Context<Self>) -> Result<(), Problem> {
        let index = update.skill;
        let workspace = self.workspace();
        let linked = workspace.skills.get(index).and_then(|s| s.source.as_ref()).map(|s| s.url.as_str());
        if linked != Some(update.remote.url.as_str()) {
            return Err((Field::Form, "The skill changed; check for updates again."));
        }
        self.flush_skill();
        if update.local_edited
            && skills::backup(self.workspace().folder.as_deref(), &self.workspace().skills[index]).is_err()
        {
            return Err((Field::Form, "Could not keep a copy of the local file, so nothing changed."));
        }
        update.remote.apply_to(&mut self.workspace_mut().skills[index]);
        self.write_skill_now(index);
        // The page's fields show the new version.
        if self.skill_editor.as_ref().is_some_and(|e| e.index == index) {
            self.skill_editor = None;
        }
        self.toast(if update.local_edited { "Updated; the old file is in SKILL.md.bak" } else { "Skill updated" }, cx);
        Ok(())
    }

    /// Keeps the local version: this remote version counts as seen, so only a newer one shows.
    fn keep_local(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Overlay::SkillUpdate(update)) = &self.overlay else { return };
        let (index, hash) = (update.skill, update.remote.hash());
        if let Some(source) = self.workspace_mut().skills.get_mut(index).and_then(|s| s.source.as_mut()) {
            source.hash = hash;
        }
        self.write_skill_now(index);
        self.close_overlay(window, cx);
        self.toast("Keeping the local version", cx);
    }

    /// Stops tracking skill `index`'s source; the skill stays as it is.
    pub fn unlink_source(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(skill) = self.workspace_mut().skills.get_mut(index) {
            skill.source = None;
        }
        self.write_skill_now(index);
        self.toast("Unlinked from GitHub", cx);
        cx.notify();
    }

    pub fn github_dialog(&self, form: &GithubForm, cx: &mut Context<Self>) -> AnyElement {
        let ticked = form.offered.iter().filter(|(_, on)| *on).count();
        let rows = form.offered.iter().enumerate().map(|(i, (offered, on))| {
            choice_row(eid("offered", i))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(Overlay::Github(form)) = &mut this.overlay
                        && let Some(row) = form.offered.get_mut(i)
                    {
                        row.1 = !row.1;
                        cx.notify();
                    }
                }))
                .child(check(*on))
                .child(div().flex_shrink_0().text_color(rgb(c().text)).child(offered_name(&offered.path)))
                .child(div().flex_1())
                .child(mono(offered.path.clone()).min_w_0().truncate().text_color(rgb(c().faint)))
        });
        let list = (!form.offered.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .child(section("Skills found", Some(format!("{ticked} of {}", form.offered.len()))))
                .child(
                    div()
                        .id("offered")
                        .flex()
                        .flex_col()
                        .max_h(px(36. * 8.))
                        .overflow_y_scroll()
                        // Wide enough for the rows' hover fill, which reaches past the labels.
                        .mx(px(-12.))
                        .px(px(12.))
                        .pb(px(12.))
                        .children(rows),
                )
        });
        let (label, tone): (SharedString, Tone) = match form.waiting.map(|(_, wait)| wait) {
            Some(Wait::Finding) => ("Finding skills".into(), Tone::Off),
            Some(Wait::Importing) => ("Importing".into(), Tone::Off),
            None if form.offered.is_empty() => ("Find skills".into(), Tone::Primary),
            None if ticked == 0 => ("Import".into(), Tone::Off),
            None if ticked == 1 => ("Import 1 skill".into(), Tone::Primary),
            None => (format!("Import {ticked} skills").into(), Tone::Primary),
        };
        let body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(form_field(
                "Link",
                field(&form.url),
                self.note(Field::Url, Some("A SKILL.md, a markdown file, or a folder of skills on github.com")),
            ))
            .children(list);
        let into = match form.scope {
            SkillScope::Game => "the game's .agents/skills",
            SkillScope::Global => "~/.agents/skills, for every game",
        };
        let dialog = Dialog::new("Add skills from GitHub", "")
            .describe(format!("Into {into}. Hangar keeps each skill's source and says when it changes there."))
            .width(if form.offered.is_empty() { DEFAULT } else { LARGE })
            .body(body);
        self.dialog(Dialog { submit: Some((label, tone)), ..dialog }, cx)
    }

    pub fn update_sheet(&self, update: &SkillUpdate, cx: &mut Context<Self>) -> AnyElement {
        let Some(skill) = self.workspace().skills.get(update.skill) else { return div().into_any_element() };
        let remote = &update.remote;
        let diff = skills::diff(
            &compared(&skill.name, &skill.summary, &skill.body),
            &compared(&remote.name, &remote.summary, &remote.body),
        );
        let height = (f32::from(self.height) - 110. - 220.).clamp(160., 480.);
        let body = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(36.))
                    .px(px(20.))
                    .border_b_1()
                    .border_color(rgb(c().divider))
                    .child(icon("file", 14., c().muted))
                    .child(mono(short_source(&remote.url)).flex_1().min_w_0().truncate().text_color(rgb(c().muted)))
                    .child(div().flex().gap(px(10.)).child(legend("-", "Here", c().red)).child(legend("+", "GitHub", c().green))),
            )
            .child(div().id("update-diff").max_h(px(height)).overflow_y_scroll().child(diff_lines(&diff)))
            .when(update.local_edited, |d| {
                d.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .px(px(20.))
                        .py(px(12.))
                        .border_t_1()
                        .border_color(rgb(c().divider))
                        .child(icon("status-alert", 14., c().yellow).mt(px(3.)))
                        .child(
                            div().flex_1().min_w_0().line_height(px(20.)).text_color(rgb(c().text)).child(format!(
                                "{} was edited here since its last sync. Updating replaces those edits; the current file is kept as {}.md.bak.",
                                skill.name, skill.file
                            )),
                        ),
                )
            });
        let aside = button("keep-local", "Keep local", Tone::Secondary, None)
            .tooltip(tip("Skip this version; a newer one still shows"))
            .on_click(cx.listener(|this, _, window, cx| this.keep_local(window, cx)));
        let dialog = Dialog {
            flush: true,
            aside: Some(aside),
            ..Dialog::new(format!("Update {}", skill.name), "Update")
                .describe("GitHub has a new version of this skill.")
                .width(LARGE)
                .body(body)
        };
        self.dialog(dialog, cx)
    }
}

/// A diff legend entry: its sign in color, then what it stands for.
fn legend(sign: &'static str, label: &'static str, color: u32) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(TEXT_SM)
        .child(div().font_family(MONO).text_color(rgb(color)).child(sign))
        .child(div().text_color(rgb(c().faint)).child(label))
}

// ------------------------------------------------------------- Import from Rojo Manager

/// Rojo Manager's config.json, which Import from Rojo Manager reads and never writes: in
/// `ROJO_MANAGER_DATA_DIR` when set (as Rojo Manager itself reads it; tests and screenshots point
/// it at a fake config), else in %LOCALAPPDATA%\RojoManager. None when there is none.
pub fn rojo_manager_config() -> Option<PathBuf> {
    let dir = match std::env::var_os("ROJO_MANAGER_DATA_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("RojoManager"),
    };
    Some(dir.join("config.json")).filter(|file| file.is_file())
}

/// The parts of Rojo Manager's config.json the import reads; the rest is left alone.
#[derive(Deserialize)]
struct RmConfig {
    #[serde(default)]
    projects: Vec<RmProject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RmProject {
    name: String,
    path: PathBuf,
    #[serde(default)]
    project_file: String,
    #[serde(default)]
    place: Option<RmPlace>,
    /// Set on a lane, a temporary copy for one agent; lanes are not imported.
    #[serde(default)]
    lane: Option<serde_json::Value>,
}

/// A published place, or a local place file (which Hangar builds itself, so it brings nothing).
#[derive(Deserialize)]
#[serde(untagged)]
enum RmPlace {
    #[serde(rename_all = "camelCase")]
    Published {
        place_id: u64,
        universe_id: u64,
    },
    Local {},
}

/// One Rojo Manager project as the import offers it.
#[derive(Clone, Debug, PartialEq)]
pub struct RmOffer {
    /// The place name in Hangar: the project's, numbered when this game already has it.
    pub name: String,
    pub folder: PathBuf,
    pub project_file: String,
    /// Its linked place and that place's experience (universe), as Rojo Manager has them.
    pub linked: Option<(u64, u64)>,
    /// Where the linked place goes in this game. Empty when its experience is another game's.
    pub ids: PlaceIds,
    /// Why it is not imported, if it is not.
    pub skip: Option<RmSkip>,
    /// Ticked to import; skipped ones never are.
    pub on: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RmSkip {
    /// A place of this game already syncs this folder.
    Added,
    /// The folder is gone.
    Missing,
}

/// What Import from Rojo Manager would do to the current game.
#[derive(Clone, Debug, PartialEq)]
pub struct RmPlan {
    pub offers: Vec<RmOffer>,
    /// The game has no live experience yet, so it takes this one, the first linked place's.
    pub live: Option<u64>,
}

/// What importing Rojo Manager's `config` (its config.json) into `workspace` would add, leaving
/// out the folders in `added` (every place's, in any game). A linked place goes to the experience
/// of this game it belongs to (live or test); with no live experience yet, the first one becomes
/// it. Places of other games come without their place.
pub fn rm_plan(config: &[u8], workspace: &Workspace, added: &[&Path]) -> Result<RmPlan, String> {
    let config: RmConfig =
        serde_json::from_slice(config).map_err(|e| format!("Could not read Rojo Manager's settings: {e}"))?;
    let universe = |env| workspace.experience(env).map(|e| e.universe_id);
    let (mut live, test) = (universe(Env::Live), universe(Env::Test));
    let mut new_live = None;
    let mut names: Vec<String> = workspace.places.iter().map(|p| p.name.clone()).collect();
    let mut offers = Vec::new();
    for project in config.projects.into_iter().filter(|p| p.lane.is_none()) {
        let linked = match project.place {
            Some(RmPlace::Published { place_id, universe_id }) => Some((place_id, universe_id)),
            _ => None,
        };
        let skip = if added.iter().any(|folder| same_folder(folder, &project.path)) {
            Some(RmSkip::Added)
        } else if !project.path.is_dir() {
            Some(RmSkip::Missing)
        } else {
            None
        };
        let mut ids = PlaceIds::default();
        if let Some((place, universe)) = linked.filter(|_| skip.is_none()) {
            if live.is_none() && test != Some(universe) {
                (live, new_live) = (Some(universe), Some(universe));
            }
            if live == Some(universe) {
                ids.live = Some(place);
            } else if test == Some(universe) {
                ids.test = Some(place);
            }
        }
        let name = match skip {
            Some(_) => project.name,
            None => unique(&project.name, &names),
        };
        names.push(name.clone());
        let project_file = project.project_file;
        offers.push(RmOffer { name, folder: project.path, project_file, linked, ids, skip, on: skip.is_none() });
    }
    Ok(RmPlan { offers, live: new_live })
}

/// `name`, or "name 2", "name 3"... when `taken` has it.
fn unique(name: &str, taken: &[String]) -> String {
    let free = |candidate: &String| !taken.iter().any(|t| t.eq_ignore_ascii_case(candidate));
    std::iter::once(name.to_string()).chain((2..).map(|n| format!("{name} {n}"))).find(free).unwrap_or_default()
}

/// Whether two paths name the same folder, as Windows compares them.
fn same_folder(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    key(a) == key(b)
}

/// The Import from Rojo Manager dialog: every project it would bring, ticked, those already here
/// or gone marked and left out.
pub struct RmForm {
    pub plan: RmPlan,
}

impl Hangar {
    /// Opens Import from Rojo Manager on what its config would bring to this game. A config that
    /// can't be read goes to the banner.
    pub fn open_rojo_manager(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = rojo_manager_config()
            .ok_or_else(|| "Rojo Manager's settings are gone.".to_string())
            .and_then(|file| std::fs::read(file).map_err(|e| format!("Could not read Rojo Manager's settings: {e}")))
            .and_then(|config| {
                let added: Vec<&Path> =
                    self.account.workspaces.iter().flat_map(|w| &w.places).map(|p| p.folder.as_path()).collect();
                rm_plan(&config, self.workspace(), &added)
            });
        match read {
            Ok(plan) => self.show(Overlay::RojoManager(RmForm { plan }), None, window, cx),
            Err(problem) => self.show_notice(problem),
        }
    }

    /// Adds the ticked projects as places, and the live experience the plan gives the game.
    pub fn import_rojo_manager(&mut self, form: &RmForm, cx: &mut Context<Self>) -> Result<(), Problem> {
        let picked: Vec<&RmOffer> = form.plan.offers.iter().filter(|o| o.on && o.skip.is_none()).collect();
        if picked.is_empty() {
            return Err((Field::Form, "Tick a project to import."));
        }
        let workspace = self.workspace_id();
        if let Some(live) = form
            .plan
            .live
            .filter(|live| picked.iter().any(|o| o.ids.live.is_some() && o.linked.is_some_and(|l| l.1 == *live)))
        {
            let w = self.workspace();
            let (name, test, folder) =
                (w.name.clone(), w.experience(Env::Test).map(|e| e.universe_id), w.folder.clone());
            self.run(Command::SaveWorkspace { workspace: Some(workspace), name, live: Some(live), test, folder });
        }
        for offer in &picked {
            let (name, ids, folder) = (offer.name.clone(), offer.ids, offer.folder.clone());
            self.run(self.settings.new_places.add(workspace, name, ids, folder, None));
        }
        let count = picked.len();
        self.link
            .send(&crate::ipc::ToHost::Track { event: crate::telemetry::Usage::RojoManagerImported { places: count } });
        self.toast(if count == 1 { "1 place imported".into() } else { format!("{count} places imported") }, cx);
        Ok(())
    }

    /// The dialog's body: one row per project, ticked to import.
    pub fn rm_dialog(&self, form: &RmForm, cx: &mut Context<Self>) -> AnyElement {
        let game = self.workspace().folder.clone();
        let rows = form.plan.offers.iter().enumerate().map(|(i, offer)| {
            let place = match (offer.linked, offer.ids) {
                (None, _) => "No place".to_string(),
                (Some((place, _)), PlaceIds { live: Some(_), .. }) => format!("live {place}"),
                (Some((place, _)), PlaceIds { test: Some(_), .. }) => format!("test {place}"),
                (Some((place, _)), _) => format!("place {place}"),
            };
            let other_game = offer.skip.is_none() && offer.linked.is_some() && offer.ids == PlaceIds::default();
            let mark = match offer.skip {
                Some(RmSkip::Added) => Some(tag("Added").into_any_element()),
                Some(RmSkip::Missing) => Some(tag("Folder missing").into_any_element()),
                None if other_game => Some(
                    tag("Other game")
                        .id(eid("rm-other", i))
                        .tooltip(tip_text(format!(
                            "Experience {} is not this game's, so it comes without its place",
                            offer.linked.map_or(0, |l| l.1)
                        )))
                        .into_any_element(),
                ),
                None if offer.ids.live.is_some() && self.settings.new_places.protected => Some(
                    tag("Protected")
                        .id(eid("rm-protected", i))
                        .tooltip(tip(
                            "A live place: files never reach its Studio until you turn Protected off in its menu",
                        ))
                        .into_any_element(),
                ),
                None => None,
            };
            let skipped = offer.skip.is_some();
            let file = offer.folder.join(&offer.project_file);
            choice_row(eid("rm-project", i))
                .h_auto()
                .py(px(6.))
                .when(!skipped, |row| {
                    row.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Overlay::RojoManager(form)) = &mut this.overlay
                            && let Some(offer) = form.plan.offers.get_mut(i)
                        {
                            offer.on = !offer.on;
                            cx.notify();
                        }
                    }))
                })
                .child(check(offer.on))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_color(rgb(if skipped { c().faint } else { c().text }))
                                .child(offer.name.clone()),
                        )
                        .child(
                            mono(crate::places::short_path(game.as_deref(), &file))
                                .id(eid("rm-path", i))
                                .truncate()
                                .text_size(TEXT_SM)
                                .text_color(rgb(c().faint))
                                .tooltip(tip_text(file.display().to_string())),
                        ),
                )
                .child(mono(place).flex_shrink_0().text_size(TEXT_SM).text_color(rgb(c().muted)))
                .children(mark)
        });
        let total = form.plan.offers.len();
        let on = form.plan.offers.iter().filter(|o| o.on).count();
        let body =
            div().flex().flex_col().child(section("Projects", Some(format!("{on} of {total}")))).child(if total == 0 {
                meta("Rojo Manager has no projects.").pb(px(12.)).into_any_element()
            } else {
                let list = div().id("rm-list").flex().flex_col().max_h(px(360.)).overflow_y_scroll();
                list.pb(px(12.)).children(rows).into_any_element()
            });
        let tool = self.settings.new_places.sync.label();
        let description = match form.plan.live {
            Some(live) => format!(
                "Each ticked project becomes a place synced by {tool}. This game takes experience {live} as its live one."
            ),
            None => format!("Each ticked project becomes a place synced by {tool}. Rojo Manager is left as it is."),
        };
        let submit = if on == 1 { "Import 1 place".to_string() } else { format!("Import {on} places") };
        self.dialog(Dialog::new("Import from Rojo Manager", submit).describe(description).width(DEFAULT).body(body), cx)
    }
}

#[cfg(test)]
mod rm_tests {
    use std::path::Path;

    use hangar_core::{Place, PlaceIds, SyncMode, Workspace};

    // Not `super::*`: gpui's `test` attribute would replace the standard one.
    use super::{RmSkip, rm_plan};

    /// A Rojo Manager config with fake names and IDs, its folders in `dir`.
    fn config(dir: &Path) -> Vec<u8> {
        let project = |name: &str, place: &str, more: &str| {
            let path = serde_json::to_string(&dir.join(name)).unwrap();
            format!(
                r#"{{"name":"{name}","path":{path},"projectFile":"default.project.json","port":34872,"autostart":false,"place":{place}{more}}}"#
            )
        };
        let projects = [
            project("Lobby", r#"{"placeId":123456,"universeId":111}"#, ""),
            project("Arena", r#"{"placeId":234567,"universeId":222}"#, ""),
            project("Sandbox", r#"{"file":"Sandbox-1a2b3c4d.rbxl"}"#, ""),
            project("Gone", "null", ""),
            project("Shop", r#"{"placeId":345678,"universeId":111}"#, ""),
            project("Lobby-lane", "null", r#","lane":{"parent":"Lobby"}"#),
        ];
        format!(r#"{{"projects":[{}],"settings":{{"tray":true}}}}"#, projects.join(",")).into_bytes()
    }

    #[test]
    fn rojo_manager_projects_become_places_of_this_game() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["Lobby", "Arena", "Sandbox", "Shop", "Lobby-lane"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let game = r#"{"id":1,"name":"MyGame","experiences":[{"universe_id":999,"env":"test"}]}"#;
        let mut workspace: Workspace = serde_json::from_str(game).unwrap();
        // Shop is a place already; a place named Sandbox elsewhere makes the new one Sandbox 2.
        let shop = Place::new("Shop".into(), PlaceIds::default(), dir.path().join("Shop"), SyncMode::Hangar);
        let other = Place::new("Sandbox".into(), PlaceIds::default(), dir.path().join("elsewhere"), SyncMode::Hangar);
        workspace.places = vec![shop, other];

        let added: Vec<&Path> = workspace.places.iter().map(|p| p.folder.as_path()).collect();
        let plan = rm_plan(&config(dir.path()), &workspace, &added).unwrap();
        let got: Vec<_> = plan.offers.iter().map(|o| (o.name.as_str(), o.ids.live, o.ids.test, o.skip, o.on)).collect();
        assert_eq!(
            got,
            [
                ("Lobby", Some(123456), None, None, true),
                // Another game's place comes without it.
                ("Arena", None, None, None, true),
                ("Sandbox 2", None, None, None, true),
                ("Gone", None, None, Some(RmSkip::Missing), false),
                ("Shop", None, None, Some(RmSkip::Added), false),
            ],
            "lanes are left out"
        );
        assert_eq!(plan.live, Some(111), "the game had no live experience, so Lobby's becomes it");
        assert_eq!(plan.offers[1].linked, Some((234567, 222)));
    }
}
