//! Corner Annotator (AnnotatorViewModel.cs + Annotator.tsx): label new camera photos with the card's four corners, or
//! review and adjust saved annotations. Model suggestions place the corners first when they can.

#[path = "annotation_canvas.rs"]
mod annotation_canvas;

use deckino_core::n0;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use deckino_core::camera_annotation::{CameraPhoto, CardAnnotation, CardIdentity, CardIdentityStatus, NormalizedPoint};
use deckino_core::camera_annotation_store::{CameraAnnotationStore, order_by_queue};
use deckino_core::card_geometry::{CardGeometryService, GeometryValidation};
use deckino_core::error::is_cancelled;
use deckino_core::extraction_corner_suggestions::{ExtractionCornerRefinement, ExtractionCornerSuggestion};
use deckino_core::services::Services;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::RgbaImage;
use tokio_util::sync::CancellationToken;

use annotation_canvas::{BUTTON_STEP, DRAG_THRESHOLD, Geometry, HIT_RADIUS, Scene, View, WHEEL_STEP};

use super::{annotation_ui as review, sync_ui};
use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

const DISPLAY_NAME: &str = "Mark corners";

// Where the card is (on-surface, in-hand, binder, stack), then the situations the card finder struggles with.
// Training splits CaptureCondition on commas into these tags; on-surface is the baseline the others compare to.
const CONDITION_TAGS: [&str; 10] =
    ["on-surface", "in-hand", "binder", "stack", "sleeve", "toploader", "glare", "close-up", "low-light", "blur"];

pub fn entry(services: Arc<Services>, _window: &mut Window, cx: &mut App) -> PageEntry {
    let page = cx.new(|cx| AnnotatorPage::new(services, cx));
    let opened = page.clone();
    PageEntry {
        key: "annotator",
        name: DISPLAY_NAME.into(),
        icon: IconName::VectorSquare,
        view: page.into(),
        opened: Some(Rc::new(move |window, cx| {
            opened.update(cx, |page, cx| {
                page.focus.focus(window, cx);
                if let Some(request) = review::requested(cx, page.is_busy) {
                    page.queue_options = false;
                    page.benchmark = request.benchmark;
                    page.named_only = false;
                    page.skipped.clear();
                    page.pending.clear();
                    page.set_current_photo(None, cx);
                    page.requested = Some(request.path);
                    page.use_model_suggestions = true;
                    page.warm_up_model(cx);
                    page.load_queue(request.annotated, cx);
                } else {
                    page.refresh(cx);
                }
            });
        })),
        left: None,
    }
}

/// A photo ready to show: decoded for the perspective preview, converted for the canvas, with its saved annotation
/// when reviewing.
struct Prepared {
    photo: CameraPhoto,
    bitmap: Arc<RgbaImage>,
    shown: Arc<RenderImage>,
    saved: Option<CardAnnotation>,
    /// The reviewed card on Identify Card, shown while drawing its corners.
    card_name: Option<String>,
}

/// A marker held by the pointer. `from`: where the pointer went down, in canvas pixels (a marker only clicked, not
/// moved, is just selected). `offset`: the marker from the pointer, kept wherever on the marker it was grabbed.
struct Drag {
    index: usize,
    point: NormalizedPoint,
    from: (f32, f32),
    offset: (f32, f32),
    moved: bool,
}

/// What a save writes: the drawn corners, No card, or Cut off (a card whose corners can't all be placed).
#[derive(Clone, Copy, PartialEq)]
enum Label {
    Card,
    NoCard,
    CutOff,
}

impl Label {
    fn selected(self) -> &'static str {
        match self {
            Label::CutOff => "Cut off selected: kept, but left out of training",
            _ => "No Card selected",
        }
    }
}

struct AnnotatorPage {
    services: Arc<Services>,
    /// Annotating the model benchmark's photos (camera/benchmark) instead of the training photos.
    benchmark: bool,
    focus: FocusHandle,
    skipped: HashSet<String>,
    undo: Vec<Vec<NormalizedPoint>>,
    review_ordinals: HashMap<String, usize>,
    pending: Vec<CameraPhoto>,
    current: Option<CameraPhoto>,
    saved_annotation: Option<CardAnnotation>,
    drag_preview: Option<Task<()>>,
    queue_options: bool,
    requested: Option<std::path::PathBuf>,
    suggestion_cancel: Option<CancellationToken>,
    suggestion_generation: u64,
    prefetch_generation: u64,
    bitmap: Option<Arc<RgbaImage>>,
    photo_image: Option<Arc<RenderImage>>,
    prefetched: Option<Prepared>,

    points: Vec<NormalizedPoint>,
    preview: Option<Arc<RenderImage>>,
    current_file_name: String,
    status: String,
    geometry_status: String,
    geometry_is_valid: bool,
    queue_count: usize,
    is_busy: bool,
    is_loading_workspace: bool,
    hide_preview: bool,
    preview_expanded: bool,
    /// Always on; a model failure turns it off until the page is refreshed.
    use_model_suggestions: bool,
    extractor_version: String,
    model_warmup: Task<()>,
    is_suggesting: bool,
    suggestion_is_warning: bool,
    suggestion_status: String,
    is_reviewing: bool,
    /// The saved No card or Cut off label of the shown photo, until a corner is placed.
    current_cornerless: Option<Label>,
    capture_condition: String,
    newest_first: bool,
    /// Only photos named on Identify Card that still need corners: card identifier training needs both.
    named_only: bool,
    current_card_name: Option<String>,

    // The canvas.
    view: View,
    selected: Option<usize>,
    drag: Option<Drag>,
    pan: Option<(f32, f32)>,
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl AnnotatorPage {
    fn new(services: Arc<Services>, cx: &mut Context<Self>) -> Self {
        Self {
            services,
            benchmark: false,
            focus: cx.focus_handle(),
            skipped: HashSet::new(),
            undo: Vec::new(),
            review_ordinals: HashMap::new(),
            pending: Vec::new(),
            current: None,
            saved_annotation: None,
            drag_preview: None,
            queue_options: false,
            requested: None,
            suggestion_cancel: None,
            suggestion_generation: 0,
            prefetch_generation: 0,
            bitmap: None,
            photo_image: None,
            prefetched: None,
            points: Vec::new(),
            preview: None,
            current_file_name: "No unannotated photos".into(),
            status: "Import folders or refresh the queue to begin.".into(),
            geometry_status: "Add the top left corner.".into(),
            geometry_is_valid: false,
            queue_count: 0,
            is_busy: false,
            is_loading_workspace: false,
            hide_preview: false,
            preview_expanded: false,
            use_model_suggestions: true,
            extractor_version: "Loading…".into(),
            model_warmup: Task::ready(()),
            is_suggesting: false,
            suggestion_is_warning: false,
            suggestion_status: "Model suggestions are on and will run when a photo is available.".into(),
            is_reviewing: false,
            current_cornerless: None,
            capture_condition: String::new(),
            newest_first: true,
            named_only: false,
            current_card_name: None,
            view: View::FIT,
            selected: None,
            drag: None,
            pan: None,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }

    fn has_photo(&self) -> bool {
        self.current.is_some()
    }

    fn queue_summary(&self) -> String {
        if self.is_reviewing {
            format!("Review  {}", n0(self.queue_count))
        } else {
            format!("Pending  {}", n0(self.queue_count))
        }
    }

    fn next_corner_name(&self) -> &'static str {
        match CameraAnnotationStore::CORNER_ORDER.get(self.points.len()).copied() {
            Some("TopLeft") => "top left",
            Some("TopRight") => "top right",
            Some("BottomLeft") => "bottom left",
            Some("BottomRight") => "bottom right",
            Some(other) => other,
            None => "All corners placed",
        }
    }

    fn review_position(&self) -> String {
        match self
            .current
            .as_ref()
            .filter(|_| self.is_reviewing)
            .and_then(|photo| self.review_ordinals.get(&key(&photo.image_path)))
        {
            Some(ordinal) => format!("Reviewing {} / {}", n0(*ordinal), n0(self.review_ordinals.len())),
            None => String::new(),
        }
    }

    fn empty_queue_status(&self) -> String {
        if self.is_reviewing {
            "No saved annotations are available to review.".into()
        } else if self.named_only {
            "No named photos are waiting for corners.".into()
        } else {
            "No unannotated photos are waiting.".into()
        }
    }

    // CanExecute.
    fn can_save(&self) -> bool {
        self.has_photo() && self.geometry_is_valid && !self.is_busy && self.drag.is_none()
    }
    fn can_use_photo(&self) -> bool {
        self.has_photo() && !self.is_busy
    }
    fn can_clear(&self) -> bool {
        !self.points.is_empty() && !self.is_busy
    }
    fn can_undo(&self) -> bool {
        !self.undo.is_empty() && !self.is_busy
    }
    fn can_rotate(&self) -> bool {
        self.points.len() == 4 && !self.is_busy
    }
    fn can_move(&self, offset: isize) -> bool {
        self.select_adjacent_photo(offset).is_some() && !self.is_busy
    }
    fn can_snap_to_edges(&self) -> bool {
        self.has_photo() && self.points.len() == 4 && self.geometry_is_valid && !self.is_suggesting && !self.is_busy
    }

    // ---- Queue -------------------------------------------------------------------------------------------------

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.use_model_suggestions = true;
        self.warm_up_model(cx);
        self.load_queue(false, cx);
    }

