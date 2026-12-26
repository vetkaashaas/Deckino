//! Card Embeddings (RunnerViewModel + Runner.tsx): checks and installs the CUDA training runtime, then trains the card
//! recognizer end to end and builds the phone files from the one this PC has.

use deckino_core::n0;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use deckino_core::coordinator::KeepAwake;
use deckino_core::error::is_cancelled;
use deckino_core::identity_production_workflow::{IdentityProductionSnapshot, ProductionWorkflowOutcome};
use deckino_core::log::ApplicationLogService;
use deckino_core::services::Services;
use deckino_core::training_environment::{CudaTrainingProfile, TrainingEnvironmentService, TrainingReadiness};
use deckino_core::training_run_sync::TrainingRunSyncService;
use futures::StreamExt;
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::component::button::{Button, ButtonVariants};

use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::extraction_training::{MAXIMUM_LOG_LINES, display_line, to_stages};
use crate::shell::PageEntry;
use crate::ui::{self, IconName, LogView};
use crate::{events, rt, theme};

/// Shown while Train waits for the running operation; Cancel takes it out of the queue.
pub(super) const QUEUED_STATUS: &str =
    "Queued: starts when the running training or other workspace operation finishes. Cancel to leave the queue.";
const DESCRIPTION: &str = "Train the model to recognize cards by their artwork.";
const REQUIREMENT_NAMES: [&str; 10] = [
    "Compatible NVIDIA GPU",
    "NVIDIA driver",
    "GPU memory",
    "Free disk space",
    "Python 3.12 x64",
    "Deckino virtual environment",
    "PyTorch CUDA packages",
    "CUDA connection",
    "Pretrained MobileNet weights",
    "Paper image cache",
];

pub fn entry(services: Arc<Services>, _window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| RunnerPage::new(services, cx));
    let opened = page.clone();
    PageEntry {
        key: "runner",
        name: "Card recognizer".into(),
        icon: IconName::Brain,
        view: page.into(),
        opened: Some(Rc::new(move |_, cx| opened.update(cx, |page, cx| page.refresh(cx)))),
        left: None,
    }
}

/// What the tokio side of a job reports back to the page, in order.
enum Update {
    Line(String, Option<Value>),
    Status(String),
    /// The readiness and whether the paper image cache is complete.
    Readiness(TrainingReadiness, bool),
    Production(std::result::Result<IdentityProductionSnapshot, String>),
}

/// The tokio side's end of the page: lines go to the application log at once, everything else to the page.
#[derive(Clone)]
struct Feed {
    tx: UnboundedSender<Update>,
    log: Arc<ApplicationLogService>,
}

impl Feed {
    /// The services' line callback (it must own what it uses).
    fn on_line(&self) -> impl Fn(&str, Option<&Value>) + Send + Sync + 'static {
        let feed = self.clone();
        move |line, parsed| feed.line(line, parsed)
    }

    fn send(&self, update: Update) {
        let _ = self.tx.unbounded_send(update);
    }

    fn line(&self, line: &str, parsed: Option<&Value>) {
        self.log.information("training", line);
        self.send(Update::Line(line.to_string(), parsed.cloned()));
    }
}

/// The first unmet prerequisite, shared by the three training pages.
pub(super) fn training_blocker(readiness: &TrainingReadiness) -> Option<&'static str> {
    if readiness.gpu_index.is_none() || readiness.gpu_name.is_none() || readiness.vram_mib.is_none() {
        Some(
            "Training needs an NVIDIA GPU with at least 6,000 MiB of memory. Use a compatible PC and pull the result in Model Sync.",
        )
    } else if !readiness.has_minimum_disk_space {
        Some("Free at least 15 GiB of disk space before training.")
    } else if !readiness.virtual_environment_ready || !readiness.packages_ready || !readiness.pretrained_weights_cached
    {
        Some("Training packages or weights are missing. Install them from Card recognizer.")
    } else if !readiness.cuda_ready {
        Some("CUDA cannot use the GPU. Check the NVIDIA driver and run Check requirements again.")
    } else {
        None
    }
}

struct RequirementCheck {
    name: &'static str,
    detail: String,
    /// RequirementState: Passed, Warning, Missing, Blocked or Pending.
    state: &'static str,
}

struct RunnerPage {
    services: Arc<Services>,
    log: Entity<LogView>,
    status: SharedString,
    requirement_checks: Vec<RequirementCheck>,

