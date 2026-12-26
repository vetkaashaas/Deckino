use super::super::model_benchmarks::SyncScores;
use super::*;
use deckino_core::model_publish::ModelExport;
use deckino_core::training_run_sync::TrainingRunListing;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Model {
    Finder,
    Recognizer,
    Set,
}
use Model::*;
pub(super) const MODELS: [Model; 3] = [Finder, Recognizer, Set];
impl Model {
    pub fn name(self) -> &'static str {
        match self {
            Finder => "Card finder",
            Recognizer => "Card recognizer",
            Set => "Set identifier",
        }
    }
    pub fn metric(self) -> &'static str {
        match self {
            Finder => "Cards found",
            Recognizer => "First choice",
            Set => "First-choice set",
        }
    }
    pub fn channel(self) -> &'static str {
        match self {
            Finder => "extractor",
            Recognizer => "artwork",
            Set => "set",
        }
    }
    pub fn kind(self) -> &'static str {
        match self {
            Finder => TrainingRunSyncService::EXTRACTION_KIND,
            Recognizer => TrainingRunSyncService::ARTWORK_KIND,
            Set => TrainingRunSyncService::SET_KIND,
        }
    }
    pub fn benchmark(self) -> events::BenchmarkModel {
        match self {
            Finder => events::BenchmarkModel::Finder,
            Recognizer => events::BenchmarkModel::Recognizer,
            Set => events::BenchmarkModel::Set,
        }
    }
    // The schemas shipped by Deckino.App/src/scan/model-store.ts when this PC has no export.
    fn default_schema(self) -> i32 {
        if self == Recognizer { 3 } else { 1 }
    }
}

#[derive(Clone)]
pub(super) struct Channel {
    pub model: Model,
    pub local: Option<String>,
    pub live: Option<String>,
    pub schema: i32,
    pub checked: bool,
    pub export: Option<ModelExport>,
    pub issue: Option<String>,
    pub can_prepare: bool,
    pub local_score: Option<f64>,
    pub live_score: Option<f64>,
    pub change: Option<f64>,
}
impl Channel {
    pub fn same(&self) -> bool {
        self.local.is_some() && self.live == self.local
    }
    pub fn older(&self) -> bool {
        self.local.as_ref().zip(self.live.as_ref()).is_some_and(|(a, b)| a < b)
    }
    pub fn publishable(&self) -> bool {
        self.checked && self.export.is_some() && !self.same()
    }
    pub fn ready(&self) -> bool {
        self.publishable() && !self.older()
    }
    pub fn bytes(&self) -> i64 {
        self.export.as_ref().map_or(0, |e| e.bytes)
    }
    pub fn status(&self) -> &'static str {
        if !self.checked {
            "Not checked"
        } else if self.same() {
            "In sync"
        } else if self.local.is_none() {
            "No local model"
        } else if self.older() {
            "Older on PC"
        } else if self.export.is_none() {
            "Check files"
        } else if self.live.is_none() {
            "First release"
        } else {
            "Update ready"
        }
    }
    async fn load(
        model: Model,
        services: &Services,
        cancel: &CancellationToken,
        online: bool,
        warnings: &mut Vec<String>,
    ) -> Self {
        let local = services.training_run_sync.current_version(model.kind());
        let mut issue = None;
        let export = local.as_deref().and_then(|v| match services.model_publish.inspect_export(model.channel(), v) {
            Ok(export) => Some(export),
            Err(error) => {
                issue = Some(redact(&error, services));
                None
            }
        });
        let schema = export.as_ref().map_or(model.default_schema(), |e| e.schema);
        let mut checked = false;
        let live = if online {
            match services.model_publish.live_version(model.channel(), schema, cancel).await {
                Ok(value) => {
                    checked = true;
                    value
                }
                Err(error) => {
                    warnings.push(format!("{} · {}", model.name(), redact(&error, services)));
                    None
                }
            }
        } else {
            None
        };
        let can_prepare = issue.is_some()
            && model != Set
            && services.model_publish.can_make_phone_files()
            && local.as_ref().is_some_and(|v| {
                v.starts_with(&format!("{}-run-", model.channel()))
                    && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                    && services.paths.artifact_root(v).is_dir()
            });
        Self {
            model,
            local,
            live,
            schema,
            checked,
            export,
            issue,
            can_prepare,
            local_score: None,
            live_score: None,
            change: None,
        }
    }
}

