//! Shared training dashboard. Only the owning page can start, resume or cancel work.
mod art;
mod library;

use super::model_benchmarks::{SyncScores, TrendOptions, TrendPoint, model_date, trend_chart};
use super::sync_ui::{self as layout, heading, line, link, row};
use crate::{
    events::BenchmarkModel as Model,
    rt, theme,
    ui::{self, IconName, LogView, Tone},
};
use deckino_core::{model_benchmark, services::Services};
use gpui_kit::component::{Disableable, button::Button, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq)]
pub enum Panel {
    Guide,
    History,
    Log,
    Requirements,
    Library,
    Preview,
    Recipe,
    Settings,
    Confirm,
}

#[derive(Default)]
pub struct Dashboard {
    pub panel: Option<Panel>,
    pub training: bool,
    pub progress: Option<f32>,
    pub notice: Option<(Tone, SharedString)>,
    pub library: library::Summary,
    art: Option<Arc<RenderImage>>,
    history: Vec<Run>,
    selected: Option<String>,
    loading: bool,
    error: Option<String>,
    generation: usize,
}

pub trait TrainingPage: Sized + 'static {
    const MODEL: Model;
    fn dashboard(&mut self) -> &mut Dashboard;
    fn train(&mut self, cx: &mut Context<Self>);
}

struct Run {
    version: String,
    score: Option<f64>,
    delta: Option<f64>,
}

fn history(services: &Services, model: Model) -> anyhow::Result<Vec<Run>> {
    let paths = &services.paths;
    let versions = match model {
        Model::Set => model_benchmark::set_versions(paths),
        Model::Finder | Model::Recognizer => {
            let name = if matches!(model, Model::Finder) { "extractor" } else { "artwork" };
            let mut versions = model_benchmark::model_versions(paths, name);
            versions.extend(model_benchmark::versions_without_phone_files(paths, name));
            versions.sort_by(|a, b| a.rsplit('-').next().cmp(&b.rsplit('-').next()).then_with(|| a.cmp(b)));
            versions
        }
    };
    let scores = SyncScores::load(services, &CancellationToken::new())?;
    let mut runs: Vec<Run> = Vec::new();
    for version in versions {
        let (score, delta) = scores.summary(&version, runs.last().map(|r| r.version.as_str()));
        runs.push(Run { version, score, delta });
    }
    Ok(runs)
}

impl Dashboard {
    /// Only show a percentage for work with a known denominator. Training
    /// progress describes this phase, independent of export or evaluation.
    pub fn record_progress(&mut self, event: &serde_json::Value) {
        let number = |key: &str| event[key].as_u64().unwrap_or_default() as f32;
        let (done, total) = match event["event"].as_str().unwrap_or_default() {
            "extraction_preparation_progress" => (number("completed"), number("total")),
            "prepare_progress" => (number("scanned"), number("total")),
            "extraction_evaluation_progress" => (number("completed_samples"), number("total_samples")),
            "extraction_validation_progress" => (number("batch"), number("total_batches")),
            _ => {
                let batches = number("batches").max(number("total_batches"));
                let epoch = number("phase_epoch").max(1.);
                let (epoch, epochs) = if number("phase_epochs") > 0. {
                    (epoch, number("phase_epochs"))
                } else {
                    (number("epoch").max(1.), number("epochs"))
                };
                ((epoch - 1.) * batches + number("batch"), epochs * batches)
            }
        };
        self.progress = (total > 0.).then(|| (100. * done / total).clamp(0., 100.));
    }

