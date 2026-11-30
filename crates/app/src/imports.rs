//! Skills from GitHub, in the window: Add from GitHub, what update checks found, and the update
//! sheet. The host does the asking (`sources.rs`); the window writes skill files, as it does for
//! every skill edit. Checks are asked for when the Skills pages open, when the window comes to the
//! front, and by Check for updates; the host answers from its last hour when it can.

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::skills::{self, GithubLink, Remote, Update};
use hangar_core::{Skill, SkillKind};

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
    pub fn open_github(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let form = GithubForm { url, offered: Vec::new(), waiting: None, _changes: changes };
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
        let remotes = match result {
            Ok(remotes) => remotes,
            Err(error) => {
                self.form_error = Some((Field::Form, error.into()));
                self.form_error_seq += 1;
                return cx.notify();
            }
        };
        let Some(folder) = self.workspace().folder.clone() else { return };
        let mut added = Vec::new();
        for remote in &remotes {
            let mut skill = remote.to_skill();
            match skills::save(&folder, &mut skill) {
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
        let workspace = &mut self.account.workspaces[self.current];
        let (Some(folder), Some(skill)) = (&workspace.folder, workspace.skills.get_mut(index)) else { return };
        if let Err(error) = skills::save(folder, skill) {
            let message = format!("Could not write skill {}: {error}", skill.name);
            self.show_notice(message);
        }
    }

    /// Takes the update: the new version replaces the skill's name, summary and body, and is
    /// recorded as synced. Local edits it overwrites are kept in `<file>.md.bak` first.
    pub fn take_update(&mut self, update: &SkillUpdate, cx: &mut Context<Self>) -> Result<(), Problem> {
        let index = update.skill;
        let workspace = self.workspace();
        let linked = workspace.skills.get(index).and_then(|s| s.source.as_ref()).map(|s| s.url.as_str());
        if linked != Some(update.remote.url.as_str()) {
            return Err((Field::Form, "The skill changed; check for updates again."));
        }
        self.flush_skill();
        if update.local_edited
            && let Some(folder) = self.workspace().folder.clone()
            && skills::backup(&folder, &self.workspace().skills[index]).is_err()
        {
            return Err((Field::Form, "Could not keep a copy of the local file, so nothing changed."));
        }
        update.remote.apply_to(&mut self.workspace_mut().skills[index]);
        self.write_skill_now(index);
        // The page's fields show the new version.
        if self.skill_editor.as_ref().is_some_and(|e| e.index == index) {
            self.skill_editor = None;
        }
        self.toast(if update.local_edited { "Updated; the old file is in .md.bak" } else { "Skill updated" }, cx);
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
        let dialog = Dialog::new("Add skills from GitHub", "")
            .describe("Hangar keeps each skill's source and says when it changes there.")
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

/// Whether a role skill or general skill, as the Skills list tags it.
pub fn kind_label(skill: &Skill) -> Option<String> {
    match &skill.kind {
        SkillKind::General => None,
        SkillKind::Role(role) if role.is_empty() => Some("No role".into()),
        SkillKind::Role(role) if role.eq_ignore_ascii_case(&skill.name) => None,
        SkillKind::Role(role) => Some(role.clone()),
    }
}
