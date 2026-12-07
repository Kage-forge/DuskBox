use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::webview::NewWindowResponse;
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, EventTarget, Manager, State, Theme, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};
use tauri_plugin_updater::{Update, UpdaterExt};
use url::Url;

use crate::tray::{self, AppState};

/// Window label for DuskBox's dedicated local auto-updater modal.
pub const UPDATER_WINDOW_LABEL: &str = "updater";

/// Tauri event emitted strictly to the `updater` window whenever updater state changes.
pub const UPDATER_STATE_EVENT: &str = "duskbox://updater-state";

/// Non-blocking delay after launch before running the quiet background update check.
pub const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(5);

/// Minimum interval between intermediate download progress events emitted to the UI.
pub const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(50);

/// Local relative path of the updater modal HTML asset inside `ui/`.
pub const UPDATER_ASSET_PATH: &str = "updater.html";

/// Compact modal dimensions (~400x240px, non-resizable, centered).
const UPDATER_WINDOW_WIDTH: f64 = 400.0;
const UPDATER_WINDOW_HEIGHT: f64 = 240.0;

/// Native window and WebView2 background color matching `--bg: #0e111a` in `ui/updater.html`
/// so opening the modal produces zero white flash.
pub const UPDATER_BG_COLOR: Color = Color(0x0e, 0x11, 0x1a, 0xff);

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const MIN_SPEED_ELAPSED: Duration = Duration::from_millis(50);
const MAX_RELEASE_NOTES_CHARS: usize = 420;
const WINDOWS_X86_64_PLATFORM: &str = "windows-x86_64";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckTrigger {
    Startup,
    Manual,
}

/// Serializable UI state pushed from Rust to the dedicated local `updater` window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdaterViewState {
    Checking {
        current_version: String,
    },
    UpToDate {
        current_version: String,
    },
    Available {
        current_version: String,
        new_version: String,
        version_transition: String,
        notes: String,
    },
    Downloading {
        current_version: String,
        new_version: String,
        version_transition: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        percent: Option<u8>,
        progress_label: String,
        speed_label: String,
    },
    Installing {
        current_version: String,
        new_version: String,
        version_transition: String,
    },
    Error {
        current_version: String,
        message: String,
        can_retry: bool,
    },
}

/// Tauri v2 `latest.json` static manifest schema for Windows releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestReleaseManifest {
    pub version: String,
    pub notes: String,
    pub pub_date: String,
    pub platforms: BTreeMap<String, PlatformArtifact>,
}

/// Per-platform signature and direct download URL entry inside `latest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformArtifact {
    pub signature: String,
    pub url: String,
}

