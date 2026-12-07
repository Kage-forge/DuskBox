use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_window_state::{AppHandleExt as WindowStateAppExt, StateFlags, WindowExt};
use url::Url;

use crate::nav_gate;
use crate::platform_win::{self, MemoryTarget, TaskbarTheme};

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const TRAY_ID: &str = "duskbox-tray";

/// Debounce delay before lowering WebView2 memory target while hidden in the tray.
pub const LOW_MEMORY_DEBOUNCE: Duration = Duration::from_secs(60);

const MENU_TOGGLE_VISIBILITY: &str = "toggle_visibility";
const MENU_AUTOSTART: &str = "autostart";
const MENU_SAFE_MODE: &str = "safe_mode";
const MENU_RELOAD_MESSAGES: &str = "reload_messages";
const MENU_CHECK_UPDATES: &str = "check_updates";
const MENU_QUIT: &str = "quit";

const TRAY_DARK_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_dark_idle.png");
const TRAY_DARK_UNREAD_PNG: &[u8] = include_bytes!("../icons/tray_dark_unread.png");
const TRAY_LIGHT_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_light_idle.png");
const TRAY_LIGHT_UNREAD_PNG: &[u8] = include_bytes!("../icons/tray_light_unread.png");

/// Window state flags persisted by `tauri-plugin-window-state`.
///
/// Explicitly scopes persistence to geometry and maximized state, excluding `VISIBLE`,
/// `DECORATIONS`, and `FULLSCREEN` so saved flags never fight `--minimized` startup or tray hiding.
#[must_use]
pub fn window_state_flags() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

/// Shared runtime state managed by Tauri.
#[derive(Default)]
pub struct AppState {
    pub safe_mode: AtomicBool,
    pub has_unread: AtomicBool,
    pub taskbar_is_light: AtomicBool,
    pub pending_state_restore: AtomicBool,
    pub allow_offline_fallback: AtomicBool,
    pub is_updating: AtomicBool,
    memory_timer_gen: AtomicU64,
    memory_cancel: Mutex<Option<mpsc::Sender<()>>>,
}

impl AppState {
    fn lock_memory_cancel(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Sender<()>>> {
        match self.memory_cancel.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Cancels any active low-memory debounce timer atomically with respect to re-arming.
    fn cancel_memory_timer(&self) -> u64 {
        let mut guard = self.lock_memory_cancel();
        let next_gen = self.memory_timer_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = guard.take();
        next_gen
    }

    /// Arms a new low-memory debounce timer, dropping any prior sender so its thread exits.
    fn arm_memory_timer(&self) -> (u64, mpsc::Receiver<()>) {
        let (cancel_tx, cancel_rx) = mpsc::channel::<()>();
        let mut guard = self.lock_memory_cancel();
        let generation = self.memory_timer_gen.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = Some(cancel_tx);
        (generation, cancel_rx)
    }

    /// Returns `true` if `generation` still matches the latest armed timer.
    fn is_memory_timer_current(&self, generation: u64) -> bool {
        self.memory_timer_gen.load(Ordering::Acquire) == generation
    }

    /// Applies a taskbar theme change while retaining the current unread indicator state.
    /// Returns `Some((theme, has_unread))` only when the theme actually changed.
    fn transition_theme(&self, current_theme: TaskbarTheme) -> Option<(TaskbarTheme, bool)> {
        let is_light = current_theme == TaskbarTheme::Light;
        let previous_is_light = self.taskbar_is_light.swap(is_light, Ordering::AcqRel);
        if previous_is_light == is_light {
            return None;
        }
        let has_unread = self.has_unread.load(Ordering::Acquire);
        Some((current_theme, has_unread))
    }

    /// Applies an unread/theme state update.
    /// Returns `Some((theme, has_unread, unread_changed))` only when icon or tooltip needs refresh.
    fn transition_unread(
        &self,
        current_theme: TaskbarTheme,
        has_unread: bool,
    ) -> Option<(TaskbarTheme, bool, bool)> {
        let is_light = current_theme == TaskbarTheme::Light;
        let prev_theme_light = self.taskbar_is_light.swap(is_light, Ordering::AcqRel);
        let prev_unread = self.has_unread.swap(has_unread, Ordering::AcqRel);
        if prev_unread == has_unread && prev_theme_light == is_light {
            return None;
        }
        Some((current_theme, has_unread, prev_unread != has_unread))
    }
}

/// Waits for `debounce` unless cancelled via `cancel_rx`, returning `true` only if the timer
/// expired naturally and `is_current()` still holds.
fn wait_for_low_memory_trigger<F>(
    cancel_rx: &mpsc::Receiver<()>,
    debounce: Duration,
    is_current: F,
) -> bool
where
    F: FnOnce() -> bool,
{
    matches!(
        cancel_rx.recv_timeout(debounce),
        Err(mpsc::RecvTimeoutError::Timeout)
    ) && is_current()
}

/// Selects the embedded 32x32 frameless tray PNG bytes for the given taskbar theme and unread flag.
#[must_use]
pub const fn select_tray_icon_bytes(theme: TaskbarTheme, has_unread: bool) -> &'static [u8] {
    match (theme, has_unread) {
        (TaskbarTheme::Dark, false) => TRAY_DARK_IDLE_PNG,
        (TaskbarTheme::Dark, true) => TRAY_DARK_UNREAD_PNG,
        (TaskbarTheme::Light, false) => TRAY_LIGHT_IDLE_PNG,
        (TaskbarTheme::Light, true) => TRAY_LIGHT_UNREAD_PNG,
    }
}

/// Initializes the Windows system tray icon and context menu.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let initial_theme = platform_win::detect_taskbar_theme();
    if let Some(state) = app.try_state::<AppState>() {
        state
            .taskbar_is_light
            .store(initial_theme == TaskbarTheme::Light, Ordering::Release);
    }

