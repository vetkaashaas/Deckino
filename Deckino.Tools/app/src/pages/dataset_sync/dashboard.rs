use super::*;
use crate::{images, pages::sync_ui::*};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Plan,
    Compare,
    Rules,
    Settings,
    Log,
    History,
}

const PAGE_SIZE: usize = 10;
fn totals(plan: &DatasetPlan) -> [usize; 5] {
    let mut counts = [0; 5];
    for (_, action) in &plan.entries {
        counts[*action as usize] += 1;
    }
    counts
}

fn summary(plans: &[DatasetPlan]) -> (usize, String) {
    let mut counts = [0; 5];
    for plan in plans {
        for (total, part) in counts.iter_mut().zip(totals(plan)) {
            *total += part;
        }
    }
    let [up, down, delete, conflict, verify] = counts;
    let mut label = format!("{} uploads  ·  {} downloads  ·  {} deletions", n0(up), n0(down), n0(delete));
    if conflict + verify > 0 {
        label.push_str(&format!("  ·  {} to check", n0(conflict + verify)));
    }
    (up + down + delete, label)
}

impl DatasetSyncPage {
    pub(super) fn record(&mut self, line: String) {
        self.activity.insert(0, format!("{}   {line}", chrono::Local::now().format("%H:%M:%S")));
        self.activity.truncate(250);
    }
    pub(super) fn close_panel(&mut self, cx: &mut Context<Self>) {
        self.panel = None;
        self.selected_conflict = None;
        self.keep_local = None;
        if let Some(pair) = self.comparing.take() {
            images::release(pair.into_iter().filter_map(|copy| copy.image), cx);
        }
        cx.notify();
    }
    fn inspect(&mut self, filter: Option<usize>, refresh: bool, cx: &mut Context<Self>) {
        if !self.can_sync() {
            return;
        }
        self.panel = Some(Panel::Plan);
        self.plan_page = 0;
        self.filter = filter;
        self.direction = None;
        cx.notify();
        if self.plans.is_some() && !refresh {
            return;
        }
        self.plans = None;
        self.busy = true;
        self.reviewing = true;
        self.needs_check = true;
        self.status = "Reading the bucket inventory…".into();
        self.message.clear();
        let token = CancellationToken::new();
        self.active_run = Some(token.clone());
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let result = rt::spawn(async move {
                let training = services.camera_dataset_sync.preview(&token).await?;
                let benchmark = services.benchmark_dataset_sync.preview(&token).await?;
                Ok([training, benchmark])
            })
            .await;
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                page.active_run = None;
                page.reviewing = false;
                page.message = match result {
                    Ok(plans) => {
                        page.needs_check = plans.iter().any(|plan| !plan.entries.is_empty());
                        page.plans = Some(plans);
                        format!("Inventory checked at {}.", chrono::Local::now().format("%H:%M"))
                    }
                    Err(error) if deckino_core::error::is_cancelled(&error) => "Review cancelled.".into(),
                    Err(error) => format!("Review failed: {}", page.safe_message(&error, cx)),
                };
                page.record(page.message.clone());
                page.apply_snapshot(cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn compare(&mut self, conflict: DatasetSyncConflict, cx: &mut Context<Self>) {
        self.panel = Some(Panel::Compare);
        self.selected_conflict = Some(conflict.object_key.clone());
        self.keep_local = None;
        let services = self.services.clone();
        let key = conflict.object_key.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                rt::spawn(
                    async move { tokio::task::spawn_blocking(move || comparison::load(&services, &conflict)).await? },
                )
                .await;
            let _ = this.update(cx, |page, cx| {
                if page.selected_conflict.as_ref() != Some(&key) || page.comparing.is_some() {
                    return;
                }
                match result {
                    Ok(pair) => page.comparing = Some(pair),
                    Err(error) => {
                        page.close_panel(cx);
                        page.message = format!("Could not compare files: {}", page.safe_message(&error, cx));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn open_panel(
        &self,
        panel: Panel,
        id: &'static str,
        label: &'static str,
        icon: IconName,
        cx: &mut Context<Self>,
    ) -> Button {
        link(id, label, icon).on_click(cx.listener(move |page, _, _, cx| {
            page.panel = Some(panel);
            cx.notify();
        }))
    }
    fn stop_button(&self, cx: &mut Context<Self>) -> Button {
        ui::secondary_button(
            "stop-job",
            if self.reviewing { "Cancel review" } else { "Pause" },
            Some(IconName::CircleStop),
        )
        .disabled(self.active_run.as_ref().is_none_or(CancellationToken::is_cancelled))
        .on_click(cx.listener(|page, _, _, cx| {
            if let Some(run) = &page.active_run {
                run.cancel();
            }
            cx.notify();
        }))
    }
    fn banner(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let (title, description) = if !self.is_configured {
            ("Connect your bucket".into(), "Sync training and benchmark photos, corners and labels.".into())
        } else if self.reviewing {
            ("Checking files".into(), self.status.clone())
        } else if self.busy || self.is_sync_running {
            ("Syncing files".into(), self.status.clone())
        } else if self.paused {
            ("Sync paused".into(), "Resume to recheck unfinished transfers.".into())
        } else if let Some(plans) = &self.plans {
            let (count, text) = summary(plans);
            (
                if count > 0 {
                    format!(
                        "{} ready to sync",
                        if count == 1 { "1 file".into() } else { format!("{} files", n0(count)) }
                    )
                } else if plans.iter().any(|p| !p.entries.is_empty()) {
                    "Files need review".into()
                } else {
                    "No transfers needed".into()
                },
                text,
            )
        } else if self.failed_operations > 0 {
            (format!("{} failed transfers", n0(self.failed_operations)), "Sync again to retry failed transfers.".into())
        } else if self.pending_uploads > 0 {
            (format!("{} files queued", n0(self.pending_uploads)), "Review files to check for incoming changes.".into())
        } else {
            (
                "S3 Bucket Sync".into(),
                format!("{} local files  ·  {} last seen in S3", n0(self.local_files), n0(self.remote_files)),
            )
        };
        let actions = if !self.is_configured {
            h_flex().child(
                ui::primary_button("connect", "Set up connection", Some(IconName::PlugZap))
                    .large()
                    .h(px(42.))
                    .px(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.panel = Some(Panel::Settings);
                        cx.notify();
                    })),
            )
        } else if self.active_run.is_some() {
            h_flex()
                .child(sync_activity(if self.reviewing { "Checking…" } else { "Syncing…" }))
                .child(self.stop_button(cx))
        } else {
            h_flex()
                .child(
                    ui::primary_button(
                        "sync-now",
                        if self.paused { "Resume" } else { "Sync now" },
                        Some(IconName::RefreshCw),
                    )
                    .when(self.busy || self.is_sync_running, |button| button.icon(ui::refresh_spinner()))
                    .large()
                    .h(px(42.))
                    .px(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .disabled(!self.can_sync())
                    .on_click(cx.listener(|page, _, _, cx| page.sync_now(cx))),
                )
                .child(
                    ui::secondary_button("review", "Review files", Some(IconName::FolderOpen))
                        .large()
                        .h(px(42.))
                        .px(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .disabled(!self.can_sync())
                        .on_click(cx.listener(|page, _, _, cx| page.inspect(None, false, cx))),
                )
        };
        hero(window, Artwork::Bucket, "DATASET SYNC", title, description, actions)
    }

    fn collections_view(&self, cx: &mut Context<Self>) -> Div {
        let mut el = v_flex()
            .child(row().child(heading("Collections", 22.)).child(self.open_panel(
                Panel::Log,
                "activity",
                "Activity log",
                IconName::Terminal,
                cx,
            )))
            .child(ui::dim(format!("Last synced  ·  {}", self.last_sync_label)));
        for (i, (name, state)) in self.collections.iter().enumerate() {
            let color = if i == 0 { theme::violet() } else { theme::color(0x58d7dc) };
            let plan = self.plans.as_ref().map(|p| &p[i]);
            let (local, remote) = plan.map_or((state.local_files, state.remote_files), |p| (p.local, p.remote));
            let info = if self.is_configured {
                format!("{} local  ·  {} remote", n0(local), n0(remote))
            } else {
                format!("{} local", n0(local))
            };
            let label = if let Some(plan) = plan {
                let [up, down, del, _, _] = totals(plan);
                format!(
                    "↑ {}   ↓ {}{}",
                    n0(up),
                    n0(down),
                    if del > 0 { format!("   − {}", n0(del)) } else { String::new() }
                )
            } else if state.is_running {
                "Syncing".into()
            } else if state.failed_operations > 0 {
                format!("{} failed", n0(state.failed_operations))
            } else if state.pending_uploads > 0 {
                format!("{} queued", n0(state.pending_uploads))
            } else {
                "Review".into()
            };
            el = el
                .child(
                    row()
                        .py(px(8.))
                        .child(
                            h_flex()
                                .gap(px(12.))
                                .child(
                                    h_flex()
                                        .justify_center()
                                        .size(px(42.))
                                        .rounded(px(10.))
                                        .bg(color.opacity(0.14))
                                        .text_color(color)
                                        .child(ui::icon(if i == 0 { IconName::Image } else { IconName::Layers })),
                                )
                                .child(v_flex().gap(px(4.)).child(heading(name.clone(), 17.)).child(ui::dim(info))),
                        )
                        .child(
                            link(("review-collection", i), label, IconName::ChevronRight)
                                .disabled(!self.can_sync())
                                .on_click(cx.listener(move |page, _, _, cx| page.inspect(Some(i), false, cx))),
                        ),
                )
                .child(line());
        }
        el.child(ui::muted("↑   To bucket      ↓   To this PC"))
            .child(ui::dim("Local edits upload automatically. Sync pulls changes from other PCs."))
            .when(!self.message.is_empty(), |el| el.child(ui::muted(self.message.clone())))
    }

    fn conflicts_view(&self, cx: &mut Context<Self>) -> Div {
        let mut el = v_flex().child(
            row().child(heading(format!("Conflicts  {}", n0(self.conflicts.len())), 22.)).child(self.open_panel(
                Panel::Rules,
                "rules",
                "Sync rules",
                IconName::Info,
                cx,
            )),
        );
        if self.conflicts.is_empty() {
            el = el
                .child(ui::muted("No unresolved conflicts on this PC."))
                .child(ui::dim("When both copies change, compare them here and choose the one to keep."));
        } else {
            el = el.child(ui::dim("Both copies are available for review."));
            let mut list = v_flex().id("conflict-list").max_h(px(278.)).overflow_y_scroll();
            for (index, conflict) in self.conflicts.iter().enumerate() {
                let group = if self.services.benchmark_dataset_sync.owns_key(&conflict.object_key) {
                    "Benchmark"
                } else {
                    "Training"
                };
                let name = std::path::Path::new(&conflict.relative_path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let item = conflict.clone();
                list = list.child(
                    row()
                        .flex_none()
                        .py(px(13.))
                        .border_b_1()
                        .border_color(theme::hairline())
                        .child(
                            v_flex()
                                .min_w_0()
                                .gap(px(6.))
                                .child(heading(name, 16.).truncate())
                                .child(ui::dim(format!("{group}  ·  Edited on both sides"))),
                        )
                        .child(
                            link(("compare", index), "Compare", IconName::ChevronRight)
                                .disabled(!self.can_sync())
                                .on_click(cx.listener(move |page, _, _, cx| page.compare(item.clone(), cx))),
                        ),
                );
            }
            el = el.child(list);
        }
        let (tone, text) = if !self.is_configured {
            (Tone::Warning, "Connect the bucket to sync this PC")
        } else if self.busy || self.is_sync_running {
            (Tone::Warning, "Wait for the operation to finish")
        } else if !self.conflicts.is_empty() {
            (Tone::Warning, "Resolve conflicts before switching PCs")
        } else if self.failed_operations > 0 {
            (Tone::Danger, "Retry failed transfers before switching PCs")
        } else if self.safe_to_switch && !self.needs_check {
            (Tone::Success, "Safe to switch PCs")
        } else if self.plans.is_none() && self.safe_to_switch {
            (Tone::Warning, "Review files or sync before switching PCs")
        } else {
            (Tone::Warning, "Sync before switching PCs")
        };
        el.child(notice(tone, text).mt(px(12.)))
    }
    fn plan_view(&self, cx: &mut Context<Self>) -> Div {
        if self.reviewing {
            return v_flex()
                .child(h_flex().gap(px(9.)).child(ui::refresh_spinner()).child(ui::muted(self.status.clone())))
                .child(self.stop_button(cx));
        }
        let refresh = link("refresh-plan", "Refresh", IconName::RefreshCw)
            .when(self.is_sync_running, |button| button.icon(ui::refresh_spinner()))
            .disabled(!self.can_sync())
            .on_click(cx.listener(|page, _, _, cx| page.inspect(page.filter, true, cx)));
        let Some(plans) = &self.plans else {
            return v_flex()
                .child(ui::muted(self.message.clone()))
                .child(ui::muted("Refresh to check the latest inventory."))
                .child(refresh);
        };
        let selected = match self.filter {
            Some(i) => &plans[i..=i],
            None => &plans[..],
        };
        let mut body = v_flex().child(row().child(heading(summary(selected).1, 17.)).child(refresh))
            .child(ui::dim("Preview only. Sync checks both collections again. If both copies changed, you can compare them after sync."));
        let entries = selected.iter().enumerate().flat_map(|(i, plan)| plan.entries.iter().map(move |e| (i, e)));
        let mut filters = h_flex().flex_wrap().gap(px(6.));
        let mut choices = 0;
        for (index, (action, label)) in [
            (None, "All"),
            (Some(Transfer::Upload), "Uploads"),
            (Some(Transfer::Download), "Downloads"),
            (Some(Transfer::Delete), "Deletions"),
            (Some(Transfer::Conflict), "Conflicts"),
            (Some(Transfer::Verify), "Verify"),
        ]
        .into_iter()
        .enumerate()
        {
            if let Some(kind) = action
                && !entries.clone().any(|(_, (_, change))| *change == kind)
            {
                continue;
            }
            choices += 1;
            filters = filters.child(
                Button::new(("direction", index))
                    .small()
                    .label(label)
                    .when(self.direction == action, |button| {
                        button.bg(theme::tint_strong()).text_color(theme::lavender())
                    })
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.direction = action;
                        page.plan_page = 0;
                        cx.notify();
                    })),
            );
        }
        if choices > 2 {
            body = body.child(filters);
        }
        let matching = entries.filter(|(_, (_, action))| self.direction.is_none_or(|kind| *action == kind));
        let length = matching.clone().count();
        let start = self.plan_page * PAGE_SIZE;
        if length == 0 {
            body = body.child(ui::muted("No differences found."));
        }
        for (i, (path, action)) in matching.skip(start).take(PAGE_SIZE) {
            let label = match action {
                Transfer::Upload => "↑  To bucket",
                Transfer::Download => "↓  To this PC",
                Transfer::Delete => "Delete",
                Transfer::Conflict => "Conflict",
                Transfer::Verify => "Verify during sync",
            };
            let collection = if self.filter.unwrap_or(i) == 0 { "Training" } else { "Benchmark" };
            body = body.child(row().child(ui::dim(format!("{collection}   /   {path}")).min_w_0()).child(
                ui::muted(label).flex_none().text_color(if *action == Transfer::Delete {
                    theme::warning()
                } else {
                    theme::lavender()
                }),
            ));
        }
        if length > PAGE_SIZE {
            body = body.child(
                row()
                    .child(link("previous", "Previous", IconName::ChevronLeft).disabled(start == 0).on_click(
                        cx.listener(|page, _, _, cx| {
                            page.plan_page = page.plan_page.saturating_sub(1);
                            cx.notify();
                        }),
                    ))
                    .child(ui::dim(format!("{}–{} of {}", start + 1, (start + PAGE_SIZE).min(length), length)))
                    .child(
                        link("next", "Next", IconName::ChevronRight).disabled(start + PAGE_SIZE >= length).on_click(
                            cx.listener(|page, _, _, cx| {
                                page.plan_page += 1;
                                cx.notify();
                            }),
                        ),
                    ),
            );
        }
        body.child(
            ui::primary_button("run-plan", "Sync both collections", Some(IconName::RefreshCw))
                .when(self.is_sync_running, |button| button.icon(ui::refresh_spinner()))
                .disabled(!self.can_sync())
                .on_click(cx.listener(|page, _, _, cx| page.sync_now(cx))),
        )
    }
    fn comparison(&self, cx: &mut Context<Self>) -> Div {
        let Some(pair) = &self.comparing else { return v_flex().child(ui::muted("Loading both copies…")) };
        let mut choices = h_flex().gap(px(14.)).items_stretch();
        for (i, copy) in pair.iter().enumerate() {
            let local = i == 0;
            let chosen = self.keep_local == Some(local);
            choices = choices.child(
                v_flex()
                    .id(("copy", i))
                    .flex_1()
                    .min_w_0()
                    .gap(px(10.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(if chosen { theme::violet() } else { theme::hairline() })
                    .bg(if chosen { theme::tint_strong() } else { theme::surface() })
                    .p(px(14.))
                    .cursor_pointer()
                    .hover(|el| el.border_color(theme::lavender()))
                    .on_click(cx.listener(move |page, _, _, cx| {
                        page.keep_local = Some(local);
                        cx.notify();
                    }))
                    .child(
                        row()
                            .child(heading(if local { "This PC" } else { "S3 bucket" }, 17.))
                            .when(chosen, |el| el.child(ui::icon(IconName::Check))),
                    )
                    .children(
                        copy.image
                            .as_ref()
                            .map(|art| img(art.clone()).h(px(196.)).w_full().object_fit(ObjectFit::Contain)),
                    )
                    .child(ui::muted(copy.title.clone()))
                    .children(copy.details.iter().cloned().map(ui::dim)),
            );
        }
        let label = match self.keep_local {
            Some(true) => "Replace bucket copy",
            Some(false) => "Replace local copy",
            None => "Select a copy to keep",
        };
        let mut body = v_flex();
        if let Some(item) = self.conflicts.iter().find(|c| Some(&c.object_key) == self.selected_conflict.as_ref()) {
            body = body.child(ui::dim(format!(
                "{}  ·  Found {}",
                item.relative_path,
                local_time_label(item.created_utc.timestamp())
            )));
        }
        body.child(ui::muted("Choose the version to keep. The other copy of this file will be overwritten."))
            .child(choices)
            .child(ui::primary_button("resolve", label, None).disabled(!self.can_resolve_conflict()).on_click(
                cx.listener(|page, _, _, cx| {
                    if let Some(local) = page.keep_local {
                        page.resolve_conflict(local, cx)
                    }
                }),
            ))
    }
    fn detail(&self, panel: Panel, cx: &mut Context<Self>) -> Div {
        let (title, body) = match panel {
            Panel::Plan => {
                let title = match self.filter {
                    Some(0) => "Training files",
                    Some(_) => "Benchmark files",
                    None => "Review files",
                };
                (title, self.plan_view(cx))
            }
            Panel::Compare => ("Compare copies", self.comparison(cx)),
            Panel::Rules => {
                let body = v_flex()
                    .child(heading("This PC → S3", 17.))
                    .child(ui::muted(
                        "Edits and deletions queue automatically. Failed operations stay queued for retry.",
                    ))
                    .child(heading("S3 → This PC", 17.))
                    .child(ui::muted(
                        "Sync checks the bucket for new files, edits and deletion records. A deletion can remove the file here too.",
                    ))
                    .child(heading("Before switching PCs", 17.))
                    .child(ui::muted(
                        "Sync both collections, resolve any conflicts, then sync on the other PC before editing.",
                    ));
                ("Sync rules", body)
            }
            Panel::Settings => {
                let status = if self.busy { self.status.clone() } else { self.message.clone() };
                ("Connection settings", v_flex().child(self.render_connection(cx)).child(ui::muted(status)))
            }
            Panel::Log => {
                let body = v_flex()
                    .child(ui::dim("This session"))
                    .child(ui::muted(self.status.clone()))
                    .children(self.activity.iter().cloned().map(ui::dim));
                ("Activity log", body)
            }
            Panel::History => {
                let body = v_flex()
                    .children(self.collections.iter().map(|(name, snapshot)| {
                        let last = snapshot
                            .last_successful_sync_utc
                            .map(|t| local_time_label(t.timestamp()))
                            .unwrap_or_else(|| "Never".into());
                        ui::muted(format!("{name}  ·  Last successful sync  ·  {last}"))
                    }))
                    .child(line())
                    .child(heading("This session", 17.))
                    .when(self.history.is_empty(), |el| el.child(ui::dim("No manual syncs yet.")))
                    .children(self.history.iter().cloned().map(ui::muted));
                ("Sync history", body)
            }
        };
        dialog(
            title,
            ui::icon_button("close", IconName::X, "Close").on_click(cx.listener(|page, _, _, cx| page.close_panel(cx))),
            body,
        )
    }
}

impl Render for DatasetSyncPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dashboard = page("dataset-sync")
            .child(self.banner(window, cx))
            .child(columns(window, self.collections_view(cx), self.conflicts_view(cx)))
            .child(
                footer()
                    .child(self.open_panel(
                        Panel::Settings,
                        "connection-settings",
                        if self.is_configured { "Railway S3  ·  Configured" } else { "Connection settings" },
                        IconName::Settings,
                        cx,
                    ))
                    .child(self.open_panel(Panel::History, "history", "Sync history", IconName::RotateCcw, cx)),
            );
        div().relative().size_full().child(dashboard).children(self.panel.map(|panel| self.detail(panel, cx)))
    }
}
