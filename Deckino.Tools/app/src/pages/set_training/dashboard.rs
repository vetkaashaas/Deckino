//! The dataset and coverage panels share one cancellable read of the local training split.
use deckino_core::set_dashboard::{Comparison, DatasetChanges, SetDashboard};
use gpui_kit::component::Sizable;
use gpui_kit::component::input::Input;
use gpui_kit::component::pagination::Pagination;
use gpui_kit::component::progress::Progress;

use super::{IconName, SetTrainingPage, Tone, h_flex, n0, rt, ui, v_flex};
use gpui_kit::component::Disableable;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

const TARGET: usize = 250;
const PAGE_SIZE: usize = 12;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Panel {
    Dataset,
    Coverage,
    Activity,
}

impl SetTrainingPage {
    pub(super) fn stop_dashboard(&mut self) {
        if let Some(cancel) = self.report_cancel.take() {
            cancel.cancel();
        }
    }

    pub(super) fn refresh_dashboard(&mut self, cx: &mut Context<Self>) {
        if !self.visible || self.view.training || self.report_cancel.is_some() {
            return;
        }
        let cancel = CancellationToken::new();
        self.report_cancel = Some(cancel.clone());
        self.report_error = None;
        let services = self.services.clone();
        let task_cancel = cancel.clone();
        let task = rt::spawn(async move {
            // Don't observe a partially synced camera folder or an in-progress model import.
            let _lease = services.coordinator.wait(&task_cancel, || {}).await?;
            services.set_workflow.dashboard(&task_cancel).await
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |page, cx| {
                if cancel.is_cancelled() {
                    return;
                }
                page.report_cancel = None;
                match result {
                    Ok(report) => page.report = Some(report),
                    Err(error) => page.report_error = Some(format!("Could not inspect training photos. {error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn photo_summary(&self) -> Div {
        let Some(changes) = self.report.as_ref().map(|r| &r.changes).filter(|c| c.error.is_none() && c.added.is_some())
        else {
            return super::setting(
                IconName::Image,
                0xffbd78,
                "Training photos",
                if self.report_cancel.is_some() {
                    "Checking eligible photos…"
                } else {
                    "Open the dataset report for details"
                },
            );
        };
        let added = changes.added.unwrap_or_default();
        let label = match changes.mode {
            Comparison::First => "eligible photos",
            Comparison::Estimate => "estimated new photos",
            _ => "new photos",
        };
        let detail = if self.report_cancel.is_some() {
            "Refreshing · previous counts".into()
        } else if added < TARGET {
            format!("{} more to reach the suggested target", n0(TARGET - added))
        } else {
            "Suggested target reached".into()
        };
        v_flex()
            .gap(px(2.))
            .flex_1()
            .child(super::setting(IconName::Image, 0xffbd78, format!("{} of {TARGET} {label}", n0(added)), detail))
            .child(
                div()
                    .ml(px(52.))
                    .child(Progress::new("set-target").value(100. * added.min(TARGET) as f32 / TARGET as f32)),
            )
    }

    pub(super) fn dashboard_panel(&self, cx: &mut Context<Self>) -> Div {
        let tabs = ui::segmented(
            [("Dataset", Panel::Dataset), ("Set coverage", Panel::Coverage), ("Activity", Panel::Activity)]
                .into_iter()
                .map(|(label, panel)| {
                    (
                        label,
                        self.panel == panel,
                        cx.listener(move |page, _, _, cx| {
                            page.panel = panel;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        );
        let toolbar =
            h_flex().flex_none().justify_between().gap(px(6.)).child(tabs).when(self.panel != Panel::Activity, |el| {
                el.when(self.report_cancel.is_some() && self.report.is_some(), |el| {
                    el.child(ui::dim("Refreshing · previous counts"))
                })
                .child(
                    ui::icon_button("set-data-refresh", IconName::RefreshCw, "Refresh training photos and coverage")
                        .when(self.report_cancel.is_some(), |el| el.icon(ui::refresh_spinner()))
                        .disabled(self.report_cancel.is_some() || self.view.training)
                        .on_click(cx.listener(|page, _, _, cx| page.refresh_dashboard(cx))),
                )
            });
        let panel = v_flex().flex_1().min_h_0().gap(px(12.)).child(toolbar);
        if self.panel == Panel::Activity {
            let stages = self.snapshot.as_ref().map(|snapshot| super::to_stages(&snapshot.stages)).unwrap_or_default();
            return panel.child(ui::job_detail("set-stages", &stages, self.log.clone()));
        }
        let mut body = v_flex()
            .id(if self.panel == Panel::Dataset { "set-overview" } else { "set-coverage" })
            .flex_1()
            .min_h_0()
            .gap(px(14.))
            .overflow_y_scroll();
        if let Some(error) = &self.report_error {
            return panel.child(body.child(ui::muted(error.clone()).text_color(ui::tone_color(Tone::Warning))));
        }
        if self.view.training {
            body = body.child(ui::muted(format!("{} · Dataset refreshes when training ends.", self.status)));
        } else if self.report_cancel.is_some() && self.report.is_none() {
            body = body.child(ui::muted("Checking local photos, artwork and training eligibility…"));
        }
        if let Some(report) = &self.report {
            if report.missing > 0 {
                body = body.child(
                    ui::muted(format!(
                        "{} reference images missing. Sync printing images before relying on these counts.",
                        n0(report.missing)
                    ))
                    .text_color(ui::tone_color(Tone::Warning)),
                );
            }
            body = if self.panel == Panel::Coverage {
                body.child(self.coverage(report, cx))
            } else {
                body.child(readiness(&report.changes)).child(overview(report)).child(difficulty(report))
            };
        }
        panel.child(body)
    }

    fn coverage(&self, report: &SetDashboard, cx: &mut Context<Self>) -> Div {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let matches: Vec<_> = report
            .coverage
            .iter()
            .filter(|row| match self.coverage_filter {
                1 => (1..5).contains(&row.photos),
                2 => row.photos == 0,
                3 => row.photos > 0,
                _ => true,
            })
            .filter(|row| row.name.to_lowercase().contains(&query) || row.code.to_lowercase().contains(&query))
            .collect();
        let pages = matches.len().div_ceil(PAGE_SIZE).max(1);
        let page = self.coverage_page.min(pages);
        let mut card = ui::section(
            Some("Set coverage"),
            Some("Shared-art printings with training photos, fewest photos first. Search by set name or code."),
            vec![],
        )
        .gap(px(10.))
        .child(
            h_flex().flex_wrap().gap(px(6.)).children(
                [
                    ("All", report.coverage.len()),
                    ("1–4 photos", report.coverage.iter().filter(|s| (1..5).contains(&s.photos)).count()),
                    ("Missing", report.coverage.len().saturating_sub(report.sets)),
                    ("Represented", report.sets),
                ]
                .into_iter()
                .enumerate()
                .map(|(i, (label, n))| {
                    let label = format!("{label}  ·  {}", n0(n));
                    let id = ("coverage-filter", i);
                    let b = if self.coverage_filter == i {
                        ui::primary_button(id, label, None)
                    } else {
                        ui::secondary_button(id, label, None)
                    };
                    b.on_click(cx.listener(move |p, _, _, cx| {
                        p.coverage_filter = i;
                        p.coverage_page = 1;
                        cx.notify();
                    }))
                }),
            ),
        )
        .child(Input::new(&self.search).small().prefix(ui::icon(IconName::Search).small()))
        .child(
            h_flex()
                .gap(px(8.))
                .child(ui::dim("Set").flex_1())
                .child(ui::dim("Photos").w(px(64.)).text_right())
                .child(ui::dim("Printings").w(px(94.)).text_right()),
        );
        for set in matches.iter().skip((page - 1) * PAGE_SIZE).take(PAGE_SIZE) {
            let tone = match set.photos {
                0 => Tone::Warning,
                1..=4 => Tone::Accent,
                _ => Tone::Success,
            };
            card = card.child(
                h_flex()
                    .gap(px(8.))
                    .child(ui::muted(set.code.clone()).w(px(54.)).flex_none())
                    .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(set.name.clone()))
                    .child(ui::muted(n0(set.photos)).text_color(ui::tone_color(tone)).w(px(64.)).text_right())
                    .child(
                        ui::muted(format!("{} / {}", n0(set.represented), n0(set.available))).w(px(94.)).text_right(),
                    ),
            );
        }
        card.child(ui::dim(if matches.is_empty() {
            "No sets match this search.".to_string()
        } else {
            format!("{} sets · Printings with photos / all shared-art printings", n0(matches.len()))
        }))
        .when(pages > 1, |el| {
            el.child(Pagination::new("set-coverage-pages").small().current_page(page).total_pages(pages).on_click(
                cx.listener(|page, target: &usize, _, cx| {
                    page.coverage_page = *target;
                    cx.notify();
                }),
            ))
        })
    }
}

fn tile(label: &'static str, count: usize) -> AnyElement {
    ui::stat_tile(label, n0(count), None)
}

fn readiness(changes: &DatasetChanges) -> Div {
    let mut card = ui::section(Some("Retraining readiness"), None, vec![]).gap(px(10.));
    if let Some(error) = &changes.error {
        return card
            .child(ui::muted(format!("Comparison unavailable. {error}")).text_color(ui::tone_color(Tone::Warning)));
    }
    let first = matches!(changes.mode, Comparison::First);
    let estimated = matches!(changes.mode, Comparison::Estimate);
    if let Some(version) = &changes.version {
        let recipe = changes
            .recipe
            .as_deref()
            .and_then(|name| super::SetRecipe::ALL.into_iter().find(|recipe| recipe.name() == name))
            .map_or("Unknown recipe", |recipe| recipe.label());
        card = card
            .child(ui::muted(format!(
                "Latest local run · {} · {} · {} training photos",
                changes.date.as_deref().unwrap_or("—"),
                recipe,
                changes.previous.map(n0).unwrap_or_else(|| "—".into())
            )))
            .child(ui::dim(version.clone()));
    }
    let added = changes.added.unwrap_or_default();
    let label = if first {
        "eligible photos"
    } else if estimated {
        "estimated new photos"
    } else {
        "new training photos"
    };
    let note = if first {
        "No completed run here yet. Train a first model or pull one in Model Sync.".to_string()
    } else if added >= TARGET {
        "Target reached. Check set coverage and sync annotations before retraining.".to_string()
    } else {
        format!("Collect {} more eligible photos to reach the suggested target.", n0(TARGET - added))
    };
    card = card
        .child(ui::heading(format!("{} / {TARGET} {label}", n0(added)), 21.))
        .child(Progress::new("set-readiness").value(100. * added.min(TARGET) as f32 / TARGET as f32))
        .child(ui::muted(note).text_color(ui::tone_color(if !first && added >= TARGET {
            Tone::Success
        } else {
            Tone::Neutral
        })));
    if let Some(reviews) = changes.reviewed_since {
        let label = if matches!(changes.mode, Comparison::Snapshot) {
            "New annotations across all imports"
        } else {
            "Imports reviewed since this run, including edits"
        };
        card = card.child(ui::dim(format!("{label} · {}", n0(reviews))));
    }
    if estimated {
        return card.child(ui::dim("Estimated from review dates. This run has no snapshot, so later edits can count as new and removals are unknown."));
    }
    if first {
        return card;
    }
    if matches!(changes.mode, Comparison::Unchanged) {
        card = card.child(ui::dim("Verified against the previous run’s dataset fingerprint. No training changes."));
    }
    card = card.child(ui::stats(vec![
        tile("New sets", changes.new_sets.unwrap_or_default()),
        tile("New printings", changes.new_printings.unwrap_or_default()),
        tile("Corrections", changes.corrected.unwrap_or_default()),
        tile("Removed", changes.removed.unwrap_or_default()),
    ]));
    if let (Some(entered), Some(left)) = (changes.entered, changes.left) {
        card = card.child(ui::dim(format!(
            "Previously reviewed photos · {} became eligible · {} left the training split",
            n0(entered),
            n0(left)
        )));
    }
    card
}

fn overview(report: &SetDashboard) -> Div {
    ui::section(Some("Training photos"), Some("Unique counts use only the photos eligible for the next run."), vec![])
        .gap(px(12.))
        .child(ui::stats(vec![
            tile("Eligible photos", report.training),
            tile("Unique cards", report.cards),
            tile("Unique sets", report.sets),
            tile("Unique printings", report.printings),

        ]))
        .child(ui::muted(format!(
            "{} training artworks · {} validation photos · {} calibration photos · {} excluded by benchmark grouping",
            n0(report.artworks),
            n0(report.validation),
            n0(report.calibration),
            n0(report.excluded)
        )))
        .child(ui::dim(format!(
            "{} reviewed development benchmark photos · Only multiple-printing choices are scored. Final test kept separate.",
            n0(report.benchmark)
        )))
}

fn difficulty(report: &SetDashboard) -> Div {
    let counts = &report.difficulty;
    let mut card = ui::section(
        Some("Review and artwork difficulty"),
        Some("All reviewed imports, including single printings."),
        vec![],
    )
    .gap(px(10.))
    .child(ui::stats(vec![
        tile("Reviewed photos", report.labelled),
        tile("Multi-set cards", report.multi_cards),
        tile("Likely promo / stamp", report.promos),
    ]));
    card = card.child(ui::muted(format!(
        "Across imports  ·  {} pending set review  ·  {} can’t tell  ·  {} proxies",
        n0(report.pending),
        n0(report.unreadable),
        n0(report.proxy)
    )));
    for (name, count) in [
        ("Single printing", counts.single),
        ("Multiple printings in one set", counts.same),
        ("2–4 sets", counts.few),
        ("5–9 sets", counts.many),
        ("10+ sets", counts.ten),
        ("Unknown artwork", counts.unknown),
    ] {
        if name == "Unknown artwork" && count == 0 {
            continue;
        }
        card = card.child(
            h_flex()
                .gap(px(8.))
                .child(ui::muted(name).flex_1())
                .child(ui::dim(format!("{:.1}%", count as f64 * 100. / report.labelled.max(1) as f64)))
                .child(ui::muted(n0(count)).w(px(60.)).text_right()),
        );
    }
    card.child(ui::dim("Each photo counts once by the number of sets sharing its artwork. Promo hints use the set and collector number."))
}