    fn review_annotated(&mut self, cx: &mut Context<Self>) {
        self.load_queue(true, cx);
    }

    /// Switches between the training photos and the benchmark's; the queue reloads from the other library.
    fn set_benchmark(&mut self, benchmark: bool, cx: &mut Context<Self>) {
        if self.is_busy || benchmark == self.benchmark {
            return;
        }
        self.benchmark = benchmark;
        self.skipped.clear();
        // The other library's photo must not stay open under the new switch if the scan fails.
        self.pending.clear();
        self.set_current_photo(None, cx);
        self.load_queue(false, cx);
    }

    /// RefreshAsync (`review` false) and ReviewAnnotatedAsync (true).
    fn load_queue(&mut self, review: bool, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        self.is_loading_workspace = true;
        self.is_reviewing = review;
        if review {
            self.skipped.clear();
            self.status = "Loading saved annotations for review…".into();
        } else {
            self.status = "Loading annotation queue…".into();
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = Self::reload_queue(&this, cx).await;
            let _ = this.update(cx, |page, cx| {
                page.requested = None;
                page.status = match result {
                    Ok(()) => match &page.current {
                        None => page.empty_queue_status(),
                        Some(_) if review => {
                            format!("Reviewing saved annotation for {}.", page.current_file_name)
                        }
                        Some(_) => "Check the corners before saving.".into(),
                    },
                    Err(error) if review => format!("Could not load saved annotations: {error:#}"),
                    Err(error) => format!("Could not refresh the annotation queue: {error:#}"),
                };
                page.is_loading_workspace = false;
                page.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    async fn reload_queue(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (services, reviewing, newest_first, skipped, benchmark, named_only) = this.read_with(cx, |page, _| {
            (
                page.services.clone(),
                page.is_reviewing,
                page.newest_first,
                page.skipped.clone(),
                page.benchmark,
                page.named_only,
            )
        })?;
        let store = services.photo_store(benchmark).clone();
        let mut photos = rt::spawn(async move {
            tokio::task::spawn_blocking(move || -> Result<Vec<CameraPhoto>> {
                let (matches, _) = store.scan_queue(|path, has_annotation| {
                    if reviewing != has_annotation {
                        return None;
                    }
                    if !reviewing && named_only && !store.try_load_identity(path).as_ref().is_some_and(is_named) {
                        return None;
                    }
                    Some(())
                })?;
                let mut photos: Vec<_> =
                    matches.into_iter().map(|item| item.photo).filter(|photo| !photo.has_invalid_annotation).collect();
                order_by_queue(&mut photos, newest_first);
                Ok(photos)
            })
            .await?
        })
        .await?;
        let next = this.update(cx, |page, cx| {
            // The order switch may have flipped while the scan ran.
            if page.newest_first != newest_first {
                order_by_queue(&mut photos, page.newest_first);
            }
            page.pending = photos;
            page.number_review_queue();
            page.queue_count = page.pending.len();
            if let Some(path) = page.requested.take() {
                let selected = page.pending.iter().find(|p| p.image_path == path).cloned();
                if selected.is_none() {
                    review::unavailable(cx);
                }
                return selected;
            }
            let mut next = page.pending.iter().find(|photo| !skipped.contains(&key(&photo.image_path))).cloned();
            if next.is_none() && !page.pending.is_empty() && !skipped.is_empty() {
                page.skipped.clear();
                next = Some(page.pending[0].clone());
                page.status = "Reached the end of this pass; returning to skipped photos.".into();
            }
            cx.notify();
            next
        })?;
        let prepared = match next {
            Some(photo) => Some(prepare(&services, photo, reviewing).await?),
            None => None,
        };
        this.update(cx, |page, cx| {
            page.set_current_photo(prepared, cx);
            page.begin_prefetch(cx);
        })
    }

    /// AdvanceToNextPhotoAsync: the prefetched photo when it is the next one.
    async fn advance(this: &WeakEntity<Self>, preferred_index: Option<Option<usize>>, cx: &mut AsyncApp) -> Result<()> {
        enum Next {
            Ready(Option<Prepared>),
            Load(CameraPhoto),
        }
        let (services, reviewing, next) = this.update(cx, |page, cx| {
            page.queue_count = page.pending.len();
            let mut next = match preferred_index {
                Some(removed) => page.select_review_continuation(removed),
                None => page.select_next_photo(),
            };
            if next.is_none() && !page.pending.is_empty() && !page.skipped.is_empty() {
                page.skipped.clear();
                next = Some(page.pending[0].clone());
                page.status = "Reached the end of this pass; returning to skipped photos.".into();
            }
            cx.notify();
            let next = match next {
                None => Next::Ready(None),
                Some(photo) => match page.take_prefetched(&photo) {
                    Some(prepared) => Next::Ready(Some(prepared)),
                    None => {
                        page.cancel_prefetch();
                        Next::Load(photo)
                    }
                },
            };
            (page.services.clone(), page.is_reviewing, next)
        })?;
        let prepared = match next {
            Next::Ready(prepared) => prepared,
            Next::Load(photo) => Some(prepare(&services, photo, reviewing).await?),
        };
        this.update(cx, |page, cx| {
            page.set_current_photo(prepared, cx);
            page.begin_prefetch(cx);
        })
    }

    fn take_prefetched(&mut self, photo: &CameraPhoto) -> Option<Prepared> {
        if self.prefetched.as_ref().is_some_and(|prepared| same(&prepared.photo, photo)) {
            self.prefetched.take()
        } else {
            None
        }
    }

    fn select_next_photo(&self) -> Option<CameraPhoto> {
        self.pending
            .iter()
            .find(|photo| {
                !self.current.as_ref().is_some_and(|current| same(current, photo))
                    && !self.skipped.contains(&key(&photo.image_path))
            })
            .cloned()
    }

    fn remove_current_from_queue(&mut self) -> Option<usize> {
        let current = self.current.clone()?;
        let removed = self.pending.iter().position(|photo| same(photo, &current));
        self.pending.retain(|photo| !same(photo, &current));
        self.queue_count = self.pending.len();
        removed
    }

    fn select_review_continuation(&self, removed_index: Option<usize>) -> Option<CameraPhoto> {
        let removed = removed_index?;
        if self.pending.is_empty() {
            return None;
        }
        Some(self.pending.get(removed).unwrap_or(&self.pending[0]).clone())
    }

    fn select_adjacent_photo(&self, offset: isize) -> Option<&CameraPhoto> {
        let current = self.current.as_ref()?;
        let index = self.pending.iter().position(|photo| same(photo, current))?;
        let target = index.checked_add_signed(offset)?;
        self.pending.get(target)
    }

    fn begin_prefetch(&mut self, cx: &mut Context<Self>) {
        self.cancel_prefetch();
        let Some(next) = self.select_adjacent_photo(1).cloned().or_else(|| self.select_next_photo()) else {
            return;
        };
        let generation = self.prefetch_generation;
        let work = prepare(&self.services, next, self.is_reviewing);
        cx.spawn(async move |this, cx| {
            // Prefetch is an optimization. The foreground transition retries and reports any real image-loading
            // failure through its normal command path.
            if let Ok(prepared) = work.await {
                let _ = this.update(cx, |page, _| {
                    if generation == page.prefetch_generation {
                        page.prefetched = Some(prepared);
                    }
                });
            }
        })
        .detach();
    }

    fn cancel_prefetch(&mut self) {
        self.prefetch_generation += 1;
        self.prefetched = None;
    }

    fn number_review_queue(&mut self) {
        self.review_ordinals.clear();
        if !self.is_reviewing {
            return;
        }
        for (index, photo) in self.pending.iter().enumerate() {
            self.review_ordinals.insert(key(&photo.image_path), index + 1);
        }
    }

    fn set_named_only(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.named_only == value || self.is_busy {
            return;
        }
        self.named_only = value;
        self.skipped.clear();
        self.load_queue(false, cx);
    }

    // Reorders the loaded queue in memory: the current photo and any placed corners stay as they are.
    fn set_newest_first(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.newest_first == value {
            return;
        }
        self.newest_first = value;
        order_by_queue(&mut self.pending, value);
        self.number_review_queue();
        self.cancel_prefetch();
        self.begin_prefetch(cx);
        cx.notify();
    }

    fn set_current_photo(&mut self, prepared: Option<Prepared>, cx: &mut Context<Self>) {
        self.cancel_pending_suggestion();
        self.suggestion_is_warning = false;
        images::release(self.photo_image.take(), cx);
        self.bitmap = None;
        // The spot of the photo at the middle of the view, as a fraction of the photo: the next one opens there.
        let spot = self.current.as_ref().and_then(|_| {
            let geometry = self.geometry();
            let (x, y) = geometry.center();
            Some(geometry.to_photo(x, y)).filter(|spot| spot.x.is_finite() && spot.y.is_finite())
        });
        let (photo, saved, bitmap, shown, card_name) = match prepared {
            Some(prepared) => {
                (Some(prepared.photo), prepared.saved, Some(prepared.bitmap), Some(prepared.shown), prepared.card_name)
            }
            None => (None, None, None, None, None),
        };
        self.current_card_name = card_name;
        self.current = photo.clone();
        self.saved_annotation = saved;
        self.capture_condition = self
            .saved_annotation
            .as_ref()
            .and_then(|saved| saved.capture_condition.clone())
            .or_else(|| photo.as_ref().and_then(|photo| photo.capture_condition.clone()))
            .unwrap_or_default();
        self.current_cornerless = None;
        self.points.clear();
        self.update_geometry(cx);
        self.undo.clear();
        self.set_preview(None, cx);
        // Keep the chosen zoom and spot across photos (inside the new photo's edges), and clear the selection.
        self.view = View { zoom: self.view.zoom, ..View::FIT };
        if let Some(spot) = spot.filter(|_| self.current.is_some()) {
            let geometry = self.geometry();
            let ((center_x, center_y), (x, y)) = (geometry.center(), geometry.to_canvas(spot));
            self.view = geometry.clamp(View { x: center_x - x, y: center_y - y, ..self.view });
        }
        self.selected = None;
        self.drag = None;
        self.pan = None;
        match &photo {
            None => {
                self.current_file_name =
                    if self.is_reviewing { "No saved annotations".into() } else { "No unannotated photos".into() };
                self.geometry_status = if self.is_reviewing {
                    "There are no saved annotations to review.".into()
                } else {
                    "Import more photos or remove an annotation in Photo Library.".into()
                };
            }
            Some(photo) => {
                self.bitmap = bitmap;
                self.photo_image = shown;
                self.current_file_name = file_name(&photo.image_path);
                match &self.saved_annotation {
                    Some(saved) if !saved.card_present => {
                        let label = if saved.card_cut_off { Label::CutOff } else { Label::NoCard };
                        self.current_cornerless = Some(label);
                        self.geometry_status = label.selected().into();
                    }
                    Some(saved) => {
                        let points = saved.points().into_iter().flatten().collect();
                        self.replace_points(points, cx);
                    }
                    None => self.geometry_status = "Add the top left corner.".into(),
                }
            }
        }
        if photo.is_some() && self.use_model_suggestions && !self.is_reviewing {
            self.suggest_current_photo(cx);
        }
        cx.notify();
    }

    // ---- Commands ----------------------------------------------------------------------------------------------

    /// SaveNextAsync (`Label::Card`), MarkNoCardNextAsync, and Cut off.
    fn save(&mut self, label: Label, cx: &mut Context<Self>) {
        let Some(photo) = self.current.clone() else {
            return;
        };
        let card_present = label == Label::Card;
        if self.is_busy || self.drag.is_some() || (card_present && !self.geometry_is_valid) {
            return;
        }
        self.is_busy = true;
        cx.notify();
        let annotation = self.build_annotation(&photo, label);
        let reviewing = self.is_reviewing;
        // The library the photo is in: its sync uploads the annotation.
        let store = self.services.store_for(&photo.image_path).clone();
        let coordinator = self.services.coordinator.clone();
        let operation = match label {
            Label::Card => "save camera annotation",
            Label::NoCard => "save no-card annotation",
            Label::CutOff => "save cut-off annotation",
        };
        let path = photo.image_path.clone();
        let work = rt::spawn(async move {
            let _permit = coordinator.acquire(operation)?;
            tokio::task::spawn_blocking(move || {
                if reviewing { store.update_existing(&path, &annotation) } else { store.save_new(&path, &annotation) }
            })
            .await?
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                work.await?;
                let removed = this.update(cx, |page, cx| {
                    page.status = match (label, reviewing) {
                        (Label::NoCard, _) => format!("Marked {} as no card.", page.current_file_name),
                        (Label::CutOff, _) => {
                            format!("Marked {} as cut off; training leaves it out.", page.current_file_name)
                        }
                        (Label::Card, true) => format!("Updated {}.", page.current_file_name),
                        (Label::Card, false) => format!("Saved {}.", page.current_file_name),
                    };
                    page.skipped.remove(&key(&photo.image_path));
                    let removed = page.remove_current_from_queue();
                    cx.notify();
                    removed
                })?;
                Self::advance(&this, reviewing.then_some(removed), cx).await
            }
            .await;
            let _ = this.update(cx, |page, cx| {
                if let Err(error) = result {
                    page.status = match label {
                        Label::Card => format!("Could not save the annotation: {error:#}"),
                        Label::NoCard => format!("Could not save the no-card annotation: {error:#}"),
                        Label::CutOff => format!("Could not save the cut-off annotation: {error:#}"),
                    };
                }
                page.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn skip(&mut self, cx: &mut Context<Self>) {
        let Some(photo) = self.current.clone() else {
            return;
        };
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        let mut next_review_index = None;
        if self.is_reviewing {
            self.status = format!("Reviewed {} with no changes.", self.current_file_name);
            next_review_index = Some(self.remove_current_from_queue());
        } else {
            self.skipped.insert(key(&photo.image_path));
            self.status = format!("Skipped {} for this pass.", self.current_file_name);
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = Self::advance(&this, next_review_index, cx).await;
            let _ = this.update(cx, |page, cx| {
                if let Err(error) = &result {
                    events::report_error(cx, &page.services.log, "annotator.skip", error);
                }
                page.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// MoveNextAsync (1) and MovePreviousAsync (-1).
    fn move_through_queue(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let Some(target) = self.select_adjacent_photo(offset).cloned() else {
            return;
        };
        self.is_busy = true;
        cx.notify();
        let load: Pin<Box<dyn Future<Output = Result<Prepared>>>> = match self.take_prefetched(&target) {
            Some(prepared) => Box::pin(async move { Ok(prepared) }),
            None => {
                self.cancel_prefetch();
                Box::pin(prepare(&self.services, target, self.is_reviewing))
            }
        };
        cx.spawn(async move |this, cx| {
            let prepared = load.await;
            let _ = this.update(cx, |page, cx| {
                match prepared {
                    Ok(prepared) => {
                        page.set_current_photo(Some(prepared), cx);
                        page.status = if page.is_reviewing {
                            format!("Reviewing saved annotation for {}.", page.current_file_name)
                        } else {
                            "Check the corners before saving.".into()
                        };
                        page.begin_prefetch(cx);
                    }
                    Err(error) => page.status = format!("Could not move through the annotation queue: {error:#}"),
                }
                page.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn import_folders(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let Some(folder) = events::pick_folder("Select a camera photo folder").await else {
                return;
            };
            // The picker doesn't block the window: another command may have started while it was open.
            let Ok(Some((services, capture_condition, benchmark))) = this.update(cx, |page, cx| {
                if page.is_busy {
                    return None;
                }
                page.is_busy = true;
                page.status = "Importing and normalizing camera photos…".into();
                cx.notify();
                let condition = page.capture_condition.trim();
                Some((page.services.clone(), (!condition.is_empty()).then(|| condition.to_string()), page.benchmark))
            }) else {
                return;
            };
            let result = async {
                // Into the library being annotated.
                let importer = services.photo_import(benchmark).clone();
                let coordinator = services.coordinator.clone();
                let imported = rt::spawn(async move {
                    let _permit = coordinator.acquire("import camera photos")?;
                    tokio::task::spawn_blocking(move || importer.import(&[folder], capture_condition.as_deref()))
                        .await?
                })
                .await?;
                this.update(cx, |page, cx| {
                    page.skipped.clear();
                    page.is_reviewing = false;
                    page.is_loading_workspace = true;
                    page.status = format!(
                        "Imported {}; skipped {}; failed {}.",
                        n0(imported.imported),
                        n0(imported.skipped),
                        n0(imported.failed)
                    );
                    cx.notify();
                })?;
                if !imported.errors.is_empty() {
                    let text = imported.errors.iter().take(20).cloned().collect::<Vec<_>>().join("\n");
                    let answer =
                        this.update(cx, |_, cx| events::message(cx, "Camera import completed with errors", text))?;
                    let _ = answer.await;
                }
                Self::reload_queue(&this, cx).await
            }
            .await;
            let _ = this.update(cx, |page, cx| {
                if let Err(error) = result {
                    page.status = format!("Camera import failed: {error:#}");
                }
                page.is_loading_workspace = false;
                page.is_busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Points ------------------------------------------------------------------------------------------------

    fn add_point(&mut self, point: NormalizedPoint, cx: &mut Context<Self>) {
        if !self.has_photo() || self.points.len() >= 4 {
            return;
        }
        self.cancel_suggestion_for_manual_edit();
        self.push_undo();
        self.current_cornerless = None;
        self.points.push(clamp(point));
        self.update_geometry(cx);
    }

    /// A marker dragged to a new place: one undo step, one preview.
    fn place_corner(&mut self, index: usize, point: NormalizedPoint, cx: &mut Context<Self>) {
        if index >= self.points.len() {
            return;
        }
        self.cancel_suggestion_for_manual_edit();
        self.push_undo();
        self.points[index] = clamp(point);
        self.update_geometry(cx);
    }

    fn clear_points(&mut self, cx: &mut Context<Self>) {
        self.cancel_suggestion_for_manual_edit();
        self.push_undo();
        self.points.clear();
        self.update_geometry(cx);
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.cancel_suggestion_for_manual_edit();
        if let Some(snapshot) = self.undo.pop() {
            self.replace_points(snapshot, cx);
        }
    }

    fn rotate_points_clockwise(&mut self, cx: &mut Context<Self>) {
        if self.points.len() != 4 {
            return;
        }
        self.cancel_suggestion_for_manual_edit();
        self.push_undo();
        let p = &self.points;
        let rotated = vec![p[3], p[0], p[1], p[2]];
        self.replace_points(rotated, cx);
    }

    fn push_undo(&mut self) {
        self.undo.push(self.points.clone());
    }

    fn replace_points(&mut self, points: Vec<NormalizedPoint>, cx: &mut Context<Self>) {
        self.points = points;
        self.update_geometry(cx);
    }

    fn build_annotation(&self, photo: &CameraPhoto, label: Label) -> CardAnnotation {
        let card_present = label == Label::Card;
        let saved = self.saved_annotation.as_ref();
        let corner = |index: usize| {
            if card_present { self.points.get(index).copied() } else { None }
        };
        let condition = self.capture_condition.trim();
        CardAnnotation {
            schema_version: saved.map_or(1, |saved| saved.schema_version),
            dataset_version: saved.map_or_else(|| "corners-v1".into(), |saved| saved.dataset_version.clone()),
            image_file: file_name(&photo.image_path),
            card_present,
            card_cut_off: label == Label::CutOff,
            corner_order: saved.map_or_else(
                || CameraAnnotationStore::CORNER_ORDER.iter().map(|corner| corner.to_string()).collect(),
                |saved| saved.corner_order.clone(),
            ),
            top_left: corner(0),
            top_right: corner(1),
            bottom_right: corner(2),
            bottom_left: corner(3),
            image_width: photo.image_width as i32,
            image_height: photo.image_height as i32,
            source_group: photo.source_group.clone(),
            capture_condition: (!condition.is_empty()).then(|| condition.to_string()),
            split: saved.and_then(|saved| saved.split.clone()),
            corner_convention: card_present.then(|| CameraAnnotationStore::CORNER_CONVENTION.to_string()),
        }
    }

    fn update_geometry(&mut self, cx: &mut Context<Self>) {
        let validation = CardGeometryService::validate(&self.points);
        self.geometry_is_valid = validation.is_valid;
        self.geometry_status = if let Some(label) = self.current_cornerless.filter(|_| self.points.is_empty()) {
            label.selected().into()
        } else if self.points.len() < 4 {
            format!("Next: {}", self.next_corner_name())
        } else {
            validation.message
        };
        self.drag_preview = None;
        if validation.is_valid
            && let Some(bitmap) = self.bitmap.clone()
        {
            match CardGeometryService::create_perspective_preview(&bitmap, &self.points) {
                Ok(preview) => self.set_preview(Some(images::from_rgba(preview)), cx),
                Err(error) => {
                    self.geometry_is_valid = false;
                    self.geometry_status = format!("Perspective preview failed: {error:#}");
                    self.set_preview(None, cx);
                }
            }
        } else {
            self.set_preview(None, cx);
        }
        cx.notify();
    }

    fn set_preview(&mut self, preview: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if preview.is_none() {
            self.preview_expanded = false;
        }
        let old = std::mem::replace(&mut self.preview, preview);
        images::release(old, cx);
    }

    // ---- Model suggestions -------------------------------------------------------------------------------------

    fn warm_up_model(&mut self, cx: &mut Context<Self>) {
        self.extractor_version = "Loading…".into();
        let services = self.services.clone();
        let work = rt::spawn(async move { services.extraction_corner_suggestions.warm_up().await });
        self.model_warmup = cx.spawn(async move |this, cx| {
            let version = work.await.unwrap_or_else(|_| "Unavailable".into());
            let _ = this.update(cx, |page, cx| {
                page.extractor_version = version;
                cx.notify();
            });
        });
    }

    fn suggest_current_photo(&mut self, cx: &mut Context<Self>) {
        let Some(photo) = self.current.clone() else {
            return;
        };
        if !self.use_model_suggestions || self.is_reviewing || !self.points.is_empty() {
            return;
        }
        self.cancel_pending_suggestion();
        let generation = self.suggestion_generation;
        let cancel = CancellationToken::new();
        self.suggestion_cancel = Some(cancel.clone());
        self.is_suggesting = true;
        self.suggestion_is_warning = false;
        self.suggestion_status = "Finding card corners with the current extraction model…".into();
        cx.notify();
        let services = self.services.clone();
        let (path, token) = (photo.image_path.clone(), cancel.clone());
        let work = rt::spawn(async move { services.extraction_corner_suggestions.suggest(&path, &token).await });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |page, cx| page.finish_suggestion(result, &photo, generation, &cancel, cx));
        })
        .detach();
    }

    fn finish_suggestion(
        &mut self,
        result: Result<ExtractionCornerSuggestion>,
        photo: &CameraPhoto,
        generation: u64,
        cancel: &CancellationToken,
        cx: &mut Context<Self>,
    ) {
        let mut snap_after = None;
        match result {
            Ok(result) => {
                let stale = cancel.is_cancelled()
                    || generation != self.suggestion_generation
                    || !self.use_model_suggestions
                    || !self.is_current(photo)
                    || !self.points.is_empty();
                if !stale {
                    self.model_warmup = Task::ready(());
                    self.extractor_version.clone_from(&result.model_version);
                    let version = short_version(&result.model_version);
                    let confidence = percent(result.presence_probability);
                    let validation = match &result.corners {
                        None => GeometryValidation {
                            is_valid: false,
                            message: result
                                .rejection_reason
                                .clone()
                                .unwrap_or_else(|| "The model did not return four usable corners.".into()),
                        },
                        Some(corners) => CardGeometryService::validate(corners),
                    };
                    match result.corners {
                        Some(corners) if validation.is_valid => {
                            self.push_undo();
                            self.replace_points(corners, cx);
                            self.suggestion_is_warning = !result.would_be_accepted;
                            self.suggestion_status = if result.would_be_accepted {
                                format!("Suggested corners · Card detected {confidence}")
                            } else {
                                format!(
                                    "Check corners from {version} · Card detected {confidence} · {}. Review carefully before saving.",
                                    friendly_reason(result.rejection_reason.as_deref())
                                )
                            };
                            // An accepted suggestion is snapped to the card edges with the extractor's full-resolution
                            // refiner. A low-confidence one keeps its warning; snapping corners in the wrong place won't
                            // help it.
                            if result.would_be_accepted {
                                snap_after = Some(format!("Suggested corners · Card detected {confidence}. "));
                            }
                        }
                        _ => {
                            self.suggestion_is_warning = true;
                            self.suggestion_status =
                                format!("No usable suggestion from {version}: {}", validation.message);
                        }
                    }
                }
            }
            Err(error) if is_cancelled(&error) && cancel.is_cancelled() => {}
            Err(error) => {
                if generation == self.suggestion_generation {
                    self.turn_off_suggestions(cx);
                    self.suggestion_is_warning = true;
                    self.suggestion_status =
                        format!("Model suggestions were turned off until the page is refreshed: {error:#}");
                }
            }
        }
        // Nothing cancelled or replaced this request meanwhile: it is still the pending one.
        if generation == self.suggestion_generation {
            self.suggestion_cancel = None;
            self.is_suggesting = false;
        }
        cx.notify();
        if let Some(prefix) = snap_after
            && self.is_current(photo)
            && self.can_snap_to_edges()
        {
            self.snap(prefix, cx);
        }
    }

    fn cancel_pending_suggestion(&mut self) {
        self.suggestion_generation += 1;
        if let Some(cancel) = self.suggestion_cancel.take() {
            cancel.cancel();
        }
        self.is_suggesting = false;
    }

    fn cancel_suggestion_for_manual_edit(&mut self) {
        self.cancel_pending_suggestion();
        if !self.use_model_suggestions {
            return;
        }
        self.suggestion_is_warning = false;
        self.suggestion_status = "Manual points kept. Model suggestions will run again on the next photo.".into();
    }

    fn turn_off_suggestions(&mut self, cx: &mut Context<Self>) {
        self.use_model_suggestions = false;
        cx.notify();
        self.model_warmup = Task::ready(());
        self.cancel_pending_suggestion();
        let services = self.services.clone();
        let _ = rt::spawn(async move {
            services.extraction_corner_suggestions.stop().await;
            Ok(())
        });
    }

    /// SnapToEdgesAsync. `prefix` keeps an automatic snap's suggestion details in front of the snap's own status.
    fn snap(&mut self, prefix: String, cx: &mut Context<Self>) {
        let Some(photo) = self.current.clone() else {
            return;
        };
        if self.points.len() != 4 {
            return;
        }
        self.cancel_pending_suggestion();
        let generation = self.suggestion_generation;
        let corners = self.points.clone();
        self.is_suggesting = true;
        self.suggestion_is_warning = false;
        self.suggestion_status = "Snapping corners to the card edges on the full-resolution photo…".into();
        cx.notify();
        let services = self.services.clone();
        let path = photo.image_path.clone();
        let work = rt::spawn(async move {
            services.extraction_corner_suggestions.refine(&path, &corners, &CancellationToken::new()).await
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |page, cx| page.finish_snap(result, &photo, generation, &prefix, cx));
        })
        .detach();
    }

    fn finish_snap(
        &mut self,
        result: Result<ExtractionCornerRefinement>,
        photo: &CameraPhoto,
        generation: u64,
        prefix: &str,
        cx: &mut Context<Self>,
    ) {
        match result {
            // A manual edit or photo change while the worker ran makes this result stale.
            Ok(_) if generation != self.suggestion_generation || !self.is_current(photo) => {}
            Ok(result) => match result.corners {
                Some(corners) if result.refiner_available => {
                    let validation = CardGeometryService::validate(&corners);
                    if !result.refined {
                        // The refiner fell back to the given points (low confidence or invalid result).
                        self.suggestion_is_warning = true;
                        self.suggestion_status = format!(
                            "{prefix}The refiner was not confident enough to move these corners. Zoom in and place them where the straight edges meet."
                        );
                    } else if !validation.is_valid {
                        self.suggestion_is_warning = true;
                        self.suggestion_status =
                            format!("{prefix}Snapped corners were rejected: {}", validation.message);
                    } else {
                        self.push_undo();
                        self.replace_points(corners, cx);
                        self.suggestion_status = format!(
                            "{prefix}Largest adjustment {} of the card diagonal.",
                            percent(result.maximum_shift)
                        );
                    }
                }
                _ => {
                    self.suggestion_is_warning = true;
                    self.suggestion_status = if result.refiner_available {
                        format!("{prefix}The refiner could not snap these corners; adjust them manually.")
                    } else {
                        format!(
                            "{prefix}{} has no corner refiner. Train a newer extractor to enable snapping.",
                            short_version(&result.model_version)
                        )
                    };
                }
            },
            Err(error) => {
                if generation == self.suggestion_generation {
                    self.suggestion_is_warning = true;
                    self.suggestion_status = format!("{prefix}Snap to card edges failed: {error:#}");
                }
            }
        }
        if generation == self.suggestion_generation {
            self.is_suggesting = false;
        }
        cx.notify();
    }

    fn is_current(&self, photo: &CameraPhoto) -> bool {
        self.current.as_ref().is_some_and(|current| same(current, photo))
    }

    // ---- Canvas ------------------------------------------------------------------------------------------------

    fn geometry(&self) -> Geometry {
        let (width, height) = self.current.as_ref().map_or((0, 0), |photo| (photo.image_width, photo.image_height));
        Geometry::new(self.canvas_bounds.get().size, width, height, self.view)
    }

    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        let origin = self.canvas_bounds.get().origin;
        (f32::from(position.x - origin.x), f32::from(position.y - origin.y))
    }

    /// The points as drawn: a dragged marker where the pointer has it.
    fn shown_points(&self) -> Vec<NormalizedPoint> {
        self.points
            .iter()
            .enumerate()
            .map(|(index, point)| match &self.drag {
                Some(drag) if drag.index == index => drag.point,
                _ => *point,
            })
            .collect()
    }

    fn zoom_by(&mut self, factor: f32, cx: &mut Context<Self>) {
        let geometry = self.geometry();
        self.view = geometry.zoom_at(factor, geometry.center());
        cx.notify();
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.view = View::FIT;
        cx.notify();
    }

    fn mouse_down(&mut self, button: MouseButton, position: Point<Pixels>, cx: &mut Context<Self>) {
        let geometry = self.geometry();
        if !self.has_photo() || self.is_loading_workspace || geometry.fit_w == 0. {
            return;
        }
        let at = self.local(position);
        match button {
            MouseButton::Right | MouseButton::Middle => {
                if self.view.zoom > 1. {
                    self.pan = Some(at);
                    cx.notify();
                }
            }
            // A save or move in flight would drop the edit when the next photo replaces this one.
            MouseButton::Left if self.is_busy => {}
            MouseButton::Left => {
                let shown: Vec<(f32, f32)> =
                    self.shown_points().into_iter().map(|point| geometry.to_canvas(point)).collect();
                if let Some(hit) = shown.iter().position(|point| (point.0 - at.0).hypot(point.1 - at.1) <= HIT_RADIUS) {
                    self.selected = Some(hit);
                    let offset = (shown[hit].0 - at.0, shown[hit].1 - at.1);
                    self.drag = Some(Drag { index: hit, point: self.points[hit], from: at, offset, moved: false });
                    cx.notify();
                    return;
                }
                let point = geometry.to_photo(at.0, at.1);
                if self.points.len() >= 4 || !(0.0..=1.0).contains(&point.x) || !(0.0..=1.0).contains(&point.y) {
                    return;
                }
                self.selected = Some(self.points.len());
                self.add_point(point, cx);
            }
            _ => {}
        }
    }

    fn mouse_move(&mut self, position: Point<Pixels>, pressed: Option<MouseButton>, cx: &mut Context<Self>) {
        if self.drag.is_none() && self.pan.is_none() {
            return;
        }
        // A release the window never saw ends the drag as a cancel would.
        if pressed.is_none() {
            self.end_pointer(cx);
            return;
        }
        let at = self.local(position);
        let geometry = self.geometry();
        if let Some(drag) = &mut self.drag {
            if drag.moved || (at.0 - drag.from.0).hypot(at.1 - drag.from.1) > DRAG_THRESHOLD {
                drag.point = clamp(geometry.to_photo(at.0 + drag.offset.0, at.1 + drag.offset.1));
                drag.moved = true;
                self.preview_drag(cx);
                cx.notify();
            }
        } else if let Some(last) = self.pan.replace(at) {
            let view = self.view;
            self.view = geometry.clamp(View { x: view.x + at.0 - last.0, y: view.y + at.1 - last.1, ..view });
            cx.notify();
        }
    }

    // One small warp at a time. A fast drag replaces the next sample, never queues more work.
    fn preview_drag(&mut self, cx: &mut Context<Self>) {
        if self.hide_preview || self.drag_preview.is_some() || self.points.len() != 4 {
            return;
        }
        let Some(bitmap) = self.bitmap.clone() else { return };
        let points = self.shown_points();
        self.drag_preview = Some(cx.spawn(async move |this, cx| {
            let sample = points.clone();
            let preview = rt::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    // Keep the same aspect ratio when the full-resolution preview replaces the drag sample.
                    CardGeometryService::create_perspective_crop(
                        &bitmap,
                        &sample,
                        CardGeometryService::PREVIEW_WIDTH * 3 / 10,
                        CardGeometryService::PREVIEW_HEIGHT * 3 / 10,
                    )
                })
                .await?
            })
            .await;
            let _ = this.update(cx, |page, cx| {
                page.drag_preview = None;
                if page.drag.is_none() {
                    return;
                }
                page.set_preview(preview.ok().map(images::from_rgba), cx);
                if page.shown_points() != points {
                    page.preview_drag(cx);
                }
                cx.notify();
            });
        }));
    }

    fn mouse_up(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            if drag.moved {
                self.place_corner(drag.index, drag.point, cx);
            }
            cx.notify();
        }
        self.end_pointer(cx);
    }

    /// Ends a drag or a pan.
    fn end_pointer(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.drag.take() {
            if drag.moved {
                self.update_geometry(cx);
            }
            cx.notify();
        }
        if self.pan.take().is_some() {
            cx.notify();
        }
    }

    fn scroll(&mut self, position: Point<Pixels>, delta: ScrollDelta, cx: &mut Context<Self>) {
        let delta_y = f32::from(delta.pixel_delta(px(20.)).y);
        if !self.has_photo() || delta_y == 0. {
            return;
        }
        // Scrolling up (content moving down) zooms in.
        let factor = if delta_y > 0. { WHEEL_STEP } else { 1. / WHEEL_STEP };
        self.view = self.geometry().zoom_at(factor, self.local(position));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        let key = keystroke.key.to_lowercase();
        let typed = keystroke.key_char.as_deref().unwrap_or("");
        if self.preview_expanded {
            if key == "escape" {
                self.preview_expanded = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if modifiers.control && key == "z" {
            cx.stop_propagation();
            if self.can_undo() {
                self.undo(cx);
            }
            return;
        }
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let plus = typed == "+" || key == "+" || key == "=";
        let minus = typed == "-" || key == "-";
        // A held key browses and zooms, but never saves or labels photo after photo unseen.
        if event.is_held && !(key == "left" || key == "right" || plus || minus) {
            return;
        }
        match key.as_str() {
            // A focused button takes Enter itself.
            "enter" => {
                if self.focus.is_focused(window) && self.can_save() {
                    self.save(Label::Card, cx);
                }
            }
            "n" if self.can_use_photo() => self.save(Label::NoCard, cx),
            "c" if self.can_use_photo() => self.save(Label::CutOff, cx),
            "s" if self.can_use_photo() => self.skip(cx),
            "right" if self.can_move(1) => self.move_through_queue(1, cx),
            "left" if self.can_move(-1) => self.move_through_queue(-1, cx),
            "r" if self.can_rotate() => self.rotate_points_clockwise(cx),
            "delete" | "backspace" if self.can_clear() => self.clear_points(cx),
            "e" if self.can_snap_to_edges() => self.snap(String::new(), cx),
            "0" => self.reset_zoom(cx),
            _ if plus => self.zoom_by(BUTTON_STEP, cx),
            _ if minus => self.zoom_by(1. / BUTTON_STEP, cx),
            "n" | "c" | "s" | "right" | "left" | "r" | "delete" | "backspace" | "e" => {}
            _ => return,
        }
        cx.stop_propagation();
    }

    fn toggle_tag(&mut self, tag: &str, cx: &mut Context<Self>) {
        let mut chosen = condition_tags(&self.capture_condition);
        if let Some(index) = chosen.iter().position(|chosen| chosen == tag) {
            chosen.remove(index);
        } else {
            chosen.push(tag.to_string());
        }
        self.capture_condition = shown_tags(&self.capture_condition)
            .into_iter()
            .filter(|tag| chosen.contains(tag))
            .collect::<Vec<_>>()
            .join(", ");
        cx.notify();
    }

    // ---- Rendering ---------------------------------------------------------------------------------------------

    fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = Scene {
            image: self.photo_image.clone(),
            image_width: self.current.as_ref().map_or(0, |photo| photo.image_width),
            image_height: self.current.as_ref().map_or(0, |photo| photo.image_height),
            view: self.view,
            points: self.shown_points(),
            selected: self.selected,
        };
        let grabbing = self.drag.is_some() || self.pan.is_some();
        let bounds_cell = self.canvas_bounds.clone();
        let page = cx.entity().downgrade();
        let focus = self.focus.clone();
        let loading = self.is_loading_workspace;

        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(annotation_canvas::RADIUS))
            .bg(theme::color_alpha(0x00000080))
            .child(
                canvas(
                    move |bounds, window, _| {
                        bounds_cell.set(bounds);
                        window.insert_hitbox(bounds, HitboxBehavior::Normal)
                    },
                    move |bounds, hitbox, window, cx| {
                        window.set_cursor_style(
                            if grabbing { CursorStyle::ClosedHand } else { CursorStyle::Crosshair },
                            &hitbox,
                        );
                        annotation_canvas::paint(&scene, bounds, window, cx);

                        let (down_page, down_hitbox) = (page.clone(), hitbox.clone());
                        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble || !down_hitbox.is_hovered(window) {
                                return;
                            }
                            focus.focus(window, cx);
                            let _ = down_page.update(cx, |page, cx| page.mouse_down(event.button, event.position, cx));
                        });
                        let move_page = page.clone();
                        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ = move_page
                                    .update(cx, |page, cx| page.mouse_move(event.position, event.pressed_button, cx));
                            }
                        });
                        let up_page = page.clone();
                        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                            if phase == DispatchPhase::Bubble {
                                let _ = up_page.update(cx, |page, cx| page.mouse_up(cx));
                            }
                        });
                        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                                let _ = page.update(cx, |page, cx| page.scroll(event.position, event.delta, cx));
                            }
                        });
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .when(loading, |el| {
                el.child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .bg(theme::color_alpha(0x0B061099))
                        .child(Spinner::new().color(theme::violet()))
                        .child(ui::muted("Loading workspace…")),
                )
            })
    }

    fn render_toolbars(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let toolbar = || {
            h_flex()
                .flex_none()
                .gap(px(4.))
                .p(px(4.))
                .rounded_full()
                .bg(theme::glass())
                .border_1()
                .border_color(theme::hairline())
                .occlude()
        };
        let edit = toolbar()
            .id("annotator-edit-toolbar")
            .child(
                ui::icon_button("annotator-undo", IconName::Undo2, "Undo (Ctrl+Z)")
                    .disabled(!self.can_undo())
                    .on_click(cx.listener(|page, _, _, cx| page.undo(cx))),
            )
            .child(
                ui::icon_button(
                    "annotator-rotate",
                    IconName::RotateCw,
                    "Rotate the corner labels clockwise (R): TopLeft goes to the old BottomLeft. Press twice if off by two.",
                )
                .disabled(!self.can_rotate())
                .on_click(cx.listener(|page, _, _, cx| page.rotate_points_clockwise(cx))),
            )
            .child(
                ui::icon_button("annotator-clear", IconName::Eraser, "Clear all points (Del)")
                    .disabled(!self.can_clear())
                    .on_click(cx.listener(|page, _, _, cx| page.clear_points(cx))),
            )
            .child(
                ui::icon_button(
                    "annotator-snap",
                    IconName::Magnet,
                    "Snap the points to the card's edges with the trained corner refiner (E). Check the result before saving.",
                )
                .disabled(!self.can_snap_to_edges())
                .on_click(cx.listener(|page, _, _, cx| page.snap(String::new(), cx))),
            );
        let zoom = toolbar()
            .id("annotator-zoom-toolbar")
            .child(
                ui::icon_button("annotator-zoom-out", IconName::ZoomOut, "Zoom out (−)")
                    .on_click(cx.listener(|page, _, _, cx| page.zoom_by(1. / BUTTON_STEP, cx))),
            )
            .child(
                div()
                    .w(px(40.))
                    .text_center()
                    .font_family(theme::MONO_FONT)
                    .text_size(px(12.))
                    .text_color(theme::text_muted())
                    .child(format!("{}%", (self.view.zoom * 100.).round())),
            )
            .child(
                ui::icon_button("annotator-fit", IconName::Maximize2, "Fit photo to view (0)")
                    .on_click(cx.listener(|page, _, _, cx| page.reset_zoom(cx))),
            )
            .child(
                ui::icon_button("annotator-zoom-in", IconName::ZoomIn, "Zoom in (+)")
                    .on_click(cx.listener(|page, _, _, cx| page.zoom_by(BUTTON_STEP, cx))),
            );
        [edit.into_any_element(), zoom.into_any_element()]
    }

    fn expand_preview(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.preview_expanded = true;
        cx.notify();
    }

    fn render_rail(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Give the crop the remaining height above the pinned actions. Keep the detail tiles
        // in their physical corner positions so it's clear which point a click will zoom to.
        let viewport = window.viewport_size();
        let rail_width = (f32::from(viewport.width) * 0.375).clamp(350., 780.);
        let side = (rail_width * 0.18).round().min(130.);
        let min_height = (f32::from(viewport.height) * 0.45).clamp(290., 400.);
        let points = self.shown_points();
        let detail = |i: usize| {
            let p = points[i];
            let bitmap = self.bitmap.as_ref().unwrap();
            let scale = side / (bitmap.width().min(bitmap.height()) as f32 * 0.13);
            let (w, h) = (bitmap.width() as f32 * scale, bitmap.height() as f32 * scale);
            div()
                .id(("corner-detail", i))
                .relative()
                .overflow_hidden()
                .size(px(side))
                .rounded(px(7.))
                .border_1()
                .border_color(if self.selected == Some(i) { theme::success() } else { theme::accent_border() })
                .cursor_pointer()
                .hover(|style| style.border_color(theme::success()))
                .child(
                    img(self.photo_image.clone().unwrap())
                        .absolute()
                        .w(px(w))
                        .h(px(h))
                        .left(px(side / 2. - p.x as f32 * w))
                        .top(px(side / 2. - p.y as f32 * h)),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(side / 2. - 4.))
                        .top(px(side / 2. - 4.))
                        .size(px(8.))
                        .rounded_full()
                        .border_1()
                        .border_color(theme::success()),
                )
                .on_click(cx.listener(move |page, _, _, cx| {
                    let Some(p) = page.points.get(i).copied() else {
                        return;
                    };
                    let g = page.geometry();
                    page.view = g.clamp(View {
                        zoom: 3.,
                        x: (0.5 - p.x as f32) * g.fit_w * 3.,
                        y: (0.5 - p.y as f32) * g.fit_h * 3.,
                    });
                    page.selected = Some(i);
                    cx.notify();
                }))
        };
        let crop = match self.preview.clone() {
            Some(image) => straightened_card(image),
            None => ui::image_well(None, &self.geometry_status),
        };
        let preview = h_flex()
            .flex_1()
            .min_h(px(min_height))
            .gap(px(14.))
            .child(crop.id("straightened-card").flex_1().min_w_0().h_full().when(self.preview.is_some(), |el| {
                el.cursor_pointer()
                    .hover(|style| style.border_color(theme::violet()))
                    .on_click(cx.listener(Self::expand_preview))
            }))
            .when(points.len() == 4 && self.photo_image.is_some() && self.bitmap.is_some(), |el| {
                el.child(
                    v_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(h_flex().gap(px(5.)).child(detail(0)).child(detail(1)))
                        .child(h_flex().gap(px(5.)).child(detail(3)).child(detail(2)))
                        .child(ui::dim("Corner detail").text_size(px(11.))),
                )
            });

        // Stored comma-separated in CaptureCondition; training reports accuracy per tag. A condition typed before the
        // chips existed shows as a chip of its own, so tagging the photo doesn't drop it.
        let chosen = condition_tags(&self.capture_condition);
        let chips = shown_tags(&self.capture_condition).into_iter().enumerate().map(|(index, tag)| {
            let checked = chosen.contains(&tag);
            let label = tag.clone();
            chip(("annotator-tag", index), tag.replace('-', " "), checked)
                .on_click(cx.listener(move |page, _, _, cx| page.toggle_tag(&label, cx)))
        });

        let controls = v_flex()
            .flex_none()
            .child(sync_ui::row().my(px(8.)).child(sync_ui::heading("Conditions", 17.)).child(ui::dim("Optional")))
            .child(h_flex().flex_wrap().gap(px(4.)).children(chips));
        let footer = v_flex()
            .flex_none()
            .gap(px(6.))
            .mt(px(12.))
            .child(
                ui::primary_button("annotator-save", "Save & next", Some(IconName::Check))
                    .h(px(42.))
                    .w_full()
                    .disabled(!self.can_save())
                    .on_click(cx.listener(|page, _, _, cx| page.save(Label::Card, cx))),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        ui::secondary_button("annotator-skip", "Skip", Some(IconName::SkipForward))
                            .flex_1()
                            .disabled(!self.can_use_photo())
                            .on_click(cx.listener(|page, _, _, cx| page.skip(cx))),
                    )
                    .child(
                        ui::secondary_button("annotator-no-card", "No card", Some(IconName::SquareX))
                            .flex_1()
                            .disabled(!self.can_use_photo())
                            .on_click(cx.listener(|page, _, _, cx| page.save(Label::NoCard, cx))),
                    )
                    .child(
                        ui::secondary_button("annotator-cut-off", "Cut off", Some(IconName::Crop))
                            .flex_1()
                            .disabled(!self.can_use_photo())
                            .tooltip("A card whose corners can't all be placed: kept, but left out of training")
                            .on_click(cx.listener(|page, _, _, cx| page.save(Label::CutOff, cx))),
                    ),
            );
        review::inspector(window)
            .when(!self.hide_preview, |el| el.w(px(rail_width)))
            .child(
                sync_ui::row().flex_none().child(sync_ui::heading("Straightened card", 20.)).child(
                    h_flex()
                        .gap(px(4.))
                        .when(!self.hide_preview && self.preview.is_some(), |el| {
                            el.child(
                                ui::icon_button("expand-preview", IconName::Maximize2, "Enlarge straightened card")
                                    .on_click(cx.listener(Self::expand_preview)),
                            )
                        })
                        .child(
                            ui::icon_button(
                                "preview",
                                if self.hide_preview { IconName::Eye } else { IconName::EyeOff },
                                "Toggle preview",
                            )
                            .on_click(cx.listener(|page, _, _, cx| {
                                page.hide_preview = !page.hide_preview;
                                cx.notify();
                            })),
                        ),
                ),
            )
            .child(
                v_flex()
                    .id("annotator-details")
                    .flex_1()
                    .min_h_0()
                    .gap(px(8.))
                    .overflow_y_scroll()
                    .when(!self.hide_preview, |el| el.child(preview))
                    .child(controls),
            )
            .child(footer)
    }
}