    requirements_caption: SharedString,
    environment_ready: bool,
    packages_ready: bool,
    paper_cache_ready: bool,
    // Export requires the CLI and its packages, but no GPU or pretrained weights.
    cli_ready: bool,
    selected_profile: Option<CudaTrainingProfile>,
    show_requirement_details: bool,
    checklist_focus: FocusHandle,
    is_busy: bool,
    production_summary: SharedString,
    production_stages: Vec<ui::Stage>,
    unfinished_run: bool,
    artwork_model_summary: SharedString,
    current_artwork: Option<String>,
    checking: bool,
    automatic_requirements_check_completed: bool,
    cancel: Option<CancellationToken>,
}

impl RunnerPage {
    fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        let page = cx.weak_entity();
        let log = cx.new(|_| {
            LogView::new("", Some(services.paths.logs_root.clone())).bounded(MAXIMUM_LOG_LINES).on_clear(Rc::new(
                move |_, cx| {
                    let _ = page.update(cx, |page, cx| page.clear_all_logs(cx));
                },
            ))
        });
        let mut page = Self {
            services,
            log,
            status: "Activity log".into(),
            requirement_checks: REQUIREMENT_NAMES
                .iter()
                .map(|name| RequirementCheck {
                    name,
                    detail: "Waiting for requirements check".into(),
                    state: "Pending",
                })
                .collect(),

            requirements_caption: "Run the check to inspect this laptop without installing anything.".into(),
            environment_ready: false,
            packages_ready: false,
            paper_cache_ready: false,
            cli_ready: false,
            selected_profile: None,
            show_requirement_details: false,
            checklist_focus: cx.focus_handle(),
            is_busy: false,
            production_summary: "Ready to train the card recognizer.".into(),
            production_stages: Vec::new(),
            unfinished_run: false,
            checking: false,
            current_artwork: None,
            artwork_model_summary: "No imported artwork model.".into(),
            automatic_requirements_check_completed: false,
            cancel: None,
        };
        page.refresh_production_state(cx);
        page.refresh_artwork_model_summary();
        page
    }

    fn can_run_production(&self) -> bool {
        !self.is_busy && self.environment_ready && self.selected_profile.is_some()
    }

    fn can_install_packages(&self) -> bool {
        !self.is_busy && !self.packages_ready
    }

    /// A run pulled on Model Sync changes the current model while this page is closed. The first visit also checks the
    /// requirements quickly, without opening the checklist.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_artwork_model_summary();
        cx.notify();
        if !self.automatic_requirements_check_completed {
            self.automatic_requirements_check_completed = true;
            self.refresh_requirements(false, cx);
        }
    }

    fn refresh_requirements(&mut self, show_details: bool, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.checking = true;
        if show_details {
            self.show_requirement_details = true;
        }
        self.run_guarded(
            "Checking Python, CUDA, and disk space…".into(),
            false,
            cx,
            |services, feed, cancel| async move {
                let readiness = services.training_environment.check(&feed.on_line(), &cancel).await?;
                send_readiness(&services, &feed, readiness)?;
                Ok("Requirements checked".to_string())
            },
        );
    }

    fn install_packages(&mut self, cx: &mut Context<Self>) {
        let (tx, updates) = rt::channel();
        let feed = Feed { tx, log: self.services.log.clone() };
        let services = self.services.clone();
        let check =
            rt::spawn(
                async move { services.training_environment.check(&feed.on_line(), &CancellationToken::new()).await },
            );
        cx.spawn(async move |this, cx| {
            if !Self::drain(&this, updates, cx).await {
                return;
            }
            let readiness = match check.await {
                Ok(readiness) => readiness,
                Err(error) => {
                    let _ = this.update(cx, |page, cx| {
                        page.status = format!("Requirements check failed: {error:#}").into();
                        page.append_log(&format!("{error:?}"), cx);
                    });
                    return;
                }
            };
            if readiness.python_path.is_none() {
                let Ok(answer) = this.update(cx, |_, cx| {
                    events::ask(
                        cx,
                        "Install private Python",
                        "Python 3.12 x64 was not found. Install signed Python 3.12.10 into Deckino's private local runtime? No PATH entries or shortcuts will be created.",
                        "Install Python",
                        Some("Cancel"),
                    )
                }) else {
                    return;
                };
                if !answer.await.unwrap_or(false) {
                    let _ = this.update(cx, |page, cx| {
                        page.status = "Python installation cancelled.".into();
                        cx.notify();
                    });
                    return;
                }
            }
            // Either Python was found or its private installation was just approved.
            let _ = this.update(cx, |page, cx| page.install(cx));
        })
        .detach();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        self.run_guarded(
            "Installing the local CUDA training runtime…".into(),
            true,
            cx,
            |services, feed, cancel| async move {
                let on_line = feed.on_line();
                services.training_environment.install(true, &on_line, &cancel).await?;
                let updated = services.training_environment.check(&on_line, &cancel).await?;
                send_readiness(&services, &feed, updated.clone())?;
                if !updated.ready() {
                    bail!("Installation completed, but the compatible NVIDIA CUDA requirement is not satisfied.");
                }
                Ok("CUDA training runtime is ready.".to_string())
            },
        );
    }

    fn run_production(&mut self, cx: &mut Context<Self>) {
        let profile = self.selected_profile.clone();
        self.run_guarded(
            "Running the full identity workflow…".into(),
            false,
            cx,
            move |services, feed, cancel| async move {
                let profile =
                    profile.ok_or_else(|| anyhow!("Check requirements to select a compatible NVIDIA GPU."))?;
                // Queued behind a running training (Card Extraction's, say) rather than refused: both can be
                // started at bedtime and run one after the other. Awake while queued too: the operation ahead may
                // not keep the PC awake itself.
                let _awake = KeepAwake::new();
                let lease =
                    services.coordinator.wait(&cancel, || feed.send(Update::Status(QUEUED_STATUS.into()))).await?;
                feed.send(Update::Status("Running the full identity workflow…".into()));
                ensure_paper_cache_complete(&services)?;
                let on_progress: &(dyn Fn(IdentityProductionSnapshot) + Send + Sync) =
                    &|snapshot| feed.send(Update::Production(Ok(snapshot)));
                let snapshot =
                    services.identity_workflow.run(&profile, &feed.on_line(), Some(on_progress), &cancel).await?;
                feed.send(Update::Production(Ok(snapshot.clone())));
                // The upload only reads the exported ZIP: a queued training may start meanwhile.
                drop(lease);
                let shared = match (&snapshot.outcome, &snapshot.export_path) {
                    (ProductionWorkflowOutcome::Passed | ProductionWorkflowOutcome::Warning, Some(export_path)) => {
                        share_run(
                            &services,
                            TrainingRunSyncService::ARTWORK_KIND,
                            &snapshot.model_version,
                            export_path,
                            &|status| feed.send(Update::Status(status)),
                            &|line| feed.line(line, None),
                            &cancel,
                        )
                        .await
                    }
                    _ => String::new(),
                };
                let exported = snapshot
                    .export_path
                    .as_ref()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(match snapshot.outcome {
                    ProductionWorkflowOutcome::Passed => {
                        format!("Full identity baseline passed. Exported {exported}{shared}")
                    }
                    ProductionWorkflowOutcome::Warning => format!(
                        "Training completed and exported {exported}, but the baseline needs improvement.{shared}"
                    ),
                    _ => snapshot.summary.clone(),
                })
            },
        );
    }

    /// Packs the imported artwork model for the phone: ONNX embedding, packed index, labels and fixture.
    fn export_artwork_for_app(&mut self, cx: &mut Context<Self>) {
        let Some(pointer) = self.services.training_result_exporter.read_current_artwork_pointer() else {
            // This builds phone files from an imported model; it is not how a model leaves the training PC.
            let status = "Nothing to export: no artwork model has been pulled to this PC. Pull one on Model Sync (the training PC uploads each finished run).";
            self.status = status.into();
            self.append_log(status, cx);
            return;
        };
        let cli_ready = self.cli_ready;
        let model_version = pointer.model_version;
        self.run_guarded(
            format!("Exporting {model_version} for the app on the CPU…"),
            true,
            cx,
            move |services, feed, cancel| async move {
                if !cli_ready {
                    bail!(
                        "Check requirements and install packages first; the app export needs the current training CLI."
                    );
                }
                let paths = &services.paths;
                let output = paths.mobile_artwork_root.join(&model_version);
                let arguments: Vec<String> = vec![
                    "-m".into(),
                    "deckino_training".into(),
                    "export-artwork-mobile".into(),
                    "--artifacts-root".into(),
                    paths.artifacts_root.display().to_string(),
                    "--model-version".into(),
                    model_version.clone(),
                    "--output".into(),
                    output.display().to_string(),
                ];
                let result = services
                    .python_runner
                    .run(
                        &paths.virtual_environment_python(),
                        &arguments,
                        &format!("{model_version}-export-artwork-mobile"),
                        &feed.on_line(),
                        &cancel,
                        None,
                    )
                    .await?;
                if result.exit_code != 0 {
                    bail!(
                        "Artwork app export failed with exit code {}. See {}",
                        result.exit_code,
                        result.log_path.display()
                    );
                }
                if !output.join("mobile-manifest.json").is_file() {
                    bail!("Artwork app export finished without writing mobile-manifest.json.");
                }
                events::open_folder(&output);
                Ok(format!("Exported {model_version} for the app to {}.", output.display()))
            },
        );
    }

    fn refresh_artwork_model_summary(&mut self) {
        let current = self.services.training_result_exporter.read_current_artwork_pointer();
        self.current_artwork = current.as_ref().map(|p| p.model_version.clone());
        self.artwork_model_summary = match current {
            None => "None yet: train one, or pull one on Model Sync.".into(),
            Some(pointer) => format!(
                "{} artwork prototypes · {}",
                n0(pointer.prototypes as i64),
                if pointer.qualified { "qualified" } else { "not qualified" }
            )
            .into(),
        };
    }

    fn cancel(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }

    fn clear_unfinished_run(&mut self, cx: &mut Context<Self>) {
        let answer = events::ask(
            cx,
            "Start fresh",
            "Train will start a new run from your latest artwork and labels instead of resuming. The unfinished run's checkpoints and logs stay on disk.",
            "Clear run",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            // A run started while the dialog was open owns the workspace now.
            let Ok(Some(services)) = this.update(cx, |page, _| (!page.is_busy).then(|| page.services.clone())) else {
                return;
            };
            let result = rt::spawn(async move { services.identity_workflow.clear_unfinished_run() }).await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(()) => page.status = "Unfinished run cleared; Train starts a new run.".into(),
                    Err(error) => {
                        let log = page.services.log.clone();
                        events::report_error(cx, &log, "runner.clearUnfinishedRun", &error);
                    }
                }
                page.refresh_production_state(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn open_training_folder(&self) {
        events::open_folder(&self.services.paths.training_root);
    }

    fn open_results_folder(&self) {
        events::open_folder(&self.services.paths.training_root.join("results"));
    }

    fn clear_all_logs(&mut self, cx: &mut Context<Self>) {
        let answer = events::ask(
            cx,
            "Clear activity log",
            "Clear every line shown here and permanently empty the current Deckino application log file? Separate training-stage logs and older daily logs will be preserved.",
            "Clear log",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |page, cx| {
                page.services.log.clear_current_log();
                page.log.update(cx, |log, cx| log.clear(cx));
                page.status = "Activity log cleared.".into();
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies what a job reports until it ends. False when the page is gone.
    async fn drain(
        this: &WeakEntity<Self>,
        mut updates: futures::channel::mpsc::UnboundedReceiver<Update>,
        cx: &mut AsyncApp,
    ) -> bool {
        while let Some(update) = updates.next().await {
            if this.update(cx, |page, cx| page.apply(update, cx)).is_err() {
                return false;
            }
        }
        true
    }

    /// One job at a time (under the workspace lock when `coordinate`); its result becomes the status, and the
    /// production timeline is read again at the end.
    fn run_guarded<Fut>(
        &mut self,
        working_status: String,
        coordinate: bool,
        cx: &mut Context<Self>,
        action: impl FnOnce(Arc<Services>, Feed, CancellationToken) -> Fut,
    ) where
        Fut: Future<Output = Result<String>> + Send + 'static,
    {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.services.log.information("operation", &format!("Started: {working_status}"));
        self.status = working_status.into();
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        cx.notify();
        let lease = coordinate.then(|| self.services.coordinator.acquire("model training"));
        let (tx, updates) = rt::channel();
        let work = action(self.services.clone(), Feed { tx, log: self.services.log.clone() }, cancel);
        let job = rt::spawn(async move {
            let _lease = lease.transpose()?;
            work.await
        });
        cx.spawn(async move |this, cx| {
            if !Self::drain(&this, updates, cx).await {
                return;
            }
            let result = job.await;
            let _ = this.update(cx, |page, cx| {
                match result {
                    Ok(status) => {
                        page.services.log.information("operation", &format!("Completed: {status}"));
                        page.status = status.into();
                    }
                    Err(error) if is_cancelled(&error) => {
                        page.status = "Cancelled.".into();
                        page.services.log.information("operation", "Cancelled by the user.");
                    }
                    Err(error) => {
                        page.status = format!("Failed: {error:#}").into();
                        page.append_log(&format!("{error:?}"), cx);
                    }
                }
                page.cancel = None;
                page.is_busy = false;
                page.checking = false;
                page.refresh_production_state(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_production_state(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let inspect =
            rt::spawn(async move { Ok(services.identity_workflow.inspect().map_err(|error| format!("{error:#}"))) });
        cx.spawn(async move |this, cx| {
            if let Ok(snapshot) = inspect.await {
                let _ = this.update(cx, |page, cx| page.apply(Update::Production(snapshot), cx));
            }
        })
        .detach();
    }

    /// A line of the page's own (not from a job's callback): logged and shown.
    fn append_log(&mut self, line: &str, cx: &mut Context<Self>) {
        self.services.log.information("training", line);
        self.log.update(cx, |log, cx| log.push(display_line(line, None), cx));
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Line(line, parsed) => {
                self.log.update(cx, |log, cx| log.push(display_line(&line, parsed.as_ref()), cx));
                if let Some(progress) = parsed.as_ref()
                    && let Some(status) = runner_status(progress)
                {
                    self.status = super::with_training_eta(progress, status).into();
                }
            }
            Update::Status(status) => self.status = status.into(),
            Update::Readiness(readiness, paper_cache_ready) => self.apply_readiness(&readiness, paper_cache_ready),
            Update::Production(Ok(snapshot)) => {
                self.production_summary = snapshot.summary.into();
                self.production_stages = to_stages(&snapshot.stages);
                self.unfinished_run = snapshot.unfinished;
            }
            Update::Production(Err(message)) => {
                self.production_summary = message.clone().into();
                self.production_stages.clear();
                self.unfinished_run = false;
                self.append_log(&message, cx);
            }
        }
        cx.notify();
    }

    fn apply_readiness(&mut self, readiness: &TrainingReadiness, paper_cache_ready: bool) {
        self.paper_cache_ready = paper_cache_ready;
        self.cli_ready = readiness.virtual_environment_ready && readiness.packages_ready;
        self.packages_ready = self.cli_ready && readiness.pretrained_weights_cached;
        self.environment_ready = readiness.ready() && paper_cache_ready;
        self.selected_profile = match (readiness.gpu_index, &readiness.gpu_name, readiness.vram_mib) {
            (Some(index), Some(name), Some(vram)) => {
                Some(TrainingEnvironmentService::create_training_profile(index, name, vram))
            }
            _ => None,
        };

        let state = |passed: bool| if passed { "Passed" } else { "Missing" };
        let vram_ready = readiness.vram_mib.is_some_and(|vram| vram >= TrainingEnvironmentService::MINIMUM_VRAM_MIB);
        let disk_state = if readiness.free_disk_gib >= 20. {
            "Passed"
        } else if readiness.has_minimum_disk_space {
            "Warning"
        } else {
            "Missing"
        };
        let unknown = |value: &Option<String>| value.clone().unwrap_or_default();
        let mut checks = vec![
            RequirementCheck {
                name: REQUIREMENT_NAMES[0],
                detail: match &self.selected_profile {
                    None => readiness
                        .gpu_name
                        .clone()
                        .unwrap_or_else(|| "No NVIDIA GPU with at least 6,000 MiB VRAM was detected".into()),
                    Some(profile) => {
                        format!("{} · device {} · {}", profile.gpu_name, profile.device_index, profile.label)
                    }
                },
                state: state(self.selected_profile.is_some()),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[1],
                detail: match &readiness.driver_version {
                    Some(driver) => format!("Driver {driver}"),
                    None => "Driver version unavailable".into(),
                },
                state: state(readiness.driver_version.is_some()),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[2],
                detail: match readiness.vram_mib {
                    Some(memory) => format!(
                        "{} MiB available · {} MiB minimum",
                        n0(memory),
                        n0(TrainingEnvironmentService::MINIMUM_VRAM_MIB)
                    ),
                    None => "Memory information unavailable".into(),
                },
                state: state(vram_ready),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[3],
                detail: format!("{:.1} GiB free · 15 GiB minimum · 20 GiB recommended", readiness.free_disk_gib),
                state: disk_state,
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[4],
                detail: readiness
                    .python_path
                    .clone()
                    .unwrap_or_else(|| "Not installed — Deckino can install a private copy".into()),
                state: state(readiness.python_path.is_some()),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[5],
                detail: if readiness.virtual_environment_ready {
                    "Local runtime is present"
                } else {
                    "Not created yet"
                }
                .into(),
                state: state(readiness.virtual_environment_ready),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[6],
                detail: if readiness.packages_ready {
                    format!("PyTorch {} · CUDA {}", unknown(&readiness.torch_version), unknown(&readiness.cuda_runtime))
                } else {
                    "The training tools or CUDA packages need installation or an update".into()
                },
                state: state(readiness.packages_ready),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[7],
                detail: if readiness.cuda_ready {
                    "PyTorch can use the selected GPU"
                } else {
                    "CUDA could not connect to the GPU. Check the NVIDIA driver."
                }
                .into(),
                state: if readiness.cuda_ready {
                    "Passed"
                } else if readiness.packages_ready {
                    "Missing"
                } else {
                    "Pending"
                },
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[8],
                detail: if readiness.pretrained_weights_cached {
                    "Cached inside Deckino data"
                } else {
                    "Downloaded during package installation"
                }
                .into(),
                state: state(readiness.pretrained_weights_cached),
            },
            RequirementCheck {
                name: REQUIREMENT_NAMES[9],
                detail: if paper_cache_ready {
                    "All eligible Scryfall art is available"
                } else {
                    "Complete Scryfall Sync before preparing the dataset"
                }
                .into(),
                state: state(paper_cache_ready),
            },
        ];
        let mut block = |index: usize, reason: &str| {
            if checks[index].state != "Passed" {
                checks[index].state = "Blocked";
                checks[index].detail = reason.into();
            }
        };
        if self.selected_profile.is_none() {
            for index in [1, 2, 7] {
                block(index, "Requires a compatible NVIDIA GPU");
            }
        } else if !readiness.packages_ready {
            block(7, "Requires the PyTorch CUDA packages");
        }
        if !readiness.virtual_environment_ready {
            block(6, "Requires the Deckino virtual environment");
            if readiness.python_path.is_none() {
                block(5, "Requires Python 3.12");
            }
        }
        if !readiness.packages_ready {
            block(8, "Downloaded during package setup");
        }
        self.requirements_caption = match (&self.selected_profile, training_blocker(&readiness)) {
            (_, Some(reason)) => reason.into(),
            (_, None) if !paper_cache_ready => "Complete Scryfall Sync to download the remaining images.".into(),
            (Some(profile), None) => format!("{} is ready at batch {}.", profile.gpu_name, profile.batch_size).into(),
            _ => "Check requirements to detect a compatible GPU.".into(),
        };
        self.requirement_checks = checks;
    }

    fn render_checklist(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("checklist-overlay")
            .track_focus(&self.checklist_focus)
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    page.show_requirement_details = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .absolute()
            .inset_0()
            .flex()
            .justify_end()
            .bg(theme::color_alpha(0x0B061099))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.show_requirement_details = false;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id("checklist")
                    .w(px(420.))
                    .max_w_full()
                    .h_full()
                    .p(px(20.))
                    .bg(theme::surface())
                    .border_l_1()
                    .border_color(theme::hairline())
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .flex_none()
                            .justify_between()
                            .mb(px(8.))
                            .child(div().font_weight(FontWeight::BOLD).child("Environment checklist"))
                            .child(ui::icon_button("close-checklist", IconName::X, "Close").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.show_requirement_details = false;
                                    cx.notify();
                                },
                            ))),
                    )
                    .when(self.selected_profile.is_none() && !self.packages_ready && !self.checking, |el| {
                        el.child(
                            ui::secondary_button(
                                "install-for-export",
                                "Install local packages",
                                Some(IconName::Package),
                            )
                            .tooltip("Install the local tools. Training still requires a compatible NVIDIA GPU.")
                            .disabled(!self.can_install_packages())
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.show_requirement_details = false;
                                page.install_packages(cx);
                            })),
                        )
                    })
                    .child(v_flex().id("checklist-items").flex_1().min_h_0().overflow_y_scroll().children(
                        self.requirement_checks.iter().enumerate().map(|(index, check)| {
                            h_flex()
                                .items_start()
                                .gap(px(10.))
                                .py(px(10.))
                                .border_b_1()
                                .border_color(theme::color_alpha(0xFFFFFF0F))
                                .child(div().pt(px(5.)).child(ui::dot(
                                    SharedString::from(format!("check-dot-{index}")),
                                    ui::status_tone(check.state),
                                    false,
                                )))
                                .child(
                                    v_flex()
                                        .gap(px(2.))
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(format!("{} · {}", check.name, check.state)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(theme::text_muted())
                                                .child(check.detail.clone()),
                                        ),
                                )
                        }),
                    )),
            )
            .into_any_element()
    }
}

impl Render for RunnerPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = if self.checking { "Activity log".into() } else { self.status.clone() };
        self.log.update(cx, |log, _| log.title = status);
        let mut actions = vec![
            ui::benchmark_button(events::BenchmarkModel::Recognizer, self.current_artwork.clone()),
            ui::icon_button("open-training-folder", IconName::FolderOpen, "Open training folder")
                .on_click(cx.listener(|this, _, _, _| this.open_training_folder()))
                .into_any_element(),
            ui::secondary_button("check-requirements", "Check requirements", Some(IconName::Stethoscope))
                .disabled(self.is_busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.refresh_requirements(true, cx);
                    this.checklist_focus.focus(window, cx);
                }))
                .into_any_element(),
        ];
        if self.unfinished_run {
            actions.push(
                ui::secondary_button("runner-clear-run", "Clear unfinished run", Some(IconName::RotateCcw))
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.clear_unfinished_run(cx)))
                    .into_any_element(),
            );
        }
        // Another operation holds the workspace (Card Extraction training, say): Train joins the queue behind it.
        let queue = !self.is_busy && self.services.coordinator.is_busy();
        if self.checking {
            actions.push(ui::cancel_check(cx.listener(|this, _, _, _| this.cancel())));
        } else {
            actions.push(ui::run_button(
                "runner-train",
                self.is_busy,
                if queue { IconName::ListPlus } else { IconName::Play },
                if queue {
                    "Queue"
                } else if self.unfinished_run {
                    "Resume"
                } else {
                    "Train"
                },
                !self.can_run_production(),
                false,
                cx.listener(|this, _, _, cx| this.run_production(cx)),
                cx.listener(|this, _, _, _| this.cancel()),
            ));
        }
        let header = ui::page_header("Card recognizer", DESCRIPTION, None, actions);
        let readiness = ui::training_readiness(
            self.checking,
            self.environment_ready,
            self.requirements_caption.clone(),
        )
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(6.))
                .child(
                    Button::new("toggle-checklist")
                        .ghost()
                        .rounded(px(8.))
                        .icon(ui::icon(IconName::ListChecks))
                        .label("Checklist")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_requirement_details = !this.show_requirement_details;
                            if this.show_requirement_details {
                                this.checklist_focus.focus(window, cx);
                            }
                            cx.notify();
                        })),
                )
                .when(!self.packages_ready && !self.checking && self.selected_profile.is_some(), |el| {
                    el.child(
                        ui::secondary_button("install-packages", "Install required packages", Some(IconName::Package))
                            .disabled(!self.can_install_packages())
                            .on_click(cx.listener(|this, _, _, cx| this.install_packages(cx))),
                    )
                }),
        );
        let current = ui::current_model(
            self.current_artwork.as_deref(),
            self.artwork_model_summary.clone(),
            vec![
                ui::icon_button(
                    "open-results-folder",
                    IconName::FolderOpen,
                    "Open the results folder, to share runs between PCs",
                )
                .on_click(cx.listener(|this, _, _, _| this.open_results_folder()))
                .into_any_element(),
            ],
        )
        .child(
            h_flex().mt(px(6.)).child(
                ui::secondary_button("export-artwork-for-app", "Export phone files", Some(IconName::Smartphone))
                    .disabled(self.is_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.export_artwork_for_app(cx))),
            ),
        );
        let production = v_flex()
            .gap(px(12.))
            .child(current)
            .child(readiness)
            .when(self.unfinished_run || self.is_busy && !self.checking, |el| {
                el.child(ui::muted(self.production_summary.clone()))
            });

        let split =
            ui::split(production, ui::job_detail("runner-stages", &self.production_stages, self.log.clone()), window);
        ui::page("runner", false)
            .relative()
            .child(header)
            .child(split)
            .when(self.show_requirement_details, |el| el.child(self.render_checklist(cx)))
    }
}

