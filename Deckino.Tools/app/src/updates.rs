//! The sidebar's footer work (the C# ShellViewModel): from the first window on, look for a Toolbox update now and
//! every minute (the training PC stays open for days), and once share the newest finished training runs the bucket
//! doesn't have yet. The update button's first click downloads the newest version (checked again at the click, and a
//! newer one published after the download replaces it on the button); the second restarts into it.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use deckino_core::services::Services;
use deckino_core::toolbox_update::UpdateInfo;
use futures::StreamExt;
use gpui_kit::*;
use tokio_util::sync::CancellationToken;

use crate::rt;
use crate::shell::UpdateStatus;

const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(60);

pub struct Updates {
    services: Arc<Services>,
    status: Entity<UpdateStatus>,
    update: Option<UpdateInfo>,
    check_failed: bool, // logs the first failed check only, not one a minute while offline
    downloaded: bool,
    downloading: bool,
    failed: Option<String>, // the version the last restart meant to install, when this is still the old one
}

/// Written just before the restart into an update, read at the next start: still the old version means the install
/// failed, and saying so beats offering the same update again as if nothing happened.
const UPDATE_ATTEMPT_FILE: &str = "update-attempt.txt";

fn version(update: &UpdateInfo) -> String {
    update.TargetFullRelease.Version.to_string()
}

/// Keep the raw package version for Velopack and restart verification. See scripts/toolbox-version.ps1.
fn display_version(package: &str) -> String {
    let raw = package.trim_start_matches('v');
    if let Some((minor, patch)) = raw.strip_prefix("10001.").and_then(|v| v.split_once('.'))
        && let Ok(patch) = patch.parse::<u16>()
    {
        return format!("v1.{minor}.{patch:02}");
    }
    format!("v{raw}")
}

impl Updates {
    pub fn start(services: Arc<Services>, status: Entity<UpdateStatus>, cx: &mut App) -> Entity<Updates> {
        let updates = cx.new(|_| Updates {
            services,
            status,
            update: None,
            check_failed: false,
            downloaded: false,
            downloading: false,
            failed: None,
        });
        let weak = updates.downgrade();
        updates.update(cx, |this, cx| {
            let attempt = this.services.paths.data_root.join(UPDATE_ATTEMPT_FILE);
            if let Ok(target) = std::fs::read_to_string(&attempt) {
                let _ = std::fs::remove_file(&attempt);
                let target = target.trim().to_string();
                if this.services.toolbox_update.current_version() != format!("v{target}") {
                    this.services.log.error(
                        "update",
                        &format!(
                            "The update to v{target} did not install: something held the install folder. Velopack's \
                             log says what: %LOCALAPPDATA%\\velopack\\velopack_Deckino.Toolbox.log."
                        ),
                        None,
                    );
                    this.failed = Some(target);
                }
            }
            this.status.update(cx, |status, _| {
                status.on_click = Some(Rc::new(move |_, cx| {
                    let _ = weak.update(cx, |this, cx| this.click(cx));
                }));
            });
        });
        let entity = updates.clone();
        cx.spawn(async move |cx| {
            Self::check(&entity, cx).await;
            let services = entity.read_with(cx, |this, _| this.services.clone());
            let runs = services.clone();
            // Runs deleted on another PC go first: this PC might otherwise upload one of them again.
            match rt::spawn(async move { runs.training_run_sync.apply_deletions(&CancellationToken::new()).await })
                .await
            {
                Ok(versions) => {
                    for version in versions {
                        services
                            .log
                            .information("training-runs", &format!("Deleted {version}: deleted on another PC."));
                    }
                }
                Err(error) => services.log.error(
                    "training-runs",
                    "Deleting runs deleted on another PC failed; the next start tries again.",
                    Some(&error),
                ),
            }
            let runs = services.clone();
            match rt::spawn(async move { runs.training_run_sync.upload_missing(&CancellationToken::new()).await }).await
            {
                Ok(versions) => {
                    for version in versions {
                        services.log.information("training-runs", &format!("Uploaded {version} to the bucket."));
                    }
                }
                Err(error) => services.log.error(
                    "training-runs",
                    "Uploading the newest training runs failed; the next start tries again.",
                    Some(&error),
                ),
            }
            if !services.toolbox_update.is_installed() {
                return;
            }
            loop {
                cx.background_executor().timer(UPDATE_CHECK_INTERVAL).await;
                Self::check(&entity, cx).await;
            }
        })
        .detach();
        updates
    }

    fn label(&self, current: &str) -> String {
        match &self.failed {
            // A start the restart didn't make applies the downloaded update before anything else runs.
            Some(target) => format!("{current} · {} failed to install. Reopen Toolbox.", display_version(target)),
            None => current.to_string(),
        }
    }

    fn set(&self, cx: &mut App, edit: impl FnOnce(&mut UpdateStatus)) {
        self.status.update(cx, |status, cx| {
            edit(status);
            cx.notify();
        });
    }

