use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use idleview_core::{Units, Visibility};

/// The single in-memory source of truth for settings. Every reader and writer -
/// Tauri commands and HTTP handlers alike - goes through this, so the two can
/// never drift apart.
static SETTINGS_CACHE: OnceLock<RwLock<Settings>> = OnceLock::new();

/// Every section defaults when missing, and unknown fields are ignored, so a settings
/// file from an older build (fonts, photo quality, custom queries...) still loads.
#[derive(Debug, Serialize, Deserialize, Clone, Default)]
#[serde(default)]
pub struct Settings {
    pub units: Units,
    pub display: Visibility,
    pub photos: PhotosSettings,
    pub location: LocationSettings,
    pub system: SystemSettings,
    /// Never leaves the process over HTTP - see `redacted`. Persisted to the
    /// settings file like everything else, but stripped from every API response.
    pub secrets: SecretSettings,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct SecretSettings {
    /// Shared secret the control panel must present to mutate settings. Generated
    /// on first run; clients may never set it, only use it.
    ///
    /// There is deliberately no Unsplash key here. Photos come from the proxy (see
    /// `crate::photos`), which holds the key server-side.
    #[serde(default)]
    pub auth_token: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct PhotosSettings {
    /// "unsplash" or "local". Local means the user's own photos only - the photo
    /// service is never contacted.
    pub source: String,
    pub refresh_interval: u64, // minutes
    pub enable_festive_queries: bool,
}

impl Default for PhotosSettings {
    fn default() -> Self {
        Self {
            source: "unsplash".into(),
            refresh_interval: 30,
            enable_festive_queries: true,
        }
    }
}

impl PhotosSettings {
    pub fn local(&self) -> bool {
        self.source == "local"
    }
}

/// Where the screen is. "auto" asks an IP geolocation service (rough, and wrong behind a
/// VPN); "manual" uses a place the user picked in the control panel.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct LocationSettings {
    /// "auto" or "manual".
    pub mode: String,
    /// What the screen shows, e.g. "Cluj-Napoca".
    pub name: String,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    /// ISO 3166-1 alpha-2, e.g. "RO". Picks Easter's date.
    pub country: Option<String>,
}

impl Default for LocationSettings {
    fn default() -> Self {
        Self {
            mode: "auto".into(),
            name: String::new(),
            latitude: None,
            longitude: None,
            country: None,
        }
    }
}

impl LocationSettings {
    /// The manual place, if one is set and usable.
    pub fn manual(&self) -> Option<(f64, f64)> {
        if self.mode != "manual" {
            return None;
        }
        Some((self.latitude?, self.longitude?))
    }
}

/// How the app behaves on the machine it runs on.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct SystemSettings {
    /// Start Idleview when the user logs in. Off until asked for: installing an app
    /// should not quietly add it to startup.
    pub launch_at_login: bool,
    /// Stop the display sleeping while Idleview runs - the point of an always-on screen.
    pub keep_screen_on: bool,
}

impl Default for SystemSettings {
    fn default() -> Self {
        Self {
            launch_at_login: false,
            keep_screen_on: true,
        }
    }
}

const LOCATION_NAME_MAX: usize = 80;

// Every write path funnels through `validate`, so a hand-rolled `curl` or a stale
// panel cannot persist a value the rest of the app cannot cope with.
pub const REFRESH_INTERVAL_MIN: u64 = 1;
pub const REFRESH_INTERVAL_MAX: u64 = 24 * 60;

impl Settings {
    pub fn validate(&mut self) {
        self.units.validate();
        if !matches!(self.photos.source.as_str(), "unsplash" | "local") {
            self.photos.source = "unsplash".into();
        }
        self.photos.refresh_interval = self
            .photos
            .refresh_interval
            .clamp(REFRESH_INTERVAL_MIN, REFRESH_INTERVAL_MAX);
        self.location.validate();
    }

    /// The shape the HTTP API is allowed to hand out: everything except `secrets`.
    pub fn redacted(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(object) = value.as_object_mut() {
            object.remove("secrets");
        }
        value
    }
}

