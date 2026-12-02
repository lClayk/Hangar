//! The first launch's one screen: what Hangar may send, before it sends anything. Shown until
//! answered (`Settings::welcomed`), also once to someone updating from a version without it.

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::theme::rgb;
use crate::theme::*;
use crate::ui::*;
use crate::view::Hangar;
use crate::{backdrop, pages};

const POLICY: &str = "https://github.com/lClayk/Hangar/blob/main/PRIVACY.md";

/// Continue keeps the switches as they stand; Share all turns all three on. Both look the same, so
/// neither answer is the pushed one.
pub fn render(view: &Hangar, window: &mut Window, cx: &mut Context<Hangar>) -> AnyElement {
    let body = div()
        .w(px(600.))
        .flex()
        .flex_col()
        .child(h1("Welcome to Hangar"))
        .child(muted("Choose what Hangar sends. Nothing is sent until you do.").mt(px(6.)).mb(px(20.)))
        .child(card(pages::sharing(view, cx)))
        .child(
            div()
                .mt(px(16.))
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    button("welcome-policy", "Privacy policy", Tone::Ghost, None)
                        .on_click(|_, _, cx| cx.open_url(POLICY)),
                )
                .child(div().flex_1())
                .child(button("welcome-all", "Share all", Tone::Secondary, None).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.update_settings(
                            |s| {
                                (s.count_off, s.usage_data, s.crash_reports) = (false, true, true);
                                s.welcomed = true;
                            },
                            cx,
                        )
                    },
                )))
                .child(
                    button("welcome-continue", "Continue", Tone::Secondary, None)
                        .on_click(cx.listener(|this, _, _, cx| this.update_settings(|s| s.welcomed = true, cx))),
                ),
        )
        .child(meta("You can change this any time in Settings > Privacy.").mt(px(16.)));
    div()
        .id("root")
        .track_focus(&view.focus)
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .bg(rgb(c().frame))
        .font_family(FONT)
        .text_size(TEXT_BASE)
        .text_color(rgb(c().text))
        .children(backdrop::layer(window))
        .child(TitleBar::new().h(px(crate::view::TITLE_BAR)))
        .child(div().flex_1().flex().items_center().justify_center().pb(px(crate::view::TITLE_BAR)).child(body))
        .into_any_element()
}
