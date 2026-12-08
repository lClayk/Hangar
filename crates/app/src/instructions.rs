//! A game's instruction files (AGENTS.md, CLAUDE.md), each edited in place on its own page, like a
//! skill: the text fills the page, every edit is written a moment after typing stops, and a change
//! made outside Hangar shows once the window comes back to the front.

use std::path::PathBuf;

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::*;
use hangar_core::instructions::{self, Instructions, Listed};

use crate::agent::prop_row;
use crate::forms::SETTLE;
use crate::overview::link;
use crate::pages::{bar, bar_title, crumb, crumb_sep, page, save_state};
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, Page, SkillSave, eid};

/// The open instruction file's field, made while its page shows (`sync_instructions_editor`).
pub struct InstructionsEditor {
    path: PathBuf,
    crlf: bool,
    area: Entity<TextareaState>,
    /// What the field holds, as of its last edit.
    text: String,
    /// What the file held when last read or written, to tell an outside change from ours.
    written: String,
    /// The pending write, a short while after the last edit.
    write: Option<Task<()>>,
    _change: Subscription,
}

impl Hangar {
    /// Makes the instruction file's field when its page opens, and drops it once it closes or
    /// shows another file.
    pub fn sync_instructions_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = match (self.page, self.workspace().folder.as_deref()) {
            (Page::Instructions(file), Some(folder)) => file.path(folder),
            _ => {
                self.flush_instructions();
                self.instructions_editor = None;
                return;
            }
        };
        if self.instructions_editor.as_ref().is_some_and(|editor| editor.path == path) {
            return;
        }
        self.flush_instructions();
        self.skill_save = None;
        let (text, crlf) = instructions::read(&path).unwrap_or_else(|error| {
            self.show_notice(format!("Could not read {}: {error}", path.display()));
            (String::new(), false)
        });
        let area = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Write what every agent should know about this game, in markdown")
                .default_value(text.clone())
        });
        let change = cx.subscribe(&area, |this, area: Entity<TextareaState>, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = area.read(cx).value().to_string();
                this.write_instructions_soon(text, cx);
            }
        });
        window.focus(&area.focus_handle(cx), cx);
        self.instructions_editor = Some(InstructionsEditor {
            path,
            crlf,
            area,
            text: text.clone(),
            written: text,
            write: None,
            _change: change,
        });
    }

    /// Writes the open file `SETTLE` after the last edit; each edit restarts the wait.
    fn write_instructions_soon(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.instructions_editor else { return };
        editor.text = text;
        editor.write = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            this.update(cx, |this, cx| {
                this.flush_instructions();
                cx.notify();
            })
            .ok();
        }));
        self.set_skill_save(SkillSave::Pending);
        cx.notify();
    }

    /// Writes the open file now if an edit is waiting: before its page closes, and when the
    /// window loses focus or closes.
    pub fn flush_instructions(&mut self) {
        let Some(editor) = &mut self.instructions_editor else { return };
        if editor.write.take().is_none() {
            return;
        }
        match instructions::write(&editor.path, &editor.text, editor.crlf) {
            Ok(()) => {
                editor.written = editor.text.clone();
                self.set_skill_save(SkillSave::Saved);
                self.read_disk();
            }
            Err(error) => {
                let message = format!("Could not write {}: {error}", editor.path.display());
                self.set_skill_save(SkillSave::Failed(error.to_string()));
                self.show_notice(message);
            }
        }
    }

    /// Reads the open file again when the window comes back to the front: a change made outside
    /// Hangar replaces the field, unless an edit here waits to be written.
    pub fn reload_instructions(&mut self) {
        let Some(editor) = &self.instructions_editor else { return };
        if editor.write.is_some() {
            return;
        }
        if instructions::read(&editor.path).is_ok_and(|(text, _)| text != editor.written) {
            self.instructions_editor = None;
        }
    }
}

