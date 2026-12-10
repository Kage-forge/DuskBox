pub mod bubble;
pub mod bubble_win;
pub mod config;
pub mod nav_gate;
pub mod platform_win;
pub mod profile;
pub mod tray;
pub mod unread;
pub mod updater;

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::image::Image;
use tauri::webview::{NewWindowFeatures, NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_window_state::{StateFlags, WindowExt};
use url::Url;

use crate::config::AppConfig;
use crate::nav_gate::{MESSENGER_URL, NavAction};
use crate::profile::{
    MAX_CALL_WINDOWS_PER_PROFILE, PRIMARY_WINDOW_LABEL, ProfileId, SECONDARY_WINDOW_LABEL,
};
use crate::tray::AppState;

/// CLI flag passed by Windows autostart to launch DuskBox silently in the system tray.
pub const MINIMIZED_ARG: &str = "--minimized";

const FOCUS_CSS: &str = include_str!("../assets/focus.css");
const INIT_JS_TEMPLATE: &str = include_str!("../assets/init.js");
const FOCUS_CSS_PLACEHOLDER: &str = "__DUSKBOX_FOCUS_CSS__";
const PROFILE_ACCENT_CSS_PLACEHOLDER: &str = "__DUSKBOX_PROFILE_ACCENT_CSS__";

/// Returns `true` if the CLI arguments contain an exact `--minimized` flag.
#[must_use]
pub fn has_minimized_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| arg.as_ref() == MINIMIZED_ARG)
}

/// Returns `true` when the Secondary profile window and tray should be spawned on startup.
///
/// Zero-idle-cost invariant: when `secondary_enabled` is `false`, DuskBox creates neither
/// the Secondary WebView2 window nor its tray icon.
#[must_use]
pub const fn should_boot_secondary(config: &AppConfig) -> bool {
    config.secondary_enabled
}

/// Returns `true` when `profile`'s native Win32 floating bubble should be spawned on startup.
///
/// Zero-idle-cost invariant: bubbles are strictly opt-in (`false` by default), and Secondary's
/// bubble is never spawned while `secondary_enabled` is `false`.
#[must_use]
pub const fn should_boot_bubble(config: &AppConfig, profile: ProfileId) -> bool {
    match profile {
        ProfileId::Primary => config.primary.bubble_enabled,
        ProfileId::Secondary => config.secondary_enabled && config.secondary.bubble_enabled,
    }
}

/// Returns `true` ONLY for the two persistent profile windows (`"main"` and `"secondary"`),
/// excluding managed `call-*` popups and `"updater"` from `tauri-plugin-window-state`.
#[must_use]
pub fn should_track_window_state(label: &str) -> bool {
    matches!(label, PRIMARY_WINDOW_LABEL | SECONDARY_WINDOW_LABEL)
}

/// Pure side-effect plan for profile `on_new_window`; never allows unmanaged popups and
/// strictly isolates call windows, navigation, and redirects to the originating [`ProfileId`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum NewWindowEffect {
    CreateCallWindow { profile: ProfileId },
    NavigateProfile { profile: ProfileId, url: Url },
    RedirectToMessages(ProfileId),
    OpenExternal(Url),
    Block,
}

fn plan_profile_new_window_effect(profile: ProfileId, url: &Url) -> NewWindowEffect {
    if nav_gate::is_call_popup_request(url) {
        return NewWindowEffect::CreateCallWindow { profile };
    }
    plan_new_window_effect(profile, url, nav_gate::decide_navigation(url))
}

fn plan_new_window_effect(profile: ProfileId, url: &Url, action: NavAction) -> NewWindowEffect {
    match action {
        NavAction::Allow => NewWindowEffect::NavigateProfile {
            profile,
            url: url.clone(),
        },
        NavAction::RedirectToMessages => NewWindowEffect::RedirectToMessages(profile),
        NavAction::OpenExternal(target) => NewWindowEffect::OpenExternal(target),
        NavAction::Block => NewWindowEffect::Block,
    }
}

/// Builds the initialization script for `profile` by embedding `assets/focus.css` and,
/// strictly for `ProfileId::Secondary`, the minimal 3px Amber/Gold top accent strip.
fn build_init_script(profile: ProfileId) -> String {
    let escaped_focus_css = encode_js_string_literal(FOCUS_CSS);
    let escaped_accent_css = encode_js_string_literal(profile.top_accent_css());
    INIT_JS_TEMPLATE
        .replace(FOCUS_CSS_PLACEHOLDER, &escaped_focus_css)
        .replace(PROFILE_ACCENT_CSS_PLACEHOLDER, &escaped_accent_css)
}

/// Encodes an arbitrary UTF-8 string into a safe double-quoted JavaScript string literal.
fn encode_js_string_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    out.push('"');
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn open_external_url(app: &AppHandle, target: &Url) {
    if let Err(err) = app.opener().open_url(target.as_str(), None::<&str>) {
        eprintln!(
            "DuskBox: failed to open external URL ({}://{}): {err}",
            target.scheme(),
            target.host_str().unwrap_or("<none>")
        );
    }
}

/// Consumes the one-shot offline fallback gate only when navigating to the exact local fallback URL.
fn consume_offline_fallback_gate(url: &Url, gate: &AtomicBool) -> bool {
    nav_gate::is_local_fallback_url(url) && gate.swap(false, Ordering::AcqRel)
}

/// Returns `true` when closing a profile window should hide it to its system tray.
/// Returns `false` during an active update handoff so the NSIS installer is never blocked.
#[must_use]
const fn should_intercept_profile_close(is_updating: bool) -> bool {
    !is_updating
}

fn handle_navigation_decision(app: &AppHandle, profile: ProfileId, action: NavAction) -> bool {
    match action {
        NavAction::Allow => true,
        NavAction::RedirectToMessages => {
            tray::redirect_to_facebook_messages(app, profile);
            false
        }
        NavAction::OpenExternal(target) => {
            open_external_url(app, &target);
            false
        }
        NavAction::Block => false,
    }
}

fn handle_call_window_navigation(app: &AppHandle, url: &Url) -> bool {
    match nav_gate::decide_call_window_navigation(url) {
        NavAction::Allow => true,
        NavAction::OpenExternal(target) => {
            open_external_url(app, &target);
            false
        }
        NavAction::RedirectToMessages | NavAction::Block => false,
    }
}

fn handle_call_nested_new_window(app: &AppHandle, url: &Url) -> NewWindowResponse<tauri::Wry> {
    if let NavAction::OpenExternal(target) = nav_gate::decide_call_window_navigation(url) {
        open_external_url(app, &target);
    }
    // Nested popups inside call windows are always denied.
    NewWindowResponse::Deny
}

const CALL_POPUP_DEFAULT_WIDTH: f64 = 1024.0;
const CALL_POPUP_DEFAULT_HEIGHT: f64 = 720.0;
const CALL_POPUP_MIN_WIDTH: f64 = 480.0;
const CALL_POPUP_MIN_HEIGHT: f64 = 360.0;
/// Conservative logical height allowance for native Win32 window chrome (title bar + frame) so
/// clamping a popup's inner height against the monitor work area never centers the outer title bar
/// above the work area's top edge.
const CALL_POPUP_CHROME_HEIGHT: f64 = 48.0;

