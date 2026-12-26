//! CameraDatasetSyncService.cs: keeps camera/imports in step with the Railway bucket. Local changes queue in the
//! catalogue's outbox and upload in the background; remote changes download only when someone chooses Sync now.
//! Also the change tracker the camera store and the import call (`track_*`).
use crate::n0;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Timelike, Utc};
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::camera_annotation::{CameraImportDescriptor, CardAnnotation, CardIdentity};
use crate::camera_annotation_store::{CameraAnnotationStore, strip_bom};
use crate::camera_dataset_sync::{DatasetSyncConflict, DatasetSyncResult, DatasetSyncSnapshot};
use crate::camera_dataset_sync_catalog::{
    CameraDatasetSyncCatalog, DatasetSyncOperation, LocalHash, LocalHashes, PendingDatasetOperation, QueuedOperation,
    round_trip,
};
use crate::credentials::{DatasetSyncCredentials, DpapiSyncCredentialStore};
use crate::error::{Cancelled, check, is_cancelled};
use crate::object_store::{RailwayS3ObjectStore, RemoteDatasetObject, is_not_found};
use crate::paths::TrainingPaths;
use crate::training_result_exporter::sha256_file;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Upload,
    Download,
    Delete,
    Conflict,
    Verify,
}

pub struct DatasetPlan {
    pub local: usize,
    pub remote: usize,
    pub entries: Vec<(String, Transfer)>,
}

// Both preview and sync use the last synchronized version to identify the side that changed.
fn difference(local: &str, remote: &str, baseline: Option<&str>) -> Option<Transfer> {
    if local.eq_ignore_ascii_case(remote) {
        return None;
    }
    Some(match baseline {
        Some(base) if base.eq_ignore_ascii_case(local) => Transfer::Download,
        Some(base) if base.eq_ignore_ascii_case(remote) => Transfer::Upload,
        _ => Transfer::Conflict,
    })
}

const NOT_CONFIGURED: &str = "Dataset sync is not configured.";
/// The training photos' bucket prefix (camera/imports).
pub const TRAINING_PREFIX: &str = "camera/v1/";
/// The model benchmark's photos (camera/benchmark): their own prefix, so training sync never reads or writes them.
pub const BENCHMARK_PREFIX: &str = "benchmark/v1/";
pub const MAXIMUM_PARALLEL_TRANSFERS: usize = 8;
const HASH_WORKERS: usize = 4;
const HASH_BATCH: usize = 64;
const CATALOG_BATCH: usize = 128;
pub const CONNECTION_TEST_TIMEOUT: Duration = Duration::from_secs(15);

const IMAGE_EXTENSIONS: [&str; 3] = [".jpg", ".jpeg", ".png"];

/// InvalidDataException: a remote file or key this PC refuses to take.
#[derive(Debug)]
struct InvalidData(String);

impl std::fmt::Display for InvalidData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidData {}

fn invalid_data(message: impl Into<String>) -> anyhow::Error {
    InvalidData(message.into()).into()
}

/// The bucket's record of a deleted file, written to TOMBSTONES_PREFIX in the C# Toolbox's JSON shape.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DatasetTombstone {
    #[serde(default)]
    schema_version: i32,
    object_key: String,
    #[serde(serialize_with = "write_json_timestamp", deserialize_with = "read_json_timestamp")]
    deleted_utc: DateTime<Utc>,
}

/// System.Text.Json's DateTimeOffset: round-trip format with the fraction's trailing zeros trimmed.
fn write_json_timestamp<S: Serializer>(timestamp: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
    let fraction = format!("{:07}", timestamp.nanosecond() % 1_000_000_000 / 100);
    let fraction = fraction.trim_end_matches('0');
    let fraction = if fraction.is_empty() { String::new() } else { format!(".{fraction}") };
    serializer.serialize_str(&format!("{}{fraction}+00:00", timestamp.format("%Y-%m-%dT%H:%M:%S")))
}

fn read_json_timestamp<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DateTime<Utc>, D::Error> {
    let text = String::deserialize(deserializer)?;
    DateTime::parse_from_rfc3339(&text)
        .map(|parsed| parsed.with_timezone(&Utc))
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M:%S%.f").map(|naive| naive.and_utc()))
        .map_err(serde::de::Error::custom)
}

struct RemoteMaterial {
    path: PathBuf,
    sha256: String,
}

// Includes downloads still in flight when a sibling fails or the user cancels.
impl Drop for RemoteMaterial {
    fn drop(&mut self) {
        try_delete(&self.path);
    }
}

enum Reconciled {
    Unchanged,
    UploadQueued,
    Downloaded,
    Conflict,
}

