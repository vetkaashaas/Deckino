//! Identify Card (CardIdentificationViewModel.cs + CardIdentification.tsx): labels which card a camera photo shows,
//! writing <photo>._identity.json. The queue is every photo with a card in known corners (a saved annotation, or the
//! phone's predicted corners until one is saved) whose identity has not been reviewed yet. Without a saved annotation
//! the card is cut out with the latest extractor and refiner, so the page shows the best crop the Toolbox can make
//! whatever the phone captured.

use deckino_core::n0;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use deckino_core::camera_annotation::{
    CameraPhoto, CardAnnotation, CardIdentity, CardIdentityStatus, IdentityCandidate, NormalizedPoint,
};
use deckino_core::camera_annotation_store::{CameraAnnotationStore, order_by_queue_by};
use deckino_core::card_catalogue_lookup::{CatalogueCard, CataloguePrinting};
use deckino_core::card_geometry::CardGeometryService;
use deckino_core::card_identity_suggestions::CardIdentitySuggestion;
use deckino_core::card_images;
use deckino_core::identity_label_check::{self, LabelFlag};
use deckino_core::services::Services;
use futures::StreamExt;
use futures::future::{FutureExt, Shared};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use super::{annotation_ui as review, sync_ui};
use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

const PHONE_CORNERS: &str = "phone's predicted corners";
/// Card art crops kept in memory; past this the loaded ones are dropped and load again when shown.
// ponytail: whole-cache reset, an LRU if browsing many printings makes it flicker.
const ART_CACHE_LIMIT: usize = 200;

pub fn entry(services: Arc<Services>, window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| CardIdentificationPage::new(services.clone(), window, cx));
    let opened = page.clone();
    PageEntry {
        key: "cardIdentification",
        name: "Identify Card".into(),
        icon: IconName::Layers,
        view: page.into(),
        opened: Some(Rc::new(move |window, cx| {
            opened.update(cx, |page, cx| {
                page.focus.focus(window, cx);
                if let Some(request) = review::requested(cx, page.is_busy || page.running.contains("refresh")) {
                    page.queue_options = false;
                    page.review_saved = false;
                    page.benchmark = request.benchmark;
                    page.found_by = FoundBy::All;
                    page.queue.clear();
                    page.skipped.clear();
                    page.show(None, cx).detach();
                    page.requested = Some(request.path);
                }
                page.execute("refresh", cx);
            })
        })),
        // LeaveAsync: unloads the artwork model while another page is open.
        left: Some(Rc::new(move |_| {
            let services = services.clone();
            let _ = rt::spawn(async move {
                services.card_identity_suggestions.stop().await;
                Ok(())
            });
        })),
    }
}

/// The corners the current photo is shown and guessed with; see `corners_for`.
#[derive(Clone)]
struct Corners {
    points: Vec<NormalizedPoint>,
    source: String,
}

/// How the phone found the card in a scan: Identify Card's filter. Photos no phone scanned show under All only.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FoundBy {
    All,
    Unidentified,
    OcrAll,
    OcrTop5,
    Embeddings,
}