    let autostart_enabled = platform_win::is_autostart_enabled();

    let toggle_item = MenuItem::with_id(
        app,
        MENU_TOGGLE_VISIBILITY,
        "Show / Hide DuskBox",
        true,
        None::<&str>,
    )?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        MENU_AUTOSTART,
        "Start with Windows",
        true,
        autostart_enabled,
        None::<&str>,
    )?;
    let safe_mode_item = CheckMenuItem::with_id(
        app,
        MENU_SAFE_MODE,
        "Safe Mode (Disable UI Hiding)",
        true,
        false,
        None::<&str>,
    )?;
    let reload_item = MenuItem::with_id(
        app,
        MENU_RELOAD_MESSAGES,
        "Reload Messages",
        true,
        None::<&str>,
    )?;
    let check_updates_item = MenuItem::with_id(
        app,
        MENU_CHECK_UPDATES,
        "Check for Updates...",
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "Quit DuskBox", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &toggle_item,
            &autostart_item,
            &safe_mode_item,
            &reload_item,
            &check_updates_item,
            &separator,
            &quit_item,
        ],
    )?;

    let initial_icon = Image::from_bytes(select_tray_icon_bytes(initial_theme, false))?;
    let autostart_handle = autostart_item.clone();
    let safe_mode_handle = safe_mode_item.clone();

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(initial_icon)
        .tooltip("DuskBox")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            MENU_TOGGLE_VISIBILITY => toggle_main_visibility(app),
            MENU_AUTOSTART => handle_autostart_toggle(app, &autostart_handle),
            MENU_SAFE_MODE => {
                let Some(state) = app.try_state::<AppState>() else {
                    eprintln!("DuskBox: AppState unavailable when toggling Safe Mode");
                    return;
                };
                let enabled = safe_mode_handle
                    .is_checked()
                    .unwrap_or_else(|_| !state.safe_mode.load(Ordering::Acquire));
                state.safe_mode.store(enabled, Ordering::Release);
                if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                    apply_safe_mode_to_window(&window, enabled);
                }
            }
            MENU_RELOAD_MESSAGES => reload_messages(app),
            MENU_CHECK_UPDATES => crate::updater::check_for_updates_manual(app),
            MENU_QUIT => {
                cancel_low_memory_timer(app);
                if app
                    .try_state::<AppState>()
                    .is_some_and(|state| state.pending_state_restore.load(Ordering::Acquire))
                {
                    // Skip `RunEvent::Exit` so `tauri-plugin-window-state` does not overwrite a
                    // saved `maximized: true` state when quitting before ever showing the window.
                    let _ = app.remove_tray_by_id(TRAY_ID);
                    app.cleanup_before_exit();
                    std::process::exit(0);
                }
                save_window_state_safely(app);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_main_visibility(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

fn handle_autostart_toggle(_app: &AppHandle, item: &CheckMenuItem<tauri::Wry>) {
    let desired = item
        .is_checked()
        .unwrap_or_else(|_| !platform_win::is_autostart_enabled());

    if let Err(err) = platform_win::set_autostart_enabled(desired, crate::MINIMIZED_ARG) {
        eprintln!("DuskBox: failed to update Start with Windows ({desired}): {err}");
    }

    let actual = platform_win::is_autostart_enabled();
    if let Err(err) = item.set_checked(actual) {
        eprintln!("DuskBox: failed to sync Start with Windows checkbox: {err}");
    }
}

/// Saves window size/position/maximized state unless the window started minimized and has never
/// been shown (preventing un-restored hidden geometry from overwriting saved maximized state).
pub fn save_window_state_safely(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>()
        && state.pending_state_restore.load(Ordering::Acquire)
    {
        return;
    }

    if let Err(err) = app.save_window_state(window_state_flags()) {
        eprintln!("DuskBox: failed to save window state: {err}");
    }
}

/// Cancels any pending low-memory timer and persists window geometry before updater exit.
pub fn prepare_for_update_install(app: &AppHandle) {
    cancel_low_memory_timer(app);
    save_window_state_safely(app);
}

/// Cancels any pending 60-second low-memory timer without changing WebView2 memory target.
pub fn cancel_low_memory_timer(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let _ = state.cancel_memory_timer();
}

/// Schedules WebView2 `MemoryUsageTargetLevel::LOW` after 60 seconds in the tray.
/// Cancelling via [`show_and_focus_main`] within 60 seconds leaves caches untouched.
pub fn schedule_low_memory_mode(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let (generation, cancel_rx) = state.arm_memory_timer();

    let app_handle = app.clone();
    let spawn_result = std::thread::Builder::new()
        .name("duskbox-mem-timer".into())
        .spawn(move || {
            let should_proceed =
                wait_for_low_memory_trigger(&cancel_rx, LOW_MEMORY_DEBOUNCE, || {
                    app_handle
                        .try_state::<AppState>()
                        .is_some_and(|s| s.is_memory_timer_current(generation))
                });
            if !should_proceed {
                return;
            }

            let Some(window) = app_handle.get_webview_window(MAIN_WINDOW_LABEL) else {
                return;
            };
            if window.is_visible().unwrap_or(true) {
                return;
            }

            // Re-verify generation and visibility ON THE UI THREAD inside `with_webview` right
            // before applying `LOW`, preventing a TOCTOU race with `show_and_focus_main`.
            let check_handle = app_handle.clone();
            platform_win::set_memory_usage_target_if(&window, MemoryTarget::Low, move || {
                let gen_matches = check_handle
                    .try_state::<AppState>()
                    .is_some_and(|s| s.is_memory_timer_current(generation));
                let still_hidden = check_handle
                    .get_webview_window(MAIN_WINDOW_LABEL)
                    .is_some_and(|w| !w.is_visible().unwrap_or(true));
                gen_matches && still_hidden
            });
        });

    if let Err(err) = spawn_result {
        eprintln!("DuskBox: failed to spawn low-memory debounce timer thread: {err}");
    }
}

/// Restores `MemoryUsageTargetLevel::NORMAL`, shows, unminimizes (if needed), and focuses main.
pub fn show_and_focus_main(app: &AppHandle) {
    refresh_tray_theme(app);
    cancel_low_memory_timer(app);

    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    // Always restore NORMAL memory usage target immediately BEFORE showing & focusing.
    platform_win::set_memory_usage_target(&window, MemoryTarget::Normal);

    if let Some(state) = app.try_state::<AppState>()
        && state.pending_state_restore.swap(false, Ordering::AcqRel)
        && let Err(err) = window.restore_state(window_state_flags())
    {
        eprintln!("DuskBox: failed to restore deferred window state: {err}");
    }

    if window.is_minimized().unwrap_or(false)
        && let Err(err) = window.unminimize()
    {
        eprintln!("DuskBox: failed to unminimize main window: {err}");
    }
    if let Err(err) = window.show() {
        eprintln!("DuskBox: failed to show main window: {err}");
    }
    if let Err(err) = window.set_focus() {
        eprintln!("DuskBox: failed to focus main window: {err}");
    }
}

/// Saves window state, hides main window to the system tray, and starts the 60s low-memory timer.
pub fn hide_to_tray(app: &AppHandle) {
    save_window_state_safely(app);

    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL)
        && let Err(err) = window.hide()
    {
        eprintln!("DuskBox: failed to hide main window: {err}");
    }

    refresh_tray_theme(app);
    schedule_low_memory_mode(app);
}

/// Toggles main window visibility (hide to tray if visible, restore + focus if hidden).
pub fn toggle_main_visibility(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);

    if is_visible && !is_minimized {
        hide_to_tray(app);
    } else {
        show_and_focus_main(app);
    }
}

