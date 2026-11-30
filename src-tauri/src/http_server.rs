use async_stream::stream;
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures::stream::Stream;
use serde_json::json;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use tokio::sync::broadcast;
use tower::ServiceBuilder;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer, trace::TraceLayer};
use tracing::{error, info};

use crate::dashboard::Dashboard;
use crate::library::{self, AddError};
use crate::settings_manager::{self, Settings};
use crate::system::{self, System};
use idleview_core::Photo;

/// Header carrying the shared token that authorises a write.
const TOKEN_HEADER: &str = "x-idleview-token";
/// Header identifying which panel made a change, so that panel can recognise the
/// resulting broadcast as its own echo and skip reloading.
const CLIENT_HEADER: &str = "x-idleview-client";

/// The currently displayed photo plus the SSE fan-out channel. Shared between the
/// HTTP handlers and the Tauri command the dashboard calls, so both publish photo
/// changes the same way.
#[derive(Clone)]
pub struct PhotoChannel {
    current: Arc<Mutex<Option<Photo>>>,
    events: broadcast::Sender<String>,
}

impl PhotoChannel {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(100);
        Self {
            current: Arc::new(Mutex::new(None)),
            events,
        }
    }

    pub fn get(&self) -> Result<Option<Photo>, String> {
        self.current
            .lock()
            .map(|photo| photo.clone())
            .map_err(|e| format!("Failed to lock photo state: {}", e))
    }

    pub fn set(&self, photo: Photo) -> Result<(), String> {
        {
            let mut current = self
                .current
                .lock()
                .map_err(|e| format!("Failed to lock photo state: {}", e))?;
            *current = Some(photo.clone());
        }
        info!("Current photo updated: {} by {}", photo.url, photo.author);
        self.broadcast(&json!({ "type": "photo-updated", "photo": photo }));
        Ok(())
    }

    /// Nothing is showing (the user's own library is empty).
    pub fn clear(&self) {
        if let Ok(mut current) = self.current.lock() {
            *current = None;
        }
        self.broadcast(&json!({ "type": "photo-updated", "photo": null }));
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.events.subscribe()
    }

    pub fn broadcast(&self, event: &serde_json::Value) {
        let _ = self
            .events
            .send(serde_json::to_string(event).unwrap_or_default());
    }
}

impl Default for PhotoChannel {
    fn default() -> Self {
        Self::new()
    }
}

/// Application state shared across handlers
#[derive(Clone)]
pub struct AppState {
    pub app: tauri::AppHandle,
    pub dashboard: Dashboard,
    pub photos: PhotoChannel,
    pub system: System,
    /// For the place search, which asks Open-Meteo's geocoder.
    pub http: reqwest::Client,
}

/// Whether the control panel's server is up, for the screen's pairing card: a phone
/// cannot reach a panel that never started (say, the port is taken), and the screen
/// should say so rather than show an address that leads nowhere.
#[derive(Clone, Default)]
pub struct ServerStatus(Arc<Mutex<Option<String>>>);

impl ServerStatus {
    pub fn failed(&self, reason: String) {
        if let Ok(mut error) = self.0.lock() {
            *error = Some(reason);
        }
    }

    /// Why the server is not running, if it is not.
    pub fn error(&self) -> Option<String> {
        self.0.lock().ok().and_then(|error| error.clone())
    }
}

/// An error with the status it should be reported as. Defaults to 500 so an
/// unexpected failure never accidentally reads as success.
pub struct AppError {
    status: StatusCode,
    message: String,
}

impl AppError {
    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }

    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            message: "Missing or invalid control token".to_string(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

impl<E> From<E> for AppError
where
    E: std::error::Error,
{
    fn from(err: E) -> Self {
        AppError::internal(err.to_string())
    }
}

/// Reject a request that does not carry the control token.
///
/// The server binds 0.0.0.0 so a phone on the same network can reach it, which
/// means anything else on that network can reach it too. CORS does not help here:
/// it is a browser policy, not access control, and does nothing about `curl`.
///
/// EVERY mutating handler must call this first, and so must every read of anything
/// the room cannot already see on the screen - the settings hold the home's location.
/// What stays open (the current photo, the health check) is on the screen anyway, so
/// a page reaching this server by DNS rebinding learns nothing from it.
fn authorize(headers: &HeaderMap) -> Result<(), AppError> {
    let provided = headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");

    match settings_manager::token_matches(provided) {
        Ok(true) => Ok(()),
        Ok(false) => Err(AppError::unauthorized()),
        Err(e) => Err(AppError::internal(e)),
    }
}

/// Which panel sent this request, if it said. Echoed back in the broadcast so that
/// panel can ignore its own change instead of reloading in a loop.
fn client_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(CLIENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string())
}

