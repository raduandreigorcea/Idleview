//! Everything the screen does, except drawing.
//!
//! One task owns the schedule: the location (the user's chosen place, or IP geolocation
//! every few hours), weather every 15 minutes (5 while rain or snow is starting or
//! stopping), a photo every `refresh_interval` (from Unsplash via the proxy, or from the
//! user's own library), and a clock tick on each minute. Failed fetches back off. Whenever the result would look different it emits a finished
//! `idleview_core::View` as the `view` event. The webview only places text.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{Local, NaiveDateTime, Timelike, Utc};
use idleview_core::{Photo, Precip, Region, View, Weather};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Notify;

use crate::http_server::PhotoChannel;
use crate::settings_manager::{self, Settings};
use crate::{library, photos};

const WEATHER_EVERY: Duration = Duration::from_secs(15 * 60);
const WEATHER_WHILE_CHANGING: Duration = Duration::from_secs(5 * 60);
/// IP geolocation is re-asked now and then: a laptop moves, an ISP reassigns addresses.
const LOCATION_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The longest wait between retries of a failing weather or location service.
const RETRY_MAX: Duration = Duration::from_secs(15 * 60);
/// After a failed photo fetch. The minute tick would otherwise hammer a proxy that is
/// most likely failing because it is over quota.
const PHOTO_RETRY: Duration = Duration::from_secs(5 * 60);
/// The most often Unsplash is ever asked, whatever the reason - schedule, switching the
/// photo source back, or anything else a client can do.
const UNSPLASH_MIN_GAP: Duration = Duration::from_secs(5 * 60);

/// Handle to the running dashboard, managed as Tauri state.
#[derive(Clone)]
pub struct Dashboard {
    wake: Arc<Notify>,
    latest: Arc<Mutex<Option<View>>>,
    next_photo: Arc<AtomicBool>,
}

impl Dashboard {
    /// Something changed (settings, the photo library): re-check and redraw now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Skip to another of the user's own photos. Ignored unless the source is "My
    /// photos", where it costs nothing: it never reaches the network.
    pub fn next_photo(&self) {
        self.next_photo.store(true, Ordering::Relaxed);
        self.wake();
    }

    /// The last view emitted, for a webview that loads after the first emit.
    pub fn latest(&self) -> Option<View> {
        self.latest.lock().ok().and_then(|view| view.clone())
    }
}

