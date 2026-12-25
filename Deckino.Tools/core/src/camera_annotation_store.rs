//! CameraAnnotationStore.cs: the camera photo library on disk, its annotation and identity sidecars, and the
//! thumbnail cache.

use std::collections::HashMap;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use image::ImageReader;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};

use crate::camera_annotation::{
    CameraDeleteResult, CameraImportDescriptor, CameraPhoto, CardAnnotation, CardIdentity, CardIdentityStatus,
    NormalizedPoint,
};
use crate::camera_dataset_sync_service::CameraDatasetSyncService;
use crate::paths::TrainingPaths;

pub const DEFAULT_THUMBNAIL_SIZE: u32 = 320;
// System.Drawing's default JPEG quality.
const THUMBNAIL_JPEG_QUALITY: u8 = 75;
const IMAGE_EXTENSIONS: [&str; 3] = ["jpg", "jpeg", "png"];
// DateTime ticks (100 ns since 0001-01-01) at the Unix epoch.
const UNIX_EPOCH_TICKS: i64 = 621_355_968_000_000_000;

#[derive(Clone, Default)]
struct AnnotationSummary {
    valid: bool,
    source_group: Option<String>,
    capture_condition: Option<String>,
    corners: Option<[NormalizedPoint; 4]>,
}

/// The metadata selected by a queue and the validated corners from the same scan.
pub struct QueuePhoto<T> {
    pub photo: CameraPhoto,
    pub label: T,
    pub corners: Option<[NormalizedPoint; 4]>,
}

pub struct CameraAnnotationStore {
    paths: TrainingPaths,
    /// camera/imports (the training photos) or camera/benchmark (the model benchmark's).
    root: PathBuf,
    change_tracker: Option<Arc<CameraDatasetSyncService>>,
    // Dimensions and annotation summaries, keyed by path + size + write time so a rescan only reads changed files.
    // ponytail: entries for replaced or deleted files are never evicted; fine for tens of thousands of photos.
    dimensions: Mutex<HashMap<String, (u32, u32)>>,
    annotations: Mutex<HashMap<String, AnnotationSummary>>,
}

/// One file of the imports tree, with the size and write time the directory walk already read.
struct ScannedFile {
    path: PathBuf,
    length: u64,
    modified: SystemTime,
}