    pub fn refresh<T: TrainingPage>(&mut self, services: &Arc<Services>, cx: &mut Context<T>) {
        self.selected = None;
        self.generation += 1;
        let generation = self.generation;
        let services = services.clone();
        if self.art.is_none() && !self.loading {
            let source = services.clone();
            cx.spawn(async move |page, cx| {
                if let Ok(image) = rt::spawn(async move { art::render(&source, T::MODEL) }).await {
                    let _ = page.update(cx, |p, cx| {
                        p.dashboard().art = Some(image);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        self.loading = true;
        let source = services.clone();
        cx.spawn(async move |page, cx| {
            let result = rt::spawn(async move { history(&source, T::MODEL) }).await;
            let _ = page.update(cx, |p, cx| {
                let view = p.dashboard();
                if view.generation != generation {
                    return;
                }
                view.loading = false;
                view.error = None;
                match result {
                    Ok(runs) => view.history = runs,
                    Err(e) => {
                        view.history.clear();
                        view.error = Some(format!("Cannot read benchmarks. {e:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        if !matches!(T::MODEL, Model::Set) {
            cx.spawn(async move |page, cx| {
                let result = rt::spawn(async move { library::inspect(&services, T::MODEL) }).await;
                let _ = page.update(cx, |p, cx| {
                    let view = p.dashboard();
                    if view.generation != generation {
                        return;
                    }
                    view.library = result.unwrap_or_else(|e| library::Summary::failed(format!("{e:#}")));
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn select(&mut self, version: String) {
        self.selected = Some(version);
        self.panel = None;
    }

    fn scores<T: TrainingPage>(&self, current: Option<&str>, cx: &mut Context<T>) -> Div {
        let (metric, goal) = match T::MODEL {
            Model::Finder => ("Cards found", 98.),
            Model::Recognizer => ("First choice", 99.5),
            Model::Set => ("First-choice set", 95.),
        };
        let version = self.selected.as_deref().or(current);
        let selected = self.history.iter().position(|run| Some(run.version.as_str()) == version);
        let run = selected.map(|i| &self.history[i]);
        let prior = version != current;
        let title = if prior { "Selected model" } else { "Current model" };
        let mut left = v_flex()
            .child(row().child(heading(title, 21.)).child(ui::benchmark_button(T::MODEL, version.map(str::to_owned))));
        let end = selected.map_or(self.history.len(), |i| (i + 4).max(7).min(self.history.len()));
        let start = end.saturating_sub(7);
        let points = self.history[start..end]
            .iter()
            .map(|r| TrendPoint { version: &r.version, value: r.score, comparable: r.delta.is_some() })
            .collect::<Vec<_>>();
        if let Some(score) = run.and_then(|r| r.score) {
            left = left.child(
                h_flex()
                    .flex_wrap()
                    .gap(px(10.))
                    .child(heading(format!("{score:.2}%"), 36.))
                    .children(run.and_then(|r| r.delta).map(change))
                    .child(ui::muted(metric)),
            );
        } else {
            let hint = if let Some(error) = &self.error {
                error.clone()
            } else if self.loading {
                "Loading benchmark scores…".into()
            } else if version.is_none() {
                "Train a model or pull one in Model Sync.".into()
            } else {
                "No score for this run yet. Score it in Benchmarks.".into()
            };
            left = left.child(ui::muted(hint).py(px(9.)));
        }
        if points.iter().any(|p| p.value.is_some()) {
            left = left.child(trend_chart(
                &points,
                selected.map_or(usize::MAX, |i| i - start),
                TrendOptions { height: 92., target: Some(goal), ..Default::default() },
                cx,
                move |page, i, cx| {
                    let view = page.dashboard();
                    if let Some(r) = view.history.get(start + i) {
                        view.select(r.version.clone());
                        cx.notify();
                    }
                },
            ));
        } else if !self.loading && self.error.is_none() {
            left = left.child(
                ui::dim(format!("The chart tracks {metric} over the last seven runs with this benchmark.")).py(px(16.)),
            );
        }
        left.child(line()).child(
            row()
                .flex_wrap()
                .when_some(version, |el, v| {
                    el.child(ui::version_line(
                        "copy-training-model",
                        format!("{} UTC", model_date(v)),
                        v.to_owned(),
                        false,
                    ))
                })
                .when(prior, |el| {
                    el.child(link("back-current", "Current", IconName::RotateCcw).on_click(cx.listener(
                        |p, _, _, cx| {
                            p.dashboard().selected = None;
                            cx.notify();
                        },
                    )))
                })
                .child(ui::muted(format!("– –  Goal ≥ {goal}%")).text_color(theme::success())),
        )
    }

    fn runs<T: TrainingPage>(&self, current: Option<&str>, cx: &mut Context<T>) -> Div {
        v_flex()
            .when(self.history.is_empty(), |el| {
                el.child(ui::muted(self.error.clone().unwrap_or_else(|| {
                    if self.loading { "Reading runs…".into() } else { "No local runs yet.".into() }
                })))
            })
            .children(self.history.iter().enumerate().rev().map(|(i, run)| {
                let version = run.version.clone();
                row()
                    .child(link(("run", i), ui::run_time(&version), IconName::ChartLine).on_click(cx.listener(
                        move |p, _, _, cx| {
                            p.dashboard().select(version.clone());
                            cx.notify();
                        },
                    )))
                    .when(Some(run.version.as_str()) == current, |el| {
                        el.child(ui::dim("Current").text_color(theme::success()))
                    })
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .children(run.delta.map(change))
                            .child(heading(run.score.map_or_else(|| "Unscored".into(), |v| format!("{v:.2}%")), 15.)),
                    )
            }))
    }
}

fn change(delta: f64) -> Div {
    if delta.abs() < 1e-9 {
        return ui::dim("Unchanged");
    }
    let sign = if delta > 0. { "↑" } else { "↓" };
    let amount = if delta.abs() < 0.005 { "<0.01".to_owned() } else { format!("{:.2}", delta.abs()) };
    heading(format!("{sign} {amount} pts"), 14.).text_color(if delta > 0. {
        theme::success()
    } else {
        theme::warning()
    })
}

pub fn open<T: TrainingPage>(cx: &Context<T>, panel: Panel) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |page, _, _, cx| {
        page.dashboard().panel = Some(panel);
        cx.notify();
    })
}

pub fn setting(icon: IconName, color: u32, title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    let tint = theme::color(color);
    h_flex()
        .gap(px(14.))
        .min_h(px(53.))
        .py(px(5.))
        .child(
            h_flex()
                .justify_center()
                .size(px(38.))
                .flex_none()
                .rounded(px(10.))
                .text_color(tint)
                .bg(tint.opacity(0.14))
                .child(ui::icon(icon)),
        )
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .gap(px(4.))
                .child(heading(title, 15.))
                .child(ui::dim(detail).text_color(theme::text_muted())),
        )
}

pub fn clickable(
    id: &'static str,
    content: Div,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    h_flex()
        .child(content.flex_1().min_w_0())
        .id(id)
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(theme::violet().opacity(0.09)))
        .child(ui::icon(IconName::ChevronRight))
        .on_click(on_click)
}

pub fn stop(label: &'static str, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> AnyElement {
    ui::primary_button("stop-training", label, Some(IconName::CircleStop))
        .h(px(42.))
        .px(px(17.))
        .on_click(on_click)
        .into_any_element()
}

pub struct Screen<'a> {
    pub current: Option<&'a str>,
    pub ready: bool,
    pub checking: bool,
    pub busy: bool,
    pub queued: bool,
    pub resume: bool,
    pub status: SharedString,
    pub stages: &'a [ui::Stage],
    pub log: &'a Entity<LogView>,
    pub workspace: Button,
    pub secondary: Button,
    pub cancel: AnyElement,
    pub settings: Div,
    pub requirements: Div,
    pub details: Div,
    pub custom: Option<(&'static str, Div)>,
    pub label: String,
    pub run_summary: String,
    pub description: &'static str,
}

impl Screen<'_> {
    pub fn render<T: TrainingPage>(self, view: &Dashboard, window: &Window, cx: &mut Context<T>) -> Div {
        let (title, icon, guide) = match T::MODEL {
            Model::Finder => (
                "Card finder",
                IconName::Focus,
                "Mark all four corners of each complete card. Empty scenes teach the finder when to stay quiet. Synthetic cards add practice scenes from cached card images. Preview crop lets you check the result on a photo.",
            ),
            Model::Recognizer => (
                "Card recognizer",
                IconName::ScanSearch,
                "The recognizer matches the illustration to a card. Different printings can share that illustration. Finish Scryfall Sync before training. Export phone files packages the current model on the CPU.",
            ),
            Model::Set => (
                "Set identifier",
                IconName::Layers,
                "When several printings share an illustration, this model looks at smaller details like the set symbol. Use Set coverage to find sets that need more labelled photos. The suggested photo target is optional.",
            ),
        };
        let active = self.busy && !self.checking;
        let waiting = active && self.status.as_ref() == super::runner::QUEUED_STATUS;
        let training = active && view.training && !waiting;
        let eyebrow = if self.checking {
            "CHECKING REQUIREMENTS"
        } else if waiting {
            "QUEUED"
        } else if training {
            "TRAINING IN PROGRESS"
        } else if active {
            "WORKING"
        } else if !self.ready {
            "SETUP REQUIRED"
        } else if self.resume {
            "READY TO RESUME"
        } else {
            "READY TO TRAIN"
        };
        let label = if self.queued && self.ready {
            "Queue training".to_owned()
        } else if self.resume {
            "Resume training".to_owned()
        } else {
            self.label
        };
        let mut actions = h_flex();
        if self.busy {
            actions = actions.child(self.cancel);
        } else {
            actions = actions.child(
                ui::primary_button(
                    "start-training",
                    label.clone(),
                    Some(if self.queued { IconName::ListPlus } else { IconName::Play }),
                )
                .h(px(42.))
                .px(px(17.))
                .font_weight(FontWeight::SEMIBOLD)
                .disabled(!self.ready || self.checking)
                .on_click(open(cx, Panel::Confirm)),
            );
        }
        actions = if active {
            actions.child(
                ui::secondary_button("view-settings", "Run settings", Some(IconName::ListChecks))
                    .h(px(42.))
                    .on_click(open(cx, Panel::Settings)),
            )
        } else {
            actions.child(self.secondary.h(px(42.)).px(px(15.)))
        };
        let hero = layout::hero(
            window,
            layout::Artwork::Training(view.art.clone(), icon, active || self.checking),
            eyebrow,
            title.into(),
            if training && let Some(percent) = view.progress {
                format!("{percent:.0}% · {}", self.status)
            } else if active {
                self.status.to_string()
            } else {
                self.description.into()
            },
            actions,
        );
        let mut page = layout::page("training-dashboard").child(hero);
        if let Some((tone, message)) = &view.notice {
            page = page.child(layout::notice(*tone, message.clone()).mx(px(32.)).mt(px(12.)).child(
                ui::icon_button("dismiss-training-notice", IconName::X, "Dismiss").on_click(cx.listener(
                    |p, _, _, cx| {
                        p.dashboard().notice = None;
                        cx.notify();
                    },
                )),
            ));
        }
        let settings = self.settings;
        let right = if training {
            let mut header = row().child(heading("Training stages", 21.));
            if let Some(i) = self.stages.iter().position(|s| s.status.as_ref() == "Running") {
                header = header.child(ui::muted(format!("Stage {} of {}", i + 1, self.stages.len())));
            }
            v_flex()
                .child(header)
                .child(ui::step_list("training-stages", self.stages))
                .when_some(view.progress, |el, value| {
                    el.child(gpui_kit::component::progress::Progress::new("training-progress").value(value))
                })
        } else {
            v_flex().child(
                row()
                    .flex_wrap()
                    .child(heading(if self.resume { "Unfinished run" } else { "Next training run" }, 21.))
                    .child(
                        link("training-requirements", "Requirements", IconName::Stethoscope)
                            .on_click(open(cx, Panel::Requirements)),
                    ),
            )
        };
        let right = if training { right } else { right.child(settings) };
        page = page.child(layout::columns(window, view.scores(self.current, cx), right));
        let open_log = || {
            let log = self.log.clone();
            cx.listener(move |p, _, _, cx| {
                log.update(cx, |l, cx| l.expand(cx));
                p.dashboard().panel = Some(Panel::Log);
                cx.notify();
            })
        };
        if active {
            let lines = &self.log.read(cx).lines;
            page = page.child(
                v_flex()
                    .mx(px(32.))
                    .py(px(12.))
                    .gap(px(5.))
                    .flex_none()
                    .border_t_1()
                    .border_color(theme::hairline())
                    .child(
                        row()
                            .child(heading("Latest activity", 17.))
                            .child(link("full-log", "Full log", IconName::Terminal).on_click(open_log())),
                    )
                    .children(lines.iter().rev().take(3).rev().map(|line| ui::muted(line.clone()).truncate())),
            );
        }
        let readiness = if self.checking {
            "Checking this PC…"
        } else if self.ready {
            "GPU ready · CUDA"
        } else {
            "Review setup"
        };
        page = page.child(
            layout::footer()
                .flex_wrap()
                .child(
                    link(
                        "gpu-ready",
                        readiness,
                        if self.ready { IconName::CircleCheck } else { IconName::Stethoscope },
                    )
                    .text_color(if self.ready { theme::success() } else { theme::warning() })
                    .on_click(open(cx, Panel::Requirements)),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .child(
                            link("training-guide", "Training guide", IconName::BookOpen)
                                .on_click(open(cx, Panel::Guide)),
                        )
                        .child(self.workspace)
                        .child(
                            link("run-history", "Run history", IconName::RotateCcw).on_click(open(cx, Panel::History)),
                        )
                        .when(!active, |el| {
                            el.child(link("training-log", "Activity log", IconName::Terminal).on_click(open_log()))
                        }),
                ),
        );
        let root = div().relative().size_full().child(page);
        let Some(panel) = view.panel else { return root };
        let height = (f32::from(window.viewport_size().height) - 220.).clamp(225., 550.);
        let (caption, content) = match panel {
            Panel::Guide => {
                let chart = "Select a dot to inspect a run. The dashed line is the goal. A one-point increase means a score went from 97% to 98%, for example. Gaps mean a score is missing or the test samples changed.";
                let jobs = "Check Requirements before training. Training waits if another task owns the workspace. You can cancel and resume from saved checkpoints. Percentages show progress within the current phase.";
                let guide = v_flex()
                    .child(heading(title, 18.))
                    .child(ui::muted(guide))
                    .child(heading("Reading the chart", 17.))
                    .child(ui::muted(chart))
                    .child(heading("Running a job", 17.))
                    .child(ui::muted(jobs));
                ("Training guide", guide)
            }
            Panel::History => {
                ("Run history", v_flex().child(self.details).child(line()).child(view.runs(self.current, cx)))
            }
            Panel::Log => (
                "Activity log",
                v_flex().when(!self.log.read(cx).lines.is_empty(), |el| el.h(px(height))).child(self.log.clone()),
            ),
            Panel::Requirements => ("Training requirements", self.requirements),
            Panel::Settings | Panel::Confirm => {
                let mut body = v_flex().child(heading(title, 18.)).child(ui::muted(self.run_summary));
                if panel == Panel::Confirm {
                    if self.resume {
                        body = body.child(ui::muted("Continue from saved stages and checkpoints."));
                    }
                    if self.queued {
                        body = body.child(ui::muted("Training will start when the workspace is available."));
                    }
                    let message = "Training uses this PC’s GPU. Completed runs are shared if the bucket is connected.";
                    let start = ui::primary_button("confirm-training", label, Some(IconName::Play))
                        .disabled(self.busy || self.checking || !self.ready)
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.dashboard().panel = None;
                            page.dashboard().progress = None;
                            page.train(cx);
                        }));
                    body = body.child(ui::muted(message)).child(h_flex().justify_end().child(start));
                }
                ("Run settings", body)
            }
            _ => self.custom.unwrap_or_else(|| ("Training photos", view.library.details())),
        };
        let close =
            ui::icon_button("close-training-panel", IconName::X, "Close").on_click(cx.listener(|p, _, _, cx| {
                p.dashboard().panel = None;
                cx.notify();
            }));
        root.child(layout::dialog(caption, close, content))
    }
}