/// Sends the readiness, with the paper cache's state and the production timeline read again (ApplyReadinessAsync).
fn send_readiness(services: &Services, feed: &Feed, readiness: TrainingReadiness) -> Result<()> {
    let paper_cache_ready = incomplete_paper_images(services)? == 0;
    feed.send(Update::Readiness(readiness, paper_cache_ready));
    feed.send(Update::Production(services.identity_workflow.inspect().map_err(|error| format!("{error:#}"))));
    Ok(())
}

fn ensure_paper_cache_complete(services: &Services) -> Result<()> {
    let incomplete = incomplete_paper_images(services)?;
    if incomplete > 0 {
        bail!("The paper image cache is incomplete ({} images remaining). Finish Scryfall Sync first.", n0(incomplete));
    }
    Ok(())
}

/// Faces still waiting to download. Failed faces (an image Scryfall no longer serves) do not hold training back:
/// dataset preparation leaves them out and reports how many.
fn incomplete_paper_images(services: &Services) -> Result<i64> {
    let connection = services.database.open()?;
    Ok(connection.query_row(
        "SELECT COUNT(*)
        FROM card_images i
        JOIN cards c ON c.scryfall_id = i.scryfall_id
        WHERE c.is_paper = 1 AND c.oracle_id IS NOT NULL AND i.status = 'pending'",
        [],
        |row| row.get(0),
    )?)
}