impl CameraAnnotationStore {
    pub const CORNER_ORDER: [&'static str; 4] = ["TopLeft", "TopRight", "BottomRight", "BottomLeft"];
    /// Each point is the intersection of the two straight card edges (rounded corners ignored).
    pub const CORNER_CONVENTION: &'static str = "edge-intersection-v1";

    pub fn new(paths: TrainingPaths, change_tracker: Option<Arc<CameraDatasetSyncService>>) -> Self {
        let root = paths.camera_imports_root.clone();
        Self::with_root(paths, root, change_tracker)
    }

    /// The model benchmark's photos, with `change_tracker` its own sync (CameraDatasetSyncService::benchmark).
    pub fn benchmark(paths: TrainingPaths, change_tracker: Option<Arc<CameraDatasetSyncService>>) -> Self {
        let root = paths.camera_benchmark_root.clone();
        Self::with_root(paths, root, change_tracker)
    }

    fn with_root(paths: TrainingPaths, root: PathBuf, change_tracker: Option<Arc<CameraDatasetSyncService>>) -> Self {
        Self { paths, root, change_tracker, dimensions: Mutex::default(), annotations: Mutex::default() }
    }

    /// The library's root: camera/imports, or camera/benchmark for the benchmark's store.
    pub fn imports_root(&self) -> &Path {
        &self.root
    }

    /// training/camera, holding both libraries.
    pub fn camera_root(&self) -> &Path {
        &self.paths.camera_root
    }

    /// camera/imports and camera/benchmark.
    pub fn library_roots(&self) -> [&Path; 2] {
        [&self.paths.camera_imports_root, &self.paths.camera_benchmark_root]
    }

    pub fn is_benchmark(&self) -> bool {
        self.root == self.paths.camera_benchmark_root
    }

    /// Outside the imports root so dataset sync never sees the cache.
    pub fn thumbnails_root(&self) -> PathBuf {
        self.paths.camera_root.join("thumbnails")
    }

    /// A small JPEG of the photo, cached on disk. The key includes size and write time, so a replaced photo
    /// gets a fresh thumbnail.
    // ponytail: thumbnails of deleted photos stay in the cache; prune thumbnails_root if it ever grows large.
    pub fn load_thumbnail(&self, image_path: &Path, max_size: u32) -> Result<Vec<u8>> {
        let cache_path = self.thumbnail_cache_path(image_path, max_size)?;
        if cache_path.is_file() {
            return Ok(std::fs::read(&cache_path)?);
        }

        // Rust opens files sharing delete, so the photo itself can be deleted or moved while its thumbnail is being
        // made (not its folder: Windows won't move a folder with a file open in it).
        let source = decode_photo(image_path)?;
        let scale = (max_size as f64 / source.width().max(source.height()) as f64).min(1.0);
        let width = ((source.width() as f64 * scale).round_ties_even() as u32).max(1);
        let height = ((source.height() as f64 * scale).round_ties_even() as u32).max(1);
        let thumbnail = source.resize_exact(width, height, FilterType::Triangle).to_rgb8();
        let mut bytes = Vec::new();
        JpegEncoder::new_with_quality(Cursor::new(&mut bytes), THUMBNAIL_JPEG_QUALITY).encode_image(&thumbnail)?;

        // The cache is best effort; the thumbnail is still shown.
        let _ = (|| -> io::Result<()> {
            std::fs::create_dir_all(cache_path.parent().expect("cache file has a folder"))?;
            let temporary = with_suffix(&cache_path, &format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
            std::fs::write(&temporary, &bytes)?;
            std::fs::rename(&temporary, &cache_path)?;
            // Moved or deleted meanwhile: nothing would show this entry.
            if !image_path.exists() {
                std::fs::remove_file(&cache_path)?;
            }
            Ok(())
        })();
        Ok(bytes)
    }

    /// Makes sure the thumbnail is in the disk cache without reading it back when it already is.
    pub fn warm_thumbnail(&self, image_path: &Path, max_size: u32) -> Result<()> {
        if !self.thumbnail_cache_path(image_path, max_size)?.is_file() {
            self.load_thumbnail(image_path, max_size)?;
        }
        Ok(())
    }

    fn thumbnail_cache_path(&self, image_path: &Path, max_size: u32) -> Result<PathBuf> {
        let metadata = std::fs::metadata(image_path)?;
        Ok(self.thumbnail_cache_path_of(&full_path(image_path), &metadata, max_size))
    }

    fn thumbnail_cache_path_of(&self, full_path: &Path, metadata: &std::fs::Metadata, max_size: u32) -> PathBuf {
        let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
        let text =
            format!("{}|{}|{}|{max_size}", full_path.to_string_lossy().to_uppercase(), metadata.len(), ticks(modified));
        let key = hex::encode_upper(Sha1::digest(text.as_bytes()));
        self.thumbnails_root().join(&key[..2]).join(format!("{key}.jpg"))
    }

    pub fn annotation_path_for(image_path: &Path) -> PathBuf {
        sidecar_path(image_path, "._annotations.json")
    }

    pub fn identity_path_for(image_path: &Path) -> PathBuf {
        sidecar_path(image_path, "._identity.json")
    }

    /// Every photo below the imports root, by path, and how many image files could not be read (corrupt, locked, or
    /// removed mid-scan).
    pub fn scan_photos(&self) -> Result<(Vec<CameraPhoto>, usize)> {
        let (items, skipped) = self.scan_queue(|_, _| Some(()))?;
        Ok((items.into_iter().map(|item| item.photo).collect(), skipped))
    }

    /// Select by path and annotation presence before opening photos. The selector runs on the scan workers.
    /// A filtered photo is not counted as unreadable.
    pub fn scan_queue<T: Send>(
        &self,
        select: impl Fn(&Path, bool) -> Option<T> + Sync,
    ) -> Result<(Vec<QueuePhoto<T>>, usize)> {
        let imports_root = full_path(self.imports_root());
        if !imports_root.is_dir() {
            return Ok((Vec::new(), 0));
        }

        // One directory walk; its entries already carry size and write time, so no per-file stat calls follow.
        let mut all = Vec::new();
        for entry in walkdir::WalkDir::new(&imports_root) {
            // A folder or file removed mid-walk must not hide the rest of the library either.
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(metadata) = entry.metadata() else { continue };
            all.push(ScannedFile {
                path: entry.into_path(),
                length: metadata.len(),
                modified: metadata.modified().unwrap_or(UNIX_EPOCH),
            });
        }
        // Only for finding each photo's annotation; first wins because a case-sensitive folder can hold names that
        // differ by case.
        let mut files: HashMap<String, &ScannedFile> = HashMap::new();
        for file in &all {
            if file.path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) {
                files.entry(upper(&file.path)).or_insert(file);
            }
        }
        let descriptors = load_descriptors(&all);
        let mut images: Vec<&ScannedFile> = all.iter().filter(|file| has_image_extension(&file.path)).collect();
        images.sort_by_cached_key(|file| upper(&file.path));

        let threads = std::thread::available_parallelism().map_or(4, |count| count.get());
        let chunk = images.len().div_ceil(threads).max(1);
        let select = &select;
        let mut skipped = 0;
        let photos = std::thread::scope(|scope| {
            let workers: Vec<_> = images
                .chunks(chunk)
                .map(|images| {
                    let (files, descriptors, root) = (&files, &descriptors, &imports_root);
                    scope.spawn(move || {
                        let mut found = Vec::new();
                        let mut unreadable = 0;
                        for image in images {
                            let annotation_path = Self::annotation_path_for(&image.path);
                            let sidecar = files.get(&upper(&annotation_path));
                            let Some(label) = select(&image.path, sidecar.is_some()) else { continue };
                            let summary = sidecar.map(|file| self.summarize_annotation(file));
                            let corners = summary.as_ref().and_then(|s| s.corners);
                            match self.scan_photo(image, root, annotation_path, summary, descriptors) {
                                Some(photo) => found.push(QueuePhoto { photo, label, corners }),
                                None => unreadable += 1,
                            }
                        }
                        (found, unreadable)
                    })
                })
                .collect();
            let mut photos = Vec::new();
            for worker in workers {
                let (mut found, unreadable) = worker.join().expect("scan worker panicked");
                photos.append(&mut found);
                skipped += unreadable;
            }
            photos
        });
        Ok((photos, skipped))
    }

    // None: a corrupt or concurrently removed image must not hide the rest of the library.
    fn scan_photo(
        &self,
        image: &ScannedFile,
        root: &Path,
        annotation_path: PathBuf,
        annotation: Option<AnnotationSummary>,
        descriptors: &[(String, CameraImportDescriptor)],
    ) -> Option<CameraPhoto> {
        let image_path = &image.path;
        let stamp = stamp_of(image);
        let cached = self.dimensions.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&stamp).copied();
        let (width, height) = match cached {
            Some(dimensions) => dimensions,
            None => {
                let dimensions = Self::read_dimensions(image_path).ok()?;
                self.dimensions.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(stamp, dimensions);
                dimensions
            }
        };
        let has_annotation = annotation.is_some();
        let summary = annotation.unwrap_or_default();
        let upper_image = upper(image_path);
        let descriptor = find_descriptor(&upper_image, descriptors);
        Some(CameraPhoto {
            image_path: image_path.clone(),
            relative_path: image_path.strip_prefix(root).unwrap_or(image_path).to_string_lossy().into_owned(),
            annotation_path,
            source_group: match summary.source_group {
                Some(group) if !group.trim().is_empty() => group,
                _ => resolve_source_group(&upper_image, descriptor),
            },
            capture_condition: summary
                .capture_condition
                .or_else(|| descriptor.and_then(|d| d.capture_condition.clone())),
            image_width: width,
            image_height: height,
            is_annotated: summary.valid,
            has_invalid_annotation: has_annotation && !summary.valid,
            modified_utc: DateTime::<Utc>::from(image.modified),
            file_length: image.length,
        })
    }

