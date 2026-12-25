//! Set Annotation: picks the exact printing (set) of photos already identified on Identify Card, among the printings
//! that share the card's artwork. Saves PrintingId and PrintingReviewedUtc in <photo>._identity.json, which syncs to
//! the bucket like every label; only those photos teach the set identifier. A card whose artwork is on one printing
//! only is set straight away. The set model's confidences show when this PC has one; without one the printing
//! Identify Card saved is preselected. The Suggest menu picks who ranks them: the capture's own printing, the set model,
//! or OCR of the collector line (deckino_core::collector_ocr); OCR without a match falls back to the model, and an
//! unsure model to OCR. "Can't tell" (PrintingUnreadableUtc) takes a photo whose symbol blur or glare hides out of
//! the queue without making it a label, and "Proxy" (PrintingProxyUtc) one that isn't a real printing. Largest card
//! first by default: the more pixels the card has in the photo, the more readable its set symbol.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono::Utc;
use deckino_core::camera_annotation::{CameraPhoto, CardIdentity, CardIdentityStatus, NormalizedPoint};
use deckino_core::camera_annotation_store::{CameraAnnotationStore, order_by_queue_by};
use deckino_core::card_catalogue_lookup::CataloguePrinting;
use deckino_core::card_geometry::CardGeometryService;
use deckino_core::collector_ocr;
use deckino_core::n0;
use deckino_core::services::Services;
use deckino_core::set_suggestions::SetSuggestion;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use crate::pages::card_identification::recognition_badge;
use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

const DISPLAY_NAME: &str = "Identify set";
const CROP_WIDTH: f32 = 340.;
const CROP_HEIGHT: f32 = 476.;
const MAX_ZOOM: f32 = 24.;
/// The set model's confidence it counts as sure (its evaluation's "confident" share); below it OCR may pick instead.
const CONFIDENT: f64 = 0.9;

pub fn entry(services: Arc<Services>, window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| SetAnnotationPage::new(services.clone(), window, cx));
    let (opened, left) = (page.clone(), page.clone());
    PageEntry {
        key: "setAnnotation",
        name: DISPLAY_NAME.into(),
        icon: IconName::LibraryBig,
        view: page.into(),
        opened: Some(Rc::new(move |window, cx| {
            opened.update(cx, |page, cx| {
                page.visible = true;
                page.focus.focus(window, cx);
                if page.queue.is_empty() {
                    page.refresh(cx);
                } else {
                    page.reload_model(cx);
                    // A photo shown while the page was hidden never asked the model.
                    if page.confidences.is_empty() && page.model.is_some() && !page.picked_by_hand {
                        page.show(page.current.clone(), cx);
                    }
                    if page.order == QueueOrder::Weakest {
                        page.score_queue(cx);
                    }
                }
            })
        })),
        // The worker holds torch and the model: free it for training on the other pages.
        left: Some(Rc::new(move |cx| {
            left.update(cx, |page, _| {
                page.visible = false;
                page.rescore = false;
                page.scoring_cancel.cancel();
            });
            let services = services.clone();
            let _ = rt::spawn(async move {
                services.set_suggestions.shutdown().await;
                Ok(())
            });
        })),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueOrder {
    /// The card's width in the photo, widest first: their set symbols are the readable ones.
    Largest,
    Newest,
    Oldest,
    /// The set model's confidence in its best guess, lowest first.
    Weakest,
}

/// Which identified photos the queue holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    ToDo,
    All,
    /// Only the photos already saved (a printing, "Can't tell" or "Proxy"): to check them again.
    Saved,
}

/// Who suggests the printing for the photo on screen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SuggestBy {
    /// The printing the photo came in with (the phone's, or Identify Card's).
    Capture,
    Model,
    /// The collector line's number and set code, read by OCR.
    Ocr,
}

impl SuggestBy {
    fn label(self) -> &'static str {
        match self {
            SuggestBy::Capture => "Use capture default",
            SuggestBy::Model => "Suggest via model",
            SuggestBy::Ocr => "Suggest via OCR",
        }
    }
}

/// What Set Annotation saves for a photo.
enum Label {
    Printing(String),
    CantTell,
    Proxy,
}

/// What OCR read on a photo's collector line, and how it matches the candidates.
struct OcrRead {
    text: String,
    /// Each candidate's match, 0-1 (collector_line_score / 3).
    scores: HashMap<String, f64>,
    /// The single best match, if one is.
    pick: Option<String>,
}

impl OcrRead {
    fn new(item: &QueueItem, text: String) -> Self {
        let scores: Vec<(String, f64)> = item
            .candidates
            .iter()
            .map(|candidate| {
                let score =
                    collector_ocr::collector_line_score(&text, &candidate.set_code, &candidate.collector_number);
                (candidate.printing_id.clone(), score)
            })
            .collect();
        let best = scores.iter().map(|(_, score)| *score).fold(0., f64::max);
        let mut winners = scores.iter().filter(|(_, score)| *score == best);
        let pick = match (winners.next(), winners.next()) {
            // A set code alone, or one digit off, is too weak to pick on.
            (Some((id, _)), None) if best >= 1. => Some(id.clone()),
            _ => None,
        };
        let scores = scores.into_iter().map(|(id, score)| (id, score / 3.)).collect();
        Self { text, scores, pick }
    }

    fn quoted(&self) -> String {
        format!("\"{}\"", self.text.chars().take(40).collect::<String>())
    }
}

struct QueueItem {
    photo: CameraPhoto,
    identity: CardIdentity,
    corners: Vec<NormalizedPoint>,
    /// The card's width in the photo (px): CardGeometryService::card_width.
    card_width: f64,
    /// The printings sharing the labelled printing's artwork, newest first; at least two.
    candidates: Vec<CataloguePrinting>,
}

/// What a refresh found.
struct Scan {
    queue: Vec<QueueItem>,
    /// Set straight away: their artwork is on one printing only.
    auto_set: usize,
    /// One printing of their art too, but another workspace operation held the lease: the next refresh sets them.
    auto_waiting: usize,
    /// Identified, but without drawn corners (Corner Annotator) or a picked printing (Identify Card).
    not_ready: usize,
    /// Their printing isn't a paper printing in the catalogue: nothing to save it as.
    unknown_printing: usize,
    /// This PC's set model (current-set.json), read with the scan: never from render.
    model: Option<String>,
}

