//! Model Sync (the C# ModelSyncViewModel and ModelSync.tsx): training runs from the bucket, and the models the app
//! downloads. The bucket connection lives on S3 Bucket Sync.

use deckino_core::n0;
use std::rc::Rc;
use std::sync::Arc;

use deckino_core::services::Services;
use deckino_core::training_run_sync::{BucketTrainingRun, TrainingRunSyncService};
use futures::StreamExt;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use super::dataset_sync::replace_ignore_case;
use crate::shell::PageEntry;
use crate::theme;
use crate::ui::{self, IconName};
use crate::{events, rt};

const DISPLAY_NAME: &str = "Model Sync";
const DESCRIPTION: &str =
    "Pull training runs from the bucket to this PC, and publish the current models for the app to download.";
/// Sent on the pull's progress channel once the run is imported and its phone files are being made.
const PHONE_FILES: i32 = -1;
const NOT_CONNECTED: &str = "Connect the bucket on S3 Bucket Sync to see the training runs.";

pub fn entry(services: Arc<Services>, _window: &mut Window, cx: &mut App) -> PageEntry {
    let view = cx.new(|_| ModelSyncPage::new(services));
    let page = view.clone();
    PageEntry {
        key: "modelSync",
        name: "Model Sync".into(),
        icon: IconName::Package,
        view: view.into(),
        opened: Some(Rc::new(move |_, cx| page.update(cx, |page, cx| page.refresh(cx)))),
        left: None,
    }
}

struct TrainingRunItem {
    run: BucketTrainingRun,
    /// False: only on this PC (older than the bucket, or never the newest of its kind), so it can't be pulled.
    in_bucket: bool,
    current: bool,
    detail: String,
}

enum PublishProgress {
    Line(String),
    Uploaded(i32),
}

pub struct ModelSyncPage {
    listing: bool,
    tab: usize,
    recipes: std::collections::HashMap<String, String>,
    services: Arc<Services>,
    runs: Vec<TrainingRunItem>,
    selected_run: Option<usize>,
    runs_status: String,
    is_configured: bool,
    is_busy: bool,
    // The pull's bar: how much of the run has downloaded, 100 while it imports; None hides it.
    pull_percent: Option<i32>,
    // What Publish would send: this PC's current model of each kind, if it has one.
    current_extractor: Option<String>,
    current_artwork: Option<String>,
    current_set: Option<String>,
    // The publish's bar: which model is publishing, and how much of its files have uploaded (None while the script
    // makes them, which says nothing of how far it is).
    publishing_kind: Option<&'static str>,
    publish_percent: Option<i32>,
    // Published since the page opened: their rows say so until the Toolbox closes.
    published_kinds: Vec<(&'static str, String)>,
    publish_status: String,
}

impl ModelSyncPage {
    fn new(services: Arc<Services>) -> Self {
        Self {
            services,
            runs: Vec::new(),
            selected_run: None,
            listing: false,
            tab: 0,
            recipes: Default::default(),
            runs_status: NOT_CONNECTED.into(),
            is_configured: false,
            is_busy: false,
            pull_percent: None,
            current_extractor: None,
            current_artwork: None,
            current_set: None,
            publishing_kind: None,
            publish_percent: None,
            published_kinds: Vec::new(),
            publish_status: "Makes the current model's phone files, checks the app's own code against them, then \
                             publishes it. Apps download it on Wi-Fi at their next start."
                .into(),
        }
    }