pub(super) struct Run {
    pub item: BucketTrainingRun,
    pub model: Model,
    pub bucket: bool,
    pub artifacts: bool,
    pub downloaded: bool,
    pub current: bool,
    pub live: bool,
    pub score: Option<f64>,
    pub change: Option<f64>,
    pub recipe: Option<String>,
    pub mobile: Option<i64>,
}
impl Run {
    pub fn location(&self, online: bool) -> &'static str {
        if !online {
            "This PC"
        } else if !self.bucket {
            "This PC only"
        } else if self.downloaded || self.artifacts {
            "PC + S3"
        } else {
            "S3 only"
        }
    }
    pub fn backup(&self) -> bool {
        !self.bucket && self.artifacts
    }
    pub fn action(&self) -> &'static str {
        if self.backup() {
            "Back up"
        } else if self.current {
            "Current"
        } else if self.downloaded {
            "Use on this PC"
        } else if self.artifacts {
            "Restore"
        } else if self.bucket {
            "Download"
        } else if self.mobile.is_some() {
            "Mobile files only"
        } else {
            "Incomplete"
        }
    }
}

#[derive(Default)]
pub(super) struct Inventory {
    pub online: bool,
    pub configured: bool,
    pub channels: Vec<Channel>,
    pub runs: Vec<Run>,
    pub warnings: Vec<String>,
}
impl Inventory {
    pub async fn load(services: Arc<Services>) -> anyhow::Result<Self> {
        let cancel = CancellationToken::new();
        let cache = services.clone();
        let scores = tokio::task::spawn_blocking(move || SyncScores::load(&cache, &CancellationToken::new()));
        let sync = &services.training_run_sync;
        let configured = sync.is_configured();
        let mut warnings = Vec::new();
        let mut online = false;
        let listing = if configured {
            match sync.apply_deletions(&cancel).await {
                Ok(removed) => {
                    for id in removed {
                        services.log.information("training-runs", &format!("Deleted {id} on another PC."));
                    }
                }
                Err(error) => warnings.push(redact(&error, &services)),
            }
            match sync.list(&cancel).await {
                Ok(listing) => {
                    online = true;
                    Some(listing)
                }
                Err(error) => {
                    warnings.push(redact(&error, &services));
                    None
                }
            }
        } else {
            None
        };
        let listing =
            listing.unwrap_or_else(|| TrainingRunListing { in_bucket: vec![], local_only: sync.local_runs() });
        let mut channels = Vec::new();
        for model in MODELS {
            channels.push(Channel::load(model, &services, &cancel, configured, &mut warnings).await);
        }
        let scores = scores.await?.unwrap_or_else(|error| {
            warnings.push(format!("Benchmark scores · {}", redact(&error, &services)));
            SyncScores::default()
        });
        let mut runs = Vec::new();
        for channel in &mut channels {
            let model = channel.model;
            let live = channel.live.as_deref();
            channel.live_score = live.and_then(|v| scores.summary(v, None).0);
            if let Some(local) = channel.local.as_deref() {
                (channel.local_score, channel.change) = scores.summary(local, live);
            }
            let mut group: Vec<_> = listing
                .in_bucket
                .iter()
                .map(|r| (r, true))
                .chain(listing.local_only.iter().map(|r| (r, false)))
                .filter(|(r, _)| r.kind == model.kind())
                .collect();
            group.sort_by(|a, b| b.0.model_version.cmp(&a.0.model_version));
            for (i, &(item, bucket)) in group.iter().enumerate() {
                let v = &item.model_version;
                let root = services.paths.artifact_root(v);
                let artifacts = sync.has_artifacts(item);
                let recipe = if model == Set && artifacts {
                    std::fs::File::open(root.join("set-evaluation.json"))
                        .ok()
                        .and_then(|file| {
                            serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(file)).ok()
                        })
                        .and_then(|report| report["recipe"].as_str().map(|s| ui::recipe_label(s).to_owned()))
                } else {
                    None
                };
                let mobile = services.model_publish.inspect_export(model.channel(), v).ok().map(|e| e.bytes);
                let (score, change) = scores.summary(v, group.get(i + 1).map(|(r, _)| r.model_version.as_str()));
                runs.push(Run {
                    item: item.clone(),
                    model,
                    bucket,
                    artifacts,
                    downloaded: sync.is_downloaded(item),
                    current: channel.local.as_ref() == Some(v),
                    live: channel.live.as_ref() == Some(v),
                    score,
                    change,
                    recipe,
                    mobile,
                });
            }
        }
        Ok(Self { online, configured, channels, runs, warnings })
    }
}