pub struct CameraDatasetSyncService {
    this: Weak<Self>,
    runtime: Handle,
    paths: TrainingPaths,
    /// The local folder this sync keeps in step with its bucket `prefix`.
    root: PathBuf,
    prefix: &'static str,
    files_prefix: String,
    tombstones_prefix: String,
    credential_store: Arc<DpapiSyncCredentialStore>,
    catalog: CameraDatasetSyncCatalog,
    remote_gate: tokio::sync::Mutex<()>,
    lifetime: CancellationToken,
    // Shared with the benchmark's sync, so a connection saved on the Dataset Sync page reaches both.
    credentials: Arc<Mutex<Option<DatasetSyncCredentials>>>,
    worker_task: Mutex<Option<JoinHandle<()>>>,
    worker_scheduled: AtomicBool,
    is_running: AtomicBool,
    local_files: AtomicUsize,
    // The bucket's files as this PC last saw them; its size is the remote file count.
    known_remote_keys: Mutex<HashSet<String>>,
    started: Instant,
    last_progress_notification: AtomicU64,
    status: Mutex<String>,
    state: watch::Sender<u64>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl CameraDatasetSyncService {
    /// Call inside the tokio runtime: the background uploads run on it, whichever thread tracks a change later.
    pub fn new(paths: TrainingPaths, credential_store: Arc<DpapiSyncCredentialStore>) -> Result<Arc<Self>> {
        let credentials = Arc::new(Mutex::new(credential_store.load()));
        let root = paths.camera_imports_root.clone();
        Self::create(paths, credential_store, credentials, root, TRAINING_PREFIX, "dataset-sync.db")
    }

    /// The model benchmark's sync: camera/benchmark with BENCHMARK_PREFIX, its own catalogue, this one's connection.
    pub fn benchmark(&self) -> Result<Arc<Self>> {
        let root = self.paths.camera_benchmark_root.clone();
        Self::create(
            self.paths.clone(),
            self.credential_store.clone(),
            self.credentials.clone(),
            root,
            BENCHMARK_PREFIX,
            "benchmark-sync.db",
        )
    }

    fn create(
        paths: TrainingPaths,
        credential_store: Arc<DpapiSyncCredentialStore>,
        credentials: Arc<Mutex<Option<DatasetSyncCredentials>>>,
        root: PathBuf,
        prefix: &'static str,
        catalog_name: &str,
    ) -> Result<Arc<Self>> {
        let runtime = Handle::try_current().context("The dataset sync needs the tokio runtime.")?;
        let catalog = CameraDatasetSyncCatalog::new(&paths.camera_root.join(catalog_name))?;
        let known_remote_keys: HashSet<String> = catalog.synchronized_object_keys()?.into_iter().collect();
        let (state, _) = watch::channel(0u64);
        let service = Arc::new_cyclic(|this| Self {
            this: this.clone(),
            runtime,
            paths,
            root,
            prefix,
            files_prefix: format!("{prefix}files/"),
            tombstones_prefix: format!("{prefix}tombstones/"),
            credential_store,
            catalog,
            remote_gate: tokio::sync::Mutex::new(()),
            lifetime: CancellationToken::new(),
            credentials,
            worker_task: Mutex::new(None),
            worker_scheduled: AtomicBool::new(false),
            is_running: AtomicBool::new(false),
            local_files: AtomicUsize::new(0),
            known_remote_keys: Mutex::new(known_remote_keys),
            started: Instant::now(),
            last_progress_notification: AtomicU64::new(0),
            status: Mutex::new(NOT_CONFIGURED.into()),
            state,
        });
        if service.load_credentials().is_some() {
            service.set_status("Ready. Remote downloads run only when you choose Sync now.");
        }
        Ok(service)
    }

    /// Counts the local files and starts uploading what the queue holds. The window only: a headless command (where
    /// the C# Toolbox never built this service) must neither walk the photo library nor upload in the background.
    pub fn start(&self) {
        self.recount_local_files();
        if self.load_credentials().is_some() {
            // The benchmark's sync shares the training sync's connection, saved through the training sync.
            let mut status = lock(&self.status);
            if *status == NOT_CONFIGURED {
                *status = "Connection saved. Choose Sync now to merge this computer with the bucket.".into();
            }
            drop(status);
            self.raise_state_changed();
            self.schedule_worker();
        }
    }

    /// StateChanged: bumped whenever the snapshot may have changed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.state.subscribe()
    }

    pub fn load_credentials(&self) -> Option<DatasetSyncCredentials> {
        lock(&self.credentials).clone()
    }

    /// The local folder this sync mirrors (camera/imports or camera/benchmark).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether a bucket object (a conflict's key) belongs to this sync.
    pub fn owns_key(&self, object_key: &str) -> bool {
        object_key.starts_with(self.prefix)
    }

    fn object_key(&self, relative_path: &str) -> String {
        format!("{}{}", self.files_prefix, relative_path.replace('\\', "/").trim_start_matches('/'))
    }

    fn tombstone_key(&self, object_key: &str) -> String {
        format!("{}{}.json", self.tombstones_prefix, hex::encode(Sha256::digest(object_key.as_bytes())))
    }

    pub fn save_credentials(&self, credentials: DatasetSyncCredentials) -> Result<()> {
        self.credential_store.save(&credentials)?;
        *lock(&self.credentials) = Some(credentials);
        self.set_status("Connection saved. Choose Sync now to merge this computer with the bucket.");
        self.raise_state_changed();
        self.schedule_worker();
        Ok(())
    }

    pub fn get_snapshot(&self) -> Result<DatasetSyncSnapshot> {
        let (pending, failed) = self.catalog.counts()?;
        Ok(DatasetSyncSnapshot {
            is_configured: self.load_credentials().is_some(),
            is_running: self.is_running.load(Ordering::SeqCst),
            local_files: self.local_files.load(Ordering::SeqCst),
            remote_files: lock(&self.known_remote_keys).len(),
            pending_uploads: pending,
            failed_operations: failed,
            conflict_count: self.catalog.conflict_count()?,
            last_successful_sync_utc: self.catalog.last_successful_sync_utc()?,
            status: lock(&self.status).clone(),
        })
    }

    pub fn get_conflicts(&self) -> Result<Vec<DatasetSyncConflict>> {
        self.catalog.conflicts()
    }

