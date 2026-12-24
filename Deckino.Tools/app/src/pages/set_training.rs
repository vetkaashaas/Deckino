//! Set Identifier: trains the model that tells apart the printings sharing one artwork, from Scryfall's images of
//! every paper printing plus the photos labelled on Set Annotation, on an NVIDIA GPU (the laptop: never this AMD PC).

use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use deckino_core::coordinator::KeepAwake;
use deckino_core::error::is_cancelled;
use deckino_core::identity_production_workflow::ProductionWorkflowOutcome;
use deckino_core::n0;
use deckino_core::services::Services;
use deckino_core::set_identifier_workflow::{EPOCHS, SetIdentifierSnapshot, SetRecipe};
use deckino_core::training_environment::{CudaTrainingProfile, TrainingEnvironmentService};
use deckino_core::training_run_sync::TrainingRunSyncService;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::component::{Disableable, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::extraction_training::{MAXIMUM_LOG_LINES, display_line, to_stages};
use super::runner::{QUEUED_STATUS, share_run};
use crate::shell::PageEntry;
use crate::ui::{self, IconName, LogView, Tone};
use crate::{events, rt};

const DISPLAY_NAME: &str = "Set Identifier";
const DESCRIPTION: &str = "Train the model that picks the exact printing among the ones sharing an artwork, on an NVIDIA GPU. It learns from Scryfall's images of every printing and the photos labelled on Set Annotation.";

pub fn entry(services: Arc<Services>, _window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| SetTrainingPage::new(services, cx));
    let opened = page.clone();
    PageEntry {
        key: "setTraining",
        name: DISPLAY_NAME.into(),
        icon: IconName::Layers,
        view: page.into(),
        opened: Some(Rc::new(move |_, cx| opened.update(cx, |page, cx| page.refresh(cx)))),
        left: None,
    }
}

enum Update {
    Line(String, Option<Value>),
    Status(String),
    Profile(Option<CudaTrainingProfile>, bool),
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
    services: Arc<Services>,
    log: Entity<LogView>,
    status: SharedString,
    profile: Option<CudaTrainingProfile>,
    environment_ready: bool,
    checked: bool,
    snapshot: Option<SetIdentifierSnapshot>,
    recipe: SetRecipe,
    /// current-set.json, read with the snapshot: never from render.
    current_model: Option<String>,
    is_busy: bool,
    cancel: Option<CancellationToken>,
}

impl SetTrainingPage {
    fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        let log = cx.new(|_| LogView::new("", Some(services.paths.logs_root.clone())).bounded(MAXIMUM_LOG_LINES));
        Self {
            services,
            log,
            status: "Checking for an NVIDIA GPU…".into(),
            profile: None,
            environment_ready: false,
            checked: false,
            snapshot: None,
            recipe: SetRecipe::default(),
            current_model: None,
            is_busy: false,
            cancel: None,
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_snapshot(cx);
        if !self.checked && !self.is_busy {
            self.checked = true;
            self.check_requirements(cx);
        }
    }