struct UpdaterRuntime {
    view: UpdaterViewState,
    pending_update: Option<Update>,
    is_busy: bool,
    has_checked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownloadClaimError {
    Busy,
    NoPendingUpdate,
}

/// Shared updater state managed by Tauri.
pub struct UpdaterManager {
    inner: Mutex<UpdaterRuntime>,
    /// Serializes async `open_or_focus_updater_window` calls so concurrent triggers never race
    /// `WebviewWindowBuilder::build` for the same `"updater"` label / WebView2 data directory.
    /// Never acquired on the UI thread or while holding `inner`.
    window_op_lock: Mutex<()>,
}

impl UpdaterManager {
    /// Creates a new [`UpdaterManager`] initialized with the current application version.
    #[must_use]
    pub fn new(current_version: &str) -> Self {
        Self {
            inner: Mutex::new(UpdaterRuntime {
                view: UpdaterViewState::Checking {
                    current_version: format_version_tag(current_version),
                },
                pending_update: None,
                is_busy: false,
                has_checked: false,
            }),
            window_op_lock: Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, UpdaterRuntime> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_window_op(&self) -> std::sync::MutexGuard<'_, ()> {
        match self.window_op_lock.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn snapshot(&self) -> UpdaterViewState {
        self.lock().view.clone()
    }

    /// Atomically claims a manual update check slot and primes `Checking` state before the modal opens.
    /// Returns `false` if any check, download, or install is already in progress.
    fn try_begin_manual_check(&self, current_version: &str) -> bool {
        let mut guard = self.lock();
        if guard.is_busy {
            return false;
        }
        guard.is_busy = true;
        guard.has_checked = true;
        guard.pending_update = None;
        guard.view = UpdaterViewState::Checking {
            current_version: format_version_tag(current_version),
        };
        true
    }

    /// Atomically claims the quiet 5-second startup check slot.
    /// Returns `false` if any check/download is busy, a check has already run, or an update is pending.
    fn try_begin_startup_check(&self, current_version: &str) -> bool {
        let mut guard = self.lock();
        if guard.is_busy || guard.has_checked || guard.pending_update.is_some() {
            return false;
        }
        guard.is_busy = true;
        guard.has_checked = true;
        guard.pending_update = None;
        guard.view = UpdaterViewState::Checking {
            current_version: format_version_tag(current_version),
        };
        true
    }

    /// Releases a claimed manual check if opening the updater modal failed before network I/O.
    fn release_unstarted_check(&self) {
        self.lock().is_busy = false;
    }

    /// Atomically claims the download-and-install slot using the currently pending update.
    fn try_begin_download(&self) -> Result<Update, DownloadClaimError> {
        let mut guard = self.lock();
        if guard.is_busy {
            return Err(DownloadClaimError::Busy);
        }
        let Some(pending) = guard.pending_update.clone() else {
            return Err(DownloadClaimError::NoPendingUpdate);
        };
        guard.is_busy = true;
        Ok(pending)
    }

    /// Records a check/download/install completion state and clears `is_busy` atomically.
    fn finish_with_state(&self, view: UpdaterViewState, pending_update: Option<Update>) {
        let mut guard = self.lock();
        if let Some(update) = pending_update {
            guard.pending_update = Some(update);
        }
        guard.is_busy = false;
        guard.view = view;
    }
}

/// Formats a raw semantic version string with a single leading `v` (e.g. `"0.3.0"` -> `"v0.3.0"`).
#[must_use]
pub fn format_version_tag(version: &str) -> String {
    let trimmed = version.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    format!("v{stripped}")
}

/// Formats a version upgrade transition (e.g. `"v0.2.0 -> v0.3.0"`).
#[must_use]
pub fn format_version_transition(current: &str, next: &str) -> String {
    format!(
        "{} -> {}",
        format_version_tag(current),
        format_version_tag(next)
    )
}

/// Formats a byte count in mebibytes with two decimal places (e.g. `"0.48 MB"`).
#[must_use]
pub fn format_megabytes(bytes: u64) -> String {
    let mb = bytes as f64 / BYTES_PER_MIB;
    format!("{mb:.2} MB")
}

/// Formats exact MB download progress, falling back gracefully when `content_length` is absent.
#[must_use]
pub fn format_progress_label(downloaded: u64, total: Option<u64>) -> String {
    let downloaded_mb = format_megabytes(downloaded);
    match total {
        Some(total_bytes) if total_bytes > 0 => {
            format!("{downloaded_mb} / {}", format_megabytes(total_bytes))
        }
        _ => format!("{downloaded_mb} downloaded"),
    }
}

/// Computes an integer completion percentage (`0..=100`), returning `None` for indeterminate streams.
#[must_use]
pub fn compute_progress_percent(downloaded: u64, total: Option<u64>) -> Option<u8> {
    let total_bytes = total.filter(|&bytes| bytes > 0)?;
    let clamped = downloaded.min(total_bytes);
    let pct = ((clamped as f64 / total_bytes as f64) * 100.0).round();
    Some(pct.clamp(0.0, 100.0) as u8)
}

/// Formats live transfer throughput in `MB/s` while guarding noisy initial sub-50ms readings.
#[must_use]
pub fn format_transfer_speed(downloaded_bytes: u64, elapsed: Duration) -> String {
    if downloaded_bytes == 0 || elapsed < MIN_SPEED_ELAPSED {
        return "Starting...".to_string();
    }
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 {
        return "Starting...".to_string();
    }
    let mb_per_sec = (downloaded_bytes as f64 / BYTES_PER_MIB) / seconds;
    format!("{mb_per_sec:.2} MB/s")
}

/// Returns `true` if a progress event should be emitted for the current chunk.
///
/// Always emits on the first chunk, on the final chunk when `total` is known, or once
/// [`PROGRESS_EMIT_INTERVAL`] has elapsed since the previous emit.
#[must_use]
pub fn should_emit_progress(
    last_emit: Option<Instant>,
    now: Instant,
    downloaded: u64,
    total: Option<u64>,
) -> bool {
    if last_emit.is_none() {
        return true;
    }
    if total.is_some_and(|total_bytes| total_bytes > 0 && downloaded >= total_bytes) {
        return true;
    }
    last_emit.is_some_and(|prev| now.saturating_duration_since(prev) >= PROGRESS_EMIT_INTERVAL)
}

/// Cleans and trims release notes into a compact preview suitable for the 400x240 modal.
#[must_use]
pub fn summarize_release_notes(notes: Option<&str>) -> String {
    let Some(raw) = notes else {
        return "Bug fixes and improvements.".to_string();
    };

    let mut lines = Vec::new();
    let mut prev_blank = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if !lines.is_empty() && !prev_blank {
                lines.push(String::new());
                prev_blank = true;
            }
        } else {
            lines.push(trimmed.to_string());
            prev_blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    let cleaned = lines.join("\n");
    if cleaned.is_empty() {
        return "Bug fixes and improvements.".to_string();
    }

    if cleaned.chars().count() <= MAX_RELEASE_NOTES_CHARS {
        return cleaned;
    }

    let truncated: String = cleaned
        .chars()
        .take(MAX_RELEASE_NOTES_CHARS.saturating_sub(1))
        .collect();
    format!("{}…", truncated.trim_end())
}

/// Validates and constructs a Tauri v2 `latest.json` release manifest for `windows-x86_64`.
pub fn build_windows_latest_manifest(
    version: &str,
    notes: &str,
    pub_date: &str,
    signature: &str,
    download_url: &str,
) -> Result<LatestReleaseManifest, &'static str> {
    let version = version.trim().strip_prefix('v').unwrap_or(version.trim());
    if version.is_empty() || version.chars().any(char::is_whitespace) {
        return Err("version must be a non-empty semantic version without whitespace");
    }

    let pub_date = pub_date.trim();
    if !is_valid_rfc3339_utc(pub_date) {
        return Err("pub_date must be a valid RFC 3339 UTC timestamp (YYYY-MM-DDTHH:MM:SSZ)");
    }

    let signature = signature.trim();
    if signature.is_empty() {
        return Err("signature must not be empty");
    }

    let parsed_url =
        Url::parse(download_url.trim()).map_err(|_| "download_url must be a valid URL")?;
    if parsed_url.scheme() != "https" || parsed_url.host_str().is_none_or(str::is_empty) {
        return Err("download_url must use https:// with a valid host");
    }

    let mut platforms = BTreeMap::new();
    platforms.insert(
        WINDOWS_X86_64_PLATFORM.to_string(),
        PlatformArtifact {
            signature: signature.to_string(),
            url: parsed_url.into(),
        },
    );

    Ok(LatestReleaseManifest {
        version: version.to_string(),
        notes: notes.trim().to_string(),
        pub_date: pub_date.to_string(),
        platforms,
    })
}

fn is_valid_rfc3339_utc(input: &str) -> bool {
    // Validates `YYYY-MM-DDTHH:MM:SSZ` (with optional `.fractional` seconds).
    let Some(without_z) = input.strip_suffix('Z') else {
        return false;
    };
    let Some((date_part, time_part)) = without_z.split_once('T') else {
        return false;
    };
    let date_segments: Vec<&str> = date_part.split('-').collect();
    if date_segments.len() != 3
        || date_segments[0].len() != 4
        || date_segments[1].len() != 2
        || date_segments[2].len() != 2
        || !date_segments
            .iter()
            .all(|seg| seg.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    let base_time = time_part.split('.').next().unwrap_or(time_part);
    if let Some(frac) = time_part.split_once('.').map(|(_, f)| f)
        && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }

    let time_segments: Vec<&str> = base_time.split(':').collect();
    time_segments.len() == 3
        && time_segments.iter().all(|seg| seg.len() == 2)
        && time_segments
            .iter()
            .all(|seg| seg.bytes().all(|b| b.is_ascii_digit()))
}

fn is_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Strictly constrains the local `updater` window to its bundled `updater.html` asset
/// (`http://tauri.localhost/updater.html` on Windows with `useHttpsScheme: false`).
#[must_use]
pub fn is_allowed_updater_window_url(url: &Url) -> bool {
    is_allowed_updater_window_url_with_dev(url, None)
}

/// Strictly constrains the local `updater` window to `http://tauri.localhost/updater.html`
/// and, when explicitly provided in development builds (`cargo tauri dev`), the exact
/// loopback `dev_url` origin serving `/updater.html`.
#[must_use]
pub fn is_allowed_updater_window_url_with_dev(url: &Url, dev_url: Option<&Url>) -> bool {
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/updater.html"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }

    // Production / custom-protocol origin on Windows (`useHttpsScheme` is false).
    if url.host_str() == Some("tauri.localhost") && url.port().is_none() {
        return true;
    }

    // Development-only built-in dev server origin (`cargo tauri dev` with `frontendDist`).
    if let Some(dev) = dev_url
        && dev.scheme() == "http"
        && is_loopback_host(dev.host_str())
        && dev.username().is_empty()
        && dev.password().is_none()
        && url.host_str() == dev.host_str()
        && url.port_or_known_default() == dev.port_or_known_default()
    {
        return true;
    }

    false
}

/// Maps `tauri_plugin_updater::Error` into concise, friendly, non-technical copy.
#[must_use]
pub fn friendly_updater_error(err: &tauri_plugin_updater::Error) -> String {
    use tauri_plugin_updater::Error;

    match err {
        Error::Reqwest(req_err) if req_err.is_timeout() => {
            "Update check timed out. Check your internet connection and try again.".to_string()
        }
        Error::Reqwest(_) | Error::Network(_) => {
            "Couldn't reach the update server. Check your internet connection and try again."
                .to_string()
        }
        Error::ReleaseNotFound => {
            "No update metadata is available right now. Please try again later.".to_string()
        }
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => {
            "Update signature verification failed. Installation was aborted for your safety."
                .to_string()
        }
        Error::TargetNotFound(_) | Error::TargetsNotFound(_) => {
            "No Windows x64 update package was found for this release.".to_string()
        }
        Error::InsecureTransportProtocol => {
            "Update endpoint rejected because HTTPS is required.".to_string()
        }
        Error::Io(_) => {
            "Could not prepare or launch the installer on your PC. Please try again.".to_string()
        }
        _ => "Something prevented the update check from completing. Please try again.".to_string(),
    }
}

/// Defense-in-depth window label guard for every updater IPC command.
fn ensure_updater_window(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != UPDATER_WINDOW_LABEL {
        return Err("Updater commands are restricted to the updater window.".to_string());
    }
    Ok(())
}

fn current_app_version(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

fn set_and_emit_state(app: &AppHandle, view: UpdaterViewState) {
    if let Some(manager) = app.try_state::<UpdaterManager>() {
        manager.lock().view = view.clone();
    }
    if app.get_webview_window(UPDATER_WINDOW_LABEL).is_some()
        && let Err(err) = app.emit_to(
            EventTarget::webview_window(UPDATER_WINDOW_LABEL),
            UPDATER_STATE_EVENT,
            &view,
        )
    {
        eprintln!("DuskBox: failed to emit updater state to modal: {err}");
    }
}

/// Opens the compact dark-mode `updater` window (or focuses it if already open).
pub fn open_or_focus_updater_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    let manager_state = app.try_state::<UpdaterManager>();
    let _window_guard = manager_state
        .as_ref()
        .map(|manager| manager.lock_window_op());

    if let Some(existing) = app.get_webview_window(UPDATER_WINDOW_LABEL) {
        if existing.is_minimized().unwrap_or(false) {
            let _ = existing.unminimize();
        }
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(existing);
    }

    #[cfg(dev)]
    let dev_url = app.config().build.dev_url.clone();
    #[cfg(not(dev))]
    let dev_url: Option<Url> = None;

    let mut builder = WebviewWindowBuilder::new(
        app,
        UPDATER_WINDOW_LABEL,
        WebviewUrl::App(UPDATER_ASSET_PATH.into()),
    )
    .title("DuskBox Updates")
    .inner_size(UPDATER_WINDOW_WIDTH, UPDATER_WINDOW_HEIGHT)
    .resizable(false)
    .maximizable(false)
    .minimizable(false)
    .center()
    .theme(Some(Theme::Dark))
    .background_color(UPDATER_BG_COLOR)
    .visible(false)
    .disable_drag_drop_handler()
    .on_navigation(move |url| {
        let allowed = is_allowed_updater_window_url_with_dev(url, dev_url.as_ref());
        if !allowed {
            eprintln!(
                "DuskBox: blocked updater navigation ({}://{}{})",
                url.scheme(),
                url.host_str().unwrap_or("<none>"),
                url.path()
            );
        }
        allowed
    })
    .on_new_window(|_url, _features| NewWindowResponse::Deny);

    if let Ok(local_data_dir) = app.path().app_local_data_dir() {
        builder = builder.data_directory(local_data_dir.join("webview2_updater"));
    }

    let window = builder.build()?;
    let _ = window.set_theme(Some(Theme::Dark));
    let _ = window.show();
    let _ = window.set_focus();
    Ok(window)
}

/// Schedules a quiet, non-blocking update check ~5 seconds after launch.
///
/// Opens the updater modal ONLY when a newer version is found; stays completely silent
/// when up to date or offline.
pub fn schedule_startup_check(app: &AppHandle) {
    let app_handle = app.clone();
    let spawn_result = std::thread::Builder::new()
        .name("duskbox-updater-delay".into())
        .spawn(move || {
            std::thread::sleep(STARTUP_CHECK_DELAY);
            let check_handle = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let current_raw = current_app_version(&check_handle);
                let claimed = check_handle
                    .try_state::<UpdaterManager>()
                    .is_some_and(|manager| manager.try_begin_startup_check(&current_raw));
                if claimed {
                    execute_update_check(check_handle, CheckTrigger::Startup).await;
                }
            });
        });