    fn summarize_annotation(&self, file: &ScannedFile) -> AnnotationSummary {
        let stamp = stamp_of(file);
        if let Some(cached) = self.annotations.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&stamp) {
            return cached.clone();
        }
        let Ok(loaded) = deserialize::<CardAnnotation>(&file.path) else {
            // Locked or just removed: report it as unreadable this time, but read it again on the next scan.
            return AnnotationSummary::default();
        };
        let summary = loaded.map_or_else(AnnotationSummary::default, |annotation| {
            let valid = Self::is_valid(&annotation);
            let corners = match annotation.points() {
                [Some(tl), Some(tr), Some(br), Some(bl)] if valid => Some([tl, tr, br, bl]),
                _ => None,
            };
            AnnotationSummary {
                valid,
                corners,
                source_group: Some(annotation.source_group),
                capture_condition: annotation.capture_condition,
            }
        });
        self.annotations.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(stamp, summary.clone());
        summary
    }

    pub fn try_load(&self, annotation_path: &Path) -> Option<CardAnnotation> {
        deserialize(annotation_path).ok().flatten()
    }

    pub fn save_new(&self, image_path: &Path, annotation: &CardAnnotation) -> Result<()> {
        let path = Self::annotation_path_for(image_path);
        if !image_path.is_file() {
            bail!("{} is no longer in this library (moved or deleted); refresh the page.", file_name(image_path));
        }
        if path.exists() {
            bail!("An annotation already exists for {}.", file_name(image_path));
        }
        write_atomic(&path, annotation, false)?;
        self.track_upload(&path);
        Ok(())
    }

    pub fn update_existing(&self, image_path: &Path, annotation: &CardAnnotation) -> Result<()> {
        let path = Self::annotation_path_for(image_path);
        if !path.exists() {
            bail!("The annotation for {} no longer exists.", file_name(image_path));
        }
        write_atomic(&path, annotation, true)?;
        self.track_upload(&path);
        Ok(())
    }

    pub fn try_load_identity(&self, image_path: &Path) -> Option<CardIdentity> {
        let path = Self::identity_path_for(image_path);
        deserialize::<CardIdentity>(&path).ok().flatten().filter(Self::is_valid_identity)
    }

    pub fn save_identity(&self, image_path: &Path, identity: &CardIdentity) -> Result<()> {
        if !Self::is_valid_identity(identity) {
            bail!("The card identity has invalid fields.");
        }
        // A page's queue can outlive a Move to benchmark: a label beside no photo would sync to every PC.
        if !image_path.is_file() {
            bail!("{} is no longer in this library (moved or deleted); refresh the page.", file_name(image_path));
        }
        let path = Self::identity_path_for(image_path);
        write_atomic(&path, identity, true)?;
        self.track_upload(&path);
        Ok(())
    }

    pub fn is_valid_identity(identity: &CardIdentity) -> bool {
        let is_guid = |value: Option<&String>| value.is_some_and(|value| uuid::Uuid::parse_str(value).is_ok());
        !identity.image_file.trim().is_empty()
            && CardIdentityStatus::ALL.contains(&identity.status.as_str())
            && (!matches!(identity.status.as_str(), CardIdentityStatus::CONFIRMED | CardIdentityStatus::CORRECTED)
                || is_guid(identity.oracle_id.as_ref()))
            && (identity.printing_id.is_none() || is_guid(identity.printing_id.as_ref()))
            && identity.predicted_corners.as_ref().is_none_or(|corners| {
                corners.len() == 4 && corners.iter().all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y))
            })
    }

    /// Not tracked here: the import tracks its whole batch once it is written (a recount per sidecar walks the library).
    pub fn write_imported(&self, image_path: &Path, annotation: &CardAnnotation) -> Result<()> {
        write_atomic(&Self::annotation_path_for(image_path), annotation, true)
    }

    /// The identity sidecar (card label) goes with the photo, or on its own with `delete_identities` so the photo
    /// returns to Identify Card as well as the Corner Annotator.
    pub fn delete_files(
        &self,
        photos: &[CameraPhoto],
        delete_photos: bool,
        delete_identities: bool,
    ) -> Result<CameraDeleteResult> {
        let mut result =
            CameraDeleteResult { deleted_photos: 0, deleted_annotations: 0, errors: Vec::new(), deleted_identities: 0 };
        let delete_identities = delete_identities || delete_photos;
        for photo in photos {
            let deleted = (|| -> io::Result<()> {
                if photo.annotation_path.exists() {
                    std::fs::remove_file(&photo.annotation_path)?;
                    self.track_deletion(&photo.annotation_path);
                    result.deleted_annotations += 1;
                }
                let identity_path = photo.identity_path();
                if delete_identities && identity_path.exists() {
                    // A phone scan's sidecar is the only copy of the phone's corners and guesses: when the photo
                    // stays, only the review is cleared, so it returns to Identify Card with the phone's guesses.
                    let phone = self
                        .try_load_identity(&photo.image_path)
                        .filter(|identity| !delete_photos && matches!(identity.source.as_str(), "phone" | "shared"));
                    match phone {
                        Some(identity) => self
                            .save_identity(&photo.image_path, &identity.without_review())
                            .map_err(io::Error::other)?,
                        None => {
                            std::fs::remove_file(&identity_path)?;
                            self.track_deletion(&identity_path);
                        }
                    }
                    result.deleted_identities += 1;
                }
                if delete_photos && photo.image_path.exists() {
                    std::fs::remove_file(&photo.image_path)?;
                    self.track_deletion(&photo.image_path);
                    result.deleted_photos += 1;
                }
                Ok(())
            })();
            if let Err(error) = deleted {
                result.errors.push(format!("{}: {error}", photo.relative_path));
            }
        }
        Ok(result)
    }

    /// Moves training photos nobody has labelled yet into the benchmark's library (with the phone's guesses), and
    /// deletes them from training on every PC through sync. One with drawn corners or a reviewed card may already be
    /// in a trained model, which would flatter it on the benchmark: those stay. Returns the moved count and why the
    /// others stayed.
    pub fn move_to_benchmark(
        &self,
        photos: &[CameraPhoto],
        benchmark: &CameraAnnotationStore,
    ) -> Result<(usize, Vec<String>)> {
        if self.is_benchmark() || !benchmark.is_benchmark() {
            bail!("Photos move from the training library to the benchmark only.");
        }
        let (mut moved, mut errors, mut uploads) = (0, Vec::new(), Vec::new());
        for photo in photos {
            let identity_path = photo.identity_path();
            let reviewed = identity_path.exists()
                && self.try_load_identity(&photo.image_path).is_none_or(|identity| {
                    identity.status != CardIdentityStatus::UNREVIEWED || identity.reviewed_utc.is_some()
                });
            if photo.annotation_path.exists() || reviewed {
                errors.push(format!(
                    "{}: kept, it is already {} so a trained model may have seen it.",
                    photo.relative_path,
                    if reviewed { "identified" } else { "annotated" }
                ));
                continue;
            }
            let destination = benchmark.imports_root().join(&photo.relative_path);
            let destination_identity = Self::identity_path_for(&destination);
            let result = (|| -> io::Result<()> {
                if destination.exists()
                    || destination_identity.exists()
                    || Self::annotation_path_for(&destination).exists()
                {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "the benchmark already has this photo"));
                }
                std::fs::create_dir_all(destination.parent().unwrap_or(benchmark.imports_root()))?;
                std::fs::rename(&photo.image_path, &destination)?;
                if identity_path.exists()
                    && let Err(error) = std::fs::rename(&identity_path, &destination_identity)
                {
                    // Both or neither: a photo moved without its phone guesses would leave them behind in training.
                    if let Err(rollback) = std::fs::rename(&destination, &photo.image_path) {
                        // It did leave training: both syncs must know, or the training copy downloads back.
                        self.track_deletion(&photo.image_path);
                        uploads.push(destination.clone());
                        return Err(io::Error::other(format!(
                            "{error}; the photo stayed in the benchmark without its phone guesses ({rollback})"
                        )));
                    }
                    return Err(error);
                }
                self.track_deletion(&photo.image_path);
                uploads.push(destination.clone());
                if destination_identity.exists() {
                    self.track_deletion(&identity_path);
                    uploads.push(destination_identity.clone());
                }
                // Its batch's import note (session and capture condition) goes along as a copy: the batch's other
                // photos stay in training. Best effort: without it the photo only loses that metadata.
                let note = photo
                    .image_path
                    .ancestors()
                    .skip(1)
                    .take_while(|folder| folder.starts_with(&self.root))
                    .find_map(|folder| Some(folder.join(".deckino-import.json")).filter(|note| note.is_file()));
                if let Some(note) = note
                    && let Ok(relative) = note.strip_prefix(&self.root)
                {
                    let copy = benchmark.imports_root().join(relative);
                    if !copy.exists() && std::fs::copy(&note, &copy).is_ok() {
                        uploads.push(copy);
                    }
                }
                Ok(())
            })();
            match result {
                Ok(()) => moved += 1,
                Err(error) => errors.push(format!("{}: {error}", photo.relative_path)),
            }
        }
        // One queue write and one recount for the whole selection.
        if let Some(tracker) = &benchmark.change_tracker {
            tracker.track_uploads(&uploads);
        }
        Ok((moved, errors))
    }

    pub fn is_valid(annotation: &CardAnnotation) -> bool {
        if annotation.image_width <= 0 || annotation.image_height <= 0 || annotation.image_file.trim().is_empty() {
            return false;
        }
        if !annotation.card_present {
            return annotation.points().iter().all(Option::is_none);
        }
        annotation
            .points()
            .iter()
            .all(|point| point.is_some_and(|point| (0.0..=1.0).contains(&point.x) && (0.0..=1.0).contains(&point.y)))
    }

    /// Reads only the header instead of decoding the whole photo.
    pub fn read_dimensions(image_path: &Path) -> Result<(u32, u32)> {
        Ok(ImageReader::open(image_path)?.with_guessed_format()?.into_dimensions()?)
    }

    fn track_upload(&self, path: &Path) {
        if let Some(tracker) = &self.change_tracker {
            tracker.track_upload(path);
        }
    }

    fn track_deletion(&self, path: &Path) {
        if let Some(tracker) = &self.change_tracker {
            tracker.track_deletion(path);
        }
    }
}