impl LocationSettings {
    /// A manual place needs real coordinates; without them the screen falls back to
    /// finding itself. Names are trimmed and kept short, since the screen prints them.
    pub fn validate(&mut self) {
        let valid =
            |value: Option<f64>, limit: f64| value.filter(|v| v.is_finite() && v.abs() <= limit);
        self.latitude = valid(self.latitude, 90.0);
        self.longitude = valid(self.longitude, 180.0);
        self.name = self.name.trim().chars().take(LOCATION_NAME_MAX).collect();
        self.country = self
            .country
            .as_deref()
            .map(|code| code.trim().to_ascii_uppercase())
            .filter(|code| code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase()));

        if self.mode != "manual" || self.latitude.is_none() || self.longitude.is_none() {
            self.mode = "auto".into();
        }
    }
}

/// Get the cross-platform settings file path. Everything else the app keeps on disk
/// (the photo cache, the user's photos) lives beside it.
pub fn get_settings_path() -> Result<PathBuf, String> {
    Ok(config_dir()?.join("settings.json"))
}

/// Tests get a directory of their own, so `cargo test` can never rewrite the real
/// settings of the machine it runs on (or mint a control token in them).
#[cfg(test)]
fn config_dir() -> Result<PathBuf, String> {
    Ok(std::env::temp_dir().join(format!("idleview-test-{}", std::process::id())))
}

#[cfg(not(test))]
fn config_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA")
            .map_err(|_| "Failed to get APPDATA directory".to_string())
            .map(|appdata| PathBuf::from(appdata).join("idleview"))
    }

    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .ok_or_else(|| "Failed to get home directory".to_string())
            .map(|home| {
                home.join("Library")
                    .join("Application Support")
                    .join("idleview")
            })
    }

    #[cfg(target_os = "linux")]
    {
        dirs::config_dir()
            .ok_or_else(|| "Failed to get config directory".to_string())
            .map(|config| config.join("idleview"))
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        Err("Unsupported platform".to_string())
    }
}

/// Replace `path` so that a reader - including this app after a power cut - finds either
/// the old contents or the new, never a half-written file. Writes a sibling temp file,
/// flushes it to the disk, then renames it over the original (a rename within one
/// directory is atomic, and replaces the target on Windows too).
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<(), String> {
    use std::io::Write;

    let file_name = path
        .file_name()
        .ok_or_else(|| format!("Not a file path: {}", path.display()))?;
    let mut temp_name = file_name.to_os_string();
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);

    let result = (|| {
        let mut file = fs::File::create(&temp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();

    result.map_err(|e| {
        let _ = fs::remove_file(&temp);
        format!("Failed to write {}: {}", path.display(), e)
    })
}

/// Ensure the settings directory exists
fn ensure_settings_dir() -> Result<(), String> {
    let settings_path = get_settings_path()?;
    if let Some(parent) = settings_path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create settings directory: {}", e))?;
        }
    }
    Ok(())
}

/// Get the shared cache, loading from disk on first access
fn settings_cache() -> &'static RwLock<Settings> {
    SETTINGS_CACHE.get_or_init(|| {
        let mut settings = match read_settings_from_disk() {
            Ok(settings) => settings,
            Err(e) => {
                // Starting from defaults is the only way to keep the screen running, but
                // the next write would destroy the file for good. Move it aside first,
                // so the settings (and the pairing token) can still be recovered by hand.
                eprintln!("Settings could not be read, starting from defaults: {}", e);
                set_aside_unreadable_settings();
                Settings::default()
            }
        };
        // A file written by an older build (or hand-edited) can hold values this
        // build cannot honour, so clamp on the way in as well as on the way out.
        settings.validate();
        RwLock::new(settings)
    })
}

/// Read the current settings
pub fn read_settings() -> Result<Settings, String> {
    settings_cache()
        .read()
        .map(|settings| settings.clone())
        .map_err(|e| format!("Failed to read settings: {}", e))
}