    // The connection is saved on S3 Bucket Sync, so it is read again each time this page opens.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.is_configured = self.services.camera_dataset_sync.load_credentials().is_some();
        if !self.is_configured {
            if self.tab == 0 {
                self.tab = 1;
            }
            self.runs_status = NOT_CONNECTED.into();
        }
        let load = self.is_configured && !self.is_busy && !self.listing;
        if load {
            self.listing = true;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let services = this.read_with(cx, |page, _| page.services.clone())?;
            let versions = rt::spawn(async move { anyhow::Ok(current_versions(&services)) }).await?;
            this.update(cx, |page, cx| {
                (page.current_artwork, page.current_extractor, page.current_set) = versions;
                cx.notify();
            })?;
            if load {
                Self::load_runs(&this, cx).await?;
            }
            anyhow::Ok(())
        })
        .detach();
    }

    fn refresh_runs(&mut self, cx: &mut Context<Self>) {
        if !self.can_use_bucket() {
            return;
        }
        self.is_busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let loaded = Self::load_runs(&this, cx).await;
            this.update(cx, |page, cx| {
                page.is_busy = false;
                cx.notify();
            })?;
            loaded
        })
        .detach();
    }

    async fn load_runs(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> anyhow::Result<()> {
        let services = this.update(cx, |page, cx| {
            page.listing = true;
            page.runs_status = "Listing the training runs in the bucket…".into();
            cx.notify();
            page.services.clone()
        })?;
        let listing = services.clone();
        let result = rt::spawn(async move {
            let sync = &listing.training_run_sync;
            // Runs deleted on another PC go from this one first, so the list never offers them. A busy workspace
            // (a run going) only defers that to the next listing.
            match sync.apply_deletions(&CancellationToken::new()).await {
                Ok(removed) => {
                    for version in removed {
                        listing.log.information("training-runs", &format!("Deleted {version}: deleted on another PC."));
                    }
                }
                Err(error) => {
                    listing.log.error("training-runs", "Deleting runs deleted on another PC failed.", Some(&error))
                }
            }
            let runs = sync.list(&CancellationToken::new()).await?;
            let mut recipes = std::collections::HashMap::new();
            for run in runs.in_bucket.iter().chain(&runs.local_only) {
                if run.kind == TrainingRunSyncService::SET_KIND
                    && std::path::Path::new(&run.model_version).file_name().and_then(|s| s.to_str())
                        == Some(run.model_version.as_str())
                    && let Ok(file) =
                        std::fs::File::open(listing.paths.artifact_root(&run.model_version).join("set-evaluation.json"))
                    && let Ok(report) = serde_json::from_reader::<_, serde_json::Value>(std::io::BufReader::new(file))
                    && let Some(recipe) = report["recipe"].as_str()
                {
                    recipes.insert(run.model_version.clone(), recipe.to_owned());
                }
            }
            anyhow::Ok((runs, current_versions(&listing), recipes))
        })
        .await;
        this.update(cx, |page, cx| {
            page.listing = false;
            page.runs_status = match result {
                Ok((listing, versions, recipes)) => {
                    page.recipes = recipes;
                    let (in_bucket, local_only) = (listing.in_bucket.len(), listing.local_only.len());
                    let runs = listing
                        .in_bucket
                        .into_iter()
                        .map(|run| (run, true))
                        .chain(listing.local_only.into_iter().map(|run| (run, false)))
                        .collect();
                    page.show_runs(runs, versions);
                    match (in_bucket, local_only) {
                        (0, 0) => {
                            "No training runs in the bucket yet. A finished run on the training PC uploads itself."
                                .into()
                        }
                        (_, 0) => format!("{} runs in the bucket, newest first.", n0(in_bucket as i64)),
                        _ => format!(
                            "{} runs in the bucket, newest first, then {} only on this PC.",
                            n0(in_bucket as i64),
                            n0(local_only as i64)
                        ),
                    }
                }
                Err(error) => format!("Could not list the training runs: {}", redact(&error, &services)),
            };
            cx.notify();
        })
    }

    // Pulls a run from the bucket and imports it: it becomes this PC's current model of its kind (Card
    // Identification and the annotator's suggestions use it, Build phone files exports it).
    fn pull_run(&mut self, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let Some(run) = self.selected_run.and_then(|index| self.runs.get(index)).map(|item| item.run.clone()) else {
            return;
        };
        self.is_busy = true;
        let size = run.bytes as f64 / 1_048_576.0;
        self.runs_status = format!("Downloading {} ({} MB)…", run.model_version, n1(size));
        self.pull_percent = Some(0);
        cx.notify();
        let services = self.services.clone();
        let (progress, mut percents) = rt::channel::<i32>();
        let target = run.clone();
        let pull = rt::spawn(async move {
            let _lease = services.coordinator.acquire("import a training run")?;
            let report = move |percent: i32| {
                let _ = progress.unbounded_send(percent);
            };
            let imported = services
                .training_run_sync
                .sync_down(&target, &CancellationToken::new(), Some(&report as &(dyn Fn(i32) + Sync)))
                .await?;
            // A pulled run gets its phone files here, made and checked against the app's code: Model Benchmarks can score
            // it, and Publish sends it without making them. Only a Toolbox that finds the repository's scripts can; a
            // failure leaves the pull done, and the benchmark page says the files are missing.
            let mut phone_files = None;
            // The set identifier isn't on the phone yet: it has no phone files.
            if services.model_publish.can_make_phone_files() && target.kind != TrainingRunSyncService::SET_KIND {
                report(PHONE_FILES);
                let kind = if target.kind == TrainingRunSyncService::ARTWORK_KIND { "artwork" } else { "extractor" };
                let made = services
                    .model_publish
                    .make_benchmark_phone_files(kind, &target.model_version, &|_| {}, &CancellationToken::new())
                    .await;
                if let Err(error) = &made {
                    services.log.error("training-runs", "Making a pulled run's phone files failed.", Some(error));
                }
                phone_files = Some(made.is_ok());
            }
            anyhow::Ok((imported, current_versions(&services), phone_files))
        });
        cx.spawn(async move |this, cx| {
            // The bucket reports many times per percent: only a new percent reaches the page.
            while let Some(percent) = percents.next().await {
                this.update(cx, |page, cx| {
                    if page.pull_percent == Some(percent) {
                        return;
                    }
                    page.pull_percent = Some(percent);
                    page.runs_status = if percent == PHONE_FILES {
                        format!("Making the phone files of {} for Model Benchmarks…", run.model_version)
                    } else if percent < 100 {
                        format!(
                            "Downloading {}: {} of {} MB…",
                            run.model_version,
                            n1(size * percent as f64 / 100.),
                            n1(size)
                        )
                    } else {
                        format!("Importing {}…", run.model_version)
                    };
                    cx.notify();
                })?;
            }
            let result = pull.await;
            this.update(cx, |page, cx| {
                match result {
                    Ok((imported, versions, phone_files)) => {
                        page.runs_status = format!(
                            "Imported {imported}. It is this PC's current {} model.{}",
                            run.kind,
                            match phone_files {
                                Some(true) => " Its phone files are made and checked: Model Benchmarks can score it, and it can be published.",
                                Some(false) => " Its phone files could not be made (see the log), so Model Benchmarks can't score it yet.",
                                None => "",
                            }
                        );
                        let runs = page.runs.iter().map(|item| (item.run.clone(), item.in_bucket)).collect();
                        page.show_runs(runs, versions);
                    }
                    Err(error) => page.runs_status = format!("Pull failed: {}", redact(&error, &page.services)),
                }
                page.is_busy = false;
                page.pull_percent = None;
                cx.notify();
            })
        })
        .detach();
    }

    fn show_runs(
        &mut self,
        runs: Vec<(BucketTrainingRun, bool)>,
        (artwork, extractor, set): (Option<String>, Option<String>, Option<String>),
    ) {
        self.current_artwork = artwork;
        self.current_extractor = extractor;
        self.current_set = set;
        let selected = self.selected_run.and_then(|index| self.runs.get(index)).map(|item| item.run.clone());
        self.runs = runs
            .into_iter()
            .map(|(run, in_bucket)| {
                let current = match run.kind.as_str() {
                    TrainingRunSyncService::ARTWORK_KIND => &self.current_artwork,
                    TrainingRunSyncService::SET_KIND => &self.current_set,
                    _ => &self.current_extractor,
                };
                let current = current.as_deref() == Some(run.model_version.as_str());
                let detail = format!(
                    "{}{}",
                    if in_bucket {
                        format!("Cloud · {} MB", n1(run.bytes as f64 / 1_048_576.0))
                    } else {
                        "only on this PC".into()
                    },
                    if current { " · current on this PC" } else { "" }
                );
                TrainingRunItem { run, in_bucket, current, detail }
            })
            .collect();
        self.selected_run = selected
            .and_then(|selected| self.runs.iter().position(|item| item.run == selected))
            .or((!self.runs.is_empty()).then_some(0));
    }

    /// Deletes the selected run from the bucket and this PC; every other PC deletes its copy when it next lists the
    /// runs (Model Sync, or the Toolbox's start).
    fn delete_run(&mut self, cx: &mut Context<Self>) {
        if !self.can_delete_run() {
            return;
        }
        let Some(run) = self.selected_run.and_then(|index| self.runs.get(index)).map(|item| item.run.clone()) else {
            return;
        };
        let answer = events::ask(
            cx,
            "Delete training run",
            format!(
                "Permanently delete {}?\n\nIt is removed from the bucket and from this PC: its training files, its \
                 phone files and its benchmark scores. Every other PC with the Toolbox deletes its copy too, unless it \
                 is that PC's current model. Models already published to the app are not affected.",
                run.model_version
            ),
            "Delete",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return anyhow::Ok(());
            }
            let services = this.update(cx, |page, cx| {
                page.is_busy = true;
                page.runs_status = format!("Deleting {}…", run.model_version);
                cx.notify();
                page.services.clone()
            })?;
            let target = run.clone();
            let deleting = services.clone();
            let result =
                rt::spawn(async move { deleting.training_run_sync.delete(&target, &CancellationToken::new()).await })
                    .await;
            let deleted = result.is_ok();
            this.update(cx, |page, cx| {
                page.is_busy = false;
                page.runs_status = match result {
                    Ok(()) => {
                        services
                            .log
                            .information("training-runs", &format!("Deleted {} everywhere.", run.model_version));
                        format!("Deleted {}.", run.model_version)
                    }
                    Err(error) => format!("Delete failed: {}", redact(&error, &page.services)),
                };
                cx.notify();
            })?;
            if deleted {
                // The list again, keeping the status that says what was deleted.
                let status = this.read_with(cx, |page, _| page.runs_status.clone())?;
                Self::load_runs(&this, cx).await?;
                this.update(cx, |page, cx| {
                    page.runs_status = format!("{status} {}", page.runs_status);
                    cx.notify();
                })?;
            }
            anyhow::Ok(())
        })
        .detach();
    }

    fn confirm_publish(&mut self, kind: &'static str, version: String, cx: &mut Context<Self>) {
        let answer = events::ask(
            cx,
            "Publish app model?",
            format!(
                "Publish {version} to the app’s {kind} download channel? Compatible phones will receive this version on their next Wi-Fi update."
            ),
            "Publish model",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |page, cx| {
                let current = match kind {
                    "set" => &page.current_set,
                    "artwork" => &page.current_artwork,
                    _ => &page.current_extractor,
                };
                if current.as_ref() == Some(&version) {
                    page.publish(kind, version, cx)
                } else {
                    page.publish_status = "The current model changed. Review it again.".into();
                    cx.notify();
                }
            });
        })
        .detach();
    }
    fn publish(&mut self, kind: &'static str, version: String, cx: &mut Context<Self>) {
        if !self.can_use_bucket() {
            return;
        }
        self.is_busy = true;
        self.publishing_kind = Some(kind);
        self.published_kinds.retain(|(published, _)| *published != kind);
        self.publish_status = format!("Publishing the current {kind} model…");
        cx.notify();
        let services = self.services.clone();
        let (progress, mut reports) = rt::channel::<PublishProgress>();
        let publish = rt::spawn(async move {
            let lines = progress.clone();
            let line = move |line: &str| {
                let _ = lines.unbounded_send(PublishProgress::Line(line.to_string()));
            };
            let uploaded = move |percent: i32| {
                let _ = progress.unbounded_send(PublishProgress::Uploaded(percent));
            };
            services
                .model_publish
                .publish(kind, &version, &line, &CancellationToken::new(), Some(&uploaded as &(dyn Fn(i32) + Sync)))
                .await
        });
        cx.spawn(async move |this, cx| {
            while let Some(report) = reports.next().await {
                this.update(cx, |page, cx| {
                    match report {
                        PublishProgress::Line(line) => {
                            page.publish_status = format!("Making the {kind} model's phone files: {line}");
                        }
                        // The bucket reports many times per percent: only a new percent reaches the page.
                        PublishProgress::Uploaded(percent) => {
                            if page.publish_percent == Some(percent) {
                                return;
                            }
                            page.publish_percent = Some(percent);
                            page.publish_status = format!("Uploading the {kind} model's phone files: {percent}%");
                        }
                    }
                    cx.notify();
                })?;
            }
            let result = publish.await;
            this.update(cx, |page, cx| {
                page.publish_status = match result {
                    Ok(published) => {
                        page.published_kinds.push((kind, published.model_version.clone()));
                        format!(
                            "Published {} (schema {}, {} MB). Apps built for that schema download it on Wi-Fi at their \
                             next start.",
                            published.model_version,
                            published.schema,
                            n1(published.bytes as f64 / 1_048_576.0)
                        )
                    }
                    Err(error) => format!("Publish failed: {}", redact(&error, &page.services)),
                };
                page.is_busy = false;
                page.publishing_kind = None;
                page.publish_percent = None;
                cx.notify();
            })
        })
        .detach();
    }

    fn can_use_bucket(&self) -> bool {
        !self.is_busy && !self.listing && self.is_configured
    }

    fn selected(&self) -> Option<&TrainingRunItem> {
        self.selected_run.and_then(|index| self.runs.get(index))
    }

    fn can_pull_run(&self) -> bool {
        !self.is_busy && !self.listing && self.selected().is_some_and(|item| item.in_bucket)
    }

    // This PC's current model stays: Card Identification and the suggestions use it.
    fn can_delete_run(&self) -> bool {
        self.can_use_bucket() && self.selected().is_some_and(|item| !item.current)
    }

    // One model the app downloads, named as the app's Profile names it, with the version Publish would send.
    fn publish_row(&self, icon: IconName, name: &'static str, kind: &'static str, cx: &mut Context<Self>) -> Div {
        let version = match kind {
            "artwork" => &self.current_artwork,
            "set" => &self.current_set,
            _ => &self.current_extractor,
        };
        // None while it isn't publishing; else the uploaded percent, or -1 while its phone files are made.
        let progress = (self.publishing_kind == Some(kind)).then(|| self.publish_percent.unwrap_or(-1));
        let target = version.clone();
        let published = self.published_kinds.iter().any(|(k, v)| *k == kind && Some(v) == version.as_ref());
        v_flex()
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(16.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(px(42.))
                            .rounded(px(10.))
                            .bg(theme::tint())
                            .text_color(theme::lavender())
                            .child(ui::icon(icon)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::BOLD).child(name))
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .text_color(theme::text_muted())
                                    .child(div().truncate().child(format!(
                                    "{kind} · {}",
                                    version.as_deref().map(ui::run_time).unwrap_or_else(|| "none on this PC yet".into())
                                )))
                                    .when(published, |el| {
                                        el.child(
                                            h_flex()
                                                .flex_none()
                                                .gap(px(4.))
                                                .text_color(theme::success())
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child("\u{a0}· published this session")
                                                .child(ui::icon(IconName::CircleCheck).size(px(12.))),
                                        )
                                    })
                                    .when(!published, |el| el.child(" · Published version unknown")),
                            )
                            .children(version.clone().map(|id| ui::dim(id).truncate())),
                    )
                    .child(
                        ui::secondary_button(
                            SharedString::from(format!("publish-{kind}")),
                            "Publish",
                            Some(IconName::CloudUpload),
                        )
                        .disabled(!self.can_use_bucket() || target.is_none())
                        .on_click(cx.listener(move |page, _, _, cx| {
                            if let Some(version) = target.clone() {
                                page.confirm_publish(kind, version, cx)
                            }
                        })),
                    ),
            )
            .children(progress.map(|progress| {
                // Making the phone files can't say how far it is: a moving bar. Uploading fills it.
                Progress::new(SharedString::from(format!("publish-progress-{kind}")))
                    .loading(progress < 0)
                    .value(progress.max(0) as f32)
            }))
    }
}

