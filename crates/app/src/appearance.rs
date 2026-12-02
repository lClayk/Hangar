//! The theme picker in Settings > Appearance: a tile per theme, grouped by what it draws, each a
//! small window in that theme's look. Tiles draw from gradients and thumbnails, never the full
//! pictures, so the picker decodes nothing large.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use hangar_core::{Choice, Theme};

use crate::backdrop;
use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::{Hangar, eid};

const TILE: (f32, f32) = (152., 86.);

/// The theme groups, each a heading over a row of tiles.
pub fn themes(view: &Hangar, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for (index, name) in ["Solid", "Gradient", "Image", "Custom"].into_iter().enumerate() {
        let mut row = div().flex().flex_wrap().gap(px(14.));
        for &theme in Theme::ALL.iter().filter(|&&theme| group(theme) == name) {
            row = row.child(tile(view, theme, cx));
        }
        if name == "Custom" && view.settings.background.is_some() {
            row = row.child(
                div().h(px(TILE.1)).flex().items_center().child(
                    button("change-background", "Choose another picture", Tone::Secondary, Some("folder"))
                        .on_click(cx.listener(|this, _, window, cx| this.pick_background(window, cx))),
                ),
            );
        }
        out.push(h2(name).when(index == 0, |d| d.mt_0()).into_any_element());
        out.push(row.into_any_element());
    }
    out
}

/// `themes` as tiles in rows, for the setup. Their rings stick out, so the pictures line up.
pub fn picks(view: &Hangar, themes: &[Theme], cx: &mut Context<Hangar>) -> AnyElement {
    let tiles: Vec<_> = themes.iter().map(|&theme| tile(view, theme, cx)).collect();
    div().flex().flex_wrap().gap(px(14.)).mx(px(-3.)).children(tiles).into_any_element()
}

fn group(theme: Theme) -> &'static str {
    match look(theme) {
        Look::Solid(_) => "Solid",
        Look::Gradient(_) => "Gradient",
        Look::Image(..) => "Image",
        Look::Custom => "Custom",
    }
}

/// One theme: its preview with a small window drawn over it, and its name. Clicking picks it;
/// Custom without a picture asks for one first.
fn tile(view: &Hangar, theme: Theme, cx: &mut Context<Hangar>) -> AnyElement {
    let on = view.settings.theme == theme;
    let background = view.settings.background.as_deref();
    let empty = theme == Theme::Custom && background.is_none();
    let base = match look(theme) {
        Look::Solid(p) => div().size_full().bg(rgb(p.frame)).into_any_element(),
        Look::Gradient(stops) => backdrop::gradient(stops).absolute().inset_0().into_any_element(),
        Look::Image(name, _) => cover(SharedString::from(format!("backgrounds/thumbs/{name}.jpg"))),
        Look::Custom => match background.and_then(backdrop::custom_thumb) {
            Some(image) => cover(image),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(icon("plus", 16., c().muted))
                .into_any_element(),
        },
    };
    // A solid theme's own panel; over a backdrop, a dark translucent one.
    let (panel, edge) = match look(theme) {
        Look::Solid(p) => (rgb(p.panel), rgb(p.border_2)),
        _ => (rgb(alpha(0x000000, 0.55)), rgb(alpha(0xffffff, 0.14))),
    };
    let window = div()
        .absolute()
        .top(px(14.))
        .left(px(34.))
        .right_0()
        .bottom_0()
        .rounded_tl(px(5.))
        .border_l_1()
        .border_t_1()
        .border_color(edge)
        .bg(panel)
        .p(px(8.))
        .child(div().w(px(36.)).h(px(3.)).rounded_full().bg(rgb(0xffffff)))
        .child(div().mt(px(6.)).w(px(64.)).h(px(3.)).rounded_full().bg(rgb(alpha(0xffffff, 0.45))));
    let preview = div()
        .relative()
        .w(px(TILE.0))
        .h(px(TILE.1))
        .rounded(px(8.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(c().border_2))
        .when(empty, |d| d.bg(rgb(c().card)))
        .child(base)
        .when(!empty, |d| d.child(window));
    let label = if empty { "Choose a picture" } else { theme.label() };
    div()
        .id(eid("theme", theme as usize))
        .flex()
        .flex_col()
        .gap(px(8.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| match empty {
            true => this.pick_background(window, cx),
            false => this.update_settings(|s| s.theme = theme, cx),
        }))
        // The picked tile's ring sits outside its edge, so the preview never shifts.
        .child(
            div()
                .p(px(2.))
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(if on { c().title } else { alpha(0xffffff, 0.) }))
                .hover(|s| if on { s } else { s.border_color(rgb(c().edge)) })
                .child(preview),
        )
        .child(
            div()
                .px(px(3.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { c().title } else { c().nav }))
                .child(label),
        )
        .into_any_element()
}

/// A thumbnail covering its tile.
fn cover(source: impl Into<ImageSource>) -> AnyElement {
    img(source).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).into_any_element()
}

impl Hangar {
    /// Asks Windows for a picture and makes it the custom background.
    pub fn pick_background(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use picture".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = picked.await else { return };
            let Some(path) = paths.pop() else { return };
            // Reading and scaling a large photo takes a moment; it happens off the window's thread.
            let imported = cx.background_spawn(async move { backdrop::import(&path) }).await;
            this.update(cx, |this, cx| this.use_background(imported, cx)).ok();
        })
        .detach();
    }

    fn use_background(&mut self, imported: Result<String, String>, cx: &mut Context<Self>) {
        match imported {
            Ok(name) => {
                // Applied here, as the file name may be the one already saved.
                self.settings.theme = Theme::Custom;
                self.settings.background = Some(name);
                apply(&self.settings, cx);
                self.update_settings(|_| {}, cx);
            }
            Err(error) => self.toast(error, cx),
        }
    }
}