/// Monitor work area expressed in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
struct LogicalWorkArea {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

fn monitor_logical_work_area(monitor: &tauri::Monitor) -> Option<LogicalWorkArea> {
    let raw_scale = monitor.scale_factor();
    let scale = if raw_scale.is_finite() && raw_scale > 0.0 {
        raw_scale
    } else {
        1.0
    };
    let work = monitor.work_area();
    let width = f64::from(work.size.width) / scale;
    let height = f64::from(work.size.height) / scale;
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(LogicalWorkArea {
        left: f64::from(work.position.x) / scale,
        top: f64::from(work.position.y) / scale,
        width,
        height,
    })
}

/// Computes safe logical `(inner_width, inner_height)` bounds for a `call-*` popup window.
///
/// - Falls back to `1024x720` when `requested` is absent, non-finite, or non-positive.
/// - Preserves the `480x360` minimum when the target work area can accommodate it.
/// - Clamps oversized dimensions against `work_area` (reserving `CALL_POPUP_CHROME_HEIGHT` for
///   the Win32 title bar/frame) so centering can never push the title bar above `work_area.top`.
#[must_use]
fn clamp_call_popup_size(
    requested: Option<(f64, f64)>,
    work_area: Option<LogicalWorkArea>,
) -> (f64, f64) {
    let sanitize = |value: f64, fallback: f64| -> f64 {
        if value.is_finite() && value > 0.0 {
            value
        } else {
            fallback
        }
    };

    let (raw_width, raw_height) = match requested {
        Some((w, h)) => (
            sanitize(w, CALL_POPUP_DEFAULT_WIDTH),
            sanitize(h, CALL_POPUP_DEFAULT_HEIGHT),
        ),
        None => (CALL_POPUP_DEFAULT_WIDTH, CALL_POPUP_DEFAULT_HEIGHT),
    };

    let mut width = raw_width.max(CALL_POPUP_MIN_WIDTH);
    let mut height = raw_height.max(CALL_POPUP_MIN_HEIGHT);

    if let Some(area) = work_area
        && area.width.is_finite()
        && area.height.is_finite()
        && area.width > 0.0
        && area.height > 0.0
    {
        let max_inner_width = area.width.max(1.0);
        let max_inner_height = (area.height - CALL_POPUP_CHROME_HEIGHT).max(1.0);
        width = width.min(max_inner_width);
        height = height.min(max_inner_height);
    } else {
        width = width.min(CALL_POPUP_DEFAULT_WIDTH);
        height = height.min(CALL_POPUP_DEFAULT_HEIGHT);
    }

    (width, height)
}

/// Spawns a DuskBox-managed `call-primary-<seq>` or `call-secondary-<seq>` popup window sharing
/// the caller profile's WebView2 environment (preserving `window.opener` and profile isolation)
/// while enforcing the per-profile concurrent call window cap and fail-closed navigation/permission
/// policies.
fn spawn_call_popup_window(
    app: &AppHandle,
    profile: ProfileId,
    features: NewWindowFeatures,
) -> NewWindowResponse<tauri::Wry> {
    let Some(state) = app.try_state::<AppState>() else {
        return NewWindowResponse::Deny;
    };
    if state.is_updating.load(Ordering::Acquire)
        || (profile.is_secondary() && !state.secondary_enabled.load(Ordering::Acquire))
    {
        return NewWindowResponse::Deny;
    }

    let Some(label) = state
        .profile(profile)
        .try_allocate_call_window(profile, |active| app.get_webview_window(active).is_some())
    else {
        eprintln!(
            "DuskBox: call window cap ({MAX_CALL_WINDOWS_PER_PROFILE}) reached for {profile:?}; denying popup"
        );
        return NewWindowResponse::Deny;
    };

    let Ok(blank_url) = Url::parse("about:blank") else {
        state.profile(profile).release_call_window(&label);
        return NewWindowResponse::Deny;
    };

    let nav_handle = app.clone();
    let nested_handle = app.clone();

    let target_monitor = app
        .get_webview_window(profile.window_label())
        .and_then(|window| window.current_monitor().ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let work_area = target_monitor.as_ref().and_then(monitor_logical_work_area);
    let requested_size = features.size().map(|size| (size.width, size.height));
    let (clamped_width, clamped_height) = clamp_call_popup_size(requested_size, work_area);
    let had_requested_position = features.position().is_some();

    let mut builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(blank_url))
        .title(profile.call_window_title())
        .inner_size(1024.0, 720.0)
        .min_inner_size(480.0, 360.0)
        .center()
        .prevent_overflow()
        .disable_drag_drop_handler()
        .window_features(features)
        .inner_size(clamped_width, clamped_height)
        .on_navigation(move |url| handle_call_window_navigation(&nav_handle, url))
        .on_new_window(move |url, _features| handle_call_nested_new_window(&nested_handle, &url));

    if let Some(area) = work_area {
        builder = builder.position(area.left + area.width / 2.0, area.top + area.height / 2.0);
    } else if had_requested_position {
        builder = builder.position(0.0, 0.0);
    }

    if profile.is_secondary() {
        match Image::from_bytes(tray::SECONDARY_WINDOW_ICON_PNG).and_then(|icon| builder.icon(icon))
        {
            Ok(updated) => builder = updated,
            Err(err) => {
                eprintln!("DuskBox: failed to apply Secondary icon to call window {label}: {err}");
                state.profile(profile).release_call_window(&label);
                return NewWindowResponse::Deny;
            }
        }
    }

    match builder.build() {
        Ok(window) => {
            if profile.is_secondary() {
                platform_win::apply_secondary_window_tint(&window);
            }
            platform_win::install_permission_handler(&window, profile, false);
            NewWindowResponse::Create { window }
        }
        Err(err) => {
            eprintln!("DuskBox: failed to create call window {label}: {err}");
            state.profile(profile).release_call_window(&label);
            NewWindowResponse::Deny
        }
    }
}

/// Handles profile `on_new_window` without ever allowing unmanaged WebView2 popups, spawning
/// managed `call-*` windows for Meta call popups and confining all other actions strictly to
/// `profile`.
fn handle_profile_new_window(
    app: &AppHandle,
    profile: ProfileId,
    url: &Url,
    features: NewWindowFeatures,
) -> NewWindowResponse<tauri::Wry> {
    match plan_profile_new_window_effect(profile, url) {
        NewWindowEffect::CreateCallWindow {
            profile: target_profile,
        } => spawn_call_popup_window(app, target_profile, features),
        NewWindowEffect::NavigateProfile {
            profile: target_profile,
            url: allowed_url,
        } => {
            if let Some(window) = app.get_webview_window(target_profile.window_label())
                && let Err(err) = window.navigate(allowed_url.clone())
            {
                eprintln!(
                    "DuskBox: failed to navigate {target_profile:?} window ({}://{}): {err}",
                    allowed_url.scheme(),
                    allowed_url.host_str().unwrap_or("<none>")
                );
            }
            NewWindowResponse::Deny
        }
        NewWindowEffect::RedirectToMessages(target_profile) => {
            tray::redirect_to_facebook_messages(app, target_profile);
            NewWindowResponse::Deny
        }
        NewWindowEffect::OpenExternal(target) => {
            open_external_url(app, &target);
            NewWindowResponse::Deny
        }
        NewWindowEffect::Block => NewWindowResponse::Deny,
    }
}

/// Builds and initializes a DuskBox WebView2 window for `profile` with isolated storage,
/// fail-closed navigation, per-profile unread title tracking, and optional Amber/Gold identity.
fn create_profile_window(
    app: &AppHandle,
    profile: ProfileId,
    start_minimized: bool,
    focus_on_show: bool,
) -> tauri::Result<WebviewWindow> {
    let app_local_data_dir = app.path().app_local_data_dir()?;
    let local_data_dir = app.path().local_data_dir()?;
    let webview_data_dir = profile
        .resolve_isolated_data_dir(&app_local_data_dir, &local_data_dir)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;

    if profile.is_secondary() {
        std::fs::create_dir_all(&webview_data_dir)?;
    }

    let start_url = Url::parse(MESSENGER_URL)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidInput, err))?;
    let init_script = build_init_script(profile);

    let nav_handle = app.clone();
    let popup_handle = app.clone();

    let mut builder =
        WebviewWindowBuilder::new(app, profile.window_label(), WebviewUrl::External(start_url))
            .title(profile.window_title())
            .inner_size(1200.0, 820.0)
            .min_inner_size(420.0, 560.0)
            .visible(false)
            .data_directory(webview_data_dir)
            .disable_drag_drop_handler()
            .initialization_script(&init_script)
            .on_navigation(move |url| {
                let allow_fallback = nav_handle.try_state::<AppState>().is_some_and(|s| {
                    consume_offline_fallback_gate(url, &s.profile(profile).allow_offline_fallback)
                });
                let action = nav_gate::decide_navigation_with_fallback(url, allow_fallback);
                handle_navigation_decision(&nav_handle, profile, action)
            })
            .on_new_window(move |url, features| {
                handle_profile_new_window(&popup_handle, profile, &url, features)
            })
            .on_document_title_changed(move |window, title| {
                let unread_count = unread::parse_unread_count(&title).unwrap_or(0);
                tray::set_unread_count(window.app_handle(), profile, unread_count);
            })
            .on_page_load(|window, payload| {
                if matches!(
                    payload.event(),
                    PageLoadEvent::Started | PageLoadEvent::Finished
                ) && payload.url().scheme() == "https"
                    && payload
                        .url()
                        .host_str()
                        .is_some_and(nav_gate::is_allowlisted_host)
                {
                    tray::sync_safe_mode_to_window(&window);
                }
            });

    if profile.is_secondary() {
        let icon = Image::from_bytes(tray::SECONDARY_WINDOW_ICON_PNG)?;
        builder = builder.icon(icon)?;
    }

    let window = builder.build()?;

    if profile.is_secondary() {
        platform_win::apply_secondary_window_tint(&window);
    }

    platform_win::install_offline_navigation_handler(&window, profile);
    platform_win::install_permission_handler(&window, profile, true);

    if start_minimized {
        // Restore size & monitor-checked position while keeping the window hidden.
        // Full state (including maximized) is deferred until the user first opens the window
        // so maximizing on Windows never pops up a hidden window during silent startup.
        if let Err(err) = window.restore_state(StateFlags::SIZE | StateFlags::POSITION) {
            eprintln!("DuskBox: failed to pre-restore window geometry ({profile:?}): {err}");
        }
        if let Some(state) = app.try_state::<AppState>() {
            state
                .profile(profile)
                .pending_state_restore
                .store(true, Ordering::Release);
        }
        tray::schedule_low_memory_mode(app, profile);
    } else {
        if let Err(err) = window.restore_state(tray::window_state_flags()) {
            eprintln!("DuskBox: failed to restore window state ({profile:?}): {err}");
        } else if let Some(state) = app.try_state::<AppState>() {
            state
                .profile(profile)
                .clear_unrestored_popover_cache_guard();
        }
        if let Err(err) = window.show() {
            eprintln!("DuskBox: failed to show window ({profile:?}): {err}");
        }
        if focus_on_show && let Err(err) = window.set_focus() {
            eprintln!("DuskBox: failed to focus window ({profile:?}): {err}");
        }
    }

    Ok(window)
}

/// Enables or disables `profile`'s native Win32 floating bubble at runtime, persisting the
/// preference without wiping saved bubble coordinates.
///
/// Rapid toggles are coalesced and serialized per profile via `BubbleManager::toggle_coordinator`
/// so toggling can never leak threads or leave orphaned HWNDs.
pub fn set_bubble_enabled(app: &AppHandle, profile: ProfileId, enabled: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if !state
        .bubbles()
        .toggle_coordinator(profile)
        .enqueue_toggle(enabled)
    {
        return;
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(state) = app_handle.try_state::<AppState>() else {
            return;
        };
        state
            .bubbles()
            .toggle_coordinator(profile)
            .run_worker(|desired| {
                apply_bubble_enabled(&app_handle, profile, desired);
            });
    });
}

