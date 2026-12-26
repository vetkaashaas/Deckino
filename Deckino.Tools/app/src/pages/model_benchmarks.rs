//! Local benchmark history. Selection only changes what is displayed, never the scoring schedule.
use deckino_core::n0;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use deckino_core::camera_annotation_store::DEFAULT_THUMBNAIL_SIZE;
use deckino_core::model_benchmark::{self, BenchmarkRow, BenchmarkScore, ScoredRow, SetBenchmarkScore};
use deckino_core::services::Services;
use futures::StreamExt;

use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

mod dashboard;
mod goals;
mod graph;
pub(super) use graph::{TrendOptions, TrendPoint, trend_chart};
mod guide;
mod history;
mod review;
use history::{Run, RunKey};
mod hints;
const DISPLAY_NAME: &str = "Benchmarks";
const PIPELINE: usize = 3;
/// Number of photos per page in the inspector and change review.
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

pub(super) fn model_date(version: &str) -> String {
    history::date(version, false)
}

/// A read-only view of the same saved benchmarks used by the charts.
#[derive(Default)]
pub(super) struct SyncScores {
    camera: Scores,
    sets: SetScores,
    finder: Option<String>,
    recognizer: Option<String>,
}
impl SyncScores {
    pub fn load(services: &Services, cancel: &CancellationToken) -> anyhow::Result<Self> {
        let (_, camera, sets) = load_scores(services, cancel)?;
        Ok(Self {
            camera,
            sets,
            finder: model_benchmark::model_versions(&services.paths, "extractor").pop(),
            recognizer: model_benchmark::model_versions(&services.paths, "artwork").pop(),
        })
    }

    pub fn summary(&self, id: &str, previous: Option<&str>) -> (Option<f64>, Option<f64>) {
        if let Some(score) = self.sets.get(id) {
            let first = |s: &SetBenchmarkScore| goals::sets(s)?.first()?.value;
            let value = first(score);
            let prior = previous
                .and_then(|p| self.sets.get(p))
                .filter(|p| {
                    !score.comparison_id.is_empty()
                        && score.comparison_id == p.comparison_id
                        && score.rows.len() == p.rows.len()
                })
                .and_then(|p| first(p));
            return (value, value.zip(prior).map(|(v, p)| v - p));
        }
        let finder = id.starts_with("extractor-run-");
        let latest = if finder { self.recognizer.as_ref() } else { self.finder.as_ref() };
        let get = |v: &str| history::component_score(&self.camera, v, finder, latest);
        let Some(score) = get(id) else { return (None, None) };
        let first = |s: &BenchmarkScore| goals::camera(s, if finder { EXTRACTOR } else { ARTWORK })?.first()?.value;
        let value = first(&score);
        let prior = previous.and_then(get).filter(|p| same_camera_sample(&score, p)).and_then(|p| first(&p));
        (value, value.zip(prior).map(|(v, p)| v - p))
    }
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
                    page.guide = false;
                    page.open_tab(request.0 as usize);
                    page.selected = request.1.map(RunKey::Single);
                }
                page.reload(cx)
            })
        })),
        left: None,
    }
}

const EXTRACTOR: usize = events::BenchmarkModel::Finder as usize;
const ARTWORK: usize = events::BenchmarkModel::Recognizer as usize;
const SET: usize = events::BenchmarkModel::Set as usize;

