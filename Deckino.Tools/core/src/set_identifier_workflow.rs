//! The Set Identifier page's run: every paper printing from Scryfall, their images, then `train-set`, `evaluate-set`
//! and `export-set` (training/src/deckino_training/set_identifier.py). Each finished stage is kept, so Train after a
//! cancel or a failure resumes; Train after a finished run starts a new one.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::bulk_data_sync::{BulkDataSyncService, BulkSyncStatus};
use crate::card_images::{CardImageProgress, CardImageService};
use crate::error::is_cancelled;
use crate::identity_production_workflow::{
    OnLine, ProductionStageResult, ProductionStageStatus, ProductionWorkflowOutcome, StageCompletion, atomic_write,
    cli, ensure_success, is_out_of_memory, last_event, pending_stages, read_json, run_training_cli,
    run_training_cli_raw, stage, stage_result, training_workers, workflow_outcome,
};
use crate::n0;
use crate::paths::TrainingPaths;
use crate::python::PythonProcessRunner;
use crate::set_dashboard::SetDashboard;
use crate::training_environment::CudaTrainingProfile;
use crate::training_result_exporter::TrainingResultExporter;
use crate::training_run_sync::TrainingRunSyncService;

const STAGES: &[(&str, &str)] = &[
    ("catalogue", "Sync every paper printing"),
    ("images", "Download printing images"),
    ("train", "Train the set identifier"),
    ("evaluate", "Score scans and photos"),
    ("export", "Export ONNX & result ZIP"),
];

pub const EPOCHS: i32 = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SetRecipe {
    #[default]
    Baseline,
    Balanced,
    Details,
    Hard,
    Combined,
}

impl SetRecipe {
    pub const ALL: [Self; 5] = [Self::Baseline, Self::Balanced, Self::Details, Self::Hard, Self::Combined];