fn sync_bubble_menu_if_idle(state: &AppState, profile: ProfileId, checked: bool) {
    if !state
        .bubbles()
        .toggle_coordinator(profile)
        .has_pending_toggle()
    {
        state.profile(profile).sync_bubble_menu_checked(checked);
    }
}

fn apply_bubble_enabled(app: &AppHandle, profile: ProfileId, enabled: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    if enabled {
        if state.is_updating.load(Ordering::Acquire) {
            sync_bubble_menu_if_idle(&state, profile, state.bubbles().is_running(profile));
            return;
        }
        if profile.is_secondary() && !state.secondary_enabled.load(Ordering::Acquire) {
            state.bubbles().destroy_bubble(ProfileId::Secondary);
            sync_bubble_menu_if_idle(&state, profile, false);
            return;
        }

        let saved_pos = state.config_snapshot().bubble_position(profile);
        let bridge = state.profile(profile).bubble_bridge();
        match state
            .bubbles()
            .ensure_started(app, profile, saved_pos, bridge)
        {
            Ok(()) => {
                // Re-check update and Secondary enable state in case either changed mid-spawn.
                if state.is_updating.load(Ordering::Acquire)
                    || (profile.is_secondary() && !state.secondary_enabled.load(Ordering::Acquire))
                {
                    state.bubbles().destroy_bubble(profile);
                    sync_bubble_menu_if_idle(&state, profile, false);
                    return;
                }
                if let Err(err) =
                    state.update_config(app, |cfg| cfg.set_bubble_enabled(profile, true))
                {
                    eprintln!(
                        "DuskBox: failed to persist bubble_enabled=true ({profile:?}): {err}"
                    );
                }
                sync_bubble_menu_if_idle(&state, profile, true);
            }
            Err(err) => {
                eprintln!("DuskBox: failed to start floating bubble ({profile:?}): {err}");
                sync_bubble_menu_if_idle(&state, profile, false);
            }
        }
    } else {
        // Persist opt-out without wiping saved bubble coordinates.
        if let Err(err) = state.update_config(app, |cfg| cfg.set_bubble_enabled(profile, false)) {
            eprintln!("DuskBox: failed to persist bubble_enabled=false ({profile:?}): {err}");
        }
        state.bubbles().destroy_bubble(profile);
        sync_bubble_menu_if_idle(&state, profile, false);
    }
}

/// Updates the `bubble_snap_to_edge` preference in `config.json` and notifies active bubbles.
pub fn set_bubble_snap_to_edge(app: &AppHandle, enabled: bool, snap_target: Option<ProfileId>) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if let Err(err) = state.update_config(app, |cfg| cfg.bubble_snap_to_edge = enabled) {
        eprintln!("DuskBox: failed to persist bubble_snap_to_edge={enabled}: {err}");
    }
    state.sync_snap_to_edge_bridges(enabled);
    state.bubbles().notify_snap_changed(enabled, snap_target);
}

/// Atomically persists a floating bubble's physical `(x, y)` coordinates in `config.json`.
pub fn persist_bubble_position(app: &AppHandle, profile: ProfileId, pos: (i32, i32)) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if let Err(err) = state.update_config(app, |cfg| cfg.set_bubble_position(profile, Some(pos))) {
        eprintln!("DuskBox: failed to persist bubble position ({profile:?}): {err}");
    }
}

/// Enables or disables the isolated Secondary Account at runtime, persisting the preference.
///
/// Coalesces rapid clicks onto a single serialized blocking worker via
/// `AppState::secondary_lifecycle` (avoiding Windows WebView2 deadlocks from synchronous tray
/// callbacks and guaranteeing convergence on the latest desired state). Disabling waits for
/// `WindowEvent::Destroyed` on `"secondary"` with a bounded timeout before any subsequent enable
/// can run, while preserving `%LOCALAPPDATA%\DuskBox\profile-secondary`.
pub fn set_secondary_enabled(app: &AppHandle, enabled: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    if !state.secondary_lifecycle().enqueue_toggle(enabled) {
        return;
    }

    let app_handle = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(state) = app_handle.try_state::<AppState>() else {
            return;
        };
        state.secondary_lifecycle().run_worker(|desired| {
            apply_secondary_enabled(app_handle.clone(), desired);
        });
    });
}

fn sync_secondary_menu_if_idle(state: &AppState, checked: bool) {
    if !state.secondary_lifecycle().has_pending_toggle() {
        state.sync_secondary_menu_checked(checked);
    }
}

/// Destroys the Secondary window (if present) and waits up to [`tray::SECONDARY_DESTROY_TIMEOUT`]
/// for `WindowEvent::Destroyed` and Tauri window-map removal so a subsequent enable cannot race
/// against a dying window.
fn destroy_secondary_window_and_wait(app_handle: &AppHandle) -> bool {
    let before_gen = app_handle
        .try_state::<AppState>()
        .map(|s| s.secondary_lifecycle().begin_teardown());

    let Some(window) = app_handle.get_webview_window(SECONDARY_WINDOW_LABEL) else {
        if let Some(s) = app_handle.try_state::<AppState>() {
            s.secondary_lifecycle().clear_teardown_pending();
        }
        return true;
    };

    if let Err(err) = window.destroy() {
        eprintln!("DuskBox: failed to destroy Secondary window: {err}");
        let gone = app_handle
            .get_webview_window(SECONDARY_WINDOW_LABEL)
            .is_none();
        if gone && let Some(s) = app_handle.try_state::<AppState>() {
            s.secondary_lifecycle().clear_teardown_pending();
        }
        return gone;
    }

    let Some(before_gen) = before_gen else {
        return app_handle
            .get_webview_window(SECONDARY_WINDOW_LABEL)
            .is_none();
    };
    let Some(state) = app_handle.try_state::<AppState>() else {
        return false;
    };

    let completed = state.secondary_lifecycle().wait_for_teardown(
        before_gen,
        tray::SECONDARY_DESTROY_TIMEOUT,
        || {
            app_handle
                .get_webview_window(SECONDARY_WINDOW_LABEL)
                .is_some()
        },
    );
    if !completed {
        eprintln!(
            "DuskBox: timed out waiting {:?} for Secondary window teardown",
            tray::SECONDARY_DESTROY_TIMEOUT
        );
    }
    completed
}

fn apply_secondary_enabled(app_handle: AppHandle, enabled: bool) {
    let state = app_handle.try_state::<AppState>();

    if enabled {
        if state
            .as_ref()
            .is_some_and(|s| s.is_updating.load(Ordering::Acquire))
        {
            if let Some(s) = state.as_ref() {
                sync_secondary_menu_if_idle(s, s.secondary_enabled.load(Ordering::Acquire));
            }
            return;
        }

        // If a prior disable hit the teardown timeout, never attach a live Secondary tray icon
        // to a dying window that has not yet finished destroying.
        if state
            .as_ref()
            .is_some_and(|s| s.secondary_lifecycle().is_teardown_pending())
        {
            if app_handle
                .get_webview_window(SECONDARY_WINDOW_LABEL)
                .is_some()
            {
                eprintln!(
                    "DuskBox: Secondary window teardown still pending; aborting enable to prevent orphaned tray"
                );
                tray::remove_secondary_tray(&app_handle);
                if let Some(s) = state.as_ref() {
                    s.secondary_enabled.store(false, Ordering::Release);
                    s.profile(ProfileId::Secondary).reset_runtime();
                    sync_secondary_menu_if_idle(s, false);
                }
                return;
            }
            if let Some(s) = state.as_ref() {
                s.secondary_lifecycle().clear_teardown_pending();
            }
        }

        // Ensure the Secondary window is live BEFORE creating the Secondary tray icon so a live
        // tray icon can never be attached to a missing or failed window.
        let mut created_window = false;
        if app_handle
            .get_webview_window(SECONDARY_WINDOW_LABEL)
            .is_none()
        {
            if let Some(s) = state.as_ref() {
                s.profile(ProfileId::Secondary).reset_runtime();
            }

            if let Err(err) = create_profile_window(&app_handle, ProfileId::Secondary, false, true)
            {
                eprintln!("DuskBox: failed to create Secondary window: {err}");
                tray::remove_secondary_tray(&app_handle);
                if let Some(s) = state.as_ref() {
                    s.secondary_enabled.store(false, Ordering::Release);
                    s.profile(ProfileId::Secondary).reset_runtime();
                    sync_secondary_menu_if_idle(s, false);
                }
                return;
            }
            created_window = true;
        }

        if let Err(err) = tray::setup_secondary_tray(&app_handle) {
            eprintln!("DuskBox: failed to create Secondary tray icon: {err}");
            tray::remove_secondary_tray(&app_handle);
            if created_window {
                let _ = destroy_secondary_window_and_wait(&app_handle);
            }
            if let Some(s) = state.as_ref() {
                s.secondary_enabled.store(false, Ordering::Release);
                s.profile(ProfileId::Secondary).reset_runtime();
                sync_secondary_menu_if_idle(s, false);
            }
            return;
        }

        // Re-verify the window survived tray setup so an external destroy cannot orphan the tray.
        if app_handle
            .get_webview_window(SECONDARY_WINDOW_LABEL)
            .is_none()
        {
            tray::remove_secondary_tray(&app_handle);
            if let Some(s) = state.as_ref() {
                s.secondary_enabled.store(false, Ordering::Release);
                s.profile(ProfileId::Secondary).reset_runtime();
                sync_secondary_menu_if_idle(s, false);
            }
            return;
        }

        if !created_window {
            tray::show_and_focus_profile(&app_handle, ProfileId::Secondary);
        }

        if let Some(s) = state.as_ref() {
            if let Err(err) = s.update_config(&app_handle, |cfg| cfg.secondary_enabled = true) {
                eprintln!("DuskBox: failed to persist secondary_enabled=true: {err}");
            }
            s.secondary_enabled.store(true, Ordering::Release);
            sync_secondary_menu_if_idle(s, true);

            let cfg = s.config_snapshot();
            if should_boot_bubble(&cfg, ProfileId::Secondary) {
                let bridge = s.profile(ProfileId::Secondary).bubble_bridge();
                if let Err(err) = s.bubbles().ensure_started(
                    &app_handle,
                    ProfileId::Secondary,
                    cfg.bubble_position(ProfileId::Secondary),
                    bridge,
                ) {
                    eprintln!("DuskBox: failed to restore Secondary floating bubble: {err}");
                    s.profile(ProfileId::Secondary)
                        .sync_bubble_menu_checked(false);
                }
            }
        }
    } else {
        // Restore Secondary's normal desktop bounds (while keeping it hidden) BEFORE calling
        // `window.destroy()` so `tauri-plugin-window-state`'s in-memory cache never retains
        // `420x620` compact popover bounds and overwrites `.window-state.json` on a later save.
        let restored_hidden =
            tray::restore_hidden_normal_geometry_before_destroy(&app_handle, ProfileId::Secondary);
        if restored_hidden.is_none_or(|snap| !snap.maximized) {
            tray::save_window_state_safely(&app_handle);
        }
        tray::cancel_low_memory_timer(&app_handle, ProfileId::Secondary);

        if let Some(s) = state.as_ref() {
            s.secondary_enabled.store(false, Ordering::Release);
            // Preserve Secondary's saved bubble position and profile directory on disable.
            if let Err(err) = s.update_config(&app_handle, |cfg| cfg.secondary_enabled = false) {
                eprintln!("DuskBox: failed to persist secondary_enabled=false: {err}");
            }
            s.bubbles().destroy_bubble(ProfileId::Secondary);
        }

        // Remove the Secondary tray icon and destroy any active Secondary call windows first so
        // no clicks can target a tearing-down window and no hidden WebView2 keeps mic/cam open,
        // then destroy the Secondary profile window and wait (bounded) for `WindowEvent::Destroyed`.
        tray::destroy_call_windows_for_profile(&app_handle, ProfileId::Secondary);
        tray::remove_secondary_tray(&app_handle);
        let _ = destroy_secondary_window_and_wait(&app_handle);
        tray::destroy_call_windows_for_profile(&app_handle, ProfileId::Secondary);
        tray::remove_secondary_tray(&app_handle);

        // Reset transient runtime state AFTER window teardown and tray removal so late
        // title/navigation callbacks cannot leave stale unread counts or an armed fallback flag.
        if let Some(s) = state.as_ref() {
            s.bubbles().destroy_bubble(ProfileId::Secondary);
            s.secondary_enabled.store(false, Ordering::Release);
            s.profile(ProfileId::Secondary).reset_runtime();
            sync_secondary_menu_if_idle(s, false);
        }
    }
}