impl FoundBy {
    const CHOICES: [(&'static str, FoundBy); 5] = [
        ("All", FoundBy::All),
        ("Couldn't identify", FoundBy::Unidentified),
        ("OCR (all cards)", FoundBy::OcrAll),
        ("OCR (top 5)", FoundBy::OcrTop5),
        ("Embeddings", FoundBy::Embeddings),
    ];

    fn matches(self, identity: Option<&CardIdentity>) -> bool {
        if self == FoundBy::All {
            return true;
        }
        let Some(identity) = identity else {
            return false;
        };
        // An unidentified scan records "embeddings" too: the artwork model ran and found nothing it trusted.
        let found = match (identity.kind.as_deref(), identity.recognition_method.as_deref()) {
            (Some("unidentified"), _) => FoundBy::Unidentified,
            (_, Some("ocr-all")) => FoundBy::OcrAll,
            (_, Some("ocr-top5")) => FoundBy::OcrTop5,
            (_, Some("embeddings")) => FoundBy::Embeddings,
            _ => return false,
        };
        found == self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueOrder {
    Newest,
    Oldest,
    /// The phone's top match score, lowest first: the scans the artwork model did worst on.
    Weakest,
}

struct QueueItem {
    photo: CameraPhoto,
    identity: Option<CardIdentity>,
    corners: Vec<NormalizedPoint>,
    corner_source: String,
    /// A label whose card's printed name reads as another card ("Check labels"); shown again until saved.
    flag: Option<LabelFlag>,
}

impl QueueItem {
    fn file_name(&self) -> String {
        file_name(&self.photo.image_path)
    }
}

struct CardChoice {
    oracle_id: String,
    name: String,
    art_path: Option<PathBuf>,
    score_text: String,
    // The printing the model matched, preselected among the card's printings.
    printing_id: Option<String>,
}

impl CardChoice {
    fn create(card: CatalogueCard, score: Option<f64>) -> Rc<Self> {
        Rc::new(Self {
            oracle_id: card.oracle_id,
            name: card.name,
            printing_id: card.printing_id,
            art_path: card.art_path,
            score_text: score.map(|value| format!("score {value:.2}")).unwrap_or_default(),
        })
    }
}

struct PrintingChoice {
    printing_id: String,
    label: String,
    set_name: Option<String>,
    art_path: Option<PathBuf>,
}

impl PrintingChoice {
    fn create(printing: CataloguePrinting) -> Rc<Self> {
        Rc::new(Self {
            label: format!("{} #{}", printing.set_code.to_uppercase(), printing.collector_number),
            printing_id: printing.printing_id,
            set_name: printing.set_name,
            art_path: printing.art_path,
        })
    }

    fn matches(&self, text: &str) -> bool {
        let text = text.to_lowercase();
        text.is_empty()
            || self.label.to_lowercase().contains(&text)
            || self.set_name.as_ref().is_some_and(|name| name.to_lowercase().contains(&text))
    }
}

/// A card image cut to its art. One not downloaded yet is asked for again a little later each time, up to a minute
/// (the React useImageRetry).
enum Art {
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
    Retry(u32),
}

pub struct CardIdentificationPage {
    services: Arc<Services>,
    focus: FocusHandle,
    queue_options: bool,
    review_saved: bool,
    artwork_only: bool,
    requested: Option<PathBuf>,
    search_input: Entity<InputState>,
    filter_input: Entity<InputState>,
    // The text fields are emptied on the next render, which has the window they need.
    reset_search: bool,
    reset_filter: bool,
    skipped: HashSet<String>,
    queue: Vec<Rc<QueueItem>>,
    current: Option<Rc<QueueItem>>,
    current_corners: Shared<Task<Corners>>,
    corner_gate: Arc<futures::lock::Mutex<()>>,
    // The current model's guesses for the photo on screen, from "Suggest cards"; saved with the review only.
    suggestion: Option<CardIdentitySuggestion>,
    artwork_model_version: String,
    extractor_version: String,
    artwork_warmup: Task<()>,
    extractor_warmup: Task<()>,
    load_generation: u64,
    // Bumped by every change of the candidate list (a new photo or "Suggest cards"); load_generation only by photos.
    candidate_generation: u64,
    all_printings: Vec<Rc<PrintingChoice>>,
    printings: Vec<Rc<PrintingChoice>>,
    printing_scroll: UniformListScrollHandle,
    candidates: Vec<Rc<CardChoice>>,
    search_results: Vec<Rc<CardChoice>>,
    card_crop: Option<Arc<RenderImage>>,
    selected: Option<Rc<CardChoice>>,
    selected_printing: Option<Rc<PrintingChoice>>,
    printing_filter: String,
    current_file_name: String,
    capture_details: String,
    status: String,
    search_text: String,
    is_busy: bool,
    order: QueueOrder,
    found_by: FoundBy,
    /// Identifying the model benchmark's photos (camera/benchmark) instead of the training photos.
    benchmark: bool,
    // The commands running now: like the C# async commands, one can't start again until it finishes.
    running: HashSet<&'static str>,
    art: HashMap<PathBuf, Art>,
    _subscriptions: Vec<Subscription>,
}

impl CardIdentificationPage {
    fn new(services: Arc<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search any card name (Ctrl+F)").clean_on_escape());
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by set or number"));
        let subscriptions = vec![
            // Searches as you type; a slower search that finishes after a newer one is dropped (see search).
            cx.subscribe_in(&search_input, window, |page, state, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    page.search_text = state.read(cx).value().to_string();
                    page.search(cx).detach();
                }
            }),
            cx.subscribe_in(&filter_input, window, |page, state, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    let value = state.read(cx).value().to_string();
                    page.set_printing_filter(value, cx);
                }
            }),
        ];
        Self {
            services,
            focus: cx.focus_handle(),
            queue_options: false,
            review_saved: false,
            artwork_only: false,
            requested: None,
            search_input,
            filter_input,
            reset_search: false,
            reset_filter: false,
            skipped: HashSet::new(),
            queue: Vec::new(),
            current: None,
            current_corners: Task::ready(Corners { points: Vec::new(), source: String::new() }).shared(),
            corner_gate: Arc::new(futures::lock::Mutex::new(())),
            suggestion: None,
            artwork_model_version: "Loading…".into(),
            extractor_version: "Loading…".into(),
            artwork_warmup: Task::ready(()),
            extractor_warmup: Task::ready(()),
            load_generation: 0,
            candidate_generation: 0,
            all_printings: Vec::new(),
            printings: Vec::new(),
            printing_scroll: UniformListScrollHandle::new(),
            candidates: Vec::new(),
            search_results: Vec::new(),
            card_crop: None,
            selected: None,
            selected_printing: None,
            printing_filter: String::new(),
            current_file_name: "No photos to identify".into(),
            capture_details: String::new(),
            status: "Refresh the queue to begin.".into(),
            search_text: String::new(),
            is_busy: false,
            order: QueueOrder::Newest,
            found_by: FoundBy::All,
            benchmark: false,
            running: HashSet::new(),
            art: HashMap::new(),
            _subscriptions: subscriptions,
        }
    }

    fn can_use_photo(&self) -> bool {
        self.current.is_some() && !self.is_busy
    }

    // Every label names the exact printing: training learns artworks, and skips labels without one.
    fn can_confirm(&self) -> bool {
        self.can_use_photo()
            && self.selected.is_some()
            && self.selected_printing.as_ref().is_some_and(|p| p.matches(self.printing_filter.trim()))
    }

    fn can(&self, command: &'static str) -> bool {
        !self.running.contains(command)
            && match command {
                "refresh" => true,
                // The check reads the training photos' labels only.
                "checkLabels" => !self.is_busy && !self.benchmark,
                "confirm" => self.can_confirm(),
                _ => self.can_use_photo(),
            }
    }

    fn is_current(&self, item: &Rc<QueueItem>) -> bool {
        self.current.as_ref().is_some_and(|current| Rc::ptr_eq(current, item))
    }

    fn has_printing_choice(&self) -> bool {
        self.all_printings.len() > 1
    }

    /// Runs a command unless it can't run now; its failure (one the command doesn't report itself) is reported.
    fn execute(&mut self, command: &'static str, cx: &mut Context<Self>) {
        if !self.can(command) {
            return;
        }
        let task = match command {
            "refresh" => self.refresh(cx),
            "suggestCards" => self.suggest_cards(cx),
            "checkLabels" => self.check_labels(cx),
            "confirm" => self.confirm(cx),
            "notACard" => self.mark(CardIdentityStatus::NOT_A_CARD, "Marked as not a card.", cx),
            "unreadable" => self.mark(CardIdentityStatus::UNREADABLE, "Marked as unreadable.", cx),
            "skip" => self.skip(cx),
            "moveNext" => self.move_by(1, cx),
            "movePrevious" => self.move_by(-1, cx),
            _ => return,
        };
        self.running.insert(command);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |page, cx| {
                page.running.remove(command);
                if let Err(error) = result {
                    events::report_error(cx, &page.services.log, &format!("cardIdentification.{command}"), &error);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        if self.is_busy {
            return Task::ready(Ok(()));
        }
        let requested = self.requested.take();
        let target = requested.clone();
        let review_saved = self.review_saved;
        let warm = self.services.clone();
        let artwork = rt::spawn(async move { warm.card_identity_suggestions.warm_up().await });
        self.artwork_model_version = "Loading…".into();
        self.artwork_warmup = cx.spawn(async move |this, cx| {
            let version = artwork.await.unwrap_or_else(|_| "Unavailable".into());
            let _ = this.update(cx, |page, cx| {
                page.artwork_model_version = version;
                cx.notify();
            });
        });
        // Phone-cornered photos also ask the card finder for corners.
        let warm = self.services.clone();
        let extractor = rt::spawn(async move { warm.extraction_corner_suggestions.warm_up().await });
        self.extractor_version = "Loading…".into();
        self.extractor_warmup = cx.spawn(async move |this, cx| {
            let version = extractor.await.unwrap_or_else(|_| "Unavailable".into());
            let _ = this.update(cx, |page, cx| {
                page.extractor_version = version;
                cx.notify();
            });
        });
        self.is_busy = true;
        self.status = "Loading the identification queue…".into();
        cx.notify();
        let (order, found_by) = (self.order, self.found_by);
        let benchmark = self.benchmark;
        let store = self.services.photo_store(benchmark).clone();
        let paths = self.services.paths.clone();
        let scan = rt::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let report = if benchmark { None } else { identity_label_check::load_report(&paths) };
                scan_queue(&store, report.as_ref(), order, found_by, target.as_deref(), review_saved)
            })
            .await?
        });
        cx.spawn(async move |this, cx| {
            let result = match scan.await {
                Ok(queue) => match this.update(cx, |page, cx| {
                    let mut queue = queue;
                    // The order switch may have flipped while the scan ran.
                    if page.order != order {
                        order_queue(&mut queue, page.order);
                    }
                    page.queue = queue.into_iter().map(Rc::new).collect();
                    if let Some(target) = requested {
                        let item = page.queue.iter().find(|item| item.photo.image_path == target).cloned();
                        if item.is_none() {
                            review::unavailable(cx);
                        }
                        return page.show(item, cx);
                    }
                    let first = page
                        .queue
                        .iter()
                        // A flag outranks an earlier skip: the check just raised it.
                        .find(|item| item.flag.is_some() || !page.skipped.contains(&skip_key(&item.photo.image_path)))
                        .or(page.queue.first())
                        .cloned();
                    page.show(first, cx)
                }) {
                    Ok(show) => show.await,
                    Err(error) => Err(error),
                },
                Err(error) => Err(error),
            };
            this.update(cx, |page, cx| {
                page.status = match (result, &page.current) {
                    (Err(error), _) => {
                        format!("Could not load the identification queue: {error:#}")
                    }
                    (Ok(()), None) if page.review_saved => "No saved card choices in this view.".into(),
                    (Ok(()), None) if page.found_by != FoundBy::All => {
                        "No photos found this way are waiting for identification.".into()
                    }
                    (Ok(()), None) => "No photos are waiting for identification.".into(),
                    (Ok(()), Some(current)) if current.flag.is_some() => {
                        let flags = page.queue.iter().filter(|item| item.flag.is_some()).count();
                        format!(
                            "{} saved labels disagree with the printed card name; they come first. Save the right card, and the printing in the photo, to settle each.",
                            n0(flags)
                        )
                    }
                    (Ok(()), Some(current)) if current.identity.is_none() => {
                        "Search by name or press S for suggestions.".into()
                    }
                    (Ok(()), Some(current)) => format!("Ready: {}.", current.file_name()),
                };
                page.is_busy = false;
                cx.notify();
            })
        })
    }

    // Shows the current artwork model's guesses for this photo in place of the phone's. Nothing is written until the
    // photo is saved, and then the phone's guesses are kept next to these.
    fn suggest_cards(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(item) = self.current.clone() else {
            return Task::ready(Ok(()));
        };
        self.is_busy = true;
        self.status = "Guessing this card with the current artwork model…".into();
        cx.notify();
        let corners = self.current_corners.clone();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            let corners = corners.await;
            let (path, points) = (item.photo.image_path.clone(), corners.points.clone());
            let result =
                rt::spawn(async move { services.card_identity_suggestions.suggest(&path, &points).await }).await;
            let shown = this.update(cx, |page, cx| match result {
                Err(error) => {
                    page.status = format!("Could not suggest cards: {error:#}");
                    None
                }
                Ok(suggestion) => {
                    if !page.is_current(&item) {
                        return None;
                    }
                    page.suggestion = Some(suggestion.clone());
                    page.artwork_warmup = Task::ready(());
                    page.artwork_model_version.clone_from(&suggestion.model_version);
                    page.candidate_generation += 1;
                    page.set_selected(None, cx);
                    page.candidates.clear();
                    page.capture_details = describe(&item, &corners, Some(&suggestion));
                    let task = page.show_candidates(
                        page.candidate_generation,
                        suggestion.candidates.clone(),
                        Some(suggestion.model_version.clone()),
                        None,
                        cx,
                    );
                    Some((task, suggestion))
                }
            })?;
            if let Some((task, suggestion)) = shown {
                let result = task.await;
                this.update(cx, |page, _| {
                    page.status = match result {
                        Err(error) => format!("Could not suggest cards: {error:#}"),
                        Ok(()) if suggestion.candidates.is_empty() => {
                            format!("{} found no match. Press Ctrl+F to search.", suggestion.model_version)
                        }
                        Ok(()) => format!(
                            "Showing {}'s guesses. Saving keeps the phone's guesses too.",
                            suggestion.model_version
                        ),
                    };
                })?;
            }
            this.update(cx, |page, cx| {
                page.is_busy = false;
                cx.notify();
            })
        })
    }

    /// Reads every labelled photo's printed card name and brings back the labels it clearly contradicts.
    fn check_labels(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.is_busy = true;
        self.status = "Reading the card names in labelled photos…".into();
        cx.notify();
        let services = self.services.clone();
        let (progress, mut reports) = rt::channel::<(usize, usize)>();
        let check = rt::spawn(async move {
            let on_progress = move |done: usize, total: usize| {
                let _ = progress.unbounded_send((done, total));
            };
            identity_label_check::run(
                &services.python_runner,
                &services.paths,
                services.database.path(),
                &on_progress,
                &CancellationToken::new(),
            )
            .await
        });
        cx.spawn(async move |this, cx| {
            while let Some((done, total)) = reports.next().await {
                this.update(cx, |page, cx| {
                    page.status = format!("Reading the card names in labelled photos… {} of {}", n0(done), n0(total));
                    cx.notify();
                })?;
            }
            let result = check.await;
            // Refresh on every new report: flags from the previous one must leave the queue too.
            let refresh = this.update(cx, |page, cx| {
                page.is_busy = false;
                match &result {
                    Err(error) => {
                        page.status = format!("Could not check the labels: {error:#}");
                        cx.notify();
                        None
                    }
                    Ok(_) => Some(page.refresh(cx)),
                }
            })?;
            if let Some(refresh) = refresh {
                refresh.await?;
            }
            if let Some(report) = result.as_ref().ok().filter(|report| report.counts.flagged == 0) {
                this.update(cx, |page, cx| {
                    page.status = format!(
                        "Checked {} labels: none contradicts the printed card name ({} could not be read).",
                        n0(report.counts.labelled),
                        n0(report.counts.unclear + report.counts.no_corners)
                    );
                    cx.notify();
                })?;
            }
            Ok(())
        })
    }

    fn select(&mut self, choice: Rc<CardChoice>, cx: &mut Context<Self>) {
        self.set_selected(Some(choice), cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let text = self.search_text.clone();
        // The last results stay up while the next keystroke's search runs, so the list doesn't flicker.
        if text.trim().encode_utf16().count() < 2 {
            self.search_results.clear();
            if self.selected.is_none() {
                self.status = if text.trim().is_empty() {
                    "Search by name or press S for suggestions."
                } else {
                    "Search by name or part of a name."
                }
                .to_string();
            }
            cx.notify();
            return Task::ready(Ok(()));
        }
        let lookup = self.services.card_catalogue_lookup.clone();
        let query = text.clone();
        let search = rt::spawn(async move { lookup.search(&query).await });
        cx.spawn(async move |this, cx| {
            let result = search.await;
            this.update(cx, |page, cx| {
                match result {
                    Err(error) => page.status = format!("Card search failed: {error:#}"),
                    Ok(cards) => {
                        if text != page.search_text {
                            return;
                        }
                        page.search_results = cards.into_iter().map(|card| CardChoice::create(card, None)).collect();
                        if page.search_results.is_empty() {
                            page.status = format!("No card names match \"{}\".", text.trim());
                        } else {
                            page.status = match page.search_results.len() {
                                1 => "1 matching card".to_owned(),
                                count => format!("{} matching cards", n0(count)),
                            };
                        }
                    }
                }
                cx.notify();
            })
        })
    }

    fn confirm(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        // Everything this photo's label needs, taken now: the lookups below can take seconds on first use.
        let (Some(item), Some(card), Some(printing)) =
            (self.current.clone(), self.selected.clone(), self.selected_printing.clone())
        else {
            return Task::ready(Ok(()));
        };
        let suggestion = self.suggestion.clone();
        // Judged against the photo's first answer: the phone's lock, an older toolbox guess, or (for a photo with no
        // earlier guess) the top guess of "Suggest cards". A phone scan it could not identify had no answer, so any
        // pick there corrects it.
        let earlier = item.identity.as_ref().filter(|identity| {
            matches!(identity.source.as_str(), "phone" | "shared") || !identity.candidates.is_empty()
        });
        let (predicted, model_version, candidates) = match earlier {
            Some(identity) => (
                identity.predicted_oracle_id.clone().or_else(|| {
                    (identity.source == "toolbox")
                        .then(|| identity.candidates.first().map(|candidate| candidate.oracle_id.clone()))
                        .flatten()
                }),
                identity.model_version.clone(),
                identity.candidates.clone(),
            ),
            None => (
                suggestion.as_ref().and_then(|s| s.candidates.first().map(|candidate| candidate.oracle_id.clone())),
                suggestion.as_ref().map(|s| s.model_version.clone()),
                suggestion.as_ref().map(|s| s.candidates.clone()).unwrap_or_default(),
            ),
        };
        let right = predicted.as_deref().is_some_and(|predicted| predicted.eq_ignore_ascii_case(&card.oracle_id));
        self.is_busy = true;
        cx.notify();
        let lookup = self.services.card_catalogue_lookup.clone();
        let printing_id = printing.printing_id.clone();
        // The right card with another printing's art is still a miss for an artwork model. When the guessing model's
        // labels are not on this computer its printing is unknown, and only the card is judged.
        let judge = rt::spawn(async move {
            let guessed = candidates
                .iter()
                .find(|candidate| predicted.as_deref().is_some_and(|p| candidate.oracle_id.eq_ignore_ascii_case(p)))
                .map(|candidate| candidate.prototype);
            if right
                && let Some(guessed_printing) = lookup.printing_for_prototype(model_version.as_deref(), guessed).await?
            {
                return lookup.same_artwork(&guessed_printing, &printing_id).await;
            }
            Ok(right)
        });
        cx.spawn(async move |this, cx| match judge.await {
            Err(error) => this.update(cx, |page, cx| {
                page.status = format!("Could not save the card identity: {error:#}");
                page.is_busy = false;
                cx.notify();
            }),
            Ok(right) => {
                let save = this.update(cx, |page, cx| {
                    let status = if right { CardIdentityStatus::CONFIRMED } else { CardIdentityStatus::CORRECTED };
                    let message = format!("Saved {} ({}).", card.name, printing.label);
                    page.save(
                        item,
                        suggestion,
                        status,
                        Some(card.oracle_id.clone()),
                        Some(printing.printing_id.clone()),
                        message,
                        cx,
                    )
                })?;
                save.await
            }
        })
    }

    /// Not a card / Unreadable.
    fn mark(&mut self, status: &'static str, message: &str, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(item) = self.current.clone() else {
            return Task::ready(Ok(()));
        };
        self.save(item, self.suggestion.clone(), status, None, None, message.to_string(), cx)
    }

    fn skip(&mut self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(current) = self.current.clone() else {
            return Task::ready(Ok(()));
        };
        self.skipped.insert(skip_key(&current.photo.image_path));
        self.status = "Skipped for this pass.".into();
        // next_after may restart the pass (and say so); the only photo left comes straight back.
        let next = self.next_after(&current).unwrap_or(current);
        self.show(Some(next), cx)
    }

    fn move_by(&mut self, offset: isize, cx: &mut Context<Self>) -> Task<Result<()>> {
        let Some(current) = self.current.clone() else {
            return Task::ready(Ok(()));
        };
        let index = self.queue.iter().position(|item| Rc::ptr_eq(item, &current)).map_or(-1, |index| index as isize);
        let index = index + offset;
        if index < 0 || index as usize >= self.queue.len() {
            return Task::ready(Ok(()));
        }
        let item = self.queue[index as usize].clone();
        self.show(Some(item), cx)
    }

    fn save(
        &mut self,
        item: Rc<QueueItem>,
        suggestion: Option<CardIdentitySuggestion>,
        status: &'static str,
        oracle_id: Option<String>,
        printing_id: Option<String>,
        message: String,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.is_busy = true;
        cx.notify();
        let previous = item.identity.as_ref();
        let identity = CardIdentity {
            source: previous.map_or_else(|| "toolbox".to_string(), |p| p.source.clone()),
            captured_utc: previous.and_then(|p| p.captured_utc),
            kind: previous.and_then(|p| p.kind.clone()),
            model_version: previous.and_then(|p| p.model_version.clone()),
            extractor_version: previous.and_then(|p| p.extractor_version.clone()),
            predicted_corners: previous.and_then(|p| p.predicted_corners.clone()),
            candidates: previous.map(|p| p.candidates.clone()).unwrap_or_default(),
            predicted_oracle_id: previous.and_then(|p| p.predicted_oracle_id.clone()),
            recognition_method: previous.and_then(|p| p.recognition_method.clone()),
            title_text: previous.and_then(|p| p.title_text.clone()),
            toolbox_model_version: suggestion
                .as_ref()
                .map(|s| s.model_version.clone())
                .or_else(|| previous.and_then(|p| p.toolbox_model_version.clone())),
            toolbox_candidates: suggestion
                .as_ref()
                .map(|s| s.candidates.clone())
                .or_else(|| previous.and_then(|p| p.toolbox_candidates.clone())),
            // Read from disk when saving (below): the queue's copy predates a set picked on Set Annotation.
            printing_reviewed_utc: None,
            status: status.to_string(),
            oracle_id,
            printing_id,
            reviewed_utc: Some(std::time::SystemTime::now().into()),
            ..CardIdentity::new(item.file_name())
        };
        // The library the photo is in: its sync uploads the label.
        let store = self.services.store_for(&item.photo.image_path).clone();
        let coordinator = self.services.coordinator.clone();
        let photo = item.photo.clone();
        let write = rt::spawn(async move {
            let _operation = coordinator.acquire("save card identity")?;
            tokio::task::spawn_blocking(move || -> Result<()> {
                // A set picked (or "Can't tell", "Proxy") on Set Annotation stays while the card and printing do.
                let saved = store.try_load_identity(&photo.image_path).filter(|saved| {
                    same_id(&saved.oracle_id, &identity.oracle_id) && same_id(&saved.printing_id, &identity.printing_id)
                });
                let printing_reviewed_utc = saved.as_ref().and_then(|saved| saved.printing_reviewed_utc);
                let printing_unreadable_utc = saved.as_ref().and_then(|saved| saved.printing_unreadable_utc);
                let printing_proxy_utc = saved.and_then(|saved| saved.printing_proxy_utc);
                store.save_identity(
                    &photo.image_path,
                    &CardIdentity { printing_reviewed_utc, printing_unreadable_utc, printing_proxy_utc, ..identity },
                )?;
                if status == CardIdentityStatus::NOT_A_CARD {
                    save_no_card_annotation(&store, &photo)?;
                }
                Ok(())
            })
            .await?
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |page, cx| {
                match result {
                    Ok(()) => {
                        let next = page.next_after(&item);
                        page.queue.retain(|other| !Rc::ptr_eq(other, &item));
                        let show = page.show(next, cx);
                        // The next photo and its guesses are on screen, which is all saving it needs: the model's
                        // corners and the crop keep coming in behind, and Save is ready meanwhile.
                        cx.spawn(async move |this, cx| {
                            if let Err(error) = show.await {
                                let _ = this.update(cx, |page, cx| {
                                    page.status = format!("Could not save the card identity: {error:#}");
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                        page.status = format!("{message} {}", item.file_name());
                    }
                    Err(error) => page.status = format!("Could not save the card identity: {error:#}"),
                }
                page.is_busy = false;
                cx.notify();
            })
        })
    }

    fn next_after(&mut self, item: &Rc<QueueItem>) -> Option<Rc<QueueItem>> {
        let others: Vec<Rc<QueueItem>> = match self.queue.iter().position(|other| Rc::ptr_eq(other, item)) {
            Some(index) => self.queue[index + 1..].iter().chain(&self.queue[..index]).cloned().collect(),
            None => self.queue.clone(),
        };
        let next = others.iter().find(|other| !self.skipped.contains(&skip_key(&other.photo.image_path))).cloned();
        if next.is_some() || others.is_empty() {
            return next;
        }
        // Everything left was skipped: start another pass over them.
        self.skipped.clear();
        self.status = "Reached the end of this pass; returning to skipped photos.".into();
        others.into_iter().next()
    }

    fn show(&mut self, item: Option<Rc<QueueItem>>, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.load_generation += 1;
        self.candidate_generation += 1;
        let (generation, candidate_generation) = (self.load_generation, self.candidate_generation);
        self.current = item.clone();
        self.suggestion = None;
        self.set_selected(None, cx);
        self.candidates.clear();
        self.search_results.clear();
        self.search_text.clear();
        self.reset_search = true;
        images::release(self.card_crop.take(), cx);
        self.current_file_name = item.as_ref().map_or_else(|| "No photos to identify".into(), |item| item.file_name());
        self.capture_details.clear();
        cx.notify();
        let Some(item) = item else {
            return Task::ready(Ok(()));
        };

        // The phone's guesses do not depend on the corners, so they show while the model finds the card.
        let identity = item.identity.as_ref();
        let mut guesses = identity.map(|identity| identity.candidates.clone()).unwrap_or_default();
        let mut preferred = identity.and_then(|identity| identity.predicted_oracle_id.clone());
        // Puts a card first: the phone's guess of it (its score and matched printing) when it made one, else a pin.
        let pin_first = |guesses: &mut Vec<IdentityCandidate>, id: &String| {
            let guess = match guesses.iter().position(|guess| guess.oracle_id.eq_ignore_ascii_case(id)) {
                Some(at) => guesses.remove(at),
                None => IdentityCandidate { oracle_id: id.clone(), score: 1., prototype: -1 },
            };
            guesses.insert(0, guess);
        };
        // A flagged label: the card the title reads as, then the saved one, before the phone's other guesses.
        if let Some(saved) = identity.and_then(|id| id.oracle_id.as_ref()) {
            pin_first(&mut guesses, saved);
            preferred = Some(saved.clone());
        }
        if let Some(flag) = &item.flag {
            pin_first(&mut guesses, &flag.label_oracle_id);
            pin_first(&mut guesses, &flag.read_oracle_id);
            preferred = Some(flag.read_oracle_id.clone());
        }
        // A card the phone found by its title can be missing from the artwork model's guesses: pin it, or the first
        // guess (the card the model rejected) would be selected.
        if let Some(id) = &preferred
            && !guesses.iter().any(|guess| guess.oracle_id.eq_ignore_ascii_case(id))
        {
            pin_first(&mut guesses, id);
        }
        let candidates = self.show_candidates(
            candidate_generation,
            guesses,
            identity.and_then(|identity| identity.model_version.clone()),
            preferred,
            cx,
        );
        self.current_corners = self.corners_for(item.clone(), cx).shared();
        cx.spawn(async move |this, cx| {
            let known = Corners { points: item.corners.clone(), source: item.corner_source.clone() };
            let crop = crop_card(item.photo.image_path.clone(), known.points.clone()).await;
            this.update(cx, |page, cx| {
                if page.load_generation != generation {
                    return;
                }
                page.capture_details = describe(&item, &known, None);
                images::release(std::mem::replace(&mut page.card_crop, crop.map(images::from_rgba)), cx);
                if item.corner_source == PHONE_CORNERS {
                    page.refine_crop(item, cx);
                }
                cx.notify();
            })?;
            candidates.await
        })
    }

    // The phone crop is usable while the extractor starts. Suggest cards still awaits the refined corners.
    fn refine_crop(&self, item: Rc<QueueItem>, cx: &mut Context<Self>) {
        let generation = self.load_generation;
        let corners = self.current_corners.clone();
        cx.spawn(async move |this, cx| {
            let corners = corners.await;
            if corners.source == item.corner_source
                || !this.read_with(cx, |page, _| page.load_generation == generation).unwrap_or(false)
            {
                return;
            }
            let Some(crop) = crop_card(item.photo.image_path.clone(), corners.points.clone()).await else {
                return;
            };
            let _ = this.update(cx, |page, cx| {
                if page.load_generation == generation {
                    page.capture_details = describe(&item, &corners, page.suggestion.as_ref());
                    images::release(page.card_crop.replace(images::from_rgba(crop)), cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn show_candidates(
        &mut self,
        generation: u64,
        candidates: Vec<IdentityCandidate>,
        model_version: Option<String>,
        preferred: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let preferred = preferred.or_else(|| candidates.first().map(|candidate| candidate.oracle_id.clone()));
        let lookup = self.services.card_catalogue_lookup.clone();
        cx.spawn(async move |this, cx| {
            for candidate in candidates {
                let (lookup, oracle_id, version) = (lookup.clone(), candidate.oracle_id.clone(), model_version.clone());
                let prototype = candidate.prototype;
                let card = rt::spawn(async move { lookup.find(&oracle_id, version.as_deref(), Some(prototype)).await })
                    .await?;
                let stop = this.update(cx, |page, cx| {
                    if generation != page.candidate_generation {
                        return true;
                    }
                    let card = card.unwrap_or_else(|| CatalogueCard {
                        name: format!("Unknown card {}", candidate.oracle_id.get(..8).unwrap_or(&candidate.oracle_id)),
                        oracle_id: candidate.oracle_id.clone(),
                        art_path: None,
                        printing_id: None,
                    });
                    // A card pinned by a label check (prototype -1) has no model score.
                    let choice = CardChoice::create(card, (candidate.prototype >= 0).then_some(candidate.score));
                    page.candidates.push(choice.clone());
                    if page.selected.is_none()
                        && preferred
                            .as_deref()
                            .is_some_and(|preferred| choice.oracle_id.eq_ignore_ascii_case(preferred))
                    {
                        page.select(choice, cx);
                    }
                    cx.notify();
                    false
                })?;
                if stop {
                    return Ok(());
                }
            }
            this.update(cx, |page, cx| {
                if generation == page.candidate_generation
                    && page.selected.is_none()
                    && let Some(first) = page.candidates.first().cloned()
                {
                    page.select(first, cx);
                }
            })
        })
    }

    /// OnSelectedChanged: lists the selected card's printings and preselects the one the model matched, or the only
    /// one there is.
    fn set_selected(&mut self, value: Option<Rc<CardChoice>>, cx: &mut Context<Self>) {
        let same = match (&self.selected, &value) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.selected = value.clone();
        self.all_printings.clear();
        self.printings.clear();
        self.printing_filter.clear();
        self.reset_filter = true;
        self.selected_printing = None;
        self.printing_scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
        let Some(card) = value else { return };
        let lookup = self.services.card_catalogue_lookup.clone();
        let oracle_id = card.oracle_id.clone();
        let matched = card.printing_id.clone();
        // The label on disk, not the queue's copy: Set Annotation may have picked the printing since the queue loaded.
        let photo = self.current.as_ref().map(|item| item.photo.image_path.clone());
        let store = photo.as_ref().map(|path| self.services.store_for(path).clone());
        let printings = rt::spawn(async move {
            let saved = match (store, photo) {
                (Some(store), Some(path)) => {
                    tokio::task::spawn_blocking(move || store.try_load_identity(&path)).await.ok().flatten()
                }
                _ => None,
            }
            .filter(|identity| identity.oracle_id.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&oracle_id)))
            .and_then(|identity| identity.printing_id);
            // One choice per artwork, shown by the saved printing, else the model's match: confirming the card again
            // must not swap a set picked on Set Annotation.
            lookup
                .artwork_printings(&oracle_id, [saved.as_deref(), matched.as_deref()])
                .await
                .map(|printings| (printings, saved))
        });
        cx.spawn(async move |this, cx| {
            let result = printings.await;
            let _ = this.update(cx, |page, cx| {
                let (printings, saved) = match result {
                    Ok(found) => found,
                    Err(error) => {
                        page.status = format!("Could not list the printings of {}: {error:#}", card.name);
                        cx.notify();
                        return;
                    }
                };
                if !page.selected.as_ref().is_some_and(|selected| Rc::ptr_eq(selected, &card)) {
                    return;
                }
                page.all_printings = printings.into_iter().map(PrintingChoice::create).collect();
                if page.all_printings.is_empty() {
                    page.status = format!(
                        "{} has no paper printing in the catalogue, so a photo cannot show it; pick another card.",
                        card.name
                    );
                }
                page.printings = page.all_printings.clone();
                let find = |id: Option<&str>| {
                    id.and_then(|id| {
                        page.all_printings
                            .iter()
                            .find(|printing| printing.printing_id.eq_ignore_ascii_case(id))
                            .cloned()
                    })
                };
                page.selected_printing = if page.all_printings.len() == 1 {
                    page.all_printings.first().cloned()
                } else {
                    find(saved.as_deref()).or_else(|| find(card.printing_id.as_deref()))
                };
                if !page.all_printings.is_empty() {
                    page.status = if page.selected_printing.is_some() {
                        "Check the artwork, then save."
                    } else {
                        "Choose the matching artwork."
                    }
                    .into();
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_printing_filter(&mut self, value: String, cx: &mut Context<Self>) {
        self.printing_scroll.scroll_to_item(0, ScrollStrategy::Top);
        let text = value.trim().to_string();
        self.printing_filter = value;
        self.printings = self.all_printings.iter().filter(|printing| printing.matches(&text)).cloned().collect();
        cx.notify();
    }

    /// Switches between the training photos and the benchmark's; the queue reloads from the other library.
    fn set_benchmark(&mut self, benchmark: bool, cx: &mut Context<Self>) {
        if self.is_busy || benchmark == self.benchmark {
            return;
        }
        self.benchmark = benchmark;
        self.review_saved = false;
        self.skipped.clear();
        self.queue.clear();
        // The other library's photo must not stay open under the new switch if the scan fails.
        self.show(None, cx).detach();
        self.execute("refresh", cx);
    }

    // Reorders the loaded queue in memory; nothing on disk changed, and the photo being reviewed stays on screen.
    fn set_order(&mut self, order: QueueOrder, cx: &mut Context<Self>) {
        if self.order == order {
            return;
        }
        self.order = order;
        order_queue(&mut self.queue, order);
        cx.notify();
    }

    /// The filter is applied when the queue is scanned, so a change reloads it.
    fn set_found_by(&mut self, found_by: FoundBy, cx: &mut Context<Self>) {
        if self.is_busy || self.found_by == found_by {
            return;
        }
        self.found_by = found_by;
        self.skipped.clear();
        self.queue.clear();
        self.show(None, cx).detach();
        self.execute("refresh", cx);
    }

    // Hand-annotated corners are kept as they are. Otherwise the latest extractor and refiner find the card in the
    // photo; the phone's own corners are the fallback when that model is missing or fails.
    fn corners_for(&mut self, item: Rc<QueueItem>, cx: &mut Context<Self>) -> Task<Corners> {
        let fallback = Corners { points: item.corners.clone(), source: item.corner_source.clone() };
        if item.corner_source != PHONE_CORNERS {
            return Task::ready(fallback);
        }
        let gate = self.corner_gate.clone();
        let services = self.services.clone();
        cx.spawn(async move |this, cx| {
            // One request at a time from this page, and none for a photo already left behind: browsing quickly would
            // otherwise queue a model run per photo passed over in front of the one on screen.
            let _gate = gate.lock().await;
            if !this.read_with(cx, |page, _| page.is_current(&item)).unwrap_or(false) {
                return fallback;
            }
            let path = item.photo.image_path.clone();
            // Never cancelled: a cancelled request restarts the worker, and browsing quickly would do that per photo.
            let result = rt::spawn(async move {
                services.extraction_corner_suggestions.suggest(&path, &CancellationToken::new()).await
            })
            .await;
            if let Ok(suggestion) = &result {
                let _ = this.update(cx, |page, cx| {
                    page.extractor_warmup = Task::ready(());
                    page.extractor_version.clone_from(&suggestion.model_version);
                    cx.notify();
                });
            }
            let status = match result {
                Ok(suggestion) => match suggestion.corners {
                    Some(points) if points.len() == 4 => {
                        return Corners { points, source: format!("{} corners", suggestion.model_version) };
                    }
                    _ => format!("{} found no card here; showing the phone's corners.", suggestion.model_version),
                },
                Err(error) => format!("Showing the phone's corners; the extraction model could not run: {error:#}"),
            };
            let _ = this.update(cx, |page, cx| {
                if page.is_current(&item) {
                    page.status = status;
                    cx.notify();
                }
            });
            fallback
        })
    }

    /// The art of a card image, loaded off the UI thread; None while it loads or isn't downloaded yet.
    fn art(&mut self, path: Option<&PathBuf>, cx: &mut Context<Self>) -> Option<ImageSource> {
        let path = path?;
        let attempt = match self.art.get(path) {
            Some(Art::Ready(image)) => return Some(image.clone().into()),
            Some(Art::Loading | Art::Failed) => return None,
            Some(Art::Retry(attempt)) => *attempt,
            None => 0,
        };
        if self.art.len() >= ART_CACHE_LIMIT {
            let evicted: Vec<_> = self
                .art
                .extract_if(|_, art| matches!(art, Art::Ready(_)))
                .filter_map(|(_, art)| if let Art::Ready(image) = art { Some(image) } else { None })
                .collect();
            images::release(evicted, cx);
        }
        self.art.insert(path.clone(), Art::Loading);
        let (path, source) = (path.clone(), path.clone());
        let crop = rt::spawn(async move {
            tokio::task::spawn_blocking(move || card_images::crop_card_art(&source).map(images::from_rgb)).await?
        });
        cx.spawn(async move |this, cx| match crop.await {
            Ok(image) => {
                let _ = this.update(cx, |page, cx| {
                    page.art.insert(path, Art::Ready(image));
                    cx.notify();
                });
            }
            Err(_) => {
                let _ = this.update(cx, |page, _| page.art.insert(path.clone(), Art::Failed));
                let delay = Duration::from_secs(5u64.saturating_mul(1 << attempt.min(4)).min(60));
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |page, cx| {
                    if let Some(art @ Art::Failed) = page.art.get_mut(&path) {
                        *art = Art::Retry(attempt + 1);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        None
    }

    fn choice_tiles(&mut self, search: bool, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let choices = if search { self.search_results.clone() } else { self.candidates.clone() };
        choices
            .into_iter()
            .enumerate()
            .map(|(index, choice)| {
                let art = self.art(choice.art_path.as_ref(), cx);
                let selected = self.selected.as_ref().is_some_and(|selected| Rc::ptr_eq(selected, &choice));
                let (name, score) = (choice.name.clone(), choice.score_text.clone());
                h_flex()
                    .id((if search { "search-result" } else { "candidate" }, index))
                    .gap(px(10.))
                    .p(px(6.))
                    .rounded(px(9.))
                    .border_1()
                    .cursor_pointer()
                    .map(|el| {
                        if selected {
                            el.border_color(theme::violet()).bg(theme::tint_strong())
                        } else {
                            el.border_color(transparent_black())
                                .bg(theme::color_alpha(0xFFFFFF08))
                                .hover(|el| el.bg(theme::color_alpha(0xFFFFFF0F)))
                        }
                    })
                    .on_click(cx.listener(move |page, _, _, cx| page.select(choice.clone(), cx)))
                    .child(
                        div()
                            .flex_none()
                            .w(px(60.))
                            .h(px(44.))
                            .relative()
                            .overflow_hidden()
                            .rounded(px(6.))
                            .bg(theme::color_alpha(0x00000073))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(art.is_none(), |el| el.child(ui::dim("No preview").text_size(px(11.))))
                            .children(
                                art.map(|art| img(art).absolute().inset_0().size_full().object_fit(ObjectFit::Cover)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(2.))
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).line_clamp(2).child(name))
                            .when(!score.is_empty(), |el| {
                                el.child(
                                    div()
                                        .font_family(theme::MONO_FONT)
                                        .text_size(px(11.))
                                        .text_color(theme::text_muted())
                                        .child(score),
                                )
                            }),
                    )
                    .when(selected, |el| el.child(ui::icon(IconName::CircleCheck).text_color(theme::success())))
                    .when(index < 9, |el| el.child(ui::dim((index + 1).to_string())))
                    .into_any_element()
            })
            .collect()
    }

    /// One row in the printings grid (a uniform list, so only the printings in view load their art).
    fn printing_row(&mut self, row: usize, columns: usize, cx: &mut Context<Self>) -> AnyElement {
        let cells = (row * columns..(row + 1) * columns).map(|index| {
            let Some(printing) = self.printings.get(index).cloned() else {
                return div().flex_1().min_w_0().into_any_element();
            };
            let art = self.art(printing.art_path.as_ref(), cx);
            // By tile: a printing's faces can be two tiles.
            let selected = self.selected_printing.as_ref().is_some_and(|chosen| Rc::ptr_eq(chosen, &printing));
            let tooltip: SharedString = printing.set_name.clone().unwrap_or_else(|| printing.label.clone()).into();
            let label = printing.label.clone();
            div()
                .id(("printing", index))
                .flex_1()
                .min_w_0()
                .p(px(3.))
                .rounded(px(8.))
                .border_2()
                .cursor_pointer()
                .map(|el| {
                    if selected {
                        el.border_color(theme::violet()).bg(theme::tint_strong())
                    } else {
                        el.border_color(transparent_black()).hover(|el| el.bg(theme::color_alpha(0xFFFFFF0F)))
                    }
                })
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_click(cx.listener(move |page, _, _, cx| {
                    page.selected_printing = Some(printing.clone());
                    page.status = "Check the artwork, then save.".into();
                    cx.notify();
                }))
                .child(
                    div()
                        .h(px(84.))
                        .relative()
                        .overflow_hidden()
                        .rounded(px(6.))
                        .bg(theme::color_alpha(0x00000073))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(art.is_none(), |el| el.child(ui::dim("No preview").text_size(px(11.))))
                        .children(
                            art.map(|art| img(art).absolute().inset_0().size_full().object_fit(ObjectFit::Contain)),
                        ),
                )
                .child(
                    div()
                        .font_family(theme::MONO_FONT)
                        .text_size(px(12.))
                        .text_color(theme::text_muted())
                        .text_center()
                        .truncate()
                        .child(label),
                )
                .into_any_element()
        });
        h_flex()
            .w_full()
            .items_start()
            .gap(px(6.))
            .pb(px(6.))
            .pr(px(8.))
            .children(cells.collect::<Vec<_>>())
            .into_any_element()
    }

    fn command(cx: &Context<Self>, name: &'static str) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |page, _, _, cx| page.execute(name, cx))
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.control && event.keystroke.key == "f" {
            self.search_input.update(cx, |input, cx| input.focus(window, cx));
            cx.stop_propagation();
            return;
        }
        // Not while typing in a field.
        let typing = [&self.search_input, &self.filter_input]
            .iter()
            .any(|input| Focusable::focus_handle(input.read(cx), cx).is_focused(window));
        if typing {
            return;
        }
        match event.keystroke.key.as_str() {
            // A held Enter never saves photo after photo unseen, and a button Tab moved to keeps its own Enter.
            "enter" => {
                if event.is_held || !self.focus.is_focused(window) {
                    return;
                }
                self.execute("confirm", cx);
            }
            digit
                if digit.len() == 1
                    && ("1"..="9").contains(&digit)
                    && !event.keystroke.modifiers.modified()
                    && !self.is_busy =>
            {
                let choices = if self.search_text.trim().is_empty() { &self.candidates } else { &self.search_results };
                if let Some(choice) = choices.get(digit.parse::<usize>().unwrap_or(1) - 1).cloned() {
                    self.select(choice, cx);
                }
            }
            "s" if !event.is_held && !event.keystroke.modifiers.modified() => self.execute("suggestCards", cx),
            "right" => self.execute("moveNext", cx),
            "left" => self.execute("movePrevious", cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Render for CardIdentificationPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reset_search) {
            self.search_input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        if std::mem::take(&mut self.reset_filter) {
            self.filter_input.update(cx, |input, cx| input.set_value("", window, cx));
        }

        let library = ui::segmented(
            [("Training", false), ("Benchmark", true)]
                .into_iter()
                .map(|(label, benchmark)| {
                    (
                        label,
                        benchmark == self.benchmark,
                        cx.listener(move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                            page.set_benchmark(benchmark, cx)
                        }),
                    )
                })
                .collect(),
        )
        .mr(px(8.))
        .into_any_element();
        let options = review::toolbar()
            .child(
                ui::secondary_button(
                    "review-saved",
                    if self.review_saved { "Back to pending" } else { "Review saved" },
                    Some(IconName::ListChecks),
                )
                .disabled(self.is_busy || self.running.contains("refresh"))
                .on_click(cx.listener(|p, _, _, cx| {
                    p.review_saved = !p.review_saved;
                    p.queue_options = false;
                    p.skipped.clear();
                    p.queue.clear();
                    p.show(None, cx).detach();
                    p.execute("refresh", cx);
                })),
            )
            .child(
                ui::segmented(
                    [
                        ("Newest", QueueOrder::Newest),
                        ("Oldest", QueueOrder::Oldest),
                        ("Weakest first", QueueOrder::Weakest),
                    ]
                    .into_iter()
                    .map(|(label, order)| {
                        (
                            label,
                            order == self.order,
                            cx.listener(
                                move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                                    page.set_order(order, cx)
                                },
                            ),
                        )
                    })
                    .collect(),
                )
                .mr(px(8.))
                .into_any_element(),
            )
            .child(
                ui::secondary_button("check-labels", "Check labels", Some(IconName::ScanText))
                    .tooltip(
                        "Read the printed card name in every labelled photo and bring back the labels it contradicts",
                    )
                    .disabled(!self.can("checkLabels"))
                    .on_click(Self::command(cx, "checkLabels"))
                    .into_any_element(),
            );
        let found_by = h_flex()
            .flex_wrap()
            .flex_none()
            .gap(px(10.))
            .items_center()
            .child(div().text_size(px(13.)).text_color(theme::text_muted()).child("How the phone found it"))
            .child(ui::segmented(
                FoundBy::CHOICES
                    .into_iter()
                    .map(|(label, found_by)| {
                        (
                            label,
                            found_by == self.found_by,
                            cx.listener(
                                move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                                    page.set_found_by(found_by, cx)
                                },
                            ),
                        )
                    })
                    .collect(),
            ));

        let header = review::header(
            "Identify Card",
            format!("Recognizer · {}    /    Finder · {}", self.artwork_model_version, self.extractor_version),
            h_flex()
                .child(library)
                .child(review::options(self.queue_options).disabled(self.current.is_none()).on_click(cx.listener(
                    |p, _, _, cx| {
                        p.queue_options = !p.queue_options;
                        cx.notify();
                    },
                )))
                .child(
                    review::refresh(self.running.contains("refresh"))
                        .disabled(!self.can("refresh") || self.is_busy)
                        .on_click(Self::command(cx, "refresh")),
                ),
            window,
        );
        let index = self.current.as_ref().and_then(|item| self.queue.iter().position(|q| Rc::ptr_eq(q, item)));
        let position = review::QueuePosition { index, count: self.queue.len(), busy: self.is_busy };
        let tabs = ui::segmented(
            [("Full card", false), ("Artwork", true)]
                .into_iter()
                .map(|(label, art)| {
                    (
                        label,
                        self.artwork_only == art,
                        cx.listener(move |p, _, _, cx| {
                            p.artwork_only = art;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        );
        let bar = sync_ui::row()
            .flex_wrap()
            .flex_none()
            .child(position.navigation(
                None,
                |page, delta, cx| page.execute(if delta < 0 { "movePrevious" } else { "moveNext" }, cx),
                cx,
            ))
            .when(self.review_saved, |el| el.child(review::label("Saved")))
            .when_some(self.current.as_ref(), |el, item| el.child(recognition_badge(item.identity.as_ref())))
            .child(tabs);
        let path = match &self.selected_printing {
            Some(printing) => printing.art_path.clone().or_else(|| {
                self.selected
                    .as_ref()
                    .filter(|c| c.printing_id.as_ref() == Some(&printing.printing_id))
                    .and_then(|c| c.art_path.clone())
            }),
            None => self.selected.as_ref().and_then(|card| card.art_path.clone()),
        };
        let printing_label = self
            .selected_printing
            .as_ref()
            .map(|p| format!("Reference · {}", p.label))
            .unwrap_or_else(|| "Reference".into());
        let panel = |label: String, source: Option<ImageSource>, placeholder: &str| {
            let well = if let (true, Some(art)) = (self.artwork_only, source.as_ref()) {
                use deckino_core::recognition_crop as crop;
                let w = (crop::RIGHT - crop::LEFT) as f32;
                let h = (crop::BOTTOM - crop::TOP) as f32;
                div().flex().items_center().justify_center().child(
                    div().relative().w_full().aspect_ratio(w / h).overflow_hidden().rounded(px(9.)).child(
                        img(art.clone())
                            .absolute()
                            .w(relative(crop::CARD_WIDTH as f32 / w))
                            .h(relative(crop::CARD_HEIGHT as f32 / h))
                            .left(relative(-(crop::LEFT as f32) / w))
                            .top(relative(-(crop::TOP as f32) / h))
                            .object_fit(ObjectFit::Fill),
                    ),
                )
            } else {
                ui::image_well(source, placeholder)
            };
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(review::label(label).text_center())
                .child(well.flex_1().min_h_0())
        };
        let compare = review::desk()
            .p(px(12.))
            .child(panel(
                "Camera crop".into(),
                self.card_crop.clone().map(Into::into),
                if self.current.is_none() { "No photo to identify" } else { "Preparing card…" },
            ))
            .child(panel(
                printing_label,
                path.map(ImageSource::from),
                if self.selected.is_some() { "Reference unavailable" } else { "Choose a card to compare" },
            ));
        let columns = if window.viewport_size().width >= px(1400.) {
            6
        } else if window.viewport_size().width >= px(1170.) {
            4
        } else {
            3
        };
        let printing_rows = self.printings.len().div_ceil(columns);
        let changes_printing = self
            .current
            .as_ref()
            .and_then(|item| item.identity.as_ref())
            .and_then(|identity| identity.printing_id.as_deref())
            .zip(self.selected_printing.as_ref())
            .is_some_and(|(old, new)| !old.eq_ignore_ascii_case(&new.printing_id));
        let alternatives = self.has_printing_choice().then(|| {
            v_flex()
                .flex_none()
                .gap(px(6.))
                .child(
                    sync_ui::row().child(review::label(format!("{} artworks", n0(self.all_printings.len())))).child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.filter_input)
                                .small()
                                .cleanable(true)
                                .prefix(ui::icon(IconName::Search).small()),
                        ),
                    ),
                )
                .child(
                    div().w_full().h(px(118.)).child(
                        uniform_list(
                            "printings",
                            printing_rows,
                            cx.processor(move |page, range: Range<usize>, _, cx| {
                                range.map(|row| page.printing_row(row, columns, cx)).collect::<Vec<_>>()
                            }),
                        )
                        .track_scroll(&self.printing_scroll)
                        .size_full(),
                    ),
                )
        });
        let details = self.capture_details.clone();
        let stage = review::work().child(bar).child(compare).children(alternatives).child(
            h_flex()
                .gap(px(9.))
                .flex_none()
                .child(
                    ui::file_name_link(
                        self.current_file_name.clone(),
                        self.current.as_ref().map(|item| item.photo.image_path.clone()),
                    )
                    .text_size(px(12.))
                    .min_w_0()
                    .overflow_hidden(),
                )
                .child(ui::icon_button("capture-details", IconName::Info, details).small()),
        );

        // While the box has text, its results take the candidates' place: no scrolling past them to the search.
        let searching = !self.search_text.trim().is_empty();
        let tiles = self.choice_tiles(searching, cx);
        let empty = if searching && tiles.is_empty() {
            Some(if self.search_text.trim().encode_utf16().count() < 2 {
                "Type at least two characters."
            } else {
                "Try part of the name. Words can be in any order."
            })
        } else {
            None
        };
        let choices = v_flex()
            .child(
                sync_ui::row().flex_none().mb(px(9.)).child(sync_ui::heading("Card matches", 20.)).child(
                    ui::secondary_button("suggest-cards", "Suggest", Some(IconName::Sparkles))
                        .small()
                        .tooltip("Use the current artwork model (S)")
                        .disabled(!self.can("suggestCards"))
                        .on_click(Self::command(cx, "suggestCards")),
                ),
            )
            .flex_1()
            .min_h_0()
            .child(
                Input::new(&self.search_input)
                    .rounded(px(9.))
                    .cleanable(true)
                    .prefix(ui::icon(IconName::Search).small())
                    .mb(px(8.)),
            )
            .child(
                v_flex()
                    .id("choices")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(6.))
                    .pr(px(8.))
                    .child(eyebrow(if searching { "Search results" } else { "Model candidates" }))
                    .children(tiles)
                    .children(empty.map(|text| div().text_size(px(12.)).text_color(theme::text_muted()).child(text))),
            );

        let actions = v_flex()
            .flex_none()
            .gap(px(8.))
            .when_some(self.selected.as_ref(), |el, selected| el.child(review::label(selected.name.clone()).truncate()))
            .when(changes_printing, |el| {
                el.child(ui::dim("Changing the printing clears its set review.").text_color(theme::warning()))
            })
            .child(
                ui::primary_button(
                    "confirm",
                    if self.selected.is_some() && !self.can_confirm() && !self.is_busy && self.has_printing_choice() {
                        "Choose artwork to save"
                    } else {
                        "Confirm card & next"
                    },
                    Some(IconName::Check),
                )
                .w_full()
                .h(px(42.))
                .disabled(!self.can("confirm"))
                .on_click(Self::command(cx, "confirm")),
            )
            .child(h_flex().gap(px(6.)).children(
                [("skip", "Skip"), ("unreadable", "Unreadable"), ("notACard", "No card")].map(|(id, label)| {
                    ui::secondary_button(id, label, None)
                        .flex_1()
                        .disabled(!self.can(id))
                        .on_click(Self::command(cx, id))
                }),
            ));
        let side = review::inspector(window).child(choices).child(actions);
        const SHORTCUTS: &str = "Enter   Confirm card and continue     ·     S   Suggest cards\n← →   Browse     ·     1–9   Select a match     ·     Ctrl+F   Search";
        review::page("card-identification")
            .track_focus(&self.focus)
            .capture_any_mouse_down(cx.listener(|page, _: &MouseDownEvent, window, cx| page.focus.focus(window, cx)))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(header)
            .when(self.queue_options || self.current.is_none(), |el| el.child(options.child(found_by)))
            .child(if self.current.is_some() {
                review::workspace().child(stage).child(side)
            } else {
                review::workspace().items_center().justify_center().child(ui::empty_state(
                    IconName::Layers,
                    if self.is_busy {
                        "Loading the queue…"
                    } else if self.review_saved {
                        "No saved choices in this view"
                    } else {
                        "No cards pending"
                    },
                    Some(&self.status),
                ))
            })
            .child(review::footer(self.status.clone(), SHORTCUTS))
    }
}

fn eyebrow(text: &str) -> Div {
    div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text_dim()).child(text.to_uppercase())
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The skipped set compares paths ignoring case, as the C# OrdinalIgnoreCase set did.
fn skip_key(path: &Path) -> String {
    path.to_string_lossy().to_uppercase()
}

/// Unreviewed photos, after the labels "Check labels" flagged that are still as they were then.
fn scan_queue(
    store: &CameraAnnotationStore,
    report: Option<&identity_label_check::LabelCheckReport>,
    order: QueueOrder,
    found_by: FoundBy,
    target: Option<&Path>,
    review_saved: bool,
) -> Result<Vec<QueueItem>> {
    let mut flags = report.map_or_else(HashMap::new, |report| {
        report.open_flags(store.imports_root(), |path| store.try_load_identity(path))
    });
    let (photos, _) = store.scan_queue(|path, has_annotation| {
        let identity = store.try_load_identity(path);
        if !found_by.matches(identity.as_ref()) {
            return None;
        }
        let saved = identity.as_ref().is_some_and(|id| id.status != CardIdentityStatus::UNREVIEWED);
        let flagged = !flags.is_empty() && flags.contains_key(&skip_key(path));
        if target != Some(path) && saved != review_saved && !flagged {
            return None;
        }
        if !has_annotation && identity.as_ref().and_then(|i| i.predicted_corners.as_ref()).is_none() {
            return None;
        }
        Some(identity)
    })?;
    let mut queue: Vec<QueueItem> = photos
        .into_iter()
        .filter_map(|item| {
            let (photo, identity) = (item.photo, item.label);
            if photo.has_invalid_annotation {
                return None;
            }
            let (corners, source) = if photo.is_annotated {
                (item.corners?.to_vec(), "annotated corners")
            } else {
                (identity.as_ref()?.predicted_corners.clone()?, PHONE_CORNERS)
            };
            let flag = flags.remove(&skip_key(&photo.image_path));
            Some(QueueItem { photo, identity, corners, corner_source: source.to_string(), flag })
        })
        .collect();
    order_queue(&mut queue, order);
    Ok(queue)
}

/// The queue order, flagged labels first. Every reorder goes through here so the flags keep their place.
fn order_queue<T: std::borrow::Borrow<QueueItem>>(queue: &mut [T], order: QueueOrder) {
    order_by_queue_by(queue, |item: &T| &item.borrow().photo, order != QueueOrder::Oldest);
    if order == QueueOrder::Weakest {
        // Stable, so equal scores stay newest first; photos no phone guessed go last.
        queue.sort_by(|a, b| top_score(a.borrow()).total_cmp(&top_score(b.borrow())));
    }
    queue.sort_by_key(|item| item.borrow().flag.is_none());
}

fn top_score(item: &QueueItem) -> f64 {
    item.identity.as_ref().and_then(|identity| identity.candidates.first()).map_or(f64::INFINITY, |c| c.score)
}

// "Not a card" is a corner label too: without it the photo would wait in the Corner Annotator, or keep an annotation
// that tells extraction training a card is there.
fn save_no_card_annotation(store: &CameraAnnotationStore, photo: &CameraPhoto) -> Result<()> {
    let exists = photo.annotation_path.exists();
    let existing = if exists { store.try_load(&photo.annotation_path) } else { None };
    let annotation = CardAnnotation {
        dataset_version: existing.as_ref().map_or_else(|| "corners-v1".to_string(), |e| e.dataset_version.clone()),
        card_present: false,
        image_width: photo.image_width as i32,
        image_height: photo.image_height as i32,
        source_group: existing.as_ref().map_or_else(|| photo.source_group.clone(), |e| e.source_group.clone()),
        // existing?.CaptureCondition ?? photo.CaptureCondition: a saved annotation without one takes the batch's.
        capture_condition: existing
            .as_ref()
            .and_then(|e| e.capture_condition.clone())
            .or_else(|| photo.capture_condition.clone()),
        split: existing.as_ref().and_then(|e| e.split.clone()),
        ..CardAnnotation::new(file_name(&photo.image_path))
    };
    if exists {
        store.update_existing(&photo.image_path, &annotation)
    } else {
        store.save_new(&photo.image_path, &annotation)
    }
}

/// The card cut out of the photo along its corners; None when the photo was deleted by a sync, is unreadable, or the
/// corners are too degenerate to rectify (the candidates still show).
async fn crop_card(path: PathBuf, points: Vec<NormalizedPoint>) -> Option<image::RgbaImage> {
    rt::spawn(async move {
        tokio::task::spawn_blocking(move || {
            let photo = deckino_core::camera_annotation_store::decode_photo(&path)?.to_rgba8();
            CardGeometryService::create_perspective_preview(&photo, &points)
        })
        .await?
    })
    .await
    .ok()
}

fn describe(item: &QueueItem, corners: &Corners, suggestion: Option<&CardIdentitySuggestion>) -> String {
    let identity = item.identity.as_ref();
    let mut parts = vec![corners.source.clone()];
    if let Some(flag) = &item.flag {
        parts.insert(0, format!("title reads \"{}\", saved as {}", flag.read_name, flag.label_name));
    }
    if let Some(identity) = identity.filter(|identity| matches!(identity.source.as_str(), "phone" | "shared")) {
        let from = if identity.source == "shared" { "shared photo" } else { "phone" };
        // A lock goes without saying next to the method badge; a failure doesn't (the badge reads Embeddings).
        if identity.kind.as_deref() != Some("locked") {
            parts.push(format!("{from} could not identify it"));
        } else if identity.source == "shared" {
            parts.push(from.into());
        }
        match (identity.recognition_method.as_deref(), identity.title_text.as_deref()) {
            (Some(method @ ("ocr-top5" | "ocr-all")), Some(text)) => {
                parts.push(format!("by title \"{text}\" ({method})"))
            }
            (_, Some("")) => parts.push("title unreadable".into()),
            (_, Some(text)) => parts.push(format!("title read \"{text}\"")),
            _ => {}
        }
        if let Some(captured) = identity.captured_utc {
            parts.push(
                local_short_date_time(&captured.format("%Y %m %d %H %M %S").to_string())
                    .unwrap_or_else(|| captured.format("%Y-%m-%d %H:%M UTC").to_string()),
            );
        }
    }
    if let Some(version) = identity.and_then(|identity| identity.model_version.as_ref()) {
        parts.push(if suggestion.is_none() { version.clone() } else { format!("first guessed by {version}") });
    }
    if let Some(suggestion) = suggestion {
        parts.push(format!("showing {}", suggestion.model_version));
    }
    parts.join("  ·  ")
}

/// C#'s `ToLocalTime().ToString("g")`: Windows' short date and time for this user, DST included. `utc` is
/// "%Y %m %d %H %M %S". Win32, since chrono has no user locale formats.
fn local_short_date_time(utc: &str) -> Option<String> {
    // SYSTEMTIME: year, month, day of week, day, hour, minute, second, milliseconds.
    type SystemTime = [u16; 8];
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SystemTimeToTzSpecificLocalTime(
            time_zone: *const std::ffi::c_void,
            universal_time: *const SystemTime,
            local_time: *mut SystemTime,
        ) -> i32;
        fn GetDateFormatEx(
            locale: *const u16,
            flags: u32,
            date: *const SystemTime,
            format: *const u16,
            out: *mut u16,
            length: i32,
            calendar: *const u16,
        ) -> i32;
        fn GetTimeFormatEx(
            locale: *const u16,
            flags: u32,
            time: *const SystemTime,
            format: *const u16,
            out: *mut u16,
            length: i32,
        ) -> i32;
    }
    const DATE_SHORTDATE: u32 = 1;
    const TIME_NOSECONDS: u32 = 2;
    let parts: Vec<u16> = utc.split(' ').map(|part| part.parse::<u16>().ok()).collect::<Option<_>>()?;
    let [year, month, day, hour, minute, second] = parts[..] else {
        return None;
    };
    let universal: SystemTime = [year, month, 0, day, hour, minute, second, 0];
    let mut local: SystemTime = [0; 8];
    let (mut date, mut time) = ([0u16; 128], [0u16; 128]);
    let null = std::ptr::null();
    // SAFETY: Win32 calls with valid pointers; the buffers' lengths are passed with them.
    let (date_length, time_length) = unsafe {
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) == 0 {
            return None;
        }
        (
            GetDateFormatEx(null, DATE_SHORTDATE, &local, null, date.as_mut_ptr(), 128, null),
            GetTimeFormatEx(null, TIME_NOSECONDS, &local, null, time.as_mut_ptr(), 128),
        )
    };
    if date_length <= 0 || time_length <= 0 {
        return None;
    }
    // The lengths count the terminating null.
    Some(format!(
        "{} {}",
        String::from_utf16_lossy(&date[..date_length as usize - 1]),
        String::from_utf16_lossy(&time[..time_length as usize - 1])
    ))
}

fn same_id(left: &Option<String>, right: &Option<String>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        (left, right) => left == right,
    }
}

/// How the phone first found the card: the artwork model (Embeddings) or the printed title (OCR). Also on Set
/// Annotation.
pub(crate) fn recognition_badge(identity: Option<&CardIdentity>) -> AnyElement {
    // This is the original capture's method, independent of fresh Toolbox suggestions or corrections.
    let (label, color, explanation) = match identity.and_then(|identity| identity.recognition_method.as_deref()) {
        Some("embeddings") => (
            "Embeddings",
            theme::violet(),
            "Original capture: the artwork embedding model decided the result. This can include an unidentified card.",
        ),
        Some("ocr-top5") => (
            "OCR Top 5",
            theme::success(),
            "Original capture: the printed name matched one of the embedding model's top five candidates.",
        ),
        Some("ocr-all") => (
            "OCR All",
            theme::warning(),
            "Original capture: the printed name matched a card across the full card-name catalogue.",
        ),
        _ => ("Method unknown", theme::text_muted(), "This photo has no known capture recognition method recorded."),
    };
    h_flex()
        .id("capture-recognition-method")
        .flex_none()
        .h(px(30.))
        .px(px(12.))
        .rounded_full()
        .bg(color.opacity(0.18))
        .border_1()
        .border_color(color.opacity(0.5))
        .text_size(px(13.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(label)
        .tooltip(move |window, cx| Tooltip::new(explanation).build(window, cx))
        .into_any_element()
}