/// CameraPhotoQueue.OrderByQueue: oldest (or newest) file time first, then by relative path.
// ponytail: "newest" is the local file time, so on a fresh clone it is the sync download order.
pub fn order_by_queue(photos: &mut [CameraPhoto], newest_first: bool) {
    order_by_queue_by(photos, |photo| photo, newest_first);
}

pub fn order_by_queue_by<T>(items: &mut [T], photo: impl Fn(&T) -> &CameraPhoto, newest_first: bool) {
    let path = |item: &T| photo(item).relative_path.to_uppercase();
    if newest_first {
        items.sort_by_cached_key(|item| (std::cmp::Reverse(photo(item).modified_utc), path(item)));
    } else {
        items.sort_by_cached_key(|item| (photo(item).modified_utc, path(item)));
    }
}

/// Pretty JSON through a temporary file, so a reader never sees half a sidecar. `overwrite: false` fails when the
/// file already exists.
pub fn write_atomic<T: Serialize + ?Sized>(path: &Path, value: &T, overwrite: bool) -> Result<()> {
    std::fs::create_dir_all(path.parent().context("The path has no folder.")?)?;
    let temporary = with_suffix(path, &format!(".tmp-{}", uuid::Uuid::new_v4().simple()));
    let written = std::fs::write(&temporary, serde_json::to_vec_pretty(value)?)
        .and_then(|()| move_file(&temporary, path, overwrite));
    if temporary.exists() {
        let _ = std::fs::remove_file(&temporary);
    }
    Ok(written?)
}

