//! The model benchmark: scores card extractor and artwork recognizer versions on the benchmark's photos
//! (camera/benchmark, which no trainer reads) with the training CLI's `score-benchmark`, which replays the phone's
//! pipeline, and set identifier versions with `score-set-benchmark` on the photos whose printing was checked. A score
//! is cached under the benchmark's current labels, so fixing a label or adding photos scores every model again on the
//! same answers.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::camera_annotation_store::{has_image_extension, move_file};
use crate::camera_dataset_sync_service::is_dataset_file;
use crate::error::check;
use crate::paths::TrainingPaths;
use crate::python::PythonProcessRunner;
use crate::training_result_exporter::sha256_file;

#[derive(Clone, Debug, Deserialize)]
pub struct BenchmarkScore {
    pub scored_utc: Option<String>,
    pub extractor_version: String,
    pub artwork_version: String,
    pub counts: BenchmarkCounts,
    pub summary: BenchmarkSummary,
    pub rows: Vec<BenchmarkRow>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BenchmarkCounts {
    pub photos: usize,
    pub cards: usize,
    pub no_card: usize,
    /// Photos without drawn corners or a reviewed card yet: not scored.
    pub unlabelled: usize,
}

/// Fractions are of all scored photos (end to end) or of the card photos (the rest); None when there are none.
#[derive(Clone, Debug, Deserialize)]
pub struct BenchmarkSummary {
    pub end_to_end_right: Option<f64>,
    pub end_to_end_wrong: Option<f64>,
    pub end_to_end_none: Option<f64>,
    pub ocr_rescues: usize,
    pub extractor_found: Option<f64>,
    pub extractor_false_finds: usize,
    /// Mean corner distance over the card's diagonal.
    pub corner_error_median: Option<f64>,
    /// The same over every card photo, capped at a tenth of the diagonal; a missed card counts as the cap.
    pub corner_error_capped_mean: Option<f64>,
    /// On the drawn corners: the recognizer alone, whatever the extractor did.
    pub artwork_top1: Option<f64>,
    /// The right card's score minus the best wrong card's, averaged: how surely the recognizer is right.
    pub artwork_margin_mean: Option<f64>,
    pub artwork_top5: Option<f64>,
    pub artwork_accepted_right: Option<f64>,
    pub artwork_accepted_wrong: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BenchmarkRow {
    /// Below camera/benchmark, with "/" separators.
    pub photo: String,
    /// The photo's folder: a shooting session.
    pub session: String,
    pub card_present: bool,
    pub card_name: Option<String>,
    pub extractor: RowExtractor,
    pub artwork: Option<RowArtwork>,
    pub end_to_end: RowOutcome,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RowExtractor {
    pub found: bool,
    pub corner_error: Option<f64>,
    /// Card photos only: `corner_error` capped, or the cap when the card was missed.
    pub capped_error: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RowArtwork {
    pub in_top5: Option<bool>,
    pub accepted: Option<bool>,
    pub name: Option<String>,
    pub correct: bool,
    pub margin: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RowOutcome {
    /// "right", "wrong" or "none".
    pub outcome: String,
    pub name: Option<String>,
    /// "embeddings", "ocr-top5" or "ocr-all".
    pub method: Option<String>,
}

/// One set identifier version on the benchmark's photos of cards with several printings whose printing was checked.
#[derive(Clone, Debug, Deserialize)]
pub struct SetBenchmarkScore {
    pub scored_utc: Option<String>,
    pub set_version: String,
    pub recipe: Option<String>,
    pub confidence_scale: Option<f64>,
    /// Identical photo labels and candidate printings, even across catalogue updates.
    pub comparison_id: String,
    pub counts: SetBenchmarkCounts,
    pub summary: SetBenchmarkSummary,
    pub rows: Vec<SetBenchmarkRow>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SetBenchmarkCounts {
    pub photos: usize,
    pub reserved: usize,
    /// Photos of a card with several printings that Set Annotation's Benchmark queue still holds: not scored.
    pub to_check: usize,
}

/// On the drawn corners, among the printings that share the card's artwork. Fractions of the scored photos.
#[derive(Clone, Debug, Deserialize)]
pub struct SetBenchmarkSummary {
    pub top1: Option<f64>,
    /// Set code of the top-ranked printing, only when several sets are possible.
    pub multi_set_top1: Option<f64>,
    pub multi_set_photos: usize,
    /// Only the multi-set decisions that clear the 90% threshold.
    pub multi_set_accepted: usize,
    pub multi_set_precision: Option<f64>,
    pub multi_set_wrong: usize,
    /// The right printing's score minus the best wrong one's, averaged.
    pub margin_mean: Option<f64>,
}

impl SetBenchmarkSummary {
    pub fn coverage(&self) -> Option<f64> {
        (self.multi_set_photos > 0).then(|| self.multi_set_accepted as f64 / self.multi_set_photos as f64)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct SetBenchmarkRow {
    pub task: Option<String>,
    pub set_correct: Option<bool>,
    pub card_width_px: Option<f64>,
    pub candidates: Option<usize>,
    pub photo: String,
    pub card_name: Option<String>,
    /// "SOC #330".
    pub printing: Option<String>,
    pub predicted_printing: Option<String>,
    pub confidence: Option<f64>,
    pub correct: bool,
    pub margin: Option<f64>,
}

/// A photo's row in either kind of score: what the comparisons read.
pub trait ScoredRow {
    fn photo(&self) -> &str;
    fn is_right(&self) -> bool;
}

impl ScoredRow for BenchmarkRow {
    fn photo(&self) -> &str {
        &self.photo
    }

    fn is_right(&self) -> bool {
        self.end_to_end.outcome == "right"
    }
}

impl ScoredRow for SetBenchmarkRow {
    fn photo(&self) -> &str {
        &self.photo
    }

    fn is_right(&self) -> bool {
        self.correct
    }
}

impl SetBenchmarkRow {
    /// What the set model said, in a few words.
    pub fn answer(&self) -> String {
        match (&self.predicted_printing, self.confidence) {
            (Some(printing), Some(confidence)) => {
                let percent = confidence * 100.;
                let display =
                    if confidence < 0.9 && percent >= 89.995 { "<90%".to_owned() } else { format!("{percent:.2}%") };
                format!("Best guess {printing} ({display})")
            }
            _ => "no answer (printings missing)".into(),
        }
    }
}

impl BenchmarkRow {
    /// What the phone made of the photo, in a few words.
    pub fn answer(&self) -> String {
        match (self.end_to_end.outcome.as_str(), self.card_present, self.extractor.found) {
            ("right", false, _) => "found no card".into(),
            (_, true, false) => "found no card".into(),
            (_, _, true) if self.end_to_end.name.is_none() => "unsure".into(),
            _ => format!("said {}", self.end_to_end.name.as_deref().unwrap_or("?")),
        }
    }
}

/// The phone models on this PC (data/training/mobile/<kind>), oldest first. `kind`: "extractor" or "artwork".
pub fn model_versions(paths: &TrainingPaths, kind: &str) -> Vec<String> {
    // What score-benchmark reads: a folder holding only a run's ONNX files can't be scored.
    let needed: &[&str] = if kind == "artwork" {
        &["recognizer.onnx", "mobile-manifest.json", "app-labels.json", "labels.json"]
    } else {
        &["extractor.onnx", "mobile-manifest.json", "thresholds.json"]
    };
    let mut versions: Vec<String> = std::fs::read_dir(paths.training_root.join("mobile").join(kind))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| needed.iter().all(|file| entry.path().join(file).is_file()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    // By the run's UTC time that ends each name, whatever comes before it.
    versions.sort_by(|a, b| a.rsplit('-').next().cmp(&b.rsplit('-').next()).then_with(|| a.cmp(b)));
    versions
}

/// The runs on this PC (data/training/artifacts) that have no phone files yet, so `model_versions` can't list them: a
/// pulled extractor, say, on a Toolbox that can't export it. Oldest first. `kind`: "extractor" or "artwork".
pub fn versions_without_phone_files(paths: &TrainingPaths, kind: &str) -> Vec<String> {
    let listed = model_versions(paths, kind);
    let mut versions: Vec<String> = std::fs::read_dir(&paths.artifacts_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        // Not the backups an import keeps (….replaced-…), import staging folders or learning-curve folders.
        .filter(|name| {
            name.starts_with(&format!("{kind}-run-"))
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !name.ends_with("-learning")
        })
        .filter(|name| !listed.contains(name))
        .collect();
    versions.sort_by(|a, b| a.rsplit('-').next().cmp(&b.rsplit('-').next()).then_with(|| a.cmp(b)));
    versions
}

/// The set identifier runs on this PC (data/training/artifacts) with what the app gets from one: printing.onnx and
/// its reference embeddings. Oldest first.
pub fn set_versions(paths: &TrainingPaths) -> Vec<String> {
    let mut versions: Vec<String> = std::fs::read_dir(&paths.artifacts_root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            ["printing.onnx", "printing-embeddings.npy", "printing-embeddings.json"]
                .iter()
                .all(|file| entry.path().join(file).is_file())
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        // Not the backups an import keeps (….replaced-…).
        .filter(|name| name.starts_with("set-run-") && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        .collect();
    versions.sort_by(|a, b| a.rsplit('-').next().cmp(&b.rsplit('-').next()).then_with(|| a.cmp(b)));
    versions
}

/// The benchmark's photos and labels as they are now: every score is cached under it.
pub fn fingerprint(paths: &TrainingPaths, cancel: &CancellationToken) -> Result<String> {
    let root = &paths.camera_benchmark_root;
    let mut files: Vec<(String, PathBuf)> = walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        // The synced photos and sidecars, but not the import notes: they don't change any answer.
        .filter(|entry| {
            is_dataset_file(entry.path()) && !entry.file_name().eq_ignore_ascii_case(".deckino-import.json")
        })
        .map(|entry| {
            let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
            (relative.to_string_lossy().replace('\\', "/").to_lowercase(), entry.into_path())
        })
        .collect();
    files.sort();
    let mut hash = Sha256::new();
    // What score-benchmark measures: bumped when it measures more, so the scores made before are made again.
    hash.update(
        "scorer 3
",
    );
    for (relative, path) in files {
        check(cancel)?;
        // Labels by content; photos (megabytes each, never edited in place) by size and write time.
        let stamp = if has_image_extension(&path) {
            let metadata = std::fs::metadata(&path)?;
            let modified = metadata.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            format!("{}:{}", metadata.len(), modified.as_nanos())
        } else {
            sha256_file(&path, cancel)?
        };
        hash.update(format!("{relative}\t{stamp}\n"));
    }
    Ok(hex::encode(hash.finalize())[..16].to_string())
}

fn cache_path(paths: &TrainingPaths, fingerprint: &str, extractor: &str, artwork: &str) -> PathBuf {
    paths.training_root.join("benchmark-scores").join(fingerprint).join(format!("{extractor}__{artwork}.json"))
}

/// The scores already made under `fingerprint`, by (extractor, artwork). Unreadable ones are left to be made again.
// ponytail: scores under older fingerprints stay on disk; delete training/benchmark-scores if it ever grows large.
pub fn cached_scores(paths: &TrainingPaths, fingerprint: &str) -> HashMap<(String, String), BenchmarkScore> {
    std::fs::read_dir(paths.training_root.join("benchmark-scores").join(fingerprint))
        .into_iter()
        .flatten()
        .flatten()
        // .partial files are runs that never finished, or whose labels changed under them.
        .filter(|entry| !entry.file_name().to_string_lossy().contains(".partial"))
        .filter_map(|entry| serde_json::from_slice::<BenchmarkScore>(&std::fs::read(entry.path()).ok()?).ok())
        .map(|score| ((score.extractor_version.clone(), score.artwork_version.clone()), score))
        .collect()
}

/// Set scores live beside the pairs', in a folder named for what score-set-benchmark measures: bumped when it measures
/// more, so the scores made before are made again.
fn set_cache_path(paths: &TrainingPaths, fingerprint: &str, version: &str) -> PathBuf {
    paths.training_root.join("benchmark-scores").join(fingerprint).join("set-4").join(format!("{version}.json"))
}

/// The set scores already made under `fingerprint`, by version.
pub fn cached_set_scores(paths: &TrainingPaths, fingerprint: &str) -> HashMap<String, SetBenchmarkScore> {
    std::fs::read_dir(set_cache_path(paths, fingerprint, "").parent().unwrap_or(Path::new("")))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().contains(".partial"))
        .filter_map(|entry| serde_json::from_slice::<SetBenchmarkScore>(&std::fs::read(entry.path()).ok()?).ok())
        .map(|score| (score.set_version.clone(), score))
        .collect()
}

/// Scores one pair on the phone's pipeline (10–20 s on the CPU); the page reads cached scores itself. `on_progress(done, total)`.
pub async fn score(
    runner: &PythonProcessRunner,
    paths: &TrainingPaths,
    database: &Path,
    fingerprint: &str,
    extractor: &str,
    artwork: &str,
    on_progress: &(dyn Fn(usize, usize) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<BenchmarkScore> {
    let arguments =
        ["score-benchmark", "--database", &database.to_string_lossy(), "--extractor", extractor, "--artwork", artwork]
            .map(str::to_string);
    let output = cache_path(paths, fingerprint, extractor, artwork);
    let what = format!("{extractor} with {artwork}");
    run_scorer(runner, paths, fingerprint, &output, &arguments, &what, on_progress, cancel).await
}

/// Scores one set identifier version on the benchmark photos whose printing was checked (seconds on the CPU).
pub async fn score_set(
    runner: &PythonProcessRunner,
    paths: &TrainingPaths,
    fingerprint: &str,
    version: &str,
    on_progress: &(dyn Fn(usize, usize) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<SetBenchmarkScore> {
    let arguments = ["score-set-benchmark", "--set", version].map(str::to_string);
    let output = set_cache_path(paths, fingerprint, version);
    run_scorer(runner, paths, fingerprint, &output, &arguments, version, on_progress, cancel).await
}

/// Runs a scoring command (its name and own arguments in `command`) into `output`, kept only if the labels didn't
/// change meanwhile.
#[allow(clippy::too_many_arguments)]
async fn run_scorer<T: DeserializeOwned>(
    runner: &PythonProcessRunner,
    paths: &TrainingPaths,
    fingerprint: &str,
    output: &Path,
    command: &[String],
    what: &str,
    on_progress: &(dyn Fn(usize, usize) + Send + Sync),
    cancel: &CancellationToken,
) -> Result<T> {
    let python = paths.virtual_environment_python();
    if !python.is_file() {
        bail!("The Deckino training runtime is not installed; prepare it on the Runner page first.");
    }
    std::fs::create_dir_all(output.parent().context("The score has no folder.")?)?;
    // A PC that hasn't synced a benchmark yet scores an empty one rather than failing.
    std::fs::create_dir_all(&paths.camera_benchmark_root)?;
    // Written beside, then moved into place: a cancelled run must not leave half a score in the cache.
    let partial = output.with_extension("partial.json");
    let mut arguments: Vec<String> = vec!["-m".into(), "deckino_training".into()];
    arguments.extend(command.iter().cloned());
    arguments.extend([
        "--training-root".into(),
        paths.training_root.to_string_lossy().into_owned(),
        "--output".into(),
        partial.to_string_lossy().into_owned(),
        "--benchmark-root".into(),
        paths.camera_benchmark_root.to_string_lossy().into_owned(),
    ]);
    let on_line = |_: &str, event: Option<&Value>| {
        if let Some(event) = event.filter(|event| event["event"] == "benchmark_progress") {
            let count = |key: &str| event[key].as_u64().unwrap_or(0) as usize;
            on_progress(count("done"), count("total"));
        }
    };
    let result = runner.run(&python, &arguments, "model-benchmark", &on_line, cancel, None).await?;
    if result.exit_code != 0 {
        let message = result
            .events
            .iter()
            .rev()
            .find_map(|event| (event["event"] == "error").then(|| event["message"].as_str()).flatten())
            .map_or_else(|| format!("see {}", result.log_path.display()), str::to_string);
        bail!("Scoring {what} failed: {message}");
    }
    // A label saved or a sync finished during the run: the score may mix old and new answers, so it isn't kept.
    let changed = match self::fingerprint(paths, cancel) {
        Ok(now) => now != fingerprint,
        // A photo deleted mid-walk fails the walk: that too is a change. Any other failure (a file locked for a
        // moment, a cancel) is only an error.
        Err(error)
            if error.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            true
        }
        Err(error) => {
            let _ = std::fs::remove_file(&partial);
            return Err(error);
        }
    };
    if changed {
        let _ = std::fs::remove_file(&partial);
        return Err(LabelsChanged.into());
    }
    let score = serde_json::from_slice(&std::fs::read(&partial)?)
        .with_context(|| format!("The score could not be read; see {}.", result.log_path.display()))?;
    move_file(&partial, output, true)?;
    Ok(score)
}

/// The benchmark's photos or labels changed while scoring: every pair still to score would be thrown away too.
#[derive(Debug)]
pub struct LabelsChanged;

impl std::fmt::Display for LabelsChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The benchmark's photos or labels changed while scoring; score again.")
    }
}

impl std::error::Error for LabelsChanged {}

/// Photo by photo: what B got right that A didn't, and the reverse.
pub struct Comparison<'a, R> {
    /// (B's row, A's row).
    pub fixed: Vec<(&'a R, &'a R)>,
    pub broken: Vec<(&'a R, &'a R)>,
    /// McNemar's exact test on the photos that changed: the chance of a split this lopsided if A and B were equally
    /// good. Below 0.05 the difference is real; above it, it could be luck.
    pub p_value: f64,
}

/// A's and B's rows.
pub fn compare<'a, R: ScoredRow>(a: &'a [R], b: &'a [R]) -> Comparison<'a, R> {
    let by_photo: HashMap<&str, &R> = a.iter().map(|row| (row.photo(), row)).collect();
    let (mut fixed, mut broken) = (Vec::new(), Vec::new());
    for row in b {
        if let Some(&before) = by_photo.get(row.photo()) {
            match (before.is_right(), row.is_right()) {
                (false, true) => fixed.push((row, before)),
                (true, false) => broken.push((row, before)),
                _ => {}
            }
        }
    }
    let p_value = mcnemar(fixed.len(), broken.len());
    Comparison { fixed, broken, p_value }
}

/// Two-sided exact binomial test of `fixed` against `broken` at one half each.
fn mcnemar(fixed: usize, broken: usize) -> f64 {
    let n = fixed + broken;
    let k = fixed.min(broken);
    // C(n, i) / 2^n, summed for i in 0..=k, each term in logs: 0.5^n alone underflows past n = 1074.
    let (mut log_term, mut tail) = (n as f64 * 0.5f64.ln(), 0.);
    for i in 0..=k {
        tail += log_term.exp();
        log_term += ((n - i) as f64 / (i + 1) as f64).ln();
    }
    (2. * tail).min(1.)
}

/// Photo by photo on one continuous measure (a corner error, a margin): on how many photos B did better or worse,
/// the mean change, and the Wilcoxon signed-rank test's chance of a split this lopsided if A and B were equally good.
pub struct PairedChange {
    pub better: usize,
    pub worse: usize,
    /// B minus A over the photos both measured, in the measure's own units.
    pub mean_change: f64,
    pub p_value: f64,
}

/// None when no photo has the measure on both sides. `negligible`: the change too small to matter, in the measure's
/// units.
pub fn compare_paired<R: ScoredRow>(
    a: &[R],
    b: &[R],
    measure: impl Fn(&R) -> Option<f64>,
    higher_is_better: bool,
    negligible: f64,
) -> Option<PairedChange> {
    let by_photo: HashMap<&str, &R> = a.iter().map(|row| (row.photo(), row)).collect();
    let changes: Vec<f64> =
        b.iter().filter_map(|row| Some(measure(row)? - measure(by_photo.get(row.photo())?)?)).collect();
    if changes.is_empty() {
        return None;
    }
    let mean_change = changes.iter().sum::<f64>() / changes.len() as f64;
    // Better or worse, by sign. A change of `negligible` or less is a tie, which the test leaves out: with many photos,
    // sub-pixel corner shifts or third-decimal margins would otherwise outvote the photos that really changed.
    let mut signed: Vec<f64> = changes
        .iter()
        .map(|change| if higher_is_better { *change } else { -change })
        .filter(|c| c.abs() > negligible.max(1e-9))
        .collect();
    signed.sort_by(|x, y| x.abs().total_cmp(&y.abs()));
    let n = signed.len();
    // Ranks of |change|, ties sharing their average rank.
    let (mut positive_ranks, mut tie_correction, mut start) = (0., 0., 0);
    while start < n {
        let mut end = start;
        while end + 1 < n && (signed[end + 1].abs() - signed[start].abs()).abs() <= 1e-12 {
            end += 1;
        }
        let rank = (start + end) as f64 / 2. + 1.;
        positive_ranks += signed[start..=end].iter().filter(|c| **c > 0.).count() as f64 * rank;
        let tied = (end - start + 1) as f64;
        tie_correction += tied * tied * tied - tied;
        start = end + 1;
    }
    let better = signed.iter().filter(|c| **c > 0.).count();
    // ponytail: the normal approximation (with continuity correction); exact tables if benchmarks shrink below ~10.
    let (count, expected) = (n as f64, n as f64 * (n as f64 + 1.) / 4.);
    let variance = count * (count + 1.) * (2. * count + 1.) / 24. - tie_correction / 48.;
    let p_value = if variance <= 0. {
        1.
    } else {
        let z = ((positive_ranks - expected).abs() - 0.5).max(0.) / variance.sqrt();
        erfc(z / std::f64::consts::SQRT_2).min(1.)
    };
    Some(PairedChange { better, worse: n - better, mean_change, p_value })
}

/// The complementary error function, to 1.2e-7 (Numerical Recipes' erfcc).
fn erfc(x: f64) -> f64 {
    let t = 1. / (1. + 0.5 * x.abs());
    let poly = -x * x - 1.26551223
        + t * (1.00002368
            + t * (0.37409196
                + t * (0.09678418
                    + t * (-0.18628806
                        + t * (0.27886807
                            + t * (-1.13520398 + t * (1.48851587 + t * (-0.82215223 + t * 0.17087277))))))));
    let value = t * poly.exp();
    if x >= 0. { value } else { 2. - value }
}
