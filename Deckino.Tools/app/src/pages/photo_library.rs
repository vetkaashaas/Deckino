//! Photo Library (PhotoLibraryViewModel + PhotoLibrary.tsx): every imported camera photo, filtered, searched and
//! paged, ticked for deletion, viewed full size, and photos or folders dropped from Explorer imported. Two tabs: the
//! training photos and the model benchmark's (camera/benchmark, which no trainer reads); unlabelled training photos
//! move to the benchmark from here.

use deckino_core::n0;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use deckino_core::camera_annotation::{CameraDeleteResult, CameraImportResult, CameraPhoto};
use deckino_core::camera_annotation_store::{CameraAnnotationStore, DEFAULT_THUMBNAIL_SIZE};
use deckino_core::services::Services;
use futures::StreamExt;
use futures::channel::oneshot;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::pagination::Pagination;
use gpui_kit::component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use super::{annotation_ui as desk, sync_ui};
use crate::shell::PageEntry;
use crate::ui::{self, IconName};
use crate::{events, images, rt, theme};

const PAGE_SIZE: usize = 60;
const FILTERS: [&str; 12] = [
    "All",
    "Needs corners",
    "Needs card",
    "Needs set",
    "No card",
    "Set reviewed",
    "Corners done",
    "Cut off",
    "Unreadable",
    "Set unclear",
    "Proxy",
    "Unknown",
];
#[derive(Default)]
struct Review {
    step: &'static str,
    name: String,
    printing: Option<String>,
}

struct LibraryScan {
    photos: Vec<CameraPhoto>,
    reviews: HashMap<PathBuf, Review>,
}

fn review(
    store: &CameraAnnotationStore,
    photo: &CameraPhoto,
    labels: &mut Vec<(String, Option<String>)>,
    paths: &mut Vec<PathBuf>,
) -> &'static str {
    use deckino_core::camera_annotation::CardIdentityStatus;
    if !photo.is_annotated || photo.has_invalid_annotation {
        return "Needs corners";
    }
    let Some(annotation) = store.try_load(&photo.annotation_path) else { return "Unknown" };
    if annotation.card_cut_off {
        return "Cut off";
    }
    if !annotation.card_present {
        return "No card";
    }
    let Some(id) = store.try_load_identity(&photo.image_path) else {
        return if photo.identity_path().exists() { "Unknown" } else { "Needs card" };
    };
    match id.status.as_str() {
        CardIdentityStatus::NOT_A_CARD => "No card",
        CardIdentityStatus::UNREADABLE => "Unreadable",
        CardIdentityStatus::CONFIRMED | CardIdentityStatus::CORRECTED if id.reviewed_utc.is_some() => {
            if let Some(oracle) = &id.oracle_id {
                let reviewed = id.printing_reviewed_utc.is_some()
                    && id.printing_proxy_utc.is_none()
                    && id.printing_unreadable_utc.is_none();
                labels.push((
                    oracle.to_ascii_lowercase(),
                    id.printing_id.as_ref().filter(|_| reviewed).map(|p| p.to_ascii_lowercase()),
                ));
                paths.push(photo.image_path.clone());
            }
            if id.printing_proxy_utc.is_some() {
                "Proxy"
            } else if id.printing_unreadable_utc.is_some() {
                "Set unclear"
            } else if id.printing_id.is_none() {
                "Needs card"
            } else if id.printing_reviewed_utc.is_some() {
                "Set reviewed"
            } else {
                "Needs set"
            }
        }
        _ => "Needs card",
    }
}
/// Thumbnails kept in memory; past this only the current page's stay.
const THUMBNAIL_CACHE: usize = 240;
/// Thumbnails decoded at once (a photo decodes at up to 2048 px).
const THUMBNAIL_LOADS: usize = 4;
const TILE_WIDTH: f32 = 150.;
const TILE_GAP: f32 = 12.;

pub fn entry(services: Arc<Services>, window: &mut Window, cx: &mut App) -> PageEntry {
    let view = cx.new(|cx| PhotoLibraryPage::new(services, window, cx));
    let opened = view.clone();
    PageEntry {
        key: "photoLibrary",
        name: "Photo Library".into(),
        icon: IconName::Image,
        view: view.into(),
        opened: Some(Rc::new(move |window, cx| {
            opened.update(cx, |page, cx| {
                page.focus.focus(window, cx);
                page.refresh(cx);
            })
        })),
        left: None,
    }
}

