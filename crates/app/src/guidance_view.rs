//! Settings > Advanced: the guidance agents read when they connect, a block each, rewritable.
//! A block saves when its field loses focus, the page changes or the window leaves or closes;
//! Hangar's own text drops the rewrite. When a newer Hangar changed a block the user rewrote, the
//! block says so with what Hangar changed, and the user's text stays in use until they keep it or
//! take Hangar's.

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::*;
use hangar_core::guidance::{self, Block};
use hangar_core::skills;

use crate::agent::diff_lines;
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, Page, Section, eid};

/// A field per guidance block, made while Settings > Advanced shows (`sync_guidance_editor`).
pub struct GuidanceEditor {
    areas: Vec<(Block, Entity<TextareaState>)>,
    _events: Vec<Subscription>,
}

impl Hangar {
    /// Makes the guidance fields while Settings > Advanced shows, and drops them otherwise.
    pub fn sync_guidance_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Settings(Section::Advanced) {
            // Its fields go with the page, so what they hold saves first: Escape or a click
            // elsewhere leaves without a blur.
            self.flush_guidance(cx);
            self.guidance_editor = None;
            return;
        }
        if self.guidance_editor.is_some() {
            return;
        }
        let (mut areas, mut events) = (Vec::new(), Vec::new());
        for block in Block::ALL {
            let text = guidance::text(&self.settings.guidance, block).to_string();
            let area = cx.new(|cx| TextareaState::new(window, cx).default_value(text));
            events.push(cx.subscribe_in(&area, window, move |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Blur) {
                    this.save_guidance(block, cx);
                }
            }));
            areas.push((block, area));
        }
        self.guidance_editor = Some(GuidanceEditor { areas, _events: events });
    }

    /// Saves every guidance field that differs from what agents read now.
    pub fn flush_guidance(&mut self, cx: &mut Context<Self>) {
        if self.guidance_editor.is_some() {
            for block in Block::ALL {
                self.save_guidance(block, cx);
            }
        }
    }

    fn guidance_area(&self, block: Block) -> Option<&Entity<TextareaState>> {
        let editor = self.guidance_editor.as_ref()?;
        editor.areas.iter().find(|(b, _)| *b == block).map(|(_, area)| area)
    }

    /// Saves `block`'s field when it differs from what agents read now.
    fn save_guidance(&mut self, block: Block, cx: &mut Context<Self>) {
        let Some(area) = self.guidance_area(block) else { return };
        let text = area.read(cx).value().to_string();
        if text.trim() == guidance::text(&self.settings.guidance, block) {
            return;
        }
        self.update_settings(|s| guidance::rewrite(&mut s.guidance, block, &text), cx);
    }

    /// Back to Hangar's text: Reset, or Use Hangar's on an outdated rewrite.
    fn reset_guidance(&mut self, block: Block, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(area) = self.guidance_area(block).cloned() {
            area.update(cx, |state, cx| state.set_value(block.default_text(), window, cx));
        }
        self.update_settings(|s| _ = s.guidance.remove(&block), cx);
    }

    /// Keeps the user's rewrite over Hangar's changed text, so it stops asking.
    fn keep_guidance(&mut self, block: Block, cx: &mut Context<Self>) {
        self.update_settings(
            |s| {
                if let Some(custom) = s.guidance.get_mut(&block) {
                    custom.base = block.default_text().to_string();
                }
            },
            cx,
        );
    }
}

/// The section's content: what it is, then a block each.
pub fn section(view: &Hangar, cx: &mut Context<Hangar>) -> Div {
    let note = div().flex().items_start().gap(px(8.)).child(icon("status-alert", 14., c().yellow).mt(px(3.))).child(
        div().flex_1().min_w_0().line_height(px(20.)).text_color(rgb(c().text)).child(
            "Advanced. Agents read this when they connect, around what Hangar tells them about the game. \
             A change reaches agents that connect after it.",
        ),
    );
    let blocks = Block::ALL.into_iter().enumerate().map(|(index, block)| block_view(view, index, block, cx));
    div().child(h2("Agent guidance").mt_0()).child(note).children(blocks)
}

/// One block: its name, who reads it, Reset once rewritten, what Hangar changed when that is
/// outdated, and its field.
fn block_view(view: &Hangar, index: usize, block: Block, cx: &mut Context<Hangar>) -> Div {
    let custom = view.settings.guidance.get(&block);
    let reset = custom.map(|_| {
        button_sm(eid("guidance-reset", index), "Reset", Tone::Ghost)
            .on_click(cx.listener(move |this, _, window, cx| this.reset_guidance(block, window, cx)))
    });
    let head = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(div().font_weight(FontWeight::MEDIUM).text_color(rgb(c().title)).child(block.label()))
        .child(meta(block.when()).flex_1().min_w_0().truncate())
        .children(custom.map(|_| tag("Edited")))
        .children(reset);
    let outdated = custom.filter(|custom| custom.outdated(block)).map(|custom| {
        let diff = skills::diff(&custom.base, block.default_text());
        div()
            .mt(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(c().divider))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(icon("status-alert", 14., c().yellow))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(c().text))
                            .child("Hangar changed its text since you edited this. Yours stays in use until you pick."),
                    )
                    .child(
                        button_sm(eid("guidance-take", index), "Use Hangar's", Tone::Secondary)
                            .on_click(cx.listener(move |this, _, window, cx| this.reset_guidance(block, window, cx))),
                    )
                    .child(
                        button_sm(eid("guidance-keep", index), "Keep mine", Tone::Secondary)
                            .on_click(cx.listener(move |this, _, _, cx| this.keep_guidance(block, cx))),
                    ),
            )
            .child(diff_lines(&diff))
    });
    // Tall enough for Hangar's text without scrolling, roughly: 105 characters a line.
    let text = guidance::text(&view.settings.guidance, block);
    let lines = text.lines().map(|line| line.len() / 105 + 1).sum::<usize>().clamp(2, 16);
    let field = view.guidance_area(block).map(|area| {
        div().mt(px(8.)).px(px(10.)).py(px(6.)).rounded(px(6.)).bg(rgba(c().well)).child(
            Textarea::new(area)
                .appearance(false)
                .h(px(lines as f32 * 20. + 8.))
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(rgb(c().text)),
        )
    });
    div().mt(px(24.)).child(head).children(outdated).children(field)
}