/// Serialize settings to the settings file. Does not touch the cache - callers
/// hold the cache write lock, so persisting and updating stay atomic together.
fn persist_to_disk(settings: &Settings) -> Result<(), String> {
    ensure_settings_dir()?;
    let settings_path = get_settings_path()?;

    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("Failed to serialize settings: {}", e))?;

    write_atomic(&settings_path, json.as_bytes())
}

/// Rename an unreadable settings file to `settings.json.unreadable`, replacing any
/// earlier one.
fn set_aside_unreadable_settings() {
    let Ok(path) = get_settings_path() else {
        return;
    };
    let aside = path.with_file_name("settings.json.unreadable");
    match fs::rename(&path, &aside) {
        Ok(()) => eprintln!("The unreadable file was kept as {}", aside.display()),
        Err(e) => eprintln!("Could not keep the unreadable settings file: {}", e),
    }
}

/// Carry `secrets` across a write from an untrusted client. The auth token is never
/// settable over the API - a client may use it, never change it.
fn preserve_secrets(incoming: &mut Settings, existing: &Settings) {
    incoming.secrets.auth_token = existing.secrets.auth_token.clone();
}

/// Replace all settings, persisting to disk and updating the cache.
pub fn write_settings(settings: &Settings) -> Result<Settings, String> {
    let mut cached = settings_cache()
        .write()
        .map_err(|e| format!("Failed to acquire write lock: {}", e))?;

    let mut updated = settings.clone();
    preserve_secrets(&mut updated, &cached);
    updated.validate();

    persist_to_disk(&updated)?;
    *cached = updated.clone();

    Ok(updated)
}

/// Merge a partial JSON patch into the current settings, persisting the result.
/// The read-modify-write happens under one write lock so concurrent patches
/// cannot clobber each other.
pub fn update_settings_partial(updates: serde_json::Value) -> Result<Settings, String> {
    let mut cached = settings_cache()
        .write()
        .map_err(|e| format!("Failed to acquire write lock: {}", e))?;

    let existing = cached.clone();

    let mut current = serde_json::to_value(&*cached)
        .map_err(|e| format!("Failed to serialize current settings: {}", e))?;

    merge_json(&mut current, updates);

    let mut updated: Settings = serde_json::from_value(current)
        .map_err(|e| format!("Failed to parse updated settings: {}", e))?;

    preserve_secrets(&mut updated, &existing);
    updated.validate();

    persist_to_disk(&updated)?;
    *cached = updated.clone();

    Ok(updated)
}

/// Characters a person has to read off a screen and type into a phone, so the
/// easily-confused ones (0/O, 1/I/l) are left out.
const TOKEN_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const TOKEN_LENGTH: usize = 8;

fn generate_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..TOKEN_LENGTH)
        .map(|_| TOKEN_ALPHABET[rng.gen_range(0..TOKEN_ALPHABET.len())] as char)
        .collect()
}

/// Return the auth token, minting and persisting one on first run.
pub fn ensure_auth_token() -> Result<String, String> {
    let mut cached = settings_cache()
        .write()
        .map_err(|e| format!("Failed to acquire write lock: {}", e))?;

    if cached.secrets.auth_token.trim().is_empty() {
        cached.secrets.auth_token = generate_token();
        persist_to_disk(&cached)?;
    }

    Ok(cached.secrets.auth_token.clone())
}

/// Tests that read the real token and tests that rotate it run in parallel; holding this
/// keeps a rotation from landing between a read and its check.
#[cfg(test)]
pub static TOKEN_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Replace the token with a new one, unpairing every device that holds the old one
/// (a lost phone, say). Returns the new token.
pub fn rotate_auth_token() -> Result<String, String> {
    let mut cached = settings_cache()
        .write()
        .map_err(|e| format!("Failed to acquire write lock: {}", e))?;

    let mut updated = cached.clone();
    let previous = updated.secrets.auth_token.clone();
    // Vanishingly unlikely, but a "new" token equal to the old one would unpair nobody.
    while updated.secrets.auth_token == previous {
        updated.secrets.auth_token = generate_token();
    }
    persist_to_disk(&updated)?;
    *cached = updated;
    Ok(cached.secrets.auth_token.clone())
}

