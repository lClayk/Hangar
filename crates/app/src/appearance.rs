//! The theme picker in Settings > Appearance: a tile per theme, grouped by what it draws, each a
//! small window in that theme's look. Tiles draw from gradients and thumbnails, never the full
//! pictures. The user's own pictures come last, with a tile that adds more.

use gpui_kit::*;
use hangar_core::{Choice, ColorMode, Command, Theme};

use crate::backdrop;
use crate::forms::Confirm;
use crate::theme::rgb;
use crate::theme::*;
use crate::tips::Tipped;
use crate::ui::*;
use crate::view::{Hangar, eid};

const TILE: (f32, f32) = (152., 86.);

/// The theme groups, each a heading over a row of tiles.
pub fn themes(view: &Hangar, cx: &mut Context<Hangar>) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for name in ["Solid", "Gradient", "Halftone"] {
        let mut row = div().flex().flex_wrap().gap(px(14.));
        for &theme in Theme::ALL.iter().filter(|&&theme| group(theme) == name) {
            row = row.child(tile(view, theme, cx));
        }
        let heading = h2(name);
        // Solid and gradient themes come in dark and light; the switch sits after the first heading.
        let heading = match name {
            "Solid" => heading.flex().items_center().gap(px(12.)).child(mode_switch(view, cx)),
            _ => heading,
        };
        out.push(heading.into_any_element());
        out.push(row.into_any_element());
    }
    let pictures = (0..view.settings.pictures.len()).map(|index| picture_tile(view, index, cx)).collect::<Vec<_>>();
    out.push(h2("Custom").into_any_element());
    out.push(div().flex().flex_wrap().gap(px(14.)).children(pictures).child(add_tile(cx)).into_any_element());
    out
}

/// The Dark/Light/System switch for solid and gradient themes: a moon, a sun and a monitor, the
/// picked one raised.
fn mode_switch(view: &Hangar, cx: &mut Context<Hangar>) -> impl IntoElement {
    const KEY: &str = "color-mode";
    let on = ColorMode::ALL.iter().position(|&mode| mode == view.settings.mode);
    let items = ColorMode::ALL.iter().enumerate().map(|(index, &mode)| {
        let glyph = match mode {
            ColorMode::Dark => "moon",
            ColorMode::Light => "sun",
            ColorMode::System => "monitor",
        };
        let color = if on == Some(index) { c().title } else { c().muted };
        segment(eid(KEY, index), "", on == Some(index))
            .min_w(px(28.))
            .px(px(6.))
            .child(icon(glyph, 14., color))
            .tip(tip(mode.label()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.slide_from(KEY, on);
                this.update_settings(|s| s.mode = mode, cx)
            }))
    });
    segmented(KEY, items, on, view.slid(KEY))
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
        Look::Halftone(_) => "Halftone",
        Look::Custom => "Custom",
    }
}

/// One theme: its preview with a small window drawn over it, and its name. Clicking picks it.
fn tile(view: &Hangar, theme: Theme, cx: &mut Context<Hangar>) -> AnyElement {
    let on = view.settings.theme == theme;
    let preview = match look(theme) {
        // A solid theme's own panel, dark or light as picked; over a backdrop, a dark translucent one.
        Look::Solid(modes) => {
            let p = modes[shade(view.settings.mode, cx)];
            preview(div().size_full().bg(rgb(p.frame))).child(mini_window(rgb(p.panel), rgb(p.border_2), p.title))
        }
        Look::Gradient(stops) => {
            let window = match shade(view.settings.mode, cx) {
                1 => mini_window(rgb(alpha(0xffffff, 0.6)), rgb(alpha(0x000000, 0.12)), 0x121212),
                _ => over_backdrop(),
            };
            preview(backdrop::gradient(stops).absolute().inset_0()).child(window)
        }
        Look::Halftone(name) => {
            let thumb = backdrop::thumb(backdrop::Thumb::Builtin(name), cx);
            preview(div().absolute().inset_0().children(thumb.map(cover))).child(over_backdrop())
        }
        Look::Custom => preview(div()),
    };
    let group = SharedString::from(format!("theme-{}", theme as usize));
    div()
        .id(eid("theme", theme as usize))
        .group(group.clone())
        .flex()
        .flex_col()
        .gap(px(8.))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| this.update_settings(|s| s.theme = theme, cx)))
        .child(ring(on, group.clone(), preview))
        .child(
            div()
                .px(px(3.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(if on { c().title } else { c().nav }))
                .group_hover(group, |s| s.text_color(rgb(c().title)))
                .child(theme.label()),
        )
        .into_any_element()
}

/// One of the user's pictures. Clicking shows it; hovering offers to remove it.
fn picture_tile(view: &Hangar, index: usize, cx: &mut Context<Hangar>) -> AnyElement {
    let name = view.settings.pictures[index].clone();
    let on = view.settings.theme == Theme::Custom && view.settings.background.as_ref() == Some(&name);
    let thumb = backdrop::thumb(backdrop::Thumb::Saved(name.to_string()), cx);
    let group = SharedString::from(format!("picture-{index}"));
    let remove = div()
        .absolute()
        .top(px(7.))
        .right(px(7.))
        .rounded(px(6.))
        .bg(rgb(alpha(0x000000, 0.7)))
        .invisible()
        .group_hover(group.clone(), |s| s.visible())
        .child(icon_button(eid("remove-picture", index), "trash", "Remove picture").on_click(cx.listener(
            move |this, _, window, cx| {
                // Not a click on the picture under it.
                cx.stop_propagation();
                this.confirm(Confirm::RemovePicture(index), window, cx);
            },
        )));
    let preview = preview(div().absolute().inset_0().children(thumb.map(cover))).child(over_backdrop());
    div()
        .id(eid("picture", index))
        .group(group.clone())
        .relative()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            let name = name.clone();
            this.update_settings(|s| (s.theme, s.background) = (Theme::Custom, Some(name)), cx)
        }))
        .child(ring(on, group, preview))
        .child(remove)
        .into_any_element()
}

