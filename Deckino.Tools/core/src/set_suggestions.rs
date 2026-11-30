//! Keeps the current set model (current-set.json) loaded in a Python worker while Set Annotation is open, so each
//! photo's printings are ranked in well under a second. A newly trained or pulled model is picked up on the next
//! request. Guesses for review only: they are never saved as labels.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::camera_annotation::NormalizedPoint;
use crate::camera_annotation_store::full_path;
use crate::extraction_corner_suggestions::{PythonWorker, corners_payload, property, string};
use crate::log::ApplicationLogService;
use crate::paths::TrainingPaths;
use crate::python::PythonProcessRunner;
use crate::training_result_exporter::TrainingResultExporter;

/// One candidate printing: its cosine score and the softmax confidence among the photo's candidates.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SetCandidate {
    pub printing_id: String,
    pub score: f64,
    pub confidence: f64,
}

#[derive(Clone, Debug)]
pub struct SetSuggestion {
    pub model_version: String,
    /// Best first. Printings the model has no reference for are left out.
    pub candidates: Vec<SetCandidate>,
}

struct SetWorker {
    process: PythonWorker,
    model_version: String,
}

pub struct SetSuggestionService {
    paths: TrainingPaths,
    runner: Arc<PythonProcessRunner>,
    exporter: Arc<TrainingResultExporter>,
    application_log: Arc<ApplicationLogService>,
    // One request at a time; a request puts the worker back only after a clean reply.
    worker: tokio::sync::Mutex<Option<SetWorker>>,
}

impl SetSuggestionService {
    pub fn new(
        paths: TrainingPaths,
        runner: Arc<PythonProcessRunner>,
        exporter: Arc<TrainingResultExporter>,
        application_log: Arc<ApplicationLogService>,
    ) -> Self {
        Self { paths, runner, exporter, application_log, worker: tokio::sync::Mutex::new(None) }
    }

    /// This PC's current set model, if it has one: without one, Set Annotation preselects the labelled printing.
    pub fn current_model(&self) -> Option<String> {
        // The worker's files: a pointer left behind by a removed or half-extracted run suggests nothing.
        self.exporter.read_current_set_pointer().filter(|version| {
            let root = self.paths.artifact_root(version);
            ["printing.onnx", "printing-embeddings.npy", "printing-embeddings.json"]
                .iter()
                .all(|name| root.join(name).is_file())
        })
    }

    pub async fn suggest(
        &self,
        image_path: &Path,
        corners: &[NormalizedPoint],
        printing_ids: &[String],
    ) -> Result<SetSuggestion> {
        let mut slot = self.worker.lock().await;
        let cancel = CancellationToken::new();
        self.ensure_worker(&mut slot, &cancel).await?;
        let mut worker = slot.take().expect("worker started");
        match exchange(&mut worker.process, image_path, corners, printing_ids, &cancel).await {
            // The worker answered, even if only that this photo failed: it stays warm.
            Ok(answer) => {
                *slot = Some(worker);
                answer
            }
            Err(error) => {
                // A late reply must not reach the next photo.
                worker.process.stop().await;
                Err(error)
            }
        }
    }

    pub async fn shutdown(&self) {
        if let Some(worker) = self.worker.lock().await.take() {
            worker.process.stop().await;
        }
    }

    async fn ensure_worker(&self, slot: &mut Option<SetWorker>, cancel: &CancellationToken) -> Result<()> {
        let Some(pointer) = self.current_model() else {
            bail!("No set model on this PC yet: train one on Set Identifier or pull one on Model Sync.");
        };
        if let Some(worker) = slot.as_mut()
            && !worker.process.has_exited()
            && worker.model_version == pointer
        {
            return Ok(());
        }
        if let Some(previous) = slot.take() {
            previous.process.stop().await;
        }
        let python = self.paths.virtual_environment_python();
        if !python.is_file() {
            bail!("The Deckino training runtime is not installed; install it on the Embedding Training page first.");
        }
        let arguments: Vec<String> = vec![
            "-m".into(),
            "deckino_training".into(),
            "set-suggestion-worker".into(),
            "--training-root".into(),
            self.paths.training_root.to_string_lossy().into_owned(),
            "--model-version".into(),
            pointer.clone(),
        ];
        let mut process = PythonWorker::start(
            &self.runner,
            &python,
            &arguments,
            self.application_log.clone(),
            "set-suggestion-python",
            "Could not start the set suggestion worker.",
        )?;
        let ready = async {
            let Some(line) = process.read_line(Duration::from_secs(120), cancel).await? else {
                bail!("The set suggestion worker did not start; see the application log.");
            };
            let root: Value = serde_json::from_str(&line)?;
            if root.get("event").and_then(Value::as_str) != Some("set_worker_ready") {
                bail!(
                    "{}",
                    root.get("message").and_then(Value::as_str).unwrap_or("The set suggestion worker did not start.")
                );
            }
            Ok(())
        }
        .await;
        match ready {
            Ok(()) => {
                self.application_log.information("set-suggestion", &format!("Loaded {pointer} for set suggestions."));
                *slot = Some(SetWorker { process, model_version: pointer });
                Ok(())
            }
            Err(error) => {
                process.stop().await;
                Err(error)
            }
        }
    }
}

async fn exchange(
    process: &mut PythonWorker,
    image_path: &Path,
    corners: &[NormalizedPoint],
    printing_ids: &[String],
    cancel: &CancellationToken,
) -> Result<Result<SetSuggestion>> {
    let request_id = uuid::Uuid::new_v4().simple().to_string();
    let request = json!({
        "request_id": request_id,
        "image_path": full_path(image_path).to_string_lossy(),
        "corners": corners_payload(corners),
        "printing_ids": printing_ids,
    });
    process.write_line(&request.to_string()).await?;
    loop {
        let Some(line) = process.read_line(Duration::from_secs(30), cancel).await? else {
            bail!("The set suggestion worker stopped unexpectedly.");
        };
        let root: Value = serde_json::from_str(&line)?;
        if root.get("request_id").and_then(Value::as_str) != Some(request_id.as_str()) {
            continue;
        }
        if root.get("event").and_then(Value::as_str) == Some("set_suggestion_error") {
            let message = root.get("message").and_then(Value::as_str).unwrap_or("The set suggestion failed.");
            return Ok(Err(anyhow::anyhow!("{message}")));
        }
        return Ok(Ok(SetSuggestion {
            model_version: string(&root, "model_version")?,
            candidates: serde_json::from_value(property(&root, "candidates")?.clone())?,
        }));
    }
}