fn straightened_card(image: Arc<RenderImage>) -> Div {
    ui::image_well_frame().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                // Frame the fitted crop, including during a drag, without covering any edge pixels.
                let strip = px(4.);
                let card = ObjectFit::Contain.get_bounds(bounds.inset(strip), image.size(0));
                window.paint_quad(fill(card.dilate(strip), white()));
                let _ = window.paint_image(bounds, card, Corners::default(), image, 0, false);
            },
        )
        .size_full(),
    )
}

impl Render for AnnotatorPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy;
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
        );
        let actions = vec![
            Switch::new("annotator-named-only")
                .label("Named only")
                .checked(self.named_only)
                .disabled(busy)
                .mr(px(8.))
                .on_change(cx.listener(|page, checked: &bool, _, cx| page.set_named_only(*checked, cx)))
                .into_any_element(),
            Switch::new("annotator-newest-first")
                .label("Newest first")
                .checked(self.newest_first)
                .mr(px(8.))
                .on_change(cx.listener(|page, checked: &bool, _, cx| page.set_newest_first(*checked, cx)))
                .into_any_element(),
            ui::secondary_button(
                "annotator-review",
                if self.is_reviewing { "Back to pending" } else { "Review saved" },
                Some(IconName::ListChecks),
            )
            .disabled(busy)
            .on_click(cx.listener(|page, _, _, cx| {
                page.queue_options = false;
                if page.is_reviewing { page.refresh(cx) } else { page.review_annotated(cx) }
            }))
            .into_any_element(),
            ui::secondary_button("annotator-import", "Import folder", Some(IconName::FolderPlus))
                .disabled(busy)
                .on_click(cx.listener(|page, _, _, cx| page.import_folders(cx)))
                .into_any_element(),
        ];
        let index = self
            .current
            .as_ref()
            .and_then(|current| self.pending.iter().position(|photo| photo.image_path == current.image_path));
        let position = review::QueuePosition { index, count: self.pending.len(), busy: self.is_busy };
        let header = review::header(
            "Mark Corners",
            format!(
                "Card Finder · {}",
                if self.use_model_suggestions { &self.extractor_version } else { "Suggestions off" }
            ),
            h_flex()
                .child(library)
                .child(review::options(self.queue_options).disabled(self.current.is_none()).on_click(cx.listener(
                    |page, _, _, cx| {
                        page.queue_options = !page.queue_options;
                        cx.notify();
                    },
                )))
                .child(review::refresh(busy).on_click(cx.listener(|page, _, _, cx| page.refresh(cx)))),
            window,
        );
        let help = "Start at the top left and click clockwise where the straight edges meet. Exclude sleeves. Click a detail to zoom.";
        let caption = if self.is_reviewing {
            Some(self.review_position())
        } else {
            index.is_none().then(|| self.queue_summary())
        };
        // Progress and warnings use the existing single-line footer, never space beside the crop.
        let mut status = self.status.clone();
        if self.has_photo() && !busy {
            let detail = if self.is_suggesting || self.suggestion_is_warning {
                Some(&self.suggestion_status)
            } else if self.hide_preview && !self.geometry_is_valid {
                Some(&self.geometry_status)
            } else {
                None
            };
            if let Some(detail) = detail {
                status.push_str(" · ");
                status.push_str(detail);
            }
        }
        let bar = sync_ui::row()
            .flex_none()
            .h(px(30.))
            .child(position.navigation(caption, Self::move_through_queue, cx))
            .when_some(self.current_card_name.clone(), |el, name| el.child(ui::muted(name).truncate().min_w_0()))
            .when(self.geometry_is_valid, |el| {
                let tone = if self.suggestion_is_warning { ui::Tone::Warning } else { ui::Tone::Success };
                el.child(ui::status_pill(tone, "4 corners"))
            })
            .child(ui::icon_button("corner-help", IconName::Info, help).small());
        let stage = review::work()
            .child(bar)
            .child(review::desk().child(self.render_canvas(cx)))
            .child(h_flex().justify_between().flex_none().children(self.render_toolbars(cx)))
            .when(self.has_photo(), |el| {
                el.child(
                    ui::file_name_link(
                        self.current_file_name.clone(),
                        self.current.as_ref().map(|photo| photo.image_path.clone()),
                    )
                    .text_size(px(12.))
                    .text_color(theme::text_muted())
                    .overflow_hidden(),
                )
            });
        const SHORTCUTS: &str = "Enter   Save and continue     ·     S   Skip     ·     ← →   Browse\nN   No card     ·     C   Cut off     ·     R   Rotate\nCtrl+Z   Undo     ·     Delete   Clear     ·     E   Snap to edges\n+ / −   Zoom     ·     0   Reset zoom     ·     Right-drag   Pan";
        review::page("annotator")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(header)
            .when(self.queue_options || !self.has_photo(), |el| el.child(review::toolbar().children(actions)))
            .child(if self.has_photo() || self.is_loading_workspace {
                review::workspace().child(stage).child(self.render_rail(window, cx))
            } else {
                review::workspace().items_center().justify_center().child(ui::empty_state(
                    IconName::VectorSquare,
                    if self.is_reviewing { "No saved annotations in this view" } else { "No corners pending" },
                    Some(&self.status),
                ))
            })
            .child(review::footer(status, SHORTCUTS))
            .when_some(self.preview.clone().filter(|_| self.preview_expanded), |el, preview| {
                el.child(
                    div()
                        .id("expanded-straightened-card")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .overflow_hidden()
                        .occlude()
                        .bg(theme::color_alpha(0x090610F5))
                        .p(px(16.))
                        .cursor_pointer()
                        .child(straightened_card(preview).size_full())
                        .child(
                            h_flex()
                                .absolute()
                                .top(px(16.))
                                .right(px(16.))
                                .gap(px(6.))
                                .child(ui::dim("Esc"))
                                .child(ui::icon(IconName::X)),
                        )
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.preview_expanded = false;
                            cx.notify();
                        })),
                )
            })
    }
}