struct SetAnnotationPage {
    search: Entity<InputState>,
    _search_subscription: Subscription,
    reset_search: bool,
    detail: usize,
    crop_width: f32,
    services: Arc<Services>,
    focus: FocusHandle,
    queue: Vec<Rc<QueueItem>>,
    current: Option<Rc<QueueItem>>,
    crop: Option<Arc<RenderImage>>,
    crop_failed: bool,
    /// The mouse wheel zooms the photo around the pointer: how far, and the zoomed image's top-left offset (px).
    zoom: f32,
    zoom_offset: Point<f32>,
    /// Where the photo well was last drawn: the pointer's place in it.
    crop_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// A right-button drag moves the zoomed photo: where the pointer was at the last move.
    pan_from: Option<Point<Pixels>>,
    selected: Option<String>,
    /// The model's confidence (or the OCR's match, 0-1) per printing for the photo on screen.
    confidences: HashMap<String, f64>,
    scores_from_ocr: bool,
    suggest_by: SuggestBy,
    /// Who suggested the printing on screen, and what OCR read: the info bar's last line.
    suggestion_note: String,
    /// The model's confidence in its best guess per photo: the Weakest order.
    top_confidence: HashMap<PathBuf, f64>,
    picked_by_hand: bool,
    generation: u64,
    skipped: HashSet<PathBuf>,
    benchmark: bool,
    shown: Shown,
    order: QueueOrder,
    status: String,
    is_busy: bool,
    /// Weakest first is asking the model about the queue; saving goes on meanwhile.
    scoring: bool,
    /// Stops the scoring when the page is left or the library changes.
    scoring_cancel: CancellationToken,
    /// score_queue was asked for while a job ran.
    rescore: bool,
    /// On screen: the set worker is only asked while it is.
    visible: bool,
    model: Option<String>,
}

impl SetAnnotationPage {
    fn new(services: Arc<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter by set, code or number").clean_on_escape());
        let subscription = cx.subscribe_in(&search, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            search,
            _search_subscription: subscription,
            reset_search: false,
            detail: 0,
            crop_width: CROP_WIDTH,
            services,
            focus: cx.focus_handle(),
            queue: Vec::new(),
            current: None,
            crop: None,
            crop_failed: false,
            zoom: 1.,
            zoom_offset: point(0., 0.),
            crop_bounds: Rc::new(Cell::new(Bounds::default())),
            pan_from: None,
            selected: None,
            confidences: HashMap::new(),
            scores_from_ocr: false,
            suggest_by: SuggestBy::Model,
            suggestion_note: String::new(),
            top_confidence: HashMap::new(),
            picked_by_hand: false,
            generation: 0,
            skipped: HashSet::new(),
            benchmark: false,
            shown: Shown::ToDo,
            order: QueueOrder::Largest,
            status: "Refresh the queue to begin.".into(),
            is_busy: false,
            model: None,
            scoring: false,
            scoring_cancel: CancellationToken::new(),
            rescore: false,
            visible: false,
        }
    }