/// File.Move(from, to, overwrite). Windows' rename always replaces, so `overwrite: false` links the new name first:
/// that fails atomically when the file appeared meanwhile.
pub(crate) fn move_file(from: &Path, to: &Path, overwrite: bool) -> io::Result<()> {
    if overwrite {
        return std::fs::rename(from, to);
    }
    let exists =
        || io::Error::new(io::ErrorKind::AlreadyExists, format!("The file '{}' already exists.", to.display()));
    match std::fs::hard_link(from, to) {
        // Moved: a source that won't delete now is the callers' leftover temporary file, which they remove.
        Ok(()) => {
            let _ = std::fs::remove_file(from);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(exists()),
        // ponytail: FAT/exFAT has no hard links; check-then-rename there (racy, as the coordinator serializes writers).
        Err(_) if !to.exists() => std::fs::rename(from, to),
        Err(_) => Err(exists()),
    }
}

/// `path` with `suffix` appended to its file name.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

/// A photo, decoded as stored (EXIF orientation ignored). A baseline JPEG that keeps each colour in its own scan
/// (non-interleaved: 8 old imports) goes to Windows' decoder: zune-jpeg 0.5.15 makes it green stripes.
pub fn decode_photo(image_path: &Path) -> Result<image::DynamicImage> {
    let bytes = std::fs::read(image_path)?;
    if is_non_interleaved_jpeg(&bytes) {
        return decode_with_windows(&bytes);
    }
    Ok(ImageReader::new(Cursor::new(bytes)).with_guessed_format()?.decode()?)
}

/// Whether the first scan of a baseline JPEG carries fewer colours than the frame.
fn is_non_interleaved_jpeg(bytes: &[u8]) -> bool {
    let (mut at, mut components) = (2, 0);
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    while let (Some(0xFF), Some(&marker), Some(length)) = (bytes.get(at), bytes.get(at + 1), bytes.get(at + 2..at + 4)) {
        match marker {
            0xC0 | 0xC1 => components = bytes.get(at + 9).copied().unwrap_or(0),
            0xDA => return bytes.get(at + 4).is_some_and(|&scan| scan < components),
            _ => {}
        }
        at += 2 + u16::from_be_bytes([length[0], length[1]]) as usize;
    }
    false
}

fn decode_with_windows(bytes: &[u8]) -> Result<image::DynamicImage> {
    use windows::Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat, BitmapTransform, ColorManagementMode, ExifOrientationMode,
    };
    use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.join()?;
    let pixels = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Rgba8,
            BitmapAlphaMode::Straight,
            &BitmapTransform::new()?,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )?
        .join()?
        .DetachPixelData()?;
    let image = image::RgbaImage::from_raw(decoder.PixelWidth()?, decoder.PixelHeight()?, pixels.to_vec())
        .context("Windows decoded the photo to the wrong size.")?;
    Ok(image::DynamicImage::ImageRgba8(image))
}

