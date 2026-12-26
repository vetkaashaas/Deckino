//! Set Identifier: trains the model that tells apart the printings sharing one artwork, from Scryfall's images of
//! every paper printing plus the photos labelled on Set Annotation, on an NVIDIA GPU (the laptop: never this AMD PC).

mod dashboard;

use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use deckino_core::coordinator::KeepAwake;
use deckino_core::error::{check, is_cancelled};
use deckino_core::identity_production_workflow::ProductionWorkflowOutcome;
use deckino_core::n0;
use deckino_core::services::Services;
use deckino_core::set_dashboard::SetDashboard;
use deckino_core::set_identifier_workflow::{EPOCHS, SetIdentifierSnapshot, SetRecipe, SetRunOptions};
use deckino_core::training_environment::{CudaTrainingProfile, TrainingEnvironmentService};
use deckino_core::training_run_sync::TrainingRunSyncService;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::extraction_training::{MAXIMUM_LOG_LINES, display_line, to_stages};
use super::runner::{QUEUED_STATUS, share_run};
use super::{
    sync_ui::{line, link},
    training_ui::{self as training, Dashboard, Panel as Dialog, Screen, TrainingPage, clickable, open, setting},
};
use crate::shell::PageEntry;
use crate::ui::{self, IconName, LogView, Tone};
use crate::{events, rt};
use dashboard::Panel;

const DISPLAY_NAME: &str = "Set Identifier";
const DESCRIPTION: &str = "Distinguish printings that share the same artwork.";

pub fn entry(services: Arc<Services>, window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| SetTrainingPage::new(services, window, cx));
    let opened = page.clone();
    let left = page.clone();
    PageEntry {
        key: "setTraining",
        name: DISPLAY_NAME.into(),
        icon: IconName::Layers,
        view: page.into(),
        opened: Some(Rc::new(move |_, cx| opened.update(cx, |page, cx| page.refresh(cx)))),
        left: Some(Rc::new(move |cx| {
            left.update(cx, |page, _| {
                page.visible = false;
                page.stop_dashboard();
            })
        })),
    }
}

enum Update {
    Line(String, Option<Value>),
    Status(String),
    Profile(Option<CudaTrainingProfile>, bool, Option<&'static str>),
    Snapshot(SetIdentifierSnapshot),
}

#[derive(Clone)]
struct Feed {
    tx: UnboundedSender<Update>,
    services: Arc<Services>,
}

impl Feed {
    fn send(&self, update: Update) {
        let _ = self.tx.unbounded_send(update);
    }