    if let Err(err) = spawn_result {
        eprintln!("DuskBox: failed to spawn startup update-check timer: {err}");
    }
}

/// Triggered by the system tray "Check for Updates..." menu item or the modal's Retry button.
///
/// Offloads window creation onto an async worker (avoiding Windows WebView2 deadlocks when
/// invoked from a synchronous tray menu callback) and starts a fresh check unless a check,
/// download, or installation is already in progress.
pub fn check_for_updates_manual(app: &AppHandle) {
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let current_raw = current_app_version(&app_handle);
        let should_start = app_handle
            .try_state::<UpdaterManager>()
            .is_some_and(|manager| manager.try_begin_manual_check(&current_raw));

        if let Err(err) = open_or_focus_updater_window(&app_handle) {
            eprintln!("DuskBox: failed to open updater window: {err}");
            if should_start && let Some(manager) = app_handle.try_state::<UpdaterManager>() {
                manager.release_unstarted_check();
            }
            return;
        }

        if !should_start {
            // Already checking, downloading, or installing; surface live state immediately.
            if let Some(manager) = app_handle.try_state::<UpdaterManager>() {
                let live = manager.snapshot();
                set_and_emit_state(&app_handle, live);
            }
            return;
        }

        execute_update_check(app_handle, CheckTrigger::Manual).await;
    });
}