/// Path.GetFullPath.
pub(crate) fn full_path(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

pub(crate) fn has_image_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| IMAGE_EXTENSIONS.contains(&extension.to_string_lossy().to_lowercase().as_str()))
}

/// File.ReadAllText drops a UTF-8 byte order mark; serde_json does not.
pub(crate) fn strip_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

/// Ok(None) for unreadable JSON; a read failure is an Err, since a locked file may read fine later.
fn deserialize<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    let bytes = std::fs::read(path)?;
    Ok(serde_json::from_slice(strip_bom(&bytes)).ok())
}

fn sidecar_path(image_path: &Path, suffix: &str) -> PathBuf {
    let stem = image_path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    image_path.parent().unwrap_or(Path::new("")).join(stem + suffix)
}

/// Windows paths compare case-insensitively.
fn upper(path: &Path) -> String {
    path.to_string_lossy().to_uppercase()
}

/// DateTime.Ticks of a file time.
pub(crate) fn ticks(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(since) => UNIX_EPOCH_TICKS + (since.as_nanos() / 100) as i64,
        Err(before) => UNIX_EPOCH_TICKS - (before.duration().as_nanos() / 100) as i64,
    }
}

fn stamp_of(file: &ScannedFile) -> String {
    format!("{}|{}|{}", upper(&file.path), file.length, ticks(file.modified))
}