struct PhotoLibraryPage {
    services: Arc<Services>,
    /// The Benchmark tab: the model benchmark's photos instead of the training photos.
    benchmark: bool,
    all_photos: Vec<CameraPhoto>,
    reviews: HashMap<PathBuf, Review>,
    focus: FocusHandle,
    inspected: Option<PathBuf>,
    counts: HashMap<&'static str, usize>,
    newest_first: bool,
    show_delete: bool,
    /// Keys (`selection_key`) of the ticked photos, across pages and filters.
    selected: HashSet<String>,
    page_items: Vec<CameraPhoto>,
    active_filter: &'static str,
    search: Entity<InputState>,
    // File search: several names or paths separated by spaces, commas or new lines match any of them.
    search_text: String,
    search_commit: Task<()>,
    current_page: usize,
    total_pages: usize,
    matching_count: usize,
    status: String,
    busy: bool,
    /// None: the thumbnail could not be made.
    thumbnails: HashMap<PathBuf, Option<Arc<RenderImage>>>,
    loading: HashSet<PathBuf>,
    thumbnail_gate: Arc<tokio::sync::Semaphore>,
    warm_next: Option<CancellationToken>,
    grid_width: Pixels,
    scroll: UniformListScrollHandle,
    viewing: Option<CameraPhoto>,
    viewer_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

/// Paths compare ignoring case, as Windows does.
fn selection_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// The library's scan, off the UI thread: every photo and how many image files could not be read.
async fn scan(services: Arc<Services>, store: Arc<CameraAnnotationStore>) -> anyhow::Result<(LibraryScan, usize)> {
    rt::spawn(async move {
        tokio::task::spawn_blocking(move || {
            let (photos, skipped) = store.scan_photos()?;
            let mut ids = Vec::new();
            let mut paths = Vec::new();
            let mut reviews: HashMap<_, _> = photos
                .iter()
                .map(|photo| {
                    let step = review(&store, photo, &mut ids, &mut paths);
                    (photo.image_path.clone(), Review { step, ..Default::default() })
                })
                .collect();
            match services.card_catalogue_lookup.photo_labels(&ids) {
                Ok(labels) => {
                    for (path, (name, printing)) in paths.into_iter().zip(labels) {
                        if let Some(review) = reviews.get_mut(&path) {
                            review.name = name;
                            review.printing = printing;
                        }
                    }
                }
                Err(error) => {
                    services.log.error("ui", "Could not look up photo labels. Showing filenames.", Some(&error))
                }
            }
            Ok((LibraryScan { photos, reviews }, skipped))
        })
        .await?
    })
    .await
}

impl PhotoLibraryPage {
    fn new(services: Arc<Services>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Card, set or file"));
        // Typing commits after a pause; leaving the field or Enter commits at once.
        let subscriptions = vec![cx.subscribe_in(&search, window, |page, state, event: &InputEvent, _, cx| {
            let value = state.read(cx).value().to_string();
            match event {
                InputEvent::Change => {
                    page.search_commit = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(Duration::from_millis(300)).await;
                        let _ = this.update(cx, |page, cx| page.set_search(value, cx));
                    });
                }
                InputEvent::Blur | InputEvent::PressEnter { .. } => {
                    page.search_commit = Task::ready(());
                    page.set_search(value, cx);
                }
                _ => {}
            }
        })];
        Self {
            services,
            benchmark: false,
            all_photos: Vec::new(),
            selected: HashSet::new(),
            page_items: Vec::new(),
            active_filter: "All",
            reviews: HashMap::new(),
            focus: cx.focus_handle(),
            inspected: None,
            counts: Default::default(),
            newest_first: true,
            show_delete: false,
            search,
            search_text: String::new(),
            search_commit: Task::ready(()),
            current_page: 1,
            total_pages: 1,
            matching_count: 0,
            status: "Open the library to scan imported photos.".into(),
            busy: false,
            thumbnails: HashMap::new(),
            loading: HashSet::new(),
            thumbnail_gate: Arc::new(tokio::sync::Semaphore::new(THUMBNAIL_LOADS)),
            warm_next: None,
            grid_width: px(0.),
            scroll: UniformListScrollHandle::new(),
            viewing: None,
            viewer_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn has_matches(&self) -> bool {
        self.matching_count > 0 && !self.busy
    }

    fn has_selection(&self) -> bool {
        !self.selected.is_empty() && !self.busy
    }

    /// The tab's store: the training photos or the benchmark's.
    fn store(&self) -> Arc<CameraAnnotationStore> {
        self.services.photo_store(self.benchmark).clone()
    }

    fn open_photos_folder(&self) {
        let root = self.store().imports_root().to_path_buf();
        // The benchmark's folder exists once a photo is in it.
        let _ = std::fs::create_dir_all(&root);
        events::open_folder(&root);
    }

    fn set_tab(&mut self, benchmark: bool, cx: &mut Context<Self>) {
        if self.busy || benchmark == self.benchmark {
            return;
        }
        self.benchmark = benchmark;
        self.selected.clear();
        self.current_page = 1;
        self.all_photos.clear();
        self.reviews.clear();
        self.counts.clear();
        self.show_delete = false;
        self.rebuild_page(cx);
        self.refresh(cx);
    }

    /// Unlabelled training photos go to the benchmark, and leave training on every PC through sync.
    fn move_to_benchmark(&mut self, cx: &mut Context<Self>) {
        if !self.has_selection() || self.benchmark {
            return;
        }
        let selected = self.selected_photos();
        let answer = events::ask(
            cx,
            "Move to benchmark",
            format!(
                "{}\n\nMove {} photos to the model benchmark?\n\n\
                 They leave the training photos on every computer (through sync) and no trainer will ever use them. \
                 Photos that already have drawn corners or a reviewed card stay: a trained model may have seen them. \
                 Label the moved photos with the Benchmark switch on Mark corners and Identify Card.",
                self.selection_scope(),
                n0(selected.len())
            ),
            "Move to benchmark",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if answer.await.unwrap_or(false) {
                let _ = this.update(cx, |page, cx| {
                    if page.selection_matches(&selected) {
                        page.move_selected(cx);
                    } else {
                        page.status = "Selection changed. Review the photos before moving them.".into();
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn move_selected(&mut self, cx: &mut Context<Self>) {
        // The confirmation was awaited: another command may have started (or the tab changed) meanwhile.
        if self.busy || !self.has_selection() || self.benchmark {
            return;
        }
        let selected = self.selected_photos();
        self.busy = true;
        cx.notify();
        let services = self.services.clone();
        let store = self.store();
        cx.spawn(async move |this, cx| {
            let mover = services.clone();
            let moved = rt::spawn(async move {
                let _operation = mover.coordinator.acquire("move photos to the benchmark")?;
                tokio::task::spawn_blocking(move || {
                    mover.camera_annotation_store.move_to_benchmark(&selected, &mover.benchmark_annotation_store)
                })
                .await?
            })
            .await;
            let outcome = match moved {
                Ok(result) => {
                    let _ = this.update(cx, |page, _| page.selected.clear());
                    scan(services.clone(), store).await.map(|(photos, _)| (result, photos))
                }
                Err(error) => Err(error),
            };
            let message = this
                .update(cx, |page, cx| match outcome {
                    Ok(((moved, errors), photos)) => {
                        page.show_photos(photos, cx);
                        page.status =
                            format!("Moved {} photos to the benchmark; {} stayed.", n0(moved), n0(errors.len()));
                        cx.notify();
                        (!errors.is_empty())
                            .then(|| events::message(cx, "Some photos stayed in training", first_errors(&errors)))
                    }
                    Err(error) => {
                        page.services.log.error("ui", "Moving photos to the benchmark failed.", Some(&error));
                        page.status = format!("Moving to the benchmark failed: {error:#}");
                        None
                    }
                })
                .ok()
                .flatten();
            if let Some(answer) = message {
                let _ = answer.await;
            }
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = "Refreshing library…".into();
        cx.notify();
        // set_tab waits for `busy`, so the tab can't change while this scans.
        let services = self.services.clone();
        let store = self.store();
        cx.spawn(async move |this, cx| {
            let scanned = scan(services.clone(), store).await;
            let _ = this.update(cx, |page, cx| {
                match scanned {
                    Ok((photos, skipped)) => {
                        let paths: HashSet<String> =
                            photos.photos.iter().map(|photo| selection_key(&photo.image_path)).collect();
                        page.selected.retain(|path| paths.contains(path));
                        let count = photos.photos.len();
                        page.show_photos(photos, cx);
                        page.status = if skipped == 0 {
                            format!("Loaded {} camera photos.", n0(count))
                        } else {
                            format!(
                                "Loaded {} camera photos; skipped {} unreadable image files.",
                                n0(count),
                                n0(skipped)
                            )
                        };
                    }
                    Err(error) => page.status = format!("Could not load the photo library: {error:#}"),
                }
                page.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// RefreshAsyncCore after the scan: the page stays where it was as far as it still exists.
    fn show_photos(&mut self, scan: LibraryScan, cx: &mut Context<Self>) {
        let mut photos = scan.photos;
        deckino_core::camera_annotation_store::order_by_queue(&mut photos, self.newest_first);
        self.counts.clear();
        self.counts.insert("All", photos.len());
        self.counts
            .insert("Corners done", photos.iter().filter(|p| p.is_annotated && !p.has_invalid_annotation).count());
        for review in scan.reviews.values() {
            *self.counts.entry(review.step).or_default() += 1;
        }
        self.reviews = scan.reviews;
        self.show_delete = false;
        // A photo replaced in place (a sync download, Keep remote) gets a new thumbnail: the C# URL carried its
        // write time and size for the same reason. A photo gone from the library drops its thumbnail too, or a later
        // file at the same path would show it.
        let before: HashMap<&PathBuf, _> =
            self.all_photos.iter().map(|photo| (&photo.image_path, (photo.modified_utc, photo.file_length))).collect();
        let current: HashMap<&PathBuf, _> =
            photos.iter().map(|photo| (&photo.image_path, (photo.modified_utc, photo.file_length))).collect();
        let stale: Vec<_> = self
            .thumbnails
            .extract_if(|path, _| {
                current.get(path).is_none_or(|stamp| before.get(path).is_some_and(|old| old != stamp))
            })
            .filter_map(|(_, thumbnail)| thumbnail)
            .collect();
        images::release(stale, cx);
        if !self.selected.is_empty() {
            self.selected = photos
                .iter()
                .map(|photo| selection_key(&photo.image_path))
                .filter(|key| self.selected.contains(key))
                .collect();
        }
        self.all_photos = photos;
        // A photo that failed may be readable now.
        self.thumbnails.retain(|_, thumbnail| thumbnail.is_some());
        self.rebuild_page(cx);
    }

    // Photos or folders dropped from Explorer: the same import as Corner Annotator's, without a capture condition.
    fn import_dropped(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.busy || paths.is_empty() {
            return;
        }
        self.busy = true;
        self.status = "Importing and normalizing dropped photos…".into();
        cx.notify();
        let services = self.services.clone();
        let (store, benchmark) = (self.store(), self.benchmark);
        cx.spawn(async move |this, cx| {
            let importer = services.clone();
            let imported = rt::spawn(async move {
                let _operation = importer.coordinator.acquire("import camera photos")?;
                let import = importer.photo_import(benchmark).clone();
                tokio::task::spawn_blocking(move || import.import(&paths, None)).await?
            })
            .await;
            let outcome: anyhow::Result<(CameraImportResult, LibraryScan)> = match imported {
                Ok(result) => scan(services.clone(), store).await.map(|(photos, _)| (result, photos)),
                Err(error) => Err(error),
            };
            let message = this
                .update(cx, |page, cx| match outcome {
                    Ok((result, photos)) => {
                        page.show_photos(photos, cx);
                        page.status = format!(
                            "Imported {}; skipped {}; failed {}.",
                            n0(result.imported),
                            n0(result.skipped),
                            n0(result.failed)
                        );
                        cx.notify();
                        (!result.errors.is_empty()).then(|| {
                            events::message(cx, "Photo import completed with errors", first_errors(&result.errors))
                        })
                    }
                    Err(error) => {
                        page.status = format!("Photo import failed: {error:#}");
                        None
                    }
                })
                .ok()
                .flatten();
            if let Some(answer) = message {
                let _ = answer.await;
            }
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn show_unfiltered(&mut self, filter: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.search_commit = Task::ready(());
        self.search.update(cx, |input, cx| input.set_value("", window, cx));
        self.search_text.clear();
        self.show_delete = false;
        self.set_filter(filter, cx);
    }

    fn set_filter(&mut self, filter: &'static str, cx: &mut Context<Self>) {
        self.active_filter = filter;
        self.current_page = 1;
        self.rebuild_page(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn set_search(&mut self, value: String, cx: &mut Context<Self>) {
        if value == self.search_text {
            return;
        }
        self.search_text = value;
        self.current_page = 1;
        self.rebuild_page(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn go_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.current_page = page.clamp(1, self.total_pages);
        self.rebuild_page(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn toggle_selected(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.show_delete = false;
        let key = selection_key(path);
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
        if self.active_filter == "Selected" {
            self.rebuild_page(cx);
        } else {
            cx.notify();
        }
    }

    fn selection_matches(&self, confirmed: &[CameraPhoto]) -> bool {
        confirmed.len() == self.selected.len()
            && confirmed.iter().all(|photo| self.selected.contains(&selection_key(&photo.image_path)))
    }

    fn selected_on_page(&self) -> usize {
        self.page_items.iter().filter(|p| self.selected.contains(&selection_key(&p.image_path))).count()
    }

    fn selection_scope(&self) -> String {
        let visible = self.selected_on_page();
        format!(
            "{}  ·  {} selected  ·  {} on page  ·  {} off page or filtered",
            if self.benchmark { "Benchmark" } else { "Training" },
            n0(self.selected.len()),
            n0(visible),
            n0(self.selected.len().saturating_sub(visible))
        )
    }

    fn select_all_matching(&mut self, cx: &mut Context<Self>) {
        if !self.has_matches() {
            return;
        }
        self.show_delete = false;
        for index in self.filtered_photos() {
            self.selected.insert(selection_key(&self.all_photos[index].image_path));
        }
        cx.notify();
    }

    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if !self.has_selection() {
            return;
        }
        self.selected.clear();
        self.show_delete = false;
        if self.active_filter == "Selected" {
            self.set_filter("All", cx);
        } else {
            cx.notify();
        }
    }

    fn delete_annotations(&mut self, cx: &mut Context<Self>) {
        if !self.has_selection() {
            return;
        }
        let selected = self.selected_photos();
        let annotations = selected.iter().filter(|photo| photo.annotation_path.exists()).count();
        if annotations == 0 {
            self.status = "None of the selected photos has an annotation file.".into();
            cx.notify();
            return;
        }
        let answer = events::ask(
            cx,
            "Delete annotations",
            format!(
                "{}\n\nPermanently delete {} annotation files?\n\nThe photos will be kept and returned to the annotation queue.",
                self.selection_scope(),
                n0(annotations)
            ),
            "Delete annotations",
            Some("Cancel"),
        );
        Self::delete_when_confirmed(answer, selected, false, false, cx);
    }

    fn delete_annotations_and_identities(&mut self, cx: &mut Context<Self>) {
        if !self.has_selection() {
            return;
        }
        let selected = self.selected_photos();
        let annotations = selected.iter().filter(|photo| photo.annotation_path.exists()).count();
        let identities = selected.iter().filter(|photo| photo.identity_path().exists()).count();
        if annotations + identities == 0 {
            self.status = "None of the selected photos has an annotation or identity file.".into();
            cx.notify();
            return;
        }
        let answer = events::ask(
            cx,
            "Delete annotations and identities",
            format!(
                "{}\n\nPermanently delete {} annotation files and {} card identities?\n\n\
                 The photos will be kept and returned to the Mark corners and Identify Card queues. \
                 Phone scans keep the phone's guesses; only their review is cleared.",
                self.selection_scope(),
                n0(annotations),
                n0(identities)
            ),
            "Delete annotations + identities",
            Some("Cancel"),
        );
        Self::delete_when_confirmed(answer, selected, false, true, cx);
    }

    fn delete_photos(&mut self, cx: &mut Context<Self>) {
        if !self.has_selection() {
            return;
        }
        let selected = self.selected_photos();
        let annotations = selected.iter().filter(|photo| photo.annotation_path.exists()).count();
        let answer = events::ask(
            cx,
            "Delete photos and annotations",
            format!(
                "{}\n\nPermanently delete {} photos and {} matching annotation files?\n\nThis cannot be undone.",
                self.selection_scope(),
                n0(selected.len()),
                n0(annotations)
            ),
            "Delete permanently",
            Some("Cancel"),
        );
        Self::delete_when_confirmed(answer, selected, true, true, cx);
    }

    fn delete_when_confirmed(
        answer: oneshot::Receiver<bool>,
        confirmed: Vec<CameraPhoto>,
        delete_photos: bool,
        delete_identities: bool,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            if answer.await.unwrap_or(false) {
                let _ = this.update(cx, |page, cx| {
                    if page.selection_matches(&confirmed) {
                        page.delete_selected(delete_photos, delete_identities, cx);
                    } else {
                        page.status = "Selection changed. Review the photos before deleting.".into();
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn delete_selected(&mut self, delete_photos: bool, delete_identities: bool, cx: &mut Context<Self>) {
        // The confirmation was awaited: another command may have started (or the selection emptied) meanwhile.
        if self.busy || !self.has_selection() {
            return;
        }
        let selected = self.selected_photos();
        self.busy = true;
        cx.notify();
        let operation = if delete_photos {
            "delete camera photos"
        } else if delete_identities {
            "delete camera annotations and identities"
        } else {
            "delete camera annotations"
        };
        let services = self.services.clone();
        let store = self.store();
        cx.spawn(async move |this, cx| {
            let (deleter, deleting) = (services.clone(), store.clone());
            let deleted = rt::spawn(async move {
                let _operation = deleter.coordinator.acquire(operation)?;
                tokio::task::spawn_blocking(move || deleting.delete_files(&selected, delete_photos, delete_identities))
                    .await?
            })
            .await;
            let outcome: anyhow::Result<(CameraDeleteResult, LibraryScan)> = match deleted {
                Ok(result) => {
                    let _ = this.update(cx, |page, _| page.selected.clear());
                    scan(services.clone(), store).await.map(|(photos, _)| (result, photos))
                }
                Err(error) => Err(error),
            };
            let message = this
                .update(cx, |page, cx| match outcome {
                    Ok((result, photos)) => {
                        page.show_photos(photos, cx);
                        let failed = n0(result.errors.len());
                        page.status = if delete_photos {
                            format!(
                                "Deleted {} photos and {} annotations; {failed} failed.",
                                n0(result.deleted_photos),
                                n0(result.deleted_annotations)
                            )
                        } else if delete_identities {
                            format!(
                                "Deleted {} annotations and cleared {} card identities; {failed} failed.",
                                n0(result.deleted_annotations),
                                n0(result.deleted_identities)
                            )
                        } else {
                            format!("Deleted {} annotations; {failed} failed.", n0(result.deleted_annotations))
                        };
                        cx.notify();
                        (!result.errors.is_empty()).then(|| {
                            events::message(cx, "Some files could not be deleted", first_errors(&result.errors))
                        })
                    }
                    Err(error) => {
                        page.status = format!("Delete operation failed: {error:#}");
                        None
                    }
                })
                .ok()
                .flatten();
            if let Some(answer) = message {
                let _ = answer.await;
            }
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Indices into `all_photos` that pass the filter and the search.
    fn filtered_photos(&self) -> Vec<usize> {
        let terms: Vec<String> = self
            .search_text
            .split_whitespace()
            .flat_map(|term| term.split([',', ';']))
            .filter(|term| !term.is_empty())
            .map(str::to_lowercase)
            .collect();
        self.all_photos
            .iter()
            .enumerate()
            .filter(|(_, photo)| match self.active_filter {
                "Selected" => self.selected.contains(&selection_key(&photo.image_path)),
                "Corners done" => photo.is_annotated && !photo.has_invalid_annotation,
                "All" => true,
                filter => self.reviews.get(&photo.image_path).map(|review| review.step).unwrap_or("Unknown") == filter,
            })
            .filter(|(_, photo)| {
                if terms.is_empty() {
                    return true;
                }
                let path = photo.relative_path.to_lowercase();
                terms.iter().any(|term| path.contains(term))
                    || self.reviews.get(&photo.image_path).is_some_and(|r| {
                        let label = format!("{} {}", r.name, r.printing.as_deref().unwrap_or_default()).to_lowercase();
                        terms.iter().all(|term| label.contains(term))
                    })
            })
            .map(|(index, _)| index)
            .collect()
    }

    fn selected_photos(&self) -> Vec<CameraPhoto> {
        self.all_photos
            .iter()
            .filter(|photo| self.selected.contains(&selection_key(&photo.image_path)))
            .cloned()
            .collect()
    }

    fn rebuild_page(&mut self, cx: &mut Context<Self>) {
        if self.active_filter == "Selected" && self.selected.is_empty() {
            self.active_filter = "All";
        }
        let filtered = self.filtered_photos();
        self.matching_count = filtered.len();
        self.total_pages = filtered.len().div_ceil(PAGE_SIZE).max(1);
        self.current_page = self.current_page.clamp(1, self.total_pages);
        let start = (self.current_page - 1) * PAGE_SIZE;
        self.page_items =
            filtered[start..].iter().take(PAGE_SIZE).map(|&index| self.all_photos[index].clone()).collect();
        if !self.page_items.iter().any(|p| Some(&p.image_path) == self.inspected.as_ref()) {
            self.inspected = self.page_items.first().map(|p| p.image_path.clone());
        }
        let next_page: Vec<PathBuf> = filtered
            .iter()
            .skip(self.current_page * PAGE_SIZE)
            .take(PAGE_SIZE)
            .map(|&index| self.all_photos[index].image_path.clone())
            .collect();
        self.warm_next_page(next_page);
        self.trim_thumbnails(cx);
        cx.notify();
    }

    // The page's tiles load their thumbnails as they come into view; this warms the disk cache for the next page so
    // the next page finds its thumbnails ready. Moving to another page cancels the rest.
    fn warm_next_page(&mut self, next_page: Vec<PathBuf>) {
        if let Some(previous) = self.warm_next.take() {
            previous.cancel();
        }
        let cancel = CancellationToken::new();
        self.warm_next = Some(cancel.clone());
        let store = self.store();
        rt::runtime().spawn(futures::stream::iter(next_page).for_each_concurrent(2, move |path| {
            let (store, cancel) = (store.clone(), cancel.clone());
            async move {
                if !cancel.is_cancelled() {
                    // Best effort: the tile makes it again when it is shown.
                    let _ =
                        tokio::task::spawn_blocking(move || store.warm_thumbnail(&path, DEFAULT_THUMBNAIL_SIZE)).await;
                }
            }
        }));
    }

    fn trim_thumbnails(&mut self, cx: &mut App) {
        if self.thumbnails.len() > THUMBNAIL_CACHE {
            let shown: HashSet<&PathBuf> = self.page_items.iter().map(|photo| &photo.image_path).collect();
            let evicted: Vec<_> =
                self.thumbnails.extract_if(|path, _| !shown.contains(path)).filter_map(|(_, image)| image).collect();
            images::release(evicted, cx);
        }
    }

    /// The thumbnail if loaded; otherwise starts loading it (a small JPEG the store makes and caches on disk).
    fn thumbnail(&mut self, path: &Path, cx: &mut Context<Self>) -> Option<ImageSource> {
        if let Some(thumbnail) = self.thumbnails.get(path) {
            return thumbnail.clone().map(Into::into);
        }
        if !self.loading.insert(path.to_path_buf()) {
            return None;
        }
        let store = self.store();
        let gate = self.thumbnail_gate.clone();
        let path = path.to_path_buf();
        let target = path.clone();
        cx.spawn(async move |this, cx| {
            let bytes = rt::spawn(async move {
                let _slot = gate.acquire_owned().await?;
                tokio::task::spawn_blocking(move || {
                    images::from_jpeg(&store.load_thumbnail(&target, DEFAULT_THUMBNAIL_SIZE)?)
                })
                .await?
            })
            .await;
            let _ = this.update(cx, |page, cx| {
                page.loading.remove(&path);
                page.thumbnails.insert(path, bytes.ok());
                page.trim_thumbnails(cx);
                cx.notify();
            });
        })
        .detach();
        None
    }

    fn view(&mut self, photo: CameraPhoto, window: &mut Window, cx: &mut Context<Self>) {
        self.viewing = Some(photo);
        self.viewer_focus.focus(window, cx);
        cx.notify();
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        self.viewing = None;
        cx.notify();
    }

    fn columns(&self) -> usize {
        (((self.grid_width.as_f32() + TILE_GAP) / (TILE_WIDTH + TILE_GAP)).floor() as usize).max(1)
    }

    fn render_rows(&mut self, rows: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let columns = self.columns();
        rows.map(|row| {
            let tiles = (row * columns..(row + 1) * columns).map(|index| {
                match self.page_items.get(index).cloned() {
                    Some(photo) => self.render_tile(index, photo, cx),
                    // Keeps the last row's tiles as wide as the others.
                    None => div().flex_1().flex_basis(px(TILE_WIDTH)).min_w(px(TILE_WIDTH)).into_any_element(),
                }
            });
            h_flex()
                .w_full()
                .items_start()
                .gap(px(TILE_GAP))
                .pb(px(TILE_GAP))
                .children(tiles.collect::<Vec<_>>())
                .into_any_element()
        })
        .collect()
    }

    fn render_tile(&mut self, index: usize, photo: CameraPhoto, cx: &mut Context<Self>) -> AnyElement {
        let thumbnail = self.thumbnail(&photo.image_path, cx);
        let checked = self.selected.contains(&selection_key(&photo.image_path));
        let file_name = photo.image_path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
        let review = self.reviews.get(&photo.image_path);
        let title = review.map(|r| r.name.clone()).filter(|name| !name.is_empty()).unwrap_or(file_name);
        let (status, tone) = match review.map(|r| r.step) {
            _ if photo.has_invalid_annotation => ("Invalid corners", theme::warning()),
            Some("Set reviewed") => ("✓ Fully annotated", theme::success()),
            Some("Needs set") => ("Choose set", theme::lavender()),
            Some("Needs card") => ("Identify card", theme::lavender()),
            Some("Needs corners") => ("Mark corners", theme::lavender()),
            Some(step) => (step, theme::text_muted()),
            None => ("Unknown", theme::text_dim()),
        };
        let detail = review
            .and_then(|r| r.printing.clone())
            .or_else(|| photo.capture_condition.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| format!("{} × {}", photo.image_width, photo.image_height));
        let active = self.inspected.as_ref() == Some(&photo.image_path);
        let path = photo.image_path.clone();
        let icon = match review.map(|r| r.step) {
            Some("Needs corners") => IconName::VectorSquare,
            Some("Needs card") => IconName::Layers,
            Some("Needs set") => IconName::LibraryBig,
            Some("Set reviewed") => IconName::CircleCheck,
            _ => IconName::Info,
        };
        let preview = path.clone();
        let view = photo.clone();
        v_flex()
            .id(("photo", index))
            .flex_1()
            .min_w_0()
            .flex_basis(px(TILE_WIDTH))
            .gap(px(3.))
            .rounded(px(11.))
            .border_2()
            .p(px(4.))
            .cursor_pointer()
            .border_color(if active { theme::violet() } else { transparent_black() })
            .when(active, |el| el.bg(theme::tint_strong()))
            .hover(|el| el.bg(theme::tint()))
            .on_click(cx.listener(move |page, event: &ClickEvent, window, cx| {
                page.inspected = Some(preview.clone());
                if event.click_count() == 2 {
                    page.view(view.clone(), window, cx);
                }
                cx.notify();
            }))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(134.))
                    .overflow_hidden()
                    .rounded(px(8.))
                    .bg(theme::surface())
                    .when_some(thumbnail, |el, im| {
                        el.child(img(im).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
                    })
                    .child(
                        div()
                            .absolute()
                            .left(px(6.))
                            .top(px(6.))
                            .rounded(px(6.))
                            .bg(if checked { theme::purple() } else { theme::color_alpha(0x100B19C0) })
                            .child(
                                ui::icon_button(
                                    ("tick", index),
                                    if checked { IconName::SquareCheck } else { IconName::Square },
                                    if checked { "Deselect" } else { "Select for bulk actions" },
                                )
                                .small()
                                .disabled(self.busy)
                                .on_click(cx.listener(move |page, _, _, cx| {
                                    cx.stop_propagation();
                                    page.toggle_selected(&path, cx);
                                })),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(6.))
                            .right(px(6.))
                            .rounded_full()
                            .bg(theme::background())
                            .p(px(5.))
                            .child(ui::icon(icon).small().text_color(tone)),
                    ),
            )
            .child(sync_ui::heading(title, 13.).truncate())
            .child(ui::dim(status).text_size(px(12.)).text_color(tone).truncate())
            .child(ui::dim(detail).text_size(px(11.)).truncate())
            .into_any_element()
    }

    fn inspect_adjacent(&mut self, offset: isize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(index) = self.page_items.iter().position(|p| Some(&p.image_path) == self.inspected.as_ref()) else {
            return;
        };
        let target = match index.checked_add_signed(offset) {
            Some(i) if i < self.page_items.len() => i,
            Some(_) if self.current_page < self.total_pages => {
                self.go_to_page(self.current_page + 1, cx);
                0
            }
            None if self.current_page > 1 => {
                self.go_to_page(self.current_page - 1, cx);
                self.page_items.len().saturating_sub(1)
            }
            _ => return,
        };
        if let Some(photo) = self.page_items.get(target) {
            self.inspected = Some(photo.image_path.clone());
            if self.viewing.is_some() {
                self.viewing = Some(photo.clone());
            }
            self.scroll.scroll_to_item(target / self.columns(), ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn inspector(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let photo = self.page_items.iter().find(|p| Some(&p.image_path) == self.inspected.as_ref())?.clone();
        let image = self.thumbnail(&photo.image_path, cx);
        let review = self.reviews.get(&photo.image_path)?;
        let step = review.step;
        let corners = photo.is_annotated && !photo.has_invalid_annotation;
        let card = corners && !matches!(step, "Cut off" | "No card" | "Unknown");
        let set = card && matches!(step, "Needs set" | "Set reviewed" | "Set unclear" | "Proxy");
        let next = if !card {
            0
        } else if !set {
            1
        } else {
            2
        };
        let rows = [
            ("annotator", "Mark Corners", true, corners),
            ("cardIdentification", "Identify Card", card, set),
            ("setAnnotation", "Identify Set", set, step == "Set reviewed"),
        ];
        let title = if !review.name.is_empty() { review.name.clone() } else { step.to_string() };
        let open = |i: usize| {
            let path = photo.image_path.clone();
            let editor = rows[i].0;
            let benchmark = self.benchmark;
            move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                events::AppEvents::global(cx).update(cx, |events, cx| {
                    events.photo_request =
                        Some(events::PhotoRequest { editor, path: path.clone(), benchmark, annotated: corners });
                    cx.notify();
                });
            }
        };
        let preview = photo.clone();
        let caption = photo.image_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let controls = sync_ui::row()
            .flex_none()
            .child(sync_ui::heading(title, 20.).min_w_0().flex_1().line_clamp(2))
            .child(
                ui::icon_button("previous-photo", IconName::ChevronLeft, "Previous photo")
                    .small()
                    .on_click(cx.listener(|p, _, _, cx| p.inspect_adjacent(-1, cx))),
            )
            .child(
                ui::icon_button("next-photo", IconName::ChevronRight, "Next photo")
                    .small()
                    .on_click(cx.listener(|p, _, _, cx| p.inspect_adjacent(1, cx))),
            )
            .child(
                ui::icon_button("enlarge-photo", IconName::Maximize2, "View full size")
                    .small()
                    .on_click(cx.listener(move |p, _, w, cx| p.view(preview.clone(), w, cx))),
            );
        let view = photo.clone();
        let mut rail = desk::inspector(window)
            .id("photo-inspector")
            .overflow_y_scroll()
            .child(controls)
            .child(
                ui::image_well(
                    image,
                    if self.loading.contains(&photo.image_path) { "Loading preview…" } else { "Preview unavailable" },
                )
                .id("inspect-preview")
                .flex_1()
                .min_h(px(85.))
                .cursor_pointer()
                .on_click(cx.listener(move |p, _, w, cx| p.view(view.clone(), w, cx))),
            )
            .child(ui::file_name_link(caption, Some(photo.image_path.clone())).text_size(px(12.)).overflow_hidden())
            .child(
                ui::dim(format!(
                    "{} × {}  ·  {}",
                    photo.image_width,
                    photo.image_height,
                    photo.capture_condition.as_deref().unwrap_or(step)
                ))
                .truncate(),
            )
            .children(review.printing.clone().map(|label| desk::label(label).truncate()));
        for (i, (_, label, enabled, done)) in rows.iter().copied().enumerate() {
            if i > 0 && matches!(step, "No card" | "Cut off") {
                break;
            }
            rail = rail.child(
                sync_ui::row()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme::hairline())
                    .pt(px(4.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                ui::icon(if done { IconName::CircleCheck } else { IconName::Circle })
                                    .small()
                                    .text_color(if done { theme::success() } else { theme::text_dim() }),
                            )
                            .child(desk::label(label)),
                    )
                    .child(
                        sync_ui::link(
                            ("review-step", i),
                            if done {
                                "Review"
                            } else if enabled {
                                "Open"
                            } else {
                                "Pending"
                            },
                            IconName::ChevronRight,
                        )
                        .small()
                        .disabled(!enabled || self.busy || photo.has_invalid_annotation)
                        .on_click(open(i)),
                    ),
            );
        }
        if photo.has_invalid_annotation {
            rail = rail
                .child(ui::dim("Invalid corners. Review the annotation before editing.").text_color(theme::warning()));
        } else {
            rail = rail.child(
                ui::primary_button(
                    "review-photo",
                    if !card && corners { "Review corners" } else { rows[next].1 },
                    Some(IconName::ArrowRight),
                )
                .h(px(42.))
                .w_full()
                .disabled(self.busy)
                .on_click(open(next)),
            );
        }
        Some(rail)
    }

    fn render_viewer(&self, photo: &CameraPhoto, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("photo-viewer")
            .absolute()
            .inset_0()
            .bg(theme::background())
            .occlude()
            .track_focus(&self.viewer_focus)
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    page.close_viewer(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(20.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(theme::hairline())
                    .child(
                        v_flex()
                            .min_w_0()
                            .when_some(
                                self.reviews.get(&photo.image_path).filter(|r| !r.name.is_empty()),
                                |el, review| {
                                    el.child(sync_ui::heading(review.name.clone(), 16.))
                                        .children(review.printing.clone().map(ui::muted))
                                },
                            )
                            .child(ui::muted(format!(
                                "{} × {}  ·  {}",
                                photo.image_width,
                                photo.image_height,
                                photo.capture_condition.as_deref().unwrap_or("No capture condition")
                            )))
                            .child(ui::dim(photo.relative_path.clone()).truncate()),
                    )
                    .child(
                        ui::icon_button("close-viewer", IconName::X, "Close")
                            .on_click(cx.listener(|page, _, _, cx| page.close_viewer(cx))),
                    ),
            )
            .child(
                div()
                    .id("photo-viewer-image")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .m(px(16.))
                    .cursor_pointer()
                    .on_click(cx.listener(|page, _, _, cx| page.close_viewer(cx)))
                    // The photo itself, not its thumbnail.
                    .child(
                        img(photo.image_path.clone()).absolute().inset_0().size_full().object_fit(ObjectFit::Contain),
                    ),
            )
            .into_any_element()
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> Div {
        ui::segmented(
            [("Training", false), ("Benchmark", true)]
                .into_iter()
                .map(|(label, benchmark)| {
                    (
                        label,
                        benchmark == self.benchmark,
                        cx.listener(move |page: &mut Self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>| {
                            page.set_tab(benchmark, cx)
                        }),
                    )
                })
                .collect(),
        )
    }

    fn render_filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().flex_wrap().flex_none().gap(px(5.)).children(FILTERS.into_iter().enumerate().filter_map(
            |(i, label)| {
                let count = self.counts.get(label).copied().unwrap_or_default();
                if count == 0 && i >= 6 && self.active_filter != label {
                    return None;
                }
                let active = self.active_filter == label;
                let name = if label == "Set reviewed" { "Complete" } else { label };
                Some(
                    h_flex()
                        .id(("filter", i))
                        .gap(px(4.))
                        .px(px(9.))
                        .py(px(5.))
                        .rounded_full()
                        .cursor_pointer()
                        .border_1()
                        .border_color(if active { theme::violet() } else { theme::accent_border() })
                        .when(active, |el| el.bg(theme::tint_strong()).child(ui::icon(IconName::Check).xsmall()))
                        .hover(|el| el.bg(theme::tint()))
                        .text_size(px(12.))
                        .child(format!("{name} · {}", n0(count)))
                        .on_click(cx.listener(move |p, _, _, cx| p.set_filter(label, cx))),
                )
            },
        ))
    }
}

impl Render for PhotoLibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = desk::header(
            "Photo Library",
            format!("Camera uploads · {} photos", n0(self.all_photos.len())),
            h_flex()
                .child(self.render_tabs(cx))
                .child(
                    ui::secondary_button(
                        "library-order",
                        if self.newest_first { "Newest" } else { "Oldest" },
                        Some(IconName::ArrowUpDown),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.newest_first = !page.newest_first;
                        deckino_core::camera_annotation_store::order_by_queue(&mut page.all_photos, page.newest_first);
                        page.go_to_page(1, cx);
                    })),
                )
                .child(
                    ui::icon_button("open-photos-folder", IconName::FolderOpen, "Open photos folder")
                        .on_click(cx.listener(|page, _, _, _| page.open_photos_folder())),
                )
                .child(desk::refresh(self.busy).on_click(cx.listener(|page, _, _, cx| page.refresh(cx)))),
            window,
        );
        let info = h_flex()
            .flex_none()
            .gap(px(8.))
            .flex_wrap()
            .child(
                div()
                    .flex_1()
                    .min_w(px(150.))
                    .child(Input::new(&self.search).cleanable(true).prefix(ui::icon(IconName::Search).small())),
            )
            .when(self.active_filter == "Selected", |el| el.child(ui::muted("Selected only")))
            .when(self.total_pages > 1 && self.active_filter != "Selected", |el| {
                el.child(
                    Button::new("select-page")
                        .ghost()
                        .small()
                        .label("Select this page")
                        .disabled(!self.has_matches())
                        .on_click(cx.listener(|p, _, _, cx| {
                            p.show_delete = false;
                            p.selected.extend(p.page_items.iter().map(|photo| selection_key(&photo.image_path)));
                            cx.notify();
                        })),
                )
            })
            .when(self.matching_count > 0 && self.active_filter != "Selected", |el| {
                el.child(
                    Button::new("select-all")
                        .ghost()
                        .small()
                        .label(if self.matching_count == 1 {
                            "Select photo".to_owned()
                        } else {
                            format!("Select all {} matches", n0(self.matching_count))
                        })
                        .disabled(!self.has_matches())
                        .on_click(cx.listener(|page, _, _, cx| page.select_all_matching(cx))),
                )
            });

        let body = if self.busy && self.page_items.is_empty() {
            ui::muted("Reading photos and review status…").into_any_element()
        } else if self.page_items.is_empty() && (self.active_filter != "All" || !self.search_text.is_empty()) {
            v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(ui::muted("No photos match these filters."))
                .child(
                    ui::secondary_button("clear-filters", "Clear filters", Some(IconName::X))
                        .on_click(cx.listener(|page, _, window, cx| page.show_unfiltered("All", window, cx))),
                )
                .into_any_element()
        } else if self.page_items.is_empty() {
            ui::empty_state(
                IconName::Image,
                "No photos yet",
                Some(if self.benchmark {
                    "Move unlabelled phone scans here from the Training photos tab, or drop photos or folders \
                     (named after the shooting conditions) to import them."
                } else {
                    "Drop photos or folders here to import them."
                }),
            )
        } else {
            let rows = self.page_items.len().div_ceil(self.columns());
            uniform_list("photo-rows", rows, cx.processor(|page, rows: Range<usize>, _, cx| page.render_rows(rows, cx)))
                .track_scroll(&self.scroll)
                .size_full()
                .into_any_element()
        };
        let page_entity = cx.weak_entity();
        let grid = div()
            .id("photo-grid")
            .group("photo-drop")
            .relative()
            .flex_1()
            .min_h_0()
            // The rows are as wide as this area; it is measured as it is laid out.
            .child(
                canvas(
                    move |bounds, _, cx| {
                        let _ = page_entity.update(cx, |page, cx| {
                            if page.grid_width != bounds.size.width {
                                page.grid_width = bounds.size.width;
                                cx.notify();
                            }
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(body)
            // An empty style still makes the area repaint as a drag enters and leaves it, which shows the hint.
            .drag_over::<ExternalPaths>(|style, _, _, _| style)
            .on_drop(cx.listener(|page, paths: &ExternalPaths, _, cx| page.import_dropped(paths.paths().to_vec(), cx)))
            .when(!self.busy, |el| {
                el.child(
                    v_flex()
                        .absolute()
                        .inset_0()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .rounded(px(14.))
                        .border_2()
                        .border_dashed()
                        .border_color(theme::violet())
                        .bg(theme::color_alpha(0x0B0610D1))
                        .text_color(theme::lavender())
                        .opacity(0.)
                        .group_drag_over::<ExternalPaths>("photo-drop", |style| style.opacity(1.))
                        .child(ui::icon(IconName::Upload).size(px(32.)))
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_size(px(18.))
                                .child("Drop photos or folders to import them"),
                        ),
                )
            });

        let selected_count = self.selected.len();
        let has_selection = self.has_selection();
        let delete_button = |id: &'static str, label: &'static str| {
            Button::new(id)
                .danger()
                .small()
                .rounded(px(8.))
                .icon(ui::icon(IconName::Trash))
                .label(label)
                .disabled(!has_selection)
        };
        let reviewing = self.active_filter == "Selected";
        let hidden = selected_count.saturating_sub(self.selected_on_page());
        let footer = h_flex()
            .flex_none()
            .items_end()
            .gap(px(12.))
            .when(selected_count == 0, |el| el.child(div().flex_1()))
            .when(selected_count > 0, |el| {
                el.child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(6.))
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::lavender())
                                .child(if hidden > 0 {
                                    format!("{} selected · {} outside this page", n0(selected_count), n0(hidden))
                                } else {
                                    format!("{} selected", n0(selected_count))
                                }),
                        )
                        .child(
                            Button::new("review-selection")
                                .small()
                                .label(if reviewing { "Show all photos" } else { "Review selected" })
                                .disabled(!has_selection)
                                .on_click(cx.listener(move |p, _, window, cx| {
                                    p.show_unfiltered(if reviewing { "All" } else { "Selected" }, window, cx);
                                })),
                        )
                        .child(
                            Button::new("clear-selection")
                                .ghost()
                                .small()
                                .label("Deselect all")
                                .disabled(!has_selection)
                                .on_click(cx.listener(|page, _, _, cx| page.clear_selection(cx))),
                        )
                        .when(!self.benchmark, |el| {
                            el.child(
                                Button::new("move-to-benchmark")
                                    .primary()
                                    .small()
                                    .rounded(px(8.))
                                    .icon(ui::icon(IconName::FlaskConical))
                                    .label("Move to benchmark")
                                    .disabled(!has_selection)
                                    .on_click(cx.listener(|page, _, _, cx| page.move_to_benchmark(cx))),
                            )
                        })
                        .child(
                            ui::secondary_button(
                                "delete-options",
                                if self.show_delete { "Hide delete options" } else { "Delete…" },
                                None,
                            )
                            .disabled(!has_selection)
                            .on_click(cx.listener(|p, _, _, cx| {
                                p.show_delete = !p.show_delete;
                                cx.notify();
                            })),
                        )
                        .when(self.show_delete, |el| {
                            el.child(
                                delete_button("delete-annotations", "Delete annotations")
                                    .on_click(cx.listener(|page, _, _, cx| page.delete_annotations(cx))),
                            )
                            .child(
                                delete_button("delete-annotations-identities", "Delete annotations + identities")
                                    .on_click(cx.listener(|page, _, _, cx| page.delete_annotations_and_identities(cx))),
                            )
                            .child(
                                delete_button("delete-photos", "Delete photos + annotations")
                                    .on_click(cx.listener(|page, _, _, cx| page.delete_photos(cx))),
                            )
                        }),
                )
            })
            .child(
                Pagination::new("photo-pages")
                    .small()
                    .current_page(self.current_page)
                    .total_pages(self.total_pages)
                    .disabled(self.busy)
                    .on_click(cx.listener(|page, target: &usize, _, cx| page.go_to_page(*target, cx))),
            );

        let viewer = self.viewing.clone().map(|photo| self.render_viewer(&photo, cx));
        let inspector = self.inspector(window, cx);
        let heading = self.status.clone();
        desk::page("photo-library")
            .track_focus(&self.focus)
            .capture_any_mouse_down(cx.listener(|p, _: &MouseDownEvent, w, cx| {
                if p.viewing.is_none() {
                    p.focus.focus(w, cx)
                }
            }))
            .on_key_down(cx.listener(|page, event: &KeyDownEvent, w, cx| {
                if page.search.read(cx).focus_handle(cx).is_focused(w) {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "left" => page.inspect_adjacent(-1, cx),
                    "right" => page.inspect_adjacent(1, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(header)
            .child(
                desk::workspace()
                    .child(desk::work().child(info).child(self.render_filters(cx)).child(grid))
                    .children(inspector),
            )
            .child(
                sync_ui::footer().mx(px(22.)).py(px(7.)).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(4.))
                        .child(ui::dim(format!("{} matches  ·  {}", n0(self.matching_count), heading)).truncate())
                        .child(footer),
                ),
            )
            .children(viewer)
    }
}

/// The first 20 errors, one per line, for a message.
fn first_errors(errors: &[String]) -> String {
    errors.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
}