/// Navigates the main webview back to the primary Messenger URL (`https://www.messenger.com/`).
pub fn reload_messages(app: &AppHandle) {
    navigate_main(app, nav_gate::MESSENGER_URL);
}

/// Navigates the main webview to the Facebook Messenger fallback URL (`https://www.facebook.com/messages/`).
pub fn redirect_to_facebook_messages(app: &AppHandle) {
    navigate_main(app, nav_gate::FACEBOOK_MESSAGES_URL);
}

fn navigate_main(app: &AppHandle, target_url: &str) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    match Url::parse(target_url) {
        Ok(url) => {
            if let Err(err) = window.navigate(url.clone()) {
                eprintln!(
                    "DuskBox: failed to navigate ({}://{}): {err}",
                    url.scheme(),
                    url.host_str().unwrap_or("<none>")
                );
            }
        }
        Err(err) => {
            eprintln!("DuskBox: invalid navigation URL constant: {err}");
        }
    }
}

/// Pushes the current Rust-managed Safe Mode flag into the page hook.
pub fn sync_safe_mode_to_window(window: &WebviewWindow) {
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };
    let enabled = state.safe_mode.load(Ordering::Acquire);
    apply_safe_mode_to_window(window, enabled);
}

fn apply_safe_mode_to_window(window: &WebviewWindow, enabled: bool) {
    let script = if enabled {
        "window.__duskboxSetSafeMode?.(true);"
    } else {
        "window.__duskboxSetSafeMode?.(false);"
    };

    if let Err(err) = window.eval(script) {
        eprintln!("DuskBox: failed to apply Safe Mode ({enabled}): {err}");
    }
}