/// A finished run goes to the bucket for the other PCs. The run itself succeeded either way, so a missing connection
/// or a failed upload is only a note; the next start uploads it (TrainingRunSyncService::upload_missing).
pub(super) async fn share_run(
    services: &Services,
    kind: &str,
    model_version: &str,
    zip_path: &std::path::Path,
    status: &(dyn Fn(String) + Send + Sync),
    line: &(dyn Fn(&str) + Send + Sync),
    cancel: &CancellationToken,
) -> String {
    let runs = &services.training_run_sync;
    if !runs.is_configured() {
        return " Not uploaded: connect the bucket on S3 Bucket Sync; the next start uploads it.".into();
    }
    status(format!("Uploading {model_version} to the bucket…"));
    match runs.upload(kind, model_version, zip_path, cancel).await {
        Ok(()) => {
            line(&format!("Uploaded {model_version} to the bucket."));
            " Uploaded it to the bucket for the other PCs.".into()
        }
        // Training finished; cancelling only stopped the upload.
        Err(error) if is_cancelled(&error) => {
            line("Upload to the bucket cancelled; the next start uploads it.");
            " The upload was cancelled; the next start uploads it.".into()
        }
        Err(error) => {
            line(&format!("Upload to the bucket failed: {error:#}"));
            format!(" The upload to the bucket failed ({error:#}); the next start tries again.")
        }
    }
}

/// The status line a training event stands for; None keeps the current one.
fn runner_status(progress: &Value) -> Option<String> {
    let int = |key: &str| progress[key].as_i64().unwrap_or(0);
    Some(match progress.get("event")?.as_str()? {
        "prepare_progress" => format!("Scanning images {} / {}…", n0(int("scanned")), n0(int("total"))),
        "training_progress" | "artwork_training_progress" => format!(
            "Embedding epoch {} / {} · batch {} / {}",
            int("epoch"),
            int("epochs"),
            int("batch"),
            int("batches")
        ),
        "epoch_completed" | "artwork_epoch_completed" => format!("Completed embedding epoch {}", int("epoch")),
        "artwork_early_stopped" => format!("Stopped early at epoch {}", int("completed_epoch")),
        "recognition" => {
            if progress["rejected"].as_bool().unwrap_or(false) {
                "Recognition rejected: confidence was below threshold.".into()
            } else {
                format!(
                    "Recognized {} ({})",
                    progress["card_name"].as_str().unwrap_or_default(),
                    progress["oracle_id"].as_str().unwrap_or_default()
                )
            }
        }
        _ => return None,
    })
}