/// The import descriptors in the tree, deepest folder first, each with its folder as an upper-case full path ending
/// in a separator (the scanned paths are already full).
fn load_descriptors(files: &[ScannedFile]) -> Vec<(String, CameraImportDescriptor)> {
    let mut descriptors: Vec<(String, CameraImportDescriptor)> = files
        .iter()
        .filter(|file| file_name(&file.path).eq_ignore_ascii_case(".deckino-import.json"))
        .filter_map(|file| {
            let descriptor = deserialize::<CameraImportDescriptor>(&file.path).ok().flatten()?;
            Some((upper(file.path.parent()?) + std::path::MAIN_SEPARATOR_STR, descriptor))
        })
        .collect();
    descriptors.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
    descriptors
}

/// `image`: the photo's upper-case full path.
fn find_descriptor<'a>(
    image: &str,
    descriptors: &'a [(String, CameraImportDescriptor)],
) -> Option<&'a CameraImportDescriptor> {
    descriptors.iter().find(|(root, _)| image.starts_with(root.as_str())).map(|(_, descriptor)| descriptor)
}

/// `image`: the photo's upper-case full path.
fn resolve_source_group(image: &str, descriptor: Option<&CameraImportDescriptor>) -> String {
    let Some(descriptor) = descriptor else {
        return String::new();
    };
    let separator = std::path::MAIN_SEPARATOR_STR;
    descriptor
        .sources
        .iter()
        .find(|source| image.contains(&format!("{separator}{}{separator}", source.imported_folder.to_uppercase())))
        .map_or_else(|| descriptor.batch_id.clone(), |source| source.source_group.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera_annotation::IdentityCandidate;

    #[test]
    fn deleting_identities_keeps_the_phones_guesses() {
        let root = std::env::temp_dir().join(format!("deckino-delete-test-{}", std::process::id()));
        let store = CameraAnnotationStore::new(TrainingPaths::new(&root), None);
        let folder = store.imports_root().join("phone-scans");
        std::fs::create_dir_all(&folder).unwrap();
        let photo = |name: &str| CameraPhoto {
            image_path: folder.join(name),
            relative_path: name.into(),
            annotation_path: CameraAnnotationStore::annotation_path_for(&folder.join(name)),
            source_group: String::new(),
            capture_condition: None,
            image_width: 480,
            image_height: 640,
            is_annotated: false,
            has_invalid_annotation: false,
            modified_utc: Utc::now(),
            file_length: 0,
        };
        let (phone, toolbox) = (photo("phone.jpg"), photo("toolbox.jpg"));
        // Labels are only saved beside a photo that is there.
        std::fs::write(&phone.image_path, b"").unwrap();
        std::fs::write(&toolbox.image_path, b"").unwrap();
        let candidate = IdentityCandidate { oracle_id: uuid::Uuid::nil().to_string(), score: 0.7, prototype: 1 };
        let reviewed = CardIdentity {
            status: CardIdentityStatus::CONFIRMED.into(),
            oracle_id: Some(uuid::Uuid::nil().to_string()),
            reviewed_utc: Some(Utc::now()),
            toolbox_candidates: Some(vec![candidate.clone()]),
            ..CardIdentity::new("phone.jpg")
        };
        let sent = CardIdentity { source: "phone".into(), candidates: vec![candidate], ..reviewed.clone() };
        store.save_identity(&phone.image_path, &sent).unwrap();
        store
            .save_identity(&toolbox.image_path, &CardIdentity { image_file: "toolbox.jpg".into(), ..reviewed })
            .unwrap();

        store.delete_files(&[phone.clone(), toolbox.clone()], false, true).unwrap();

        let kept = store.try_load_identity(&phone.image_path).expect("the phone's sidecar is kept");
        assert_eq!(kept, sent.without_review());
        assert_eq!(kept.status, CardIdentityStatus::UNREVIEWED);
        assert_eq!(kept.candidates.len(), 1);
        assert!(!toolbox.identity_path().exists());
        // Deleting the photo itself still takes its sidecar along.
        store.delete_files(&[phone.clone()], true, true).unwrap();
        assert!(!phone.identity_path().exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
