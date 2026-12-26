use super::*;
use crate::{images, pages::sync_ui::*, theme};
use gpui_kit::component::{Sizable, button::Button, h_flex, v_flex};

#[derive(Clone, Copy)]
pub(super) enum Panel {
    Details,
    Preview,
    Failures,
    Log,
    History,
}

// Use the user's own cached lands. No card images are distributed with Toolbox.
pub(super) fn card_fan(services: &Services) -> Result<Arc<RenderImage>> {
    let mut fan = image::RgbaImage::new(920, 500);
    for (number, cx, cy, angle) in [("251", 117., 165., -17_f32), ("253", 342., 165., 17.), ("252", 230., 137., -2.)] {
        let card =
            cached_land(services, number)?.resize_exact(300, 418, image::imageops::FilterType::Triangle).into_rgba8();
        let (sin, cos) = angle.to_radians().sin_cos();
        for (x, y, pixel) in fan.enumerate_pixels_mut() {
            let (dx, dy) = (x as f32 - cx * 2., y as f32 - cy * 2.);
            let (u, v) = (dx * cos + dy * sin, dy * cos - dx * sin);
            let corner = (u.abs() - 133.).max(0.).hypot((v.abs() - 192.).max(0.));
            if corner < 17. {
                *pixel = *card.get_pixel((u + 150.) as u32, (v + 209.) as u32);
            } else if corner < 19. {
                *pixel = image::Rgba([135, 111, 164, 255]);
            }
        }
    }
    Ok(images::from_rgba(fan))
}

pub(in crate::pages) fn cached_land(services: &Services, number: &str) -> Result<image::DynamicImage> {
    let connection = services.database.open()?;
    let file: String = connection.query_row(
        "SELECT i.file_path FROM cards c JOIN card_images i USING(scryfall_id)
              WHERE c.set_code='thb' AND c.collector_number=?1 AND i.status='downloaded' LIMIT 1",
        [number],
        |row| row.get(0),
    )?;
    Ok(image::open(CardImageService::absolute_path(&services.sync_options.data_root, &file))?)
}

