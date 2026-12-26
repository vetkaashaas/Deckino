//! Separate publishing to phones from moving training runs between PCs.
mod dashboard;
mod inventory;
mod panels;

use super::model_benchmarks::model_date;
use crate::pages::sync_ui::*;
use crate::ui::Tone;
use deckino_core::n0;
use gpui_kit::component::{Sizable, button::Button};
use inventory::*;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use deckino_core::services::Services;
use deckino_core::training_run_sync::{BucketTrainingRun, TrainingRunSyncService};
use futures::StreamExt;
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

fn mb(bytes: i64) -> String {
    format!("{} MB", n1(bytes as f64 / 1_048_576.))
}
fn count(n: usize, unit: &str) -> String {
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[derive(Clone, Copy)]
enum Panel {
    Guide,
    Log,
    App(usize),
    Run(usize),
    Review,
    Backup,
}
enum Job {
    Publish(Vec<Channel>),
    Backup(Vec<BucketTrainingRun>),
    Download(BucketTrainingRun),
    Activate(Model, BucketTrainingRun),
    Prepare(Model, String),
    Delete(BucketTrainingRun),
}
enum Update {
    Activity(String),
    Percent(i32),
}
impl Job {
    async fn perform(
        self,
        services: &Services,
        tx: futures::channel::mpsc::UnboundedSender<Update>,
    ) -> anyhow::Result<String> {
        let cancel = CancellationToken::new();
        let sync = &services.training_run_sync;
        let publisher = &services.model_publish;
        let log = |s: String| {
            let _ = tx.unbounded_send(Update::Activity(s));
        };
        let progress = |n| {
            let _ = tx.unbounded_send(Update::Percent(n));
        };
        let lines = |s: &str| log(s.to_owned());
        match self {
            Self::Publish(channels) => {
                let _lease = services.coordinator.acquire("publish app updates")?;
                for channel in &channels {
                    let kind = channel.model.channel();
                    let version = channel.local.as_deref().ok_or_else(|| anyhow::anyhow!("No local model"))?;
                    log(format!("Publishing {version}…"));
                    anyhow::ensure!(
                        channel.publishable()
                            && publisher.live_version(kind, channel.schema, &cancel).await? == channel.live
                            && Some(publisher.inspect_export(kind, version)?) == channel.export,
                        "The update changed. Refresh and review {} again.",
                        channel.model.name()
                    );
                    publisher.publish(kind, version, &lines, &cancel, Some(&progress)).await.map_err(|e| {
                        e.context(format!("Could not publish {version}. Check the activity log for completed updates."))
                    })?;
                    log(format!("Published {version} to the app."));
                }
                Ok(format!("Published {}.", count(channels.len(), "update")))
            }
            Self::Backup(runs) => {
                for run in &runs {
                    log(format!("Backing up {}…", run.model_version));
                    sync.backup_run(run, &cancel).await.map_err(|e| {
                        e.context(format!(
                            "Could not back up {}. Check the activity log for completed backups.",
                            run.model_version
                        ))
                    })?;
                    log(format!("Backed up {}.", run.model_version));
                }
                Ok(format!("Backed up {} to S3.", count(runs.len(), "run")))
            }
            Self::Download(run) => {
                log(format!("Downloading {}…", run.model_version));
                sync.download_run(&run, &cancel, &progress).await?;
                Ok(format!("Downloaded and verified {}. Open the run to use it on this PC.", run.model_version))
            }
            Self::Activate(model, run) => {
                let _lease = services.coordinator.acquire("use a training run")?;
                let v = &run.model_version;
                log(format!("Making {v} current on this PC…"));
                sync.activate(&run, &cancel).await?;
                if model != Model::Set && publisher.can_make_phone_files() {
                    log(format!("{v} is current. Checking mobile files…"));
                    publisher
                        .make_benchmark_phone_files(model.channel(), v, &lines, &cancel)
                        .await
                        .map_err(|e| e.context(format!("{v} is current on this PC, but the mobile check failed")))?;
                }
                Ok(format!("{v} is now current on this PC. App updates are unchanged."))
            }
            Self::Prepare(model, v) => {
                let _lease = services.coordinator.acquire("prepare mobile files")?;
                log(format!("Preparing {v}…"));
                publisher.make_benchmark_phone_files(model.channel(), &v, &lines, &cancel).await?;
                publisher.inspect_export(model.channel(), &v)?;
                Ok(format!("Verified the mobile files for {v}."))
            }
            Self::Delete(run) => {
                log(format!("Deleting {}…", run.model_version));
                sync.delete(&run, &cancel).await?;
                Ok(format!("Deleted {}.", run.model_version))
            }
        }
    }
}

pub struct ModelSyncPage {
    services: Arc<Services>,
    inventory: Inventory,
    runs_tab: bool,
    model: Model,
    panel: Option<Panel>,
    choices: Vec<(usize, bool)>,
    busy: bool,
    progress: Option<i32>,
    activity: Vec<String>,
    outcome: Option<(Tone, String)>,
    checked: Option<Instant>,
}
impl ModelSyncPage {
    fn new(services: Arc<Services>) -> Self {
        Self {
            services,
            inventory: Inventory::default(),
            runs_tab: false,
            model: Model::Finder,
            panel: None,
            choices: vec![],
            busy: false,
            progress: None,
            activity: vec![],
            outcome: None,
            checked: None,
        }
    }
    fn record(&mut self, message: String) {
        if self.activity.len() >= 200 {
            self.activity.remove(0);
        }
        self.activity.push(message);
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            self.outcome = None;
            self.load(cx);
        }
    }
    fn load(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.panel = None;
        self.progress = None;
        self.record("Checking app updates and training runs…".into());
        let inventory = rt::spawn(Inventory::load(self.services.clone()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = inventory.await;
            let _ = this.update(cx, |page, cx| {
                page.busy = false;
                match result {
                    Ok(inventory) => {
                        for message in &inventory.warnings {
                            page.record(message.clone());
                        }
                        page.record(format!(
                            "Checked {} · {}.",
                            count(inventory.runs.len(), "training run"),
                            chrono::Local::now().format("%H:%M:%S")
                        ));
                        page.inventory = inventory;
                        page.checked = Some(Instant::now());
                    }
                    Err(error) => {
                        page.inventory = Inventory::default();
                        page.checked = None;
                        page.outcome = Some((Tone::Danger, redact(&error, &page.services)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.panel = None;
        self.busy = true;
        self.outcome = None;
        let services = self.services.clone();
        let (tx, mut rx) = rt::channel();
        let task = rt::spawn(async move {
            let result = job.perform(&services, tx).await;
            if let Err(error) = &result {
                services.log.error("model-sync", "Model Sync failed.", Some(error));
            }
            result
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            while let Some(update) = rx.next().await {
                let _ = this.update(cx, |page, cx| {
                    match update {
                        Update::Activity(s) => {
                            page.progress = None;
                            page.record(s);
                        }
                        Update::Percent(n) => page.progress = Some(n),
                    }
                    cx.notify();
                });
            }
            let result = task.await;
            let _ = this.update(cx, |page, cx| {
                let (tone, line) = match result {
                    Ok(s) => (Tone::Success, s),
                    Err(error) => (Tone::Danger, redact(&error, &page.services)),
                };
                page.record(line.clone());
                page.outcome = Some((tone, line));
                page.load(cx);
            });
        })
        .detach();
    }

    fn delete(&mut self, index: usize, cx: &mut Context<Self>) {
        let run = &self.inventory.runs[index];
        if self.busy || !self.inventory.online || run.current {
            return;
        }
        let item = run.item.clone();
        let answer = events::ask(
            cx,
            "Delete training run",
            format!(
                "Permanently delete {} from the bucket and all PCs?\n\nThis removes its training files, mobile files and benchmark scores. Other PCs keep a run while it is their current model. Published app files are unaffected.",
                item.model_version
            ),
            "Delete",
            Some("Cancel"),
        );
        cx.spawn(async move |this, cx| {
            if answer.await.unwrap_or(false) {
                let _ = this.update(cx, |page, cx| page.start(Job::Delete(item), cx));
            }
        })
        .detach();
    }

    fn open(&mut self, panel: Panel, cx: &mut Context<Self>) {
        if self.busy && !matches!(panel, Panel::Guide | Panel::Log) {
            return;
        }
        self.panel = Some(panel);
        cx.notify();
    }
    fn review(&mut self, backup: bool, single: Option<usize>, cx: &mut Context<Self>) {
        let lone = single.map(|i| vec![(i, true)]);
        self.choices = lone.unwrap_or_else(|| {
            if backup {
                self.inventory.runs.iter().enumerate().filter(|(_, r)| r.backup()).map(|(i, _)| (i, true)).collect()
            } else {
                self.inventory.channels.iter().enumerate().filter(|(_, c)| c.ready()).map(|(i, _)| (i, true)).collect()
            }
        });
        self.open(if backup { Panel::Backup } else { Panel::Review }, cx);
    }
    fn confirm(&mut self, backup: bool, cx: &mut Context<Self>) {
        if self.busy || !self.choices.iter().any(|&(_, selected)| selected) {
            return;
        }
        let selected = self.choices.iter().filter_map(|&(index, selected)| selected.then_some(index));
        let job = if backup {
            Job::Backup(selected.map(|i| self.inventory.runs[i].item.clone()).collect())
        } else {
            Job::Publish(selected.map(|i| self.inventory.channels[i].clone()).collect())
        };
        self.start(job, cx);
    }
}