/// Announce a settings change to everyone listening: the dashboard, which re-renders,
/// the machine (launch at login, keeping the screen on), and any browser control panels
/// via SSE. Every mutating handler must call it - a handler that skips it leaves other
/// open panels stale.
///
/// The event carries no settings: the stream is open to anyone on the network, so a
/// panel that hears it re-reads them with its token.
fn notify_settings_changed(state: &AppState, settings: &Settings, origin: Option<String>) {
    state.dashboard.wake();
    state.system.apply(&state.app, &settings.system);
    state.photos.broadcast(&json!({
        "type": "settings-updated",
        "origin": origin,
    }));
}

/// GET /api/settings - current settings, minus anything secret
async fn get_settings(headers: HeaderMap) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    settings_manager::read_settings()
        .map(|settings| Json(settings.redacted()))
        .map_err(|e| {
            error!("Failed to get settings: {}", e);
            AppError::internal(e)
        })
}

/// PATCH /api/settings - merge a partial JSON body into the current settings
async fn patch_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(updates): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;

    let saved = settings_manager::update_settings_partial(updates).map_err(|e| {
        error!("Failed to partially update settings: {}", e);
        AppError::internal(e)
    })?;

    info!("Settings partially updated successfully");
    notify_settings_changed(&state, &saved, client_id(&headers));
    Ok(Json(saved.redacted()))
}

/// POST /api/settings/reset - reset all settings to defaults
async fn reset_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;

    let saved = settings_manager::write_settings(&Settings::default()).map_err(|e| {
        error!("Failed to reset settings: {}", e);
        AppError::internal(e)
    })?;

    info!("Settings reset to defaults successfully");
    notify_settings_changed(&state, &saved, client_id(&headers));
    Ok(Json(saved.redacted()))
}

/// GET /api/auth/check - does this token work? Lets the panel validate a token the
/// user just typed, instead of finding out on their next edit.
async fn auth_check(headers: HeaderMap) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    Ok(Json(json!({ "ok": true })))
}

/// POST /api/auth/rotate - replace the token, unpairing every other device. The panel
/// that asked gets the new one back and stays paired.
async fn rotate_token(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    let token = settings_manager::rotate_auth_token().map_err(AppError::internal)?;
    info!("Control token replaced; other devices must pair again");
    // The screen shows the new token (and its QR code) for the next pairing.
    let _ = state.app.emit("pairing-changed", ());
    Ok(Json(json!({ "token": token })))
}

/// GET /api/status - the running version, a newer release if there is one, and where
/// the screen thinks it is (so the panel can show what automatic location found).
async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    Ok(Json(json!({
        "version": state.system.version(),
        "update": state.system.update(),
        "launch_at_login_supported": system::LAUNCH_AT_LOGIN_SUPPORTED,
        "can_install_update": system::CAN_INSTALL_UPDATES,
        "location": state.dashboard.latest().and_then(|view| view.location),
    })))
}

/// POST /api/update/install - install the newer release and restart. Answers at once;
/// the stages arrive over SSE as `update-progress` events, and a failure as one with
/// `stage: "failed"`. The screen goes away while the installer runs.
async fn install_update(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    authorize(&headers)?;
    if !system::CAN_INSTALL_UPDATES {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "This copy cannot update itself. Install the new release from its page.",
        ));
    }
    if !state.system.begin_install() {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "An update is already being installed",
        ));
    }

    tauri::async_runtime::spawn(async move {
        let photos = state.photos.clone();
        let report =
            |stage: &str| photos.broadcast(&json!({ "type": "update-progress", "stage": stage }));
        if let Err(e) = system::install_update(&state.app, report).await {
            error!("Update failed: {}", e);
            state.system.end_install();
            state
                .photos
                .broadcast(&json!({ "type": "update-progress", "stage": "failed", "error": e }));
        }
    });
    Ok(StatusCode::ACCEPTED)
}