    pub async fn test_connection(
        &self,
        credentials: &DatasetSyncCredentials,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let remote = RailwayS3ObjectStore::new(credentials)?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Cancelled.into()),
            probe = tokio::time::timeout(CONNECTION_TEST_TIMEOUT, remote.probe(self.prefix)) => match probe {
                Ok(result) => result,
                Err(_) => bail!(
                    "The Railway bucket did not respond within {} seconds. \
                     Check the endpoint and URL style against the bucket Credentials tab.",
                    CONNECTION_TEST_TIMEOUT.as_secs()
                ),
            },
        }
    }

    pub fn track_upload(&self, path: impl AsRef<Path>) {
        self.track_uploads(&[path.as_ref()]);
    }

    /// Many files at once: one queue write and one local recount instead of one per file.
    pub fn track_uploads<P: AsRef<Path>>(&self, paths: &[P]) {
        if self.load_credentials().is_none() {
            return;
        }
        let files: Vec<&Path> =
            paths.iter().map(AsRef::as_ref).filter(|path| path.is_file() && is_dataset_file(path)).collect();
        if files.is_empty() {
            return;
        }
        let queued = files
            .iter()
            .map(|path| self.upload_operation(path))
            .collect::<Result<Vec<_>>>()
            .and_then(|operations| self.catalog.queue_many(&operations));
        match queued {
            Ok(()) => {
                self.recount_local_files();
                self.set_status("Local changes are waiting to upload.");
                self.raise_state_changed();
                self.schedule_worker();
            }
            Err(error) => {
                self.set_status(format!("Could not queue a dataset upload: {error:#}"));
                self.raise_state_changed();
            }
        }
    }

    pub fn track_tree(&self, root: impl AsRef<Path>) {
        let root = root.as_ref();
        if self.load_credentials().is_none() || !root.is_dir() {
            return;
        }
        let queued = walkdir::WalkDir::new(root)
            .into_iter()
            .map(|entry| -> Result<Option<QueuedOperation>> {
                let entry = entry?;
                if !entry.file_type().is_file() || !is_dataset_file(entry.path()) {
                    return Ok(None);
                }
                Ok(Some(self.upload_operation(entry.path())?))
            })
            .filter_map(Result::transpose)
            .collect::<Result<Vec<_>>>()
            .and_then(|operations| self.catalog.queue_many(&operations));
        match queued {
            Ok(()) => {
                self.recount_local_files();
                self.set_status("Imported dataset files are waiting to upload.");
                self.raise_state_changed();
                self.schedule_worker();
            }
            Err(error) => {
                self.set_status(format!("Could not queue the imported dataset: {error:#}"));
                self.raise_state_changed();
            }
        }
    }

    pub fn track_deletion(&self, path: impl AsRef<Path>) {
        if self.load_credentials().is_none() {
            return;
        }
        let path = path.as_ref();
        let queued = self.relative_path(path).and_then(|relative| {
            self.catalog.queue(&self.object_key(&relative), &relative, DatasetSyncOperation::Delete, None)
        });
        match queued {
            Ok(()) => {
                // The callers delete first; one file less beats walking the whole tree once per deleted file.
                if is_dataset_file(path) && !path.exists() {
                    let _ = self.local_files.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
                }
                self.set_status("Local deletions are waiting to synchronize.");
                self.raise_state_changed();
                self.schedule_worker();
            }
            Err(error) => {
                self.set_status(format!("Could not queue a dataset deletion: {error:#}"));
                self.raise_state_changed();
            }
        }
    }

    pub async fn process_pending(&self, cancel: &CancellationToken) -> Result<()> {
        let Some(credentials) = self.load_credentials() else {
            return Ok(());
        };
        let _gate = self.acquire_remote_gate(cancel).await?;
        let result = async {
            self.set_running(true, Some("Uploading pending local dataset changes…".into()));
            let remote = RailwayS3ObjectStore::new(&credentials)?;
            self.process_pending_core(&remote, false, cancel).await?;
            let (pending, _) = self.catalog.counts()?;
            self.set_status(if pending == 0 {
                "All local changes are uploaded. Remote downloads run only with Sync now.".to_string()
            } else {
                format!("{} dataset operations are waiting to retry.", n0(pending))
            });
            Ok(())
        }
        .await;
        self.set_running(false, None);
        result
    }

    async fn remote_inventory(
        &self,
        remote: &RailwayS3ObjectStore,
        cancel: &CancellationToken,
    ) -> Result<Vec<RemoteDatasetObject>> {
        let known_remote = self.catalog.remote_hashes()?;
        let known_sha256 = |key: &str, etag: Option<&str>, size: i64| {
            known_remote
                .get(key)
                .filter(|known| Some(known.0.as_str()) == etag && known.1 == size)
                .map(|known| known.2.clone())
        };
        let report: &(dyn Fn(usize, usize) + Sync) =
            &|completed, total| self.report_phase_progress("Reading remote file details", completed, total);
        let remote_objects = remote.list(self.prefix, Some(&known_sha256), Some(report), cancel).await?;
        self.catalog.set_remote_hashes(&known_remote, &remote_objects)?;
        Ok(remote_objects)
    }

    /// Reads inventories, hash and tombstone metadata only. Never run the upload queue or mark files synchronized here.
    pub async fn preview(&self, cancel: &CancellationToken) -> Result<DatasetPlan> {
        let (token, _linked) = self.linked_with_lifetime(cancel);
        let _gate = self.acquire_remote_gate(&token).await?;
        let remote = RailwayS3ObjectStore::new(&self.load_credentials().ok_or_else(|| anyhow!(NOT_CONFIGURED))?)?;
        let objects = self.remote_inventory(&remote, &token).await?;
        let deleted = self.load_tombstones(&remote, &objects, &token).await?;
        crate::bulk_data_sync::run_blocking(|| {
            let baseline = self.catalog.synchronized_hashes()?;
            let hashes = self.catalog.local_hashes()?;
            let mut changes = BTreeMap::new();
            let files = self.enumerate_local_files();
            let mut local = HashSet::new();
            for path in &files {
                check(&token)?;
                local.insert(self.object_key(&self.relative_path(path)?));
            }
            let mut remote_count = 0;
            for item in objects.iter().filter(|item| item.key.starts_with(&self.files_prefix)) {
                check(&token)?;
                remote_count += 1;
                let key = &item.key;
                let path = self.local_path_from_key(key)?;
                local.remove(key);
                let action = if deleted.contains_key(key) {
                    Transfer::Delete
                } else if !path.is_file() {
                    Transfer::Download
                } else if let Some(remote) = &item.sha256 {
                    let (_, fingerprint) = self.local_hash(&path, &hashes, &token)?;
                    let Some(action) = difference(&fingerprint.2, remote, baseline.get(key).map(String::as_str)) else {
                        continue;
                    };
                    action
                } else {
                    Transfer::Verify
                };
                changes.insert(key.clone(), action);
            }
            for key in local {
                let action = if deleted.contains_key(&key) { Transfer::Delete } else { Transfer::Upload };
                changes.insert(key, action);
            }
            // A queued edit takes precedence over a previously observed remote deletion.
            for op in self.catalog.pending(true)? {
                let action = match op.operation {
                    DatasetSyncOperation::Upload if self.local_path_from_key(&op.object_key)?.is_file() => {
                        Transfer::Upload
                    }
                    _ => Transfer::Delete,
                };
                changes.insert(op.object_key, action);
            }
            let mut entries = Vec::with_capacity(changes.len());
            for (key, action) in changes {
                entries.push((self.relative_path(&self.local_path_from_key(&key)?)?, action));
            }
            Ok(DatasetPlan { local: files.len(), remote: remote_count, entries })
        })
    }

    pub async fn sync_now(&self, cancel: &CancellationToken) -> Result<DatasetSyncResult> {
        let credentials = self
            .load_credentials()
            .ok_or_else(|| anyhow!("Save the Railway bucket connection before synchronizing."))?;
        let (sync_cancel, _linked) = self.linked_with_lifetime(cancel);
        let _gate = self.acquire_remote_gate(&sync_cancel).await?;
        let result = self.sync_core(&credentials, &sync_cancel).await;
        // Otherwise the status stays at the phase that failed ("Reading the remote dataset inventory…"), and the
        // page's snapshot shows that in place of the failure.
        if let Err(error) = &result
            && !is_cancelled(error)
        {
            self.set_status(format!("Sync failed: {}", self.safe_error(error)));
        }
        self.set_running(false, None);
        result
    }

    async fn sync_core(
        &self,
        credentials: &DatasetSyncCredentials,
        cancel: &CancellationToken,
    ) -> Result<DatasetSyncResult> {
        self.set_running(true, Some("Synchronizing the camera dataset…".into()));
        // Even empty: the artwork trainer reads the benchmark's cards from its folder, and stops without one.
        std::fs::create_dir_all(&self.root)?;
        self.recount_local_files();
        let remote = RailwayS3ObjectStore::new(credentials)?;
        let mut uploaded = self.process_pending_core(&remote, true, cancel).await?;
        let mut errors = Vec::new();
        let (mut downloaded, mut deleted, mut conflicts) = (0, 0, 0);

        self.set_running(true, Some("Reading the remote dataset inventory…".into()));
        let remote_objects = self.remote_inventory(&remote, cancel).await?;
        let local_hashes_at_start = Arc::new(self.catalog.local_hashes()?);
        let mut local_hashes = LocalHashes::new();
        let mut remote_files: BTreeMap<String, RemoteDatasetObject> = remote_objects
            .iter()
            .filter(|item| item.key.starts_with(&self.files_prefix))
            .map(|item| (item.key.clone(), item.clone()))
            .collect();
        *lock(&self.known_remote_keys) = remote_files.keys().cloned().collect();
        // An upload still queued (it failed above) is a local change made after the deletion: keep the file for the
        // retry, whose upload removes the tombstone, instead of deleting it.
        let queued_uploads: HashSet<String> = self
            .catalog
            .pending(true)?
            .into_iter()
            .filter(|operation| operation.operation == DatasetSyncOperation::Upload)
            .map(|operation| operation.object_key)
            .collect();
        let mut tombstones = self.load_tombstones(&remote, &remote_objects, cancel).await?;
        tombstones.retain(|key, _| !queued_uploads.contains(key));
        self.raise_state_changed();

        let synchronized = self.catalog.synchronized_hashes()?;
        let mut updates = Vec::new();
        for tombstone in tombstones.values() {
            check(cancel)?;
            let local_path = self.local_path_from_key(&tombstone.object_key)?;
            if local_path.is_file() {
                std::fs::remove_file(&local_path)?;
                let _ = self
                    .local_files
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| Some(count.saturating_sub(1)));
                deleted += 1;
            }
            let marker = tombstone_marker(&tombstone.deleted_utc);
            if synchronized.get(&tombstone.object_key) != Some(&marker) {
                updates.push((tombstone.object_key.clone(), marker));
                if updates.len() >= CATALOG_BATCH || remote_files.contains_key(&tombstone.object_key) {
                    self.catalog.flush_synchronized(&mut updates)?;
                }
            }
            if remote_files.contains_key(&tombstone.object_key) {
                remote.delete(&tombstone.object_key, cancel).await?;
                remote_files.remove(&tombstone.object_key);
                self.record_remote_presence(&tombstone.object_key, false);
            }
        }

        self.catalog.flush_synchronized(&mut updates)?;
        let local_files = self
            .enumerate_local_files()
            .into_iter()
            .map(|path| Ok((self.object_key(&self.relative_path(&path)?), path)))
            .collect::<Result<Vec<_>>>()?;
        let missing_remote = local_files
            .iter()
            .filter(|(key, _)| !remote_files.contains_key(key) && !tombstones.contains_key(key))
            .map(|(key, path)| Ok((key.clone(), self.relative_path(path)?, DatasetSyncOperation::Upload, None)))
            .collect::<Result<Vec<_>>>()?;

        let changed = self
            .compare_files(remote_files, &synchronized, &local_hashes_at_start, &mut local_hashes, &mut errors, cancel)
            .await?;

        // Only the network and verification overlap. Recheck the local file before applying each result,
        // so an edit made while that file was waiting to download still goes through conflict detection.
        let total = changed.len();
        let started = Instant::now();
        let mut transferred = 0;
        let mut completed = 0;
        if total > 0 {
            self.set_running(true, Some(format!("Downloading files… 0 of {}", n0(total))));
        }
        let mut downloads = futures::stream::iter(changed)
            .map(|(item, path)| {
                let store = &remote;
                async move {
                    let result = self.materialize_remote(store, &item, cancel).await;
                    (item, path, result)
                }
            })
            .buffer_unordered(MAXIMUM_PARALLEL_TRANSFERS);
        let result = async {
            while let Some((item, path, result)) = downloads.next().await {
                check(cancel)?;
                let outcome = result.and_then(|material| {
                    transferred += item.size.max(0) as u64;
                    let action = self.reconcile(
                        &item.key,
                        &path,
                        &local_hashes,
                        &material,
                        synchronized.get(&item.key).map(String::as_str),
                        cancel,
                    )?;
                    if matches!(action, Reconciled::Downloaded | Reconciled::Unchanged) {
                        updates.push((item.key.clone(), material.sha256.clone()));
                    }
                    Ok(action)
                });
                match outcome {
                    Ok(Reconciled::Downloaded) => {
                        downloaded += 1;
                        local_hashes.remove(&self.relative_path(&path)?);
                    }
                    Ok(Reconciled::Conflict) => conflicts += 1,
                    Ok(Reconciled::Unchanged | Reconciled::UploadQueued) => {}
                    Err(error) if is_item_error(&error) => errors.push(format!("{}: {error:#}", item.key)),
                    Err(error) => return Err(error),
                }
                if updates.len() >= CATALOG_BATCH {
                    self.catalog.flush_synchronized(&mut updates)?;
                }
                completed += 1;
                self.report_sync_progress("Downloading files", completed, total, started, |seconds| {
                    format!("{:.0} KiB/s", transferred as f64 / 1024. / seconds)
                });
            }
            Ok(())
        }
        .await;
        drop(downloads);
        // Save completed files even if the next request failed or the sync was cancelled.
        self.catalog.flush_synchronized(&mut updates)?;
        result?;
        self.catalog.queue_many(&missing_remote)?;
        self.catalog.set_local_hashes(&local_hashes_at_start, &local_hashes)?;
        uploaded += self.process_pending_core(&remote, true, cancel).await?;

        if errors.is_empty() {
            self.catalog.set_last_successful_sync_utc(Some(Utc::now()))?;
        }
        let (remaining, _) = self.catalog.counts()?;
        self.set_status(if !errors.is_empty() {
            format!("Sync finished with {} errors.", n0(errors.len()))
        } else if conflicts > 0 {
            format!("Sync preserved {} conflicts for review.", n0(conflicts))
        } else if remaining > 0 {
            format!("Sync finished; {} operations still need retrying.", n0(remaining))
        } else {
            "Sync complete. This computer is safe to switch from.".to_string()
        });
        Ok(DatasetSyncResult { uploaded, downloaded, deleted, conflicts, errors })
    }

    async fn compare_files(
        &self,
        remote_files: BTreeMap<String, RemoteDatasetObject>,
        synchronized: &HashMap<String, String>,
        local_hashes_at_start: &Arc<LocalHashes>,
        local_hashes: &mut LocalHashes,
        errors: &mut Vec<String>,
        cancel: &CancellationToken,
    ) -> Result<Vec<(RemoteDatasetObject, PathBuf)>> {
        // Compare off the async executor. Workers only read the previous cache and the files on disk.
        let total = remote_files.len();
        self.report_phase_progress("Comparing files", 0, total);
        let mut updates = Vec::new();
        let mut changed = Vec::new();
        let started = Instant::now();
        let mut compared = 0;
        let service = self.this.upgrade().ok_or(Cancelled)?;
        let mut batches = futures::stream::iter(remote_files.into_values())
            .chunks(HASH_BATCH)
            .map(|batch| {
                let service = service.clone();
                let previous = local_hashes_at_start.clone();
                let token = cancel.clone();
                tokio::task::spawn_blocking(move || {
                    let mut results = Vec::with_capacity(batch.len());
                    for item in batch {
                        check(&token)?;
                        let local = service.local_path_from_key(&item.key).and_then(|path| {
                            let hash =
                                if path.is_file() { Some(service.local_hash(&path, &previous, &token)?) } else { None };
                            Ok((path, hash))
                        });
                        results.push((item, local));
                    }
                    anyhow::Ok(results)
                })
            })
            .buffered(HASH_WORKERS);
        while let Some(batch) = batches.next().await {
            check(cancel)?;
            let batch = batch??;
            compared += batch.len();
            for (item, local) in batch {
                let (path, hash) = match local {
                    Ok(local) => local,
                    Err(error) if is_item_error(&error) => {
                        errors.push(format!("{}: {error:#}", item.key));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if let Some((relative, fingerprint)) = hash {
                    let sha = &fingerprint.2;
                    let matched = item.sha256.as_ref().is_some_and(|advertised| sha.eq_ignore_ascii_case(advertised));
                    if matched && synchronized.get(&item.key) != Some(sha) {
                        updates.push((item.key.clone(), sha.clone()));
                    }
                    local_hashes.insert(relative, fingerprint);
                    if matched {
                        continue;
                    }
                }
                changed.push((item, path));
            }
            if updates.len() >= CATALOG_BATCH {
                self.catalog.flush_synchronized(&mut updates)?;
            }
            self.report_sync_progress("Comparing files", compared, total, started, |_| {
                format!("{} to download", n0(changed.len()))
            });
        }
        self.catalog.flush_synchronized(&mut updates)?;

        Ok(changed)
    }

    fn reconcile(
        &self,
        key: &str,
        local_path: &Path,
        local_hashes: &LocalHashes,
        remote_material: &RemoteMaterial,
        baseline: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Reconciled> {
        if !local_path.is_file() {
            validate_downloaded_file(local_path, &remote_material.path)?;
            move_file(&remote_material.path, local_path, false)?;
            self.local_files.fetch_add(1, Ordering::SeqCst);
            return Ok(Reconciled::Downloaded);
        }

        let (_, fingerprint) = self.local_hash(local_path, local_hashes, cancel)?;
        let local_sha = fingerprint.2;
        match difference(&local_sha, &remote_material.sha256, baseline) {
            None => Ok(Reconciled::Unchanged),
            Some(Transfer::Download) => {
                validate_downloaded_file(local_path, &remote_material.path)?;
                move_file(&remote_material.path, local_path, true)?;
                Ok(Reconciled::Downloaded)
            }
            Some(Transfer::Upload) => {
                self.catalog.queue(
                    key,
                    &self.relative_path(local_path)?,
                    DatasetSyncOperation::Upload,
                    Some(&local_sha),
                )?;
                Ok(Reconciled::UploadQueued)
            }
            _ => {
                self.preserve_conflict(key, local_path, &local_sha, remote_material)?;
                Ok(Reconciled::Conflict)
            }
        }
    }

    /// Resolve only the versions the user reviewed. Re-read S3 before replacing either copy.
    pub async fn resolve_conflict(
        &self,
        conflict: &DatasetSyncConflict,
        keep_local: bool,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let gate = self.acquire_remote_gate(cancel).await?;
        let key = &conflict.object_key;
        if !self.catalog.conflicts()?.contains(conflict) {
            bail!("The conflict changed. Review the latest copies.");
        }
        let remote = RailwayS3ObjectStore::new(&self.load_credentials().ok_or_else(|| anyhow!(NOT_CONFIGURED))?)?;
        let path = self.local_path_from_key(key)?;
        let mut current = RemoteMaterial { path: temporary_path()?, sha256: String::new() };
        remote.download(key, &current.path, cancel).await?;
        current.sha256 = crate::bulk_data_sync::run_blocking(|| sha256_file(&current.path, cancel))?;
        let local = crate::bulk_data_sync::run_blocking(|| sha256_file(&path, cancel))?;
        if current.sha256 != conflict.remote_sha256 || local != conflict.local_sha256 {
            bail!("A copy changed since this conflict was found. Sync again to refresh the comparison.");
        }
        if keep_local {
            remote.upload(key, &path, &local, cancel).await?;
            remote.delete(&self.tombstone_key(key), cancel).await?;
            self.record_remote_presence(key, true);
        } else {
            validate_downloaded_file(&path, &current.path)?;
            move_file(&current.path, &path, true)?;
        }
        self.catalog.set_synchronized(key, if keep_local { &local } else { &current.sha256 })?;
        self.catalog.remove_conflict(key)?;
        try_delete(&conflict.remote_copy_path);
        self.set_status("Conflict resolved.");
        drop(gate);
        self.raise_state_changed();
        Ok(())
    }

    /// DisposeAsync: stops the background uploads and waits for whatever holds the bucket to finish.
    pub async fn shutdown(&self) {
        self.lifetime.cancel();
        let worker = lock(&self.worker_task).take();
        if let Some(worker) = worker {
            let _ = worker.await;
        }
        let _ = self.remote_gate.lock().await;
    }

    // A file whose size and write time match the last hash taken of it is not read again.
    fn local_hash(&self, path: &Path, cache: &LocalHashes, cancel: &CancellationToken) -> Result<(String, LocalHash)> {
        let info = std::fs::metadata(path)?;
        let relative = self.relative_path(path)?;
        let length = info.len() as i64;
        let ticks = crate::camera_annotation_store::ticks(info.modified()?);
        if let Some(known) = cache.get(&relative)
            && known.0 == length
            && known.1 == ticks
        {
            return Ok((relative, known.clone()));
        }
        let sha = sha256_file(path, cancel)?;
        Ok((relative, (length, ticks, sha)))
    }

    async fn process_pending_core(
        &self,
        remote: &RailwayS3ObjectStore,
        include_deferred: bool,
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let completed = AtomicUsize::new(0);
        let operations = self.catalog.pending(include_deferred)?;
        futures::stream::iter(operations.into_iter().map(anyhow::Ok))
            .try_for_each_concurrent(MAXIMUM_PARALLEL_TRANSFERS, |operation| {
                let completed = &completed;
                async move { self.process_operation(remote, operation, completed, cancel).await }
            })
            .await?;
        Ok(completed.into_inner())
    }

    async fn process_operation(
        &self,
        remote: &RailwayS3ObjectStore,
        operation: PendingDatasetOperation,
        completed: &AtomicUsize,
        cancel: &CancellationToken,
    ) -> Result<()> {
        check(cancel)?;
        let key = operation.object_key.as_str();
        let transferred: Result<bool> = async {
            match operation.operation {
                DatasetSyncOperation::Upload => {
                    let path = self.root.join(&operation.relative_path);
                    if !path.is_file() {
                        self.catalog.queue(key, &operation.relative_path, DatasetSyncOperation::Delete, None)?;
                        return Ok(false);
                    }
                    // Off the task: try_for_each_concurrent polls every transfer on it, so an inline hash would stall them.
                    let hashed = path.clone();
                    let token = cancel.clone();
                    let sha = tokio::task::spawn_blocking(move || sha256_file(&hashed, &token)).await??;
                    remote.upload(key, &path, &sha, cancel).await?;
                    remote.delete(&self.tombstone_key(key), cancel).await?;
                    if !self.catalog.complete(&operation, Some(&sha))? {
                        return Ok(false);
                    }
                    self.record_remote_presence(key, true);
                }
                DatasetSyncOperation::Delete => {
                    let tombstone =
                        DatasetTombstone { schema_version: 1, object_key: key.to_string(), deleted_utc: Utc::now() };
                    let content = serde_json::to_vec(&tombstone)?;
                    let sha = hex::encode(Sha256::digest(&content));
                    remote.upload_bytes(&self.tombstone_key(key), content, &sha, cancel).await?;
                    remote.delete(key, cancel).await?;
                    if !self.catalog.complete(&operation, None)? {
                        return Ok(false);
                    }
                    self.record_remote_presence(key, false);
                }
            }
            completed.fetch_add(1, Ordering::SeqCst);
            self.report_transfer_progress();
            Ok(true)
        }
        .await;
        match transferred {
            Ok(_) => Ok(()),
            Err(error) if is_cancelled(&error) && cancel.is_cancelled() => Err(error),
            Err(error) => self.catalog.fail(&operation, &self.safe_error(&error)),
        }
    }

    fn record_remote_presence(&self, object_key: &str, exists: bool) {
        let mut keys = lock(&self.known_remote_keys);
        if exists {
            keys.insert(object_key.to_string());
        } else {
            keys.remove(object_key);
        }
    }

    /// Environment.TickCount64 for the throttle: milliseconds, never 0 once taken.
    fn now_ticks(&self) -> u64 {
        self.started.elapsed().as_millis() as u64 + 1
    }

    fn report_transfer_progress(&self) {
        let now = self.now_ticks();
        let previous = self.last_progress_notification.load(Ordering::SeqCst);
        if previous != 0 && now - previous.min(now) < 100 {
            return;
        }
        self.last_progress_notification.store(now, Ordering::SeqCst);
        let pending = self.catalog.counts().map(|counts| counts.0).unwrap_or(0);
        self.set_status(if pending > 0 {
            format!("Uploading camera dataset files… {} remaining.", n0(pending))
        } else {
            "Finishing dataset synchronization…".to_string()
        });
        self.raise_state_changed();
    }

    fn report_sync_progress(
        &self,
        phase: &str,
        completed: usize,
        total: usize,
        started: Instant,
        detail: impl FnOnce(f64) -> String,
    ) {
        if !self.progress_due(completed, total) {
            return;
        }
        let seconds = started.elapsed().as_secs_f64().max(0.001);
        let rate = completed as f64 / seconds;
        let mut status = format!("{phase}… {} of {}", n0(completed), n0(total));
        if seconds >= 1.0 && completed > 0 && completed < total {
            let remaining = ((total - completed) as f64 / rate).ceil() as u64;
            status.push_str(&format!(" · {rate:.1} files/s · {}", detail(seconds)));
            status.push_str(&format!(" · ~{}m {:02}s left", remaining / 60, remaining % 60));
        }
        self.set_status(status);
        self.raise_state_changed();
    }

    fn progress_due(&self, completed: usize, total: usize) -> bool {
        let now = self.now_ticks();
        let previous = self.last_progress_notification.load(Ordering::SeqCst);
        if completed < total && previous != 0 && now - previous.min(now) < 100 {
            return false;
        }
        self.last_progress_notification.store(now, Ordering::SeqCst);
        true
    }

    fn report_phase_progress(&self, phase: &str, completed: usize, total: usize) {
        if !self.progress_due(completed, total) {
            return;
        }
        self.set_status(if total == 0 {
            format!("{phase}… none found.")
        } else {
            format!("{phase}… {} of {}.", n0(completed), n0(total))
        });
        self.raise_state_changed();
    }

    async fn load_tombstones(
        &self,
        remote: &RailwayS3ObjectStore,
        objects: &[RemoteDatasetObject],
        cancel: &CancellationToken,
    ) -> Result<BTreeMap<String, DatasetTombstone>> {
        let mut result = BTreeMap::new();
        // Tombstones never change once written, so only new ones (by ETag) are downloaded.
        let cached = self.catalog.cached_tombstones()?;
        let mut seen = HashMap::new();
        let mut missing = Vec::new();
        for item in objects.iter().filter(|item| item.key.starts_with(&self.tombstones_prefix)) {
            check(cancel)?;
            if let Some(etag) = item.etag.as_deref().filter(|tag| !tag.is_empty())
                && let Some(known) = cached.get(&item.key)
                && known.0 == etag
            {
                seen.insert(item.key.clone(), known.clone());
            } else {
                missing.push(item.clone());
            }
        }
        let started = Instant::now();
        let total = missing.len();
        let mut completed = 0;
        let cached_count = seen.len();
        let mut requests = futures::stream::iter(missing)
            .map(|item| async move {
                let material = self.materialize_remote(remote, &item, cancel).await?;
                let bytes = tokio::fs::read(&material.path).await?;
                anyhow::Ok((item.key, item.etag.unwrap_or_default(), bytes))
            })
            .buffer_unordered(MAXIMUM_PARALLEL_TRANSFERS);
        while let Some(response) = requests.next().await {
            check(cancel)?;
            match response {
                // A re-upload after the listing removes the tombstone. It no longer applies.
                Err(error) if is_not_found(&error) => {}
                Err(error) => return Err(error),
                Ok((key, etag, content)) => {
                    seen.insert(key, (etag, content));
                }
            }
            completed += 1;
            self.report_sync_progress("Downloading deletion records", completed, total, started, |_| {
                format!("{} cached", n0(cached_count))
            });
        }
        // Apply in listing order even when requests finish out of order.
        for item in objects.iter().filter(|item| item.key.starts_with(&self.tombstones_prefix)) {
            check(cancel)?;
            let Some((_, content)) = seen.get(&item.key) else { continue };
            match serde_json::from_slice::<Option<DatasetTombstone>>(strip_bom(content)) {
                // One whose key maps to no file here is ignored: applying it would stop every sync.
                Ok(Some(tombstone))
                    if tombstone.schema_version == 1
                        && tombstone.object_key.starts_with(&self.files_prefix)
                        && self.local_path_from_key(&tombstone.object_key).is_ok() =>
                {
                    result.insert(tombstone.object_key.clone(), tombstone);
                }
                Ok(_) => {}
                Err(_) => self.set_status(format!("Ignored an invalid remote tombstone: {}", item.key)),
            }
        }
        seen.retain(|_, (etag, _)| !etag.is_empty());
        self.catalog.set_cached_tombstones(&cached, &seen)?;
        Ok(result)
    }

    async fn materialize_remote(
        &self,
        remote: &RailwayS3ObjectStore,
        item: &RemoteDatasetObject,
        cancel: &CancellationToken,
    ) -> Result<RemoteMaterial> {
        check(cancel)?;
        let mut material = RemoteMaterial { path: temporary_path()?, sha256: String::new() };
        remote.download(&item.key, &material.path, cancel).await?;
        let token = cancel.clone();
        let material = tokio::task::spawn_blocking(move || {
            material.sha256 = sha256_file(&material.path, &token)?;
            anyhow::Ok(material)
        })
        .await??;
        if let Some(advertised) = &item.sha256
            && !advertised.eq_ignore_ascii_case(&material.sha256)
        {
            return Err(invalid_data(format!("Remote hash metadata does not match {}.", item.key)));
        }
        Ok(material)
    }

    fn preserve_conflict(&self, key: &str, local_path: &Path, local_sha: &str, remote: &RemoteMaterial) -> Result<()> {
        let relative = self.relative_path(local_path)?;
        let conflict_root =
            self.paths.camera_root.join("sync-conflicts").join(Utc::now().format("%Y%m%d-%H%M%S%3f").to_string());
        let destination = conflict_root.join(format!("{relative}.remote"));
        move_file(&remote.path, &destination, false)?;
        self.catalog.add_conflict(&DatasetSyncConflict {
            object_key: key.to_string(),
            relative_path: relative,
            remote_copy_path: destination,
            local_sha256: local_sha.to_string(),
            remote_sha256: remote.sha256.clone(),
            created_utc: Utc::now(),
        })
    }

    /// The dataset files below camera/imports, unordered (a missing root yields none).
    fn local_dataset_files(&self) -> impl Iterator<Item = walkdir::DirEntry> {
        walkdir::WalkDir::new(&self.root)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_type().is_file() && is_dataset_file(entry.path()))
    }

    fn enumerate_local_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = self.local_dataset_files().map(walkdir::DirEntry::into_path).collect();
        files.sort_by_cached_key(|path| path.to_string_lossy().to_uppercase());
        files
    }

    // Runs after every tracked save: a count, without collecting and sorting the whole library.
    fn recount_local_files(&self) {
        self.local_files.store(self.local_dataset_files().count(), Ordering::SeqCst);
    }

    fn upload_operation(&self, path: &Path) -> Result<QueuedOperation> {
        let relative = self.relative_path(path)?;
        Ok((self.object_key(&relative), relative, DatasetSyncOperation::Upload, None))
    }

    /// The path below camera/imports with Windows separators, as the catalogue stores it.
    fn relative_path(&self, path: &Path) -> Result<String> {
        let full = std::path::absolute(path)?;
        match strip_root(&full, &self.root)? {
            Some(relative) => Ok(relative),
            None => bail!("Only files inside the camera imports directory can be synchronized."),
        }
    }

    pub fn local_path_from_key(&self, key: &str) -> Result<PathBuf> {
        let Some(relative) = key.strip_prefix(self.files_prefix.as_str()) else {
            return Err(invalid_data("The remote object key is outside the Deckino dataset prefix."));
        };
        let relative = relative.replace('/', "\\");
        let segments: Vec<&str> = relative.split('\\').filter(|segment| !segment.is_empty()).collect();
        if segments.is_empty()
            || segments
                .iter()
                .any(|segment| *segment == "." || *segment == ".." || segment.chars().any(is_invalid_file_name_char))
        {
            return Err(invalid_data("The remote object key contains an invalid Windows path."));
        }
        let candidate = std::path::absolute(self.root.join(&relative))?;
        if strip_root(&candidate, &self.root)?.is_none() {
            return Err(invalid_data("The remote object key attempts to escape the camera imports directory."));
        }
        Ok(candidate)
    }

    fn schedule_worker(&self) {
        if self.worker_scheduled.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(this) = self.this.upgrade() else {
            self.worker_scheduled.store(false, Ordering::SeqCst);
            return;
        };
        let worker = self.runtime.spawn(this.run_worker());
        *lock(&self.worker_task) = Some(worker);
    }

    async fn run_worker(self: Arc<Self>) {
        let lifetime = self.lifetime.clone();
        let processed = async {
            tokio::select! {
                biased;
                _ = lifetime.cancelled() => return Err(Cancelled.into()),
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
            self.process_pending(&lifetime).await
        }
        .await;
        match processed {
            Err(error) if is_cancelled(&error) && lifetime.is_cancelled() => {}
            Err(error) => {
                self.set_status(format!("Automatic dataset upload failed: {}", self.safe_error(&error)));
                self.raise_state_changed();
            }
            Ok(()) => {}
        }
        self.worker_scheduled.store(false, Ordering::SeqCst);
        if !lifetime.is_cancelled() && self.catalog.counts().map(|counts| counts.0 > 0).unwrap_or(false) {
            tokio::select! {
                _ = lifetime.cancelled() => {}
                _ = tokio::time::sleep(Duration::from_secs(10)) => {}
            }
            if !lifetime.is_cancelled() {
                self.schedule_worker();
            }
        }
    }

    /// SemaphoreSlim.WaitAsync(cancel): one bucket job at a time.
    async fn acquire_remote_gate(&self, cancel: &CancellationToken) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Cancelled.into()),
            gate = self.remote_gate.lock() => Ok(gate),
        }
    }

    /// CreateLinkedTokenSource(cancel, lifetime): cancelled by either; the guard ends the link.
    fn linked_with_lifetime(&self, cancel: &CancellationToken) -> (CancellationToken, DropGuard) {
        let linked = self.lifetime.child_token();
        let (watched, outer) = (linked.clone(), cancel.clone());
        self.runtime.spawn(async move {
            tokio::select! {
                _ = outer.cancelled() => watched.cancel(),
                _ = watched.cancelled() => {}
            }
        });
        (linked.clone(), linked.drop_guard())
    }

    /// SetRunning: `status` None keeps the current one.
    fn set_running(&self, value: bool, status: Option<String>) {
        self.is_running.store(value, Ordering::SeqCst);
        if let Some(status) = status {
            self.set_status(status);
        }
        self.raise_state_changed();
    }

    fn set_status(&self, status: impl Into<String>) {
        *lock(&self.status) = status.into();
    }

    fn raise_state_changed(&self) {
        self.state.send_modify(|version| *version = version.wrapping_add(1));
    }

    /// The error's message without the bucket's keys.
    fn safe_error(&self, error: &anyhow::Error) -> String {
        let mut message = format!("{error:#}");
        if let Some(credentials) = self.load_credentials() {
            if !credentials.secret_access_key.is_empty() {
                message = message.replace(&credentials.secret_access_key, "[redacted]");
            }
            if !credentials.access_key_id.is_empty() {
                message = message.replace(&credentials.access_key_id, "[redacted]");
            }
        }
        message
    }
}