    fn refresh_snapshot(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let inspect = rt::spawn(async move {
            services.set_workflow.inspect().map(|snapshot| (snapshot, services.set_suggestions.current_model()))
        });
        cx.spawn(async move |this, cx| {
            let result = inspect.await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok((snapshot, current)) => (page.snapshot, page.current_model) = (Some(snapshot), current),
                    Err(error) => page.status = format!("Could not read the last run: {error:#}").into(),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn check_requirements(&mut self, cx: &mut Context<Self>) {
        self.start("Checking Python, CUDA, and disk space…", cx, |services, feed, cancel| async move {
            let readiness = services.training_environment.check(&|line, parsed| feed.line(line, parsed), &cancel).await?;
            let profile = match (readiness.gpu_index, &readiness.gpu_name, readiness.vram_mib) {
                (Some(index), Some(name), Some(vram)) => {
                    Some(TrainingEnvironmentService::create_training_profile(index, name, vram))
                }
                _ => None,
            };
            let ready = readiness.ready();
            feed.send(Update::Profile(profile.clone(), ready));
            Ok(match (profile, ready) {
                (Some(profile), true) => format!("Ready to train on {}.", profile.gpu_name),
                (None, _) => "No NVIDIA GPU here: train the set identifier on the laptop.".into(),
                _ => "The training runtime isn't ready: install it on Embedding Training.".into(),
            })
        });
    }

    fn train(&mut self, cx: &mut Context<Self>) {
        let profile = self.profile.clone();
        let recipe = self.recipe;
        self.start("Training the set identifier…", cx, move |services, feed, cancel| async move {
            let profile = profile.ok_or_else(|| anyhow!("Check requirements to select a compatible NVIDIA GPU."))?;
            let _awake = KeepAwake::new();
            let lease = services.coordinator.wait(&cancel, || feed.send(Update::Status(QUEUED_STATUS.into()))).await?;
            feed.send(Update::Status("Training the set identifier…".into()));
            let line_feed = feed.clone();
            let on_line = move |line: &str, parsed: Option<&Value>| line_feed.line(line, parsed);
            let on_progress = |snapshot: SetIdentifierSnapshot| feed.send(Update::Snapshot(snapshot));
            let snapshot = services.set_workflow.run(&profile, recipe, &on_line, Some(&on_progress), &cancel).await?;
            feed.send(Update::Snapshot(snapshot.clone()));
            drop(lease);
            let shared = match (snapshot.outcome, &snapshot.export_path, &snapshot.model_version) {
                (ProductionWorkflowOutcome::Passed | ProductionWorkflowOutcome::Warning, Some(path), Some(version)) => {
                    share_run(
                        &services,
                        TrainingRunSyncService::SET_KIND,
                        version,
                        path,
                        &|status| feed.send(Update::Status(status)),
                        &|line| feed.line(line, None),
                        &cancel,
                    )
                    .await
                }
                _ => String::new(),
            };
            Ok(format!("{}{shared}", snapshot.summary))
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
                "Archive {version} and unlock recipe selection? You won't be able to resume this run from Toolbox. \
                 Your checkpoints, logs, photos, annotations and current model will stay on disk. Training starts when you click Train."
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
                    Ok("Previous run archived. Choose a recipe and click Train.".into())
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
                cx.notify();
            });
        })
        .detach();
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Line(line, parsed) => {
                if let Some(status) = parsed.as_ref().and_then(training_status) {
                    self.status = status.into();
                }
                self.log.update(cx, |log, cx| log.push(display_line(&line, parsed.as_ref()), cx));
            }
            Update::Status(status) => self.status = status.into(),
            Update::Profile(profile, ready) => {
                self.profile = profile;
                self.environment_ready = ready;
            }
            Update::Snapshot(snapshot) => self.snapshot = Some(snapshot),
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
        "set_references_embedded" => format!("Embedded {} printing faces", n0(int("faces"))),
        _ => return None,
    })
}

/// The share right on one evaluation section, and how many it was scored on.
fn section_tile(evaluation: Option<&Value>, key: &str, label: &str) -> AnyElement {
    let section = evaluation.and_then(|evaluation| evaluation.get(key));
    let count = section.and_then(|s| s.get("count")).and_then(Value::as_i64).unwrap_or(0);
    let top1 = section.and_then(|s| s.get("top1")).and_then(Value::as_f64);
    let value = match top1 {
        Some(top1) if count > 0 => format!("{:.1}%", top1 * 100.),
        _ => "–".into(),
    };
    let caption = if count > 0 { format!("of {} right", n0(count)) } else { "none yet".into() };
    ui::stat_tile(label.to_string(), value, Some(&caption))
}