/// A condition tag that ticks on and off (Mantine's outline Chip).
fn chip(id: impl Into<ElementId>, label: String, checked: bool) -> Stateful<Div> {
    h_flex()
        .id(id)
        .gap(px(4.))
        .h(px(24.))
        .px(px(10.))
        .rounded_full()
        .border_1()
        .text_size(px(12.))
        .cursor_pointer()
        .map(|el| {
            if checked {
                el.border_color(theme::violet()).bg(theme::tint()).text_color(theme::text())
            } else {
                el.border_color(theme::color_alpha(0xFFFFFF24))
                    .text_color(theme::text_muted())
                    .hover(|el| el.bg(theme::color_alpha(0xFFFFFF0A)))
            }
        })
        .when(checked, |el| el.child(ui::icon(IconName::Check).small().text_color(theme::violet())))
        .child(label)
}

fn condition_tags(value: &str) -> Vec<String> {
    value.split(',').map(str::trim).filter(|tag| !tag.is_empty()).map(str::to_string).collect()
}

/// The standard tags, then any other the photo carries.
fn shown_tags(value: &str) -> Vec<String> {
    let mut tags: Vec<String> = CONDITION_TAGS.iter().map(|tag| tag.to_string()).collect();
    tags.extend(condition_tags(value).into_iter().filter(|tag| !CONDITION_TAGS.contains(&tag.as_str())));
    tags
}