/// Asks for pictures to add.
fn add_tile(cx: &mut Context<Hangar>) -> AnyElement {
    let plus = div()
        .size_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .items_center()
        .justify_center()
        .bg(rgb(c().card))
        .text_color(rgb(c().nav))
        .child(icon("plus", 16., c().muted))
        .child("Add");
    div()
        .id("add-pictures")
        .group("add-pictures")
        .cursor_pointer()
        .on_click(cx.listener(|this, _, window, cx| this.add_pictures(window, cx)))
        .child(ring(false, "add-pictures".into(), preview(plus)))
        .into_any_element()
}

/// The tile's frame around what it draws.
fn preview(base: impl IntoElement) -> Div {
    div()
        .relative()
        .w(px(TILE.0))
        .h(px(TILE.1))
        .rounded(px(8.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(c().border_2))
        .child(base)
}

/// The small window a tile draws over its theme, its two lines of text in `ink`.
fn mini_window(panel: Rgba, edge: Rgba, ink: u32) -> Div {
    div()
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
        .child(div().w(px(36.)).h(px(3.)).rounded_full().bg(rgb(ink)))
        .child(div().mt(px(6.)).w(px(64.)).h(px(3.)).rounded_full().bg(rgb(alpha(ink, 0.45))))
}

fn over_backdrop() -> Div {
    mini_window(rgb(alpha(0x000000, 0.55)), rgb(alpha(0xffffff, 0.14)), 0xffffff)
}

/// The picked tile's ring sits outside its edge, so the preview never shifts. It shows while the
/// pointer is anywhere on its tile, the hover group `group`, name included.
fn ring(on: bool, group: SharedString, preview: Div) -> Div {
    div()
        .p(px(2.))
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(if on { c().title } else { alpha(0xffffff, 0.) }))
        .group_hover(group, move |s| if on { s } else { s.border_color(rgb(c().edge)) })
        .child(preview)
}

/// A thumbnail covering its tile.
fn cover(source: impl Into<ImageSource>) -> AnyElement {
    img(source).absolute().inset_0().size_full().object_fit(ObjectFit::Cover).into_any_element()
}

impl Hangar {
    /// Asks Windows for pictures, saves a copy of each, and shows the last one.
    fn add_pictures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add pictures".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            // Reading and scaling large photos takes a moment; it happens off the window's thread.
            let imported = cx
                .background_spawn(async move { paths.iter().map(|path| backdrop::import(path)).collect::<Vec<_>>() })
                .await;
            this.update(cx, |this, cx| this.add_imported(imported, cx)).ok();
        })
        .detach();
    }

    fn add_imported(&mut self, imported: Vec<Result<String, String>>, cx: &mut Context<Self>) {
        let mut added = Vec::new();
        for result in imported {
            match result {
                Ok(name) => added.push(name),
                Err(error) => self.show_notice(error),
            }
        }
        let Some(last) = added.last().cloned() else { return cx.notify() };
        self.update_settings(
            |s| {
                s.pictures.extend(added);
                (s.theme, s.background) = (Theme::Custom, Some(last));
            },
            cx,
        );
    }

    /// Asks Windows for a picture and shows it in place of this game's letter.
    pub fn pick_icon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use picture".into()),
        });
        let workspace = self.workspace_id();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(mut paths))) = picked.await else { return };
            let Some(path) = paths.pop() else { return };
            let imported = cx.background_spawn(async move { backdrop::import_icon(&path) }).await;
            this.update(cx, |this, cx| match imported {
                Ok(icon) => this.set_icon(workspace, Some(icon), cx),
                Err(error) => {
                    this.show_notice(error);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Sets a game's icon, None for its letter, and deletes the picture it replaces.
    pub fn set_icon(&mut self, workspace: hangar_core::WorkspaceId, icon: Option<String>, cx: &mut Context<Self>) {
        let old = self.account.workspaces.iter().find(|w| w.id == workspace).and_then(|w| w.icon.clone());
        self.run(Command::SetIcon { workspace, icon });
        if let Some(path) = old.as_deref().and_then(hangar_core::custom_background)
            && let Err(error) = std::fs::remove_file(path)
        {
            eprintln!("Could not delete a replaced game icon: {error}");
        }
        cx.notify();
    }

    /// Deletes Hangar's copy of a picture. The one showing gives way to the default theme.
    pub fn remove_picture(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.settings.pictures.len() {
            return;
        }
        let name = self.settings.pictures[index].clone();
        self.update_settings(
            |s| {
                s.pictures.remove(index);
                if s.background.as_ref() == Some(&name) {
                    s.background = None;
                    if s.theme == Theme::Custom {
                        s.theme = Theme::default();
                    }
                }
            },
            cx,
        );
        if let Some(path) = hangar_core::custom_background(&name)
            && let Err(error) = std::fs::remove_file(path)
        {
            eprintln!("Could not delete a removed picture: {error}");
        }
    }
}
