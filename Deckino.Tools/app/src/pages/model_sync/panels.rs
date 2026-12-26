use super::*;
use dashboard::{badge, delta, percent};

fn field(label: &str, value: impl Into<SharedString>) -> Div {
    row().flex_wrap().child(ui::dim(label.to_owned())).child(heading(value, 14.))
}
impl ModelSyncPage {
    fn close(&self, cx: &mut Context<Self>) -> Button {
        ui::secondary_button("cancel-sync", "Cancel", None).on_click(cx.listener(|p, _, _, cx| {
            p.panel = None;
            cx.notify();
        }))
    }

    fn review_view(&self, backup: bool, cx: &mut Context<Self>) -> Div {
        let mut body = v_flex().child(ui::muted(if backup {
            "Choose which training runs to back up to Railway S3."
        } else {
            "Choose which models to publish to Deckino."
        }));
        let mut bytes = 0;
        let mut selected_count = 0;
        let mut rollback = false;
        for (pos, &(index, selected)) in self.choices.iter().enumerate() {
            if selected {
                selected_count += 1;
            }
            let (model, description, info) = if backup {
                let run = &self.inventory.runs[index];
                (run.model, run.item.model_version.clone(), ui::dim("This PC → S3"))
            } else {
                let c = &self.inventory.channels[index];
                if selected {
                    bytes += c.bytes();
                }
                rollback |= c.older();
                let from = c.live.as_deref().map(model_date).unwrap_or_else(|| "Unpublished".into());
                let to = c.local.as_deref().map(model_date).unwrap_or_default();
                (
                    c.model,
                    format!("{from} → {to} UTC"),
                    v_flex().items_end().gap(px(4.)).child(heading(mb(c.bytes()), 14.)).child(delta(c.change, "—")),
                )
            };
            body = body.child(
                row()
                    .id(("update-choice", pos))
                    .p(px(14.))
                    .rounded(px(10.))
                    .border_1()
                    .cursor_pointer()
                    .border_color(if selected { theme::lavender() } else { theme::hairline() })
                    .when(selected, |el| el.bg(theme::tint_strong()))
                    .hover(|el| el.border_color(theme::violet()))
                    .child(
                        h_flex()
                            .gap(px(14.))
                            .child(
                                h_flex()
                                    .justify_center()
                                    .size(px(18.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(theme::lavender())
                                    .when(selected, |el| {
                                        el.bg(theme::purple()).child(ui::icon(IconName::Check).size(px(14.)))
                                    }),
                            )
                            .child(badge(model))
                            .child(
                                v_flex().gap(px(4.)).child(heading(model.name(), 15.)).child(ui::muted(description)),
                            ),
                    )
                    .child(info)
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.choices[pos].1 = !selected;
                        cx.notify();
                    })),
            );
        }
        let (label, icon) = if backup {
            (format!("Back up {}", count(selected_count, "run")), IconName::CloudUpload)
        } else if rollback {
            (format!("Publish older version · {}", mb(bytes)), IconName::Upload)
        } else {
            (format!("Publish {} · {}", count(selected_count, "update"), mb(bytes)), IconName::Upload)
        };
        let message = if backup {
            "Backups leave the current model on this PC and the app update channel unchanged."
        } else if rollback {
            "This replaces the published version with an older model. Phones can download it on their next update check."
        } else {
            "Files checked. Phones can download these models on their next update check. They take effect after restarting the app."
        };
        body.child(notice(if rollback { Tone::Warning } else { Tone::Success }, message)).child(
            h_flex()
                .gap(px(12.))
                .child(
                    ui::primary_button("confirm-sync", label, Some(icon))
                        .large()
                        .disabled(selected_count == 0 || self.busy)
                        .on_click(cx.listener(move |page, _, _, cx| page.confirm(backup, cx))),
                )
                .child(self.close(cx).large()),
        )
    }

    fn app_view(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let c = &self.inventory.channels[index];
        let model = c.model;
        let mut body = v_flex()
            .child(
                row()
                    .child(h_flex().gap(px(12.)).child(badge(model)).child(heading(c.status(), 17.)))
                    .child(ui::dim(format!("App channel · Schema {}", c.schema))),
            )
            .child(line())
            .child(field(
                "Live in app",
                c.live.clone().unwrap_or_else(|| if c.checked { "Unpublished" } else { "Unknown" }.into()),
            ))
            .child(field("This PC", c.local.clone().unwrap_or_else(|| "No model selected".into())))
            .child(
                row().child(ui::dim(model.metric())).child(
                    h_flex()
                        .gap(px(12.))
                        .child(ui::muted(format!("{} → {}", percent(c.live_score), percent(c.local_score))))
                        .child(delta(c.change, "")),
                ),
            );
        if c.export.is_some() {
            body = body.child(field("App download", mb(c.bytes()))).child(notice(
                Tone::Success,
                if model == Model::Set { "Model and server files present." } else { "Mobile verification passed." },
            ));
        } else if let Some(issue) = &c.issue {
            body = body.child(notice(Tone::Warning, issue.clone()));
        }
        if c.older() {
            body = body.child(notice(
                Tone::Warning,
                "The app channel has a newer model. Publishing this version would roll it back.",
            ));
        }
        let mut actions = h_flex().flex_wrap().gap(px(10.));
        if c.publishable() {
            actions = actions.child(
                ui::primary_button(
                    "one-model",
                    if c.older() { "Review rollback" } else { "Review & publish" },
                    Some(IconName::Upload),
                )
                .on_click(cx.listener(move |page, _, _, cx| page.review(false, Some(index), cx))),
            );
        } else if c.can_prepare
            && let Some(version) = c.local.clone()
        {
            actions = actions.child(
                ui::primary_button("prepare-model", "Prepare & verify", Some(IconName::Check))
                    .on_click(cx.listener(move |page, _, _, cx| page.start(Job::Prepare(model, version.clone()), cx))),
            );
        }
        body.child(
            actions
                .child(ui::secondary_button("history", "Training runs", Some(IconName::Cloud)).on_click(cx.listener(
                    move |p, _, _, cx| {
                        p.runs_tab = true;
                        p.model = model;
                        p.panel = None;
                        cx.notify();
                    },
                )))
                .child(ui::benchmark_button(model.benchmark(), c.local.clone())),
        )
    }

    fn run_view(&self, index: usize, cx: &mut Context<Self>) -> Div {
        let r = &self.inventory.runs[index];
        let model = r.model;
        let item = r.item.clone();
        let mut body = v_flex()
            .child(h_flex().gap(px(12.)).child(badge(model)).child(heading(item.model_version.clone(), 16.)))
            .child(field("Location", r.location(self.inventory.online)))
            .when(r.bucket, |el| el.child(field("S3 bundle", mb(item.bytes))))
            .when_some(r.mobile, |el, size| el.child(field("Mobile export", mb(size))))
            .when_some(r.recipe.clone(), |el, s| el.child(field("Training recipe", s)))
            .child(field(model.metric(), percent(r.score)))
            .child(
                row().child(ui::dim("Change from previous training run")).child(delta(r.change, "No comparable score")),
            );
        if !r.artifacts && !r.downloaded && !r.bucket {
            body=body.child(notice(Tone::Warning,"Training files are incomplete. A mobile export alone cannot be backed up or restored as a training run."));
        }
        if r.current || r.live {
            body = body.child(notice(
                Tone::Success,
                match (r.current, r.live) {
                    (true, true) => "Current on this PC and live in the app.",
                    (true, false) => "Current on this PC.",
                    _ => "Live in the app.",
                },
            ));
        }
        let mut actions = h_flex().flex_wrap().gap(px(10.));
        if r.backup() && self.inventory.online {
            actions = actions.child(
                ui::primary_button("backup-run", "Review backup", Some(IconName::CloudUpload))
                    .on_click(cx.listener(move |page, _, _, cx| page.review(true, Some(index), cx))),
            );
        }
        if !r.current {
            let target = item.clone();
            if r.artifacts || r.downloaded {
                let current = self
                    .inventory
                    .channels
                    .iter()
                    .find(|c| c.model == model)
                    .and_then(|c| c.local.as_deref())
                    .unwrap_or("No current model");
                body = body.child(notice(
                    Tone::Warning,
                    format!("Current on this PC · {current}. Using this run changes the local model only."),
                ));
                actions = actions.child(
                    ui::secondary_button("activate-run", "Use on this PC", Some(IconName::RotateCcw))
                        .on_click(cx.listener(move |p, _, _, cx| p.start(Job::Activate(model, target.clone()), cx))),
                );
            } else if r.bucket {
                body =
                    body.child(ui::muted("Downloading verifies the bundle and leaves your current model unchanged."));
                actions = actions.child(
                    ui::primary_button("download-run", "Download", Some(IconName::Download))
                        .on_click(cx.listener(move |p, _, _, cx| p.start(Job::Download(target.clone()), cx))),
                );
            }
        }
        actions = actions.child(ui::benchmark_button(model.benchmark(), Some(item.model_version)));
        body = body.child(actions);
        if !r.current && self.inventory.online {
            body = body.child(line()).child(
                h_flex().child(
                    link("delete-run", "Delete from all PCs", IconName::Trash)
                        .text_color(theme::danger())
                        .on_click(cx.listener(move |p, _, _, cx| p.delete(index, cx))),
                ),
            );
        }
        body
    }
    pub(super) fn detail(&self, panel: Panel, cx: &mut Context<Self>) -> Div {
        let close = ui::icon_button("close-model", IconName::X, "Close").on_click(cx.listener(|p, _, _, cx| {
            p.panel = None;
            cx.notify();
        }));
        let (title,body)=match panel{
            Panel::Guide=>("Sync guide",v_flex()
                .child(heading("App updates",17.))
                .child(ui::muted("Live in app is the version available for download on the displayed schema. Individual phones may still be using an earlier version. This PC is the version you’ve selected locally. All training times are UTC."))
                .child(ui::muted("Review & publish includes new, checked exports. Open a model to prepare files or review an older version separately. Each update publishes independently. If one fails, earlier updates stay published."))
                .child(line()).child(heading("Reading the scores",17.))
                .child(ui::muted("Cards found measures how often the finder locates a real card. First choice measures correct artwork on the first guess. First-choice set measures how often the top set guess is right."))
                .child(ui::muted("A rise from 97% to 98% is +1 percentage point. App updates compare against the live version. Training runs compare against the previous run of that type. A dash means there’s no matching benchmark sample to compare."))
                .child(line()).child(heading("Training runs",17.))
                .child(ui::muted("Back up saves a copy on S3. Download saves a verified bundle here. Use on this PC makes that run current locally. Publishing to the app is a separate step. Manage the bucket connection on S3 Bucket Sync."))),
            Panel::Log=>("Activity log",v_flex().children(self.activity.iter().rev().map(|s|ui::muted(s.clone())))),
            Panel::App(i)=>(self.inventory.channels[i].model.name(),self.app_view(i,cx)),
            Panel::Run(i)=>(self.inventory.runs[i].model.name(),self.run_view(i,cx)),
            Panel::Review=>("Review app updates",self.review_view(false,cx)),
            Panel::Backup=>("Review backup",self.review_view(true,cx)),
        };
        dialog(title, close, body)
    }
}