struct ModelBenchmarksPage {
    tab: usize,
    runs: Vec<Run>,
    selected: Option<RunKey>,
    pipeline_group: usize,
    metric: usize,
    breakdown: bool,
    guide: bool,
    needed: bool,
    changes: bool,
    sort: Option<usize>,
    ascending: bool,
    scroll: ScrollHandle,
    examples: bool,
    example_filter: usize,
    offset: usize,
    reading_report: bool,
    reports: HashMap<(usize, String), Result<goals::Report, String>>,
    jump_warning: Option<String>,
    services: Arc<Services>,
    extractors: Vec<String>,
    artworks: Vec<String>,
    sets: Vec<String>,
    /// Runs on this PC without phone files yet, so they can't be scored: [extractor, artwork].
    without_phone_files: [Vec<String>; 2],
    /// The run whose phone files are being made.
    making_phone_files: Option<String>,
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
            runs: Vec::new(),
            selected: None,
            pipeline_group: 0,
            metric: 0,
            breakdown: false,
            guide: false,
            needed: false,
            changes: false,
            sort: None,
            ascending: false,
            scroll: ScrollHandle::new(),
            examples: false,
            example_filter: 0,
            offset: 0,
            reading_report: false,
            reports: HashMap::new(),
            jump_warning: None,
            extractors: Vec::new(),
            artworks: Vec::new(),
            sets: Vec::new(),
            without_phone_files: [Vec::new(), Vec::new()],
            making_phone_files: None,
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
                page.sets = sets;
                page.extractors = extractors;
                page.artworks = artworks;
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
                page.rebuild();
                page.reveal_selection();
                cx.notify();
            });
        })
        .detach();
    }

    fn jobs_to_score(&self) -> Vec<Job> {
        let mut jobs = Vec::new();
        for (finder, art) in self.pipeline_pairs() {
            if !self.scores.contains_key(&(finder.clone(), art.clone())) {
                jobs.push(Job::Pair(finder, art));
            }
        }
        jobs.extend(self.sets.iter().rev().filter(|id| !self.set_scores.contains_key(*id)).cloned().map(Job::Set));
        jobs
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
                    page.sets = versions;
                    page.scores = scores;
                    page.set_scores = set_scores;
                    // A catalogue sync or re-export can change set scores without changing camera labels.
                    let jobs = if sets_only {
                        page.set_scores.clear();
                        page.sets.iter().rev().cloned().map(Job::Set).collect()
                    } else {
                        page.jobs_to_score()
                    };
                    page.rebuild();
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
                                page.rebuild();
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
                        "The benchmark's photos or labels changed while scoring: score the models again.".into()
                    } else if failures.is_empty() && sets_only {
                        format!("Scored {} set models on the current benchmark.", n0(page.sets.len()))
                    } else if failures.is_empty() {
                        page.scoring_status()
                    } else {
                        format!("{} models could not be scored: {}", n0(failures.len()), failures[0])
                    };
                }
                page.rebuild();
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
                        page.status =
                            format!("{}'s phone files are made: choose Score missing.", short_label(&version));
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

    fn load_report(&mut self, cx: &mut Context<Self>) {
        let kind = self.tab;
        let Some(version) = self.active().map(|r| r.key.id().to_owned()) else { return };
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
                if let Some(result) = result
                    && page.tab == kind
                    && page.active().is_some_and(|r| r.key.id() == key.1)
                {
                    page.guide = false;
                    page.examples = false;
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
            if let Some(score) = self.active().and_then(|r| r.set.clone()) {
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
        } else if let Some(score) = self.active().and_then(|r| r.camera.clone()) {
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
            Some("Inspect results"),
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
        let version = self.active().map(|r| r.key.id().to_owned());
        let active_report =
            if pipeline { None } else { version.as_ref().and_then(|id| self.reports.get(&(self.tab, id.clone()))) };
        let guide = ui::secondary_button(
            "benchmark-guide",
            if self.guide { "Back to results" } else { "Metric guide" },
            Some(IconName::BookOpen),
        )
        .on_click(cx.listener(|p, _, _, cx| {
            p.guide = !p.guide;
            cx.notify()
        }))
        .into_any_element();
        let scoring = h_flex().gap(px(6.)).flex_none().child(
            ui::icon_button("benchmark-reload", IconName::RefreshCw, "Refresh saved scores")
                .when(loading, |button| button.icon(ui::refresh_spinner()))
                .disabled(busy)
                .on_click(cx.listener(|p, _, _, cx| p.reload(cx))),
        );
        let disabled = busy || active_report.is_some() || if set { self.sets.is_empty() } else { jobs.is_empty() };
        let scoring = if self.cancel.is_some() || window.viewport_size().width >= px(1230.) {
            scoring.child(ui::run_button(
                "benchmark-score",
                self.cancel.is_some(),
                IconName::Play,
                label,
                disabled,
                false,
                cx.listener(move |p, _, _, cx| p.score_models(set, cx)),
                cx.listener(|p, _, _, _| p.cancel()),
            ))
        } else {
            let button = ui::icon_button("benchmark-score", IconName::Play, label);
            scoring.child(button.disabled(disabled).on_click(cx.listener(move |p, _, _, cx| p.score_models(set, cx))))
        };
        self.dashboard(window, cx, guide, scoring, loading)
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
    let mut reference: HashMap<_, _> = a.rows.iter().map(|row| (&row.photo, labels(row))).collect();
    reference.len() == a.rows.len() && b.rows.iter().all(|row| reference.remove(&row.photo) == Some(labels(row)))
}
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

/// A recognizer margin, in score units.
fn margin(value: Option<f64>) -> String {
    value.map_or("-".into(), |value| format!("{value:+.3}"))
}