/// Handles `WindowEvent::Destroyed` for `"secondary"`, waking any bounded teardown wait and
/// guaranteeing that a live Secondary tray icon or floating bubble can never remain attached to
/// a destroyed window.
fn handle_secondary_window_destroyed(app: &AppHandle) {
    tray::destroy_call_windows_for_profile(app, ProfileId::Secondary);
    tray::remove_secondary_tray(app);

    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    state.bubbles().destroy_bubble(ProfileId::Secondary);

    let was_expected_teardown = state.secondary_lifecycle().notify_window_destroyed();
    if !was_expected_teardown && !state.is_updating.load(Ordering::Acquire) {
        if state
            .profile(ProfileId::Secondary)
            .blocks_window_state_save()
        {
            state
                .profile(ProfileId::Secondary)
                .mark_unrestored_popover_cache_guard();
        }
        state.secondary_enabled.store(false, Ordering::Release);
        state.profile(ProfileId::Secondary).reset_runtime();
        sync_secondary_menu_if_idle(&state, false);
    }
}

/// Launches the DuskBox desktop application.
pub fn run() {
    let builder = tauri::Builder::default()
        // Register single-instance plugin FIRST so second launches cleanly focus Primary.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !has_minimized_arg(&args) {
                tray::show_and_focus_profile(app, ProfileId::Primary);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(tray::window_state_flags())
                .skip_initial_state(PRIMARY_WINDOW_LABEL)
                .skip_initial_state(SECONDARY_WINDOW_LABEL)
                .with_denylist(&[updater::UPDATER_WINDOW_LABEL])
                .with_filter(should_track_window_state)
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            updater::updater_get_state,
            updater::updater_check_now,
            updater::updater_download_and_install,
            updater::updater_close,
        ])
        .setup(|app| {
            let start_minimized = has_minimized_arg(std::env::args());
            let app_handle = app.handle().clone();
            let app_config = config::load_app_config(&app_handle);
            let boot_secondary = should_boot_secondary(&app_config);
            let boot_primary_bubble = should_boot_bubble(&app_config, ProfileId::Primary);

            app.manage(AppState::from_config(app_config));
            app.manage(updater::UpdaterManager::new(
                &app.package_info().version.to_string(),
            ));

            tray::setup_primary_tray(&app_handle, boot_secondary, boot_primary_bubble)?;

            // Zero idle cost when disabled: never create Secondary window, tray, or bubble unless enabled.
            if boot_secondary {
                let secondary_result = {
                    create_profile_window(&app_handle, ProfileId::Secondary, start_minimized, false)
                        .and_then(|_| tray::setup_secondary_tray(&app_handle))
                };
                if let Err(err) = secondary_result {
                    eprintln!("DuskBox: failed to initialize Secondary account on startup: {err}");
                    tray::remove_secondary_tray(&app_handle);
                    if let Some(window) = app_handle.get_webview_window(SECONDARY_WINDOW_LABEL) {
                        let _ = window.destroy();
                    }
                    if let Some(state) = app.try_state::<AppState>() {
                        state.bubbles().destroy_bubble(ProfileId::Secondary);
                        state.secondary_enabled.store(false, Ordering::Release);
                        state.profile(ProfileId::Secondary).reset_runtime();
                        state.sync_secondary_menu_checked(false);
                    }
                } else if should_boot_bubble(&app_config, ProfileId::Secondary)
                    && let Some(state) = app.try_state::<AppState>()
                {
                    let bridge = state.profile(ProfileId::Secondary).bubble_bridge();
                    if let Err(err) = state.bubbles().ensure_started(
                        &app_handle,
                        ProfileId::Secondary,
                        app_config.bubble_position(ProfileId::Secondary),
                        bridge,
                    ) {
                        eprintln!(
                            "DuskBox: failed to start Secondary floating bubble on boot: {err}"
                        );
                        state
                            .profile(ProfileId::Secondary)
                            .sync_bubble_menu_checked(false);
                    }
                }
            }

            create_profile_window(
                &app_handle,
                ProfileId::Primary,
                start_minimized,
                !start_minimized,
            )?;

            if boot_primary_bubble && let Some(state) = app.try_state::<AppState>() {
                let bridge = state.profile(ProfileId::Primary).bubble_bridge();
                if let Err(err) = state.bubbles().ensure_started(
                    &app_handle,
                    ProfileId::Primary,
                    app_config.bubble_position(ProfileId::Primary),
                    bridge,
                ) {
                    eprintln!("DuskBox: failed to start Primary floating bubble on boot: {err}");
                    state
                        .profile(ProfileId::Primary)
                        .sync_bubble_menu_checked(false);
                }
            }

            updater::schedule_startup_check(&app_handle);

            Ok(())
        })
        .on_window_event(|window, event| {
            if let Some(call_owner) = ProfileId::call_owner_from_window_label(window.label()) {
                if matches!(event, WindowEvent::Destroyed)
                    && let Some(state) = window.try_state::<AppState>()
                {
                    state
                        .profile(call_owner)
                        .release_call_window(window.label());
                }
                return;
            }
            let Some(profile) = ProfileId::from_window_label(window.label()) else {
                return;
            };
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let is_updating = window
                        .try_state::<AppState>()
                        .is_some_and(|state| state.is_updating.load(Ordering::Acquire));
                    if should_intercept_profile_close(is_updating) {
                        api.prevent_close();
                        tray::hide_profile_to_tray(window.app_handle(), profile);
                    }
                }
                WindowEvent::Resized(size) => {
                    let is_minimized = window.is_minimized().unwrap_or(false);
                    if size.width == 0 && size.height == 0 && is_minimized {
                        // Minimizing a compact popover hides it to tray and releases always_on_top.
                        if window
                            .try_state::<AppState>()
                            .is_some_and(|state| state.profile(profile).is_compact_popover())
                        {
                            tray::hide_profile_to_tray(window.app_handle(), profile);
                        }
                    } else if !is_minimized
                        && !window.is_maximized().unwrap_or(false)
                        && let Some(state) = window.try_state::<AppState>()
                    {
                        let prof = state.profile(profile);
                        if !prof.blocks_window_state_save()
                            && !prof.pending_state_restore.load(Ordering::Acquire)
                            && let Ok(pos) = window.outer_position()
                        {
                            prof.record_normal_bounds(pos.x, pos.y, size.width, size.height);
                        }
                    }
                }
                WindowEvent::Moved(pos) => {
                    if !window.is_minimized().unwrap_or(false)
                        && !window.is_maximized().unwrap_or(false)
                        && let Some(state) = window.try_state::<AppState>()
                    {
                        let prof = state.profile(profile);
                        if !prof.blocks_window_state_save()
                            && !prof.pending_state_restore.load(Ordering::Acquire)
                            && let Ok(size) = window.inner_size()
                        {
                            prof.record_normal_bounds(pos.x, pos.y, size.width, size.height);
                        }
                    }
                }
                WindowEvent::ThemeChanged(_) => {
                    tray::refresh_tray_theme(window.app_handle());
                }
                WindowEvent::Destroyed if profile.is_secondary() => {
                    handle_secondary_window_destroyed(window.app_handle());
                }
                _ => {}
            }
        });

    if let Err(err) = builder.run(tauri::generate_context!()) {
        eprintln!("DuskBox failed to start: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimized_arg_detection_matches_only_exact_flag() {
        assert!(has_minimized_arg(["duskbox.exe", "--minimized"]));
        assert!(has_minimized_arg(["--minimized"]));
        assert!(has_minimized_arg(["duskbox.exe", "--other", "--minimized"]));
        assert!(has_minimized_arg([
            r"C:\Program Files\DuskBox\duskbox.exe",
            "--minimized"
        ]));
        assert!(has_minimized_arg([
            r"C:\Users\Jöhn Doe\AppData\Local\DuskBox\duskbox.exe",
            "--minimized"
        ]));

        assert!(!has_minimized_arg::<[&str; 0], &str>([]));
        assert!(!has_minimized_arg(["duskbox.exe"]));
        assert!(!has_minimized_arg([
            r"C:\Program Files\DuskBox\duskbox.exe"
        ]));
        assert!(!has_minimized_arg(["duskbox.exe", "minimized"]));
        assert!(!has_minimized_arg(["duskbox.exe", "--minimized=true"]));
        assert!(!has_minimized_arg(["duskbox.exe", "--MINIMIZED"]));
        assert!(!has_minimized_arg(["duskbox.exe", "--minimized-tray"]));
    }

    #[test]
    fn secondary_boot_policy_enforces_zero_idle_cost_by_default() {
        let default_cfg = AppConfig::default();
        assert!(!should_boot_secondary(&default_cfg));
        assert!(!should_boot_bubble(&default_cfg, ProfileId::Primary));
        assert!(!should_boot_bubble(&default_cfg, ProfileId::Secondary));

        // Secondary bubble must NEVER boot while secondary_enabled is false (even if opted in).
        let sec_disabled_bubble_on = AppConfig {
            secondary_enabled: false,
            primary: config::ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: None,
                ..config::ProfileBubbleConfig::default()
            },
            secondary: config::ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: Some((1800, 420)),
                ..config::ProfileBubbleConfig::default()
            },
            ..AppConfig::default()
        };
        assert!(!should_boot_secondary(&sec_disabled_bubble_on));
        assert!(should_boot_bubble(
            &sec_disabled_bubble_on,
            ProfileId::Primary
        ));
        assert!(!should_boot_bubble(
            &sec_disabled_bubble_on,
            ProfileId::Secondary
        ));

        let both_on = AppConfig {
            secondary_enabled: true,
            ..sec_disabled_bubble_on
        };
        assert!(should_boot_secondary(&both_on));
        assert!(should_boot_bubble(&both_on, ProfileId::Primary));
        assert!(should_boot_bubble(&both_on, ProfileId::Secondary));
    }

    #[test]
    fn new_window_never_spawns_unmanaged_popup_and_isolates_routing_per_profile() {
        let allowed = Url::parse("https://www.messenger.com/t/12345")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));
        let external = Url::parse("https://example.com/doc")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));

        for profile in ProfileId::ALL {
            assert_eq!(
                plan_new_window_effect(profile, &allowed, NavAction::Allow),
                NewWindowEffect::NavigateProfile {
                    profile,
                    url: allowed.clone()
                }
            );
            assert_eq!(
                plan_new_window_effect(profile, &allowed, NavAction::RedirectToMessages),
                NewWindowEffect::RedirectToMessages(profile)
            );
            assert_eq!(
                plan_new_window_effect(
                    profile,
                    &external,
                    NavAction::OpenExternal(external.clone())
                ),
                NewWindowEffect::OpenExternal(external.clone())
            );
            assert_eq!(
                plan_new_window_effect(profile, &allowed, NavAction::Block),
                NewWindowEffect::Block
            );
        }

        // Cross-profile isolation check: Primary allow never routes to Secondary and vice versa.
        assert_ne!(
            plan_new_window_effect(ProfileId::Primary, &allowed, NavAction::Allow),
            plan_new_window_effect(ProfileId::Secondary, &allowed, NavAction::Allow)
        );
        assert_ne!(
            plan_new_window_effect(ProfileId::Primary, &allowed, NavAction::RedirectToMessages),
            plan_new_window_effect(
                ProfileId::Secondary,
                &allowed,
                NavAction::RedirectToMessages
            )
        );

        // Compile-time source invariant: production code in `lib.rs` must never use unmanaged Allow.
        let prod_source = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let forbidden = ["NewWindowResponse", "::", "Allow"].concat();
        assert!(
            !prod_source.contains(&forbidden),
            "production code in lib.rs must never return unmanaged popup Allow"
        );
    }

    #[test]
    fn init_script_embeds_focus_css_and_scopes_amber_accent_strictly_to_secondary() {
        let primary_script = build_init_script(ProfileId::Primary);
        let secondary_script = build_init_script(ProfileId::Secondary);

        for script in [&primary_script, &secondary_script] {
            let first_line = script.lines().next().unwrap_or("");
            assert!(
                first_line.contains("window.top !== window.self"),
                "line 1 must enforce top-frame guard, got: {first_line:?}"
            );
            assert!(
                !script.contains(FOCUS_CSS_PLACEHOLDER),
                "focus CSS placeholder must be substituted"
            );
            assert!(
                !script.contains(PROFILE_ACCENT_CSS_PLACEHOLDER),
                "profile accent CSS placeholder must be substituted"
            );
            assert!(
                script.contains("div[role=\\\"banner\\\"]"),
                "embedded CSS must include WAI-ARIA banner selector"
            );
        }

        // Primary must NOT receive the Amber/Gold 3px accent strip; Secondary MUST receive it.
        assert!(
            !primary_script.contains("#F59E0B"),
            "Primary init script must not inject Secondary's Amber/Gold top accent strip"
        );
        assert!(
            secondary_script.contains("#F59E0B")
                && secondary_script.contains("height: 3px")
                && secondary_script.contains("pointer-events: none"),
            "Secondary init script must inject the CSS-only 3px #F59E0B top accent strip"
        );

        // Security invariant: exact HTTPS allowlist origin check MUST run before accent CSS
        // injection so local offline fallback (`http://tauri.localhost/`) or unintended origins
        // are never mutated.
        let origin_guard_idx = secondary_script
            .find("if (!isAllowlistedHttpsOrigin) return;")
            .unwrap_or_else(|| panic!("init.js must enforce HTTPS allowlist origin lock"));
        let accent_inject_idx = secondary_script
            .find("duskbox-profile-accent-css")
            .unwrap_or_else(|| panic!("init.js must define profile accent style ID"));
        assert!(
            origin_guard_idx < accent_inject_idx,
            "HTTPS allowlist origin lock must execute before Secondary accent CSS injection"
        );
    }

    #[test]
    fn focus_css_origin_split_keeps_messenger_chrome_untouched() {
        const SPLIT_MARKER: &str = "/* === DUSKBOX_FACEBOOK_FALLBACK_ONLY === */";
        let mut parts = FOCUS_CSS.split(SPLIT_MARKER);
        let messenger_only = parts.next().unwrap_or("");
        let facebook_only = parts.next().unwrap_or("");

        assert!(
            messenger_only.contains("html#facebook"),
            "Messenger scrollbar CSS must include high-specificity html#facebook selector"
        );
        assert!(
            messenger_only.contains("body > div[id^=\"mount_0_0\"]"),
            "Messenger scrollbar CSS must target top mount container"
        );
        assert!(
            messenger_only.contains("::-webkit-scrollbar"),
            "Messenger scrollbar CSS must suppress WebKit/Chromium scrollbar"
        );
        assert!(
            !messenger_only.contains("div[role=\"banner\"]"),
            "Messenger CSS must NOT hide any banner or UI chrome"
        );
        assert!(
            facebook_only.contains("div[role=\"banner\"]"),
            "Facebook fallback CSS must hide global banner"
        );
        assert!(
            facebook_only.contains("--header-height: 0px"),
            "Facebook fallback CSS must reclaim 56px header height"
        );
    }

    #[test]
    fn js_string_encoder_escapes_special_characters() {
        let encoded = encode_js_string_literal("a\"b\\c\n<script>\u{2028}");
        assert_eq!(encoded, "\"a\\\"b\\\\c\\n\\u003cscript\\u003e\\u2028\"");
    }

    #[test]
    fn offline_fallback_gate_is_one_shot_and_isolated_per_profile() {
        let fallback_url = Url::parse(nav_gate::OFFLINE_FALLBACK_URL)
            .unwrap_or_else(|err| panic!("offline fallback URL must parse: {err}"));
        let spoofed_https = Url::parse("https://tauri.localhost/")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));
        let external_url = Url::parse("https://example.com/")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));

        let state = AppState::default();

        // Unarmed gates fail closed for both profiles.
        for profile in ProfileId::ALL {
            assert!(!consume_offline_fallback_gate(
                &fallback_url,
                &state.profile(profile).allow_offline_fallback
            ));
        }
        assert_eq!(
            nav_gate::decide_navigation_with_fallback(&fallback_url, false),
            NavAction::Block
        );

        // Arming Secondary does NOT unlock Primary, and rejects spoofed/external URLs.
        state
            .profile(ProfileId::Secondary)
            .allow_offline_fallback
            .store(true, Ordering::Release);
        assert!(!consume_offline_fallback_gate(
            &fallback_url,
            &state.profile(ProfileId::Primary).allow_offline_fallback
        ));
        assert!(!consume_offline_fallback_gate(
            &spoofed_https,
            &state.profile(ProfileId::Secondary).allow_offline_fallback
        ));
        assert!(!consume_offline_fallback_gate(
            &external_url,
            &state.profile(ProfileId::Secondary).allow_offline_fallback
        ));
        assert!(consume_offline_fallback_gate(
            &fallback_url,
            &state.profile(ProfileId::Secondary).allow_offline_fallback
        ));
        assert!(
            !state
                .profile(ProfileId::Secondary)
                .allow_offline_fallback
                .load(Ordering::Acquire)
        );
        assert!(
            !consume_offline_fallback_gate(
                &fallback_url,
                &state.profile(ProfileId::Secondary).allow_offline_fallback
            ),
            "second navigation to local fallback must fail closed without re-arming"
        );
    }

    #[test]
    fn offline_fallback_html_is_zero_js_and_retries_primary_messenger() {
        let html = include_str!("../../ui/index.html");
        let lower = html.to_ascii_lowercase();

        assert!(
            !lower.contains("<script"),
            "ui/index.html must contain zero JavaScript"
        );
        assert!(
            !html.contains("__TAURI__") && !html.contains("invoke("),
            "ui/index.html must contain zero Tauri IPC references"
        );
        assert!(
            html.contains(&format!("href=\"{MESSENGER_URL}\"")),
            "ui/index.html Retry button must link directly to MESSENGER_URL"
        );

        // Offline page title must never trigger a false unread indicator in either tray.
        let title_start = lower
            .find("<title>")
            .unwrap_or_else(|| panic!("ui/index.html must define a <title>"))
            + "<title>".len();
        let title_end = lower[title_start..]
            .find("</title>")
            .unwrap_or_else(|| panic!("ui/index.html <title> must be closed"))
            + title_start;
        let title = &html[title_start..title_end];
        assert!(
            !unread::has_unread(title),
            "offline page title {title:?} must not trigger unread indicator"
        );
    }

    #[test]
    fn init_js_excludes_link_shims_and_local_fallback_from_allowlist() {
        for forbidden_host in [
            "tauri.localhost",
            "l.messenger.com",
            "l.facebook.com",
            "lm.facebook.com",
        ] {
            assert!(
                !INIT_JS_TEMPLATE.contains(forbidden_host),
                "init.js must never allowlist {forbidden_host} so clicks route through Rust nav_gate"
            );
        }
    }

    #[test]
    fn close_interception_yields_during_active_update_install() {
        assert!(should_intercept_profile_close(false));
        assert!(!should_intercept_profile_close(true));
        assert!(!AppState::default().is_updating.load(Ordering::Acquire));
    }

    #[test]
    fn capabilities_strictly_isolate_profile_and_updater_windows() {
        let default_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json"))
                .unwrap_or_else(|err| panic!("default capability must parse: {err}"));
        assert_eq!(
            default_cap["windows"],
            serde_json::json!(["main", "secondary"])
        );
        assert_eq!(default_cap["permissions"], serde_json::json!([]));
        assert!(default_cap.get("remote").is_none());

        let updater_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/updater.json"))
                .unwrap_or_else(|err| panic!("updater capability must parse: {err}"));
        assert_eq!(updater_cap["windows"], serde_json::json!(["updater"]));
        assert!(updater_cap.get("remote").is_none());
        let perms = updater_cap["permissions"]
            .as_array()
            .unwrap_or_else(|| panic!("updater permissions must be an array"));
        assert!(
            !perms.iter().any(|p| p.as_str() == Some("updater:default")),
            "updater JS plugin permission must stay disabled; Rust drives updater exclusively"
        );
    }

    #[test]
    fn updater_modal_assets_enforce_security_and_accessibility_invariants() {
        let html = include_str!("../../ui/updater.html");
        let js = include_str!("../../ui/updater.js");

        assert!(
            html.contains(r#"<script src="./updater.js" defer></script>"#),
            "updater.html must load local ./updater.js externally under script-src 'self'"
        );
        assert!(
            html.contains("<progress"),
            "updater.html must use native semantic <progress> elements"
        );
        assert!(
            !js.contains("innerHTML"),
            "updater.js must use textContent exclusively to avoid XSS in release notes"
        );
        assert!(
            !js.contains("window.__TAURI__.") && !js.contains("window.__TAURI__["),
            "updater.js must work with withGlobalTauri: false"
        );
        assert!(
            js.contains(r#"event.key === "Escape""#) && js.contains(r#"event.key === "Enter""#),
            "updater.js must support both Escape and Enter keyboard accessibility"
        );
        assert!(
            html.contains("overflow-y: auto") && html.contains("max-height: 100%"),
            "updater.html must constrain and scroll long release notes inside the 400x240 modal"
        );
    }

    #[test]
    fn window_state_and_boot_config_prevent_disabled_secondary_from_auto_showing() {
        // 1. Static tauri.conf.json must declare zero windows so Tauri never auto-spawns Account 2.
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .unwrap_or_else(|err| panic!("tauri.conf.json must parse: {err}"));
        assert_eq!(conf["app"]["windows"], serde_json::json!([]));

        // 2. Production lib.rs must skip initial auto-restore for BOTH profile windows, exclude
        //    VISIBLE via tray::window_state_flags(), denylist updater, and build hidden first.
        let prod_source = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod_source.contains(".with_state_flags(tray::window_state_flags())"),
            "window-state plugin must use DuskBox's VISIBLE-free StateFlags"
        );
        assert!(
            prod_source.contains(".skip_initial_state(PRIMARY_WINDOW_LABEL)")
                && prod_source.contains(".skip_initial_state(SECONDARY_WINDOW_LABEL)"),
            "window-state plugin must skip initial auto-restore for both main and secondary"
        );
        assert!(
            prod_source.contains(".with_denylist(&[updater::UPDATER_WINDOW_LABEL])"),
            "window-state plugin must denylist the updater modal"
        );
        assert!(
            prod_source.contains(".visible(false)"),
            "profile windows must be constructed hidden before selective restore/show"
        );

        // 3. Booting Secondary must stay gated strictly behind `if boot_secondary` and never steal
        //    foreground focus from Primary on boot (`focus_on_show = false`).
        assert!(
            prod_source.contains("if boot_secondary {")
                && prod_source.contains(
                    "create_profile_window(&app_handle, ProfileId::Secondary, start_minimized, false)"
                ),
            "Secondary boot must remain strictly gated by boot_secondary with focus_on_show=false"
        );
    }

    #[test]
    fn single_instance_plugin_is_registered_first_and_focuses_primary_unless_minimized() {
        let prod_source = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");

        let single_idx = prod_source
            .find(".plugin(tauri_plugin_single_instance::init(")
            .unwrap_or_else(|| panic!("single-instance plugin must be registered in run()"));
        let opener_idx = prod_source
            .find(".plugin(tauri_plugin_opener::init())")
            .unwrap_or_else(|| panic!("opener plugin must be registered in run()"));
        let window_state_idx = prod_source
            .find("tauri_plugin_window_state::Builder::new()")
            .unwrap_or_else(|| panic!("window-state plugin must be registered in run()"));
        let updater_idx = prod_source
            .find("tauri_plugin_updater::Builder::new()")
            .unwrap_or_else(|| panic!("updater plugin must be registered in run()"));

        assert!(
            single_idx < opener_idx && single_idx < window_state_idx && single_idx < updater_idx,
            "single-instance plugin must be registered FIRST before all other plugins"
        );

        let callback_window = &prod_source[single_idx..opener_idx];
        assert!(
            callback_window.contains("if !has_minimized_arg(&args)")
                && callback_window
                    .contains("tray::show_and_focus_profile(app, ProfileId::Primary)"),
            "single-instance relaunch must focus Primary (never toggle-hide or reveal Secondary)"
        );
        assert!(
            !callback_window.contains("ProfileId::Secondary")
                && !callback_window.contains("toggle_profile_visibility"),
            "single-instance callback must never touch Secondary or toggle Primary hidden"
        );
    }

    #[test]
    fn secondary_disable_lifecycle_preserves_profile_storage_and_cleans_up_runtime() {
        // Production code across lib.rs, tray.rs, profile.rs, bubble.rs, and bubble_win.rs must never delete profile directories.
        for (name, source) in [
            ("lib.rs", include_str!("lib.rs")),
            ("tray.rs", include_str!("tray.rs")),
            ("profile.rs", include_str!("profile.rs")),
            ("bubble.rs", include_str!("bubble.rs")),
            ("bubble_win.rs", include_str!("bubble_win.rs")),
        ] {
            let prod_source = source.split("#[cfg(test)]").next().unwrap_or("");
            assert!(
                !prod_source.contains("remove_dir"),
                "production code in {name} must never delete saved profile directories"
            );
        }

        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod_lib.contains("window.destroy()")
                && prod_lib.contains("tray::restore_hidden_normal_geometry_before_destroy(")
                && prod_lib.contains(
                    "tray::destroy_call_windows_for_profile(&app_handle, ProfileId::Secondary)"
                )
                && prod_lib.contains("tray::remove_secondary_tray(&app_handle)")
                && prod_lib.contains("s.bubbles().destroy_bubble(ProfileId::Secondary)")
                && prod_lib
                    .contains("tray::cancel_low_memory_timer(&app_handle, ProfileId::Secondary)")
                && prod_lib.contains("s.profile(ProfileId::Secondary).reset_runtime()"),
            "disabling Secondary must restore hidden normal geometry before destroy, destroy its call windows, bubble, and window, remove its tray, cancel its timer, and reset runtime state"
        );
    }

    #[test]
    fn release_version_is_synced_across_cargo_tauri_and_updater_ui() {
        let pkg_version = env!("CARGO_PKG_VERSION");
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .unwrap_or_else(|err| panic!("tauri.conf.json must parse: {err}"));
        assert_eq!(conf["version"].as_str(), Some(pkg_version));

        let updater_html = include_str!("../../ui/updater.html");
        let expected_badge = format!(">v{pkg_version}<");
        assert!(
            updater_html.contains(&expected_badge),
            "ui/updater.html fallback badge must contain {expected_badge}"
        );
    }

    #[test]
    fn document_title_updates_never_overwrite_native_profile_window_titles() {
        assert_eq!(ProfileId::Primary.window_title(), "DuskBox");
        assert_eq!(ProfileId::Secondary.window_title(), "DuskBox [2]");

        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod_lib.contains(".title(profile.window_title())"),
            "profile windows must initialize their native title from ProfileId::window_title()"
        );
        assert!(
            !prod_lib.contains(".set_title("),
            "production lib.rs must never overwrite DuskBox / DuskBox [2] native titles on document.title updates"
        );
    }

    #[test]
    fn secondary_lifecycle_uses_serialized_worker_and_bounded_destroyed_wait() {
        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");

        assert!(
            prod_lib.contains("secondary_lifecycle().enqueue_toggle(")
                && prod_lib.contains("secondary_lifecycle().run_worker("),
            "set_secondary_enabled must coalesce and serialize toggles through secondary_lifecycle()"
        );
        assert!(
            !prod_lib.contains("lock_secondary_lifecycle"),
            "unordered per-click lock_secondary_lifecycle must not be used in production lib.rs"
        );
        assert!(
            prod_lib.contains("WindowEvent::Destroyed")
                && prod_lib.contains("handle_secondary_window_destroyed("),
            "on_window_event must handle WindowEvent::Destroyed for Secondary teardown signaling"
        );
        assert!(
            prod_lib.contains("wait_for_teardown(")
                && prod_lib.contains("tray::SECONDARY_DESTROY_TIMEOUT"),
            "disabling Secondary must wait on a bounded teardown signal before releasing lifecycle"
        );
        assert!(
            tray::SECONDARY_DESTROY_TIMEOUT >= std::time::Duration::from_secs(1)
                && tray::SECONDARY_DESTROY_TIMEOUT <= std::time::Duration::from_secs(5),
            "SECONDARY_DESTROY_TIMEOUT must be short and bounded (got {:?})",
            tray::SECONDARY_DESTROY_TIMEOUT
        );
    }

    #[test]
    fn rapid_toggle_bursts_coalesce_and_converge_without_orphaned_tray() {
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        #[derive(Debug, Default)]
        struct SimulatedRuntime {
            window_alive: bool,
            tray_alive: bool,
            secondary_enabled: bool,
            primary_unread: u32,
            transitions: Vec<bool>,
        }

        let state = Arc::new(AppState::with_secondary_enabled(false));
        let runtime = Arc::new(Mutex::new(SimulatedRuntime {
            primary_unread: 7,
            ..SimulatedRuntime::default()
        }));

        let (step1_entered_tx, step1_entered_rx) = mpsc::channel();
        let (step1_release_tx, step1_release_rx) = mpsc::channel();
        let (step2_entered_tx, step2_entered_rx) = mpsc::channel();
        let (step2_release_tx, step2_release_rx) = mpsc::channel();

        // Click 1: Enable (spawns the single serialized worker).
        assert!(state.secondary_lifecycle().enqueue_toggle(true));

        let worker_state = Arc::clone(&state);
        let worker_runtime = Arc::clone(&runtime);
        let worker = std::thread::spawn(move || {
            let mut step = 0usize;
            worker_state.secondary_lifecycle().run_worker(|desired| {
                step += 1;
                if step == 1 {
                    let _ = step1_entered_tx.send(desired);
                    let _ = step1_release_rx.recv_timeout(Duration::from_secs(2));
                } else if step == 2 {
                    let _ = step2_entered_tx.send(desired);
                    let _ = step2_release_rx.recv_timeout(Duration::from_secs(2));
                }

                if desired {
                    let mut rt = worker_runtime
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    assert!(
                        !worker_state.secondary_lifecycle().is_teardown_pending(),
                        "enable must never run while prior teardown is still pending"
                    );
                    rt.window_alive = true;
                    rt.tray_alive = true;
                    rt.secondary_enabled = true;
                    rt.transitions.push(true);
                    worker_state
                        .secondary_enabled
                        .store(true, Ordering::Release);
                    assert!(
                        !rt.tray_alive || rt.window_alive,
                        "live Secondary tray must never attach to a destroyed window"
                    );
                } else {
                    {
                        let mut rt = worker_runtime
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        rt.tray_alive = false;
                    }

                    let before_gen = worker_state.secondary_lifecycle().begin_teardown();
                    let destroy_state = Arc::clone(&worker_state);
                    let destroy_runtime = Arc::clone(&worker_runtime);
                    let destroyer = std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        {
                            let mut rt = destroy_runtime
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            rt.window_alive = false;
                            rt.tray_alive = false;
                        }
                        assert!(
                            destroy_state
                                .secondary_lifecycle()
                                .notify_window_destroyed()
                        );
                    });

                    let torn_down = worker_state.secondary_lifecycle().wait_for_teardown(
                        before_gen,
                        Duration::from_secs(2),
                        || {
                            worker_runtime
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .window_alive
                        },
                    );
                    assert!(
                        torn_down,
                        "disable must await WindowEvent::Destroyed before releasing lifecycle"
                    );
                    assert!(destroyer.join().is_ok());

                    let mut rt = worker_runtime
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    rt.secondary_enabled = false;
                    rt.transitions.push(false);
                    worker_state
                        .secondary_enabled
                        .store(false, Ordering::Release);
                    worker_state.profile(ProfileId::Secondary).reset_runtime();
                    assert!(!rt.window_alive && !rt.tray_alive);
                }
            });
        });

        // Wait until worker is inside Step 1 (Enable), then enqueue Disable.
        assert_eq!(
            step1_entered_rx.recv_timeout(Duration::from_secs(2)),
            Ok(true)
        );
        assert!(!state.secondary_lifecycle().enqueue_toggle(false));
        let _ = step1_release_tx.send(());

        // Wait until worker enters Step 2 (Disable), then rapidly click Enable -> Disable -> Enable.
        // Only the final desired `true` should remain queued and run AFTER Step 2 finishes teardown.
        assert_eq!(
            step2_entered_rx.recv_timeout(Duration::from_secs(2)),
            Ok(false)
        );
        assert!(!state.secondary_lifecycle().enqueue_toggle(true));
        assert!(!state.secondary_lifecycle().enqueue_toggle(false));
        assert!(!state.secondary_lifecycle().enqueue_toggle(true));
        assert!(state.secondary_lifecycle().has_pending_toggle());
        let _ = step2_release_tx.send(());

        assert!(worker.join().is_ok());

        let rt = runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(rt.transitions, vec![true, false, true]);
        assert!(rt.window_alive);
        assert!(rt.tray_alive);
        assert!(rt.secondary_enabled);
        assert!(state.secondary_enabled.load(Ordering::Acquire));
        assert_eq!(rt.primary_unread, 7, "Primary state must remain untouched");
        assert!(!state.secondary_lifecycle().has_pending_toggle());
        assert!(!state.secondary_lifecycle().is_teardown_pending());
    }

    #[test]
    fn profile_new_window_routes_call_popups_separately_from_chat_and_external_links() {
        for profile in ProfileId::ALL {
            for call_raw in [
                "about:blank",
                "https://www.messenger.com/groupcall/ROOM:123",
                "https://messenger.com/videocall/456",
                "https://www.facebook.com/call/789",
                "https://web.facebook.com/msgr_call/abc",
                "https://m.facebook.com/groupcall/def",
            ] {
                let url = Url::parse(call_raw)
                    .unwrap_or_else(|err| panic!("call URL must parse ({call_raw}): {err}"));
                assert_eq!(
                    plan_profile_new_window_effect(profile, &url),
                    NewWindowEffect::CreateCallWindow { profile },
                    "expected managed call popup for {call_raw} on {profile:?}"
                );
            }

            let chat_url = Url::parse("https://www.messenger.com/t/12345")
                .unwrap_or_else(|err| panic!("chat URL must parse: {err}"));
            assert_eq!(
                plan_profile_new_window_effect(profile, &chat_url),
                NewWindowEffect::NavigateProfile {
                    profile,
                    url: chat_url
                }
            );

            let distraction = Url::parse("https://www.facebook.com/watch/?v=123")
                .unwrap_or_else(|err| panic!("distraction URL must parse: {err}"));
            assert_eq!(
                plan_profile_new_window_effect(profile, &distraction),
                NewWindowEffect::RedirectToMessages(profile)
            );

            let external = Url::parse("https://example.com/article")
                .unwrap_or_else(|err| panic!("external URL must parse: {err}"));
            assert_eq!(
                plan_profile_new_window_effect(profile, &external),
                NewWindowEffect::OpenExternal(external)
            );

            for blocked_raw in [
                "javascript:alert(1)",
                "http://tauri.localhost/",
                "about:srcdoc",
                "http://www.messenger.com/groupcall/ROOM:1",
            ] {
                let url = Url::parse(blocked_raw)
                    .unwrap_or_else(|err| panic!("blocked URL must parse: {err}"));
                assert_eq!(
                    plan_profile_new_window_effect(profile, &url),
                    NewWindowEffect::Block,
                    "expected Block for {blocked_raw} on {profile:?}"
                );
            }
        }

        // Cross-profile isolation: Primary call popups never create Secondary call windows.
        let blank = Url::parse("about:blank").unwrap_or_else(|err| panic!("{err}"));
        assert_ne!(
            plan_profile_new_window_effect(ProfileId::Primary, &blank),
            plan_profile_new_window_effect(ProfileId::Secondary, &blank)
        );
    }

    #[test]
    fn window_state_filter_excludes_call_and_updater_windows_and_call_builder_enforces_security() {
        assert!(should_track_window_state(PRIMARY_WINDOW_LABEL));
        assert!(should_track_window_state(SECONDARY_WINDOW_LABEL));
        for excluded in [
            "call-primary-1",
            "call-primary-2",
            "call-secondary-1",
            "call-secondary-99",
            updater::UPDATER_WINDOW_LABEL,
            "other",
            "",
        ] {
            assert!(
                !should_track_window_state(excluded),
                "window-state filter must exclude {excluded:?}"
            );
        }

        // Capabilities and global Tauri invariants: call-* windows receive zero Tauri capabilities.
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json"))
            .unwrap_or_else(|err| panic!("tauri.conf.json must parse: {err}"));
        assert_eq!(conf["app"]["withGlobalTauri"], serde_json::json!(false));

        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            prod_lib.contains(".with_filter(should_track_window_state)")
                && prod_lib.contains(".with_denylist(&[updater::UPDATER_WINDOW_LABEL])"),
            "window-state plugin must apply both with_denylist and with_filter"
        );
        assert!(
            prod_lib.contains("NewWindowResponse::Create { window }")
                && prod_lib.contains(".window_features(features)")
                && prod_lib.contains("Url::parse(\"about:blank\")")
                && prod_lib.contains(".title(profile.call_window_title())")
                && prod_lib
                    .contains("platform_win::install_permission_handler(&window, profile, true)")
                && prod_lib
                    .contains("platform_win::install_permission_handler(&window, profile, false)")
                && prod_lib.contains("handle_call_nested_new_window"),
            "call popup builder must share opener features, load about:blank, title strictly, attach permission handler, and deny nested popups"
        );
    }

    #[test]
    fn call_window_lifecycle_guards_apply_secondary_identity_and_deny_nested_popups() {
        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");

        // 1. Call window event branch releases slots on WindowEvent::Destroyed without intercepting
        //    CloseRequested (so user X and JS window.close() destroy cleanly).
        let event_start = prod_lib
            .find(".on_window_event(|window, event| {")
            .unwrap_or_else(|| panic!("on_window_event handler must exist"));
        let event_end = prod_lib[event_start..]
            .find("ProfileId::from_window_label")
            .map_or(prod_lib.len(), |off| event_start + off);
        let call_event_branch = &prod_lib[event_start..event_end];
        assert!(
            call_event_branch.contains("ProfileId::call_owner_from_window_label(window.label())")
                && call_event_branch.contains("WindowEvent::Destroyed")
                && call_event_branch.contains("release_call_window(window.label())")
                && !call_event_branch.contains("CloseRequested"),
            "call-* window event branch must release slot on Destroyed and never prevent_close"
        );

        // 2. spawn_call_popup_window must reject popups during update install or disabled Secondary,
        //    enforce fallback sizing/centering, release slots on build errors, and apply Secondary
        //    Amber/Gold icon + DWM tint.
        let spawn_start = prod_lib
            .find("fn spawn_call_popup_window(")
            .unwrap_or_else(|| panic!("spawn_call_popup_window must exist"));
        let spawn_end = prod_lib[spawn_start..]
            .find("fn handle_profile_new_window(")
            .map_or(prod_lib.len(), |off| spawn_start + off);
        let spawn_slice = &prod_lib[spawn_start..spawn_end];
        assert!(
            spawn_slice.contains("state.is_updating.load(Ordering::Acquire)")
                && spawn_slice.contains("!state.secondary_enabled.load(Ordering::Acquire)")
                && spawn_slice.contains(".inner_size(1024.0, 720.0)")
                && spawn_slice.contains(".min_inner_size(480.0, 360.0)")
                && spawn_slice.contains(".center()")
                && spawn_slice.contains(".prevent_overflow()")
                && spawn_slice.contains("clamp_call_popup_size(")
                && spawn_slice.contains("tray::SECONDARY_WINDOW_ICON_PNG")
                && spawn_slice.contains("platform_win::apply_secondary_window_tint(&window)")
                && spawn_slice.contains("release_call_window(&label)"),
            "spawn_call_popup_window must guard update/secondary state, clamp/prevent_overflow popup dimensions, enforce min/fallback size & Secondary identity, and release slots on failure"
        );

        // 3. Nested on_new_window inside call-* windows must unconditionally return Deny and only
        //    route NavAction::OpenExternal to OS browser.
        let nested_start = prod_lib
            .find("fn handle_call_nested_new_window(")
            .unwrap_or_else(|| panic!("handle_call_nested_new_window must exist"));
        let nested_slice = &prod_lib[nested_start..spawn_start];
        assert!(
            nested_slice.contains("nav_gate::decide_call_window_navigation(url)")
                && nested_slice.contains("NavAction::OpenExternal(target)")
                && nested_slice.contains("NewWindowResponse::Deny")
                && !nested_slice.contains("NewWindowResponse::Create"),
            "nested new-window handler inside call-* windows must deny all nested popups"
        );
    }

    #[test]
    fn oversized_call_popup_dimensions_clamp_within_work_area_without_negative_top_edge() {
        let primary_1080p = LogicalWorkArea {
            left: 0.0,
            top: 0.0,
            width: 1920.0,
            height: 1040.0,
        };
        let laptop_hd_scaled = LogicalWorkArea {
            left: 0.0,
            top: 0.0,
            width: 1092.8,
            height: 574.4,
        };
        let secondary_offset = LogicalWorkArea {
            left: -1920.0,
            top: 100.0,
            width: 1920.0,
            height: 1040.0,
        };

        // Default fallback (1024x720) and normal requests pass through when they fit.
        assert_eq!(
            clamp_call_popup_size(None, Some(primary_1080p)),
            (1024.0, 720.0)
        );
        assert_eq!(
            clamp_call_popup_size(Some((900.0, 640.0)), Some(primary_1080p)),
            (900.0, 640.0)
        );

        // Undersized requests respect the 480x360 minimum.
        assert_eq!(
            clamp_call_popup_size(Some((200.0, 120.0)), Some(primary_1080p)),
            (480.0, 360.0)
        );

        // Non-finite and non-positive requests fall back cleanly to 1024x720.
        assert_eq!(
            clamp_call_popup_size(Some((f64::NAN, f64::INFINITY)), Some(primary_1080p)),
            (1024.0, 720.0)
        );
        assert_eq!(
            clamp_call_popup_size(Some((-800.0, 0.0)), Some(primary_1080p)),
            (1024.0, 720.0)
        );

        // Oversized dimensions clamp cleanly inside every monitor work area so centering never
        // produces a top-edge y coordinate above work_area.top (negative y on primary monitor).
        for area in [primary_1080p, laptop_hd_scaled, secondary_offset] {
            for oversized in [
                (4000.0, 3000.0),
                (1920.0, 1080.0),
                (100_000.0, 100_000.0),
                (f64::MAX, f64::MAX),
            ] {
                let (clamped_w, clamped_h) = clamp_call_popup_size(Some(oversized), Some(area));
                let outer_h = clamped_h + CALL_POPUP_CHROME_HEIGHT;
                let centered_x = area.left + (area.width - clamped_w) / 2.0;
                let centered_y = area.top + (area.height - outer_h) / 2.0;

                assert!(
                    clamped_w <= area.width && outer_h <= area.height,
                    "clamped size ({clamped_w}x{clamped_h} + chrome) must fit inside {area:?}"
                );
                assert!(
                    centered_x >= area.left,
                    "centered left edge ({centered_x}) must stay >= work_area.left ({})",
                    area.left
                );
                assert!(
                    centered_y >= area.top,
                    "centered top edge ({centered_y}) must stay >= work_area.top ({}) so title bar is never pushed off-screen",
                    area.top
                );
                if area.top >= 0.0 {
                    assert!(
                        centered_y >= 0.0,
                        "primary/non-negative monitor must never produce negative y ({centered_y})"
                    );
                }
            }
        }

        // Even the 1024x720 fallback clamps on compact high-DPI laptop work areas.
        let (compact_w, compact_h) = clamp_call_popup_size(None, Some(laptop_hd_scaled));
        assert_eq!(compact_w, 1024.0);
        assert!(compact_h + CALL_POPUP_CHROME_HEIGHT <= laptop_hd_scaled.height);
        let compact_y = laptop_hd_scaled.top
            + (laptop_hd_scaled.height - (compact_h + CALL_POPUP_CHROME_HEIGHT)) / 2.0;
        assert!(compact_y >= 0.0);

        // Without monitor geometry, oversized requests cap to the safe 1024x720 ceiling.
        assert_eq!(
            clamp_call_popup_size(Some((5000.0, 5000.0)), None),
            (1024.0, 720.0)
        );
    }
}
