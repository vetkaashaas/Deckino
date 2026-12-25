//! Model Benchmarks: every card extractor and artwork recognizer on this PC, scored on the benchmark's photos
//! (camera/benchmark, which no trainer ever reads) through the phone's own pipeline. Compares two models of each kind
//! (by default the latest two) photo by photo, and charts every version so a regression stands out. Set models are
//! scored on their own, on the benchmark photos whose printing was checked on Set Annotation.

use deckino_core::n0;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use deckino_core::camera_annotation_store::DEFAULT_THUMBNAIL_SIZE;
use deckino_core::model_benchmark::{self, BenchmarkRow, BenchmarkScore, ScoredRow, SetBenchmarkScore};
use deckino_core::services::Services;
use futures::StreamExt;
use gpui_kit::component::chart::LineChart;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

mod goals;
mod hints;
const DISPLAY_NAME: &str = "Benchmarks";
const PIPELINE: usize = 3;
/// A corner shift of a quarter percent of the card's size (about a pixel in the phone's frame) or less is a tie.
const NEGLIGIBLE_CORNER_ERROR: f64 = 0.0025;
/// A recognizer margin change this small is a tie: it changes no decision the app makes.
const NEGLIGIBLE_MARGIN: f64 = 0.02;
/// Changed photos shown per side; the rest are counted.
const CHANGES_SHOWN: usize = 12;

type Scores = HashMap<(String, String), Arc<BenchmarkScore>>;
type SetScores = HashMap<String, Arc<SetBenchmarkScore>>;

/// The benchmark's labels as they are now, and the scores already made under them. Blocking.
fn load_scores(services: &Services, cancel: &CancellationToken) -> anyhow::Result<(String, Scores, SetScores)> {
    let fingerprint = model_benchmark::fingerprint(&services.paths, cancel)?;
    let scores = model_benchmark::cached_scores(&services.paths, &fingerprint)
        .into_iter()
        .map(|(pair, score)| (pair, Arc::new(score)))
        .collect();
    let set_scores = model_benchmark::cached_set_scores(&services.paths, &fingerprint)
        .into_iter()
        .map(|(version, score)| (version, Arc::new(score)))
        .collect();
    Ok((fingerprint, scores, set_scores))
}

/// One scoring run: an extractor with a recognizer, or a set model on its own.
#[derive(Clone, PartialEq)]
enum Job {
    Pair(String, String),
    Set(String),
}

enum Scored {
    Pair(BenchmarkScore),
    Set(SetBenchmarkScore),
}

pub fn entry(services: Arc<Services>, _window: &mut Window, cx: &mut App) -> PageEntry {
    let view = cx.new(|_| ModelBenchmarksPage::new(services));
    let opened = view.clone();
    PageEntry {
        key: "modelBenchmarks",
        name: DISPLAY_NAME.into(),
        icon: IconName::ChartLine,
        view: view.into(),
        opened: Some(Rc::new(move |_, cx| {
            opened.update(cx, |page, cx| {
                if let Some(request) = events::AppEvents::global(cx).update(cx, |ev, _| ev.benchmark_request.take()) {
                    page.tab = request.0 as usize;
                    page.history = false;
                    page.examples = false;
                    page.example_filter = 0;
                    page.offset = 0;
                    page.requested = Some((page.tab, request.1));
                    page.apply_request();
                }
                page.reload(cx)
            })
        })),
        left: None,
    }
}

/// A or B.
const A: usize = 0;
const B: usize = 1;

/// The model kinds, as the versions columns.
const EXTRACTOR: usize = events::BenchmarkModel::Finder as usize;
const ARTWORK: usize = events::BenchmarkModel::Recognizer as usize;
const SET: usize = events::BenchmarkModel::Set as usize;

struct ModelBenchmarksPage {
    tab: usize,
    history: bool,
    examples: bool,
    example_filter: usize,
    offset: usize,
    reading_report: bool,
    reports: HashMap<(usize, String), Result<goals::Report, String>>,
    requested: Option<(usize, Option<String>)>,
    jump_warning: Option<String>,
    services: Arc<Services>,
    extractors: Vec<String>,
    artworks: Vec<String>,
    sets: Vec<String>,
    /// Runs on this PC without phone files yet, so they can't be scored: [extractor, artwork].
    without_phone_files: [Vec<String>; 2],
    /// The run whose phone files are being made.
    making_phone_files: Option<String>,
    /// The picked versions, as indices into `extractors` / `artworks`: [A, B].
    extractor: [Option<usize>; 2],
    artwork: [Option<usize>; 2],
    set: [Option<usize>; 2],
    /// Arc: every render compares A and B, and must not copy their rows to do it.
    scores: Scores,
    set_scores: SetScores,
    status: String,
    /// (done, total) photos of the pair being scored.
    progress: Option<(usize, usize)>,
    busy: bool,
    cancel: Option<CancellationToken>,
    thumbnails: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    loading: HashSet<PathBuf>,
    /// Bumped by a reload: a thumbnail load started before it may hold the photo as it was.
    thumbnail_generation: u64,
}

impl ModelBenchmarksPage {
    fn new(services: Arc<Services>) -> Self {
        Self {
            services,
            tab: SET,
            history: false,
            examples: false,
            example_filter: 0,
            offset: 0,
            reading_report: false,
            reports: HashMap::new(),
            requested: None,
            jump_warning: None,
            extractors: Vec::new(),
            artworks: Vec::new(),
            sets: Vec::new(),
            without_phone_files: [Vec::new(), Vec::new()],
            making_phone_files: None,
            extractor: [None; 2],
            artwork: [None; 2],
            set: [None; 2],
            scores: HashMap::new(),
            set_scores: HashMap::new(),
            status: "Score the models to compare them.".into(),
            progress: None,
            busy: false,
            cancel: None,
            thumbnails: HashMap::new(),
            loading: HashSet::new(),
            thumbnail_generation: 0,
        }
    }