/// The Skills page's rows for the game's instruction files (`DiskReads::instructions`).
pub fn rows(view: &Hangar, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    (view.disk.instructions.iter().enumerate())
        .map(|(index, listed)| {
            let Listed { file, size } = *listed;
            let size = match size {
                Some(bytes) => meta(format!("~{} tokens", bytes.div_ceil(4))),
                None => meta("Not written yet").text_color(rgb(c().faint)),
            };
            link_row(eid("instructions", index))
                .on_click(cx.listener(move |this, _, _, cx| this.go(Page::Instructions(file), cx)))
                .child(icon("file", 14., c().muted))
                .child(row_title(file.file()).flex_shrink_0())
                .child(meta(file.readers()).flex_1().min_w_0().truncate())
                .child(size.flex_shrink_0())
                .into_any_element()
        })
        .collect()
}

/// An instruction file as a document beside its properties, like a skill's page.
pub fn render(view: &Hangar, file: Instructions, cx: &mut Context<Hangar>) -> AnyElement {
    let path = view.workspace().folder.as_deref().map(|folder| file.path(folder));
    let written = view.disk.instructions.iter().any(|listed| listed.file == file && listed.size.is_some());
    let open = |tone| button("open-instructions", "Open file", tone, Some("file"));
    let open = match path.clone().filter(|_| written) {
        Some(path) => open(Tone::Secondary).on_click(move |_, _, cx| cx.open_with_system(&path)),
        None => open(Tone::Off).tip(tip("The file is written once it has text")),
    };
    let top = bar()
        .child(icon("book", 16., c().muted))
        .child(crumb("crumb-skills", "Skills").on_click(cx.listener(|this, _, _, cx| this.go(Page::Skills, cx))))
        .child(crumb_sep())
        .child(bar_title(file.file()))
        .child(div().flex_1())
        .child(open);
    let Some(editor) = &view.instructions_editor else {
        return page(top, div());
    };
    let doc = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .pr(px(48.))
        .pt(px(28.))
        .pb(px(24.))
        .child(
            div()
                .h(px(36.))
                .text_size(px(24.))
                .line_height(px(32.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(c().title))
                .child(file.file()),
        )
        .child(div().text_size(px(14.)).line_height(px(22.)).text_color(rgb(c().muted)).child(file.readers()))
        .child(div().h(px(1.)).my(px(16.)).bg(rgb(c().divider)))
        .child(
            div().flex_1().min_h_0().mx(px(-10.)).child(
                Textarea::new(&editor.area)
                    .appearance(false)
                    .h(relative(1.))
                    .text_size(px(14.))
                    .line_height(px(24.))
                    .text_color(rgb(c().text)),
            ),
        );
    let size = editor.text.len().div_ceil(4);
    let file_link = match path.filter(|_| written) {
        Some(path) => link("instructions-file", file.file())
            .font_family(MONO)
            .text_size(TEXT_SM)
            .font_weight(FontWeight::NORMAL)
            .text_color(rgb(c().text))
            .tip(tip("Open the file"))
            .on_click(move |_, _, cx| cx.open_with_system(&path))
            .into_any_element(),
        None => meta("Written once it has text").text_color(rgb(c().faint)).into_any_element(),
    };
    let panel = div()
        .w(px(300.))
        .flex_shrink_0()
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(rgb(c().border))
        .pl(px(24.))
        .pr(px(16.))
        .pt(px(24.))
        .pb(px(16.))
        .child(prop_row("File", file_link))
        .child(prop_row(
            "Size",
            meta(format!("~{size} tokens")).text_color(rgb(c().text)).font_weight(FontWeight::NORMAL),
        ))
        .child(prop_row("Changes", save_state(view, !written)));
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(top)
        .child(
            div()
                .flex()
                .flex_1()
                .min_h_0()
                .justify_center()
                .pl(px(48.))
                .child(div().flex().w_full().max_w(px(720. + 48. + 300.)).h_full().child(doc).child(panel)),
        )
        .into_any_element()
}