impl Render for ModelSyncPage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let publishing = ui::section(
            Some("App publication"),
            Some("Publishing makes a local model available to phones. Only uploads from this session can be verified."),
            vec![],
        )
        .child(ui::muted(if self.is_configured {
            self.publish_status.clone()
        } else {
            "Connect storage in S3 Bucket Sync to publish models.".into()
        }))
        .child(
            v_flex()
                .mt(px(16.))
                .gap(px(12.))
                .child(self.publish_row(IconName::Focus, "Card finder", "extractor", cx))
                .child(self.publish_row(IconName::Sparkles, "Card recognizer", "artwork", cx))
                .child(self.publish_row(IconName::Layers, "Set identifier (Beta)", "set", cx)),
        );

        let runs: AnyElement = if self.listing && self.runs.is_empty() {
            ui::muted("Reading available versions…").into_any_element()
        } else if self.runs.is_empty() {
            ui::empty_state(
                IconName::CloudDownload,
                if self.is_configured { "No training runs available" } else { "Connect storage in S3 Bucket Sync" },
                Some(if self.is_configured {
                    "Refresh after a training run has uploaded."
                } else {
                    "Remote training runs will appear here. Local models are available under On this PC."
                }),
            )
        } else {
            v_flex()
                .id("training-runs")
                .flex_1()
                .min_h_0()
                .gap(px(4.))
                .overflow_y_scroll()
                .children(self.runs.iter().enumerate().map(|(index, item)| {
                    let selected = self.selected_run == Some(index);
                    h_flex()
                        .id(("training-run", index))
                        .flex_none()
                        .gap(px(16.))
                        .py(px(10.))
                        .px(px(12.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if selected { theme::violet() } else { transparent_black() })
                        .cursor_pointer()
                        .map(|el| {
                            if selected {
                                el.bg(theme::tint_strong())
                            } else {
                                el.hover(|el| el.bg(theme::color_alpha(0xFFFFFF0A)))
                            }
                        })
                        .on_click(cx.listener(move |page, _, _, cx| {
                            page.selected_run = Some(index);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .justify_center()
                                .w(px(92.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(theme::tint())
                                .text_color(theme::lavender())
                                .text_size(px(11.))
                                .font_weight(FontWeight::BOLD)
                                .child(item.run.kind.to_uppercase()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.recipes.get(&item.run.model_version).map_or_else(
                                    || ui::run_time(&item.run.model_version),
                                    |recipe| format!("{recipe}  ·  {}", ui::run_time(&item.run.model_version)),
                                )),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_family(theme::MONO_FONT)
                                .text_size(px(12.))
                                .text_color(theme::text_muted())
                                .child(item.detail.clone()),
                        )
                }))
                .into_any_element()
        };

        let runs_section = ui::section(
            Some("Training history"),
            Some("Pull a training run to use it on this PC. Phones keep their published version."),
            vec![
                ui::icon_button("refresh-runs", IconName::RefreshCw, "List the runs again")
                    .outline()
                    .disabled(!self.can_use_bucket())
                    .on_click(cx.listener(|page, _, _, cx| page.refresh_runs(cx)))
                    .into_any_element(),
                ui::primary_button(
                    "pull-run",
                    if self.selected().is_some_and(|r| r.current) { "Download again" } else { "Pull to this PC" },
                    Some(IconName::Download),
                )
                .disabled(!self.can_pull_run())
                .on_click(cx.listener(|page, _, _, cx| page.pull_run(cx)))
                .into_any_element(),
            ],
        )
        .size_full()
        .min_h_0()
        .when(self.is_configured, |el| el.child(ui::muted(self.runs_status.clone()).mb(px(8.))))
        .children(self.pull_percent.map(|percent| {
            // Full and moving while the downloaded run imports.
            div().mb(px(12.)).child(
                Progress::new("pull-progress")
                    .loading(percent == 100 || percent == PHONE_FILES)
                    .value(if percent == PHONE_FILES { 100. } else { percent as f32 }),
            )
        }))
        .child(runs);

        let tabs = ui::segmented(
            ["Training history", "On this PC", "App publication"]
                .into_iter()
                .enumerate()
                .map(|(i, label)| {
                    (
                        label,
                        self.tab == i,
                        cx.listener(move |p, _, _, cx| {
                            p.tab = i;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
        );
        let page = ui::page(("model-sync-page", self.tab), self.tab != 0)
            .child(ui::page_header(DISPLAY_NAME, DESCRIPTION, None, vec![]))
            .child(tabs);
        match self.tab {
            1 => page.child(
                ui::section(
                    Some("Current local versions"),
                    Some("Benchmark the local export before publishing."),
                    vec![],
                )
                .children(
                    [
                        ("Card finder", self.current_extractor.clone(), events::BenchmarkModel::Finder),
                        ("Card recognizer", self.current_artwork.clone(), events::BenchmarkModel::Recognizer),
                        ("Set identifier", self.current_set.clone(), events::BenchmarkModel::Set),
                    ]
                    .into_iter()
                    .map(|(label, version, kind)| {
                        h_flex()
                            .gap(px(10.))
                            .py(px(12.))
                            .border_b_1()
                            .border_color(theme::hairline())
                            .child(ui::heading(label, 16.).w(px(160.)))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(ui::muted(
                                        version
                                            .as_deref()
                                            .map(ui::run_time)
                                            .unwrap_or_else(|| "No model on this PC".into()),
                                    ))
                                    .children(version.clone().map(|v| ui::dim(v).truncate())),
                            )
                            .child(ui::benchmark_button(kind, version))
                    }),
                ),
            ),
            2 => page.child(publishing),
            _ => page.child(runs_section.flex_1()).when_some(self.selected(), |el, selected| {
                el.child(
                    h_flex()
                        .flex_none()
                        .justify_between()
                        .gap(px(12.))
                        .child(ui::dim(format!("Selected  ·  {}", selected.run.model_version)))
                        .when(!selected.current, |el| {
                            el.child(
                                ui::secondary_button("delete-run", "Delete from all PCs…", Some(IconName::Trash))
                                    .danger()
                                    .disabled(!self.can_delete_run())
                                    .on_click(cx.listener(|page, _, _, cx| page.delete_run(cx))),
                            )
                        }),
                )
            }),
        }
    }
}

/// This PC's current (artwork, extraction, set) model versions.
fn current_versions(services: &Services) -> (Option<String>, Option<String>, Option<String>) {
    (
        services.training_run_sync.current_version(TrainingRunSyncService::ARTWORK_KIND),
        services.training_run_sync.current_version(TrainingRunSyncService::EXTRACTION_KIND),
        services.training_run_sync.current_version(TrainingRunSyncService::SET_KIND),
    )
}

/// An error's message without the bucket's keys (DatasetSyncViewModel.Redact, with nothing typed).
fn redact(error: &anyhow::Error, services: &Services) -> String {
    let mut message = replace_ignore_case(&format!("{error:#}"), "SecretAccessKey", "credential");
    message = replace_ignore_case(&message, "AccessKey", "credential");
    if let Some(stored) = services.camera_dataset_sync.load_credentials() {
        for secret in [stored.secret_access_key, stored.access_key_id] {
            if !secret.is_empty() {
                message = message.replace(&secret, "[redacted]");
            }
        }
    }
    message
}

/// C#'s N1.
fn n1(value: f64) -> String {
    let text = format!("{value:.1}");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, "0"));
    format!("{}.{fraction}", n0(whole))
}