#[derive(serde::Deserialize)]
struct PlaceQuery {
    name: String,
}

/// A place the user can pick as the screen's location.
#[derive(Debug, PartialEq, serde::Serialize)]
struct Place {
    name: String,
    /// Region and country, to tell apart places with the same name.
    detail: String,
    latitude: f64,
    longitude: f64,
    country: Option<String>,
}

/// GET /api/places?name=... - places matching a name, from Open-Meteo's geocoder (the
/// same service as the weather; free, no key). Names come back in the screen's language.
async fn search_places(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PlaceQuery>,
) -> Result<Json<Vec<Place>>, AppError> {
    authorize(&headers)?;
    let name = query.name.trim();
    if name.chars().count() < 2 {
        return Ok(Json(Vec::new()));
    }
    let name: String = name.chars().take(100).collect();
    let language = settings_manager::read_settings()
        .map(|s| s.units.language)
        .unwrap_or_else(|_| "en".into());

    let body: serde_json::Value = state
        .http
        .get("https://geocoding-api.open-meteo.com/v1/search")
        .query(&[
            ("name", name.as_str()),
            ("count", "8"),
            ("language", language.as_str()),
            ("format", "json"),
        ])
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|e| {
            AppError::new(
                StatusCode::BAD_GATEWAY,
                format!("The place search is unavailable: {e}"),
            )
        })?
        .json()
        .await
        .map_err(|e| {
            AppError::new(
                StatusCode::BAD_GATEWAY,
                format!("The place search sent nonsense: {e}"),
            )
        })?;

    Ok(Json(parse_places(&body)))
}

/// Open-Meteo answers `{"results": [...]}`, or no `results` at all when nothing matches.
fn parse_places(body: &serde_json::Value) -> Vec<Place> {
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    body.get("results")
        .and_then(|results| results.as_array())
        .into_iter()
        .flatten()
        .filter_map(|result| {
            let latitude = result.get("latitude")?.as_f64()?;
            let longitude = result.get("longitude")?.as_f64()?;
            let detail = [text(result, "admin1"), text(result, "country")]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(", ");
            Some(Place {
                name: text(result, "name")?,
                detail,
                latitude,
                longitude,
                country: text(result, "country_code").map(|code| code.to_ascii_uppercase()),
            })
        })
        .collect()
}

/// Health check endpoint
async fn health_check() -> Json<serde_json::Value> {
    Json(json!({ "status": "healthy", "service": "idleview-api" }))
}

/// GET /api/photo/current - what the screen is showing right now
async fn get_current_photo(State(state): State<AppState>) -> Result<Json<Option<Photo>>, AppError> {
    state.photos.get().map(Json).map_err(AppError::internal)
}

// ===== The user's own photos =====
//
// Unlike settings, even reading these needs the token: they are personal photos, and the
// screen only ever shows one at a time.

/// GET /api/photos - ids of the photos in the library
async fn list_photos(headers: HeaderMap) -> Result<Json<Vec<String>>, AppError> {
    authorize(&headers)?;
    Ok(Json(library::list()))
}

/// GET /api/photos/:id/thumb - a small JPEG for the panel's grid
async fn photo_thumb(headers: HeaderMap, Path(id): Path<String>) -> Result<Response, AppError> {
    authorize(&headers)?;
    let path = library::thumb_path(&id)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "No such photo"))?;
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|_| AppError::new(StatusCode::NOT_FOUND, "No such photo"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "private, max-age=86400"),
        ],
        bytes,
    )
        .into_response())
}

/// POST /api/photos - body is one image file (JPEG, PNG or WebP)
async fn upload_photo(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;

    // Decoding and resizing a 12 MP photo is CPU work; keep it off the async threads.
    let id = tokio::task::spawn_blocking(move || library::add(&body))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| match e {
            AddError::NotAnImage => AppError::new(
                StatusCode::BAD_REQUEST,
                "That file is not a JPEG, PNG or WebP image",
            ),
            AddError::TooLarge => AppError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "That picture is too big ({} megapixels at most)",
                    library::MAX_PIXELS / 1_000_000
                ),
            ),
            AddError::Full => AppError::new(
                StatusCode::CONFLICT,
                format!(
                    "The library is full ({} photos). Remove some first.",
                    library::MAX_PHOTOS
                ),
            ),
            AddError::Storage(e) => AppError::internal(e),
        })?;

    info!("Photo added to the library");
    photos_changed(&state);
    Ok(Json(json!({ "id": id })))
}