/// Compare a client-supplied token without leaking its length or contents through
/// timing. Not a defence against a determined local attacker, but it costs nothing.
pub fn token_matches(provided: &str) -> Result<bool, String> {
    let expected = ensure_auth_token()?;
    let provided = provided.as_bytes();
    let expected = expected.as_bytes();

    let mut difference = provided.len() ^ expected.len();
    for index in 0..provided.len().max(expected.len()) {
        let a = provided.get(index).copied().unwrap_or(0);
        let b = expected.get(index).copied().unwrap_or(0);
        difference |= (a ^ b) as usize;
    }

    Ok(difference == 0)
}

fn read_settings_from_disk() -> Result<Settings, String> {
    let settings_path = get_settings_path()?;

    if settings_path.exists() {
        let content = fs::read_to_string(&settings_path)
            .map_err(|e| format!("Failed to read settings file: {}", e))?;

        serde_json::from_str(&content).map_err(|e| format!("Failed to parse settings JSON: {}", e))
    } else {
        Ok(Settings::default())
    }
}

/// Merge JSON values recursively
fn merge_json(target: &mut serde_json::Value, source: serde_json::Value) {
    if let (Some(target_obj), Some(source_obj)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in source_obj {
            if let Some(target_value) = target_obj.get_mut(key) {
                if target_value.is_object() && value.is_object() {
                    merge_json(target_value, value.clone());
                } else {
                    *target_value = value.clone();
                }
            } else {
                target_obj.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_merge_json() {
        let mut target = serde_json::json!({ "a": 1, "b": { "c": 2, "d": 3 } });
        let source = serde_json::json!({ "b": { "c": 5 }, "e": 10 });

        merge_json(&mut target, source);

        assert_eq!(target["a"], 1);
        assert_eq!(target["b"]["c"], 5);
        assert_eq!(target["b"]["d"], 3);
        assert_eq!(target["e"], 10);
    }

    #[test]
    fn a_settings_file_from_the_customisation_era_still_loads() {
        // Written by a build that had fonts, photo quality and custom queries.
        let old = r#"{
            "units": { "temperature_unit": "fahrenheit", "time_format": "12h",
                       "date_format": "mdy", "wind_speed_unit": "mph" },
            "display": { "show_clock": true, "show_location": false, "show_debug": true,
                         "clock_font": "sacramento", "clock_font_weight": "thin" },
            "photos": { "refresh_interval": 60, "photo_quality": "high",
                        "enable_festive_queries": false, "custom_query": "misty forest" },
            "secrets": { "auth_token": "K7PMX2QD" }
        }"#;
        let settings: Settings = serde_json::from_str(old).unwrap();

        assert_eq!(settings.units.temperature_unit, "fahrenheit");
        assert!(!settings.display.show_location);
        assert!(
            settings.display.show_weekday,
            "missing toggles default to shown"
        );
        assert_eq!(settings.photos.refresh_interval, 60);
        assert!(!settings.photos.enable_festive_queries);
        assert_eq!(settings.secrets.auth_token, "K7PMX2QD");

        // And the retired fields are gone on the next write.
        let rewritten = serde_json::to_string(&settings).unwrap();
        assert!(!rewritten.contains("custom_query") && !rewritten.contains("clock_font"));
    }

    #[test]
    fn a_partial_file_fills_in_defaults() {
        let settings: Settings = serde_json::from_str(r#"{ "photos": {} }"#).unwrap();
        assert_eq!(settings.photos.refresh_interval, 30);
        assert_eq!(settings.units.time_format, "24h");
    }

    #[test]
    fn a_zero_refresh_interval_is_clamped_rather_than_meaning_never_cache() {
        let mut settings = Settings::default();
        settings.photos.refresh_interval = 0;
        settings.validate();
        assert_eq!(settings.photos.refresh_interval, REFRESH_INTERVAL_MIN);

        settings.photos.refresh_interval = 999_999;
        settings.validate();
        assert_eq!(settings.photos.refresh_interval, REFRESH_INTERVAL_MAX);
    }

    #[test]
    fn an_unknown_photo_source_falls_back_to_unsplash() {
        let mut settings = Settings::default();
        settings.photos.source = "ftp".into();
        settings.validate();
        assert_eq!(settings.photos.source, "unsplash");
    }

    #[test]
    fn redacted_settings_never_carry_the_secrets() {
        let mut settings = Settings::default();
        settings.secrets.auth_token = "TOKEN123".to_string();

        let redacted = settings.redacted();
        assert!(!serde_json::to_string(&redacted)
            .unwrap()
            .contains("TOKEN123"));
        assert!(redacted.get("secrets").is_none());
    }

    #[test]
    fn a_client_cannot_overwrite_the_auth_token() {
        let mut existing = Settings::default();
        existing.secrets.auth_token = "REALTOKEN".to_string();

        let mut incoming = Settings::default();
        incoming.secrets.auth_token = "ATTACKER".to_string();

        preserve_secrets(&mut incoming, &existing);
        assert_eq!(incoming.secrets.auth_token, "REALTOKEN");
    }

    #[test]
    fn a_manual_location_needs_real_coordinates() {
        let mut location = LocationSettings {
            mode: "manual".into(),
            name: "  Cluj-Napoca  ".into(),
            latitude: Some(46.77),
            longitude: Some(23.6),
            country: Some("ro".into()),
        };
        location.validate();
        assert_eq!(location.manual(), Some((46.77, 23.6)));
        assert_eq!(location.name, "Cluj-Napoca");
        assert_eq!(location.country.as_deref(), Some("RO"));

        for (latitude, longitude) in [
            (Some(91.0), Some(0.0)),
            (Some(0.0), Some(f64::NAN)),
            (None, Some(10.0)),
        ] {
            let mut location = LocationSettings {
                mode: "manual".into(),
                latitude,
                longitude,
                ..LocationSettings::default()
            };
            location.validate();
            assert_eq!(location.mode, "auto", "{latitude:?}, {longitude:?}");
            assert_eq!(location.manual(), None);
        }

        let mut location = LocationSettings {
            mode: "gps".into(),
            country: Some("ROU".into()),
            ..LocationSettings::default()
        };
        location.validate();
        assert_eq!(location.mode, "auto");
        assert_eq!(location.country, None);
    }

    #[test]
    fn launch_at_login_is_off_and_keeping_the_screen_on_is_on_by_default() {
        let settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(!settings.system.launch_at_login);
        assert!(settings.system.keep_screen_on);
        assert_eq!(settings.location.mode, "auto");
    }

    #[test]
    fn rotating_the_token_unpairs_the_old_one() {
        let _guard = TOKEN_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let old = ensure_auth_token().unwrap();
        let new = rotate_auth_token().unwrap();
        assert_ne!(old, new);
        assert!(!token_matches(&old).unwrap());
        assert!(token_matches(&new).unwrap());
    }

    #[test]
    fn tests_never_touch_the_real_settings() {
        let path = get_settings_path().unwrap();
        assert!(
            path.starts_with(std::env::temp_dir()),
            "{} is not a test directory",
            path.display()
        );
    }

    #[test]
    fn an_atomic_write_replaces_the_file_and_leaves_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("idleview-atomic-{:x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");

        write_atomic(&path, b"first").unwrap();
        write_atomic(&path, b"second").unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "second");
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("settings.json")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_atomic_write_leaves_the_old_file_alone() {
        let dir = std::env::temp_dir().join(format!("idleview-atomic-{:x}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        write_atomic(&path, b"old").unwrap();

        // A directory where the temp file should go makes the write fail midway.
        fs::create_dir(dir.join("settings.json.tmp")).unwrap();
        assert!(write_atomic(&path, b"new").is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn generated_tokens_are_typeable_and_not_constant() {
        let token = generate_token();
        assert_eq!(token.len(), TOKEN_LENGTH);
        assert!(token.bytes().all(|b| TOKEN_ALPHABET.contains(&b)));
        assert!(!token.contains('0') && !token.contains('O'));
        assert_ne!(generate_token(), generate_token());
    }
}