    async fn check(entity: &Entity<Updates>, cx: &mut AsyncApp) {
        let services = entity.read_with(cx, |this, _| this.services.clone());
        let updates = &services.toolbox_update;
        if !updates.is_installed() {
            entity.update(cx, |this, cx| {
                this.set(cx, |status| {
                    status.version_status = concat!("v", env!("DECKINO_TOOLBOX_VERSION"), " · Dev").into()
                })
            });
            return;
        }
        if entity.read_with(cx, |this, _| this.downloading) {
            return;
        }
        let current = display_version(&updates.current_version());
        if !updates.is_bucket_connected() {
            entity.update(cx, |this, cx| {
                this.set(cx, |status| {
                    status.version_status = format!("{current} · connect the bucket for updates").into()
                })
            });
            return;
        }
        let checker = services.clone();
        let result = rt::spawn(async move { checker.toolbox_update.check().await }).await;
        entity.update(cx, |this, cx| match result {
            Ok(_) if this.downloading => {} // a click started a download meanwhile; it checked again itself
            Ok(found) => {
                this.check_failed = false;
                let offered = this.update.as_ref().map(version);
                match found {
                    // New, or newer than the one offered (or already downloaded): offer that one instead.
                    Some(update) if offered.as_deref() != Some(version(&update).as_str()) => {
                        let text = format!("Update to {}", display_version(&version(&update)));
                        this.update = Some(update);
                        this.downloaded = false;
                        let label = this.label(&current);
                        this.set(cx, |status| {
                            status.version_status = label.into();
                            status.button_text = Some(text.into());
                            status.button_enabled = true;
                        });
                    }
                    _ => {
                        let text = if this.downloaded {
                            format!("{current} · or it installs at the next start")
                        } else {
                            this.label(&current)
                        };
                        this.set(cx, |status| status.version_status = text.into());
                    }
                }
            }
            Err(error) => {
                if !this.check_failed {
                    this.services.log.error(
                        "update",
                        "Toolbox update check failed; it retries every minute.",
                        Some(&error),
                    );
                }
                this.check_failed = true;
                this.set(cx, |status| {
                    status.version_status = format!("{current} · update check failed; see the log").into()
                });
            }
        });
    }

    fn click(&mut self, cx: &mut Context<Self>) {
        let Some(update) = self.update.clone() else {
            return;
        };
        // Downloading, or asking whether to restart: one at a time.
        if self.downloading {
            return;
        }
        let current = display_version(&self.services.toolbox_update.current_version());
        if self.downloaded {
            // A restart would kill a training run or import; the update still installs at the next start.
            if self.services.coordinator.is_busy() {
                self.set(cx, |status| {
                    status.version_status = format!("{current} · finish or cancel the running job, then restart").into()
                });
                return;
            }
            // A restart closes the window, so it asks what closing asks (remove_window skips the close handler).
            match crate::ask_before_closing(&self.services, cx) {
                None => self.restart(&update, cx),
                Some(answer) => {
                    self.downloading = true;
                    cx.spawn(async move |this, cx| {
                        let accepted = answer.await.unwrap_or(false);
                        let _ = this.update(cx, |this, cx| {
                            this.downloading = false;
                            if accepted {
                                this.restart(&update, cx);
                            }
                        });
                    })
                    .detach();
                }
            }
            return;
        }
        self.downloading = true;
        self.set(cx, |status| {
            status.button_text = Some("Downloading 0%".into());
            status.button_enabled = false;
        });
        let services = self.services.clone();
        let (progress, mut percents) = rt::channel::<i32>();
        let offered = update.clone();
        let download = rt::spawn(async move {
            // The button may have offered this version hours ago: take the newest one now, so the restart doesn't
            // land on a version that is already out of date.
            let target = match services.toolbox_update.check().await {
                Ok(Some(newest)) => newest,
                _ => offered,
            };
            services
                .toolbox_update
                .download(
                    &target,
                    &move |percent| {
                        let _ = progress.unbounded_send(percent);
                    },
                    &CancellationToken::new(),
                )
                .await
                .map(|()| target)
        });
        cx.spawn(async move |this, cx| {
            while let Some(percent) = percents.next().await {
                let _ = this.update(cx, |this, cx| {
                    this.set(cx, |status| status.button_text = Some(format!("Downloading {percent}%").into()))
                });
            }
            let result = download.await;
            let _ = this.update(cx, |this, cx| {
                this.downloading = false;
                match result {
                    Ok(target) => {
                        this.update = Some(target);
                        this.downloaded = true;
                        this.set(cx, |status| {
                            status.button_text = Some("Restart to update".into());
                            status.button_enabled = true;
                            status.version_status = format!("{current} · or it installs at the next start").into();
                        });
                    }
                    Err(error) => {
                        this.services.log.error("update", "Downloading the Toolbox update failed.", Some(&error));
                        this.set(cx, |status| {
                            status.button_text =
                                Some(format!("Update to {}", display_version(&version(&update))).into());
                            status.button_enabled = true;
                            status.version_status = format!("{current} · download failed; see the log").into();
                        });
                    }
                }
            });
        })
        .detach();
    }

    fn restart(&mut self, update: &UpdateInfo, cx: &mut Context<Self>) {
        self.services.log.information("update", &format!("Restarting into v{}.", version(update)));
        // Services stop before Update.exe starts, and the process exits right after. Update.exe can't open this
        // process to wait for it ("Access is denied"), so it renames the install folder about a second later and gives
        // up after ten: a slow stop (a dataset sync finishing its pass) held the folder past that, the apply failed,
        // and the old version restarted and offered the update again (2026.1203.1427 on the laptop).
        crate::stop_services(&self.services);
        if let Err(error) = self.services.toolbox_update.install_after_exit(update) {
            self.services.log.error("update", "Starting the update failed.", Some(&error));
            let current = display_version(&self.services.toolbox_update.current_version());
            self.set(cx, |status| {
                status.version_status = format!("{current} · update failed to start; restart the Toolbox").into()
            });
            return;
        }
        let _ = std::fs::write(self.services.paths.data_root.join(UPDATE_ATTEMPT_FILE), version(update));
        std::process::exit(0);
    }
}
