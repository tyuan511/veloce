//! Shared application update state observed by both the main workspace toolbar
//! badge and the Settings → Software Updates panel.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{App, AppContext as _, Context, Entity, Global};

use crate::{
    i18n::{tr, trf},
    settings::AppSettings,
    updater::{self, DownloadOutcome, PreparedUpdate, Progress, Release},
};

/// Global handle to the shared update coordinator entity.
#[derive(Clone)]
pub struct UpdateService(pub Entity<UpdateCenter>);

impl Global for UpdateService {}

#[derive(Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Current,
    Failed(String),
    Available {
        release: Release,
        target: Option<PathBuf>,
        error: Option<String>,
    },
    Downloading {
        percent: u8,
        cancel: Option<Arc<AtomicBool>>,
    },
    Preparing,
    Ready {
        version: String,
        update: PreparedUpdate,
    },
    Restarting,
}

impl UpdateState {
    pub fn badge(&self) -> Option<&'static str> {
        match self {
            Self::Available { .. } => Some(tr("Update Available")),
            Self::Downloading { .. } | Self::Preparing => Some(tr("Updating")),
            Self::Ready { .. } => Some(tr("Update Ready")),
            _ => None,
        }
    }
}

pub struct UpdateCenter {
    pub state: UpdateState,
    pub checking: bool,
    pub notice: Option<String>,
}

impl UpdateCenter {
    pub fn init(cx: &mut App) -> Entity<Self> {
        let entity = cx.new(|_| Self {
            state: UpdateState::Idle,
            checking: false,
            notice: None,
        });
        cx.set_global(UpdateService(entity.clone()));
        entity
    }

