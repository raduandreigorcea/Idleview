//! The app's footprint on the machine it runs on: starting with the computer, keeping
//! the display awake, and noticing and installing a newer release.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use tauri::AppHandle;
use tauri_plugin_autostart::ManagerExt;

use crate::http_server::PhotoChannel;
use crate::settings_manager::SystemSettings;

/// Where releases are published (see .github/workflows/release.yml).
const RELEASES_PAGE: &str = "https://github.com/raduandreigorcea/Idleview/releases/tag/v";
/// First check shortly after startup (the network may still be coming up), then every
/// few hours, so the panel offers a release the same day it is published.
const FIRST_UPDATE_CHECK: Duration = Duration::from_secs(60);
const UPDATE_CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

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
    /// `events` is where open panels hear of a newly found release.
    pub fn start(app: &AppHandle, events: PhotoChannel) -> Self {
        let system = Self {
            keep_awake: keep_awake_thread(),
            update: Arc::new(Mutex::new(None)),
            version: app.package_info().version.to_string(),
            installing: Arc::new(AtomicBool::new(false)),
        };
        tauri::async_runtime::spawn(watch_for_updates(
            app.clone(),
            system.update.clone(),
            events,
        ));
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

/// Whether this build can install an update itself: every release can (its installers
/// are signed for the updater; on Linux the .deb or .rpm is installed through the
/// system's password prompt). A development build would overwrite itself with a release.
pub const CAN_INSTALL_UPDATES: bool = !cfg!(debug_assertions);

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

/// Ask the release's latest.json (the same file an install reads) whether there is a
/// newer version with an installer for this machine. The updater checks the version and
/// platform; only its answer is kept. A changed answer is broadcast, so a panel that is
/// already open offers the release without being reloaded.
async fn watch_for_updates(
    app: AppHandle,
    found: Arc<Mutex<Option<Update>>>,
    events: PhotoChannel,
) {
    use tauri_plugin_updater::UpdaterExt;

    tokio::time::sleep(FIRST_UPDATE_CHECK).await;
    loop {
        let checked = match app.updater() {
            Ok(updater) => updater.check().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        match checked {
            Ok(update) => {
                let update = update.map(|update| announce(&update.version));
                let changed = match found.lock() {
                    Ok(mut slot) if *slot != update => {
                        *slot = update.clone();
                        true
                    }
                    _ => false,
                };
                if changed {
                    events.broadcast(&json!({ "type": "update-found", "update": update }));
                }
            }
            Err(e) => eprintln!("Update check failed: {}", e),
        }
        tokio::time::sleep(UPDATE_CHECK_EVERY).await;
    }
}

/// The update as the panel shows it: the version, and its release page as a fallback.
fn announce(version: &str) -> Update {
    Update {
        version: version.to_string(),
        url: format!("{}{}", RELEASES_PAGE, version),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_links_to_its_release_page() {
        assert_eq!(
            announce("1.5.0"),
            Update {
                version: "1.5.0".into(),
                url: "https://github.com/raduandreigorcea/Idleview/releases/tag/v1.5.0".into(),
            }
        );
    }
}