    fn model(&self) -> Option<String> {
        self.model.clone()
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.status = "Loading the identified photos…".into();
        cx.notify();
        let services = self.services.clone();
        let (benchmark, shown) = (self.benchmark, self.shown);
        let scan = rt::spawn(async move { scan(&services, benchmark, shown).await });
        cx.spawn(async move |this, cx| {
            let result = scan.await;
            let _ = this.update(cx, |page, cx| {
                page.is_busy = false;
                match result {
                    Ok(scan) => {
                        page.set_model(scan.model);
                        page.queue = scan.queue.into_iter().map(Rc::new).collect();
                        page.sort();
                        let first = page.queue.iter().find(|item| !page.skipped.contains(&item.photo.image_path));
                        page.show(first.or(page.queue.first()).cloned(), cx);
                        let mut notes = vec![match page.shown {
                            Shown::Saved if page.queue.len() == 1 => "1 saved photo to check again".to_owned(),
                            Shown::Saved => format!("{} saved photos to check again", n0(page.queue.len())),
                            _ if page.queue.len() == 1 => "1 photo in queue".to_owned(),
                            _ => format!("{} photos in queue", n0(page.queue.len())),
                        }];
                        if scan.auto_set > 0 {
                            notes.push(format!("{} saved automatically from unique artwork", n0(scan.auto_set)));
                        }
                        if scan.auto_waiting > 0 {
                            notes.push(format!(
                                "{} with one printing of their art wait for the running operation",
                                n0(scan.auto_waiting)
                            ));
                        }
                        if scan.unknown_printing > 0 {
                            notes.push(format!(
                                "{} have a printing the catalogue doesn't list on paper: pick another on Identify Card",
                                n0(scan.unknown_printing)
                            ));
                        }
                        if scan.not_ready > 0 {
                            notes.push(format!("{} need corners or card details", n0(scan.not_ready)));
                        }
                        page.status = format!("{}.", notes.join("; "));
                        if page.order == QueueOrder::Weakest {
                            page.score_queue(cx);
                        }
                    }
                    Err(error) => {
                        page.status = format!("Could not load the photos: {error:#}");
                        events::report_error(cx, &page.services.log, "setAnnotation.refresh", &error);
                        page.show(None, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sort(&mut self) {
        order_by_queue_by(&mut self.queue, |item| &item.photo, self.order != QueueOrder::Oldest);
        if self.order == QueueOrder::Largest {
            // Stable: newest first among equals.
            self.queue.sort_by(|a, b| b.card_width.total_cmp(&a.card_width));
        }
        if self.order == QueueOrder::Weakest {
            // Stable: unscored photos last, newest first among equals.
            let scores = &self.top_confidence;
            self.queue.sort_by(|a, b| {
                let score = |item: &Rc<QueueItem>| scores.get(&item.photo.image_path).copied().unwrap_or(f64::INFINITY);
                score(a).total_cmp(&score(b))
            });
        }
    }

    fn set_order(&mut self, order: QueueOrder, cx: &mut Context<Self>) {
        if self.order == order {
            return;
        }
        if order == QueueOrder::Weakest && self.model().is_none() {
            self.status =
                "Weakest first needs a set model: train one on Set Identifier or pull one on Model Sync.".into();
            cx.notify();
            return;
        }
        self.order = order;
        self.sort();
        cx.notify();
        if order == QueueOrder::Weakest {
            self.score_queue(cx);
        }
    }

    /// Asks the set model about every photo not scored yet, then puts the weakest first.
    fn score_queue(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<Rc<QueueItem>> = self
            .queue
            .iter()
            .filter(|item| !self.top_confidence.contains_key(&item.photo.image_path))
            .cloned()
            .collect();
        if !self.visible {
            return;
        }
        if self.scoring {
            // A stopped job may still be finishing its last photo: it scores again when it ends.
            self.rescore = true;
            return;
        }
        if pending.is_empty() {
            return;
        }
        self.scoring = true;
        self.scoring_cancel = CancellationToken::new();
        let cancel = self.scoring_cancel.clone();
        let started_on = self.generation;
        let requests: Vec<(PathBuf, Vec<NormalizedPoint>, Vec<String>)> = pending
            .iter()
            .map(|item| (item.photo.image_path.clone(), item.corners.clone(), candidate_ids(item)))
            .collect();
        let total = requests.len();
        let services = self.services.clone();
        let (tx, mut scored) = rt::channel::<(PathBuf, Option<f64>)>();
        let job_cancel = cancel.clone();
        let job = rt::spawn(async move {
            for (path, corners, ids) in requests {
                if job_cancel.is_cancelled() {
                    break;
                }
                let top = match services.set_suggestions.suggest(&path, &corners, &ids).await {
                    Ok(suggestion) => suggestion.candidates.first().map(|candidate| candidate.confidence),
                    Err(_) => None,
                };
                let _ = tx.unbounded_send((path, top));
            }
            anyhow::Ok(())
        });
        cx.spawn(async move |this, cx| {
            use futures::StreamExt;
            let (mut done, mut failed) = (0, 0);
            while let Some((path, top)) = scored.next().await {
                done += 1;
                failed += usize::from(top.is_none());
                let alive = this.update(cx, |page, cx| {
                    // A stopped job's late answers may be another model's: the next job asks again.
                    if !cancel.is_cancelled() {
                        page.top_confidence.insert(path, top.unwrap_or(f64::INFINITY));
                    }
                    page.status = format!("Scoring the photos with the set model: {} of {}…", n0(done), n0(total));
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
            let result = job.await;
            let _ = this.update(cx, |page, cx| {
                page.scoring = false;
                page.status = match result {
                    Ok(()) if cancel.is_cancelled() => "Scoring paused: it goes on when you come back.".into(),
                    Ok(()) if failed > 0 => {
                        format!(
                            "Weakest guesses first; the set model could not rank {} photos (they're last).",
                            n0(failed)
                        )
                    }
                    Ok(()) => "Weakest guesses first.".into(),
                    Err(error) => format!("Scoring stopped: {error:#}"),
                };
                let again = std::mem::take(&mut page.rescore) || !cancel.is_cancelled();
                if page.order == QueueOrder::Weakest && again {
                    page.sort();
                    // Only when nobody moved on or picked meanwhile: a photo being annotated stays on screen.
                    if page.generation == started_on && !page.picked_by_hand {
                        let first = page.queue.first().cloned();
                        page.show(first, cx);
                    }
                    // Photos a refresh added while this ran.
                    page.score_queue(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_library(&mut self, benchmark: bool, shown: Shown, cx: &mut Context<Self>) {
        if self.is_busy || (benchmark, shown) == (self.benchmark, self.shown) {
            return;
        }
        (self.benchmark, self.shown) = (benchmark, shown);
        self.scoring_cancel.cancel();
        self.queue.clear();
        self.skipped.clear();
        self.show(None, cx);
        self.refresh(cx);
    }

    /// Another model's confidences don't order this one's queue.
    fn set_model(&mut self, model: Option<String>) {
        if self.model != model {
            // The running job's answers are the old model's.
            self.scoring_cancel.cancel();
            self.top_confidence.clear();
            self.model = model;
        }
    }

    /// A set model trained or pulled while the queue was loaded.
    fn reload_model(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let model = rt::spawn(async move { Ok(services.set_suggestions.current_model()) });
        cx.spawn(async move |this, cx| {
            let Ok(model) = model.await else { return };
            let _ = this.update(cx, |page, cx| {
                if page.model != model {
                    page.set_model(model);
                    page.show(page.current.clone(), cx);
                    if page.order == QueueOrder::Weakest {
                        page.score_queue(cx);
                    }
                }
            });
        })
        .detach();
    }

    fn show(&mut self, item: Option<Rc<QueueItem>>, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        images::release(self.crop.take(), cx);
        self.crop_failed = false;
        (self.zoom, self.zoom_offset) = (1., point(0., 0.));
        self.confidences.clear();
        self.scores_from_ocr = false;
        self.picked_by_hand = false;
        self.reset_search = true;
        self.current = item.clone();
        let Some(item) = item else {
            self.selected = None;
            cx.notify();
            return;
        };
        self.suggestion_note = match (self.suggest_by, self.model()) {
            (SuggestBy::Capture, _) => "The capture's printing is preselected".into(),
            (SuggestBy::Ocr, _) => "Reading the collector line…".into(),
            (SuggestBy::Model, Some(model)) => format!("Checking set · {model}"),
            (SuggestBy::Model, None) => "No set model yet: OCR only".into(),
        };
        // Until a suggester answers: the printing saved on Identify Card.
        self.selected = item
            .identity
            .printing_id
            .clone()
            .filter(|id| item.candidates.iter().any(|candidate| candidate.printing_id.eq_ignore_ascii_case(id)))
            .or_else(|| item.candidates.first().map(|candidate| candidate.printing_id.clone()));
        cx.notify();

        let (path, corners) = (item.photo.image_path.clone(), item.corners.clone());
        // Both suggesters read the collector line: each one rescues the other.
        let suggesting = self.suggest_by != SuggestBy::Capture;
        let crop = rt::spawn(async move {
            tokio::task::spawn_blocking(move || {
                let photo = deckino_core::camera_annotation_store::decode_photo(&path)?.to_rgba8();
                let preview = CardGeometryService::create_full_perspective_crop(&photo, &corners, 2400)?;
                anyhow::Ok((preview, photo, corners))
            })
            .await?
        });
        let suggestion = self.model().filter(|_| self.visible && suggesting).map(|_| {
            let services = self.services.clone();
            let (path, corners, ids) = (item.photo.image_path.clone(), item.corners.clone(), candidate_ids(&item));
            rt::spawn(async move { services.set_suggestions.suggest(&path, &corners, &ids).await })
        });
        cx.spawn(async move |this, cx| {
            // Show the photo even while the OCR engine is warming up.
            let (preview, photo, corners) = match crop.await {
                Ok(result) => result,
                Err(error) => {
                    let _ = this.update(cx, |page, cx| {
                        if page.generation == generation {
                            page.crop_failed = true;
                            page.status = format!("Could not load photo · {error:#}");
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            if !matches!(
                this.update(cx, |page, cx| {
                    if page.generation != generation {
                        return false;
                    }
                    page.crop = Some(images::from_rgba(preview));
                    cx.notify();
                    true
                }),
                Ok(true)
            ) {
                return;
            }
            let read = if suggesting {
                Some(
                    rt::spawn(async move {
                        tokio::task::spawn_blocking(move || collector_ocr::read_collector_line(&photo, &corners))
                            .await?
                    })
                    .await,
                )
            } else {
                None
            };
            let ocr = match read {
                Some(Ok(text)) => Some(OcrRead::new(&item, text)),
                Some(Err(error)) => {
                    let _ = this.update(cx, |page, cx| {
                        if page.generation == generation {
                            page.status = format!("Could not read collector number · {error:#}");
                            cx.notify();
                        }
                    });
                    None
                }
                None => None,
            };
            let ask_model = this.update(cx, |page, cx| {
                if page.generation != generation {
                    return false;
                }
                cx.notify();
                match (page.suggest_by, &ocr) {
                    (SuggestBy::Capture, _) => false,
                    (SuggestBy::Ocr, Some(read)) if read.pick.is_some() => {
                        page.scores_from_ocr = true;
                        page.apply(
                            &item,
                            read.scores.clone(),
                            read.pick.clone(),
                            format!("OCR read {}", read.quoted()),
                        );
                        false
                    }
                    _ => true,
                }
            });
            if !matches!(ask_model, Ok(true)) {
                return;
            }
            let model = match suggestion {
                Some(suggestion) => Some(suggestion.await),
                None => None,
            };
            let _ = this.update(cx, |page, cx| {
                if page.generation == generation {
                    page.fall_back(&item, ocr, model);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// After OCR found no single printing (Suggest via OCR), or with the model's answer (Suggest via model): the
    /// model's guess unless it is unsure and OCR names one printing.
    fn fall_back(&mut self, item: &QueueItem, ocr: Option<OcrRead>, model: Option<Result<SetSuggestion>>) {
        let top = match &model {
            Some(Ok(suggestion)) => suggestion.candidates.first().map(|best| best.confidence),
            _ => None,
        };
        if let Some(top) = top {
            self.top_confidence.insert(item.photo.image_path.clone(), top);
        }
        let read =
            ocr.as_ref().map_or_else(|| "OCR read nothing".to_string(), |read| format!("OCR read {}", read.quoted()));
        let ocr_pick = ocr.filter(|read| read.pick.is_some());
        match (self.suggest_by, model, ocr_pick) {
            (SuggestBy::Ocr, Some(Ok(suggestion)), _) => {
                let note = format!("{read}, no match: the set model's guess");
                self.apply_suggestion(item, suggestion, note)
            }
            (SuggestBy::Model, Some(Ok(suggestion)), _) if top.is_some_and(|top| top >= CONFIDENT) => {
                let note = format!("Set model {}", suggestion.model_version);
                self.apply_suggestion(item, suggestion, note)
            }
            (SuggestBy::Model, _, Some(read)) => {
                let unsure = top.map_or_else(
                    || "No set model answer".to_string(),
                    |top| {
                        if top < CONFIDENT && top * 100. >= CONFIDENT * 100. - 0.005 {
                            "Set model unsure (<90%)".into()
                        } else {
                            format!("Set model unsure ({:.2}%)", top * 100.)
                        }
                    },
                );
                let note = format!("{unsure}: OCR read {}", read.quoted());
                self.scores_from_ocr = true;
                self.apply(item, read.scores, read.pick, note)
            }
            (SuggestBy::Model, Some(Ok(suggestion)), None) => {
                let note = format!("Set model unsure; {read}, no match");
                self.apply_suggestion(item, suggestion, note)
            }
            (_, Some(Err(error)), _) => {
                self.status = format!("The set model could not rank this photo: {error:#}");
                self.suggestion_note = format!("{read}, no match");
            }
            (_, _, _) => self.suggestion_note = format!("{read}, no match"),
        }
    }

    fn apply_suggestion(&mut self, item: &QueueItem, suggestion: SetSuggestion, note: String) {
        let confidences = suggestion
            .candidates
            .iter()
            .map(|candidate| (candidate.printing_id.clone(), candidate.confidence))
            .collect();
        let best = suggestion.candidates.first().map(|best| best.printing_id.clone());
        self.scores_from_ocr = false;
        self.apply(item, confidences, best, note);
    }

    /// Shows a suggester's confidences and preselects its pick, unless someone picked by hand or the printing was
    /// already reviewed.
    fn apply(&mut self, item: &QueueItem, confidences: HashMap<String, f64>, pick: Option<String>, note: String) {
        self.confidences = confidences;
        if let Some(pick) = pick
            && !self.picked_by_hand
            && item.identity.printing_reviewed_utc.is_none()
        {
            self.selected = item
                .candidates
                .iter()
                .find(|candidate| candidate.printing_id.eq_ignore_ascii_case(&pick))
                .map(|candidate| candidate.printing_id.clone());
        }
        self.suggestion_note = note;
    }

    fn set_suggest_by(&mut self, suggest_by: SuggestBy, cx: &mut Context<Self>) {
        if self.suggest_by != suggest_by {
            self.suggest_by = suggest_by;
            self.show(self.current.clone(), cx);
        }
    }

    /// Zooms the photo in or out around the pointer, keeping the point under it in place.
    fn zoom_at(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if self.crop.is_none() {
            return;
        }
        let lines = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 40.,
        };
        let zoom = (self.zoom * 1.3f32.powf(lines)).clamp(1., MAX_ZOOM);
        let origin = self.crop_bounds.get().origin;
        let pointer = point(f32::from(event.position.x - origin.x), f32::from(event.position.y - origin.y));
        let scale = zoom / self.zoom;
        let place = |offset: f32, at: f32, size: f32| ((offset + at) * scale - at).clamp(0., size * (zoom - 1.));
        self.zoom_offset = point(
            place(self.zoom_offset.x, pointer.x, self.crop_width),
            place(self.zoom_offset.y, pointer.y, self.crop_width * CROP_HEIGHT / CROP_WIDTH),
        );
        self.zoom = zoom;
        cx.stop_propagation();
        cx.notify();
    }

    /// Right-button drag: the photo follows the pointer, within its edges.
    fn pan_to(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(from) = self.pan_from.filter(|_| event.pressed_button == Some(MouseButton::Right)) else {
            self.pan_from = None;
            return;
        };
        let (dx, dy) = (f32::from(event.position.x - from.x), f32::from(event.position.y - from.y));
        self.pan_from = Some(event.position);
        let zoom = self.zoom;
        let clamp = |value: f32, size: f32| value.clamp(0., size * (zoom - 1.));
        self.zoom_offset = point(
            clamp(self.zoom_offset.x - dx, self.crop_width),
            clamp(self.zoom_offset.y - dy, self.crop_width * CROP_HEIGHT / CROP_WIDTH),
        );
        cx.notify();
    }

    fn pick(&mut self, printing_id: String, cx: &mut Context<Self>) {
        self.selected = Some(printing_id);
        self.picked_by_hand = true;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        if let Some(printing_id) = self.selected.clone() {
            let query = self.search.read(cx).value().trim().to_lowercase();
            if !self.current.as_ref().is_some_and(|item| {
                item.candidates
                    .iter()
                    .any(|p| p.printing_id.eq_ignore_ascii_case(&printing_id) && matches_printing(p, &query))
            }) {
                return;
            }
            self.write_label(Label::Printing(printing_id), cx);
        }
    }

    /// The photo doesn't show its printing: out of the queue, and no set label to train on.
    fn cant_tell(&mut self, cx: &mut Context<Self>) {
        self.write_label(Label::CantTell, cx);
    }

    /// Not a real printing: out of the queue like "Can't tell", and no set label to train on.
    fn proxy(&mut self, cx: &mut Context<Self>) {
        self.write_label(Label::Proxy, cx);
    }

    /// Saves the picked printing, or marks the photo "Can't tell" or "Proxy".
    fn write_label(&mut self, label: Label, cx: &mut Context<Self>) {
        let Some(item) = self.current.clone() else { return };
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        cx.notify();
        let (expected, expected_printing) = (item.identity.oracle_id.clone(), item.identity.printing_id.clone());
        let store = self.services.store_for(&item.photo.image_path).clone();
        let coordinator = self.services.coordinator.clone();
        let path = item.photo.image_path.clone();
        let saved = match &label {
            Label::Printing(_) => "Saved.",
            Label::CantTell => "Marked \"Can't tell\".",
            Label::Proxy => "Marked \"Proxy\".",
        };
        let write = rt::spawn(async move {
            let _operation = coordinator.acquire("save card identity")?;
            tokio::task::spawn_blocking(move || {
                // The label on disk, not the one the queue read: Identify Card may have changed it since.
                let current = store.try_load_identity(&path).filter(|current| {
                    current.oracle_id == expected && current.printing_id == expected_printing
                });
                let Some(current) = current else {
                    bail!("The photo's card or printing changed on Identify Card since the queue loaded: refresh the queue.");
                };
                let now = Some(Utc::now());
                let marked = CardIdentity {
                    printing_reviewed_utc: None,
                    printing_unreadable_utc: None,
                    printing_proxy_utc: None,
                    ..current
                };
                let identity = match label {
                    Label::Printing(printing_id) => {
                        CardIdentity { printing_id: Some(printing_id), printing_reviewed_utc: now, ..marked }
                    }
                    Label::CantTell => CardIdentity { printing_unreadable_utc: now, ..marked },
                    Label::Proxy => CardIdentity { printing_proxy_utc: now, ..marked },
                };
                store.save_identity(&path, &identity)
            })
            .await?
        });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            let _ = this.update(cx, |page, cx| {
                page.is_busy = false;
                match result {
                    Ok(()) => {
                        // Moved on while it saved: stay on that photo and its pick.
                        let on_saved = page.current.as_ref().is_some_and(|current| Rc::ptr_eq(current, &item));
                        let next = page.neighbour(&item, 1);
                        page.queue.retain(|other| !Rc::ptr_eq(other, &item));
                        page.status = format!("{saved} {} photos left.", n0(page.queue.len()));
                        if on_saved {
                            page.show(next, cx);
                        }
                    }
                    Err(error) => {
                        page.status = format!("Could not save the printing: {error:#}");
                        events::report_error(cx, &page.services.log, "setAnnotation.save", &error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn neighbour(&self, item: &Rc<QueueItem>, offset: isize) -> Option<Rc<QueueItem>> {
        let index = self.queue.iter().position(|other| Rc::ptr_eq(other, item))? as isize + offset;
        let next = self.queue.get(usize::try_from(index).ok()?).cloned();
        // Past the end after a save: the one before.
        next.or_else(|| (offset > 0).then(|| self.queue.get((index - 2).max(0) as usize).cloned()).flatten())
            .filter(|next| !Rc::ptr_eq(next, item))
    }

    fn move_by(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(current) = self.current.clone() else { return };
        if offset > 0 {
            self.skipped.insert(current.photo.image_path.clone());
        }
        let index = self.queue.iter().position(|other| Rc::ptr_eq(other, &current)).unwrap_or(0) as isize + offset;
        if let Some(next) = usize::try_from(index).ok().and_then(|index| self.queue.get(index)).cloned() {
            self.show(Some(next), cx);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.read(cx).focus_handle(cx).is_focused(window) {
            if event.keystroke.key == "escape" {
                self.focus.focus(window, cx);
            }
            return;
        }
        if !self.focus.is_focused(window) || event.is_held {
            return;
        }
        let key = event.keystroke.key.as_str();
        match key {
            "enter" => self.save(cx),
            "x" => self.cant_tell(cx),
            "p" => self.proxy(cx),
            "right" => self.move_by(1, cx),
            "left" => self.move_by(-1, cx),
            digit if digit.len() == 1 && ("1"..="9").contains(&digit) => {
                let index = digit.parse::<usize>().unwrap_or(1) - 1;
                let query = self.search.read(cx).value().trim().to_lowercase();
                let Some(printing) =
                    self.current.as_ref().and_then(|item| matching_printings(item, &query).get(index).copied())
                else {
                    return;
                };
                let id = printing.printing_id.clone();
                self.pick(id, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn score_for(&self, printing: &CataloguePrinting) -> Option<f64> {
        self.confidences.iter().find(|(id, _)| id.eq_ignore_ascii_case(&printing.printing_id)).map(|(_, score)| *score)
    }

    fn candidate_tile(
        &self,
        index: usize,
        printing: &CataloguePrinting,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&printing.printing_id));
        let confidence = self.score_for(printing);
        let saved = self.current.as_ref().and_then(|item| item.identity.printing_id.as_deref());
        let saved = saved.is_some_and(|id| id.eq_ignore_ascii_case(&printing.printing_id));
        // The pick saved earlier (Re-check saved, All): to compare with what the model suggests now.
        let reviewed = saved && self.current.as_ref().is_some_and(|item| item.identity.printing_reviewed_utc.is_some());
        let id = printing.printing_id.clone();
        v_flex()
            .id(("set-candidate", index))
            .w(px(if compact { 142. } else { 168. }))
            .gap(px(4.))
            .p(px(4.))
            .rounded(px(10.))
            .border_2()
            .cursor_pointer()
            .map(|el| {
                if selected {
                    el.border_color(theme::violet()).bg(theme::tint_strong())
                } else {
                    el.border_color(transparent_black()).hover(|el| el.bg(theme::color_alpha(0xFFFFFF0F)))
                }
            })
            .on_click(cx.listener(move |page, _, _, cx| page.pick(id.clone(), cx)))
            .child(
                ui::image_well(printing.art_path.clone().map(ImageSource::from), &printing.set_code.to_uppercase())
                    .h(px(if compact { 180. } else { 224. }))
                    .when(reviewed, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top(px(8.))
                                .left(px(8.))
                                .child(ui::status_pill(ui::Tone::Success, "Saved")),
                        )
                    }),
            )
            // Scryfall's set symbol, big: printings of one artwork often differ only there.
            .child(
                h_flex()
                    .h(px(if compact { 48. } else { 72. }))
                    .justify_center()
                    .items_center()
                    .rounded(px(10.))
                    .bg(theme::color_alpha(0x00000059))
                    .map(|el| match &printing.symbol_path {
                        Some(path) => el.child(
                            svg()
                                .external_path(path.to_string_lossy().into_owned())
                                .size(px(if compact { 36. } else { 56. }))
                                .text_color(theme::text()),
                        ),
                        None => el.child(ui::dim("Symbol missing")),
                    }),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(printing.set_name.clone().unwrap_or_else(|| printing.set_code.to_uppercase())),
            )
            .child(
                h_flex()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div().font_family(theme::MONO_FONT).text_size(px(11.)).text_color(theme::text_muted()).child(
                            format!(
                                "{}{} · #{}",
                                if index < 9 { format!("{} · ", index + 1) } else { String::new() },
                                printing.set_code.to_uppercase(),
                                printing.collector_number
                            ),
                        ),
                    )
                    .child(div().text_size(px(11.)).text_color(theme::text_dim()).child(match confidence {
                        Some(confidence) if (CONFIDENT - 0.005..CONFIDENT).contains(&confidence) => {
                            format!("<{:.0}%", CONFIDENT * 100.)
                        }
                        Some(confidence) => format!("{:.0}%", confidence * 100.),
                        None if saved => "saved".into(),
                        None => String::new(),
                    })),
            )
            .into_any_element()
    }
}

/// The identified photos with drawn corners, each with the printings that share its artwork. Photos whose artwork has
/// one printing get it saved straight away (under the workspace lease, like every label save).
async fn scan(services: &Arc<Services>, benchmark: bool, shown: Shown) -> Result<Scan> {
    let lookup = &services.card_catalogue_lookup;
    if !lookup.has_all_printings()? {
        bail!("Every paper printing isn't on this PC yet: run Scryfall Sync first.");
    }
    let store: Arc<CameraAnnotationStore> = services.photo_store(benchmark).clone();
    let photos = tokio::task::spawn_blocking(
        move || -> Result<Vec<(CameraPhoto, CardIdentity, Option<Vec<NormalizedPoint>>)>> {
            let (photos, _) = store.scan_photos()?;
            Ok(photos
                .into_iter()
                .filter_map(|photo| {
                    let identity = store.try_load_identity(&photo.image_path)?;
                    let labelled = (identity.status == CardIdentityStatus::CONFIRMED
                        || identity.status == CardIdentityStatus::CORRECTED)
                        && identity.oracle_id.is_some();
                    let done = identity.printing_reviewed_utc.is_some()
                        || identity.printing_unreadable_utc.is_some()
                        || identity.printing_proxy_utc.is_some();
                    let wanted = match shown {
                        Shown::ToDo => !done,
                        Shown::All => true,
                        Shown::Saved => done,
                    };
                    if !labelled || !wanted {
                        return None;
                    }
                    let annotation = photo.is_annotated.then(|| store.try_load(&photo.annotation_path)).flatten();
                    let corners = annotation
                        .filter(|annotation| annotation.card_present)
                        .map(|annotation| annotation.points().into_iter().flatten().collect::<Vec<_>>())
                        .filter(|corners| corners.len() == 4);
                    Some((photo, identity, corners))
                })
                .collect())
        },
    )
    .await??;

    let (mut queue, mut single, mut not_ready, mut unknown_printing) = (Vec::new(), Vec::new(), 0, 0);
    for (photo, identity, corners) in photos {
        let Some(printing_id) = identity.printing_id.clone() else {
            not_ready += 1;
            continue;
        };
        let mut candidates = lookup.shared_art_printings(&printing_id).await?;
        // A printing the catalogue doesn't know (or no longer lists on paper, or Art Series): nothing to save it as.
        if !candidates.iter().any(|candidate| candidate.printing_id.eq_ignore_ascii_case(&printing_id)) {
            unknown_printing += 1;
            continue;
        }
        match (candidates.len(), corners) {
            (1, _) if identity.printing_reviewed_utc.is_none() => {
                single.push((photo, identity, candidates.remove(0).printing_id))
            }
            (1, _) => {}
            (_, Some(corners)) => {
                let card_width = CardGeometryService::card_width(photo.image_width, photo.image_height, &corners);
                queue.push(QueueItem { photo, identity, corners, card_width, candidates })
            }
            (_, None) => not_ready += 1,
        }
    }
    let model = services.set_suggestions.current_model();
    let auto_set = single.len();
    if auto_set == 0 {
        return Ok(Scan { queue, auto_set, auto_waiting: 0, not_ready, unknown_printing, model });
    }
    // Another workspace operation (a sync, a training run) holds the lease: these wait for the next refresh.
    let Ok(_lease) = services.coordinator.acquire("save card identity") else {
        return Ok(Scan { queue, auto_set: 0, auto_waiting: auto_set, not_ready, unknown_printing, model });
    };
    let services = services.clone();
    let auto_set = tokio::task::spawn_blocking(move || -> Result<usize> {
        let mut saved = 0;
        for (photo, identity, printing_id) in single {
            let store = services.store_for(&photo.image_path);
            // Under the lease, the label on disk: Identify Card may have saved this photo since the scan read it.
            let Some(current) = store.try_load_identity(&photo.image_path).filter(|current| {
                current.oracle_id == identity.oracle_id
                    && current.printing_id == identity.printing_id
                    && current.printing_reviewed_utc.is_none()
            }) else {
                continue;
            };
            let identity =
                CardIdentity { printing_id: Some(printing_id), printing_reviewed_utc: Some(Utc::now()), ..current };
            store.save_identity(&photo.image_path, &identity)?;
            saved += 1;
        }
        Ok(saved)
    })
    .await??;
    Ok(Scan { queue, auto_set, auto_waiting: 0, not_ready, unknown_printing, model })
}

fn candidate_ids(item: &QueueItem) -> Vec<String> {
    item.candidates.iter().map(|candidate| candidate.printing_id.clone()).collect()
}

impl Render for SetAnnotationPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reset_search) {
            self.search.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let compact = window.viewport_size().height < px(800.) || window.viewport_size().width < px(1250.);
        let width = if compact { 210. } else { CROP_WIDTH };
        if self.crop_width != width {
            let scale = width / self.crop_width;
            self.zoom_offset = point(self.zoom_offset.x * scale, self.zoom_offset.y * scale);
            self.crop_width = width;
        }
        let height = width * CROP_HEIGHT / CROP_WIDTH;
        let (benchmark, shown) = (self.benchmark, self.shown);
        let segmented = |choices: Vec<(&'static str, bool, bool, Shown)>, cx: &mut Context<Self>| {
            ui::segmented(
                choices
                    .into_iter()
                    .map(|(label, active, benchmark, shown)| {
                        (
                            label,
                            active,
                            cx.listener(
                                move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                                    page.set_library(benchmark, shown, cx)
                                },
                            ),
                        )
                    })
                    .collect(),
            )
            .mr(px(8.))
            .into_any_element()
        };
        let library =
            segmented(vec![("Training", !benchmark, false, shown), ("Benchmark", benchmark, true, shown)], cx);
        let done = segmented(
            vec![
                ("To do", shown == Shown::ToDo, benchmark, Shown::ToDo),
                ("All", shown == Shown::All, benchmark, Shown::All),
            ],
            cx,
        );
        let order = ui::segmented(
            [
                ("Largest", QueueOrder::Largest),
                ("Newest", QueueOrder::Newest),
                ("Oldest", QueueOrder::Oldest),
                ("Weakest first", QueueOrder::Weakest),
            ]
            .into_iter()
            .map(|(label, order)| {
                (
                    label,
                    order == self.order,
                    cx.listener(move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                        page.set_order(order, cx)
                    }),
                )
            })
            .collect(),
        )
        .mr(px(8.))
        .into_any_element();
        let refresh = ui::icon_button("set-refresh", IconName::RefreshCw, "Refresh queue")
            .disabled(self.is_busy)
            .on_click(cx.listener(|page, _, _, cx| page.refresh(cx)))
            .into_any_element();
        // Back out with To do or All.
        let recheck = ui::secondary_button("set-recheck", "Review saved", Some(IconName::ListChecks))
            .disabled(self.is_busy || shown == Shown::Saved)
            .on_click(cx.listener(move |page, _, _, cx| page.set_library(benchmark, Shown::Saved, cx)))
            .into_any_element();
        let header = ui::page_header(
            DISPLAY_NAME,
            if compact { "" } else { "Single-printing artwork is saved automatically." },
            None,
            vec![library, done, order, refresh, recheck],
        );

        let current = self.current.clone();
        let info = h_flex()
            .flex_none()
            .flex_wrap()
            .gap_x(px(14.))
            .gap_y(px(4.))
            .py(px(8.))
            .px(px(12.))
            .rounded(px(10.))
            .bg(theme::glass())
            .border_1()
            .border_color(theme::hairline())
            .child(ui::file_name_link(
                current.as_ref().map_or_else(
                    || if self.is_busy { "Loading photos…".into() } else { "No photos to annotate".into() },
                    |item| {
                        item.photo
                            .image_path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    },
                ),
                current.as_ref().map(|item| item.photo.image_path.clone()),
            ))
            // How the card was found: OCR and the artwork model name the card, never its printing.
            .when_some(current.as_ref(), |el, item| {
                let identity = &item.identity;
                let title = identity
                    .title_text
                    .as_deref()
                    .filter(|_| identity.recognition_method.as_deref().is_some_and(|method| method.starts_with("ocr")))
                    .map(|text| format!("title \"{text}\""));
                let corrected =
                    (identity.status == CardIdentityStatus::CORRECTED).then(|| "card corrected by hand".to_string());
                let notes = [title, corrected].into_iter().flatten().collect::<Vec<_>>().join(" · ");
                el.child(recognition_badge(Some(identity))).when(!notes.is_empty(), |el| el.child(ui::dim(notes)))
            })
            .child(ui::muted(self.status.clone()).flex_1().min_w(px(255.)).whitespace_normal())
            .when(!compact, |el| {
                el.when_some(current.as_ref(), |el, item| {
                    el.child(ui::dim(format!("Card {:.0} px wide", item.card_width)))
                })
            })
            .child(ui::dim(self.suggestion_note.clone()).max_w(px(320.)).whitespace_normal());

        let bounds = self.crop_bounds.clone();
        let (zoom, offset) = (self.zoom, self.zoom_offset);
        let crop = ui::image_well(
            None,
            if self.crop.is_some() {
                ""
            } else {
                if self.crop_failed { "Photo unavailable" } else { "Preparing card…" }
            },
        )
        .id("set-photo")
        .w(px(width))
        .h(px(height))
        .flex_none()
        .child(canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {}).absolute().size_full())
        .when_some(self.crop.clone(), |el, image| {
            el.child(
                img(image)
                    .absolute()
                    .left(px(-offset.x))
                    .top(px(-offset.y))
                    .w(px(width * zoom))
                    .h(px(height * zoom))
                    .object_fit(ObjectFit::Contain),
            )
        })
        .on_scroll(cx.listener(|page, event: &ScrollEvent, _, cx| page.zoom_at(event, cx)))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|page, event: &MouseDownEvent, _, _| page.pan_from = Some(event.position)),
        )
        .on_mouse_move(cx.listener(|page, event: &MouseMoveEvent, _, cx| page.pan_to(event, cx)))
        .on_mouse_up(MouseButton::Right, cx.listener(|page, _: &MouseUpEvent, _, _| page.pan_from = None))
        .on_mouse_up_out(MouseButton::Right, cx.listener(|page, _: &MouseUpEvent, _, _| page.pan_from = None))
        .when(self.zoom > 1., |el| el.cursor(CursorStyle::OpenHand));
        let query = self.search.read(cx).value().trim().to_lowercase();
        let tiles: Vec<AnyElement> = current
            .as_ref()
            .map(|item| {
                matching_printings(item, &query)
                    .into_iter()
                    .enumerate()
                    .map(|(index, printing)| self.candidate_tile(index, printing, compact, cx))
                    .collect()
            })
            .unwrap_or_default();
        let selected = current.as_ref().and_then(|item| {
            item.candidates
                .iter()
                .find(|p| self.selected.as_ref().is_some_and(|id| p.printing_id.eq_ignore_ascii_case(id)))
        });
        let name = selected
            .map(|p| format!("{} #{}", p.set_code.to_uppercase(), p.collector_number))
            .unwrap_or_else(|| "printing".to_owned());
        let actions = h_flex()
            .flex_wrap()
            .flex_none()
            .gap(px(8.))
            .child(
                ui::primary_button("set-save", format!("Save {name}"), Some(IconName::Check))
                    .tooltip("Enter")
                    .disabled(self.is_busy || !selected.is_some_and(|p| matches_printing(p, &query)))
                    .on_click(cx.listener(|page, _, _, cx| page.save(cx))),
            )
            .child(
                ui::secondary_button("set-cant-tell", "Can't tell", Some(IconName::EyeOff))
                    .tooltip("X: blur or glare hides the set. The photo leaves the queue and isn't trained on.")
                    .disabled(self.is_busy || current.is_none())
                    .on_click(cx.listener(|page, _, _, cx| page.cant_tell(cx))),
            )
            .child(
                ui::secondary_button("set-proxy", "Proxy", Some(IconName::Printer))
                    .tooltip("P: not a real printing. The photo leaves the queue and isn't trained on.")
                    .disabled(self.is_busy || current.is_none())
                    .on_click(cx.listener(|page, _, _, cx| page.proxy(cx))),
            )
            .child(
                ui::secondary_button("set-previous", "Previous", Some(IconName::ChevronLeft))
                    .disabled(current.is_none())
                    .on_click(cx.listener(|page, _, _, cx| page.move_by(-1, cx))),
            )
            .child(
                ui::secondary_button("set-skip", "Skip", Some(IconName::ChevronRight))
                    .disabled(current.is_none())
                    .on_click(cx.listener(|page, _, _, cx| page.move_by(1, cx))),
            )
            .child({
                let page = cx.entity().downgrade();
                let current_choice = self.suggest_by;
                ui::secondary_button("set-suggest-by", current_choice.label(), Some(IconName::Sparkles))
                    .dropdown_caret(true)
                    .dropdown_menu(move |menu, _, _| {
                        [SuggestBy::Capture, SuggestBy::Model, SuggestBy::Ocr].into_iter().fold(menu, |menu, choice| {
                            let page = page.clone();
                            menu.item(PopupMenuItem::new(choice.label()).checked(choice == current_choice).on_click(
                                move |_, _, cx| {
                                    let _ = page.update(cx, |page, cx| page.set_suggest_by(choice, cx));
                                },
                            ))
                        })
                    })
            });
        // The buttons stay put; only the printings scroll.
        let tabs = ui::segmented(
            ["Full card", "Symbol", "Collector number"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    (
                        label,
                        self.detail == i,
                        cx.listener(move |p, _, _, cx| {
                            p.detail = i;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        );
        let comparison = h_flex()
            .gap(px(12.))
            .flex_none()
            .child(detail_crop("Photo", self.crop.clone().map(ImageSource::Render), self.detail, !self.crop_failed))
            .child(detail_crop(
                &name,
                selected.and_then(|p| p.art_path.clone()).map(ImageSource::from),
                self.detail,
                false,
            ));
        let matches = tiles.len();
        let hint = if matches == 0 {
            "No printings match. Clear the filter or try another set code.".into()
        } else if selected.is_some_and(|p| !matches_printing(p, &query)) {
            "Selected printing is hidden. Choose a visible printing to save.".into()
        } else {
            format!(
                "{matches} {}  ·  1–9 select  ·  Enter save  ·  X can’t tell  ·  P proxy  ·  Left / Right to move",
                if matches == 1 { "match" } else { "matches" }
            )
        };
        let candidates = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .gap(px(8.))
            .child(actions)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .child(tabs)
                    .child(div().flex_1().min_w(px(154.)).child(Input::new(&self.search).cleanable(true))),
            )
            .when_some(selected, |el, printing| {
                let caption = match self.score_for(printing) {
                    Some(score) if self.scores_from_ocr => format!("OCR match {:.1}%", score * 100.),
                    Some(score) if score < CONFIDENT && score * 100. >= CONFIDENT * 100. - 0.005 => {
                        "Model confidence <90%".to_owned()
                    }
                    Some(score) => format!("Model confidence {:.2}%", score * 100.),
                    None => "No score".to_owned(),
                };
                el.child(
                    h_flex()
                        .flex_none()
                        .gap(px(8.))
                        .child(
                            ui::muted(format!(
                                "Selected · {} · {name}",
                                printing.set_name.as_deref().unwrap_or("Unknown set")
                            ))
                            .flex_1()
                            .min_w_0()
                            .text_color(theme::text()),
                        )
                        .child(ui::dim(caption).flex_none()),
                )
            })
            .when(self.detail != 0, |el| el.child(comparison))
            .child(ui::dim(hint))
            .child(
                div()
                    .id(("set-candidates", self.generation as usize))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(h_flex().flex_wrap().items_start().gap(px(8.)).children(tiles)),
            );

        ui::page("set-annotation", false)
            .track_focus(&self.focus)
            .capture_any_mouse_down(cx.listener(|p, _: &MouseDownEvent, window, cx| p.focus.focus(window, cx)))
            .on_key_down(cx.listener(Self::on_key_down))
            .child(header)
            .when(current.is_some(), |el| el.child(info))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .gap(px(16.))
                    .when(current.is_some(), |el| {
                        el.child(v_flex().gap(px(6.)).child(crop).child(ui::dim("Scroll to zoom · Right-drag to pan")))
                    })
                    .when(current.is_none(), |el| {
                        let el = el.justify_center();
                        el.child(ui::empty_state(
                            IconName::LibraryBig,
                            if self.is_busy {
                                "Loading the queue…"
                            } else if shown == Shown::Saved {
                                "No saved choices in this view"
                            } else {
                                "No choices pending"
                            },
                            Some(&self.status),
                        ))
                    })
                    .when(current.is_some(), |el| el.child(candidates)),
            )
    }
}

// Tiles and numeric shortcuts must use the same stable ordering.
fn matching_printings<'a>(item: &'a QueueItem, query: &str) -> Vec<&'a CataloguePrinting> {
    let mut matches: Vec<_> = item.candidates.iter().filter(|p| matches_printing(p, query)).collect();
    if !query.is_empty() {
        matches.sort_by_key(|p| !query.split_whitespace().any(|word| p.set_code.eq_ignore_ascii_case(word)));
    }
    matches
}

fn matches_printing(p: &CataloguePrinting, query: &str) -> bool {
    let label =
        format!("{} {} {}", p.set_code, p.collector_number, p.set_name.as_deref().unwrap_or_default()).to_lowercase();
    query.split_whitespace().all(|word| label.contains(word.trim_start_matches('#')))
}

/// Both views use the same normalized region. Full-card zoom stays independent.
fn detail_crop(label: &str, source: Option<ImageSource>, detail: usize, loading: bool) -> Div {
    let (x, y) = if detail == 1 { (0.87, 0.575) } else { (0.20, 0.938) };
    let w = 600.;
    let h = w * CROP_HEIGHT / CROP_WIDTH;
    let left = if detail == 1 { x * w - 80. } else { 0. };
    let top = y * h - 40.;
    v_flex().flex_1().min_w_0().items_center().gap(px(4.)).child(ui::dim(label.to_owned())).child(
        div()
            .relative()
            .w_full()
            .max_w(if detail == 1 { px(158.) } else { px(280.) })
            .h(px(80.))
            .rounded(px(6.))
            .overflow_hidden()
            .bg(theme::surface())
            .map(|well| match source {
                Some(image) => well.child(
                    img(image)
                        .absolute()
                        .w(px(w))
                        .h(px(h))
                        .left(px(-left))
                        .top(px(-top))
                        .object_fit(ObjectFit::Contain),
                ),
                None => well.child(ui::dim(if loading { "Preparing card…" } else { "Image unavailable" })),
            }),
    )
}
