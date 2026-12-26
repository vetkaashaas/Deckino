//! Keep chronological order independent of display order. Each row owns its summary,
//! while its underlying photos stay shared with the score cache.
use super::*;
use goals::Goal;

#[derive(Clone, PartialEq)]
pub(super) enum RunKey {
    Single(String),
    Pipeline(String, String),
}
impl RunKey {
    pub fn id(&self) -> &str {
        match self {
            Self::Single(id) | Self::Pipeline(id, _) => id,
        }
    }
    pub fn full(&self) -> String {
        match self {
            Self::Single(id) => id.clone(),
            Self::Pipeline(f, a) => format!("{f} + {a}"),
        }
    }
}
pub(super) fn date(id: &str, short: bool) -> String {
    id.rsplit_once("-run-")
        .and_then(|(_, s)| s.get(..15))
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y%m%dT%H%M%S").ok())
        .map(|t| t.format(if short { "%-d %b" } else { "%-d %b · %H:%M" }).to_string())
        .unwrap_or_else(|| id.into())
}
pub(super) struct Run {
    pub key: RunKey,
    pub camera: Option<Arc<BenchmarkScore>>,
    pub set: Option<Arc<SetBenchmarkScore>>,
    pub goals: Vec<Goal>,
    pub missing_files: Option<usize>,
    pub comparable: bool,
}
impl Run {
    pub fn version(&self, group: usize) -> &str {
        match &self.key {
            RunKey::Pipeline(_, a) if group == 2 => a,
            _ => self.key.id(),
        }
    }
    pub fn met(&self) -> usize {
        self.goals.iter().filter(|g| g.met() == Some(true)).count()
    }
    pub fn value(&self, i: usize) -> Option<f64> {
        if self.goals.is_empty() {
            return None;
        }
        if let Some(g) = self.goals.get(i) {
            return g.value;
        }
        if let Some(s) = &self.set {
            return (s.counts.photos > 0)
                .then(|| 100. * s.rows.iter().filter(|r| r.correct).count() as f64 / s.counts.photos as f64);
        }
        let summary = &self.camera.as_ref()?.summary;
        match i {
            2 => summary.corner_error_median,
            3 => summary.corner_error_capped_mean,
            _ => None,
        }
        .map(|x| x * 100.)
    }
    fn compatible(&self, other: &Self) -> bool {
        if self.goals.is_empty() || other.goals.is_empty() {
            return false;
        }
        if let (Some(a), Some(b)) = (&self.set, &other.set) {
            return !a.comparison_id.is_empty() && a.comparison_id == b.comparison_id && a.rows.len() == b.rows.len();
        }
        self.camera.as_ref().zip(other.camera.as_ref()).is_some_and(|(a, b)| same_camera_sample(a, b))
    }
}
impl Goal {
    pub fn met(&self) -> Option<bool> {
        self.value.map(|v| if self.lower { v <= self.target + 1e-10 } else { v >= self.target - 1e-10 })
    }
    pub fn target_label(&self) -> String {
        format!("{} {}{}", if self.lower { "≤" } else { "≥" }, self.target, if self.count { "" } else { "%" })
    }
    pub fn gap(&self) -> String {
        match self.met() {
            None => "N/A".into(),
            Some(true) => "Met".into(),
            Some(false) => match self.needed {
                Some(n) => format!("{} {}", n0(n), if self.lower { "fewer" } else { "more" }),
                None => format!("{:.2} pp", (self.value.unwrap_or_default() - self.target).abs()),
            },
        }
    }
}