impl SyncPage {
    fn scan(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.scanning {
            return;
        }
        self.scanning = true;
        self.status = "Downloading the printings file…".into();
        let token = CancellationToken::new();
        self.active_run = Some(token.clone());
        let services = self.services.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = with_progress(
                &this,
                cx,
                move |sender| async move {
                    services
                        .bulk_data_sync
                        .preview_printings(
                            &|status| {
                                let _ = sender.unbounded_send(status);
                            },
                            &token,
                        )
                        .await
                },
                |page, status: BulkSyncStatus, _| {
                    page.status = if status.processed > 0 {
                        format!("Downloading printings  ·  {} MB", n0(status.processed))
                    } else {
                        "Preparing comparison…".into()
                    };
                },
            )
            .await;
            let _ = this.update(cx, |page, cx| {
                page.active_run = None;
                page.scanning = false;
                match result {
                    Ok(preview) => {
                        page.preview = Some(preview);
                        page.status = "Preview ready".into();
                    }
                    Err(error) if is_cancelled(&error) => page.status = "Preview cancelled".into(),
                    Err(error) => {
                        page.panel = None;
                        page.show_error("Could not preview printings", &error, cx);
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

    fn banner(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let changed = self.files.iter().filter(|f| !f.up_to_date()).count();
        let (title, subtitle) = if self.scanning {
            ("Checking printings".into(), self.status.clone())
        } else if self.busy {
            let stage = self.stages.iter().find(|s| s.status == RUNNING);
            (
                stage.map_or("Syncing catalogue", |s| s.name).to_string(),
                stage.map_or("Preparing…".into(), |s| s.detail.clone()),
            )
        } else if self.paused_retry.is_some() {
            ("Sync paused".into(), "Completed work is saved. Resume rechecks the remaining files.".into())
        } else if let Some(preview) = &self.preview {
            (
                plural(preview.printings as i64, "new printing"),
                format!(
                    "{} across {}  ·  Printings file ready",
                    plural(preview.cards as i64, "new card"),
                    plural(preview.by_set.len() as i64, "set")
                ),
            )
        } else if changed > 0 {
            (format!("{} available", plural(changed as i64, "update")), self.freshness_text.clone())
        } else if self.freshness_tone == Tone::Success {
            ("Catalogue up to date".into(), self.freshness_text.clone())
        } else {
            ("Scryfall Sync".into(), self.freshness_text.clone())
        };
        let actions = if self.busy || self.scanning {
            h_flex().child(sync_activity(if self.scanning { "Checking…" } else { "Syncing…" })).child(
                ui::secondary_button(
                    "pause",
                    if self.scanning { "Cancel preview" } else { "Pause" },
                    Some(IconName::CircleStop),
                )
                .disabled(self.active_run.as_ref().is_some_and(CancellationToken::is_cancelled))
                .on_click(cx.listener(|page, _, _, cx| page.cancel(cx))),
            )
        } else {
            h_flex()
                .child(
                    ui::primary_button(
                        "sync-now",
                        if self.paused_retry.is_some() { "Resume" } else { "Sync now" },
                        Some(IconName::RefreshCw),
                    )
                    .when(self.checking_freshness, |button| button.icon(ui::refresh_spinner()))
                    .large()
                    .h(px(42.))
                    .px(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .on_click(cx.listener(|page, _, _, cx| {
                        if page.paused_retry == Some(true) { page.retry_failed(cx) } else { page.sync(cx) }
                    })),
                )
                .child(
                    ui::secondary_button("preview", "Preview changes", Some(IconName::Layers))
                        .large()
                        .h(px(42.))
                        .px(px(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.panel = Some(Panel::Preview);
                            cx.notify();
                        })),
                )
        };
        hero(
            window,
            Artwork::Catalogue(self.fan.clone()),
            if changed > 0 { "CATALOGUE UPDATE" } else { "SCRYFALL SYNC" },
            title,
            subtitle,
            actions,
        )
    }

    fn inventory(&self, cx: &mut Context<Self>) -> Div {
        let mut totals = h_flex().my(px(8.)).items_stretch();
        for (i, (label, number, icon)) in [
            ("Cards", &self.oracle_cards, IconName::Images),
            ("Printings", &self.printings, IconName::Layers),
            ("Sets", &self.sets, IconName::BookOpen),
        ]
        .into_iter()
        .enumerate()
        {
            totals = totals.child(
                v_flex()
                    .flex_1()
                    .gap(px(5.))
                    .when(i != 0, |el| el.border_l_1().border_color(theme::hairline()).pl(px(18.)))
                    .child(
                        h_flex().gap(px(7.)).text_color(theme::lavender()).child(ui::icon(icon)).child(ui::dim(label)),
                    )
                    .child(heading(number.clone(), 28.)),
            );
        }
        let bytes = self.caches.iter().map(|c| c.downloaded_bytes).sum::<i64>();
        let failed = self.caches.iter().map(|c| c.failed).sum::<i64>();
        let mut bar = h_flex().w_full().h(px(9.)).rounded_full().overflow_hidden().bg(theme::hairline());
        let mut rows = v_flex().gap(px(12.)).mt(px(6.));
        for (cache, label, color) in [
            (self.caches[0], "Card images", theme::violet()),
            (self.caches[1], "Printing images", theme::color(0x809FFF)),
        ] {
            bar = bar.child(div().h_full().w(relative(cache.downloaded_bytes as f32 / bytes.max(1) as f32)).bg(color));
            rows = rows.child(
                h_flex()
                    .gap(px(10.))
                    .text_size(px(14.))
                    .child(div().size(px(9.)).rounded(px(3.)).bg(color))
                    .child(div().flex_1().child(label))
                    .child(n0(cache.downloaded))
                    .child(ui::dim(format_bytes(cache.downloaded_bytes)).w(px(88.)).text_right()),
            );
        }
        v_flex()
            .child(row().child(heading("Local catalogue", 22.)).child(self.open_panel(
                Panel::Details,
                "inventory",
                "Details",
                IconName::ChevronRight,
                cx,
            )))
            .child(totals)
            .child(line())
            .child(
                row().mt(px(6.)).child(heading("Image cache", 18.)).child(
                    h_flex()
                        .gap(px(8.))
                        .text_color(theme::lavender())
                        .child(ui::icon(IconName::Database))
                        .child(ui::muted(format_bytes(bytes))),
                ),
            )
            .child(bar)
            .child(rows)
            .when(failed > 0, |el| {
                el.child(
                    notice(Tone::Warning, format!("{} failed", plural(failed, "image download")))
                        .mt(px(6.))
                        .child(self.open_panel(Panel::Failures, "failures", "Review", IconName::ChevronRight, cx)),
                )
            })
    }

    fn timeline(&self, cx: &mut Context<Self>) -> Div {
        let started = self.stages.iter().any(|s| s.status != PENDING);
        let mut panel = v_flex()
            .child(
                row()
                    .child(heading(
                        if self.busy {
                            "Sync progress"
                        } else if started {
                            "Last sync"
                        } else {
                            "Sync stages"
                        },
                        22.,
                    ))
                    .child(self.open_panel(Panel::Log, "log", "Activity log", IconName::Terminal, cx)),
            )
            .child(ui::dim(if self.busy {
                "In progress".into()
            } else {
                format!("Last run  ·  {}", self.last_run_text)
            }));
        let mut stages = v_flex().mt(px(4.));
        for (index, stage) in self.stages.iter().enumerate() {
            let tone = ui::status_tone(stage.status);
            let color = ui::tone_color(tone);
            let mark = match stage.status {
                PASSED => "✓".into(),
                WARNING | FAILED => "!".into(),
                RUNNING => "•".into(),
                CANCELLED => "–".into(),
                _ => format!("{}", index + 1),
            };
            let result = match stage.status {
                PENDING => String::new(),
                PASSED => stage.duration.clone(),
                RUNNING if stage.progress_percent >= 0. => format!("{:.0}%", stage.progress_percent),
                _ => stage.status.into(),
            };
            stages = stages.child(
                h_flex()
                    .h(px(36.))
                    .gap(px(12.))
                    .text_size(px(14.))
                    .relative()
                    .when(index + 1 < self.stages.len(), |el| {
                        el.child(div().absolute().top(px(29.)).left(px(10.)).w(px(1.)).h(px(14.)).bg(theme::hairline()))
                    })
                    .child(
                        h_flex()
                            .justify_center()
                            .size(px(21.))
                            .rounded_full()
                            .bg(color.opacity(0.14))
                            .text_color(color)
                            .text_size(px(12.))
                            .child(mark),
                    )
                    .child(div().flex_1().child(stage.name))
                    .child(ui::dim(result).text_color(if tone == Tone::Success { theme::text_dim() } else { color })),
            );
            if stage.status == RUNNING && stage.progress_percent >= 0. {
                stages = stages.child(
                    div()
                        .ml(px(33.))
                        .child(Progress::new(("sync-progress", index)).value(stage.progress_percent as f32)),
                );
            }
            if matches!(stage.status, WARNING | FAILED) {
                stages = stages.child(ui::dim(stage.detail.clone()).ml(px(33.)).text_color(color));
            }
        }
        panel = panel.child(stages);
        panel
    }

    fn detail(&self, panel: Panel, cx: &mut Context<Self>) -> Div {
        let mut body = v_flex();
        let title = match panel {
            Panel::Details => {
                for (i, label) in ["Card images", "Printing images"].into_iter().enumerate() {
                    let cache = self.caches[i];
                    body = body
                        .child(row().child(heading(label, 18.)).child(
                            link(("open-images", i), "Open folder", IconName::FolderOpen).on_click(cx.listener(
                                move |page, _, _, _| {
                                    events::open_folder(&image_service(&page.services, i == 1).images_directory())
                                },
                            )),
                        ))
                        .child(ui::muted(format!(
                            "{} of {} downloaded  ·  {} pending  ·  {} failed  ·  {}",
                            n0(cache.downloaded),
                            n0(cache.total),
                            n0(cache.pending),
                            n0(cache.failed),
                            format_bytes(cache.downloaded_bytes)
                        )));
                }
                body =
                    body.child(ui::dim("Counts reflect recorded downloads. Sync checks for files missing on this PC."));
                "Catalogue details"
            }
            Panel::Log => {
                body = body
                    .children(
                        self.stages
                            .iter()
                            .filter(|s| s.status != PENDING)
                            .map(|s| ui::dim(format!("{}  ·  {}", s.name, s.detail))),
                    )
                    .child(div().h(px(340.)).child(self.log.clone()));
                "Sync activity"
            }
            Panel::History => {
                if self.history.is_empty() {
                    body = body.child(ui::muted("No sync runs recorded yet."));
                }
                for (when, summary) in &self.history {
                    body = body.child(heading(when.clone(), 16.)).child(ui::muted(summary.clone())).child(line());
                }
                "Sync history"
            }
            Panel::Failures => {
                body = body
                    .child(
                        row().child(ui::muted("Showing up to 100 failed faces. Retry checks both caches.")).child(
                            ui::primary_button("retry", "Retry failed", Some(IconName::RotateCw))
                                .disabled(self.busy || self.scanning)
                                .on_click(cx.listener(|page, _, _, cx| page.retry_failed(cx))),
                        ),
                    )
                    .children(self.failures.iter().cloned().map(ui::dim));
                "Failed downloads"
            }
            Panel::Preview => {
                body = body.child(ui::muted(self.freshness_text.clone()));
                for file in &self.files {
                    let label = match file.r#type.as_str() {
                        "default_cards" => "Paper printings",
                        "unique_artwork" => "Unique artwork",
                        _ => "Card definitions",
                    };
                    body = body.child(row().child(heading(label, 16.)).child(ui::dim(format!(
                        "{}  ·  {}",
                        file.remote_updated_at.chars().take(10).collect::<String>(),
                        if file.up_to_date() { "Current" } else { "Update available" }
                    ))));
                }
                if let Some(preview) = &self.preview {
                    body = body
                        .child(heading(
                            format!("{} new printings  ·  {} new cards", n0(preview.printings), n0(preview.cards)),
                            20.,
                        ))
                        .child(ui::dim("The downloaded file will be reused if Scryfall still lists this version."))
                        .child(
                            ui::primary_button("sync-preview", "Sync now", Some(IconName::RefreshCw))
                                .on_click(cx.listener(|page, _, _, cx| page.sync(cx))),
                        )
                        .children(preview.by_set.iter().map(|(name, count)| {
                            row().child(ui::muted(name.clone())).child(ui::muted(format!("+{}", n0(*count))))
                        }));
                } else if self.scanning {
                    body = body.child(
                        row()
                            .child(
                                h_flex().gap(px(9.)).child(ui::refresh_spinner()).child(ui::muted(self.status.clone())),
                            )
                            .child(
                                link("cancel-scan", "Cancel", IconName::X)
                                    .on_click(cx.listener(|page, _, _, cx| page.cancel(cx))),
                            ),
                    );
                } else if self.files.is_empty()
                    || self.files.iter().any(|f| f.r#type == "default_cards" && !f.up_to_date())
                {
                    let explanation = "Download the printings file (several hundred MB) to count additions by set. Your catalogue stays unchanged.";
                    body = body.child(line()).child(ui::muted(explanation)).child(
                        ui::primary_button("scan-printings", "Count new printings", Some(IconName::Download))
                            .on_click(cx.listener(|page, _, _, cx| page.scan(cx))),
                    );
                }
                "Preview changes"
            }
        };
        dialog(
            title,
            ui::icon_button("close", IconName::X, "Close").on_click(cx.listener(|page, _, _, cx| {
                page.panel = None;
                cx.notify();
            })),
            body,
        )
    }
}

impl Render for SyncPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dashboard = page("sync-page")
            .child(self.banner(window, cx))
            .when(!self.error_message.is_empty(), |el| {
                el.child(ui::error_alert(
                    self.error_message.clone(),
                    cx.listener(|page, _, _, cx| page.copy_error(cx)),
                    cx.listener(|page, _, _, cx| page.dismiss_error(cx)),
                ))
            })
            .child(columns(window, self.inventory(cx), self.timeline(cx)))
            .child(footer().child(ui::dim("Scryfall  ·  Paper cards only")).child(self.open_panel(
                Panel::History,
                "history",
                "Sync history",
                IconName::RotateCcw,
                cx,
            )));
        div().relative().size_full().child(dashboard).children(self.panel.map(|panel| self.detail(panel, cx)))
    }
}