    fn line(&self, line: &str, parsed: Option<&Value>) {
        self.services.log.information("set-training", line);
        self.send(Update::Line(line.to_string(), parsed.cloned()));
    }
}

struct SetTrainingPage {
    view: Dashboard,
    services: Arc<Services>,
    log: Entity<LogView>,
    status: SharedString,
    profile: Option<CudaTrainingProfile>,
    environment_ready: bool,
    blocker: Option<&'static str>,
    checked: bool,
    snapshot: Option<SetIdentifierSnapshot>,
    early_stop: bool,
    /// current-set.json, read with the snapshot: never from render.
    current_model: Option<String>,
    current_scores: Option<Value>,
    visible: bool,
    panel: Panel,
    report: Option<SetDashboard>,
    report_error: Option<String>,
    report_cancel: Option<CancellationToken>,
    search: Entity<InputState>,
    coverage_page: usize,
    coverage_filter: usize,
    _search_subscription: Subscription,
    is_busy: bool,
    cancel: Option<CancellationToken>,
}

impl SetTrainingPage {
    fn new(services: Arc<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let log = cx.new(|_| LogView::new("", Some(services.paths.logs_root.clone())).bounded(MAXIMUM_LOG_LINES));
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search by set name or code").clean_on_escape());
        let subscription = cx.subscribe_in(&search, window, |page, _, event: &InputEvent, _, cx| {
            if let InputEvent::Change = event {
                page.coverage_page = 1;
                cx.notify();
            }
        });
        Self {
            services,
            view: Dashboard::default(),
            log,
            status: "Checking for an NVIDIA GPU…".into(),
            profile: None,
            environment_ready: false,
            blocker: None,
            checked: false,
            snapshot: None,
            early_stop: false,
            current_model: None,
            current_scores: None,
            visible: false,
            panel: Panel::Dataset,
            report: None,
            report_error: None,
            report_cancel: None,
            search,
            coverage_page: 1,
            coverage_filter: 0,
            _search_subscription: subscription,
            is_busy: false,
            cancel: None,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.is_busy {
            self.view.refresh(&self.services, cx);
        }
        self.visible = true;
        self.refresh_snapshot(cx);
        self.refresh_dashboard(cx);
        if !self.checked && !self.is_busy {
            self.checked = true;
            self.check_requirements(cx);
        }
    }

    fn refresh_snapshot(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let inspect = rt::spawn(async move {
            let snapshot = services.set_workflow.inspect()?;
            let current = services.set_suggestions.current_model();
            let scores = current.as_ref().and_then(|version| {
                let path = services.paths.artifact_root(version).join("set-evaluation.json");
                serde_json::from_slice(&std::fs::read(path).ok()?).ok()
            });
            Ok((snapshot, current, scores))
        });
        cx.spawn(async move |this, cx| {
            let result = inspect.await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok((snapshot, current, scores)) => {
                        (page.snapshot, page.current_model, page.current_scores) = (Some(snapshot), current, scores);
                    }
                    Err(error) => page.status = format!("Could not read the last run: {error:#}").into(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn check_requirements(&mut self, cx: &mut Context<Self>) {
        self.environment_ready = false;
        self.start("Checking Python, CUDA, and disk space…", cx, |services, feed, cancel| async move {
            let readiness =
                services.training_environment.check(&|line, parsed| feed.line(line, parsed), &cancel).await?;
            let profile = match (readiness.gpu_index, &readiness.gpu_name, readiness.vram_mib) {
                (Some(index), Some(name), Some(vram)) => {
                    Some(TrainingEnvironmentService::create_training_profile(index, name, vram))
                }
                _ => None,
            };
            let ready = readiness.ready();
            feed.send(Update::Profile(profile, ready, super::runner::training_blocker(&readiness)));
            Ok("Requirements checked".into())
        });
    }

    fn run_options(&self) -> SetRunOptions {
        match self.snapshot.as_ref().filter(|s| s.unfinished) {
            Some(run) => SetRunOptions { recipe: run.recipe, early_stop: run.early_stop },
            None => SetRunOptions { recipe: SetRecipe::Combined, early_stop: self.early_stop },
        }
    }

    fn start_training(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.stop_dashboard();
        self.panel = Panel::Dataset;
        let options = self.run_options();
        let profile = self.profile.clone();
        self.start("Training the set identifier…", cx, move |services, feed, cancel| async move {
            let profile = profile.ok_or_else(|| anyhow!("Check requirements to select a compatible NVIDIA GPU."))?;
            let _awake = KeepAwake::new();
            let lease = services.coordinator.wait(&cancel, || feed.send(Update::Status(QUEUED_STATUS.into()))).await?;
            check(&cancel)?;
            let label = options.recipe.label();
            let status = format!("Training {label}");
            feed.line(&status, None);
            feed.send(Update::Status(status));
            let line_feed = feed.clone();
            let on_line = move |line: &str, parsed: Option<&Value>| line_feed.line(line, parsed);
            let on_progress = |snapshot: SetIdentifierSnapshot| feed.send(Update::Snapshot(snapshot));
            let snapshot = services.set_workflow.run(&profile, options, &on_line, Some(&on_progress), &cancel).await?;
            // Upload only reads the ZIP. Let the next workspace operation start.
            drop(lease);
            feed.send(Update::Snapshot(snapshot.clone()));
            let (ProductionWorkflowOutcome::Passed | ProductionWorkflowOutcome::Warning, Some(path), Some(version)) =
                (snapshot.outcome, &snapshot.export_path, &snapshot.model_version)
            else {
                return Err(anyhow!("{label} did not complete. {}", snapshot.summary));
            };
            let shared = share_run(
                &services,
                TrainingRunSyncService::SET_KIND,
                version,
                path,
                &|status| feed.send(Update::Status(status)),
                &|line| feed.line(line, None),
                &cancel,
            )
            .await;
            let summary = format!("{}{shared}", snapshot.summary);
            feed.line(&format!("{label} · {summary}"), None);
            check(&cancel)?;
            Ok(summary)
        });
    }

    fn start_fresh(&mut self, cx: &mut Context<Self>) {
        let Some(version) = self.snapshot.as_ref().filter(|s| s.unfinished).and_then(|s| s.model_version.clone())
        else {
            return;
        };
        let answer = events::ask(
            cx,
            "Start fresh?",
            format!(
                "Archive {version}? You won't be able to resume this run from Toolbox. \
                 Your checkpoints, logs, photos, annotations and current model will stay on disk. Select Train Combined to start a new run."
            ),
            "Start Fresh",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |page, cx| {
                page.start("Archiving the unfinished run…", cx, move |services, feed, _| async move {
                    let _lease = services.coordinator.acquire("Start Fresh")?;
                    services.set_workflow.clear_unfinished_run(&version)?;
                    feed.send(Update::Snapshot(services.set_workflow.inspect()?));
                    Ok("Previous run archived. Ready to train Combined.".into())
                });
            });
        })
        .detach();
    }

    /// One job at a time; its result becomes the status line.
    fn start<Fut>(
        &mut self,
        working: &str,
        cx: &mut Context<Self>,
        action: impl FnOnce(Arc<Services>, Feed, CancellationToken) -> Fut,
    ) where
        Fut: std::future::Future<Output = Result<String>> + Send + 'static,
    {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.view.notice = None;
        self.status = working.to_string().into();
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        cx.notify();
        let (tx, mut updates) = rt::channel();
        let job = rt::spawn(action(self.services.clone(), Feed { tx, services: self.services.clone() }, cancel));
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.next().await {
                if this.update(cx, |page, cx| page.apply(update, cx)).is_err() {
                    return;
                }
            }
            let result = job.await;
            let _ = this.update(cx, |page, cx| {
                let failed = result.is_err();
                match result {
                    Ok(status) => page.status = status.into(),
                    Err(error) if is_cancelled(&error) => page.status = "Cancelled.".into(),
                    Err(error) => {
                        page.status = format!("Failed: {error:#}").into();
                        let line = format!("{error:?}");
                        events::report_error(cx, &page.services.log, "setTraining.run", &error);
                        page.log.update(cx, |log, cx| log.push(line, cx));
                    }
                }
                page.is_busy = false;
                page.cancel = None;
                page.refresh_snapshot(cx);
                if failed || page.view.training || page.status.starts_with("Previous run") {
                    page.view.notice = Some((if failed { Tone::Warning } else { Tone::Success }, page.status.clone()));
                }
                if page.view.training {
                    page.view.refresh(&page.services, cx);
                    page.view.training = false;
                    page.refresh_dashboard(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Line(line, parsed) => {
                if let Some(progress) = parsed.as_ref()
                    && let Some(status) = training_status(progress)
                {
                    self.view.record_progress(progress);
                    self.status = super::with_training_eta(progress, status).into();
                }
                self.log.update(cx, |log, cx| log.push(display_line(&line, parsed.as_ref()), cx));
            }
            Update::Status(status) => {
                self.view.progress = None;
                self.status = status.into();
            }
            Update::Profile(profile, ready, blocker) => {
                self.blocker = blocker;
                self.profile = profile;
                self.environment_ready = ready;
            }
            Update::Snapshot(snapshot) => {
                self.view.progress = None;
                if !snapshot.unfinished && snapshot.export_path.is_some() {
                    self.current_model = snapshot.model_version.clone();
                    self.current_scores = snapshot.evaluation.clone();
                }
                self.snapshot = Some(snapshot);
            }
        }
        cx.notify();
    }
}

/// The status line a training event stands for.
fn training_status(event: &Value) -> Option<String> {
    let int = |key: &str| event[key].as_i64().unwrap_or(0);
    Some(match event.get("event")?.as_str()? {
        "set_dataset" => format!(
            "{} printings in {} shared artworks, {} labelled photos",
            n0(int("printings")),
            n0(int("artworks")),
            n0(int("training_photos"))
        ),
        "set_epoch_completed" => {
            format!("Epoch {} / {} · loss {:.3}", int("epoch"), int("epochs"), event["loss"].as_f64().unwrap_or(0.))
        }
        "set_training_progress" => format!(
            "Epoch {} / {} · batch {} / {} · loss {:.3}",
            int("epoch"),
            int("epochs"),
            n0(int("batch")),
            n0(int("batches")),
            event["loss"].as_f64().unwrap_or(0.)
        ),
        "set_early_stopped" => {
            format!("Stopped at epoch {} · best epoch {}", int("completed_epoch"), int("best_epoch"))
        }
        "set_references_embedded" => format!("Embedded {} printing faces", n0(int("faces"))),
        _ => return None,
    })
}

/// The share right on one evaluation section, and how many it was scored on.
fn score_row(evaluation: Option<&Value>, key: &str, label: &str) -> AnyElement {
    let section = evaluation.and_then(|evaluation| evaluation.get(key));
    let count = section.and_then(|s| s.get("count")).and_then(Value::as_i64).unwrap_or(0);
    let top1 = section.and_then(|s| s.get("top1")).and_then(Value::as_f64);
    let value = match top1 {
        Some(top1) if count > 0 => format!("{:.1}%", top1 * 100.),
        _ => "–".into(),
    };
    let caption = if count > 0 { n0(count) } else { "—".into() };
    h_flex()
        .gap(px(8.))
        .child(ui::muted(label.to_owned()).flex_1())
        .child(ui::dim(caption))
        .child(ui::heading(value, 15.).w(px(65.)).text_right())
        .into_any_element()
}

impl TrainingPage for SetTrainingPage {
    const MODEL: events::BenchmarkModel = events::BenchmarkModel::Set;
    fn dashboard(&mut self) -> &mut Dashboard {
        &mut self.view
    }
    fn train(&mut self, cx: &mut Context<Self>) {
        self.view.notice = None;
        self.view.training = true;
        self.start_training(cx);
    }
}

impl Render for SetTrainingPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        self.log.update(cx, |log, _| log.title = status);
        let queue = !self.is_busy && self.services.coordinator.is_busy();
        let unfinished = self.snapshot.as_ref().is_some_and(|s| s.unfinished);
        let SetRunOptions { recipe, early_stop } = self.run_options();
        let snapshot = self.snapshot.as_ref();
        let evaluation = snapshot
            .and_then(|snapshot| snapshot.evaluation.as_ref())
            .filter(|_| snapshot.is_some_and(|s| s.model_version == self.current_model))
            .or(self.current_scores.as_ref());
        let detail = match (&self.profile, self.environment_ready) {
            (Some(profile), true) => format!("{} · batch {}", profile.gpu_name, profile.batch_size),
            (Some(_), false) => self.blocker.unwrap_or("Run Check requirements to verify setup.").into(),
            (None, _) => "No compatible NVIDIA GPU detected. You can pull a trained model in Model Sync.".into(),
        };
        let readiness = ui::training_readiness(
            self.is_busy && !self.view.training,
            self.profile.is_some() && self.environment_ready,
            detail,
        );
        let model_detail = match evaluation.and_then(|v| v["recipe"].as_str()) {
            Some(name) => format!("Recipe · {}", ui::recipe_label(name)),
            None => "Set identifier".to_string(),
        };
        let summary = ui::current_model(self.current_model.as_deref(), model_detail, vec![]);
        let scores = v_flex()
            .gap(px(2.))
            .pt(px(6.))
            .border_t_1()
            .border_color(crate::theme::hairline())
            .child(ui::heading("Exact printing accuracy", 15.))
            .child(score_row(evaluation, "synthetic", "Scryfall scans"))
            .child(score_row(evaluation, "real_validation", "Held-out photos"))
            .child(score_row(evaluation, "benchmark", "Benchmark photos"));
        let scores = scores.when_some(evaluation.filter(|e| e["recipe"].is_string()), |el, report| {
            el.child(ui::dim(format!(
                "{} calibration photos · confidence scale {}",
                report["calibration_photos"].as_u64().map_or_else(|| "—".to_string(), |n| n0(n as usize)),
                report["confidence_scale"].as_f64().map_or_else(|| "—".to_string(), |n| format!("{n:.1}"))
            )))
        });
        let summary = summary.when(evaluation.is_some(), |el| el.child(scores));
        let requirements = v_flex().child(readiness).child(
            ui::secondary_button("set-check", "Check requirements", Some(IconName::Stethoscope))
                .disabled(self.is_busy)
                .on_click(cx.listener(|p, _, _, cx| p.check_requirements(cx))),
        );
        let recipe_detail = match recipe {
            SetRecipe::Combined => "Balances sets, details and difficult pairs",
            SetRecipe::Baseline => "Standard printing recognition",
            SetRecipe::Balanced => "Balances examples across sets",
            SetRecipe::Details => "Emphasizes fine printing details",
            SetRecipe::Hard => "Focuses on difficult pairs",
        };
        let mut settings = v_flex()
            .gap(px(9.))
            .child(clickable(
                "set-changes",
                self.photo_summary(),
                cx.listener(|p, _, _, cx| {
                    p.panel = Panel::Dataset;
                    p.view.panel = Some(Dialog::Library);
                    cx.notify();
                }),
            ))
            .child(line())
            .child(clickable(
                "set-recipe",
                setting(IconName::Layers, 0xb882ff, format!("{} recipe", recipe.label()), recipe_detail),
                open(cx, Dialog::Recipe),
            ))
            .child(line())
            .child(
                setting(
                    IconName::RotateCcw,
                    0x56efde,
                    "Early stopping",
                    if early_stop {
                        format!("Up to {EPOCHS} epochs · Check from epoch 12")
                    } else {
                        format!("Train all {EPOCHS} epochs")
                    },
                )
                .child(
                    Switch::new("set-early-stop").checked(early_stop).disabled(self.is_busy || unfinished).on_click(
                        cx.listener(|page, enabled: &bool, _, cx| {
                            page.early_stop = *enabled;
                            cx.notify();
                        }),
                    ),
                ),
            );
        if let Some(run) = snapshot.filter(|s| s.unfinished && !self.is_busy) {
            settings = settings.child(ui::muted(run.summary.clone())).child(
                link("set-start-fresh", "Start fresh", IconName::RotateCcw)
                    .disabled(queue)
                    .on_click(cx.listener(|p, _, _, cx| p.start_fresh(cx))),
            );
        }
        let custom = match self.view.panel {
            Some(Dialog::Library) => {
                let height = (f32::from(window.viewport_size().height) - 220.).clamp(280., 640.);
                Some(("Training photos", v_flex().h(px(height)).child(self.dashboard_panel(cx))))
            }
            Some(Dialog::Recipe) => {
                let resume = "New runs use Combined. Resuming keeps the saved recipe and early stopping setting.";
                let stop = "Checks begin at epoch 12. Early stopping ends the run after five epochs without improvement on validation photos.";
                let content = v_flex()
                    .child(ui::heading(recipe.label(), 20.))
                    .child(ui::muted(recipe_detail))
                    .child(ui::muted(resume))
                    .child(ui::muted(stop));
                Some(("Training recipe", content))
            }
            _ => None,
        };
        let stages = snapshot.map(|s| to_stages(&s.stages)).unwrap_or_default();
        Screen {
            current: self.current_model.as_deref(),
            ready: self.environment_ready && self.profile.is_some() && snapshot.is_some(),
            checking: self.is_busy && !self.view.training,
            busy: self.is_busy,
            queued: queue,
            resume: unfinished,
            status: self.status.clone(),
            stages: &stages,
            log: &self.log,
            workspace: link("set-open-folder", "Workspace", IconName::FolderOpen)
                .on_click(cx.listener(|p, _, _, _| events::open_folder(&p.services.paths.artifacts_root))),
            secondary: ui::secondary_button("set-coverage", "Set coverage", Some(IconName::Layers)).on_click(
                cx.listener(|p, _, _, cx| {
                    p.panel = Panel::Coverage;
                    p.view.panel = Some(Dialog::Library);
                    cx.notify();
                }),
            ),
            cancel: training::stop(
                if self.view.training { "Stop training" } else { "Cancel" },
                cx.listener(|p, _, _, _| {
                    if let Some(token) = &p.cancel {
                        token.cancel();
                    }
                }),
            ),
            settings,
            requirements,
            details: summary,
            custom,
            label: format!("Train {}", recipe.label()),
            run_summary: format!(
                "{} · {EPOCHS} epochs · Early stopping {}",
                recipe.label(),
                if early_stop { "on" } else { "off" }
            ),
            description: DESCRIPTION,
        }
        .render(&self.view, window, cx)
    }
}