pub fn start(app: AppHandle, photo_channel: PhotoChannel) -> Dashboard {
    let wake = Arc::new(Notify::new());
    let latest = Arc::new(Mutex::new(None));
    let next_photo = Arc::new(AtomicBool::new(false));
    tauri::async_runtime::spawn(run(
        app,
        photo_channel,
        wake.clone(),
        latest.clone(),
        next_photo.clone(),
    ));
    Dashboard {
        wake,
        latest,
        next_photo,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Location {
    latitude: f64,
    longitude: f64,
    label: String,
    /// ISO 3166-1 alpha-2, when known.
    country: Option<String>,
    /// Picked by the user, rather than found from the IP address.
    manual: bool,
}

impl Location {
    /// The user's chosen place, if the settings hold one.
    fn from_settings(settings: &Settings) -> Option<Self> {
        let (latitude, longitude) = settings.location.manual()?;
        let name = settings.location.name.trim();
        Some(Self {
            latitude,
            longitude,
            label: if name.is_empty() {
                coordinates(latitude, longitude)
            } else {
                name.to_string()
            },
            country: settings.location.country.clone(),
            manual: true,
        })
    }

    /// Far enough from `other` that its weather no longer applies (about a kilometre).
    fn moved_from(&self, other: &Location) -> bool {
        (self.latitude - other.latitude).abs() > 0.01
            || (self.longitude - other.longitude).abs() > 0.01
    }
}

fn coordinates(latitude: f64, longitude: f64) -> String {
    format!("{:.2}°, {:.2}°", latitude, longitude)
}

/// 1, 2, 4, 8 minutes... up to `RETRY_MAX`, after `failures` failures in a row.
fn backoff(failures: u32) -> Duration {
    let minutes = 1u64 << failures.saturating_sub(1).min(4);
    Duration::from_secs(minutes * 60).min(RETRY_MAX)
}

/// A photo on screen, persisted so a restart shows it immediately instead of a blank
/// screen while the network comes up.
#[derive(Serialize, Deserialize, Clone)]
struct CachedPhoto {
    photo: Photo,
    query: String,
    /// Unix seconds, so the age survives a restart.
    fetched_at: i64,
    /// Set when the photo is one of the user's own, from `library`.
    #[serde(default)]
    local_id: Option<String>,
}

/// The photo each source is showing. Switching source goes back to that source's photo
/// rather than getting a new one; each changes only on its own schedule (or "Next").
#[derive(Serialize, Deserialize, Default)]
struct Shown {
    #[serde(default)]
    unsplash: Option<CachedPhoto>,
    #[serde(default)]
    local: Option<CachedPhoto>,
}

impl Shown {
    fn get(&self, local: bool) -> Option<&CachedPhoto> {
        if local {
            self.local.as_ref()
        } else {
            self.unsplash.as_ref()
        }
    }
}

struct State {
    client: reqwest::Client,
    location: Option<Location>,
    location_due: Instant,
    location_failures: u32,
    weather: Option<Weather>,
    weather_due: Instant,
    weather_failures: u32,
    precip: Option<Precip>,
    shown: Shown,
    /// The source the control panel was last told about.
    announced_local: Option<bool>,
    photo_retry_at: Instant,
    unsplash_allowed_at: Instant,
    next_photo: Arc<AtomicBool>,
}

async fn run(
    app: AppHandle,
    photo_channel: PhotoChannel,
    wake: Arc<Notify>,
    latest: Arc<Mutex<Option<View>>>,
    next_photo: Arc<AtomicBool>,
) {
    let mut state = State {
        client: reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_default(),
        location: None,
        location_due: Instant::now(),
        location_failures: 0,
        weather: None,
        weather_due: Instant::now(),
        weather_failures: 0,
        precip: None,
        shown: load_shown(),
        announced_local: None,
        photo_retry_at: Instant::now(),
        unsplash_allowed_at: Instant::now(),
        next_photo,
    };

    loop {
        let settings = settings_manager::read_settings().unwrap_or_default();
        // Publish before and after the network work, so a slow fetch never holds
        // the clock back.
        publish(&app, &latest, &state, &settings);
        state.update(&app, &photo_channel, &settings).await;
        publish(&app, &latest, &state, &settings);

        tokio::select! {
            _ = tokio::time::sleep(until_next_minute()) => {}
            _ = wake.notified() => {}
        }
    }
}

impl State {
    /// Where the screen is: the user's chosen place, or else IP geolocation, re-asked
    /// every few hours and backed off while the service fails.
    async fn update_location(&mut self, settings: &Settings) {
        if let Some(chosen) = Location::from_settings(settings) {
            self.set_location(chosen);
            return;
        }

        // Back to automatic: forget the chosen place and look ourselves up now.
        if self
            .location
            .as_ref()
            .is_some_and(|location| location.manual)
        {
            self.location = None;
            self.location_due = Instant::now();
        }
        if Instant::now() < self.location_due {
            return;
        }

        match fetch_location(&self.client).await {
            Ok(found) => {
                self.location_failures = 0;
                self.location_due = Instant::now() + LOCATION_EVERY;
                self.set_location(found);
            }
            Err(e) => {
                self.location_failures += 1;
                let wait = backoff(self.location_failures);
                self.location_due = Instant::now() + wait;
                eprintln!(
                    "Location unavailable, retrying in {} min: {}",
                    wait.as_secs() / 60,
                    e
                );
            }
        }
    }

    /// A new place drops the old place's weather and fetches its own straight away.
    fn set_location(&mut self, location: Location) {
        let moved = self
            .location
            .as_ref()
            .is_none_or(|old| location.moved_from(old));
        if moved {
            self.weather = None;
            self.precip = None;
            self.weather_due = Instant::now();
            self.weather_failures = 0;
        }
        self.location = Some(location);
    }

    async fn update_weather(&mut self) {
        let Some(location) = &self.location else {
            return;
        };
        if Instant::now() < self.weather_due {
            return;
        }
        match fetch_weather(&self.client, location).await {
            Ok(weather) => {
                let precip = idleview_core::precip(&weather);
                let changing = self.precip.is_some_and(|last| last != precip);
                self.precip = Some(precip);
                self.weather = Some(weather);
                self.weather_failures = 0;
                self.weather_due = Instant::now()
                    + if changing {
                        WEATHER_WHILE_CHANGING
                    } else {
                        WEATHER_EVERY
                    };
            }
            Err(e) => {
                // The last weather stays on screen while the service is down.
                self.weather_failures += 1;
                let wait = backoff(self.weather_failures);
                self.weather_due = Instant::now() + wait;
                eprintln!(
                    "Weather unavailable, retrying in {} min: {}",
                    wait.as_secs() / 60,
                    e
                );
            }
        }
    }

    fn region(&self) -> Region {
        Region::new(
            self.location.as_ref().map(|location| location.latitude),
            self.location
                .as_ref()
                .and_then(|location| location.country.as_deref()),
        )
    }

    async fn update(&mut self, app: &AppHandle, photo_channel: &PhotoChannel, settings: &Settings) {
        self.update_location(settings).await;
        self.update_weather().await;

        let local = settings.photos.local();

        // A deleted photo is no longer on screen.
        let deleted = self
            .shown
            .local
            .as_ref()
            .and_then(|cached| cached.local_id.as_deref())
            .is_some_and(|id| !library::photo_path(id).is_some_and(|path| path.exists()));
        if deleted {
            self.shown.local = None;
            self.announced_local = None;
        }

        // The panel follows the screen to whichever source is now showing.
        if self.announced_local != Some(local) {
            self.announced_local = Some(local);
            announce(photo_channel, self.shown.get(local));
        }

        // Always consumed, so a request made in Unsplash mode cannot be saved up and
        // spent later.
        let next = self.next_photo.swap(false, Ordering::Relaxed) && local;
        let max_age = (settings.photos.refresh_interval * 60) as i64;
        let stale = next
            || self
                .shown
                .get(local)
                .is_none_or(|cached| Utc::now().timestamp() - cached.fetched_at >= max_age);
        if !stale {
            return;
        }

        if local {
            // The user's own photos only. Unsplash is never contacted in this mode, and
            // an empty library leaves the screen dark rather than falling back to it.
            let current_id = self
                .shown
                .local
                .as_ref()
                .and_then(|cached| cached.local_id.clone());
            self.shown.local = library::pick(current_id.as_deref()).and_then(|id| {
                let path = library::photo_path(&id)?;
                Some(CachedPhoto {
                    photo: Photo {
                        url: asset_url(&path),
                        author: String::new(),
                        author_url: String::new(),
                    },
                    query: String::new(),
                    fetched_at: Utc::now().timestamp(),
                    local_id: Some(id),
                })
            });
            save_shown(&self.shown);
            announce(photo_channel, self.shown.local.as_ref());
            return;
        }

        let now = Instant::now();
        if now < self.photo_retry_at || now < self.unsplash_allowed_at {
            return;
        }
        self.unsplash_allowed_at = now + UNSPLASH_MIN_GAP;

        let query = idleview_core::photo_query(
            local_now(),
            self.weather.as_ref(),
            settings.photos.enable_festive_queries,
            self.region(),
        );
        let (width, height) = screen_size(app);

        match photos::fetch(&self.client, &query, width, height).await {
            Ok(fetched) => {
                let client = self.client.clone();
                tauri::async_runtime::spawn(async move {
                    photos::trigger_download(&client, &fetched.download_location).await;
                });

                self.shown.unsplash = Some(CachedPhoto {
                    photo: fetched.photo,
                    query,
                    fetched_at: Utc::now().timestamp(),
                    local_id: None,
                });
                save_shown(&self.shown);
                announce(photo_channel, self.shown.unsplash.as_ref());
            }
            Err(e) => {
                // Keep showing the old photo.
                eprintln!("Photo fetch failed for {:?}: {}", query, e);
                self.photo_retry_at = Instant::now() + PHOTO_RETRY;
            }
        }
    }
}

fn announce(photo_channel: &PhotoChannel, cached: Option<&CachedPhoto>) {
    match cached {
        Some(cached) => {
            let _ = photo_channel.set(panel_photo(cached));
        }
        None => photo_channel.clear(),
    }
}

/// What the control panel shows for the current photo. A local photo is given by its
/// thumbnail URL on the panel's own server (token-gated), since the panel cannot read
/// the screen's disk.
fn panel_photo(cached: &CachedPhoto) -> Photo {
    match &cached.local_id {
        Some(id) => Photo {
            url: format!("/api/photos/{id}/thumb"),
            author: String::new(),
            author_url: String::new(),
        },
        None => cached.photo.clone(),
    }
}

/// A file URL the webview may load through Tauri's asset protocol (the scope is limited
/// to the library directory in `lib.rs`). Same format as the JS `convertFileSrc`.
fn asset_url(path: &std::path::Path) -> String {
    let encoded = urlencoding::encode(&path.to_string_lossy()).into_owned();
    if cfg!(windows) {
        format!("http://asset.localhost/{encoded}")
    } else {
        format!("asset://localhost/{encoded}")
    }
}

/// Emit the view if it differs from the last one.
fn publish(app: &AppHandle, latest: &Mutex<Option<View>>, state: &State, settings: &Settings) {
    let view = idleview_core::view(
        local_now(),
        &settings.units,
        &settings.display,
        state
            .location
            .as_ref()
            .map(|location| location.label.as_str()),
        state.weather.as_ref(),
        state
            .shown
            .get(settings.photos.local())
            .map(|cached| &cached.photo),
    );

    let Ok(mut last) = latest.lock() else { return };
    if last.as_ref() == Some(&view) {
        return;
    }
    let _ = app.emit("view", &view);
    *last = Some(view);
}

fn local_now() -> NaiveDateTime {
    Local::now().naive_local()
}

/// Sleep until just past the next minute boundary, so the clock flips on time.
fn until_next_minute() -> Duration {
    let now = Local::now();
    let into_minute = now.second() as u64 * 1000 + (now.nanosecond() / 1_000_000).min(999) as u64;
    Duration::from_millis(60_000 - into_minute + 50)
}

/// Physical pixels, so a HiDPI screen gets a sharp photo.
fn screen_size(app: &AppHandle) -> (u32, u32) {
    app.get_webview_window("main")
        .and_then(|window| window.inner_size().ok())
        .filter(|size| size.width > 0 && size.height > 0)
        .map(|size| (size.width, size.height))
        .unwrap_or((1920, 1080))
}

/// Rough location from the public IP address, over HTTPS (GeoJS: free, no key).
async fn fetch_location(client: &reqwest::Client) -> Result<Location, String> {
    let body: serde_json::Value = client
        .get("https://get.geojs.io/v1/ip/geo.json")
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    parse_geojs(&body)
}

/// GeoJS sends coordinates as strings ("44.4268"); a number is accepted too.
fn parse_geojs(body: &serde_json::Value) -> Result<Location, String> {
    let number = |key: &str| {
        let value = body.get(key)?;
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .filter(|v: &f64| v.is_finite())
    };
    let text = |key: &str| {
        body.get(key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };

    let (Some(latitude), Some(longitude)) = (number("latitude"), number("longitude")) else {
        return Err("the geolocation service sent no coordinates".into());
    };
    Ok(Location {
        latitude,
        longitude,
        label: text("city").unwrap_or_else(|| coordinates(latitude, longitude)),
        country: text("country_code").map(|code| code.to_ascii_uppercase()),
        manual: false,
    })
}

async fn fetch_weather(client: &reqwest::Client, location: &Location) -> Result<Weather, String> {
    #[derive(Deserialize)]
    struct Response {
        current: Current,
        daily: Daily,
    }
    #[derive(Deserialize)]
    struct Current {
        temperature_2m: f64,
        relative_humidity_2m: f64,
        rain: f64,
        showers: f64,
        snowfall: f64,
        cloudcover: f64,
        wind_speed_10m: f64,
        weathercode: i32,
    }
    #[derive(Deserialize)]
    struct Daily {
        sunrise: Vec<String>,
        sunset: Vec<String>,
    }

    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}&current=temperature_2m,relative_humidity_2m,rain,showers,snowfall,cloudcover,wind_speed_10m,weathercode&daily=sunrise,sunset&timezone=auto",
        location.latitude, location.longitude
    );
    let data: Response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;

    // Open-Meteo gives local times at the location, e.g. "2026-04-26T06:13".
    let first_time = |times: &[String]| {
        times
            .first()
            .and_then(|t| NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M").ok())
    };

    Ok(Weather {
        temperature_c: data.current.temperature_2m,
        humidity: data.current.relative_humidity_2m,
        wind_kmh: data.current.wind_speed_10m,
        cloudcover: data.current.cloudcover,
        rain_mm: data.current.rain,
        showers_mm: data.current.showers,
        snowfall_cm: data.current.snowfall,
        weathercode: data.current.weathercode,
        sunrise: first_time(&data.daily.sunrise),
        sunset: first_time(&data.daily.sunset),
    })
}

fn cache_path() -> Option<std::path::PathBuf> {
    settings_manager::get_settings_path()
        .ok()
        .map(|path| path.with_file_name("photo.json"))
}

fn load_shown() -> Shown {
    cache_path()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|content| parse_shown(&content))
        .unwrap_or_default()
}

fn parse_shown(content: &str) -> Shown {
    // Older builds kept a single photo; file it under its source.
    if let Ok(single) = serde_json::from_str::<CachedPhoto>(content) {
        return if single.local_id.is_some() {
            Shown {
                local: Some(single),
                ..Shown::default()
            }
        } else {
            Shown {
                unsplash: Some(single),
                ..Shown::default()
            }
        };
    }
    serde_json::from_str(content).unwrap_or_default()
}

fn save_shown(shown: &Shown) {
    let Some(path) = cache_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let result = serde_json::to_string(shown)
        .map_err(|e| e.to_string())
        .and_then(|json| settings_manager::write_atomic(&path, json.as_bytes()));
    if let Err(e) = result {
        eprintln!("Could not cache the photo (it is still shown): {}", e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNSPLASH: &str = r#"{"photo":{"url":"https://images.unsplash.com/a","author":"A","author_url":"https://unsplash.com/@a"},"query":"autumn","fetched_at":1}"#;
    const LOCAL: &str = r#"{"photo":{"url":"asset://localhost/x","author":"","author_url":""},"query":"","fetched_at":2,"local_id":"0123456789abcdef"}"#;

    #[test]
    fn a_single_photo_from_an_older_build_is_filed_under_its_source() {
        let shown = parse_shown(UNSPLASH);
        assert_eq!(shown.unsplash.unwrap().query, "autumn");
        assert!(shown.local.is_none());

        let shown = parse_shown(LOCAL);
        assert_eq!(
            shown.local.unwrap().local_id.as_deref(),
            Some("0123456789abcdef")
        );
        assert!(shown.unsplash.is_none());
    }

    #[test]
    fn both_sources_survive_a_restart() {
        let saved = format!(r#"{{"unsplash":{UNSPLASH},"local":{LOCAL}}}"#);
        let shown = parse_shown(&saved);
        assert_eq!(shown.get(false).unwrap().fetched_at, 1);
        assert_eq!(shown.get(true).unwrap().fetched_at, 2);

        let round_trip = parse_shown(&serde_json::to_string(&shown).unwrap());
        assert!(round_trip.unsplash.is_some() && round_trip.local.is_some());
    }

    #[test]
    fn geolocation_is_read_from_strings_or_numbers() {
        let found = parse_geojs(&serde_json::json!({
            "latitude": "44.4268", "longitude": "26.1025", "city": "Bucharest", "country_code": "ro"
        }))
        .unwrap();
        assert_eq!((found.latitude, found.longitude), (44.4268, 26.1025));
        assert_eq!(found.label, "Bucharest");
        assert_eq!(found.country.as_deref(), Some("RO"));
        assert!(!found.manual);

        let found = parse_geojs(
            &serde_json::json!({ "latitude": -33.87, "longitude": 151.21, "city": "" }),
        )
        .unwrap();
        assert_eq!(found.label, "-33.87°, 151.21°");
        assert_eq!(found.country, None);

        assert!(parse_geojs(&serde_json::json!({ "latitude": "nan", "longitude": "1" })).is_err());
        assert!(parse_geojs(&serde_json::json!({})).is_err());
    }

    #[test]
    fn a_chosen_place_wins_over_geolocation() {
        let mut settings = Settings::default();
        assert!(Location::from_settings(&settings).is_none());

        settings.location.mode = "manual".into();
        settings.location.latitude = Some(46.77);
        settings.location.longitude = Some(23.6);
        settings.location.country = Some("RO".into());
        let chosen = Location::from_settings(&settings).unwrap();
        assert_eq!(chosen.label, "46.77°, 23.60°");
        assert!(chosen.manual);

        settings.location.name = "Cluj-Napoca".into();
        assert_eq!(
            Location::from_settings(&settings).unwrap().label,
            "Cluj-Napoca"
        );
    }

    #[test]
    fn moving_more_than_a_kilometre_counts_as_moving() {
        let here =
            parse_geojs(&serde_json::json!({ "latitude": 44.43, "longitude": 26.10 })).unwrap();
        let nearby =
            parse_geojs(&serde_json::json!({ "latitude": 44.435, "longitude": 26.105 })).unwrap();
        let elsewhere =
            parse_geojs(&serde_json::json!({ "latitude": 46.77, "longitude": 23.6 })).unwrap();
        assert!(!nearby.moved_from(&here));
        assert!(elsewhere.moved_from(&here));
    }

    #[test]
    fn retries_back_off_to_a_ceiling() {
        let minutes: Vec<u64> = (1..=7).map(|n| backoff(n).as_secs() / 60).collect();
        assert_eq!(minutes, vec![1, 2, 4, 8, 15, 15, 15]);
    }

    #[test]
    fn a_corrupt_cache_starts_empty() {
        let shown = parse_shown("{ not json");
        assert!(shown.unsplash.is_none() && shown.local.is_none());
    }
}