/// DELETE /api/photos/:id
async fn delete_photo(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    if !library::remove(&id).map_err(AppError::internal)? {
        return Err(AppError::new(StatusCode::NOT_FOUND, "No such photo"));
    }
    photos_changed(&state);
    Ok(Json(json!({ "ok": true })))
}

/// POST /api/photos/next - show another of the user's own photos now.
///
/// Only in "My photos" mode, where it is a local file swap. There is deliberately no
/// equivalent for Unsplash: that would let a client spend the photo quota on demand.
async fn next_photo(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    authorize(&headers)?;
    let settings = settings_manager::read_settings().map_err(AppError::internal)?;
    if !settings.photos.local() {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "Next photo only works with My photos",
        ));
    }
    state.dashboard.next_photo();
    Ok(Json(json!({ "ok": true })))
}

/// The screen re-checks its photo (a deleted one must go), and other open panels
/// refresh their grid.
fn photos_changed(state: &AppState) {
    state.dashboard.wake();
    state.photos.broadcast(&json!({ "type": "photos-updated" }));
}

/// GET /api/events - Server-Sent Events stream for real-time updates
async fn events_stream(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = state.photos.subscribe();

    let stream = stream! {
        loop {
            match rx.recv().await {
                Ok(event_data) => yield Ok(Event::default().data(event_data)),
                // The client fell behind the 100-event buffer. Skipping is correct:
                // every event carries full state, so the next one resynchronises it.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Create the router with all routes
fn create_router(state: AppState, static_dir: PathBuf) -> Router {
    let api_routes = Router::new()
        .route("/settings", get(get_settings).patch(patch_settings))
        .route("/settings/reset", post(reset_settings))
        .route("/photo/current", get(get_current_photo))
        .route(
            "/photos",
            get(list_photos)
                .post(upload_photo)
                .layer(DefaultBodyLimit::max(library::MAX_UPLOAD_BYTES)),
        )
        .route("/photos/next", post(next_photo))
        .route("/photos/:id", axum::routing::delete(delete_photo))
        .route("/photos/:id/thumb", get(photo_thumb))
        .route("/auth/check", get(auth_check))
        .route("/auth/rotate", post(rotate_token))
        .route("/status", get(status))
        .route("/update/install", post(install_update))
        .route("/places", get(search_places))
        .route("/events", get(events_stream))
        .route("/health", get(health_check));

    // No CORS layer on purpose. The control panel is served by this same server, so it
    // is same-origin and needs no grant; the dashboard talks to its own process through
    // Tauri commands rather than over HTTP. That leaves no legitimate cross-origin
    // browser caller, so we grant none.
    //
    // CORS was never the thing protecting this API anyway - it is a browser policy, not
    // access control, and does nothing about a script or `curl` on the LAN. Writes are
    // gated by `authorize` instead.
    Router::new()
        .nest("/api", api_routes)
        // no-cache: the browser must check back before reusing the panel, or a phone
        // keeps running the old one after an app update. (Unchanged files still come
        // back as a cheap 304.)
        .nest_service(
            "/",
            ServiceBuilder::new()
                .layer(SetResponseHeaderLayer::overriding(
                    axum::http::header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-cache"),
                ))
                .service(ServeDir::new(static_dir)),
        )
        .layer(ServiceBuilder::new().layer(TraceLayer::new_for_http()))
        .with_state(state)
}

/// The address a phone on the same network should use to reach the panel: the
/// interface the default route uses, unless that is a VPN or virtual adapter, in which
/// case the first private (LAN) address on a physical-looking interface.
pub fn lan_ip() -> Option<String> {
    let interfaces = local_ip_address::list_afinet_netifas().unwrap_or_default();
    let default = local_ip_address::local_ip().ok();
    pick_lan_ip(default, &interfaces).map(|ip| ip.to_string())
}

/// Interface names that are VPNs, containers or VMs: a phone cannot reach those.
fn is_virtual_interface(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "docker",
        "br-",
        "veth",
        "virbr",
        "vmnet",
        "vboxnet",
        "vethernet",
        "hyper-v",
        "virtualbox",
        "vmware",
        "tun",
        "tap",
        "wg",
        "utun",
        "zt",
        "tailscale",
        "zerotier",
        "nordlynx",
        "wireguard",
        "openvpn",
    ]
    .iter()
    // Short markers only as a prefix ("tun0"), so "tap" cannot match inside a word;
    // long ones anywhere, for Windows' descriptive names ("vEthernet (WSL)").
    .any(|marker| name.starts_with(marker) || (marker.len() > 4 && name.contains(marker)))
}

/// The usual home-network ranges (RFC 1918).
fn is_lan(ip: &std::net::IpAddr) -> bool {
    matches!(ip, std::net::IpAddr::V4(v4) if v4.is_private())
}

fn pick_lan_ip(
    default: Option<std::net::IpAddr>,
    interfaces: &[(String, std::net::IpAddr)],
) -> Option<std::net::IpAddr> {
    let usable = |name: &str, ip: &std::net::IpAddr| is_lan(ip) && !is_virtual_interface(name);
    let default_is_usable = default.is_some_and(|ip| {
        interfaces.iter().any(|(name, candidate)| *candidate == ip && usable(name, candidate))
            // An address the interface list does not name: trust the routing table.
            || (is_lan(&ip) && !interfaces.iter().any(|(_, candidate)| *candidate == ip))
    });
    if default_is_usable {
        return default;
    }
    interfaces
        .iter()
        .find(|(name, ip)| usable(name, ip))
        .map(|(_, ip)| *ip)
        .or(default.filter(|ip| !ip.is_loopback()))
}

/// Start the HTTP server. `photos` is shared with the dashboard, which publishes each
/// new photo through it.
pub async fn start_server(
    port: u16,
    app_handle: tauri::AppHandle,
    photos: PhotoChannel,
    dashboard: Dashboard,
    system: System,
) -> Result<(), Box<dyn std::error::Error>> {
    // try_init, not init: init panics if a subscriber is already installed, which
    // would take down the whole app over a logging detail.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();

    // Mint the control token before anything can be asked to authorise against it. It
    // is not logged: logs end up in places (journald, bug reports) the room's screen
    // does not, and the screen is where pairing happens.
    settings_manager::ensure_auth_token()
        .map_err(|e| format!("Failed to prepare the control token: {}", e))?;

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let state = AppState {
        app: app_handle.clone(),
        dashboard,
        photos,
        system,
        http,
    };

    let static_dir = if cfg!(debug_assertions) {
        PathBuf::from("idleview-control")
    } else {
        app_handle
            .path()
            .resource_dir()
            .map_err(|e| format!("Failed to get resource directory: {}", e))?
            .join("idleview-control")
    };

    let app = create_router(state, static_dir);

    // 0.0.0.0 so a phone on the same network can reach the panel. Everything but the
    // current photo and the health check requires the token above.
    let addr = SocketAddr::from(([0, 0, 0, 0], port));

    info!("Idleview HTTP server starting");
    info!("Control panel: http://127.0.0.1:{}", port);
    if let Some(ip) = lan_ip() {
        info!("Control panel on the network: http://{}:{}", ip, port);
    }

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("Failed to bind to {}: {}", addr, e))?;

    axum::serve(listener, app)
        .await
        .map_err(|e| format!("Server error: {}", e).into())
}

// Handlers are exercised by running the app. The pieces that hold no Tauri types - the photo
// channel and the token check - are tested directly here.
#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn photo(url: &str) -> Photo {
        Photo {
            url: url.to_string(),
            author: "Ansel".to_string(),
            author_url: "https://example.com/a".to_string(),
        }
    }

    #[test]
    fn starts_empty_and_stores_the_latest_photo() {
        let photos = PhotoChannel::new();
        assert!(photos.get().unwrap().is_none());

        photos.set(photo("https://example.com/1.jpg")).unwrap();
        assert_eq!(
            photos.get().unwrap().unwrap().url,
            "https://example.com/1.jpg"
        );

        photos.set(photo("https://example.com/2.jpg")).unwrap();
        assert_eq!(
            photos.get().unwrap().unwrap().url,
            "https://example.com/2.jpg"
        );
    }

    #[test]
    fn setting_a_photo_broadcasts_to_sse_subscribers() {
        let photos = PhotoChannel::new();
        let mut rx = photos.subscribe();

        photos.set(photo("https://example.com/1.jpg")).unwrap();

        let event = rx
            .try_recv()
            .expect("subscriber should receive the photo event");
        assert!(event.contains("\"type\":\"photo-updated\""));
        assert!(event.contains("https://example.com/1.jpg"));
    }

    #[test]
    fn a_subscriber_that_joins_late_misses_earlier_events() {
        // Documents the broadcast semantics the SSE stream relies on: clients get
        // events from the moment they connect, not a replay of history.
        let photos = PhotoChannel::new();
        photos.set(photo("https://example.com/old.jpg")).unwrap();

        let mut rx = photos.subscribe();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_request_without_a_token_is_rejected() {
        let headers = HeaderMap::new();
        let error = authorize(&headers).expect_err("no token must not authorise");
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn a_request_with_the_wrong_token_is_rejected() {
        let mut headers = HeaderMap::new();
        headers.insert(TOKEN_HEADER, HeaderValue::from_static("NOTTHEONE"));
        let error = authorize(&headers).expect_err("a wrong token must not authorise");
        assert_eq!(error.status, StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn a_request_with_the_real_token_is_allowed() {
        let _guard = settings_manager::TOKEN_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let token = settings_manager::ensure_auth_token().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(TOKEN_HEADER, HeaderValue::from_str(&token).unwrap());
        assert!(authorize(&headers).is_ok());
    }

    #[test]
    fn places_are_read_from_the_geocoder_and_nothing_found_is_empty() {
        let body = json!({ "results": [
            { "name": "Cluj-Napoca", "latitude": 46.76667, "longitude": 23.6, "country_code": "ro",
              "country": "România", "admin1": "Județul Cluj" },
            { "name": "Nowhere", "latitude": "bad", "longitude": 1.0 },
            { "name": "Paris", "latitude": 48.85, "longitude": 2.35, "country": "France" }
        ]});
        let places = parse_places(&body);
        assert_eq!(places.len(), 2);
        assert_eq!(
            places[0],
            Place {
                name: "Cluj-Napoca".into(),
                detail: "Județul Cluj, România".into(),
                latitude: 46.76667,
                longitude: 23.6,
                country: Some("RO".into()),
            }
        );
        assert_eq!(
            (places[1].detail.as_str(), places[1].country.as_deref()),
            ("France", None)
        );

        assert!(parse_places(&json!({ "generationtime_ms": 0.08 })).is_empty());
    }

    #[test]
    fn the_pairing_address_avoids_vpns_and_virtual_adapters() {
        let ip = |text: &str| text.parse::<std::net::IpAddr>().unwrap();
        let interfaces = vec![
            ("lo".to_string(), ip("127.0.0.1")),
            ("docker0".to_string(), ip("172.17.0.1")),
            ("wlan0".to_string(), ip("192.168.1.130")),
            ("tun0".to_string(), ip("10.8.0.2")),
        ];
        // The default route is the Wi-Fi: use it.
        assert_eq!(
            pick_lan_ip(Some(ip("192.168.1.130")), &interfaces),
            Some(ip("192.168.1.130"))
        );
        // The default route goes through the VPN: the Wi-Fi is still where the phone is.
        assert_eq!(
            pick_lan_ip(Some(ip("10.8.0.2")), &interfaces),
            Some(ip("192.168.1.130"))
        );
        // Windows names its adapters in words.
        let windows = vec![
            ("vEthernet (WSL)".to_string(), ip("172.20.240.1")),
            ("Wi-Fi".to_string(), ip("192.168.0.42")),
        ];
        assert_eq!(
            pick_lan_ip(Some(ip("172.20.240.1")), &windows),
            Some(ip("192.168.0.42"))
        );
        // Nothing private at all: whatever the routing table says beats nothing.
        assert_eq!(
            pick_lan_ip(Some(ip("100.64.0.5")), &[]),
            Some(ip("100.64.0.5"))
        );
        assert_eq!(pick_lan_ip(None, &[]), None);
    }

    #[test]
    fn the_client_id_is_read_back_for_echo_suppression() {
        let mut headers = HeaderMap::new();
        assert_eq!(client_id(&headers), None);

        headers.insert(CLIENT_HEADER, HeaderValue::from_static("panel-abc"));
        assert_eq!(client_id(&headers).as_deref(), Some("panel-abc"));
    }
}