    pub fn check_updates(&mut self, cx: &mut Context<Self>) {
        if self.checking
            || matches!(
                self.state,
                UpdateState::Downloading { .. }
                    | UpdateState::Preparing
                    | UpdateState::Restarting
            )
        {
            return;
        }
        self.checking = true;
        self.notice = None;
        if matches!(
            self.state,
            UpdateState::Idle | UpdateState::Current | UpdateState::Failed(_)
        ) {
            self.state = UpdateState::Checking;
        }
        let mirror_pref = cx.global::<AppSettings>().update_mirror;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { updater::check(mirror_pref) })
                .await;
            let _ = this.update(cx, |center, cx| {
                center.checking = false;
                let prev = std::mem::take(&mut center.state);
                let (next, toast) = resolve_update_check(prev, result, updater::installed_bundle);
                center.state = next;
                if let Some(msg) = toast {
                    center.notice = Some(msg);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn download_update(&mut self, cx: &mut Context<Self>) {
        let UpdateState::Available {
            release,
            target: Some(target),
            ..
        } = &self.state
        else {
            return;
        };
        let release = release.clone();
        let target = target.clone();
        let (tx, rx) = async_channel::bounded::<Progress>(32);
        let cancel = Arc::new(AtomicBool::new(false));
        self.state = UpdateState::Downloading {
            percent: 0,
            cancel: Some(cancel.clone()),
        };

        let job_release = release.clone();
        let job_target = target.clone();
        let job_cancel = cancel;
        let download_task = cx
            .background_executor()
            .spawn(async move { updater::prepare(job_release, job_target, tx, job_cancel) });

        cx.spawn(async move |this, cx| {
            while let Ok(progress) = rx.recv().await {
                let updated = this.update(cx, |center, cx| {
                    match progress {
                        Progress::Download(pct) => {
                            if let UpdateState::Downloading { percent, .. } = &mut center.state {
                                *percent = pct;
                            }
                        }
                        Progress::Preparing => center.state = UpdateState::Preparing,
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
            let result = download_task.await;
            let _ = this.update(cx, |center, cx| {
                center.state = match result {
                    Ok(DownloadOutcome::Ready(update)) => UpdateState::Ready {
                        version: release.version.to_string(),
                        update,
                    },
                    Ok(DownloadOutcome::Manual) => UpdateState::Available {
                        release,
                        target: None,
                        error: None,
                    },
                    Ok(DownloadOutcome::Cancelled) => UpdateState::Available {
                        release,
                        target: Some(target),
                        error: None,
                    },
                    Err(e) => UpdateState::Available {
                        release,
                        target: Some(target),
                        error: Some(format!("{e:#}")),
                    },
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn trigger_action(&mut self, cx: &mut Context<Self>) {
        match &mut self.state {
            UpdateState::Idle | UpdateState::Current | UpdateState::Failed(_) => {
                self.check_updates(cx);
            }
            UpdateState::Available {
                release,
                target: None,
                ..
            } => {
                let _ = open::that_detached(release.page());
            }
            UpdateState::Available { .. } => self.download_update(cx),
            UpdateState::Downloading { cancel, .. } => {
                if let Some(flag) = cancel.take() {
                    flag.store(true, Ordering::Relaxed);
                }
                cx.notify();
            }
            UpdateState::Ready { update, .. } => match update.restart() {
                Ok(()) => {
                    self.state = UpdateState::Restarting;
                    cx.quit();
                }
                Err(e) => {
                    self.notice = Some(format!("{e:#}"));
                    cx.notify();
                }
            },
            _ => {}
        }
    }
}

/// Pure state machine resolution when an update check finishes.
pub fn resolve_update_check(
    prev: UpdateState,
    result: anyhow::Result<Option<Release>>,
    bundle: impl FnOnce() -> Option<PathBuf>,
) -> (UpdateState, Option<String>) {
    match prev {
        // Never interrupt an active download, staging, or restart.
        s @ (UpdateState::Downloading { .. }
        | UpdateState::Preparing
        | UpdateState::Restarting) => (s, None),
        UpdateState::Available {
            release: existing,
            target: existing_target,
            error: existing_error,
        } => match result {
            Ok(Some(fetched)) if fetched.version > existing.version => {
                let new_ver = fetched.version.to_string();
                let next = UpdateState::Available {
                    target: fetched.asset.as_ref().and_then(|_| bundle()),
                    release: fetched,
                    error: None,
                };
                let toast = trf("Newer version v{} found", &[&new_ver]);
                (next, Some(toast))
            }
            Ok(Some(fetched)) if fetched.version == existing.version => (
                UpdateState::Available {
                    target: fetched.asset.as_ref().and_then(|_| bundle()),
                    release: fetched,
                    error: existing_error,
                },
                None,
            ),
            // Keep existing Available when a stale mirror returns an older version or check fails.
            Ok(Some(_)) | Err(_) => (
                UpdateState::Available {
                    release: existing,
                    target: existing_target,
                    error: existing_error,
                },
                None,
            ),
            Ok(None) => (UpdateState::Current, None),
        },
        UpdateState::Ready { version, update } => match result {
            Ok(Some(fetched))
                if semver::Version::parse(&version).is_ok_and(|cur| fetched.version > cur) =>
            {
                let new_ver = fetched.version.to_string();
                let next = UpdateState::Available {
                    target: fetched.asset.as_ref().and_then(|_| bundle()),
                    release: fetched,
                    error: None,
                };
                let toast = trf(
                    "Newer version v{} is available; please download it",
                    &[&new_ver],
                );
                (next, Some(toast))
            }
            _ => (UpdateState::Ready { version, update }, None),
        },
        UpdateState::Idle
        | UpdateState::Checking
        | UpdateState::Current
        | UpdateState::Failed(_) => match result {
            Ok(Some(release)) => (
                UpdateState::Available {
                    target: release.asset.as_ref().and_then(|_| bundle()),
                    release,
                    error: None,
                },
                None,
            ),
            Ok(None) => (UpdateState::Current, None),
            Err(error) => (UpdateState::Failed(format!("{error:#}")), None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_release(version: &str) -> Release {
        Release {
            version: semver::Version::parse(version).expect("valid semver"),
            asset: None,
            repository: "tyuan511/veloce".to_owned(),
        }
    }

    #[test]
    fn recheck_upgrades_available_to_newer_version() {
        let prev = UpdateState::Available {
            release: sample_release("0.1.2"),
            target: None,
            error: Some("old err".into()),
        };
        let (next, toast) =
            resolve_update_check(prev, Ok(Some(sample_release("0.2.0"))), || None);
        match next {
            UpdateState::Available { release, error, .. } => {
                assert_eq!(release.version.to_string(), "0.2.0");
                assert!(error.is_none());
            }
            _ => panic!("expected Available state"),
        }
        assert!(toast.is_some());
    }

    #[test]
    fn recheck_keeps_higher_available_on_stale_mirror_or_error() {
        let prev = UpdateState::Available {
            release: sample_release("0.2.0"),
            target: None,
            error: None,
        };
        let (after_stale, toast1) =
            resolve_update_check(prev, Ok(Some(sample_release("0.1.5"))), || None);
        match &after_stale {
            UpdateState::Available { release, .. } => {
                assert_eq!(release.version.to_string(), "0.2.0");
            }
            _ => panic!("expected Available state"),
        }
        assert!(toast1.is_none());

        let (after_err, toast2) =
            resolve_update_check(after_stale, Err(anyhow::anyhow!("timeout")), || None);
        match after_err {
            UpdateState::Available { release, .. } => {
                assert_eq!(release.version.to_string(), "0.2.0");
            }
            _ => panic!("expected Available state"),
        }
        assert!(toast2.is_none());
    }

    #[test]
    fn recheck_updates_current_and_idle_normally() {
        let (next, _) = resolve_update_check(
            UpdateState::Current,
            Ok(Some(sample_release("0.2.0"))),
            || None,
        );
        assert!(matches!(next, UpdateState::Available { .. }));

        let (next_none, _) = resolve_update_check(UpdateState::Idle, Ok(None), || None);
        assert!(matches!(next_none, UpdateState::Current));

        let (next_err, _) =
            resolve_update_check(UpdateState::Idle, Err(anyhow::anyhow!("offline")), || None);
        assert!(matches!(next_err, UpdateState::Failed(_)));
    }
}