impl ModelBenchmarksPage {
    pub(super) fn open_tab(&mut self, kind: usize) {
        self.reports.clear();
        self.tab = kind;
        self.metric = 0;
        self.selected = None;
        self.pipeline_group = 0;
        self.sort = None;
        self.ascending = false;
        self.needed = false;
        self.breakdown = false;
        self.examples = false;
        self.changes = false;
        self.example_filter = 0;
        self.offset = 0;
        self.jump_warning = None;
        self.scroll = ScrollHandle::new();
        self.rebuild();
    }
    pub(super) fn active_index(&self) -> Option<usize> {
        self.selected
            .as_ref()
            .and_then(|key| self.runs.iter().position(|r| r.key == *key))
            .or_else(|| self.runs.iter().rposition(|r| !r.goals.is_empty()))
            .or_else(|| self.runs.len().checked_sub(1))
    }
    pub(super) fn active(&self) -> Option<&Run> {
        self.runs.get(self.active_index()?)
    }
    pub(super) fn previous(&self, index: usize) -> Option<&Run> {
        if !self.runs.get(index)?.comparable {
            return None;
        }
        self.runs.get(index.checked_sub(1)?)
    }
    // Score the two latest complete pipelines, then vary one component at a time.
    // Viewing an old result must not schedule a new cross product of models.
    pub(super) fn pipeline_pairs(&self) -> Vec<(String, String)> {
        let mut jobs = Vec::new();
        if let (Some(f), Some(a)) = (self.extractors.last(), self.artworks.last()) {
            jobs.push((f.clone(), a.clone()));
            if let (Some(p), Some(q)) = (self.extractors.iter().rev().nth(1), self.artworks.iter().rev().nth(1)) {
                jobs.push((p.clone(), q.clone()))
            }
            jobs.extend(self.extractors.iter().rev().skip(1).map(|v| (v.clone(), a.clone())));
            jobs.extend(self.artworks.iter().rev().skip(1).map(|v| (f.clone(), v.clone())));
        }
        jobs
    }
    fn versions_with_gaps(&self, kind: usize) -> Vec<String> {
        let mut ids = if kind == EXTRACTOR { self.extractors.clone() } else { self.artworks.clone() };
        ids.extend_from_slice(&self.without_phone_files[kind]);
        ids.sort_by(|a, b| a.rsplit('-').next().cmp(&b.rsplit('-').next()).then_with(|| a.cmp(b)));
        ids
    }
    fn keys(&self) -> Vec<RunKey> {
        match self.tab {
            SET => self.sets.iter().cloned().map(RunKey::Single).collect(),
            EXTRACTOR | ARTWORK => self.versions_with_gaps(self.tab).into_iter().map(RunKey::Single).collect(),
            _ => match self.pipeline_group {
                1 => self
                    .artworks
                    .last()
                    .map(|a| {
                        self.versions_with_gaps(EXTRACTOR).into_iter().map(|f| RunKey::Pipeline(f, a.clone())).collect()
                    })
                    .unwrap_or_default(),
                2 => self
                    .extractors
                    .last()
                    .map(|f| {
                        self.versions_with_gaps(ARTWORK).into_iter().map(|a| RunKey::Pipeline(f.clone(), a)).collect()
                    })
                    .unwrap_or_default(),
                _ => {
                    // The two newest pairs are scheduled explicitly. For older same-day
                    // scores, require both components to advance, excluding pinned cross-tests.
                    let mut pairs: Vec<_> =
                        self.extractors.iter().rev().zip(self.artworks.iter().rev()).take(2).collect();
                    let mut limit = self.artworks.len() - pairs.len();
                    for f in self.extractors.iter().rev().skip(pairs.len()) {
                        let Some(day) = f.rsplit('-').next().and_then(|s| s.get(..8)) else { continue };
                        if let Some(j) = self.artworks[..limit].iter().rposition(|a| {
                            a.rsplit('-').next().is_some_and(|s| s.starts_with(day))
                                && self.scores.contains_key(&(f.clone(), a.clone()))
                        }) {
                            pairs.push((f, &self.artworks[j]));
                            limit = j;
                        }
                    }
                    pairs.into_iter().rev().map(|(f, a)| RunKey::Pipeline(f.clone(), a.clone())).collect()
                }
            },
        }
    }
    fn component_score(&self, id: &str) -> Option<Arc<BenchmarkScore>> {
        let finder = self.tab == EXTRACTOR;
        let latest = if finder { self.artworks.last() } else { self.extractors.last() };
        component_score(&self.scores, id, finder, latest)
    }
    pub(super) fn rebuild(&mut self) {
        let mut runs: Vec<Run> = Vec::new();
        for key in self.keys() {
            let missing_files = match &key {
                RunKey::Pipeline(f, a) => {
                    if self.without_phone_files[0].contains(f) {
                        Some(EXTRACTOR)
                    } else if self.without_phone_files[1].contains(a) {
                        Some(ARTWORK)
                    } else {
                        None
                    }
                }
                RunKey::Single(id) => {
                    self.without_phone_files.get(self.tab).and_then(|v| v.contains(id).then_some(self.tab))
                }
            };
            let (camera, set) = match &key {
                RunKey::Pipeline(f, a) => (self.scores.get(&(f.clone(), a.clone())).cloned(), None),
                RunKey::Single(id) if self.tab == SET => (None, self.set_scores.get(id).cloned()),
                RunKey::Single(id) => (self.component_score(id), None),
            };
            let goals = camera
                .as_deref()
                .and_then(|s| goals::camera(s, self.tab))
                .or_else(|| set.as_deref().and_then(goals::sets))
                .unwrap_or_default();
            let mut run = Run { key, camera, set, goals, missing_files, comparable: false };
            run.comparable = runs.last().is_some_and(|prev| prev.compatible(&run));
            runs.push(run);
        }
        if let Some(id) = &self.selected
            && !runs.iter().any(|r| &r.key == id)
        {
            self.jump_warning = Some(format!("{} is unavailable. Showing the latest run.", id.full()));
            self.selected = None;
        }
        self.runs = runs;
    }
    pub(super) fn ordered(&self) -> Vec<usize> {
        let mut order = (0..self.runs.len()).rev().collect::<Vec<_>>();
        let Some(col) = self.sort else { return order };
        let value = |i: usize| {
            let r = &self.runs[i];
            if col == 0 {
                Some(i as f64)
            } else if col == self.labels().len() + 1 {
                (!r.goals.is_empty()).then(|| r.met() as f64)
            } else {
                r.goals.get(col - 1)?.value
            }
        };
        order.sort_by(|&a, &b| match (value(a), value(b)) {
            (Some(a), Some(b)) => {
                if self.ascending {
                    a.total_cmp(&b)
                } else {
                    b.total_cmp(&a)
                }
            }
            (a, b) => b.is_some().cmp(&a.is_some()),
        });
        order
    }
    pub(super) fn labels(&self) -> &'static [&'static str] {
        match self.tab {
            EXTRACTOR => &["Cards found", "False finds"],
            ARTWORK => &["First choice", "Top five", "Precision", "Auto coverage"],
            SET => &["First choice", "Auto coverage", "Precision", "Confident errors", "First choice <180 px"],
            _ => &["Correct names", "Wrong names", "No name", "Empty frames rejected"],
        }
    }
    pub(super) fn metrics(&self) -> Vec<&'static str> {
        let mut labels = self.labels().to_vec();
        match self.tab {
            EXTRACTOR => labels.extend(["Median corner error", "Mean error (capped)"]),
            SET => labels.push("Exact printing"),
            _ => {}
        }
        labels
    }
    pub(super) fn reveal_selection(&self) {
        if self.selected.is_some()
            && let Some(index) = self.active_index()
            && let Some(row) = self.ordered().iter().position(|i| *i == index)
        {
            self.scroll.scroll_to_top_of_item(row);
        }
    }
    pub(super) fn select_run(&mut self, index: usize, from_chart: bool, cx: &mut Context<Self>) {
        let Some(r) = self.runs.get(index) else { return };
        self.selected = if self.selected.as_ref() == Some(&r.key) { None } else { Some(r.key.clone()) };
        self.jump_warning = None;
        self.offset = 0;
        self.example_filter = 0;
        if self.selected.is_some() {
            self.reveal_selection();
        } else if from_chart {
            self.scroll.scroll_to_top_of_item(0);
        }
        cx.notify()
    }
}

pub(super) fn component_score(
    scores: &Scores,
    id: &str,
    finder: bool,
    latest: Option<&String>,
) -> Option<Arc<BenchmarkScore>> {
    scores
        .values()
        .filter(|s| if finder { s.extractor_version == id } else { s.artwork_version == id })
        .max_by_key(|s| {
            let companion = if finder { &s.artwork_version } else { &s.extractor_version };
            (Some(companion) == latest, s.scored_utc.as_deref(), companion)
        })
        .cloned()
}
