use super::*;

pub(super) fn badge(model: Model) -> Div {
    let (color, icon) = match model {
        Model::Finder => (theme::lavender(), IconName::Focus),
        Model::Recognizer => (theme::color(0x6ce7f6), IconName::ScanSearch),
        Model::Set => (theme::color(0xffb478), IconName::Layers),
    };
    h_flex()
        .flex_none()
        .size(px(40.))
        .rounded(px(10.))
        .justify_center()
        .text_color(color)
        .bg(color.opacity(0.14))
        .child(ui::icon(icon).size(px(20.)))
}
pub(super) fn percent(score: Option<f64>) -> String {
    score.map_or_else(|| "Not scored".into(), |v| format!("{v:.2}%"))
}
pub(super) fn delta(change: Option<f64>, fallback: &str) -> Div {
    let Some(d) = change else { return ui::muted(fallback.to_owned()).text_size(px(13.)) };
    let (s, color) = if d.abs() < 0.005 {
        ("0.00 pts".into(), theme::text_muted())
    } else {
        (format!("{d:+.2} pts"), if d > 0. { theme::success() } else { theme::warning() })
    };
    heading(s, 13.).text_color(color)
}
fn cell(top: impl Into<SharedString>, bottom: impl Into<SharedString>) -> Div {
    v_flex()
        .min_w_0()
        .gap(px(4.))
        .child(heading(top, 14.).truncate())
        .child(ui::muted(bottom).text_size(px(12.)).truncate())
}
fn grid(cols: [Div; 4], arrow: bool) -> Div {
    h_flex()
        .w_full()
        .px(px(10.))
        .py(px(if arrow { 15. } else { 11. }))
        .children(
            cols.into_iter()
                .zip([0.32, 0.216, 0.224, 0.24])
                .map(|(col, width)| col.w(relative(width)).min_w_0().pr(px(6.))),
        )
        .child(div().flex_none().w(px(15.)).when(arrow, |el| el.child(ui::icon(IconName::ChevronRight).size(px(15.)))))
}
impl ModelSyncPage {
    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        row()
            .flex_none()
            .px(px(32.))
            .h(px(56.))
            .border_b_1()
            .border_color(theme::hairline())
            .bg(theme::color(0x171020))
            .child(
                h_flex().h_full().gap(px(25.)).children(
                    [(false, IconName::Smartphone, "App updates"), (true, IconName::Cloud, "Training runs")]
                        .into_iter()
                        .map(|(tab, icon, label)| {
                            let active = self.runs_tab == tab;
                            h_flex()
                                .id(label)
                                .cursor_pointer()
                                .h_full()
                                .gap(px(8.))
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if active { theme::text() } else { theme::text_dim() })
                                .hover(|el| el.text_color(theme::lavender()))
                                .when(active, |el| el.border_b(px(3.)).border_color(theme::lavender()))
                                .child(ui::icon(icon))
                                .child(label)
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    page.runs_tab = tab;
                                    cx.notify();
                                }))
                        }),
                ),
            )
            .child(
                link("guide", "Sync guide", IconName::BookOpen)
                    .on_click(cx.listener(|p, _, _, cx| p.open(Panel::Guide, cx))),
            )
    }

    fn banner(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let inv = &self.inventory;
        let runs = self.runs_tab;
        let ready: Vec<_> = inv.channels.iter().filter(|c| c.ready()).collect();
        let backups = inv.runs.iter().filter(|r| r.backup()).count();
        let mut action = None;
        let (title, subtitle) = if self.checked.is_none() {
            (
                if self.busy { "Checking models…" } else { "Check unavailable" }.into(),
                "App updates and training runs".into(),
            )
        } else if !inv.configured {
            ("Connect your bucket".into(), "Set up Railway S3 on the S3 Bucket Sync page.".into())
        } else if runs {
            if !inv.online {
                ("Training runs".into(), "S3 unavailable · Showing local runs only".into())
            } else {
                let saved = inv.runs.iter().filter(|r| r.bucket).count();
                if backups > 0 {
                    action = Some(("Review backup", IconName::CloudUpload));
                }
                (
                    format!("{} backed up", count(saved, "run")),
                    format!(
                        "3 model types  ·  {}",
                        if backups == 0 {
                            "No backups pending".into()
                        } else {
                            format!("{} only on this PC", count(backups, "run"))
                        }
                    ),
                )
            }
        } else if !ready.is_empty() {
            action = Some(("Review & publish", IconName::Upload));
            (
                format!("{} ready", count(ready.len(), "update")),
                format!("{} for the app  ·  File checks passed", mb(ready.iter().map(|c| c.bytes()).sum())),
            )
        } else if inv.channels.iter().all(Channel::same) {
            ("All models in sync".into(), "All three versions match the app update channels.".into())
        } else if inv.channels.iter().any(|c| !c.checked) {
            ("Check incomplete".into(), "Open the activity log for connection details.".into())
        } else {
            let pending = inv.channels.iter().filter(|c| c.can_prepare && !c.same()).count();
            if pending > 0 {
                ("Mobile checks needed".into(), "Open a model below to prepare its mobile files.".into())
            } else {
                ("No new updates".into(), "Open a model to review versions and file checks.".into())
            }
        };
        let actions = h_flex()
            .when_some(action, |el, (label, icon)| {
                el.child(
                    ui::primary_button("review-sync", label, Some(icon))
                        .large()
                        .h(px(42.))
                        .px(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |p, _, _, cx| p.review(runs, None, cx))),
                )
            })
            .child(
                ui::secondary_button("refresh-models", "Refresh", Some(IconName::RefreshCw))
                    .when(self.busy, |button| button.icon(ui::refresh_spinner()))
                    .large()
                    .h(px(42.))
                    .px(px(16.))
                    .disabled(self.busy)
                    .on_click(cx.listener(|p, _, _, cx| p.refresh(cx))),
            );
        hero(window, Artwork::Models, "MODEL SYNC", title, subtitle, actions)
    }
    fn table_row(&self, panel: Panel, idx: usize, cols: [Div; 4], cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(("model-row", idx))
            .flex_none()
            .border_t_1()
            .border_color(theme::hairline())
            .when(!self.busy, |el| el.cursor_pointer().hover(|el| el.bg(theme::tint())))
            .child(grid(cols, true))
            .on_click(cx.listener(move |page, _, _, cx| page.open(panel, cx)))
    }
    fn table(&self, cx: &mut Context<Self>) -> Div {
        let runs = self.runs_tab;
        let mut content = v_flex().mx(px(32.)).pt(px(22.)).pb(px(16.)).flex_none();
        if self.busy && self.checked.is_some() {
            content = content
                .child(ui::muted(self.activity.last().cloned().unwrap_or_default()))
                .when_some(self.progress, |el, n| el.child(Progress::new("model-transfer").value(n as f32)));
        } else if let Some((tone, message)) = &self.outcome {
            content = content.child(notice(*tone, message.clone()).mb(px(12.)));
        }
        if !self.busy && !self.inventory.warnings.is_empty() {
            content = content
                .child(notice(Tone::Warning, "Some checks failed. See the activity log for details.").mb(px(12.)));
        }
        let head = row().flex_wrap().child(heading(if runs { "Training runs" } else { "App models" }, 22.));
        let head = if runs {
            head.child(ui::segmented(
                MODELS
                    .into_iter()
                    .map(|model| {
                        (
                            model.name(),
                            self.model == model,
                            cx.listener(move |p, _, _, cx| {
                                p.model = model;
                                cx.notify();
                            }),
                        )
                    })
                    .collect(),
            ))
        } else {
            head.child(ui::dim(match self.checked {
                _ if self.busy => "Checking…".into(),
                None => "Not checked".to_string(),
                Some(t) if t.elapsed().as_secs() < 60 => "Just checked".into(),
                Some(t) => format!("Checked {} min ago", t.elapsed().as_secs() / 60),
            }))
        };
        let titles = if runs {
            ["Trained (UTC)", self.model.metric(), "Location", "Action"]
        } else {
            ["Model", "Live in app", "This PC", "Change"]
        };
        content = content.child(head.mb(px(6.))).child(grid(
            titles.map(|title| {
                let icon = match title {
                    "Trained (UTC)" => Some(IconName::RotateCcw),
                    "Location" => Some(IconName::Cloud),
                    "Live in app" => Some(IconName::Smartphone),
                    "This PC" => Some(IconName::Package),
                    _ => None,
                };
                h_flex()
                    .gap(px(6.))
                    .text_color(theme::text_muted())
                    .when_some(icon, |el, name| el.child(ui::icon(name).size(px(14.))))
                    .child(ui::muted(title).text_size(px(13.)))
            }),
            false,
        ));
        if runs {
            let mut seen = false;
            for (i, r) in self.inventory.runs.iter().enumerate().filter(|(_, r)| r.model == self.model) {
                seen = true;
                let sub = if let Some(size) = r.mobile {
                    format!("{} mobile export", mb(size))
                } else if r.bucket {
                    format!("{} bundle", mb(r.item.bytes))
                } else if r.artifacts {
                    "Local files".into()
                } else {
                    "Missing files".into()
                };
                let state = match (r.current, r.live) {
                    (true, true) => "Current · Live in app",
                    (true, false) => "Current on PC",
                    (false, true) => "Live in app",
                    _ if r.downloaded => "Downloaded",
                    _ => r.recipe.as_deref().unwrap_or("Saved run"),
                };
                let action = if !self.inventory.online && r.backup() { "Details" } else { r.action() };
                content = content.child(
                    self.table_row(
                        Panel::Run(i),
                        i,
                        [
                            h_flex()
                                .gap(px(10.))
                                .child(badge(r.model))
                                .child(cell(model_date(&r.item.model_version), sub)),
                            v_flex()
                                .gap(px(4.))
                                .child(heading(percent(r.score), 14.))
                                .when(r.score.is_some(), |el| el.child(delta(r.change, "—"))),
                            cell(r.location(self.inventory.online), state),
                            h_flex()
                                .gap(px(6.))
                                .text_color(if action == "Current" { theme::success() } else { theme::lavender() })
                                .text_size(px(13.))
                                .child(ui::icon(match action {
                                    "Current" => IconName::CircleCheck,
                                    "Download" => IconName::Download,
                                    "Back up" => IconName::CloudUpload,
                                    _ => IconName::RotateCcw,
                                }))
                                .child(action),
                        ],
                        cx,
                    ),
                );
            }
            if !seen && !self.busy {
                content = content.child(line()).child(ui::dim("No training runs found for this model.").py(px(20.)));
            }
        } else {
            for (i, c) in self.inventory.channels.iter().enumerate() {
                let version = |id: Option<&str>, score: Option<f64>, fallback: &str| match id {
                    Some(v) => cell(model_date(v), percent(score)),
                    None => cell(fallback.to_owned(), "—"),
                };
                let detail = if c.same() {
                    "Same version".into()
                } else if c.export.is_some() {
                    mb(c.bytes())
                } else if c.can_prepare {
                    "Prepare files".into()
                } else {
                    "View details".into()
                };
                let change = if c.same() {
                    h_flex()
                        .gap(px(6.))
                        .text_size(px(13.))
                        .text_color(theme::success())
                        .child(ui::icon(IconName::CircleCheck))
                        .child("In sync")
                } else if c.older() {
                    ui::muted(c.status()).text_color(theme::warning())
                } else {
                    delta(c.change.filter(|_| c.ready()), c.status())
                };
                content = content.child(self.table_row(
                    Panel::App(i),
                    i,
                    [
                        h_flex().gap(px(10.)).child(badge(c.model)).child(cell(c.model.name(), c.model.metric())),
                        version(c.live.as_deref(), c.live_score, if c.checked { "Unpublished" } else { "Unknown" }),
                        version(c.local.as_deref(), c.local_score, "No model"),
                        v_flex().gap(px(4.)).child(change).child(ui::muted(detail).text_size(px(12.))),
                    ],
                    cx,
                ));
            }
        }
        content
    }
}
impl Render for ModelSyncPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = if self.inventory.online {
            "Connected"
        } else if self.busy {
            "Checking…"
        } else if self.inventory.configured {
            "Unavailable"
        } else {
            "Not connected"
        };
        let dashboard = page(if self.runs_tab { "model-runs" } else { "model-updates" })
            .child(self.tabs(cx))
            .child(self.banner(window, cx))
            .child(self.table(cx))
            .child(
                footer()
                    .child(
                        h_flex()
                            .gap(px(9.))
                            .child(div().size(px(7.)).rounded_full().bg(if self.inventory.online {
                                theme::success()
                            } else {
                                theme::text_dim()
                            }))
                            .child(ui::muted(format!("Railway S3  ·  {status}")).text_size(px(13.))),
                    )
                    .child(
                        link("activity", "Activity log", IconName::Terminal)
                            .on_click(cx.listener(|p, _, _, cx| p.open(Panel::Log, cx))),
                    ),
            );
        div().relative().size_full().child(dashboard).children(self.panel.map(|panel| self.detail(panel, cx)))
    }
}