    pub fn label(self) -> &'static str {
        match self {
            Self::Baseline => "Baseline",
            Self::Balanced => "Balanced",
            Self::Details => "Details",
            Self::Hard => "Hard pairs",
            Self::Combined => "Combined",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Balanced => "balanced",
            Self::Details => "details",
            Self::Hard => "hard",
            Self::Combined => "combined",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetIdentifierSnapshot {
    pub recipe: SetRecipe,
    pub early_stop: bool,
    pub outcome: ProductionWorkflowOutcome,
    pub summary: String,
    pub model_version: Option<String>,
    pub stages: Vec<ProductionStageResult>,
    pub batch_size: Option<i32>,
    pub completed_epoch: i32,
    /// set-evaluation.json: `synthetic`, `real_validation` and `benchmark`, each with count, top1 and the misses.
    pub evaluation: Option<Value>,
    pub export_path: Option<PathBuf>,
    /// A run has started and not finished; Train resumes it.
    pub unfinished: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct StageState {
    id: String,
    status: ProductionStageStatus,
    detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SetState {
    #[serde(default)]
    recipe: SetRecipe,
    #[serde(default)]
    early_stop: bool,
    model_version: String,
    stages: Vec<StageState>,
    batch_size: i32,
    gpu_index: i32,
    completed_epoch: i32,
    evaluation: Option<Value>,
    export_path: Option<PathBuf>,
    completed: bool,
}

impl SetState {
    fn new(recipe: SetRecipe, early_stop: bool) -> Self {
        Self {
            recipe,
            early_stop,
            model_version: format!("set-run-{}", Utc::now().format("%Y%m%dT%H%M%SZ")),
            stages: STAGES
                .iter()
                .map(|(id, _)| StageState {
                    id: id.to_string(),
                    status: ProductionStageStatus::Pending,
                    detail: "Waiting.".into(),
                })
                .collect(),
            ..Self::default()
        }
    }

    fn stage(&mut self, id: &str) -> &mut StageState {
        self.stages.iter_mut().find(|stage| stage.id == id).expect("a known stage")
    }
}

pub struct SetRunOptions {
    pub recipe: SetRecipe,
    pub early_stop: bool,
    /// Only for consecutive runs under the same workspace lease.
    pub reuse_catalogue: bool,
}

pub struct SetIdentifierWorkflowService {
    paths: TrainingPaths,
    runner: Arc<PythonProcessRunner>,
    exporter: Arc<TrainingResultExporter>,
    bulk_data_sync: Arc<BulkDataSyncService>,
    card_images: Arc<CardImageService>,
    printing_images: Arc<CardImageService>,
}

type OnProgress<'a> = Option<&'a (dyn Fn(SetIdentifierSnapshot) + Send + Sync)>;

impl SetIdentifierWorkflowService {
    pub fn new(
        paths: TrainingPaths,
        runner: Arc<PythonProcessRunner>,
        exporter: Arc<TrainingResultExporter>,
        bulk_data_sync: Arc<BulkDataSyncService>,
        card_images: Arc<CardImageService>,
        printing_images: Arc<CardImageService>,
    ) -> Self {
        Self { paths, runner, exporter, bulk_data_sync, card_images, printing_images }
    }

    /// Use the newest finished run available here, including models pulled from the training PC.
    pub async fn dashboard(&self, cancel: &CancellationToken) -> Result<SetDashboard> {
        ensure!(
            self.paths.virtual_environment_python().is_file(),
            "Install the training runtime on Embedding Training first."
        );
        let mut command = cli!["set-dashboard", "--data-root", self.paths.data_root];
        if let Some(version) = crate::model_benchmark::set_versions(&self.paths).into_iter().max() {
            command.extend(["--model-version".into(), version]);
        }
        let result =
            run_training_cli_raw(&self.runner, &self.paths, command, "set-dashboard", &|_, _| {}, cancel).await?;
        if let Some(message) = last_event(&result.events, "error").and_then(|e| e["message"].as_str()) {
            anyhow::bail!("{message}");
        }
        ensure_success(&result)?;
        let report =
            last_event(&result.events, "set_dashboard").context("The training runtime returned no dataset report.")?;
        Ok(serde_json::from_value(report.clone())?)
    }

    pub fn inspect(&self) -> Result<SetIdentifierSnapshot> {
        Ok(match self.load()? {
            Some(state) => snapshot(&state),
            None => SetIdentifierSnapshot {
                recipe: SetRecipe::default(),
                early_stop: false,
                outcome: ProductionWorkflowOutcome::Ready,
                summary: "Ready to train the set identifier.".into(),
                model_version: None,
                stages: pending_stages(STAGES),
                batch_size: None,
                completed_epoch: 0,
                evaluation: None,
                export_path: None,
                unfinished: false,
            },
        })
    }

    /// Archive only the resume state. Keep checkpoints, cached images and the active model in place.
    pub fn clear_unfinished_run(&self, expected_version: &str) -> Result<()> {
        let Some(state) = self.load()? else {
            return Ok(());
        };
        ensure!(
            !state.completed && state.model_version == expected_version,
            "The set identifier run changed. Review the current run before starting fresh."
        );
        let path = self.state_path();
        let backup = path.with_extension(format!("{}.bak", Utc::now().format("%Y%m%dT%H%M%S%fZ")));
        std::fs::rename(&path, &backup).context("Could not archive the unfinished set identifier run")
    }

    pub async fn run(
        &self,
        profile: &CudaTrainingProfile,
        options: SetRunOptions,
        on_line: &OnLine,
        on_progress: OnProgress<'_>,
        cancel: &CancellationToken,
    ) -> Result<SetIdentifierSnapshot> {
        crate::error::check(cancel)?;
        let mut state = match self.load()? {
            // A trained run whose checkpoint was deleted (Model Sync) can't resume: start over.
            Some(state)
                if !state.completed
                    && (!state.stages.iter().any(|stage| {
                        stage.id == "train"
                            && matches!(stage.status, ProductionStageStatus::Passed | ProductionStageStatus::Warning)
                    }) || self.paths.artifact_root(&state.model_version).join("best.pt").is_file()) =>
            {
                ensure!(state.recipe == options.recipe, "Another set recipe is unfinished. Resume it or start fresh.");
                state
            }
            _ => {
                let mut fresh = SetState::new(options.recipe, options.early_stop);
                if options.reuse_catalogue {
                    for id in ["catalogue", "images"] {
                        let stage = fresh.stage(id);
                        stage.status = ProductionStageStatus::Passed;
                        stage.detail = "Using the same printings and images as the preceding recipe.".into();
                    }
                }
                // Versions have second precision. Never pick up an existing last.pt on a fresh start.
                if self.paths.artifact_root(&fresh.model_version).try_exists()? {
                    fresh.model_version.push_str(&format!("-{}", uuid::Uuid::new_v4().simple()));
                }
                fresh
            }
        };
        if state.batch_size == 0 || state.gpu_index != profile.device_index {
            // The artwork model's batch; a GPU it doesn't fit on halves it once (out of memory, below).
            state.batch_size = profile.batch_size;
        }
        state.gpu_index = profile.device_index;
        self.save(&state)?;
        let version = state.model_version.clone();
        let root = self.paths.artifact_root(&version);

        if self.begin(&mut state, "catalogue", "Reading Scryfall's printings…", on_progress)? {
            let outcome = self.sync_catalogue(on_line, cancel).await;
            self.finish(&mut state, "catalogue", outcome, on_progress)?;
        }

        if self.begin(&mut state, "images", "Downloading the printings' images…", on_progress)? {
            let outcome = self.download_images(on_line, cancel).await;
            self.finish(&mut state, "images", outcome, on_progress)?;
        }

        if self.begin(&mut state, "train", "Training on Scryfall's printings and the labelled photos…", on_progress)? {
            let outcome = stage(async {
                let last = root.join("last.pt");
                let recipe_name = state.recipe.name();
                let command = |batch: i32| {
                    let mut command = cli![
                        "train-set",
                        "--data-root",
                        self.paths.data_root,
                        "--artifacts-root",
                        self.paths.artifacts_root,
                        "--model-version",
                        version,
                        "--recipe",
                        recipe_name,
                        "--epochs",
                        EPOCHS,
                        "--batch-size",
                        batch,
                        "--workers",
                        training_workers(),
                        "--device",
                        "cuda",
                        "--cuda-device-index",
                        profile.device_index,
                    ];
                    if state.early_stop {
                        command.push("--early-stop".into());
                    }
                    if last.is_file() {
                        command.extend(cli!["--resume", last]);
                    }
                    command
                };
                let log = format!("{version}-train-set");
                let mut result = run_training_cli_raw(
                    &self.runner,
                    &self.paths,
                    command(state.batch_size),
                    &log,
                    on_line,
                    cancel,
                )
                .await?;
                if result.exit_code != 0 && is_out_of_memory(&result) && state.batch_size > 8 {
                    // train-set's smallest batch is 8.
                    state.batch_size = (state.batch_size / 2).max(8);
                    self.save(&state)?;
                    result = run_training_cli_raw(
                        &self.runner,
                        &self.paths,
                        command(state.batch_size),
                        &log,
                        on_line,
                        cancel,
                    )
                    .await?;
                }
                ensure_success(&result)?;
                let stopped = last_event(&result.events, "set_early_stopped");
                state.completed_epoch = stopped
                    .and_then(|event| event["completed_epoch"].as_i64())
                    .or_else(|| last_event(&result.events, "set_epoch_completed")?["epoch"].as_i64())
                    .map_or(EPOCHS, |epoch| epoch as i32);
                if let Some(event) = stopped {
                    return Ok(StageCompletion::passed(format!(
                        "Stopped at epoch {} after five without improvement. Best epoch {}.",
                        state.completed_epoch, event["best_epoch"]
                    )));
                }
                Ok(StageCompletion::passed(format!(
                    "Trained through epoch {} at batch {}.",
                    state.completed_epoch, state.batch_size
                )))
            })
            .await;
            self.finish(&mut state, "train", outcome, on_progress)?;
        }

        let checkpoint = root.join("best.pt");
        let report_path = root.join("set-evaluation.json");
        if self.begin(&mut state, "evaluate", "Embedding every printing and scoring the model…", on_progress)? {
            let outcome = stage(async {
                run_training_cli(
                    &self.runner,
                    &self.paths,
                    cli![
                        "evaluate-set",
                        "--data-root",
                        self.paths.data_root,
                        "--checkpoint",
                        checkpoint,
                        "--output",
                        report_path,
                        "--device",
                        "cuda",
                        "--cuda-device-index",
                        profile.device_index,
                        "--batch-size",
                        (state.batch_size * 4).max(256),
                        "--workers",
                        training_workers(),
                    ],
                    &format!("{version}-evaluate-set"),
                    on_line,
                    cancel,
                )
                .await?;
                let evaluation = read_json(&report_path)?;
                let detail = evaluation_summary(&evaluation);
                state.evaluation = Some(evaluation);
                Ok(StageCompletion::passed(detail))
            })
            .await;
            self.finish(&mut state, "evaluate", outcome, on_progress)?;
        }

        if self.begin(&mut state, "export", "Exporting printing.onnx and the result ZIP…", on_progress)? {
            let outcome = stage(async {
                run_training_cli(
                    &self.runner,
                    &self.paths,
                    cli!["export-set", "--checkpoint", checkpoint],
                    &format!("{version}-export-set"),
                    on_line,
                    cancel,
                )
                .await?;
                let zip_path = self.exporter.export_set_identity(&version, cancel).await?;
                self.exporter.verify(&zip_path, cancel).await?;
                self.exporter.write_current_set_pointer(&version, Some(&zip_path))?;
                std::fs::write(root.join(TrainingRunSyncService::SET_UPLOAD_PENDING), [])?;
                state.export_path = Some(zip_path);
                Ok(StageCompletion::passed("Exported, verified, and made this PC's current set model."))
            })
            .await;
            self.finish(&mut state, "export", outcome, on_progress)?;
        }

        state.completed = true;
        self.save(&state)?;
        Ok(snapshot(&state))
    }

    /// The first two stages on their own, for a PC without an NVIDIA GPU: Set Annotation needs every printing and
    /// their images, wherever the model trains.
    pub async fn sync_printings(&self, on_line: &OnLine, cancel: &CancellationToken) -> Result<String> {
        let catalogue = self.sync_catalogue(on_line, cancel).await?;
        let images = self.download_images(on_line, cancel).await?;
        Ok(format!("{} {}", catalogue.detail, images.detail))
    }

    async fn sync_catalogue(&self, on_line: &OnLine, cancel: &CancellationToken) -> Result<StageCompletion> {
        let last = Mutex::new(String::new());
        let report = |status: BulkSyncStatus| {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if *last != status.stage {
                on_line(&format!("Scryfall: {}", status.stage), None);
                *last = status.stage;
            }
        };
        self.bulk_data_sync.sync_all(&report, cancel).await?;
        let printings = self.bulk_data_sync.sync_printings(&report, cancel).await?;
        Ok(StageCompletion::passed(format!(
            "{} artworks are on more than one paper printing{}.",
            n0(printings.shared_artworks),
            match printings.printings_imported {
                Some(count) => format!("; {} printings imported", n0(count)),
                None => "; Scryfall's printings hadn't changed".into(),
            }
        )))
    }

    async fn download_images(&self, on_line: &OnLine, cancel: &CancellationToken) -> Result<StageCompletion> {
        let mut failed = 0;
        for (service, label) in [(&self.card_images, "Card"), (&self.printing_images, "Printing")] {
            service.prepare(false, None, cancel).await?;
            let report = |progress: CardImageProgress| {
                on_line(
                    &format!(
                        "{label} images: {} downloaded, {} failed, {} left",
                        n0(progress.downloaded),
                        n0(progress.failed),
                        n0(progress.remaining)
                    ),
                    None,
                )
            };
            // This run's failures: older ones stay failed (prepare doesn't retry them) and aren't news.
            failed += service.download_pending(None, Some(&report), cancel).await?.failed;
            crate::error::check(cancel)?;
        }
        let printings = self.printing_images.inspect(cancel).await?;
        let detail = format!("{} printing images on this PC.", n0(printings.downloaded));
        Ok(if failed > 0 {
            StageCompletion::warning(format!("{detail} {} faces failed to download.", n0(failed)))
        } else {
            StageCompletion::passed(detail)
        })
    }

    fn begin(&self, state: &mut SetState, id: &str, detail: &str, on_progress: OnProgress) -> Result<bool> {
        let stage = state.stage(id);
        if matches!(stage.status, ProductionStageStatus::Passed | ProductionStageStatus::Warning) {
            return Ok(false);
        }
        stage.status = ProductionStageStatus::Running;
        stage.detail = detail.into();
        self.save(state)?;
        if let Some(report) = on_progress {
            report(snapshot(state));
        }
        Ok(true)
    }

    fn finish(
        &self,
        state: &mut SetState,
        id: &str,
        outcome: Result<StageCompletion>,
        on_progress: OnProgress,
    ) -> Result<()> {
        let stage = state.stage(id);
        let failure = match outcome {
            Ok(completion) => {
                stage.status = completion.status;
                stage.detail = completion.detail;
                None
            }
            Err(error) => {
                (stage.status, stage.detail) = if is_cancelled(&error) {
                    (ProductionStageStatus::Cancelled, "Cancelled. Choose Resume to continue.".into())
                } else {
                    (ProductionStageStatus::Failed, "Failed. Check the log, then choose Resume to retry.".into())
                };
                Some(error)
            }
        };
        self.save(state)?;
        if let Some(report) = on_progress {
            report(snapshot(state));
        }
        failure.map_or(Ok(()), Err)
    }

    fn state_path(&self) -> PathBuf {
        self.paths.production_root.join("set-identifier-state.json")
    }

    fn load(&self) -> Result<Option<SetState>> {
        let path = self.state_path();
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(read_json(&path)?)?))
    }

    fn save(&self, state: &SetState) -> Result<()> {
        atomic_write(&self.state_path(), &serde_json::to_string_pretty(state)?, false)
    }
}

fn snapshot(state: &SetState) -> SetIdentifierSnapshot {
    let stages: Vec<ProductionStageResult> = STAGES
        .iter()
        .map(|(id, name)| {
            let stage = state.stages.iter().find(|stage| stage.id == *id).cloned().unwrap_or_default();
            stage_result(id, name, stage.status, &stage.detail)
        })
        .collect();
    let outcome = workflow_outcome(state.completed, true, stages.iter().map(|stage| stage.status));
    let summary = match (&state.evaluation, state.completed) {
        (Some(evaluation), true) => format!("{}: {}", state.model_version, evaluation_summary(evaluation)),
        (_, true) => format!("{} completed.", state.model_version),
        _ if outcome == ProductionWorkflowOutcome::Failed => {
            "The last run failed. Choose Resume or Start Fresh.".into()
        }
        _ => format!("{} is unfinished.", state.model_version),
    };
    SetIdentifierSnapshot {
        recipe: state.recipe,
        early_stop: state.early_stop,
        outcome,
        summary,
        model_version: Some(state.model_version.clone()),
        stages,
        batch_size: (state.batch_size > 0).then_some(state.batch_size),
        completed_epoch: state.completed_epoch,
        evaluation: state.evaluation.clone(),
        export_path: state.export_path.clone(),
        unfinished: !state.completed,
    }
}

/// "97.1% right on 41,210 scans, 88.0% on 25 held-out photos, 90.0% on 10 benchmark photos."
pub fn evaluation_summary(evaluation: &Value) -> String {
    let mut parts: Vec<String> = [("synthetic", "scans"), ("real_validation", "held-out photos"), ("benchmark", "benchmark photos")]
        .iter()
        .filter_map(|(section, label)| {
            let section = evaluation.get(*section)?;
            let count = section.get("count")?.as_i64()?;
            let top1 = section.get("top1")?.as_f64()?;
            (count > 0).then(|| format!("{:.1}% on {} {label}", top1 * 100., n0(count)))
        })
        .collect();
    if parts.is_empty() {
        return "nothing to score yet".into();
    }
    parts[0] = parts[0].replacen(" on ", " right on ", 1);
    format!("{}.", parts.join(", "))
}
