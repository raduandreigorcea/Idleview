//! The app's footprint on the machine it runs on: starting with the computer, keeping
//! the display awake, and noticing (and on Windows and macOS installing) a newer release.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;

use crate::settings_manager::SystemSettings;

/// Where releases are published (see .github/workflows/release.yml).
const RELEASES_API: &str = "https://api.github.com/repos/raduandreigorcea/Idleview/releases/latest";
/// First check shortly after startup (the network may still be coming up), then daily.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(60);
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// A release newer than the one running.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Update {
    pub version: String,
    /// The release page, where the installers are.
    pub url: String,
}

/// Handle to the machine-facing parts, managed as Tauri state and shared with the
/// HTTP server.
#[derive(Clone)]
pub struct System {
    keep_awake: mpsc::Sender<bool>,
    update: Arc<Mutex<Option<Update>>>,
    version: String,
    installing: Arc<AtomicBool>,
}

impl System {
    pub fn start(app: &AppHandle) -> Self {
        let system = Self {
            keep_awake: keep_awake_thread(),
            update: Arc::new(Mutex::new(None)),
            version: app.package_info().version.to_string(),
            installing: Arc::new(AtomicBool::new(false)),
        };
        let found = system.update.clone();
        let current = app.package_info().version.clone();
        tauri::async_runtime::spawn(watch_for_updates(current, found));
        system
    }

    /// Make the machine match the settings. Called at startup and after every change.
    pub fn apply(&self, app: &AppHandle, settings: &SystemSettings) {
        let _ = self.keep_awake.send(settings.keep_screen_on);
        set_launch_at_login(app, settings.launch_at_login);
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn update(&self) -> Option<Update> {
        self.update.lock().ok().and_then(|update| update.clone())
    }

    /// Claim the one install that may run at a time. False if one already is.
    pub fn begin_install(&self) -> bool {
        !self.installing.swap(true, Ordering::SeqCst)
    }

    pub fn end_install(&self) {
        self.installing.store(false, Ordering::SeqCst);
    }
}

/// Whether this build can install an update itself. Releases sign their Windows and
/// macOS installers for the updater; on Linux only an AppImage could be updated in
/// place, and Idleview ships .deb and .rpm, so there the panel links to the release.
pub const CAN_INSTALL_UPDATES: bool =
    !cfg!(debug_assertions) && cfg!(any(target_os = "windows", target_os = "macos"));

/// Download the release named by latest.json, check its signature against the public
/// key in tauri.conf.json, install it and restart. `report` hears each stage. Returns
/// only on failure: success ends with the restart.
pub async fn install_update(app: &AppHandle, report: impl Fn(&str)) -> Result<(), String> {
    use tauri_plugin_updater::UpdaterExt;

    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "Idleview is already up to date".to_string())?;

    report("downloading");
    update
        .download_and_install(|_, _| {}, || report("installing"))
        .await
        .map_err(|e| e.to_string())?;

    report("restarting");
    app.restart();
}

/// Whether launch-at-login can be set. A development build would register the dev
/// binary in the user's startup items, so it never touches them.
pub const LAUNCH_AT_LOGIN_SUPPORTED: bool = !cfg!(debug_assertions);

fn set_launch_at_login(app: &AppHandle, wanted: bool) {
    if !LAUNCH_AT_LOGIN_SUPPORTED {
        return;
    }
    let autolaunch = app.autolaunch();
    let result = match autolaunch.is_enabled() {
        Ok(enabled) if enabled == wanted => Ok(()),
        _ if wanted => autolaunch.enable(),
        _ => autolaunch.disable(),
    };
    if let Err(e) = result {
        eprintln!("Could not change launch at login: {}", e);
    }
}

/// Keeping the display awake is held on one dedicated thread: on Windows the request
/// (`SetThreadExecutionState`) belongs to the thread that made it, so it must be made
/// and released from the same long-lived thread, never from a pooled async worker.
fn keep_awake_thread() -> mpsc::Sender<bool> {
    let (sender, receiver) = mpsc::channel::<bool>();
    let spawned = std::thread::Builder::new()
        .name("keep-awake".into())
        .spawn(move || {
            let mut held: Option<keepawake::KeepAwake> = None;
            for wanted in receiver {
                if wanted && held.is_none() {
                    match keepawake::Builder::default()
                        .display(true)
                        .idle(true)
                        .reason("Idleview is showing the time and weather")
                        .app_name("Idleview")
                        .app_reverse_domain("com.radua.idleview")
                        .create()
                    {
                        Ok(awake) => held = Some(awake),
                        // E.g. a Linux session without a screensaver service on D-Bus.
                        Err(e) => eprintln!("Could not keep the screen on: {}", e),
                    }
                } else if !wanted {
                    held = None;
                }
            }
        });
    if let Err(e) = spawned {
        eprintln!("Could not start the keep-awake thread: {}", e);
    }
    sender
}

async fn watch_for_updates(current: semver::Version, found: Arc<Mutex<Option<Update>>>) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        // GitHub's API refuses requests without a User-Agent.
        .user_agent("Idleview-update-check")
        .build()
        .unwrap_or_default();

    tokio::time::sleep(FIRST_UPDATE_CHECK).await;
    loop {
        match latest_release(&client).await {
            Ok(release) => {
                let newer = newer_release(&current, release);
                if let Ok(mut slot) = found.lock() {
                    *slot = newer;
                }
            }
            Err(e) => eprintln!("Update check failed: {}", e),
        }
        tokio::time::sleep(UPDATE_CHECK_EVERY).await;
    }
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

async fn latest_release(client: &reqwest::Client) -> Result<Release, String> {
    client
        .get(RELEASES_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())
}

/// The release, if it is newer than `current`. Tags are "v1.2.3"; one that is not a
/// version is ignored rather than announced.
fn newer_release(current: &semver::Version, release: Release) -> Option<Update> {
    let tag = release.tag_name.trim();
    let version = semver::Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
    (version > *current).then(|| Update {
        version: version.to_string(),
        url: release.html_url,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str) -> Release {
        Release {
            tag_name: tag.into(),
            html_url: "https://github.com/raduandreigorcea/Idleview/releases/tag/x".into(),
        }
    }

    #[test]
    fn only_a_newer_version_is_an_update() {
        let current = semver::Version::parse("1.2.3").unwrap();
        assert_eq!(
            newer_release(&current, release("v1.3.0")).unwrap().version,
            "1.3.0"
        );
        assert_eq!(
            newer_release(&current, release("1.2.10")).unwrap().version,
            "1.2.10"
        );
        assert!(newer_release(&current, release("v1.2.3")).is_none());
        assert!(newer_release(&current, release("v1.0.0")).is_none());
        assert!(newer_release(&current, release("nightly")).is_none());
        // A pre-release of the same version is older than the release itself.
        assert!(newer_release(&current, release("v1.2.3-beta.1")).is_none());
    }
}