/// Loads a photo off the UI thread (PreparePhoto).
fn prepare(
    services: &Arc<Services>,
    photo: CameraPhoto,
    reviewing: bool,
) -> impl Future<Output = Result<Prepared>> + use<> {
    let store = services.store_for(&photo.image_path).clone();
    let lookup = services.card_catalogue_lookup.clone();
    rt::spawn(async move {
        let oracle_id =
            store.try_load_identity(&photo.image_path).filter(is_named).and_then(|identity| identity.oracle_id);
        let card_name = match oracle_id {
            Some(oracle_id) => lookup.find(&oracle_id, None, None).await.ok().flatten().map(|card| card.name),
            None => None,
        };
        tokio::task::spawn_blocking(move || -> Result<Prepared> {
            let bitmap = deckino_core::camera_annotation_store::decode_photo(&photo.image_path)?.into_rgba8();
            let saved = if reviewing { store.try_load(&photo.annotation_path) } else { None };
            let shown = images::from_rgba(bitmap.clone());
            Ok(Prepared { photo, bitmap: Arc::new(bitmap), shown, saved, card_name })
        })
        .await?
    })
}

/// Named on Identify Card: the card identifier trains on it once its corners are drawn too.
fn is_named(identity: &CardIdentity) -> bool {
    identity.oracle_id.is_some()
        && matches!(identity.status.as_str(), CardIdentityStatus::CONFIRMED | CardIdentityStatus::CORRECTED)
}

/// Photo paths compare case-insensitively, as on Windows.
fn key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn same(a: &CameraPhoto, b: &CameraPhoto) -> bool {
    key(&a.image_path) == key(&b.image_path)
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn clamp(point: NormalizedPoint) -> NormalizedPoint {
    NormalizedPoint::new(point.x.clamp(0., 1.), point.y.clamp(0., 1.))
}

fn short_version(version: &str) -> String {
    if version.chars().count() <= 28 {
        version.to_string()
    } else {
        version.chars().take(28).collect::<String>() + "…"
    }
}

fn friendly_reason(reason: Option<&str>) -> String {
    match reason {
        Some("presence_below_threshold") => "below the serving confidence threshold".into(),
        Some("ambiguous_card_geometry") => "ambiguous corner candidates".into(),
        Some("invalid_quadrilateral") => "invalid predicted geometry".into(),
        None | Some("") => "production checks did not accept it".into(),
        Some(reason) => reason.replace('_', " "),
    }
}

/// C#'s "P1".
fn percent(value: f64) -> String {
    format!("{:.1}%", value * 100.)
}