    /// The models on this PC and the scores already made under the benchmark's current labels. No scoring.
    fn apply_request(&mut self) {
        self.jump_warning = None;
        if let Some((kind, Some(ref id))) = self.requested {
            if let Some(index) = self.versions(kind).0.iter().position(|v| v == id) {
                match kind {
                    EXTRACTOR => self.extractor[B] = Some(index),
                    ARTWORK => self.artwork[B] = Some(index),
                    _ => self.set[B] = Some(index),
                }
            } else {
                self.jump_warning =
                    Some(format!("No local benchmark export for {id}. Showing the selected version instead."))
            }
        }
    }
    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let loaded = rt::spawn(async move {
                // The models are listed even when the benchmark can't be read (a photo deleted mid-walk).
                tokio::task::spawn_blocking(move || {
                    let scores = load_scores(&services, &CancellationToken::new())
                        .map(|(_, scores, set_scores)| (scores, set_scores));
                    let without = ["extractor", "artwork"]
                        .map(|kind| model_benchmark::versions_without_phone_files(&services.paths, kind));
                    (
                        [
                            model_benchmark::model_versions(&services.paths, "extractor"),
                            model_benchmark::model_versions(&services.paths, "artwork"),
                            model_benchmark::set_versions(&services.paths),
                        ],
                        scores,
                        without,
                    )
                })
                .await
                .map_err(anyhow::Error::from)
            })
            .await;
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                let ([extractors, artworks, sets], scores, without) = match loaded {
                    Ok(loaded) => loaded,
                    Err(error) => (Default::default(), Err(error), [Vec::new(), Vec::new()]),
                };
                page.without_phone_files = without;
                page.extractor = keep_picks(&page.extractors, page.extractor, &extractors);
                page.artwork = keep_picks(&page.artworks, page.artwork, &artworks);
                page.update_sets(sets);
                page.extractors = extractors;
                page.artworks = artworks;
                if page.requested.is_some() {
                    page.apply_request();
                    page.requested = None;
                }
                match scores {
                    Ok((scores, set_scores)) => {
                        page.scores = scores;
                        page.set_scores = set_scores;
                        // Photos may have been replaced by a sync: load them again, and retry any that failed.
                        images::release(page.thumbnails.drain().filter_map(|(_, image)| image).collect::<Vec<_>>(), cx);
                        page.loading.clear();
                        page.thumbnail_generation += 1;
                        page.status = page.scoring_status();
                    }
                    Err(error) => {
                        events::report_error(cx, &page.services.log, "modelBenchmarks.reload", &error);
                        page.scores.clear();
                        page.set_scores.clear();
                        page.status = format!("Could not read the benchmark: {error:#}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pair(&self, side: usize) -> Option<(String, String)> {
        Some((self.extractors.get(self.extractor[side]?)?.clone(), self.artworks.get(self.artwork[side]?)?.clone()))
    }

    fn score_of(&self, side: usize) -> Option<&Arc<BenchmarkScore>> {
        self.scores.get(&self.pair(side)?)
    }

    fn set_score_of(&self, side: usize) -> Option<&Arc<SetBenchmarkScore>> {
        self.set_scores.get(self.sets.get(self.set[side]?)?)
    }

    fn update_sets(&mut self, versions: Vec<String>) {
        // Follow the newest export when the previous default pair was selected.
        let defaults = keep_picks(&[], [None; 2], &self.sets);
        self.set = if self.set == defaults {
            keep_picks(&[], [None; 2], &versions)
        } else {
            keep_picks(&self.sets, self.set, &versions)
        };
        self.sets = versions;
    }

    /// A and B, then every extractor with B's recognizer and every recognizer with B's extractor (the charts); then
    /// the set models A and B and every other set model.
    fn jobs_to_score(&self) -> Vec<Job> {
        let mut pairs: Vec<(String, String)> = [A, B].iter().filter_map(|&side| self.pair(side)).collect();
        if let Some((extractor, artwork)) = self.pair(B) {
            pairs.extend(self.extractors.iter().rev().map(|version| (version.clone(), artwork.clone())));
            pairs.extend(self.artworks.iter().rev().map(|version| (extractor.clone(), version.clone())));
        }
        pairs.retain(|pair| !self.scores.contains_key(pair));
        let sets = [A, B]
            .iter()
            .filter_map(|&side| self.sets.get(self.set[side]?))
            .chain(self.sets.iter().rev())
            .filter(|version| !self.set_scores.contains_key(*version));
        let mut jobs: Vec<Job> = pairs.into_iter().map(|(e, a)| Job::Pair(e, a)).collect();
        jobs.extend(sets.map(|version| Job::Set(version.clone())));
        let mut unique = Vec::new();
        for job in jobs {
            if !unique.contains(&job) {
                unique.push(job);
            }
        }
        unique
    }

    fn score_models(&mut self, sets_only: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let cancel = CancellationToken::new();
        self.cancel = Some(cancel.clone());
        self.status = "Reading the benchmark's labels…".into();
        cx.notify();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            // The labels may have changed since the page opened: a new fingerprint makes every pair score again.
            let (reader, token) = (services.clone(), cancel.clone());
            let fingerprint = rt::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    let (key, scores, sets) = load_scores(&reader, &token)?;
                    Ok((key, scores, sets, model_benchmark::set_versions(&reader.paths)))
                })
                .await?
            })
            .await;
            let jobs = this.update(cx, |page, cx| match fingerprint {
                Ok((fingerprint, scores, set_scores, versions)) => {
                    page.update_sets(versions);
                    page.scores = scores;
                    page.set_scores = set_scores;
                    // A catalogue sync or re-export can change set scores without changing camera labels.
                    let jobs = if sets_only {
                        page.set_scores.clear();
                        page.sets.iter().rev().cloned().map(Job::Set).collect()
                    } else {
                        page.jobs_to_score()
                    };
                    cx.notify();
                    Some((fingerprint, jobs))
                }
                Err(_) if cancel.is_cancelled() => {
                    page.status = "Scoring cancelled.".into();
                    None
                }
                Err(error) => {
                    page.status = format!("Could not read the benchmark: {error:#}");
                    None
                }
            });
            let mut failures = Vec::new();
            let mut labels_changed = false;
            // False: the labels could not be read, and the status already says so.
            let started = matches!(jobs, Ok(Some(_)));
            if let Ok(Some((fingerprint, jobs))) = jobs {
                for (index, job) in jobs.iter().enumerate() {
                    if cancel.is_cancelled() {
                        break;
                    }
                    let label = format!(
                        "Scoring {} of {}: {}…",
                        index + 1,
                        jobs.len(),
                        match job {
                            Job::Pair(extractor, artwork) => format!(
                                "extractor {} with recognizer {}",
                                short_label(extractor),
                                short_label(artwork)
                            ),
                            Job::Set(version) => format!("set model {}", short_label(version)),
                        }
                    );
                    let _ = this.update(cx, |page, cx| {
                        page.status = label.clone();
                        page.progress = None;
                        cx.notify();
                    });
                    let (progress, mut reports) = rt::channel::<(usize, usize)>();
                    let (scorer, token, fingerprint) = (services.clone(), cancel.clone(), fingerprint.clone());
                    let job = job.clone();
                    let run = rt::spawn(async move {
                        let on_progress = move |done: usize, total: usize| {
                            let _ = progress.unbounded_send((done, total));
                        };
                        Ok(match job {
                            Job::Pair(extractor, artwork) => Scored::Pair(
                                model_benchmark::score(
                                    &scorer.python_runner,
                                    &scorer.paths,
                                    scorer.database.path(),
                                    &fingerprint,
                                    &extractor,
                                    &artwork,
                                    &on_progress,
                                    &token,
                                )
                                .await?,
                            ),
                            Job::Set(version) => Scored::Set(
                                model_benchmark::score_set(
                                    &scorer.python_runner,
                                    &scorer.paths,
                                    &fingerprint,
                                    &version,
                                    &on_progress,
                                    &token,
                                )
                                .await?,
                            ),
                        })
                    });
                    while let Some(report) = reports.next().await {
                        let _ = this.update(cx, |page, cx| {
                            page.progress = Some(report);
                            cx.notify();
                        });
                    }
                    match run.await {
                        Ok(scored) => {
                            let _ = this.update(cx, |page, cx| {
                                match scored {
                                    Scored::Pair(score) => {
                                        let pair = (score.extractor_version.clone(), score.artwork_version.clone());
                                        page.scores.insert(pair, Arc::new(score));
                                    }
                                    Scored::Set(score) => {
                                        page.set_scores.insert(score.set_version.clone(), Arc::new(score));
                                    }
                                }
                                cx.notify();
                            });
                        }
                        Err(_) if cancel.is_cancelled() => break,
                        Err(error) if error.is::<model_benchmark::LabelsChanged>() => {
                            labels_changed = true;
                            break;
                        }
                        Err(error) => {
                            services.log.error("ui", "Scoring a model failed.", Some(&error));
                            failures.push(format!("{error:#}"));
                        }
                    }
                }
            }
            let _ = this.update(cx, |page, cx| {
                if started {
                    page.status = if cancel.is_cancelled() {
                        "Scoring cancelled. Completed scores are saved.".into()
                    } else if labels_changed {
                        // The scores shown were made on the labels as they were.
                        page.scores.clear();
                        page.set_scores.clear();
                        "The benchmark's photos or labels changed while scoring: choose Score models again.".into()
                    } else if failures.is_empty() && sets_only {
                        format!("Scored {} set models on the current benchmark.", n0(page.sets.len()))
                    } else if failures.is_empty() {
                        // Pairs left only when A or B was picked again while the run went on.
                        page.scoring_status()
                    } else {
                        format!("{} models could not be scored: {}", n0(failures.len()), failures[0])
                    };
                }
                page.busy = false;
                page.progress = None;
                page.cancel = None;
                cx.notify();
            });
            // A missing runtime fails every pair the same way: say it once.
            failures.dedup();
            if failures.len() > 1 {
                let _ = this
                    .update(cx, |_, cx| events::message(cx, "Some models could not be scored", failures.join("\n\n")));
            }
        })
        .detach();
    }

    /// Makes a run's phone files (exported and checked against the app's code, not copied into the app), then reads
    /// the models again so it can be scored. Only a Toolbox started from the repository can.
    fn make_phone_files(&mut self, artwork: bool, version: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.making_phone_files = Some(version.clone());
        self.status = format!("Making the phone files of {}…", short_label(&version));
        cx.notify();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let (lines, mut reports) = rt::channel::<String>();
            let target = version.clone();
            let run = rt::spawn(async move {
                let line = move |line: &str| {
                    let _ = lines.unbounded_send(line.to_string());
                };
                services
                    .model_publish
                    .make_benchmark_phone_files(
                        if artwork { "artwork" } else { "extractor" },
                        &target,
                        &line,
                        &CancellationToken::new(),
                    )
                    .await
            });
            while let Some(line) = reports.next().await {
                let _ = this.update(cx, |page, cx| {
                    page.status = format!("Making the phone files of {}: {line}", short_label(&version));
                    cx.notify();
                });
            }
            let result = run.await;
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                page.making_phone_files = None;
                match result {
                    Ok(()) => {
                        page.reload(cx);
                        page.status = format!("{}'s phone files are made: choose Score models.", short_label(&version));
                    }
                    Err(error) => {
                        events::report_error(cx, &page.services.log, "modelBenchmarks.makePhoneFiles", &error);
                        page.status = format!("Could not make the phone files of {}: {error:#}", short_label(&version));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn cancel(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
    }

    fn pick(&mut self, kind: usize, side: usize, index: usize, cx: &mut Context<Self>) {
        self.offset = 0;
        self.jump_warning = None;
        self.requested = None;
        match kind {
            EXTRACTOR => self.extractor[side] = Some(index),
            ARTWORK => self.artwork[side] = Some(index),
            _ => self.set[side] = Some(index),
        }
        if !self.busy {
            self.status = self.scoring_status();
        }
        cx.notify();
    }

    /// What is left to score for the models and A/B picks on screen.
    fn scoring_status(&self) -> String {
        let missing = self.jobs_to_score().len();
        if self.nothing_to_score() {
            "Pull a model in Model Sync or prepare phone files below.".into()
        } else if missing == 0 {
            "All requested scores are available for the current labels.".into()
        } else {
            format!("{} models to score on the benchmark's current labels.", n0(missing))
        }
    }

    /// No extractor-recognizer pair and no set model.
    fn nothing_to_score(&self) -> bool {
        (self.extractors.is_empty() || self.artworks.is_empty()) && self.sets.is_empty()
    }

    /// A photo's thumbnail from the benchmark's library, loaded off the UI thread.
    fn thumbnail(&mut self, photo: &str, cx: &mut Context<Self>) -> Option<ImageSource> {
        let path = self.services.benchmark_annotation_store.imports_root().join(photo);
        if let Some(thumbnail) = self.thumbnails.get(&path) {
            return thumbnail.clone().map(Into::into);
        }
        if !self.loading.insert(path.clone()) {
            return None;
        }
        let store = self.services.benchmark_annotation_store.clone();
        let (target, generation) = (path.clone(), self.thumbnail_generation);
        cx.spawn(async move |this, cx| {
            let image = rt::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    images::from_jpeg(&store.load_thumbnail(&target, DEFAULT_THUMBNAIL_SIZE)?)
                })
                .await?
            })
            .await;
            let _ = this.update(cx, |page, cx| {
                // A reload ran meanwhile: this may be the photo as it was, and the reload's own load is due.
                if generation != page.thumbnail_generation {
                    images::release(image.ok(), cx);
                    return;
                }
                page.loading.remove(&path);
                page.thumbnails.insert(path, image.ok());
                cx.notify();
            });
        })
        .detach();
        None
    }

    // ---- Rendering ---------------------------------------------------------------------------------------------

    fn render_verdict(&self) -> Option<Div> {
        let (a, b) = (self.score_of(A)?, self.score_of(B)?);
        // No labelled photos (a benchmark not synced or labelled yet): "same results" would read as a real verdict.
        if b.counts.photos == 0 {
            return Some(
                ui::section(Some("No labelled benchmark photos yet"), None, vec![]).child(
                    div()
                        .text_color(theme::text_muted())
                        .child("Sync the benchmark, then draw corners and label its photos to compare models."),
                ),
            );
        }
        let comparison = model_benchmark::compare(&a.rows, &b.rows);
        let (fixed, broken) = (comparison.fixed.len(), comparison.broken.len());
        let end_to_end = if fixed + broken == 0 {
            verdict_row(
                hints::PAIRED,
                None,
                "Right card, end to end: same results on every photo",
                "A and B get exactly the same photos right.".into(),
            )
        } else {
            verdict_row(
                hints::PAIRED,
                (comparison.p_value < 0.05).then_some(fixed > broken),
                if comparison.p_value >= 0.05 {
                    "Right card, end to end: inconclusive on this sample"
                } else if fixed > broken {
                    "Right card, end to end: B is better"
                } else {
                    "Right card, end to end: B is worse, a regression"
                },
                format!(
                    "{} fixed, {} broken, {} unchanged (net {:+}). {}",
                    n0(fixed),
                    n0(broken),
                    n0(b.rows.len().saturating_sub(fixed + broken)),
                    fixed as i64 - broken as i64,
                    luck(comparison.p_value)
                ),
            )
        };
        // Each model on its own measure, photo by photo; only when A and B use different versions of it.
        let extractor = (a.extractor_version != b.extractor_version)
            .then(|| {
                model_benchmark::compare_paired(
                    &a.rows,
                    &b.rows,
                    |row| row.extractor.capped_error,
                    false,
                    NEGLIGIBLE_CORNER_ERROR,
                )
            })
            .flatten()
            .map(|change| {
                paired_row(
                    hints::CAPPED,
                    "Card extractor",
                    &change,
                    ("has closer corners", "further off"),
                    format!(
                        "Mean corner error {} → {}.",
                        corner_error(a.summary.corner_error_capped_mean),
                        corner_error(b.summary.corner_error_capped_mean)
                    ),
                )
            });
        let artwork = (a.artwork_version != b.artwork_version)
            .then(|| {
                model_benchmark::compare_paired(
                    &a.rows,
                    &b.rows,
                    |row| row.artwork.as_ref()?.margin,
                    true,
                    NEGLIGIBLE_MARGIN,
                )
            })
            .flatten()
            .map(|change| {
                paired_row(
                    hints::ART_MARGIN,
                    "Card recognizer",
                    &change,
                    ("is surer of the right card", "less sure"),
                    format!(
                        "Mean margin {} → {}.",
                        margin(a.summary.artwork_margin_mean),
                        margin(b.summary.artwork_margin_mean)
                    ),
                )
            });
        Some(
            v_flex()
                .gap(px(12.))
                .py(px(12.))
                .px(px(18.))
                .rounded(px(14.))
                .bg(theme::glass())
                .border_1()
                .border_color(theme::hairline())
                .child(end_to_end)
                .children(extractor)
                .children(artwork),
        )
    }

    fn render_tiles(&self) -> Option<Div> {
        let b = &self.score_of(B)?.summary;
        let a = self.score_of(A).map(|score| &score.summary);
        // Which model a number moves with: only the extractor, only the recognizer (embeddings), or both together.
        let tile =
            |model: &str, label: &str, hint: hints::Metric, value: String, delta: Option<(f64, bool, String)>| {
                let badge_color = match model {
                    "Extraction" => theme::lavender(),
                    "Embedding" => theme::violet(),
                    _ => theme::text_dim(),
                };
                let (text, color) = match delta {
                    Some((change, _, _)) if change.abs() < 1e-9 => ("= no change".to_string(), theme::text_muted()),
                    Some((change, higher_is_better, text)) => {
                        let better = (change > 0.) == higher_is_better;
                        (
                            format!("{} {text}", if change > 0. { "▲" } else { "▼" }),
                            if better { theme::success() } else { theme::danger() },
                        )
                    }
                    None => (String::new(), theme::text_muted()),
                };
                v_flex()
                    .flex_1()
                    .flex_basis(px(170.))
                    .min_w(px(170.))
                    .py(px(12.))
                    .px(px(14.))
                    .rounded(px(14.))
                    .bg(theme::tint())
                    .border_1()
                    .border_color(theme::color_alpha(0x7911CB40))
                    .child(
                        h_flex().mb(px(6.)).child(
                            div()
                                .px(px(7.))
                                .py(px(1.))
                                .rounded_full()
                                .border_1()
                                .border_color(badge_color.opacity(0.45))
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(badge_color)
                                .child(model.to_string()),
                        ),
                    )
                    .child(hint.beside(ui::dim(label.to_owned())).flex_1())
                    .child(ui::heading(value, 24.).line_height(relative(1.2)))
                    .child(div().text_size(px(12.)).text_color(color).child(text))
                    .into_any_element()
            };
        let points = |b: Option<f64>, a: Option<Option<f64>>, higher_is_better: bool| {
            let (b, a) = (b?, a.flatten()?);
            Some(((b - a) * 100., higher_is_better, format!("{:+.1} pts", (b - a) * 100.)))
        };
        Some(ui::stats(vec![
            tile(
                "Both",
                "Right card, end to end",
                hints::OVERALL,
                percent_of(b.end_to_end_right),
                points(b.end_to_end_right, a.map(|a| a.end_to_end_right), true),
            ),
            tile(
                "Both",
                "Wrong card (the worst outcome)",
                hints::WRONG_OVERALL,
                percent_of(b.end_to_end_wrong),
                points(b.end_to_end_wrong, a.map(|a| a.end_to_end_wrong), false),
            ),
            tile(
                "Both",
                "Rescued by the title reader",
                hints::OCR,
                n0(b.ocr_rescues),
                a.map(|a| {
                    let change = b.ocr_rescues as f64 - a.ocr_rescues as f64;
                    (change, true, format!("{change:+} photos"))
                }),
            ),
            tile(
                "Extraction",
                "Extractor found the card",
                hints::FOUND,
                percent_of(b.extractor_found),
                points(b.extractor_found, a.map(|a| a.extractor_found), true),
            ),
            tile(
                "Extraction",
                "Corner error (mean, a miss counts as 10%)",
                hints::CAPPED,
                corner_error(b.corner_error_capped_mean),
                // No delta when either side measured no corners: 0 would read as a perfect extractor.
                a.and_then(|a| {
                    let change = (b.corner_error_capped_mean? - a.corner_error_capped_mean?) * 100.;
                    Some((change, false, format!("{change:+.2} pts")))
                }),
            ),
            tile(
                "Embedding",
                "Recognizer top-1 (drawn corners)",
                hints::ART_FIRST,
                percent_of(b.artwork_top1),
                points(b.artwork_top1, a.map(|a| a.artwork_top1), true),
            ),
            tile(
                "Embedding",
                "Recognizer margin (mean, right card vs best wrong)",
                hints::ART_MARGIN,
                margin(b.artwork_margin_mean),
                a.and_then(|a| {
                    let change = b.artwork_margin_mean? - a.artwork_margin_mean?;
                    Some((change, true, format!("{change:+.3}")))
                }),
            ),
        ]))
    }

    /// One kind's versions: a chart of its own metric across every version, and the list to pick A and B from.
    fn render_versions(&self, kind: usize, cx: &mut Context<Self>) -> Div {
        let (versions, picks) = match kind {
            EXTRACTOR => (&self.extractors, self.extractor),
            ARTWORK => (&self.artworks, self.artwork),
            _ => (&self.sets, self.set),
        };
        // The metric that depends on this kind alone, from any pair that scored the version. Some(None): scored, but
        // nothing to measure (no labelled card photos yet).
        let metric = |version: &String| -> Option<Option<f64>> {
            match kind {
                EXTRACTOR => self
                    .scores
                    .values()
                    .find(|score| &score.extractor_version == version)
                    .map(|score| score.summary.corner_error_capped_mean),
                ARTWORK => self
                    .scores
                    .values()
                    .find(|score| &score.artwork_version == version)
                    .map(|score| score.summary.artwork_margin_mean),
                _ => self
                    .set_scores
                    .get(version)
                    .filter(|score| self.set_score_of(B).is_none_or(|b| score.comparison_id == b.comparison_id))
                    .map(|score| score.summary.multi_set_precision),
            }
        };
        let format = move |value: f64| match kind {
            EXTRACTOR => corner_error(Some(value)),
            ARTWORK => margin(Some(value)),
            _ => set_percent(value),
        };
        let points: Vec<(String, f64)> =
            versions.iter().filter_map(|version| Some((short_label(version), metric(version).flatten()?))).collect();
        let (title, metric_name) = match kind {
            EXTRACTOR => {
                ("Card finder", "Mean corner error, of the card's size (a miss counts as 10%): lower is better")
            }
            ARTWORK => (
                "Artwork recognizer",
                "Mean margin of the right card over the best wrong one (drawn corners): higher is surer",
            ),
            _ => ("Set model", "Precision and coverage for multi-set decisions"),
        };
        let span =
            points.iter().map(|p| p.1).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)));
        let chart: AnyElement = if points.len() >= 2 && points.len() == versions.len() && kind != SET {
            div()
                .h(px(170.))
                .child(
                    LineChart::new(points)
                        // Both charts are built on this line: without their own ids they share one hover state, and
                        // hovering one flickers between them.
                        .id(["extractor-chart", "artwork-chart", "set-chart"][kind])
                        .x(|point: &(String, f64)| point.0.clone())
                        .y(|point: &(String, f64)| point.1)
                        .stroke(theme::violet())
                        .dot()
                        .linear()
                        // Every date under its point would overlap: the first, middle and last, the rest on hover.
                        .x_tick_count(3)
                        .tooltip_value(move |_, value| format(value).into())
                        .y_tick_format(format),
                )
                .into_any_element()
        } else if kind == SET {
            h_flex()
                .gap(px(10.))
                .px(px(8.))
                .mt(px(10.))
                .child(ui::dim("A / B       Recipe and date").flex_1())
                .child(ui::dim("Answered").w(px(115.)))
                .child(hints::SET_COVERAGE.beside(ui::dim("Coverage")).w(px(116.)))
                .child(hints::SET_PRECISION.beside(ui::dim("Precision")).w(px(116.)))
                .into_any_element()
        } else {
            ui::dim("A continuous chart requires scores for every listed version.").py(px(12.)).into_any_element()
        };
        let rows = versions.iter().enumerate().rev().map(|(index, version)| {
            let chip = |side: usize, label: &'static str, cx: &mut Context<Self>| {
                let active = picks[side] == Some(index);
                div()
                    .id((["ext-pick", "art-pick", "set-pick"][kind], index * 2 + side))
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(24.))
                    .rounded_full()
                    .text_size(px(11.))
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .map(|el| {
                        if active {
                            el.bg(theme::brand_gradient()).text_color(theme::text())
                        } else {
                            el.border_1()
                                .border_color(theme::hairline())
                                .text_color(theme::text_dim())
                                .hover(|el| el.text_color(theme::text()))
                        }
                    })
                    .on_click(cx.listener(move |page, _, _, cx| page.pick(kind, side, index, cx)))
                    .child(label)
            };
            h_flex()
                .gap(px(10.))
                .py(px(6.))
                .px(px(8.))
                .rounded(px(8.))
                .when(picks.contains(&Some(index)), |el| el.bg(theme::tint()))
                .child(chip(A, "A", cx))
                .child(chip(B, "B", cx))
                .child(div().flex_1().min_w_0().truncate().text_size(px(14.)).child(if kind == SET {
                    format!(
                        "{}  ·  {}",
                        ui::recipe_label(
                            self.set_scores.get(version).and_then(|s| s.recipe.as_deref()).unwrap_or("Legacy")
                        ),
                        ui::run_time(version)
                    )
                } else {
                    ui::run_time(version)
                }))
                .when(kind == SET, |el| {
                    let s = self.set_scores.get(version).map(|s| &s.summary);
                    el.child(
                        ui::muted(s.map_or_else(
                            || "—".into(),
                            |s| format!("{} / {}", s.multi_set_accepted, s.multi_set_photos),
                        ))
                        .w(px(115.)),
                    )
                    .child(ui::muted(s.and_then(|s| s.coverage()).map_or_else(|| "—".into(), set_percent)).w(px(116.)))
                })
                .child(div().flex_none().w(px(116.)).text_size(px(14.)).text_color(theme::text()).child(
                    match metric(version) {
                        None if kind == SET && self.set_scores.contains_key(version) => "different sample".into(),
                        None => "not scored".into(),
                        Some(value) => value.map_or("-".into(), format),
                    },
                ))
        });
        // Drawn now: the rows below borrow the context too.
        let rows: Vec<_> = rows.collect();
        let can_make = self.services.model_publish.can_make_phone_files();
        let busy = self.busy;
        // Set runs are scored from their own files: none needs phone files.
        let artwork = kind == ARTWORK;
        let unscorable: Vec<AnyElement> = self
            .without_phone_files
            .get(kind)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .enumerate()
            .rev()
            .map(|(index, version)| {
                let making = self.making_phone_files.as_ref() == Some(version);
                let target = version.clone();
                h_flex()
                    .gap(px(10.))
                    .py(px(6.))
                    .px(px(8.))
                    // Where the A and B chips sit: it can't be picked until it has phone files.
                    .child(div().w(px(58.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .text_color(theme::text_muted())
                            .child(short_label(version)),
                    )
                    .child(if can_make {
                        ui::secondary_button(
                            SharedString::from(format!("make-phone-files-{}-{index}", artwork as usize)),
                            if making { "Making…" } else { "Make phone files" },
                            Some(IconName::Smartphone),
                        )
                        .disabled(busy)
                        .on_click(cx.listener(move |page, _, _, cx| page.make_phone_files(artwork, target.clone(), cx)))
                        .into_any_element()
                    } else {
                        div()
                            .flex_none()
                            .font_family(theme::MONO_FONT)
                            .text_size(px(12.))
                            .text_color(theme::text_muted())
                            .child("no phone files")
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .collect();
        let hint = (!unscorable.is_empty()).then(|| {
            ui::dim(if can_make {
                "These runs have no phone files yet, so they can't be scored. Making them takes a minute or two and \
                 doesn't publish anything."
            } else {
                "These runs have no phone files yet, so they can't be scored. Making them needs the repository: start \
                 the Toolbox from it once on this PC, and this one finds its scripts too."
            })
            .mt(px(8.))
        });
        ui::section(Some(title), None, vec![])
            .child(match kind {
                EXTRACTOR => hints::CAPPED.beside(ui::muted(metric_name)),
                ARTWORK => hints::ART_MARGIN.beside(ui::muted(metric_name)),
                _ => ui::dim("Multi-set photos  ·  90% cutoff"),
            })
            .flex_1()
            .min_w(px(320.))
            .when(kind != SET && span.0.is_finite(), |el| {
                el.child(ui::dim(format!("Measured range  ·  {} to {}", format(span.0), format(span.1))))
            })
            .child(chart)
            .child(v_flex().mt(px(10.)).gap(px(2.)).children(rows))
            .children(hint)
            .child(v_flex().gap(px(2.)).children(unscorable))
    }

    fn render_changes(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        let (a, b) = (self.score_of(A)?.clone(), self.score_of(B)?.clone());
        let comparison = model_benchmark::compare(&a.rows, &b.rows);
        if comparison.fixed.is_empty() && comparison.broken.is_empty() {
            return None;
        }
        let mut column = |fixed: bool, changes: &[(&BenchmarkRow, &BenchmarkRow)], cx: &mut Context<Self>| {
            let (title, color) =
                if fixed { ("Fixed by B", theme::success()) } else { ("Broken by B", theme::danger()) };
            let tiles: Vec<AnyElement> = changes
                .iter()
                .take(CHANGES_SHOWN)
                .map(|(after, before)| {
                    let wrong = if fixed { before } else { after };
                    let thumbnail = self.thumbnail(&after.photo, cx);
                    v_flex()
                        .w(px(120.))
                        .gap(px(4.))
                        .child(
                            div()
                                .relative()
                                .h(px(150.))
                                .rounded(px(10.))
                                .overflow_hidden()
                                .bg(theme::color_alpha(0x00000073))
                                .border_2()
                                .border_color(color)
                                .children(thumbnail.map(|image| {
                                    img(image).absolute().inset_0().size_full().object_fit(ObjectFit::Cover)
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(after.card_name.clone().unwrap_or_else(|| "No card".into())),
                        )
                        .child(div().text_size(px(11.)).text_color(theme::text_muted()).child(format!(
                            "{}: {}",
                            if fixed { "A" } else { "B" },
                            wrong.answer()
                        )))
                        .into_any_element()
                })
                .collect();
            let more = changes.len().saturating_sub(CHANGES_SHOWN);
            v_flex()
                .flex_1()
                .min_w(px(280.))
                .gap(px(10.))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(color)
                        .child(format!("{title} · {}", n0(changes.len()))),
                )
                .child(if tiles.is_empty() {
                    ui::dim("None.").into_any_element()
                } else {
                    h_flex().flex_wrap().gap(px(10.)).children(tiles).into_any_element()
                })
                .when(more > 0, |el| el.child(ui::dim(format!("+{} more", n0(more)))))
        };
        let fixed = column(true, &comparison.fixed, cx);
        let broken = column(false, &comparison.broken, cx);
        Some(
            ui::section(Some("Photos that changed"), Some("End to end, A against B."), vec![])
                .child(h_flex().items_start().flex_wrap().gap(px(24.)).child(fixed).child(broken)),
        )
    }

    fn render_sessions(&self) -> Option<Div> {
        let b = self.score_of(B)?;
        let a = self.score_of(A);
        // Session: (photos, right with A, right with B).
        let mut sessions: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
        let a_right: HashSet<&str> = a
            .map(|a| a.rows.iter().filter(|row| row.is_right()).map(|row| row.photo.as_str()).collect())
            .unwrap_or_default();
        for row in &b.rows {
            let session = if row.card_present { row.session.as_str() } else { "No card (should find nothing)" };
            let entry = sessions.entry(session).or_default();
            entry.0 += 1;
            entry.1 += a_right.contains(row.photo.as_str()) as usize;
            entry.2 += row.is_right() as usize;
        }
        let bar = |value: f64, color: Hsla| {
            div().h(px(8.)).w(relative(value.clamp(0.01, 1.) as f32)).rounded(px(4.)).bg(color)
        };
        let cell = |text: String| div().w(px(70.)).flex_none().text_size(px(13.)).child(text);
        let rows = sessions.into_iter().map(|(session, (photos, right_a, right_b))| {
            let share = |right: usize| right as f64 / photos.max(1) as f64;
            h_flex()
                .gap(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(theme::hairline())
                .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).child(if session.is_empty() {
                    "(benchmark folder)".to_string()
                } else {
                    session.to_string()
                }))
                .child(cell(n0(photos)).text_color(theme::text_muted()))
                .child(
                    v_flex()
                        .w(px(160.))
                        .flex_none()
                        .gap(px(2.))
                        .when(a.is_some(), |el| el.child(bar(share(right_a), theme::lavender())))
                        .child(bar(share(right_b), theme::violet())),
                )
                .child(
                    cell(if a.is_some() { percent(share(right_a)) } else { "-".into() }).text_color(theme::lavender()),
                )
                .child(cell(percent(share(right_b))).text_color(theme::violet()))
        });
        let header = h_flex()
            .gap(px(12.))
            .pb(px(6.))
            .text_size(px(12.))
            .text_color(theme::text_muted())
            .child(hints::SESSIONS.beside(ui::dim("Session (the photo's folder)")).flex_1())
            .child(div().w(px(70.)).child("Photos"))
            .child(div().w(px(160.)))
            .child(div().w(px(70.)).child("A"))
            .child(div().w(px(70.)).child("B"));
        Some(
            ui::section(Some("Right card, end to end, by shooting session"), None, vec![])
                .child(header)
                .children(rows.collect::<Vec<_>>()),
        )
    }

    /// Set model A against B on the photos whose printing was checked, on drawn corners: the set model alone.
    fn render_set(&self, _cx: &mut Context<Self>) -> Option<Div> {
        if self.sets.is_empty() {
            return None;
        }
        let section = ui::section(
            Some("Set and printing comparison"),
            Some("Includes variants within a set. The goals above use only multi-set choices."),
            vec![],
        );
        let Some(b) = self.set_score_of(B) else {
            return Some(
                section.child(ui::muted("No score for B yet. Rescore local set models or choose another version.")),
            );
        };
        if b.counts.photos == 0 {
            return Some(section.child(ui::muted(format!(
                "No development photos with multiple printings yet. {} pending on Set Annotation’s Benchmark list.",
                n0(b.counts.to_check)
            ))));
        }
        let a = self.set_score_of(A).filter(|a| a.set_version != b.set_version);
        if b.rows.len() != b.counts.photos
            || a.is_some_and(|a| {
                a.rows.len() != a.counts.photos
                    || a.comparison_id.is_empty()
                    || a.comparison_id != b.comparison_id
                    || a.rows.len() != b.rows.len()
            })
        {
            return Some(section.child(ui::muted(
                "The photos or candidate printings differ. Rescore all set models to refresh both versions.",
            )));
        }
        let verdict = a.map(|a| {
            let comparison = model_benchmark::compare(&a.rows, &b.rows);
            let (fixed, broken) = (comparison.fixed.len(), comparison.broken.len());
            let right = if fixed + broken == 0 {
                verdict_row(
                    hints::PAIRED,
                    None,
                    "Right printing: same results on every photo",
                    "A and B get the same photos right.".into(),
                )
            } else {
                verdict_row(
                    hints::PAIRED,
                    (comparison.p_value < 0.05).then_some(fixed > broken),
                    if comparison.p_value >= 0.05 {
                        "Right printing: inconclusive on this sample"
                    } else if fixed > broken {
                        "Right printing: B is better"
                    } else {
                        "Right printing: B is worse, a regression"
                    },
                    format!(
                        "{} fixed, {} broken, {} unchanged (net {:+}). {}",
                        n0(fixed),
                        n0(broken),
                        n0(b.rows.len().saturating_sub(fixed + broken)),
                        fixed as i64 - broken as i64,
                        luck(comparison.p_value)
                    ),
                )
            };
            let sure = model_benchmark::compare_paired(&a.rows, &b.rows, |row| row.margin, true, NEGLIGIBLE_MARGIN)
                .map(|change| {
                    paired_row(
                        hints::SET_MARGIN,
                        "Margin",
                        &change,
                        ("is surer of the right printing", "less sure"),
                        format!("Mean margin {} → {}.", margin(a.summary.margin_mean), margin(b.summary.margin_mean)),
                    )
                });
            v_flex().gap(px(12.)).child(right).children(sure)
        });
        let s = &b.summary;
        let details = format!(
            "{} development photos · {} with multiple sets · {} reserved for final evaluation · {} pending review",
            n0(b.counts.photos),
            n0(s.multi_set_photos),
            n0(b.counts.reserved),
            n0(b.counts.to_check)
        );
        let mut results = v_flex().gap(px(12.)).child(ui::muted(details));
        if let Some(a) = a {
            results = results.child(set_comparison(a, b).id("set-comparison"));
        } else if self.set[A] != self.set[B] {
            results = results.child(ui::dim("Rescore set models to include A in this comparison."));
        }
        Some(
            section.child(results.child(ui::dim(
                "Set metrics use multi-set photos. The paired test below checks exact printing across all scored photos.",
            )).children(verdict)),
        )
    }
}

impl ModelBenchmarksPage {
    fn versions(&self, kind: usize) -> (&[String], [Option<usize>; 2]) {
        match kind {
            EXTRACTOR => (&self.extractors, self.extractor),
            ARTWORK => (&self.artworks, self.artwork),
            _ => (&self.sets, self.set),
        }
    }
    fn version(&self, kind: usize, side: usize) -> Option<&String> {
        let (versions, picks) = self.versions(kind);
        versions.get(picks[side]?)
    }
    fn camera_score(&self, side: usize) -> Option<Arc<BenchmarkScore>> {
        if self.tab == PIPELINE {
            return self.score_of(side).cloned();
        }
        // Compare individual models with the same companion whenever possible.
        // Finder metrics use only the finder. Artwork metrics use hand-drawn corners.
        let version = self.version(self.tab, side)?;
        let companion_kind = if self.tab == EXTRACTOR { ARTWORK } else { EXTRACTOR };
        let companion = self.version(companion_kind, B);
        let matches = |score: &&Arc<BenchmarkScore>| {
            if self.tab == EXTRACTOR { &score.extractor_version == version } else { &score.artwork_version == version }
        };
        self.scores
            .values()
            .filter(matches)
            .max_by_key(|score| {
                let other = if self.tab == EXTRACTOR { &score.artwork_version } else { &score.extractor_version };
                (Some(other) == companion, score.scored_utc.as_deref())
            })
            .cloned()
    }
    fn load_report(&mut self, cx: &mut Context<Self>) {
        let kind = self.tab;
        let Some(version) = self.version(kind, B).cloned() else { return };
        let folder = self.services.paths.artifact_root(&version);
        self.reading_report = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let path = match kind {
                SET => events::pick_file("Open Expo replay summary.json", &["json"]).await,
                EXTRACTOR => Some(folder.join("evaluation.json")),
                _ => Some(folder.join("retrieval-report.json")),
            };
            let key = (kind, version.clone());
            let result = if let Some(path) = path {
                Some(
                    rt::spawn(
                        async move { tokio::task::spawn_blocking(move || goals::load(kind, path, &version)).await? },
                    )
                    .await,
                )
            } else {
                None
            };
            let _ = this.update(cx, |page, cx| {
                page.reading_report = false;
                if let Some(result) = result {
                    if page.tab == kind {
                        page.history = false;
                        page.examples = false;
                    }
                    page.reports.insert(key, result.map_err(|err| format!("{err:#}")));
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn inspect_rows(&mut self, cx: &mut Context<Self>) -> Div {
        let mut examples = Vec::new();
        let mut filter = if self.tab == EXTRACTOR { 0 } else { self.example_filter };
        let mut breakdown = None;
        let mut complete = false;
        if self.tab == SET {
            if let Some(score) = self.set_score_of(B) {
                // A declined first guess can still be wrong. Set and exact printing
                // are separate questions, so the review groups deliberately overlap.
                let mut wrong_sets = 0;
                let mut wrong_auto = 0;
                let mut declines = 0;
                let mut wrong_printings = 0;
                complete = score.rows.len() == score.counts.photos
                    && score.rows.iter().filter(|row| row.task.as_deref() == Some("multi_set")).count()
                        == score.summary.multi_set_photos
                    && score.rows.iter().all(|row| {
                        row.task.is_some() && (row.task.as_deref() != Some("multi_set") || row.set_correct.is_some())
                    });
                if !complete && filter != 4 {
                    filter = 0;
                }
                for row in &score.rows {
                    let multi = row.task.as_deref() == Some("multi_set");
                    let declined = multi && row.confidence.is_none_or(|c| c < 0.9);
                    let wrong_set = multi && row.set_correct == Some(false);
                    wrong_sets += usize::from(wrong_set);
                    wrong_auto += usize::from(wrong_set && !declined);
                    declines += usize::from(declined);
                    wrong_printings += usize::from(!row.correct);
                    let include = match filter {
                        1 => wrong_set,
                        2 => wrong_set && !declined,
                        3 => declined,
                        4 => !row.correct,
                        _ => wrong_set || !row.correct || declined,
                    };
                    if include {
                        let outcome = match (multi, row.set_correct, declined) {
                            (true, Some(false), true) => "Declined · wrong first set",
                            (true, Some(false), false) => "Automatic answer · wrong set",
                            (true, Some(true), true) if row.correct => "Declined · correct first printing",
                            (true, Some(true), true) => "Declined · right set, wrong printing",
                            (true, Some(true), false) => "Automatic answer · right set, wrong printing",
                            (true, None, true) => "Declined · set result unavailable",
                            _ => "Wrong printing",
                        };
                        examples.push((
                            row.photo.clone(),
                            row.card_name.clone(),
                            declined,
                            format!(
                                "{outcome}  ·  Expected {} · {} · {} choices · {} px",
                                row.printing.as_deref().unwrap_or("Unknown"),
                                row.answer(),
                                row.candidates.map_or_else(|| "—".into(), n0),
                                row.card_width_px.map_or_else(|| "—".into(), |w| format!("{w:.0}"))
                            ),
                        ));
                    }
                }
                breakdown = Some(if complete {
                    format!(
                        "{} wrong first sets · {} wrong automatic sets · {} declined · {} wrong printings overall",
                        n0(wrong_sets),
                        n0(wrong_auto),
                        n0(declines),
                        n0(wrong_printings)
                    )
                } else {
                    format!(
                        "Incomplete set details. Rescore to separate guesses and automatic answers. {} wrong printings recorded.",
                        n0(wrong_printings)
                    )
                });
            }
        } else if let Some(score) = self.camera_score(B) {
            if self.tab == ARTWORK {
                let cards = score.rows.iter().filter(|r| r.card_present);
                let art = cards.clone().filter_map(|r| r.artwork.as_ref());
                complete = cards.count() == art.clone().count() && art.clone().all(|a| a.accepted.is_some());
                let wrong = art.clone().filter(|a| !a.correct).count();
                breakdown = Some(if complete {
                    let errors = art.clone().filter(|a| a.accepted == Some(true) && !a.correct).count();
                    let declines = art.filter(|a| a.accepted == Some(false)).count();
                    format!(
                        "{} wrong first choices · {} wrong automatic answers · {} declined",
                        n0(wrong),
                        n0(errors),
                        n0(declines)
                    )
                } else {
                    if filter > 1 {
                        filter = 0;
                    }
                    format!("{} wrong first choices recorded. Rescore for full automatic answer details.", n0(wrong))
                });
            }
            for row in &score.rows {
                let reason = match self.tab {
                    EXTRACTOR if row.card_present != row.extractor.found => {
                        if row.card_present {
                            "Card missed".into()
                        } else {
                            "False find".into()
                        }
                    }
                    ARTWORK if row.card_present => {
                        let Some(a) = row.artwork.as_ref() else { continue };
                        let declined = a.accepted == Some(false);
                        let include = match filter {
                            1 => !a.correct,
                            2 => !a.correct && a.accepted == Some(true),
                            3 => declined,
                            _ => !a.correct || declined,
                        };
                        if !include {
                            continue;
                        }
                        let outcome = match (a.accepted, a.correct) {
                            (Some(false), true) => "Declined · correct first choice",
                            (Some(false), false) => "Declined · wrong first choice",
                            (Some(true), _) => "Wrong automatic answer",
                            (None, _) => "Wrong first choice",
                        };
                        format!("{} · {outcome} · Margin {}", a.name.as_deref().unwrap_or("Unknown"), margin(a.margin))
                    }
                    PIPELINE if !row.is_right() => format!(
                        "{} · {}",
                        row.answer(),
                        row.end_to_end.method.as_deref().unwrap_or("No recognition method")
                    ),
                    _ => continue,
                };
                let declined = match self.tab {
                    ARTWORK => row.artwork.as_ref().is_some_and(|a| a.accepted == Some(false)),
                    PIPELINE => row.end_to_end.outcome == "none",
                    _ => false,
                };
                examples.push((row.photo.clone(), row.card_name.clone(), declined, reason));
            }
        }
        let breakdown = breakdown.unwrap_or_else(|| {
            let declined = examples.iter().filter(|(_, _, d, _)| *d).count();
            let summary =
                format!("{} mistakes  ·  {} declined or unanswered", n0(examples.len() - declined), n0(declined));
            examples.retain(|(_, _, d, _)| match filter {
                1 => !*d,
                2 => *d,
                _ => true,
            });
            summary
        });
        let n = examples.len();
        let offset = self.offset.min(n.saturating_sub(1) / CHANGES_SHOWN * CHANGES_SHOWN);
        let actions = vec![
            ui::secondary_button("earlier-misses", "Previous", None)
                .disabled(offset == 0)
                .on_click(cx.listener(move |p, _, _, cx| {
                    p.offset = offset.saturating_sub(CHANGES_SHOWN);
                    cx.notify();
                }))
                .into_any_element(),
            ui::secondary_button("later-misses", "Next", None)
                .disabled(offset + CHANGES_SHOWN >= n)
                .on_click(cx.listener(move |p, _, _, cx| {
                    p.offset = offset + CHANGES_SHOWN;
                    cx.notify();
                }))
                .into_any_element(),
        ];
        let mut panel = ui::section(
            Some("B  ·  Inspect results"),
            Some(&format!(
                "{}  ·  {} shown",
                breakdown,
                if n == 0 {
                    "None".into()
                } else {
                    format!("{}–{} of {}", offset + 1, (offset + CHANGES_SHOWN).min(n), n)
                }
            )),
            actions,
        );
        if self.tab != EXTRACTOR {
            let groups: &[_] = if self.tab == SET {
                &["All", "Wrong first sets", "Wrong automatic sets", "Declined sets", "Wrong printings"]
            } else if self.tab == ARTWORK {
                if complete {
                    &["All", "Wrong first choices", "Wrong automatic answers", "Declined"]
                } else {
                    &["All", "Wrong first choices"]
                }
            } else {
                &["All", "Mistakes", "Declined or unanswered"]
            };
            panel = panel.child(ui::segmented(
                groups
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(i, _)| self.tab != SET || complete || matches!(i, 0 | 4))
                    .map(|(i, name)| {
                        (
                            name,
                            i == filter,
                            cx.listener(move |p, _, _, cx| {
                                p.example_filter = i;
                                p.offset = 0;
                                cx.notify();
                            }),
                        )
                    })
                    .collect(),
            ));
        }
        if n == 0 {
            return panel.child(ui::muted("No examples in this group.").mt(px(12.)));
        }
        for (photo, name, declined, reason) in examples.into_iter().skip(offset).take(CHANGES_SHOWN) {
            let thumbnail = self.thumbnail(&photo, cx);
            panel = panel.child(
                h_flex()
                    .py(px(10.))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .gap(px(16.))
                    .child(div().w(px(86.)).h(px(108.)).overflow_hidden().rounded(px(6.)).bg(theme::glass()).children(
                        thumbnail.map(|image| img(image).w(px(86.)).h(px(108.)).object_fit(ObjectFit::Contain)),
                    ))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(ui::heading(name.unwrap_or_else(|| "Empty frame".into()), 14.))
                            .child(ui::muted(reason).text_color(if declined {
                                theme::warning()
                            } else {
                                theme::danger()
                            }))
                            .child(ui::dim(photo).truncate()),
                    ),
            );
        }
        panel
    }
}

impl Render for ModelBenchmarksPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let set = self.tab == SET;
        let pipeline = self.tab == PIPELINE;
        let busy = self.busy;
        let loading = busy && self.cancel.is_none() && self.making_phone_files.is_none();
        let jobs = self.jobs_to_score();
        let pairs = jobs.iter().filter(|job| matches!(job, Job::Pair(..))).count();
        let label = if loading {
            "Reading scores…".into()
        } else if set {
            if self.sets.is_empty() {
                "No set models".into()
            } else {
                format!("Rescore all {} set models", self.sets.len())
            }
        } else if self.nothing_to_score() {
            "No models".into()
        } else if jobs.is_empty() {
            "All scored".into()
        } else {
            format!("Score missing · {pairs} pairs + {} set runs", jobs.len() - pairs)
        };
        let active_report = if pipeline || self.history {
            None
        } else {
            self.version(self.tab, B).and_then(|id| self.reports.get(&(self.tab, id.clone())))
        };
        let actions = vec![
            ui::icon_button("benchmark-reload", IconName::RefreshCw, "Refresh saved scores")
                .disabled(busy)
                .on_click(cx.listener(|p, _, _, cx| p.reload(cx)))
                .into_any_element(),
            ui::run_button(
                "benchmark-score",
                self.cancel.is_some(),
                IconName::Play,
                label,
                busy || active_report.is_some() || if set { self.sets.is_empty() } else { jobs.is_empty() },
                false,
                cx.listener(move |p, _, _, cx| p.score_models(set, cx)),
                cx.listener(|p, _, _, _| p.cancel()),
            ),
        ];
        let tabs = ui::segmented(
            [
                ("Scan pipeline", PIPELINE),
                ("Card finder", EXTRACTOR),
                ("Card recognizer", ARTWORK),
                ("Set identifier", SET),
            ]
            .into_iter()
            .map(|(label, kind)| {
                (
                    label,
                    self.tab == kind,
                    cx.listener(move |p, _, _, cx| {
                        p.tab = kind;
                        p.history = false;
                        p.examples = false;
                        p.example_filter = 0;
                        p.offset = 0;
                        cx.notify();
                    }),
                )
            })
            .collect(),
        );
        let compact = window.viewport_size().height < px(850.);
        let header = ui::page(("benchmarks", self.tab), false).when(compact, |el| el.gap(px(7.)).pt(px(10.))).child(
            if compact {
                h_flex()
                    .flex_none()
                    .flex_wrap()
                    .gap(px(8.))
                    .justify_between()
                    .child(ui::heading(DISPLAY_NAME, 22.))
                    .child(tabs)
                    .child(h_flex().gap(px(6.)).children(actions))
            } else {
                v_flex().gap(px(14.)).child(ui::page_header(DISPLAY_NAME, "", None, actions)).child(tabs)
            },
        );
        if busy && self.cancel.is_none() && self.making_phone_files.is_none() && self.nothing_to_score() {
            return header.child(ui::muted("Reading local models and saved scores…"));
        }
        let kinds = if pipeline { vec![EXTRACTOR, ARTWORK] } else { vec![self.tab] };
        let label = |side| {
            kinds
                .iter()
                .map(|&k| {
                    self.version(k, side).map_or_else(
                        || "Unavailable".into(),
                        |v| {
                            let name = self.set_scores.get(v).and_then(|s| s.recipe.as_deref()).unwrap_or(match k {
                                EXTRACTOR => "Finder",
                                ARTWORK => "Recognizer",
                                _ => "Set",
                            });
                            format!("{}  ·  {}", ui::recipe_label(name), ui::run_time(v))
                        },
                    )
                })
                .collect::<Vec<_>>()
                .join("   +   ")
        };
        let mut buttons = vec![
            ui::secondary_button(
                "pick-runs",
                if self.history { "Hide versions" } else { "Compare versions" },
                Some(IconName::ChartLine),
            )
            .on_click(cx.listener(|p, _, _, cx| {
                p.history = !p.history;
                p.examples = false;
                cx.notify();
            }))
            .into_any_element(),
        ];
        if !pipeline && !self.history {
            if let Some(version) = self.version(self.tab, B)
                && self.reports.contains_key(&(self.tab, version.clone()))
            {
                let key = (self.tab, version.clone());
                buttons.push(
                    ui::secondary_button("close-report", "Close report", None)
                        .on_click(cx.listener(move |p, _, _, cx| {
                            p.reports.remove(&key);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            } else {
                buttons.push(
                    ui::secondary_button(
                        "load-report",
                        if self.reading_report {
                            "Loading…"
                        } else if set {
                            "Open Expo replay"
                        } else {
                            "Training evaluation"
                        },
                        Some(IconName::FolderOpen),
                    )
                    .disabled(self.reading_report || self.version(self.tab, B).is_none())
                    .on_click(cx.listener(|p, _, _, cx| p.load_report(cx)))
                    .into_any_element(),
                );
            }
        }
        let has_score = if set { self.set_score_of(B).is_some() } else { self.camera_score(B).is_some() };
        if active_report.is_none() && has_score {
            buttons.push(
                ui::secondary_button(
                    "inspect-misses",
                    if self.examples { "Back to scores" } else { "Inspect results" },
                    Some(IconName::Search),
                )
                .on_click(cx.listener(|p, _, _, cx| {
                    // A comparison can be opened from a saved report. Inspect always
                    // drills into the selected local score, just like Close report.
                    if p.history
                        && p.tab != PIPELINE
                        && let Some(version) = p.version(p.tab, B).cloned()
                    {
                        p.reports.remove(&(p.tab, version));
                    }
                    p.examples = !p.examples;
                    p.history = false;
                    p.offset = 0;
                    p.example_filter = 0;
                    cx.notify();
                }))
                .into_any_element(),
            );
        }
        let raw = |side| kinds.iter().filter_map(|&k| self.version(k, side).cloned()).collect::<Vec<_>>().join(" + ");
        let same = kinds.iter().all(|&k| self.version(k, A) == self.version(k, B));
        let b = label(B);
        let a = label(A);
        let status = if busy && self.cancel.is_none() && self.making_phone_files.is_none() {
            "Refreshing · showing previous results".into()
        } else {
            self.status.clone()
        };
        let status = if active_report.is_some() && !busy {
            "Saved report for B · Close report to return to local scores.".into()
        } else {
            status
        };
        let title = match active_report {
            Some(Ok(goals::Report::Replay { locked: true, .. })) => "B  ·  Locked Expo replay",
            Some(Ok(goals::Report::Replay { .. })) => "B  ·  Development Expo replay",
            Some(Ok(_)) => "B  ·  Training evaluation",
            Some(Err(_)) => "Report unavailable",
            None if self.history => "Compare versions",
            None if set => "Selected versions  ·  Toolbox development",
            None => "Selected versions  ·  Camera benchmark",
        };
        let mut header = header.child(
            ui::section(Some(title), Some(&status), buttons)
                .when(compact, |el| el.py(px(6.)).px(px(12.)))
                .when(active_report.is_none() && !same, |el| {
                    el.child(ui::version_line("copy-a", format!("A   ·   {a}"), raw(A), true))
                })
                .child(ui::version_line("copy-b", format!("B   ·   {b}"), raw(B), false))
                .when(active_report.is_none() && same, |el| {
                    el.child(ui::dim("Single version · Choose a different A to compare"))
                })
                .children(self.jump_warning.clone().map(|message| ui::muted(message).text_color(theme::warning())))
                .children(self.progress.map(|(done, total)| {
                    Progress::new("benchmark-progress").value((done * 100 / total.max(1)) as f32)
                })),
        );

        let body_id = if self.examples {
            "benchmark-examples"
        } else if self.history {
            "benchmark-versions"
        } else if active_report.is_some() {
            "benchmark-report"
        } else {
            "benchmark-results"
        };
        let mut page = v_flex().id((body_id, self.tab)).gap(px(14.)).min_h_0().flex_1().overflow_y_scroll();
        if self.history || kinds.iter().any(|&k| self.versions(k).0.is_empty()) {
            page = page.child(h_flex().flex_wrap().items_start().gap(px(12.)).children(
                kinds.iter().map(|&k| self.render_versions(k, cx).id(("version-history", k))).collect::<Vec<_>>(),
            ));
        }
        if self.history {
            return header.child(page);
        }
        if self.examples && has_score && active_report.is_none() {
            return header.child(page.child(self.inspect_rows(cx)));
        }
        if let Some(report) = active_report {
            return header.child(page.child(match report {
                Ok(report) => goals::render(report),
                Err(err) => ui::muted(format!("Report unavailable · {err}")).text_color(theme::warning()),
            }));
        }
        if set {
            if self.sets.is_empty() {
                return header.child(page.child(ui::muted("No set export on this PC. Pull a run from Model Sync.")));
            }
            if let Some(s) = self.set_score_of(B) {
                let reference = self.set_score_of(A).filter(|a| {
                    !same
                        && !a.comparison_id.is_empty()
                        && goals::set_rates(a).is_some()
                        && a.comparison_id == s.comparison_id
                        && a.rows.len() == s.rows.len()
                        && a.rows.len() == a.counts.photos
                });
                header = header.child(goals::columns(reference.is_some()).px(px(17.)));
                page = page.child(goals::sets(s, reference.map(Arc::as_ref)))
            }
            page = page.children(self.render_set(cx));
        } else if let Some(b) = self.camera_score(B) {
            let a = self.camera_score(A).filter(|_| !same);
            let reference = a.as_deref().filter(|s| same_camera_sample(s, &b));
            header = header.child(goals::columns(reference.is_some()).px(px(17.)));
            page = page.child(goals::camera(&b, reference, self.tab));
            if !same {
                if a.is_some() && reference.is_none() {
                    page = page.child(
                        ui::muted("The photo samples differ. Refresh the scores before comparing.")
                            .text_color(theme::warning()),
                    );
                } else if pipeline && self.score_of(A).is_some() {
                    page = page
                        .children(self.render_verdict())
                        .children(self.render_tiles().map(|tiles| tiles.id("comparison-tiles")))
                        .children(self.render_changes(cx))
                        .children(self.render_sessions());
                } else if a.is_none() {
                    page = page.child(ui::muted("A has no matching score. Score the missing runs to compare."));
                }
            }
        } else {
            let reason = if self.extractors.is_empty() || self.artworks.is_empty() {
                "Camera scoring requires a finder and recognizer export. Prepare the missing phone files in Compare versions."
            } else {
                "No camera score for this selection yet. Score missing runs to include this version."
            };
            return header.child(page.child(ui::muted(reason)));
        }

        header.child(page)
    }
}

fn same_camera_sample(a: &BenchmarkScore, b: &BenchmarkScore) -> bool {
    if a.rows.iter().filter(|r| r.card_present).count() != a.counts.cards
        || a.rows.len() != b.rows.len()
        || a.rows.len() != a.counts.photos
        || b.rows.len() != b.counts.photos
    {
        return false;
    }
    fn labels(row: &BenchmarkRow) -> (bool, Option<&str>) {
        (row.card_present, row.card_name.as_deref())
    }
    let reference: HashMap<_, _> = a.rows.iter().map(|row| (&row.photo, labels(row))).collect();
    reference.len() == a.rows.len() && b.rows.iter().all(|row| reference.get(&row.photo) == Some(&labels(row)))
}
fn set_percent(value: f64) -> String {
    format!("{:.2}%", value * 100.)
}

/// A and B have already passed the photo and candidate-list compatibility check.
fn set_comparison(a: &SetBenchmarkScore, b: &SetBenchmarkScore) -> Div {
    let line = |label: hints::Metric, left: String, right: String, change: Div| {
        h_flex()
            .gap(px(10.))
            .py(px(7.))
            .border_b_1()
            .border_color(theme::hairline())
            .child(label.heading().flex_1())
            .child(ui::muted(left).w(px(105.)))
            .child(ui::heading(right, 16.).w(px(108.)))
            .child(change.w(px(106.)))
            .child(div().w(px(231.)))
    };
    let scale = |score: &SetBenchmarkScore| score.confidence_scale.map_or_else(|| "—".into(), |v| format!("{v:.1}"));
    let (l, r) = (&a.summary, &b.summary);
    v_flex()
        .child(line(
            hints::ANSWERED,
            n0(l.multi_set_accepted),
            n0(r.multi_set_accepted),
            goals::change_cell(Some(r.multi_set_accepted as f64 - l.multi_set_accepted as f64), 1., true),
        ))
        .child(line(
            hints::EXACT,
            percent_of(l.top1),
            percent_of(r.top1),
            goals::change_cell(l.top1.zip(r.top1).map(|(a, b)| (b - a) * 100.), 1., false),
        ))
        .child(line(hints::SCALE, scale(a), scale(b), ui::dim("90% cutoff")))
}

/// The picks kept by version name across a reload; new ones default to B = the latest, A = the one before.
fn keep_picks(old: &[String], picks: [Option<usize>; 2], new: &[String]) -> [Option<usize>; 2] {
    let find =
        |index: Option<usize>| index.and_then(|index| old.get(index)).and_then(|v| new.iter().position(|n| n == v));
    let latest = new.len().checked_sub(1);
    let previous = new.len().checked_sub(2).or(latest);
    [find(picks[A]).or(previous), find(picks[B]).or(latest)]
}

/// "artwork-run-20261107T060719704Z" → "2026-11-07 06:07:19"; other names as they are.
fn short_label(version: &str) -> String {
    let stamp = version.rsplit('-').next().unwrap_or(version);
    let digits: String = stamp.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 14 {
        return version.to_string();
    }
    // To the second: two runs exported in the same minute must not share a chart point.
    let (date, time) = (&digits[0..8], &digits[8..14]);
    format!("{}-{}-{} {}:{}:{}", &date[0..4], &date[4..6], &date[6..8], &time[0..2], &time[2..4], &time[4..6])
}

/// One line of the verdict. `better`: None for inconclusive on this sample.
fn verdict_row(hint: hints::Metric, better: Option<bool>, title: &str, detail: String) -> Div {
    let (tone, icon) = match better {
        None => (theme::text_muted(), IconName::Equal),
        Some(true) => (theme::success(), IconName::TrendingUp),
        Some(false) => (theme::danger(), IconName::TrendingDown),
    };
    h_flex().gap(px(14.)).child(ui::icon(icon).size(px(22.)).text_color(tone)).child(
        v_flex()
            .min_w_0()
            .flex_1()
            .whitespace_normal()
            .gap(px(2.))
            .child(hint.beside(div().font_weight(FontWeight::BOLD).text_color(tone).child(title.to_string())))
            .child(ui::muted(detail)),
    )
}

/// A model compared photo by photo on its own measure: `words` = (better, worse).
fn paired_row(
    hint: hints::Metric,
    model: &str,
    change: &model_benchmark::PairedChange,
    words: (&str, &str),
    means: String,
) -> Div {
    let real = change.p_value < 0.05;
    let better = change.better > change.worse;
    let title = if change.better + change.worse == 0 {
        format!("{model}: same on every photo")
    } else if !real {
        format!("{model}: inconclusive on this sample")
    } else if better {
        format!("{model}: B is better")
    } else {
        format!("{model}: B is worse, a regression")
    };
    verdict_row(
        hint,
        real.then_some(better),
        &title,
        format!(
            "B {} on {} photos, {} on {}, about the same on the rest. {means} {}",
            words.0,
            n0(change.better),
            words.1,
            n0(change.worse),
            luck(change.p_value)
        ),
    )
}

fn luck(p_value: f64) -> &'static str {
    if p_value >= 0.05 {
        "A split this small could be luck on this many photos."
    } else {
        "Statistically significant on this sample."
    }
}

/// A corner error, of the card's diagonal.
fn corner_error(value: Option<f64>) -> String {
    value.map_or("-".into(), |value| format!("{:.2}%", value * 100.))
}

/// A recognizer margin, in score units.
fn margin(value: Option<f64>) -> String {
    value.map_or("-".into(), |value| format!("{value:+.3}"))
}

fn percent(value: f64) -> String {
    format!("{:.2}%", value * 100.)
}

/// "-" when there was nothing to measure (no card photos, say).
fn percent_of(value: Option<f64>) -> String {
    value.map_or("-".into(), percent)
}