/// Re-checks the Windows taskbar theme and updates the tray icon if it changed.
pub fn refresh_tray_theme(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let current_theme = platform_win::detect_taskbar_theme();
    if let Some((theme, has_unread)) = state.transition_theme(current_theme) {
        apply_tray_icon(app, theme, has_unread);
    }
}

/// Updates the tray icon and tooltip when transitioning between idle and unread states.
pub fn set_unread_indicator(app: &AppHandle, has_unread: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let current_theme = platform_win::detect_taskbar_theme();
    let Some((theme, unread_now, unread_changed)) =
        state.transition_unread(current_theme, has_unread)
    else {
        return;
    };

    apply_tray_icon(app, theme, unread_now);

    if unread_changed && let Some(tray) = app.tray_by_id(TRAY_ID) {
        let tooltip = if unread_now {
            "DuskBox — Unread messages"
        } else {
            "DuskBox"
        };
        if let Err(err) = tray.set_tooltip(Some(tooltip)) {
            eprintln!("DuskBox: failed to update tray tooltip: {err}");
        }
    }
}

fn apply_tray_icon(app: &AppHandle, theme: TaskbarTheme, has_unread: bool) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    let icon_bytes = select_tray_icon_bytes(theme, has_unread);
    match Image::from_bytes(icon_bytes) {
        Ok(icon) => {
            if let Err(err) = tray.set_icon(Some(icon)) {
                eprintln!("DuskBox: failed to update tray icon: {err}");
            }
        }
        Err(err) => {
            eprintln!("DuskBox: failed to decode embedded tray icon: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_state_flags_exclude_visible_and_keep_geometry() {
        let flags = window_state_flags();
        assert!(!flags.contains(StateFlags::VISIBLE));
        assert!(!flags.contains(StateFlags::DECORATIONS));
        assert!(!flags.contains(StateFlags::FULLSCREEN));
        assert!(flags.contains(StateFlags::SIZE));
        assert!(flags.contains(StateFlags::POSITION));
        assert!(flags.contains(StateFlags::MAXIMIZED));
    }

    #[test]
    fn tray_icon_selector_returns_distinct_valid_png_variants() {
        let dark_idle = select_tray_icon_bytes(TaskbarTheme::Dark, false);
        let dark_unread = select_tray_icon_bytes(TaskbarTheme::Dark, true);
        let light_idle = select_tray_icon_bytes(TaskbarTheme::Light, false);
        let light_unread = select_tray_icon_bytes(TaskbarTheme::Light, true);

        const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";
        for bytes in [dark_idle, dark_unread, light_idle, light_unread] {
            assert!(bytes.starts_with(PNG_MAGIC), "tray icon must be valid PNG");
        }

        assert_ne!(dark_idle, dark_unread);
        assert_ne!(light_idle, light_unread);
        assert_ne!(dark_idle, light_idle);
        assert_ne!(dark_unread, light_unread);
    }

    #[test]
    fn tray_icons_decode_as_frameless_32x32_rgba_with_transparent_corners() {
        for (theme, has_unread) in [
            (TaskbarTheme::Dark, false),
            (TaskbarTheme::Dark, true),
            (TaskbarTheme::Light, false),
            (TaskbarTheme::Light, true),
        ] {
            let bytes = select_tray_icon_bytes(theme, has_unread);
            let image = Image::from_bytes(bytes).unwrap_or_else(|err| {
                panic!("embedded tray PNG ({theme:?}, unread={has_unread}) must decode: {err}")
            });
            assert_eq!(image.width(), 32, "tray icon width must be 32px");
            assert_eq!(image.height(), 32, "tray icon height must be 32px");

            let rgba = image.rgba();
            assert_eq!(rgba.len(), 32 * 32 * 4);
            // Frameless silhouette check: top-left (0, 0) and bottom-right (31, 31) corners must be transparent.
            assert_eq!(
                rgba[3], 0,
                "top-left corner must be transparent for ({theme:?}, unread={has_unread})"
            );
            assert_eq!(
                rgba[rgba.len() - 1],
                0,
                "bottom-right corner must be transparent for ({theme:?}, unread={has_unread})"
            );
        }
    }

    #[test]
    fn theme_switching_retains_unread_dot_state_and_avoids_redundant_redraws() {
        let state = AppState::default();

        // Starts dark + idle: redundant dark theme refresh is a no-op.
        assert_eq!(state.transition_theme(TaskbarTheme::Dark), None);
        assert_eq!(state.transition_unread(TaskbarTheme::Dark, false), None);

        // Unread arrives on dark taskbar -> updates icon & tooltip.
        assert_eq!(
            state.transition_unread(TaskbarTheme::Dark, true),
            Some((TaskbarTheme::Dark, true, true))
        );

        // Taskbar switches Dark -> Light while unread -> must keep unread = true.
        assert_eq!(
            state.transition_theme(TaskbarTheme::Light),
            Some((TaskbarTheme::Light, true))
        );
        // Second identical Light theme event is a no-op.
        assert_eq!(state.transition_theme(TaskbarTheme::Light), None);

        // Theme flips Light -> Dark observed during an unread title check -> icon updates,
        // tooltip does NOT churn (unread_changed == false), unread stays true.
        assert_eq!(
            state.transition_unread(TaskbarTheme::Dark, true),
            Some((TaskbarTheme::Dark, true, false))
        );

        // Unread clears on Dark taskbar -> returns to idle & updates tooltip.
        assert_eq!(
            state.transition_unread(TaskbarTheme::Dark, false),
            Some((TaskbarTheme::Dark, false, true))
        );

        // Taskbar switches Dark -> Light while idle -> stays idle (unread = false).
        assert_eq!(
            state.transition_theme(TaskbarTheme::Light),
            Some((TaskbarTheme::Light, false))
        );
    }

    #[test]
    fn low_memory_timer_cancels_early_without_firing() {
        use std::sync::Arc;

        assert_eq!(LOW_MEMORY_DEBOUNCE, Duration::from_secs(60));

        let state = Arc::new(AppState::default());
        let (generation, cancel_rx) = state.arm_memory_timer();
        assert!(state.is_memory_timer_current(generation));

        let (done_tx, done_rx) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            let fired = wait_for_low_memory_trigger(&cancel_rx, LOW_MEMORY_DEBOUNCE, || {
                worker_state.is_memory_timer_current(generation)
            });
            let _ = done_tx.send(fired);
        });

        // Simulate user restoring window well before 60s elapse.
        let next_gen = state.cancel_memory_timer();
        assert!(next_gen > generation);
        assert!(!state.is_memory_timer_current(generation));

        let fired = done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|err| panic!("cancelled timer thread must wake immediately: {err}"));
        assert!(
            !fired,
            "early cancellation must not trigger low-memory mode"
        );
        assert!(handle.join().is_ok());
    }

    #[test]
    fn low_memory_timer_fires_after_debounce_when_not_cancelled() {
        let state = AppState::default();
        let (generation, cancel_rx) = state.arm_memory_timer();

        let fired = wait_for_low_memory_trigger(&cancel_rx, Duration::from_millis(15), || {
            state.is_memory_timer_current(generation)
        });
        assert!(
            fired,
            "timer must fire once debounce elapses with matching generation"
        );
        assert!(state.is_memory_timer_current(generation));
    }

    #[test]
    fn rescheduling_low_memory_timer_cancels_previous_and_blocks_stale_generation() {
        use std::sync::Arc;

        let state = Arc::new(AppState::default());
        let (gen1, rx1) = state.arm_memory_timer();

        let (done_tx, done_rx) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            let fired = wait_for_low_memory_trigger(&rx1, LOW_MEMORY_DEBOUNCE, || {
                worker_state.is_memory_timer_current(gen1)
            });
            let _ = done_tx.send(fired);
        });

        // Re-arming drops the previous sender, waking timer 1 immediately as cancelled.
        let (gen2, rx2) = state.arm_memory_timer();
        assert!(gen2 > gen1);
        assert!(!state.is_memory_timer_current(gen1));
        assert!(state.is_memory_timer_current(gen2));

        let first_fired = done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|err| panic!("superseded timer must wake immediately: {err}"));
        assert!(!first_fired, "superseded timer must not fire");
        assert!(handle.join().is_ok());

        // Latest timer fires normally once its debounce completes.
        let second_fired = wait_for_low_memory_trigger(&rx2, Duration::from_millis(15), || {
            state.is_memory_timer_current(gen2)
        });
        assert!(second_fired, "latest timer must fire after debounce");

        // Stale generation check rejects firing even if timeout elapsed (TOCTOU guard).
        let (gen3, rx3) = state.arm_memory_timer();
        let fired_after_stale =
            wait_for_low_memory_trigger(&rx3, Duration::from_millis(10), || {
                let _ = state.cancel_memory_timer();
                state.is_memory_timer_current(gen3)
            });
        assert!(
            !fired_after_stale,
            "stale generation must not fire even after timeout"
        );
    }
}