fn build_configured_updater(
    app: &AppHandle,
) -> tauri_plugin_updater::Result<tauri_plugin_updater::Updater> {
    let before_exit_handle = app.clone();
    app.updater_builder()
        .on_before_exit(move || {
            tray::prepare_for_update_install(&before_exit_handle);
            let _ = before_exit_handle.remove_tray_by_id(tray::TRAY_ID);
            before_exit_handle.cleanup_before_exit();
        })
        .build()
}

/// Runs the network update check after the caller has atomically claimed `is_busy`.
async fn execute_update_check(app: AppHandle, trigger: CheckTrigger) {
    let current_raw = current_app_version(&app);
    let current_tag = format_version_tag(&current_raw);

    let Some(manager) = app.try_state::<UpdaterManager>() else {
        return;
    };

    if trigger == CheckTrigger::Manual {
        set_and_emit_state(
            &app,
            UpdaterViewState::Checking {
                current_version: current_tag.clone(),
            },
        );
    }

    let check_result = match build_configured_updater(&app) {
        Ok(updater) => updater.check().await,
        Err(err) => Err(err),
    };

    match check_result {
        Ok(Some(update)) => {
            let new_tag = format_version_tag(&update.version);
            let transition = format_version_transition(&update.current_version, &update.version);
            let notes = summarize_release_notes(update.body.as_deref());
            let view = UpdaterViewState::Available {
                current_version: format_version_tag(&update.current_version),
                new_version: new_tag,
                version_transition: transition,
                notes,
            };

            manager.finish_with_state(view.clone(), Some(update));

            if trigger == CheckTrigger::Startup
                && let Err(err) = open_or_focus_updater_window(&app)
            {
                eprintln!("DuskBox: failed to open updater window for available update: {err}");
            }
            set_and_emit_state(&app, view);
        }
        Ok(None) => {
            let view = UpdaterViewState::UpToDate {
                current_version: current_tag,
            };
            // Always persist the terminal state so a concurrent manual open racing with startup
            // completion immediately snapshots `UpToDate` instead of stalling on `Checking`.
            manager.finish_with_state(view.clone(), None);
            if trigger == CheckTrigger::Manual
                || app.get_webview_window(UPDATER_WINDOW_LABEL).is_some()
            {
                set_and_emit_state(&app, view);
            }
        }
        Err(err) => {
            eprintln!("DuskBox: update check failed ({trigger:?}): {err}");
            let view = UpdaterViewState::Error {
                current_version: current_tag,
                message: friendly_updater_error(&err),
                can_retry: true,
            };
            manager.finish_with_state(view.clone(), None);
            if trigger == CheckTrigger::Manual
                || app.get_webview_window(UPDATER_WINDOW_LABEL).is_some()
            {
                set_and_emit_state(&app, view);
            }
        }
    }
}

