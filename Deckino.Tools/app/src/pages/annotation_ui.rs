//! The review desk and queue controls shared by the photo editors.
use crate::{
    events::{self, AppEvents, PhotoRequest},
    theme,
    ui::{self, IconName, Tone},
};
use deckino_core::n0;
use gpui_kit::component::{Disableable, Sizable, button::Button, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

pub fn requested(cx: &mut App, busy: bool) -> Option<PhotoRequest> {
    let request = AppEvents::global(cx).update(cx, |events, _| events.photo_request.take())?;
    if busy {
        events::toast(cx, "The editor is busy. Reopen the photo from Photo Library when it finishes.", Tone::Warning);
        return None;
    }
    Some(request)
}

pub fn unavailable(cx: &mut App) {
    events::toast(
        cx,
        "That photo is no longer in this queue. Check its review status in Photo Library.",
        Tone::Warning,
    );
}

pub fn page(id: &'static str) -> Stateful<Div> {
    v_flex().id(id).size_full().overflow_hidden().bg(theme::color(0x100B19)).relative()
}
pub fn header(title: &'static str, subtitle: String, actions: Div, window: &Window) -> Div {
    let compact = window.viewport_size().height < px(770.);
    let detail = subtitle.clone();
    h_flex()
        .relative()
        .flex_none()
        .overflow_hidden()
        .bg(theme::color(0x211137))
        .border_b_1()
        .border_color(theme::accent_border())
        .child(img("deckino/catalogue.png").absolute().right_0().bottom_0().w(px(1010.)).h(px(235.)))
        .child(
            h_flex()
                .relative()
                .w_full()
                .gap(px(12.))
                .px(px(24.))
                .py(px(if compact { 9. } else { 16. }))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.))
                        .child(
                            super::sync_ui::heading(title, if compact { 27. } else { 34. })
                                .line_height(px(if compact { 30. } else { 39. })),
                        )
                        .child(
                            h_flex()
                                .gap(px(7.))
                                .text_color(theme::lavender())
                                .child(
                                    ui::icon(if title == "Photo Library" { IconName::Image } else { IconName::Cpu })
                                        .small(),
                                )
                                .child(
                                    ui::muted(subtitle)
                                        .text_size(px(12.))
                                        .truncate()
                                        .id("loaded-models")
                                        .tooltip(move |w, cx| Tooltip::new(detail.clone()).build(w, cx)),
                                ),
                        ),
                )
                .child(actions.flex_none().gap(px(8.))),
        )
}

pub fn refresh(busy: bool) -> Button {
    ui::icon_button("refresh-queue", IconName::RefreshCw, "Refresh")
        .when(busy, |el| el.icon(ui::refresh_spinner()))
        .disabled(busy)
}
pub fn options(open: bool) -> Button {
    ui::secondary_button(
        "queue-options",
        if open { "Close queue options" } else { "Queue" },
        Some(IconName::SlidersHorizontal),
    )
}
pub fn toolbar() -> Div {
    h_flex()
        .flex_none()
        .flex_wrap()
        .gap(px(10.))
        .px(px(22.))
        .py(px(8.))
        .bg(theme::surface())
        .border_b_1()
        .border_color(theme::hairline())
}
pub fn workspace() -> Div {
    h_flex().flex_1().min_h_0().items_stretch().gap(px(20.)).px(px(22.)).py(px(14.))
}
pub fn work() -> Div {
    v_flex().flex_1().min_w_0().min_h_0().gap(px(10.))
}
pub fn inspector(window: &Window) -> Div {
    let wide = window.viewport_size().width >= px(1250.);
    v_flex()
        .flex_none()
        .min_h_0()
        .w(px(if wide { 378. } else { 316. }))
        .gap(px(10.))
        .border_l_1()
        .border_color(theme::hairline())
        .pl(px(if wide { 20. } else { 14. }))
}
pub fn desk() -> Div {
    h_flex()
        .relative()
        .flex_1()
        .min_h_0()
        .gap(px(14.))
        .items_stretch()
        .justify_center()
        .overflow_hidden()
        .rounded(px(14.))
        .border_1()
        .border_color(theme::hairline())
        .bg(theme::color(0x090610))
}
pub fn label(label: impl Into<SharedString>) -> Div {
    div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text_muted()).child(label.into())
}
#[derive(Clone, Copy)]
pub struct QueuePosition {
    pub index: Option<usize>,
    pub count: usize,
    pub busy: bool,
}

impl QueuePosition {
    pub fn navigation<T: 'static>(
        self,
        caption: Option<String>,
        browse: fn(&mut T, isize, &mut Context<T>),
        cx: &mut Context<T>,
    ) -> Div {
        let Some(index) = self.index else {
            return super::sync_ui::heading(caption.unwrap_or_else(|| "Review queue".into()), 17.);
        };
        let title = caption.unwrap_or_else(|| format!("Photo {} of {}", n0(index + 1), n0(self.count)));
        let arrow = |delta: isize, icon, tip: &'static str| {
            ui::icon_button(tip, icon, tip)
                .small()
                .disabled(self.busy || index.checked_add_signed(delta).is_none_or(|i| i >= self.count))
                .on_click(cx.listener(move |page, _, _, cx| browse(page, delta, cx)))
        };
        h_flex()
            .flex_none()
            .gap(px(5.))
            .child(arrow(-1, IconName::ChevronLeft, "Previous photo"))
            .child(super::sync_ui::heading(title, 17.))
            .child(arrow(1, IconName::ChevronRight, "Next photo"))
    }
}

pub fn footer(text: String, shortcuts: &'static str) -> Div {
    let full = text.clone();
    super::sync_ui::footer()
        .mx(px(22.))
        .py(px(6.))
        .child(
            ui::dim(text)
                .min_w_0()
                .flex_1()
                .truncate()
                .id("review-status")
                .tooltip(move |w, cx| Tooltip::new(full.clone()).build(w, cx)),
        )
        .child(super::sync_ui::link("review-shortcuts", "Shortcuts", IconName::Keyboard).small().on_click(
            move |_, _, cx| {
                drop(events::message(cx, "Keyboard shortcuts", shortcuts));
            },
        ))
}