impl Render for SetTrainingPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status.clone();
        self.log.update(cx, |log, _| log.title = status);
        let queue = !self.is_busy && self.services.coordinator.is_busy();
        let can_train = !self.is_busy && self.environment_ready && self.profile.is_some();
        let unfinished = self.snapshot.as_ref().is_some_and(|snapshot| snapshot.unfinished);
        let mut actions = vec![
            ui::icon_button("set-open-folder", IconName::FolderOpen, "Open the training folder")
                .on_click(cx.listener(|page, _, _, _| events::open_folder(&page.services.paths.artifacts_root)))
                .into_any_element(),
            ui::secondary_button("set-check", "Check requirements", Some(IconName::Stethoscope))
                .disabled(self.is_busy)
                .on_click(cx.listener(|page, _, _, cx| page.check_requirements(cx)))
                .into_any_element(),
        ];
        if unfinished && !self.is_busy {
            actions.push(
                ui::secondary_button("set-start-fresh", "Start Fresh", Some(IconName::RotateCcw))
                    .disabled(queue)
                    .on_click(cx.listener(|page, _, _, cx| page.start_fresh(cx)))
                    .into_any_element(),
            );
        }
        actions.push(ui::run_button(
            "set-train",
            self.is_busy,
            if queue { IconName::ListPlus } else { IconName::Play },
            if queue {
                "Queue"
            } else if unfinished {
                "Resume"
            } else {
                "Train"
            },
            !can_train,
            false,
            cx.listener(|page, _, _, cx| page.train(cx)),
            cx.listener(|page, _, _, _| {
                if let Some(cancel) = &page.cancel {
                    cancel.cancel();
                }
            }),
        ));

        let snapshot = self.snapshot.as_ref();
        let evaluation = snapshot.and_then(|snapshot| snapshot.evaluation.as_ref());
        let current = self.current_model.clone();
        let gpu = match (&self.profile, self.environment_ready) {
            (Some(profile), true) => (Tone::Success, format!("{} · batch {}", profile.gpu_name, profile.batch_size)),
            (Some(profile), false) => (Tone::Warning, format!("{}: install the runtime on Embedding Training", profile.gpu_name)),
            (None, _) => (Tone::Warning, "No NVIDIA GPU: train on the laptop and pull the run on Model Sync".into()),
        };
        let summary = ui::section(None, None, vec![])
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(snapshot.map_or_else(|| "Reading the last run…".to_string(), |s| s.summary.clone())),
            )
            .child(ui::muted(format!(
                "Current set model: {}",
                current.unwrap_or_else(|| "none yet (Set Annotation preselects the labelled printing)".into())
            )))
            .child(ui::muted(gpu.1).text_color(ui::tone_color(gpu.0)))
            .when_some(snapshot.filter(|s| s.completed_epoch > 0), |el, snapshot| {
                el.child(ui::dim(format!(
                    "Epoch {} of {EPOCHS}{}",
                    snapshot.completed_epoch,
                    snapshot.batch_size.map(|batch| format!(" · batch {batch}")).unwrap_or_default()
                )))
            })
            .gap(px(6.));
        let scores = ui::section(Some("Printing picked right"), Some("Among the printings that share the card's artwork"), vec![])
            .child(ui::stats(vec![
                section_tile(evaluation, "synthetic", "Scryfall scans"),
                section_tile(evaluation, "real_validation", "Held-out photos"),
                section_tile(evaluation, "benchmark", "Benchmark photos"),
            ]));
        let stages = ui::section(Some("Stages"), None, vec![]).child(ui::step_list(
            "set-stages",
            &snapshot.map(|snapshot| to_stages(&snapshot.stages)).unwrap_or_default(),
        ));
        let recipe = snapshot.filter(|s| s.unfinished).map_or(self.recipe, |s| s.recipe);
        let mut recipes = ui::section(Some("Training recipe"), None, vec![]);
        if unfinished || self.is_busy {
            recipes = recipes.child(ui::muted(format!("This run uses the {} recipe.", recipe.name())));
        } else {
            recipes = recipes.child(ui::segmented(
                [
                    ("Baseline", SetRecipe::Baseline),
                    ("Balanced", SetRecipe::Balanced),
                    ("Details", SetRecipe::Details),
                    ("Hard pairs", SetRecipe::Hard),
                    ("Combined", SetRecipe::Combined),
                ]
                .into_iter()
                .map(|(label, option)| {
                    (
                        label,
                        recipe == option,
                        cx.listener(move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                            page.recipe = option;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
            ));
        }
        let recipes = recipes.gap(px(6.)).child(ui::dim(match recipe {
            SetRecipe::Baseline => "Whole card with set balancing.",
            SetRecipe::Balanced => "Reduce repeat photos and give rare sets more weight.",
            SetRecipe::Details => "Keep the whole card and enlarge the symbol, art corners and footer.",
            SetRecipe::Hard => "Focus on similar reprints and simulate small cards in camera frames.",
            SetRecipe::Combined => "Combine printing balance, detail crops and hard pairs.",
        }));
        let scores = scores.when_some(evaluation.filter(|e| e["recipe"].is_string()), |el, report| {
            el.child(ui::dim(format!(
                "Scored recipe {} · {} calibration photos · confidence scale {:.1}",
                report["recipe"].as_str().unwrap_or_default(),
                report["calibration_photos"].as_u64().unwrap_or_default(),
                report["confidence_scale"].as_f64().unwrap_or(30.0)
            )))
        });
        let column = v_flex().gap(px(16.)).child(summary).child(recipes).child(scores).child(stages);

        ui::page("set-training", false)
            .child(ui::page_header(DISPLAY_NAME, DESCRIPTION, None, actions))
            .child(ui::split(column, self.log.clone(), window))
    }
}