async fn run_download_and_install(app: AppHandle) {
    let Some(manager) = app.try_state::<UpdaterManager>() else {
        return;
    };

    let update = match manager.try_begin_download() {
        Ok(pending) => pending,
        Err(DownloadClaimError::Busy) => {
            let live = manager.snapshot();
            set_and_emit_state(&app, live);
            return;
        }
        Err(DownloadClaimError::NoPendingUpdate) => {
            let current_tag = format_version_tag(&current_app_version(&app));
            let view = UpdaterViewState::Error {
                current_version: current_tag,
                message: "Update metadata expired. Click Retry to check again.".to_string(),
                can_retry: true,
            };
            set_and_emit_state(&app, view);
            return;
        }
    };

    let current_tag = format_version_tag(&update.current_version);
    let new_tag = format_version_tag(&update.version);
    let transition = format_version_transition(&update.current_version, &update.version);

    set_and_emit_state(
        &app,
        UpdaterViewState::Downloading {
            current_version: current_tag.clone(),
            new_version: new_tag.clone(),
            version_transition: transition.clone(),
            downloaded_bytes: 0,
            total_bytes: None,
            percent: None,
            progress_label: format_progress_label(0, None),
            speed_label: "Starting...".to_string(),
        },
    );

    let started_at = Instant::now();
    let mut downloaded_bytes: u64 = 0;
    let mut last_emit: Option<Instant> = None;

    let chunk_app = app.clone();
    let chunk_current = current_tag.clone();
    let chunk_new = new_tag.clone();
    let chunk_transition = transition.clone();

    let finish_app = app.clone();
    let finish_current = current_tag.clone();
    let finish_new = new_tag.clone();
    let finish_transition = transition.clone();

    let download_result = update
        .download(
            move |chunk_len, content_length| {
                downloaded_bytes = downloaded_bytes.saturating_add(chunk_len as u64);
                let now = Instant::now();
                if !should_emit_progress(last_emit, now, downloaded_bytes, content_length) {
                    return;
                }
                last_emit = Some(now);

                let elapsed = now.saturating_duration_since(started_at);
                let view = UpdaterViewState::Downloading {
                    current_version: chunk_current.clone(),
                    new_version: chunk_new.clone(),
                    version_transition: chunk_transition.clone(),
                    downloaded_bytes,
                    total_bytes: content_length,
                    percent: compute_progress_percent(downloaded_bytes, content_length),
                    progress_label: format_progress_label(downloaded_bytes, content_length),
                    speed_label: format_transfer_speed(downloaded_bytes, elapsed),
                };
                set_and_emit_state(&chunk_app, view);
            },
            move || {
                set_and_emit_state(
                    &finish_app,
                    UpdaterViewState::Installing {
                        current_version: finish_current,
                        new_version: finish_new,
                        version_transition: finish_transition,
                    },
                );
            },
        )
        .await;

    let bytes = match download_result {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("DuskBox: update download/verification failed: {err}");
            let error_view = UpdaterViewState::Error {
                current_version: current_tag,
                message: friendly_updater_error(&err),
                can_retry: true,
            };
            // Persist `Error` and clear `is_busy` BEFORE reopening a hidden modal so
            // `updater_get_state` on mount reads the failure immediately without flashing stale UI.
            manager.finish_with_state(error_view.clone(), None);
            let _ = open_or_focus_updater_window(&app);
            set_and_emit_state(&app, error_view);
            return;
        }
    };

    // Ensure Installing state is visible before launching the installer.
    set_and_emit_state(
        &app,
        UpdaterViewState::Installing {
            current_version: current_tag.clone(),
            new_version: new_tag,
            version_transition: transition,
        },
    );

    // Mark `is_updating = true` immediately before `update.install(bytes)` so close-to-tray
    // interception on `main` never blocks installer shutdown or locks `duskbox.exe`.
    if let Some(app_state) = app.try_state::<AppState>() {
        app_state.is_updating.store(true, Ordering::Release);
    }

    let install_result = tauri::async_runtime::spawn_blocking(move || update.install(&bytes)).await;

    // On Windows, a successful `update.install` spawns NSIS and exits the process.
    // Reaching this point means installation failed or could not be spawned.
    if let Some(app_state) = app.try_state::<AppState>() {
        app_state.is_updating.store(false, Ordering::Release);
    }
    let message = match install_result {
        Ok(Ok(())) => {
            manager.lock().is_busy = false;
            return;
        }
        Ok(Err(err)) => {
            eprintln!("DuskBox: update install failed: {err}");
            friendly_updater_error(&err)
        }
        Err(join_err) => {
            eprintln!("DuskBox: installer task failed unexpectedly: {join_err}");
            "Could not launch the installer on your PC. Please try again.".to_string()
        }
    };

    let error_view = UpdaterViewState::Error {
        current_version: current_tag,
        message,
        can_retry: true,
    };
    manager.finish_with_state(error_view.clone(), None);
    let _ = open_or_focus_updater_window(&app);
    set_and_emit_state(&app, error_view);
}