fn tombstone_marker(timestamp: &DateTime<Utc>) -> String {
    format!("deleted:{}", round_trip(timestamp))
}

pub(crate) fn is_dataset_file(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().to_lowercase()).unwrap_or_default();
    let extension = name.rfind('.').map(|index| &name[index..]).unwrap_or("");
    IMAGE_EXTENSIONS.contains(&extension)
        || name.ends_with("._annotations.json")
        || name.ends_with("._identity.json")
        || name == ".deckino-import.json"
}

/// Path.GetInvalidFileNameChars on Windows.
pub(crate) fn is_invalid_file_name_char(c: char) -> bool {
    c < ' ' || matches!(c, '"' | '<' | '>' | '|' | ':' | '*' | '?' | '\\' | '/')
}

/// The rest of `full` below `root` (compared case-insensitively, like Windows), or None when it is not inside.
fn strip_root(full: &Path, root: &Path) -> Result<Option<String>> {
    let root = std::path::absolute(root)?;
    let root = format!("{}\\", root.to_string_lossy().trim_end_matches('\\'));
    let full = full.to_string_lossy();
    let mut characters = full.char_indices();
    for expected in root.chars() {
        match characters.next() {
            Some((_, actual)) if actual.to_lowercase().eq(expected.to_lowercase()) => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(full[characters.offset()..].to_string()))
}

/// The errors one remote file may fail with while the rest of the sync goes on: IOException, JsonException and
/// InvalidDataException in the C# Toolbox.
fn is_item_error(error: &anyhow::Error) -> bool {
    error.downcast_ref::<io::Error>().is_some()
        || error.downcast_ref::<serde_json::Error>().is_some()
        || error.downcast_ref::<InvalidData>().is_some()
}

fn validate_downloaded_file(destination: &Path, temporary: &Path) -> Result<()> {
    let destination_name = destination.to_string_lossy().to_lowercase();
    if !destination_name.ends_with(".json") {
        return Ok(());
    }
    let bytes = std::fs::read(temporary)?;
    let content = strip_bom(&bytes);
    let document: serde_json::Value = serde_json::from_slice(content)?;
    if !document.is_object() {
        return Err(invalid_data("The downloaded JSON file does not contain an object."));
    }
    if destination_name.ends_with("._annotations.json") {
        let annotation: CardAnnotation = serde_json::from_slice(content)?;
        if !CameraAnnotationStore::is_valid(&annotation) {
            return Err(invalid_data("The downloaded annotation is not valid."));
        }
    } else if destination_name.ends_with("._identity.json") {
        let identity: CardIdentity = serde_json::from_slice(content)?;
        if !CameraAnnotationStore::is_valid_identity(&identity) {
            return Err(invalid_data("The downloaded card identity is not valid."));
        }
    } else if destination.file_name().is_some_and(|name| name.eq_ignore_ascii_case(".deckino-import.json")) {
        // Read only to prove it parses: a descriptor that does not is refused like the C# Toolbox refuses it.
        let _: CameraImportDescriptor = serde_json::from_slice(content)?;
    }
    Ok(())
}

/// File.Move: also across volumes (the download folder is on the system drive, the data may not be). Across volumes
/// the copy lands beside the destination first, so a reader never sees half a file and a failed copy leaves the
/// local one intact; `overwrite: false` fails atomically when the destination appeared meanwhile.
fn move_file(source: &Path, destination: &Path, overwrite: bool) -> io::Result<()> {
    use crate::camera_annotation_store::{move_file as move_on_volume, with_suffix};
    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match move_on_volume(source, destination, overwrite) {
        // ERROR_NOT_SAME_DEVICE
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices || error.raw_os_error() == Some(17) => {
            let temporary = with_suffix(destination, &format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
            let moved =
                std::fs::copy(source, &temporary).and_then(|_| move_on_volume(&temporary, destination, overwrite));
            if temporary.exists() {
                let _ = std::fs::remove_file(&temporary);
            }
            moved?;
            // Moved; a leftover download is the caller's to remove, as on one volume.
            let _ = std::fs::remove_file(source);
            Ok(())
        }
        result => result,
    }
}

fn temporary_path() -> Result<PathBuf> {
    let root = std::env::temp_dir().join("deckino-dataset-sync");
    std::fs::create_dir_all(&root)?;
    Ok(root.join(format!("{}.download", uuid::Uuid::new_v4().simple())))
}

fn try_delete(path: &Path) {
    if path.is_file() {
        let _ = std::fs::remove_file(path);
    }
}
