//! Shared layout for the sync dashboards.
use crate::{
    theme,
    ui::{self, IconName, Tone},
};
use gpui_kit::component::{
    button::{Button, ButtonVariants},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;

pub fn heading(text: impl Into<SharedString>, size: f32) -> Div {
    div().font_family(theme::BODY_FONT).font_weight(FontWeight::BOLD).text_size(px(size)).child(text.into())
}

/// Keep the moving indicator separate so Pause and Cancel remain interactive.
pub fn sync_activity(label: &'static str) -> Button {
    ui::primary_button("sync-activity", label, None)
        .icon(ui::refresh_spinner())
        .loading(true)
        .h(px(42.))
        .px(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
}

pub enum Artwork {
    Catalogue(Option<Arc<RenderImage>>),
    Training(Option<Arc<RenderImage>>, IconName, bool),
    Bucket,
    Models,
}
pub fn hero(
    window: &Window,
    artwork: Artwork,
    eyebrow: &'static str,
    title: String,
    subtitle: String,
    actions: Div,
) -> Div {
    let compact = window.viewport_size().width < px(1190.);
    let narrow = window.viewport_size().width < px(1020.);
    let scale = if compact { 0.74 } else { 1. };
    let spinning = matches!(&artwork, Artwork::Training(_, _, true));
    let (asset, icon, fan) = match artwork {
        Artwork::Catalogue(fan) => ("deckino/catalogue.png", IconName::Sparkles, fan),
        Artwork::Training(fan, icon, _) => ("deckino/catalogue.png", icon, fan),
        Artwork::Bucket => ("deckino/bucket.png", IconName::Cloud, None),
        Artwork::Models => ("deckino/model-sync.png", IconName::Package, None),
    };
    let asset = if narrow { "deckino/catalogue.png" } else { asset };
    let mut art =
        div().absolute().right_0().bottom_0().w(px(1120. * scale)).h(px(260. * scale)).child(img(asset).size_full());
    if let Some(fan) = fan.filter(|_| !narrow) {
        art = art.child(img(fan).absolute().right(px(24. * scale)).bottom_0().w(px(460. * scale)).h(px(250. * scale)));
    }
    v_flex()
        .flex_none()
        .relative()
        .overflow_hidden()
        .justify_center()
        .min_h(px(if compact { 193. } else { 260. }))
        .bg(theme::color(0x211137))
        .border_b_1()
        .border_color(theme::hairline())
        .child(art)
        .child(
            v_flex()
                .relative()
                .ml(px(32.))
                .mr(px(if narrow { 32. } else { 466. * scale }))
                .py(px(16.))
                .gap(px(10.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::lavender())
                        .when(spinning, |el| el.child(ui::refresh_spinner()))
                        .when(!spinning, |el| el.child(ui::icon(icon)))
                        .child(eyebrow),
                )
                .child(heading(title, if compact { 32. } else { 43. }).line_height(px(if compact { 38. } else { 51. })))
                .child(ui::muted(subtitle))
                .child(actions.flex_wrap().gap(px(12.)).mt(px(if compact { 2. } else { 12. }))),
        )
}

pub fn columns(window: &Window, left: Div, right: Div) -> Div {
    let narrow = window.viewport_size().width < px(1160.);
    let row = if narrow { v_flex() } else { h_flex().items_start() };
    row.flex_none()
        .gap(px(32.))
        .px(px(32.))
        .py(px(26.))
        .child(left.min_w_0().gap(px(14.)).when(!narrow, |el| el.w(relative(0.53))).when(narrow, |el| el.w_full()))
        .child(
            right
                .min_w_0()
                .gap(px(10.))
                .border_color(theme::hairline())
                .when(!narrow, |el| el.flex_1().border_l_1().pl(px(32.)))
                .when(narrow, |el| el.w_full().border_t_1().pt(px(22.))),
        )
}
pub fn row() -> Div {
    h_flex().justify_between().gap(px(10.))
}
pub fn line() -> Div {
    div().flex_none().h(px(1.)).bg(theme::hairline())
}
pub fn footer() -> Div {
    row().flex_none().mx(px(32.)).py(px(12.)).border_t_1().border_color(theme::hairline())
}
pub fn link(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: IconName) -> Button {
    Button::new(id).ghost().rounded(px(7.)).text_color(theme::lavender()).icon(ui::icon(icon)).label(label)
}
pub fn notice(tone: Tone, message: impl Into<SharedString>) -> Div {
    let color = ui::tone_color(tone);
    row().flex_none().px(px(14.)).py(px(10.)).rounded(px(10.)).bg(color.opacity(0.1)).text_color(color).child(
        h_flex()
            .min_w_0()
            .gap(px(9.))
            .text_size(px(13.))
            .child(ui::icon(if tone == Tone::Success { IconName::CircleCheck } else { IconName::TriangleAlert }))
            .child(message.into()),
    )
}
pub fn dialog(title: &str, close: Button, content: Div) -> Div {
    v_flex()
        .absolute()
        .inset_0()
        .occlude()
        .items_center()
        .justify_center()
        .bg(theme::color_alpha(0x070411CC))
        .p(px(24.))
        .child(
            v_flex()
                .max_h_full()
                .w_full()
                .max_w(px(760.))
                .p(px(24.))
                .gap(px(16.))
                .rounded(px(16.))
                .bg(theme::color(0x1C1329))
                .border_1()
                .border_color(theme::accent_border())
                .child(row().flex_none().child(heading(title.to_owned(), 25.)).child(close))
                .child(
                    div()
                        .id(SharedString::from(title.to_owned()))
                        .overflow_y_scroll()
                        .min_h_0()
                        .child(content.gap(px(14.))),
                ),
        )
}
pub fn page(id: &'static str) -> Stateful<Div> {
    v_flex().id(id).size_full().overflow_y_scroll().bg(theme::color(0x100B19))
}
