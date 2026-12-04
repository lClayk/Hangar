//! New workspace and Edit workspace, from the Workspaces switcher: a name and the games in it. A
//! workspace is only the name its games share (`Workspace::group`), so saving sets each game's,
//! and unticking every game of one removes it.

use gpui_kit::component::input::InputState;
use gpui_kit::*;
use hangar_core::{Command, WorkspaceId};

use crate::forms::{Dialog, Field, Overlay, Problem, choice_row, section};
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Picked, eid, game_mark};

/// The workspace form's state.
pub struct GroupForm {
    /// The workspace being edited; None for a new one.
    was: Option<String>,
    name: Entity<InputState>,
    /// Every game, in the account's order, and whether it is ticked to be in the workspace.
    games: Vec<(WorkspaceId, bool)>,
}

impl GroupForm {
    /// Its one field, for `Hangar::focus_on_button`.
    pub fn name(&self) -> &Entity<InputState> {
        &self.name
    }
}

impl Hangar {
    /// Opens Edit workspace for `was`, its games ticked, or with None New workspace, the current
    /// game ticked.
    pub fn open_group(&mut self, was: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let games = (self.account.workspaces.iter().enumerate())
            .map(|(w, game)| {
                let on = match &was {
                    Some(name) => game.group.as_ref() == Some(name),
                    None => w == self.current,
                };
                (game.id, on)
            })
            .collect();
        let value = was.clone().unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Simulators").default_value(value));
        let focus = name.focus_handle(cx);
        self.show(Overlay::Group(GroupForm { was, name, games }), Some(focus), window, cx);
    }

    /// The workspace form: its name, then every game to tick, each naming the workspace it would
    /// leave.
    pub fn group_dialog(&self, form: &GroupForm, cx: &mut Context<Self>) -> AnyElement {
        let ticked = form.games.iter().filter(|(_, on)| *on).count();
        let rows = form.games.iter().enumerate().filter_map(|(i, (id, on))| {
            let game = self.account.workspaces.iter().find(|w| w.id == *id)?;
            let elsewhere = game.group.clone().filter(|g| Some(g) != form.was.as_ref());
            Some(
                choice_row(eid("group-game", i))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Overlay::Group(form)) = &mut this.overlay
                            && let Some(game) = form.games.get_mut(i)
                        {
                            game.1 = !game.1;
                            cx.notify();
                        }
                    }))
                    .child(check(*on))
                    .child(game_mark(&game.name, game.icon.as_deref(), 16.))
                    .child(div().flex_1().min_w_0().truncate().text_color(rgb(c().text)).child(game.name.clone()))
                    .children(elsewhere.map(|group| meta(group).text_color(rgb(c().faint)).truncate())),
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(form_field("Name", field(&form.name), self.note(Field::Name, None)))
            .child(section("Games", Some(format!("{ticked} of {}", form.games.len()))))
            .child(div().id("group-games").max_h(px(320.)).overflow_y_scroll().flex().flex_col().children(rows));
        let (title, submit) = if form.was.is_some() { ("Edit workspace", "Save") } else { ("New workspace", "Create") };
        let dialog = Dialog::new(title, submit).describe("Its games show together: agents, approvals and activity.");
        self.dialog(dialog.body(body), cx)
    }

    /// Saves the workspace form: ticked games join the workspace under its name (moving from any
    /// other), unticked ones leave it, and the switcher picks it, or All games once it is empty.
    pub fn apply_group(&mut self, form: &GroupForm, cx: &mut Context<Self>) -> Result<(), Problem> {
        let name = form.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err((Field::Name, "Give the workspace a name."));
        }
        if form.was.is_none() && !form.games.iter().any(|(_, on)| *on) {
            return Err((Field::Form, "Tick at least one game."));
        }
        for &(id, on) in &form.games {
            let Some(game) = self.account.workspaces.iter().find(|w| w.id == id) else { continue };
            let group = match on {
                true if game.group.as_ref() != Some(&name) => Some(name.clone()),
                false if game.group.is_some() && game.group == form.was => None,
                _ => continue,
            };
            self.run(Command::SetGroup { workspace: id, group });
        }
        // The name as saved: one another workspace has in other letter case takes its spelling.
        let ticked = form.games.iter().find(|(_, on)| *on).map(|(id, _)| *id);
        let saved = ticked.and_then(|id| self.account.workspaces.iter().find(|w| w.id == id)?.group.clone());
        self.pick_workspace(saved.map_or(Picked::All, Picked::Group), cx);
        Ok(())
    }
}