/// Returns the current [`UpdaterViewState`] snapshot strictly for the `updater` window.
#[tauri::command]
pub fn updater_get_state(
    window: WebviewWindow,
    manager: State<'_, UpdaterManager>,
) -> Result<UpdaterViewState, String> {
    ensure_updater_window(&window)?;
    Ok(manager.snapshot())
}

/// Starts a fresh manual update check strictly from the `updater` window (e.g. Retry button).
#[tauri::command]
pub async fn updater_check_now(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    ensure_updater_window(&window)?;
    check_for_updates_manual(&app);
    Ok(())
}

/// Downloads and installs the pending update strictly from the `updater` window.
#[tauri::command]
pub fn updater_download_and_install(app: AppHandle, window: WebviewWindow) -> Result<(), String> {
    ensure_updater_window(&window)?;
    tauri::async_runtime::spawn(async move {
        run_download_and_install(app).await;
    });
    Ok(())
}

/// Closes the `updater` modal window cleanly.
#[tauri::command]
pub fn updater_close(window: WebviewWindow) -> Result<(), String> {
    ensure_updater_window(&window)?;
    window
        .close()
        .map_err(|err| format!("Failed to close updater window: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_version_tags_and_transitions_cleanly() {
        assert_eq!(format_version_tag("0.3.0"), "v0.3.0");
        assert_eq!(format_version_tag("v0.3.0"), "v0.3.0");
        assert_eq!(format_version_tag("  0.2.99  "), "v0.2.99");
        assert_eq!(
            format_version_transition("0.2.0", "0.3.0"),
            "v0.2.0 -> v0.3.0"
        );
        assert_eq!(
            format_version_transition("v0.2.99", "0.3.0"),
            "v0.2.99 -> v0.3.0"
        );
    }

    #[test]
    fn formats_megabytes_and_determinate_or_indeterminate_progress() {
        let mib = 1024 * 1024;
        assert_eq!(format_megabytes(0), "0.00 MB");
        assert_eq!(format_megabytes(mib), "1.00 MB");

        let half_mb = (0.48_f64 * mib as f64).round() as u64;
        let total_mb = (1.14_f64 * mib as f64).round() as u64;
        assert_eq!(
            format_progress_label(half_mb, Some(total_mb)),
            "0.48 MB / 1.14 MB"
        );
        assert_eq!(format_progress_label(half_mb, None), "0.48 MB downloaded");
        assert_eq!(
            format_progress_label(half_mb, Some(0)),
            "0.48 MB downloaded"
        );

        assert_eq!(compute_progress_percent(half_mb, Some(total_mb)), Some(42));
        assert_eq!(compute_progress_percent(0, Some(total_mb)), Some(0));
        assert_eq!(
            compute_progress_percent(total_mb, Some(total_mb)),
            Some(100)
        );
        assert_eq!(
            compute_progress_percent(total_mb + 50_000, Some(total_mb)),
            Some(100)
        );
        assert_eq!(compute_progress_percent(half_mb, None), None);
        assert_eq!(compute_progress_percent(half_mb, Some(0)), None);
    }

    #[test]
    fn formats_transfer_speed_with_initial_noise_guard() {
        let two_mib = 2 * 1024 * 1024;
        assert_eq!(
            format_transfer_speed(0, Duration::from_secs(1)),
            "Starting..."
        );
        assert_eq!(
            format_transfer_speed(two_mib, Duration::from_millis(10)),
            "Starting..."
        );
        assert_eq!(
            format_transfer_speed(two_mib, Duration::from_secs(1)),
            "2.00 MB/s"
        );
        assert_eq!(
            format_transfer_speed(two_mib, Duration::from_millis(500)),
            "4.00 MB/s"
        );
    }

    #[test]
    fn throttles_intermediate_progress_emits_but_always_emits_first_and_final() {
        let t0 = Instant::now();
        assert!(should_emit_progress(None, t0, 1024, Some(10_000)));
        assert!(!should_emit_progress(
            Some(t0),
            t0 + Duration::from_millis(20),
            2048,
            Some(10_000)
        ));
        assert!(should_emit_progress(
            Some(t0),
            t0 + PROGRESS_EMIT_INTERVAL,
            4096,
            Some(10_000)
        ));
        // Final chunk must always emit even if < 50ms elapsed since last emit.
        assert!(should_emit_progress(
            Some(t0),
            t0 + Duration::from_millis(5),
            10_000,
            Some(10_000)
        ));
    }

    #[test]
    fn summarizes_release_notes_cleanly() {
        assert_eq!(summarize_release_notes(None), "Bug fixes and improvements.");
        assert_eq!(
            summarize_release_notes(Some("   \n\n  ")),
            "Bug fixes and improvements."
        );
        assert_eq!(
            summarize_release_notes(Some("  - Added auto-updater\n\n\n  - Fixed tray icon  \n")),
            "- Added auto-updater\n\n- Fixed tray icon"
        );

        let long_notes = "a".repeat(MAX_RELEASE_NOTES_CHARS + 50);
        let summary = summarize_release_notes(Some(&long_notes));
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() <= MAX_RELEASE_NOTES_CHARS);
    }

    #[test]
    fn builds_and_validates_tauri_v2_latest_json_schema() {
        let manifest = build_windows_latest_manifest(
            "v0.3.0",
            "In-app auto-updater with live download progress.",
            "2026-12-07T01:00:00Z",
            "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQ==",
            "https://github.com/Kage-forge/DuskBox/releases/download/v0.3.0/DuskBox_0.3.0_x64-setup.exe",
        )
        .unwrap_or_else(|err| panic!("valid manifest should build: {err}"));

        assert_eq!(manifest.version, "0.3.0");
        assert_eq!(manifest.pub_date, "2026-12-07T01:00:00Z");
        let win = manifest
            .platforms
            .get("windows-x86_64")
            .unwrap_or_else(|| panic!("windows-x86_64 platform must exist"));
        assert_eq!(win.signature, "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQ==");
        assert!(win.url.ends_with("DuskBox_0.3.0_x64-setup.exe"));

        // Verify JSON wire format matches Tauri v2 updater expectations.
        let json = serde_json::to_value(&manifest)
            .unwrap_or_else(|err| panic!("manifest must serialize to JSON: {err}"));
        assert_eq!(json["version"], "0.3.0");
        assert_eq!(json["pub_date"], "2026-12-07T01:00:00Z");
        assert_eq!(
            json["platforms"]["windows-x86_64"]["url"],
            "https://github.com/Kage-forge/DuskBox/releases/download/v0.3.0/DuskBox_0.3.0_x64-setup.exe"
        );
        assert_eq!(
            json["platforms"]["windows-x86_64"]["signature"],
            "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQ=="
        );

        // Reject invalid inputs (empty version, non-UTC pub_date, empty sig, non-HTTPS URL).
        assert!(
            build_windows_latest_manifest(
                "",
                "notes",
                "2026-12-07T01:00:00Z",
                "sig",
                "https://example.com/setup.exe"
            )
            .is_err()
        );
        assert!(
            build_windows_latest_manifest(
                "0.3.0",
                "notes",
                "2026-12-07 01:00:00",
                "sig",
                "https://example.com/setup.exe"
            )
            .is_err()
        );
        assert!(
            build_windows_latest_manifest(
                "0.3.0",
                "notes",
                "2026-12-07T01:00:00Z",
                "   ",
                "https://example.com/setup.exe"
            )
            .is_err()
        );
        assert!(
            build_windows_latest_manifest(
                "0.3.0",
                "notes",
                "2026-12-07T01:00:00Z",
                "sig",
                "http://example.com/setup.exe"
            )
            .is_err()
        );
    }

    #[test]
    fn updater_window_navigation_is_strictly_confined_to_updater_html() {
        let valid = Url::parse("http://tauri.localhost/updater.html")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));
        assert!(is_allowed_updater_window_url(&valid));
        assert!(is_allowed_updater_window_url_with_dev(&valid, None));

        // Release / no-dev-server mode rejects loopback dev URLs, non-HTTP schemes,
        // HTTPS tauri.localhost, wrong paths, queries, fragments, userinfo, and ports.
        for forbidden in [
            "http://tauri.localhost/",
            "http://tauri.localhost/index.html",
            "https://tauri.localhost/updater.html",
            "tauri://localhost/updater.html",
            "http://tauri.localhost/updater.html?x=1",
            "http://tauri.localhost/updater.html#top",
            "http://tauri.localhost:8080/updater.html",
            "http://tauri.localhost./updater.html",
            "http://user@tauri.localhost/updater.html",
            "http://127.0.0.1:1430/updater.html",
            "http://localhost:1430/updater.html",
            "about:blank",
            "https://www.messenger.com/",
            "https://example.com/",
        ] {
            let url =
                Url::parse(forbidden).unwrap_or_else(|err| panic!("test URL must parse: {err}"));
            assert!(
                !is_allowed_updater_window_url(&url),
                "updater window must block navigation to {forbidden}"
            );
        }
    }

    #[test]
    fn updater_window_dev_server_confinement_allows_only_matching_loopback_updater_page() {
        let dev_ip = Url::parse("http://127.0.0.1:1430/")
            .unwrap_or_else(|err| panic!("dev URL must parse: {err}"));
        let dev_localhost = Url::parse("http://localhost:1430")
            .unwrap_or_else(|err| panic!("dev URL must parse: {err}"));
        let prod_valid = Url::parse("http://tauri.localhost/updater.html")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));

        // Both exact dev loopback `/updater.html` and `http://tauri.localhost/updater.html` work.
        assert!(is_allowed_updater_window_url_with_dev(
            &Url::parse("http://127.0.0.1:1430/updater.html")
                .unwrap_or_else(|err| panic!("URL must parse: {err}")),
            Some(&dev_ip),
        ));
        assert!(is_allowed_updater_window_url_with_dev(
            &Url::parse("http://localhost:1430/updater.html")
                .unwrap_or_else(|err| panic!("URL must parse: {err}")),
            Some(&dev_localhost),
        ));
        assert!(is_allowed_updater_window_url_with_dev(
            &prod_valid,
            Some(&dev_ip)
        ));

        // Wrong port, wrong host, wrong path, query, fragment, or HTTPS must fail closed.
        for forbidden in [
            "http://127.0.0.1:1430/",
            "http://127.0.0.1:1430/index.html",
            "http://127.0.0.1:9999/updater.html",
            "http://localhost:1430/updater.html",
            "https://127.0.0.1:1430/updater.html",
            "http://127.0.0.1:1430/updater.html?reload=1",
            "http://127.0.0.1:1430/updater.html#hash",
            "http://user@127.0.0.1:1430/updater.html",
            "https://tauri.localhost/updater.html",
            "tauri://localhost/updater.html",
        ] {
            let url =
                Url::parse(forbidden).unwrap_or_else(|err| panic!("test URL must parse: {err}"));
            assert!(
                !is_allowed_updater_window_url_with_dev(&url, Some(&dev_ip)),
                "dev confinement must block {forbidden} when dev_url is {dev_ip}"
            );
        }

        // Non-loopback or non-HTTP dev_url must never be trusted.
        let remote_dev = Url::parse("http://evil.example:1430/")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));
        let remote_target = Url::parse("http://evil.example:1430/updater.html")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));
        assert!(!is_allowed_updater_window_url_with_dev(
            &remote_target,
            Some(&remote_dev)
        ));
    }

    #[test]
    fn updater_window_uses_duskbox_dark_navy_background_color() {
        assert_eq!(UPDATER_BG_COLOR, Color(0x0e, 0x11, 0x1a, 0xff));
    }

    #[test]
    fn rapid_manual_clicks_claim_only_once_and_release_cleanly_on_abort_or_finish() {
        let manager = UpdaterManager::new("0.3.0");

        // First rapid click claims the slot atomically before window creation.
        assert!(manager.try_begin_manual_check("0.3.0"));
        assert_eq!(
            manager.snapshot(),
            UpdaterViewState::Checking {
                current_version: "v0.3.0".to_string()
            }
        );

        // Second rapid click while busy must NOT start a concurrent check.
        assert!(!manager.try_begin_manual_check("0.3.0"));
        assert!(matches!(
            manager.try_begin_download(),
            Err(DownloadClaimError::Busy)
        ));

        // If window creation fails before network I/O, releasing unlocks future checks.
        manager.release_unstarted_check();
        assert!(manager.try_begin_manual_check("0.3.0"));

        // Completing with an error clears `is_busy` so Retry succeeds.
        manager.finish_with_state(
            UpdaterViewState::Error {
                current_version: "v0.3.0".to_string(),
                message: "Network timeout".to_string(),
                can_retry: true,
            },
            None,
        );
        assert!(matches!(
            manager.snapshot(),
            UpdaterViewState::Error {
                can_retry: true,
                ..
            }
        ));
        assert!(manager.try_begin_manual_check("0.3.0"));
    }

    #[test]
    fn startup_check_and_manual_check_never_collide_or_leave_stale_state() {
        // Case 1: Manual check runs before the 5-second startup check fires.
        let manual_first = UpdaterManager::new("0.3.0");
        assert!(manual_first.try_begin_manual_check("0.3.0"));
        // Startup check firing while manual is in flight is rejected.
        assert!(!manual_first.try_begin_startup_check("0.3.0"));
        manual_first.finish_with_state(
            UpdaterViewState::UpToDate {
                current_version: "v0.3.0".to_string(),
            },
            None,
        );
        // Startup check firing after manual already completed is also skipped so it cannot
        // stomp on an open `UpToDate` or `Error` modal.
        assert!(!manual_first.try_begin_startup_check("0.3.0"));

        // Case 2: Startup check starts at 5s and manual click collides mid-flight.
        let startup_first = UpdaterManager::new("0.3.0");
        assert!(startup_first.try_begin_startup_check("0.3.0"));
        assert_eq!(
            startup_first.snapshot(),
            UpdaterViewState::Checking {
                current_version: "v0.3.0".to_string()
            }
        );
        // Manual click sees busy and attaches to the live check without starting a duplicate.
        assert!(!startup_first.try_begin_manual_check("0.3.0"));
        // Even if startup finishes before the modal mounts, `finish_with_state` persists `UpToDate`.
        startup_first.finish_with_state(
            UpdaterViewState::UpToDate {
                current_version: "v0.3.0".to_string(),
            },
            None,
        );
        assert_eq!(
            startup_first.snapshot(),
            UpdaterViewState::UpToDate {
                current_version: "v0.3.0".to_string()
            }
        );
        // Subsequent manual check after startup finishes starts cleanly.
        assert!(startup_first.try_begin_manual_check("0.3.0"));
    }

    #[test]
    fn download_claim_rejects_missing_pending_update_without_wedging_busy() {
        let manager = UpdaterManager::new("0.3.0");
        assert!(matches!(
            manager.try_begin_download(),
            Err(DownloadClaimError::NoPendingUpdate)
        ));
        // `is_busy` remains false so Retry can immediately re-check.
        assert!(manager.try_begin_manual_check("0.3.0"));
    }
}
