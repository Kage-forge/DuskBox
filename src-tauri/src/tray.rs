use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindow};
use tauri_plugin_window_state::{AppHandleExt as WindowStateAppExt, StateFlags, WindowExt};
use url::Url;

use crate::nav_gate;
use crate::platform_win::{self, MemoryTarget, TaskbarTheme};
use crate::profile::{PRIMARY_TRAY_ID, PRIMARY_WINDOW_LABEL, ProfileId, SECONDARY_TRAY_ID};

/// Legacy alias retained for callers referring to Primary's window label.
pub const MAIN_WINDOW_LABEL: &str = PRIMARY_WINDOW_LABEL;

/// Legacy alias retained for callers referring to Primary's tray ID.
pub const TRAY_ID: &str = PRIMARY_TRAY_ID;

/// Debounce delay before lowering WebView2 memory target while hidden in the tray.
pub const LOW_MEMORY_DEBOUNCE: Duration = Duration::from_secs(60);

/// Bounded wait for `WindowEvent::Destroyed` when disabling Account 2 so teardown completes
/// before any subsequent enable while preventing shutdown deadlocks.
pub const SECONDARY_DESTROY_TIMEOUT: Duration = Duration::from_secs(2);

const MENU_PRIMARY_TOGGLE_VISIBILITY: &str = "primary:toggle_visibility";
const MENU_PRIMARY_TOGGLE_SECONDARY: &str = "primary:toggle_secondary";
const MENU_PRIMARY_AUTOSTART: &str = "primary:autostart";
const MENU_PRIMARY_SAFE_MODE: &str = "primary:safe_mode";
const MENU_PRIMARY_RELOAD_MESSAGES: &str = "primary:reload_messages";
const MENU_PRIMARY_CHECK_UPDATES: &str = "primary:check_updates";
const MENU_PRIMARY_QUIT: &str = "primary:quit";

const MENU_SECONDARY_TOGGLE_VISIBILITY: &str = "secondary:toggle_visibility";
const MENU_SECONDARY_RELOAD_MESSAGES: &str = "secondary:reload_messages";
const MENU_SECONDARY_DISABLE: &str = "secondary:disable";

const TRAY_PRIMARY_DARK_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_dark_idle.png");
const TRAY_PRIMARY_DARK_UNREAD_PNG: &[u8] = include_bytes!("../icons/tray_dark_unread.png");
const TRAY_PRIMARY_LIGHT_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_light_idle.png");
const TRAY_PRIMARY_LIGHT_UNREAD_PNG: &[u8] = include_bytes!("../icons/tray_light_unread.png");

const TRAY_SECONDARY_DARK_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_secondary_dark_idle.png");
const TRAY_SECONDARY_DARK_UNREAD_PNG: &[u8] =
    include_bytes!("../icons/tray_secondary_dark_unread.png");
const TRAY_SECONDARY_LIGHT_IDLE_PNG: &[u8] =
    include_bytes!("../icons/tray_secondary_light_idle.png");
const TRAY_SECONDARY_LIGHT_UNREAD_PNG: &[u8] =
    include_bytes!("../icons/tray_secondary_light_unread.png");

/// Embedded 256x256 Amber/Gold taskbar & Alt+Tab icon applied to the Secondary window.
pub const SECONDARY_WINDOW_ICON_PNG: &[u8] = include_bytes!("../icons/window_secondary.png");

/// Window state flags persisted by `tauri-plugin-window-state`.
///
/// Explicitly scopes persistence to geometry and maximized state, excluding `VISIBLE`,
/// `DECORATIONS`, and `FULLSCREEN` so saved flags never fight `--minimized` startup,
/// tray hiding, or a disabled Secondary account.
#[must_use]
pub fn window_state_flags() -> StateFlags {
    StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED
}

/// Independent per-profile runtime state (ready for v0.5.0 per-profile floating bubbles).
#[derive(Default)]
pub struct ProfileState {
    pub unread_count: AtomicU32,
    pub pending_state_restore: AtomicBool,
    pub allow_offline_fallback: AtomicBool,
    memory_timer_gen: AtomicU64,
    memory_cancel: Mutex<Option<mpsc::Sender<()>>>,
}

impl ProfileState {
    fn lock_memory_cancel(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Sender<()>>> {
        match self.memory_cancel.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Returns this profile's current unread message count parsed from `document.title`.
    #[must_use]
    pub fn unread_count(&self) -> u32 {
        self.unread_count.load(Ordering::Acquire)
    }

    /// Returns `true` if this profile currently has one or more unread messages.
    #[must_use]
    pub fn has_unread(&self) -> bool {
        self.unread_count() > 0
    }

    /// Cancels any active low-memory debounce timer atomically with respect to re-arming.
    pub fn cancel_memory_timer(&self) -> u64 {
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

    /// Resets transient runtime state when a profile window is destroyed (e.g. disabling Account 2).
    pub fn reset_runtime(&self) {
        let _ = self.cancel_memory_timer();
        self.unread_count.store(0, Ordering::Release);
        self.pending_state_restore.store(false, Ordering::Release);
        self.allow_offline_fallback.store(false, Ordering::Release);
    }
}

/// Result of transitioning a profile's unread count and observing the current taskbar theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnreadTransition {
    theme: TaskbarTheme,
    unread_count: u32,
    theme_changed: bool,
    icon_changed: bool,
    tooltip_changed: bool,
}

#[derive(Debug, Default)]
struct SecondaryToggleQueue {
    pending_desired: Option<bool>,
    worker_active: bool,
}

#[derive(Debug, Default)]
struct SecondaryTeardownState {
    destroyed_generation: u64,
    teardown_pending: bool,
}

/// Coalesces rapid Account 2 enable/disable requests onto a single serialized worker and
/// coordinates bounded waits for `WindowEvent::Destroyed` on `"secondary"`.
#[derive(Debug, Default)]
pub struct SecondaryLifecycleCoordinator {
    toggle_queue: Mutex<SecondaryToggleQueue>,
    teardown_state: Mutex<SecondaryTeardownState>,
    teardown_cv: Condvar,
}

impl SecondaryLifecycleCoordinator {
    fn lock_toggle_queue(&self) -> std::sync::MutexGuard<'_, SecondaryToggleQueue> {
        match self.toggle_queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_teardown_state(&self) -> std::sync::MutexGuard<'_, SecondaryTeardownState> {
        match self.teardown_state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Records the latest desired `secondary_enabled` state.
    ///
    /// Returns `true` if the caller must spawn the single serialized worker, or `false` if an
    /// active worker is already draining the desired-state slot.
    #[must_use]
    pub fn enqueue_toggle(&self, desired: bool) -> bool {
        let mut queue = self.lock_toggle_queue();
        queue.pending_desired = Some(desired);
        if queue.worker_active {
            false
        } else {
            queue.worker_active = true;
            true
        }
    }

    /// Returns `true` when a newer toggle request is already queued behind the active step.
    #[must_use]
    pub fn has_pending_toggle(&self) -> bool {
        self.lock_toggle_queue().pending_desired.is_some()
    }

    fn take_next_toggle(&self) -> Option<bool> {
        let mut queue = self.lock_toggle_queue();
        if let Some(desired) = queue.pending_desired.take() {
            Some(desired)
        } else {
            queue.worker_active = false;
            None
        }
    }

    /// Runs the serialized desired-state loop until no newer toggle requests remain.
    ///
    /// Guarantees that `worker_active` is cleared even if `apply` unwinds so future toggles can
    /// never be permanently wedged.
    pub fn run_worker<F>(&self, mut apply: F)
    where
        F: FnMut(bool),
    {
        struct WorkerActiveGuard<'a> {
            coordinator: &'a SecondaryLifecycleCoordinator,
            completed_normally: bool,
        }

        impl Drop for WorkerActiveGuard<'_> {
            fn drop(&mut self) {
                if !self.completed_normally {
                    self.coordinator.lock_toggle_queue().worker_active = false;
                }
            }
        }

        let mut guard = WorkerActiveGuard {
            coordinator: self,
            completed_normally: false,
        };
        while let Some(desired) = self.take_next_toggle() {
            apply(desired);
        }
        guard.completed_normally = true;
    }

    /// Marks that `window.destroy()` is about to be issued for `"secondary"` and captures the
    /// current destruction generation so an immediately delivered `WindowEvent::Destroyed` is
    /// never missed.
    #[must_use]
    pub fn begin_teardown(&self) -> u64 {
        let mut teardown = self.lock_teardown_state();
        teardown.teardown_pending = true;
        teardown.destroyed_generation
    }

    /// Signals that `WindowEvent::Destroyed` fired for `"secondary"`.
    ///
    /// Returns `true` if a teardown initiated by `begin_teardown` was awaiting this event.
    pub fn notify_window_destroyed(&self) -> bool {
        let mut teardown = self.lock_teardown_state();
        let was_pending = teardown.teardown_pending;
        teardown.destroyed_generation = teardown.destroyed_generation.wrapping_add(1);
        teardown.teardown_pending = false;
        self.teardown_cv.notify_all();
        was_pending
    }

    /// Returns `true` if a prior `begin_teardown` has not yet observed `WindowEvent::Destroyed`.
    #[must_use]
    pub fn is_teardown_pending(&self) -> bool {
        self.lock_teardown_state().teardown_pending
    }

    /// Clears a stale pending teardown marker once the window is confirmed absent.
    pub fn clear_teardown_pending(&self) {
        self.lock_teardown_state().teardown_pending = false;
    }

    /// Waits up to `timeout` for `WindowEvent::Destroyed` (observed via `notify_window_destroyed`)
    /// and for `is_window_still_present()` to report `false`.
    ///
    /// Returns `true` when teardown completed cleanly within `timeout`, or `false` if the
    /// bounded fallback timeout elapsed.
    pub fn wait_for_teardown<F>(
        &self,
        before_gen: u64,
        timeout: Duration,
        mut is_window_still_present: F,
    ) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut teardown = self.lock_teardown_state();

        while teardown.destroyed_generation == before_gen {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let (guard, wait_res) = match self.teardown_cv.wait_timeout(teardown, remaining) {
                Ok(res) => res,
                Err(poisoned) => poisoned.into_inner(),
            };
            teardown = guard;
            if wait_res.timed_out() && teardown.destroyed_generation == before_gen {
                return false;
            }
        }
        drop(teardown);

        while is_window_still_present() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }

        true
    }
}

/// Shared runtime state managed by Tauri across both isolated profiles.
#[derive(Default)]
pub struct AppState {
    profiles: [ProfileState; 2],
    pub safe_mode: AtomicBool,
    pub taskbar_is_light: AtomicBool,
    pub secondary_enabled: AtomicBool,
    pub is_updating: AtomicBool,
    secondary_lifecycle: SecondaryLifecycleCoordinator,
    secondary_menu_toggle: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

impl AppState {
    /// Creates an [`AppState`] pre-populated with the persisted `secondary_enabled` flag.
    #[must_use]
    pub fn with_secondary_enabled(secondary_enabled: bool) -> Self {
        let state = Self::default();
        state
            .secondary_enabled
            .store(secondary_enabled, Ordering::Release);
        state
    }

    /// Returns the independent [`ProfileState`] for `profile`.
    #[must_use]
    pub fn profile(&self, profile: ProfileId) -> &ProfileState {
        &self.profiles[profile.index()]
    }

    /// Returns the serialized lifecycle coordinator for the Secondary profile window & tray.
    #[must_use]
    pub fn secondary_lifecycle(&self) -> &SecondaryLifecycleCoordinator {
        &self.secondary_lifecycle
    }

    fn set_secondary_menu_toggle(&self, item: CheckMenuItem<tauri::Wry>) {
        let mut guard = match self.secondary_menu_toggle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(item);
    }

    /// Synchronizes the `Second Account` checkbox in Primary's tray menu with actual runtime state.
    pub fn sync_secondary_menu_checked(&self, enabled: bool) {
        let guard = match self.secondary_menu_toggle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(item) = guard.as_ref()
            && let Err(err) = item.set_checked(enabled)
        {
            eprintln!("DuskBox: failed to sync Second Account menu checkbox: {err}");
        }
    }

    /// Returns `true` if any profile started minimized and has not yet completed deferred restore.
    #[must_use]
    pub fn any_pending_state_restore(&self) -> bool {
        ProfileId::ALL.iter().any(|&p| {
            self.profile(p)
                .pending_state_restore
                .load(Ordering::Acquire)
        })
    }

    /// Applies a taskbar theme change. Returns `Some(theme)` only when the theme actually changed.
    fn transition_theme(&self, current_theme: TaskbarTheme) -> Option<TaskbarTheme> {
        let is_light = current_theme == TaskbarTheme::Light;
        let previous_is_light = self.taskbar_is_light.swap(is_light, Ordering::AcqRel);
        if previous_is_light == is_light {
            return None;
        }
        Some(current_theme)
    }

    /// Applies an unread count update for `profile` alongside the latest observed taskbar theme.
    /// Returns `None` when neither theme nor this profile's unread count changed.
    fn transition_unread(
        &self,
        profile: ProfileId,
        current_theme: TaskbarTheme,
        unread_count: u32,
    ) -> Option<UnreadTransition> {
        let is_light = current_theme == TaskbarTheme::Light;
        let prev_theme_light = self.taskbar_is_light.swap(is_light, Ordering::AcqRel);
        let prev_count = self
            .profile(profile)
            .unread_count
            .swap(unread_count, Ordering::AcqRel);

        let theme_changed = prev_theme_light != is_light;
        let tooltip_changed = prev_count != unread_count;
        let icon_changed = theme_changed || (prev_count > 0) != (unread_count > 0);

        if !theme_changed && !tooltip_changed {
            return None;
        }

        Some(UnreadTransition {
            theme: current_theme,
            unread_count,
            theme_changed,
            icon_changed,
            tooltip_changed,
        })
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

/// Selects the embedded 32x32 frameless tray PNG bytes for the given profile, taskbar theme,
/// and unread flag.
#[must_use]
pub const fn select_tray_icon_bytes(
    profile: ProfileId,
    theme: TaskbarTheme,
    has_unread: bool,
) -> &'static [u8] {
    match (profile, theme, has_unread) {
        (ProfileId::Primary, TaskbarTheme::Dark, false) => TRAY_PRIMARY_DARK_IDLE_PNG,
        (ProfileId::Primary, TaskbarTheme::Dark, true) => TRAY_PRIMARY_DARK_UNREAD_PNG,
        (ProfileId::Primary, TaskbarTheme::Light, false) => TRAY_PRIMARY_LIGHT_IDLE_PNG,
        (ProfileId::Primary, TaskbarTheme::Light, true) => TRAY_PRIMARY_LIGHT_UNREAD_PNG,
        (ProfileId::Secondary, TaskbarTheme::Dark, false) => TRAY_SECONDARY_DARK_IDLE_PNG,
        (ProfileId::Secondary, TaskbarTheme::Dark, true) => TRAY_SECONDARY_DARK_UNREAD_PNG,
        (ProfileId::Secondary, TaskbarTheme::Light, false) => TRAY_SECONDARY_LIGHT_IDLE_PNG,
        (ProfileId::Secondary, TaskbarTheme::Light, true) => TRAY_SECONDARY_LIGHT_UNREAD_PNG,
    }
}

/// Initializes the Primary Windows system tray icon and context menu.
pub fn setup_primary_tray(app: &AppHandle, secondary_enabled: bool) -> tauri::Result<()> {
    let initial_theme = platform_win::detect_taskbar_theme();
    if let Some(state) = app.try_state::<AppState>() {
        state
            .taskbar_is_light
            .store(initial_theme == TaskbarTheme::Light, Ordering::Release);
    }

    let autostart_enabled = platform_win::is_autostart_enabled();

    let toggle_item = MenuItem::with_id(
        app,
        MENU_PRIMARY_TOGGLE_VISIBILITY,
        "Show / Hide DuskBox",
        true,
        None::<&str>,
    )?;
    let secondary_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_TOGGLE_SECONDARY,
        "Second Account",
        true,
        secondary_enabled,
        None::<&str>,
    )?;
    let top_separator = PredefinedMenuItem::separator(app)?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_AUTOSTART,
        "Start with Windows",
        true,
        autostart_enabled,
        None::<&str>,
    )?;
    let safe_mode_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_SAFE_MODE,
        "Safe Mode (Disable UI Hiding)",
        true,
        false,
        None::<&str>,
    )?;
    let reload_item = MenuItem::with_id(
        app,
        MENU_PRIMARY_RELOAD_MESSAGES,
        "Reload Messages",
        true,
        None::<&str>,
    )?;
    let check_updates_item = MenuItem::with_id(
        app,
        MENU_PRIMARY_CHECK_UPDATES,
        "Check for Updates...",
        true,
        None::<&str>,
    )?;
    let quit_separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_PRIMARY_QUIT, "Quit DuskBox", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &toggle_item,
            &secondary_item,
            &top_separator,
            &autostart_item,
            &safe_mode_item,
            &reload_item,
            &check_updates_item,
            &quit_separator,
            &quit_item,
        ],
    )?;

    if let Some(state) = app.try_state::<AppState>() {
        state.set_secondary_menu_toggle(secondary_item.clone());
    }

    let initial_icon = Image::from_bytes(select_tray_icon_bytes(
        ProfileId::Primary,
        initial_theme,
        false,
    ))?;
    let secondary_handle = secondary_item.clone();
    let autostart_handle = autostart_item.clone();
    let safe_mode_handle = safe_mode_item.clone();

    TrayIconBuilder::with_id(PRIMARY_TRAY_ID)
        .icon(initial_icon)
        .tooltip(ProfileId::Primary.window_title())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            MENU_PRIMARY_TOGGLE_VISIBILITY => toggle_profile_visibility(app, ProfileId::Primary),
            MENU_PRIMARY_TOGGLE_SECONDARY => {
                let desired = secondary_handle.is_checked().unwrap_or_else(|_| {
                    app.try_state::<AppState>()
                        .is_none_or(|state| !state.secondary_enabled.load(Ordering::Acquire))
                });
                crate::set_secondary_enabled(app, desired);
            }
            MENU_PRIMARY_AUTOSTART => handle_autostart_toggle(app, &autostart_handle),
            MENU_PRIMARY_SAFE_MODE => {
                let Some(state) = app.try_state::<AppState>() else {
                    eprintln!("DuskBox: AppState unavailable when toggling Safe Mode");
                    return;
                };
                let enabled = safe_mode_handle
                    .is_checked()
                    .unwrap_or_else(|_| !state.safe_mode.load(Ordering::Acquire));
                state.safe_mode.store(enabled, Ordering::Release);
                for profile in ProfileId::ALL {
                    if let Some(window) = app.get_webview_window(profile.window_label()) {
                        apply_safe_mode_to_window(&window, enabled);
                    }
                }
            }
            MENU_PRIMARY_RELOAD_MESSAGES => reload_messages(app, ProfileId::Primary),
            MENU_PRIMARY_CHECK_UPDATES => crate::updater::check_for_updates_manual(app),
            MENU_PRIMARY_QUIT => {
                cancel_all_low_memory_timers(app);
                if app
                    .try_state::<AppState>()
                    .is_some_and(|state| state.any_pending_state_restore())
                {
                    // Skip `RunEvent::Exit` so `tauri-plugin-window-state` does not overwrite a
                    // saved `maximized: true` state when quitting before ever showing a window.
                    remove_all_trays(app);
                    app.cleanup_before_exit();
                    std::process::exit(0);
                }
                save_window_state_safely(app);
                remove_all_trays(app);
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
                toggle_profile_visibility(tray.app_handle(), ProfileId::Primary);
            }
        })
        .build(app)?;

    Ok(())
}

/// Initializes the Amber/Gold Secondary Windows system tray icon and context menu.
///
/// Idempotent: returns `Ok(())` immediately if the Secondary tray already exists.
pub fn setup_secondary_tray(app: &AppHandle) -> tauri::Result<()> {
    if app.tray_by_id(SECONDARY_TRAY_ID).is_some() {
        return Ok(());
    }

    let current_theme = platform_win::detect_taskbar_theme();
    let unread_count = app.try_state::<AppState>().map_or(0, |state| {
        state.profile(ProfileId::Secondary).unread_count()
    });
    let has_unread = unread_count > 0;

    let toggle_item = MenuItem::with_id(
        app,
        MENU_SECONDARY_TOGGLE_VISIBILITY,
        "Show / Hide Account 2",
        true,
        None::<&str>,
    )?;
    let reload_item = MenuItem::with_id(
        app,
        MENU_SECONDARY_RELOAD_MESSAGES,
        "Reload Messages",
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let disable_item = MenuItem::with_id(
        app,
        MENU_SECONDARY_DISABLE,
        "Close Second Account",
        true,
        None::<&str>,
    )?;

    let menu = Menu::with_items(
        app,
        &[&toggle_item, &reload_item, &separator, &disable_item],
    )?;

    let initial_icon = Image::from_bytes(select_tray_icon_bytes(
        ProfileId::Secondary,
        current_theme,
        has_unread,
    ))?;

    TrayIconBuilder::with_id(SECONDARY_TRAY_ID)
        .icon(initial_icon)
        .tooltip(ProfileId::Secondary.format_tray_tooltip(unread_count))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            MENU_SECONDARY_TOGGLE_VISIBILITY => {
                toggle_profile_visibility(app, ProfileId::Secondary)
            }
            MENU_SECONDARY_RELOAD_MESSAGES => reload_messages(app, ProfileId::Secondary),
            MENU_SECONDARY_DISABLE => crate::set_secondary_enabled(app, false),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_profile_visibility(tray.app_handle(), ProfileId::Secondary);
            }
        })
        .build(app)?;

    Ok(())
}

/// Removes the Secondary tray icon if currently present.
pub fn remove_secondary_tray(app: &AppHandle) {
    let _ = app.remove_tray_by_id(SECONDARY_TRAY_ID);
}

/// Removes all profile tray icons cleanly prior to process exit or installer handoff.
pub fn remove_all_trays(app: &AppHandle) {
    for profile in ProfileId::ALL {
        let _ = app.remove_tray_by_id(profile.tray_id());
    }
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

/// Saves window size/position/maximized state unless any profile started minimized and has never
/// been shown (preventing un-restored hidden geometry from overwriting saved maximized state).
pub fn save_window_state_safely(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>()
        && state.any_pending_state_restore()
    {
        return;
    }

    if let Err(err) = app.save_window_state(window_state_flags()) {
        eprintln!("DuskBox: failed to save window state: {err}");
    }
}

/// Cancels all pending low-memory timers and persists window geometry before updater exit.
pub fn prepare_for_update_install(app: &AppHandle) {
    cancel_all_low_memory_timers(app);
    save_window_state_safely(app);
}

/// Cancels any pending 60-second low-memory timer for `profile` without changing WebView2 target.
pub fn cancel_low_memory_timer(app: &AppHandle, profile: ProfileId) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let _ = state.profile(profile).cancel_memory_timer();
}

/// Cancels pending low-memory timers across all profiles.
pub fn cancel_all_low_memory_timers(app: &AppHandle) {
    for profile in ProfileId::ALL {
        cancel_low_memory_timer(app, profile);
    }
}

/// Schedules WebView2 `MemoryUsageTargetLevel::LOW` for `profile` after 60 seconds in the tray.
/// Cancelling via [`show_and_focus_profile`] within 60 seconds leaves caches untouched.
pub fn schedule_low_memory_mode(app: &AppHandle, profile: ProfileId) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let (generation, cancel_rx) = state.profile(profile).arm_memory_timer();

    let app_handle = app.clone();
    let thread_name = match profile {
        ProfileId::Primary => "duskbox-mem-primary",
        ProfileId::Secondary => "duskbox-mem-secondary",
    };
    let spawn_result = std::thread::Builder::new()
        .name(thread_name.into())
        .spawn(move || {
            let should_proceed =
                wait_for_low_memory_trigger(&cancel_rx, LOW_MEMORY_DEBOUNCE, || {
                    app_handle
                        .try_state::<AppState>()
                        .is_some_and(|s| s.profile(profile).is_memory_timer_current(generation))
                });
            if !should_proceed {
                return;
            }

            let Some(window) = app_handle.get_webview_window(profile.window_label()) else {
                return;
            };
            if window.is_visible().unwrap_or(true) {
                return;
            }

            // Re-verify generation and visibility ON THE UI THREAD inside `with_webview` right
            // before applying `LOW`, preventing a TOCTOU race with `show_and_focus_profile`.
            let check_handle = app_handle.clone();
            platform_win::set_memory_usage_target_if(&window, MemoryTarget::Low, move || {
                let gen_matches = check_handle
                    .try_state::<AppState>()
                    .is_some_and(|s| s.profile(profile).is_memory_timer_current(generation));
                let still_hidden = check_handle
                    .get_webview_window(profile.window_label())
                    .is_some_and(|w| !w.is_visible().unwrap_or(true));
                gen_matches && still_hidden
            });
        });

    if let Err(err) = spawn_result {
        eprintln!("DuskBox: failed to spawn low-memory debounce timer thread ({profile:?}): {err}");
    }
}

/// Restores `MemoryUsageTargetLevel::NORMAL`, shows, unminimizes (if needed), and focuses `profile`.
pub fn show_and_focus_profile(app: &AppHandle, profile: ProfileId) {
    refresh_tray_theme(app);
    cancel_low_memory_timer(app, profile);

    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };

    // Always restore NORMAL memory usage target immediately BEFORE showing & focusing.
    platform_win::set_memory_usage_target(&window, MemoryTarget::Normal);

    if let Some(state) = app.try_state::<AppState>()
        && state
            .profile(profile)
            .pending_state_restore
            .swap(false, Ordering::AcqRel)
        && let Err(err) = window.restore_state(window_state_flags())
    {
        eprintln!("DuskBox: failed to restore deferred window state ({profile:?}): {err}");
    }

    if window.is_minimized().unwrap_or(false)
        && let Err(err) = window.unminimize()
    {
        eprintln!("DuskBox: failed to unminimize window ({profile:?}): {err}");
    }
    if let Err(err) = window.show() {
        eprintln!("DuskBox: failed to show window ({profile:?}): {err}");
    }
    if let Err(err) = window.set_focus() {
        eprintln!("DuskBox: failed to focus window ({profile:?}): {err}");
    }
}

/// Saves window state, hides `profile`'s window to the tray, and starts its 60s low-memory timer.
pub fn hide_profile_to_tray(app: &AppHandle, profile: ProfileId) {
    save_window_state_safely(app);

    if let Some(window) = app.get_webview_window(profile.window_label())
        && let Err(err) = window.hide()
    {
        eprintln!("DuskBox: failed to hide window ({profile:?}): {err}");
    }

    refresh_tray_theme(app);
    schedule_low_memory_mode(app, profile);
}

/// Toggles `profile`'s window visibility (hide to tray if visible, restore + focus if hidden).
pub fn toggle_profile_visibility(app: &AppHandle, profile: ProfileId) {
    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };

    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);

    if is_visible && !is_minimized {
        hide_profile_to_tray(app, profile);
    } else {
        show_and_focus_profile(app, profile);
    }
}

/// Navigates `profile`'s webview back to the primary Messenger URL (`https://www.messenger.com/`).
pub fn reload_messages(app: &AppHandle, profile: ProfileId) {
    navigate_profile(app, profile, nav_gate::MESSENGER_URL);
}

/// Navigates `profile`'s webview to the Facebook Messenger fallback URL (`https://www.facebook.com/messages/`).
pub fn redirect_to_facebook_messages(app: &AppHandle, profile: ProfileId) {
    navigate_profile(app, profile, nav_gate::FACEBOOK_MESSAGES_URL);
}

fn navigate_profile(app: &AppHandle, profile: ProfileId, target_url: &str) {
    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };

    match Url::parse(target_url) {
        Ok(url) => {
            if let Err(err) = window.navigate(url.clone()) {
                eprintln!(
                    "DuskBox: failed to navigate {profile:?} ({}://{}): {err}",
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

/// Re-checks the Windows taskbar theme and refreshes all active profile tray icons if it changed.
pub fn refresh_tray_theme(app: &AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let current_theme = platform_win::detect_taskbar_theme();
    if let Some(theme) = state.transition_theme(current_theme) {
        for profile in ProfileId::ALL {
            let has_unread = state.profile(profile).has_unread();
            apply_tray_icon(app, profile, theme, has_unread);
        }
    }
}

/// Updates `profile`'s unread count, tray icon, and hover tooltip derived strictly from
/// that window's `document.title` (zero DOM scraping).
pub fn set_unread_count(app: &AppHandle, profile: ProfileId, unread_count: u32) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let current_theme = platform_win::detect_taskbar_theme();
    let Some(transition) = state.transition_unread(profile, current_theme, unread_count) else {
        return;
    };

    if transition.theme_changed {
        for p in ProfileId::ALL {
            let has_unread = state.profile(p).has_unread();
            apply_tray_icon(app, p, transition.theme, has_unread);
        }
    } else if transition.icon_changed {
        apply_tray_icon(app, profile, transition.theme, transition.unread_count > 0);
    }

    if transition.tooltip_changed
        && let Some(tray) = app.tray_by_id(profile.tray_id())
    {
        let tooltip = profile.format_tray_tooltip(transition.unread_count);
        if let Err(err) = tray.set_tooltip(Some(tooltip)) {
            eprintln!("DuskBox: failed to update tray tooltip ({profile:?}): {err}");
        }
    }
}

fn apply_tray_icon(app: &AppHandle, profile: ProfileId, theme: TaskbarTheme, has_unread: bool) {
    let Some(tray) = app.tray_by_id(profile.tray_id()) else {
        return;
    };

    let icon_bytes = select_tray_icon_bytes(profile, theme, has_unread);
    match Image::from_bytes(icon_bytes) {
        Ok(icon) => {
            if let Err(err) = tray.set_icon(Some(icon)) {
                eprintln!("DuskBox: failed to update tray icon ({profile:?}): {err}");
            }
        }
        Err(err) => {
            eprintln!("DuskBox: failed to decode embedded tray icon ({profile:?}): {err}");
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
    fn tray_icon_selector_returns_distinct_valid_png_variants_for_both_profiles() {
        const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

        let mut variants = Vec::new();
        for profile in ProfileId::ALL {
            for theme in [TaskbarTheme::Dark, TaskbarTheme::Light] {
                for has_unread in [false, true] {
                    let bytes = select_tray_icon_bytes(profile, theme, has_unread);
                    assert!(
                        bytes.starts_with(PNG_MAGIC),
                        "tray icon ({profile:?}, {theme:?}, unread={has_unread}) must be valid PNG"
                    );
                    variants.push(bytes);
                }
            }
        }

        // All 8 tray variants (4 Primary + 4 Secondary) must be mutually distinct.
        for i in 0..variants.len() {
            for j in (i + 1)..variants.len() {
                assert_ne!(
                    variants[i], variants[j],
                    "tray icon variants {i} and {j} must be distinct"
                );
            }
        }

        assert!(
            SECONDARY_WINDOW_ICON_PNG.starts_with(PNG_MAGIC),
            "secondary window icon must be valid PNG"
        );
    }

    #[test]
    fn tray_and_secondary_window_icons_decode_cleanly_as_rgba() {
        for profile in ProfileId::ALL {
            for theme in [TaskbarTheme::Dark, TaskbarTheme::Light] {
                for has_unread in [false, true] {
                    let bytes = select_tray_icon_bytes(profile, theme, has_unread);
                    let image = Image::from_bytes(bytes).unwrap_or_else(|err| {
                        panic!(
                            "embedded tray PNG ({profile:?}, {theme:?}, unread={has_unread}) must decode: {err}"
                        )
                    });
                    assert_eq!(image.width(), 32, "tray icon width must be 32px");
                    assert_eq!(image.height(), 32, "tray icon height must be 32px");

                    let rgba = image.rgba();
                    assert_eq!(rgba.len(), 32 * 32 * 4);
                    // Frameless silhouette check: top-left (0, 0) and bottom-right (31, 31) corners must be transparent.
                    assert_eq!(
                        rgba[3], 0,
                        "top-left corner must be transparent for ({profile:?}, {theme:?}, unread={has_unread})"
                    );
                    assert_eq!(
                        rgba[rgba.len() - 1],
                        0,
                        "bottom-right corner must be transparent for ({profile:?}, {theme:?}, unread={has_unread})"
                    );
                }
            }
        }

        let win_icon = Image::from_bytes(SECONDARY_WINDOW_ICON_PNG)
            .unwrap_or_else(|err| panic!("secondary window icon must decode: {err}"));
        assert_eq!(win_icon.width(), 256);
        assert_eq!(win_icon.height(), 256);
    }

    #[test]
    fn profile_unread_counters_and_theme_transitions_remain_strictly_isolated() {
        let state = AppState::default();

        // Starts dark + idle for both profiles: redundant refreshes are no-ops.
        assert_eq!(state.transition_theme(TaskbarTheme::Dark), None);
        assert_eq!(
            state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, 0),
            None
        );
        assert_eq!(
            state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, 0),
            None
        );

        // Unread arrives on Primary -> Primary updates icon & tooltip, Secondary stays 0.
        assert_eq!(
            state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, 3),
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 3,
                theme_changed: false,
                icon_changed: true,
                tooltip_changed: true,
            })
        );
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 3);
        assert_eq!(state.profile(ProfileId::Secondary).unread_count(), 0);

        // Primary count increases 3 -> 5: tooltip updates, icon stays unread (no icon redraw).
        assert_eq!(
            state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, 5),
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 5,
                theme_changed: false,
                icon_changed: false,
                tooltip_changed: true,
            })
        );

        // Secondary receives 2 unread messages independently of Primary.
        assert_eq!(
            state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, 2),
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 2,
                theme_changed: false,
                icon_changed: true,
                tooltip_changed: true,
            })
        );
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 5);
        assert_eq!(state.profile(ProfileId::Secondary).unread_count(), 2);

        // Taskbar switches Dark -> Light: both profiles preserve their independent unread counts.
        assert_eq!(
            state.transition_theme(TaskbarTheme::Light),
            Some(TaskbarTheme::Light)
        );
        assert_eq!(state.transition_theme(TaskbarTheme::Light), None);
        assert!(state.profile(ProfileId::Primary).has_unread());
        assert!(state.profile(ProfileId::Secondary).has_unread());

        // Resetting Secondary runtime (disabling Account 2) clears ONLY Secondary.
        state.profile(ProfileId::Secondary).reset_runtime();
        assert_eq!(state.profile(ProfileId::Secondary).unread_count(), 0);
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 5);
    }

    #[test]
    fn low_memory_timer_is_independent_per_profile_and_cancels_early() {
        use std::sync::Arc;

        assert_eq!(LOW_MEMORY_DEBOUNCE, Duration::from_secs(60));

        let state = Arc::new(AppState::default());
        let (p_gen, p_rx) = state.profile(ProfileId::Primary).arm_memory_timer();
        let (s_gen, s_rx) = state.profile(ProfileId::Secondary).arm_memory_timer();
        assert!(
            state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(p_gen)
        );
        assert!(
            state
                .profile(ProfileId::Secondary)
                .is_memory_timer_current(s_gen)
        );

        let (done_tx, done_rx) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            let fired = wait_for_low_memory_trigger(&p_rx, LOW_MEMORY_DEBOUNCE, || {
                worker_state
                    .profile(ProfileId::Primary)
                    .is_memory_timer_current(p_gen)
            });
            let _ = done_tx.send(fired);
        });

        // Cancelling Primary's timer does NOT cancel Secondary's timer.
        let next_gen = state.profile(ProfileId::Primary).cancel_memory_timer();
        assert!(next_gen > p_gen);
        assert!(
            !state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(p_gen)
        );
        assert!(
            state
                .profile(ProfileId::Secondary)
                .is_memory_timer_current(s_gen)
        );

        let primary_fired = done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|err| panic!("cancelled timer thread must wake immediately: {err}"));
        assert!(
            !primary_fired,
            "early cancellation must not trigger low-memory mode"
        );
        assert!(handle.join().is_ok());

        // Secondary's timer still fires cleanly once its debounce elapses.
        let secondary_fired = wait_for_low_memory_trigger(&s_rx, Duration::from_millis(15), || {
            state
                .profile(ProfileId::Secondary)
                .is_memory_timer_current(s_gen)
        });
        assert!(
            secondary_fired,
            "secondary timer must remain independent of primary cancellation"
        );
    }

    #[test]
    fn rescheduling_low_memory_timer_cancels_previous_and_blocks_stale_generation() {
        use std::sync::Arc;

        let state = Arc::new(AppState::default());
        let (gen1, rx1) = state.profile(ProfileId::Primary).arm_memory_timer();

        let (done_tx, done_rx) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            let fired = wait_for_low_memory_trigger(&rx1, LOW_MEMORY_DEBOUNCE, || {
                worker_state
                    .profile(ProfileId::Primary)
                    .is_memory_timer_current(gen1)
            });
            let _ = done_tx.send(fired);
        });

        let (gen2, rx2) = state.profile(ProfileId::Primary).arm_memory_timer();
        assert!(gen2 > gen1);
        assert!(
            !state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(gen1)
        );
        assert!(
            state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(gen2)
        );

        let first_fired = done_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|err| panic!("superseded timer must wake immediately: {err}"));
        assert!(!first_fired, "superseded timer must not fire");
        assert!(handle.join().is_ok());

        let second_fired = wait_for_low_memory_trigger(&rx2, Duration::from_millis(15), || {
            state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(gen2)
        });
        assert!(second_fired, "latest timer must fire after debounce");

        let (gen3, rx3) = state.profile(ProfileId::Primary).arm_memory_timer();
        let fired_after_stale =
            wait_for_low_memory_trigger(&rx3, Duration::from_millis(10), || {
                let _ = state.profile(ProfileId::Primary).cancel_memory_timer();
                state
                    .profile(ProfileId::Primary)
                    .is_memory_timer_current(gen3)
            });
        assert!(
            !fired_after_stale,
            "stale generation must not fire even after timeout"
        );
    }

    #[test]
    fn repeated_secondary_enable_disable_cycles_reset_only_secondary_runtime_state() {
        use std::sync::Arc;

        let state = Arc::new(AppState::with_secondary_enabled(false));
        assert!(!state.secondary_enabled.load(Ordering::Acquire));

        // Populate Primary with active runtime state across all fields.
        let _ = state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, 4);
        state
            .profile(ProfileId::Primary)
            .pending_state_restore
            .store(true, Ordering::Release);
        state
            .profile(ProfileId::Primary)
            .allow_offline_fallback
            .store(true, Ordering::Release);
        let (p_gen, _p_rx) = state.profile(ProfileId::Primary).arm_memory_timer();

        for cycle in 0..5 {
            // Enable Secondary & populate its runtime state through the serialized coordinator.
            assert!(state.secondary_lifecycle().enqueue_toggle(true));
            state.secondary_lifecycle().run_worker(|desired| {
                assert!(desired);
                state.profile(ProfileId::Secondary).reset_runtime();
                state.secondary_enabled.store(true, Ordering::Release);
            });
            let _ = state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, cycle + 1);
            state
                .profile(ProfileId::Secondary)
                .pending_state_restore
                .store(true, Ordering::Release);
            state
                .profile(ProfileId::Secondary)
                .allow_offline_fallback
                .store(true, Ordering::Release);
            let (s_gen, s_rx) = state.profile(ProfileId::Secondary).arm_memory_timer();

            let (done_tx, done_rx) = mpsc::channel();
            let worker_state = Arc::clone(&state);
            let handle = std::thread::spawn(move || {
                let fired = wait_for_low_memory_trigger(&s_rx, LOW_MEMORY_DEBOUNCE, || {
                    worker_state
                        .profile(ProfileId::Secondary)
                        .is_memory_timer_current(s_gen)
                });
                let _ = done_tx.send(fired);
            });

            // Disable Secondary: reset_runtime must cancel Secondary's timer and clear all transient flags.
            state.secondary_enabled.store(false, Ordering::Release);
            state.profile(ProfileId::Secondary).reset_runtime();

            let fired = done_rx
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_else(|err| {
                    panic!("disable must wake Secondary timer immediately: {err}")
                });
            assert!(
                !fired,
                "disabling Secondary must cancel its pending low-memory timer"
            );
            assert!(handle.join().is_ok());

            assert!(!state.secondary_enabled.load(Ordering::Acquire));
            assert_eq!(state.profile(ProfileId::Secondary).unread_count(), 0);
            assert!(
                !state
                    .profile(ProfileId::Secondary)
                    .pending_state_restore
                    .load(Ordering::Acquire)
            );
            assert!(
                !state
                    .profile(ProfileId::Secondary)
                    .allow_offline_fallback
                    .load(Ordering::Acquire)
            );

            // Primary runtime state must remain completely untouched across every cycle.
            assert_eq!(state.profile(ProfileId::Primary).unread_count(), 4);
            assert!(
                state
                    .profile(ProfileId::Primary)
                    .pending_state_restore
                    .load(Ordering::Acquire)
            );
            assert!(
                state
                    .profile(ProfileId::Primary)
                    .allow_offline_fallback
                    .load(Ordering::Acquire)
            );
            assert!(
                state
                    .profile(ProfileId::Primary)
                    .is_memory_timer_current(p_gen)
            );
        }
    }

    #[test]
    fn pending_state_restore_tracks_each_profile_independently_on_minimized_boot() {
        // When secondary_enabled = false, only Primary starts with pending_state_restore = true.
        let single_state = AppState::with_secondary_enabled(false);
        assert!(!single_state.any_pending_state_restore());
        single_state
            .profile(ProfileId::Primary)
            .pending_state_restore
            .store(true, Ordering::Release);
        assert!(single_state.any_pending_state_restore());
        assert!(
            single_state
                .profile(ProfileId::Primary)
                .pending_state_restore
                .swap(false, Ordering::AcqRel)
        );
        assert!(!single_state.any_pending_state_restore());

        // When secondary_enabled = true on --minimized boot, both profiles defer MAXIMIZED restore.
        let dual_state = AppState::with_secondary_enabled(true);
        for profile in ProfileId::ALL {
            dual_state
                .profile(profile)
                .pending_state_restore
                .store(true, Ordering::Release);
        }
        assert!(dual_state.any_pending_state_restore());

        // Showing Primary consumes ONLY Primary's deferred restore; Secondary still guards save_window_state.
        assert!(
            dual_state
                .profile(ProfileId::Primary)
                .pending_state_restore
                .swap(false, Ordering::AcqRel)
        );
        assert!(
            dual_state.any_pending_state_restore(),
            "unrestored Secondary must still guard global save_window_state"
        );

        // Disabling Secondary resets its runtime state and immediately unblocks Primary saves.
        dual_state.profile(ProfileId::Secondary).reset_runtime();
        assert!(!dual_state.any_pending_state_restore());
    }

    #[test]
    fn primary_relaunch_restore_leaves_secondary_deferred_state_and_timer_untouched() {
        let state = AppState::with_secondary_enabled(true);

        // Simulate --minimized startup for both profiles.
        for profile in ProfileId::ALL {
            state
                .profile(profile)
                .pending_state_restore
                .store(true, Ordering::Release);
        }
        let (p_gen, _p_rx) = state.profile(ProfileId::Primary).arm_memory_timer();
        let (s_gen, s_rx) = state.profile(ProfileId::Secondary).arm_memory_timer();

        // Simulate single-instance relaunch focusing Primary only.
        let _ = state.profile(ProfileId::Primary).cancel_memory_timer();
        let consumed_primary = state
            .profile(ProfileId::Primary)
            .pending_state_restore
            .swap(false, Ordering::AcqRel);
        assert!(consumed_primary);
        assert!(
            !state
                .profile(ProfileId::Primary)
                .is_memory_timer_current(p_gen)
        );

        // Secondary must remain completely untouched: deferred restore intact and timer still valid.
        assert!(
            state
                .profile(ProfileId::Secondary)
                .pending_state_restore
                .load(Ordering::Acquire)
        );
        assert!(
            state
                .profile(ProfileId::Secondary)
                .is_memory_timer_current(s_gen)
        );
        let secondary_fired = wait_for_low_memory_trigger(&s_rx, Duration::from_millis(15), || {
            state
                .profile(ProfileId::Secondary)
                .is_memory_timer_current(s_gen)
        });
        assert!(
            secondary_fired,
            "Primary relaunch must not cancel Secondary's low-memory timer"
        );
    }

    #[test]
    fn document_title_pipeline_tracks_independent_badges_and_duskbox_2_tooltips_across_profiles() {
        let state = AppState::with_secondary_enabled(true);

        // 1. Primary receives "(3) Messenger" -> Primary unread, Secondary stays idle "DuskBox [2]".
        let p_count = crate::unread::parse_unread_count("(3) Messenger").unwrap_or(0);
        let p_tx = state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, p_count);
        assert_eq!(
            p_tx,
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 3,
                theme_changed: false,
                icon_changed: true,
                tooltip_changed: true,
            })
        );
        assert_eq!(
            ProfileId::Primary
                .format_tray_tooltip(state.profile(ProfileId::Primary).unread_count()),
            "DuskBox — 3 unread messages"
        );
        assert_eq!(
            ProfileId::Secondary
                .format_tray_tooltip(state.profile(ProfileId::Secondary).unread_count()),
            "DuskBox [2]"
        );

        // 2. Secondary receives "(20+) Facebook" -> independent count and DuskBox [2] tooltip.
        let s_count = crate::unread::parse_unread_count("(20+) Facebook").unwrap_or(0);
        let s_tx = state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, s_count);
        assert_eq!(
            s_tx,
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 20,
                theme_changed: false,
                icon_changed: true,
                tooltip_changed: true,
            })
        );
        assert_eq!(
            ProfileId::Secondary
                .format_tray_tooltip(state.profile(ProfileId::Secondary).unread_count()),
            "DuskBox [2] — 20 unread messages"
        );
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 3);
        assert_ne!(
            select_tray_icon_bytes(ProfileId::Primary, TaskbarTheme::Dark, true),
            select_tray_icon_bytes(ProfileId::Secondary, TaskbarTheme::Dark, true)
        );

        // 3. Secondary clears back to "Messenger" -> Secondary idle, Primary remains at 3.
        let s_clear = crate::unread::parse_unread_count("Messenger").unwrap_or(0);
        let s_clear_tx = state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, s_clear);
        assert_eq!(
            s_clear_tx,
            Some(UnreadTransition {
                theme: TaskbarTheme::Dark,
                unread_count: 0,
                theme_changed: false,
                icon_changed: true,
                tooltip_changed: true,
            })
        );
        assert_eq!(
            ProfileId::Secondary
                .format_tray_tooltip(state.profile(ProfileId::Secondary).unread_count()),
            "DuskBox [2]"
        );
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 3);

        // 4. Secondary offline fallback title ("DuskBox — Offline") produces no unread count,
        //    while an OS theme switch Dark -> Light during a 0 -> 0 title event updates icons only.
        let s_offline = crate::unread::parse_unread_count("DuskBox — Offline").unwrap_or(0);
        assert_eq!(s_offline, 0);
        let theme_tx =
            state.transition_unread(ProfileId::Secondary, TaskbarTheme::Light, s_offline);
        assert_eq!(
            theme_tx,
            Some(UnreadTransition {
                theme: TaskbarTheme::Light,
                unread_count: 0,
                theme_changed: true,
                icon_changed: true,
                tooltip_changed: false,
            })
        );
        assert_eq!(state.profile(ProfileId::Primary).unread_count(), 3);
        assert_eq!(state.profile(ProfileId::Secondary).unread_count(), 0);
    }

    #[test]
    fn secondary_lifecycle_coalesces_queued_toggles_before_worker_drains() {
        let coordinator = SecondaryLifecycleCoordinator::default();

        // Rapid Enable -> Disable -> Enable before the worker executes a single step.
        assert!(coordinator.enqueue_toggle(true));
        assert!(!coordinator.enqueue_toggle(false));
        assert!(!coordinator.enqueue_toggle(true));
        assert!(coordinator.has_pending_toggle());

        let mut applied = Vec::new();
        coordinator.run_worker(|desired| applied.push(desired));

        assert_eq!(applied, vec![true]);
        assert!(!coordinator.has_pending_toggle());

        // Worker exited cleanly; next burst (Enable -> Disable) spawns a new worker and coalesces.
        assert!(coordinator.enqueue_toggle(true));
        assert!(!coordinator.enqueue_toggle(false));

        applied.clear();
        coordinator.run_worker(|desired| applied.push(desired));
        assert_eq!(applied, vec![false]);
    }

    #[test]
    fn secondary_lifecycle_serializes_concurrent_toggles_and_converges_to_latest() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let coordinator = Arc::new(SecondaryLifecycleCoordinator::default());
        let active_workers = Arc::new(AtomicUsize::new(0));
        let max_concurrency = Arc::new(AtomicUsize::new(0));
        let final_state = Arc::new(AtomicBool::new(false));
        let executed_count = Arc::new(AtomicUsize::new(0));

        // Drive alternating rapid toggles ending in `true`, then another burst ending in `false`.
        for final_desired in [true, false] {
            let mut join_handles = Vec::new();
            let sequence = [
                true,
                false,
                true,
                false,
                true,
                false,
                true,
                !final_desired,
                final_desired,
            ];

            for desired in sequence {
                if coordinator.enqueue_toggle(desired) {
                    let c = Arc::clone(&coordinator);
                    let active = Arc::clone(&active_workers);
                    let max_c = Arc::clone(&max_concurrency);
                    let out = Arc::clone(&final_state);
                    let count = Arc::clone(&executed_count);
                    join_handles.push(std::thread::spawn(move || {
                        c.run_worker(|target| {
                            let now = active.fetch_add(1, Ordering::AcqRel) + 1;
                            max_c.fetch_max(now, Ordering::AcqRel);
                            std::thread::sleep(Duration::from_millis(5));
                            out.store(target, Ordering::Release);
                            count.fetch_add(1, Ordering::AcqRel);
                            active.fetch_sub(1, Ordering::AcqRel);
                        });
                    }));
                }
            }

            for handle in join_handles {
                assert!(handle.join().is_ok());
            }

            assert_eq!(
                final_state.load(Ordering::Acquire),
                final_desired,
                "lifecycle worker must always converge on the latest desired state"
            );
            assert_eq!(
                max_concurrency.load(Ordering::Acquire),
                1,
                "at most one lifecycle transition may execute at any instant"
            );
            assert!(
                executed_count.load(Ordering::Acquire) > 0,
                "at least one transition must execute"
            );
            assert!(!coordinator.has_pending_toggle());
        }
    }

    #[test]
    fn secondary_teardown_wait_handles_prompt_sync_delayed_removal_and_timeout() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let coordinator = Arc::new(SecondaryLifecycleCoordinator::default());

        // 1. Prompt async WindowEvent::Destroyed with brief Tauri window-map removal lag.
        let before_gen = coordinator.begin_teardown();
        assert!(coordinator.is_teardown_pending());

        let notifier = Arc::clone(&coordinator);
        let notify_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            assert!(notifier.notify_window_destroyed());
        });

        let polls = AtomicUsize::new(0);
        let completed = coordinator.wait_for_teardown(before_gen, Duration::from_secs(2), || {
            // Simulate Tauri removing `"secondary"` from its window map two polls after event.
            polls.fetch_add(1, Ordering::AcqRel) < 2
        });
        assert!(completed);
        assert!(!coordinator.is_teardown_pending());
        assert!(polls.load(Ordering::Acquire) >= 3);
        assert!(notify_thread.join().is_ok());

        // 2. Synchronous WindowEvent::Destroyed firing before wait_for_teardown begins.
        let before_sync = coordinator.begin_teardown();
        assert!(coordinator.notify_window_destroyed());
        assert!(coordinator.wait_for_teardown(before_sync, Duration::from_secs(2), || false));
        assert!(!coordinator.is_teardown_pending());

        // 3. Bounded fallback timeout when WindowEvent::Destroyed never arrives (no deadlock).
        let before_timeout = coordinator.begin_teardown();
        let start = Instant::now();
        let timed_out_result =
            coordinator.wait_for_teardown(before_timeout, Duration::from_millis(35), || true);
        let elapsed = start.elapsed();
        assert!(!timed_out_result);
        assert!(
            elapsed < Duration::from_secs(1),
            "bounded wait must return promptly after timeout, took {elapsed:?}"
        );
        assert!(
            coordinator.is_teardown_pending(),
            "timed-out teardown must stay marked pending until Destroyed arrives or window vanishes"
        );

        // Late WindowEvent::Destroyed clears the pending marker cleanly.
        assert!(coordinator.notify_window_destroyed());
        assert!(!coordinator.is_teardown_pending());
        // Subsequent unexpected Destroyed reports was_expected_teardown = false.
        assert!(!coordinator.notify_window_destroyed());
    }

    #[test]
    fn secondary_lifecycle_worker_resets_active_flag_on_panic_unwind() {
        let coordinator = SecondaryLifecycleCoordinator::default();
        assert!(coordinator.enqueue_toggle(true));

        let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            coordinator.run_worker(|_| {
                panic!("simulated worker unwind");
            });
        }));
        assert!(panic_result.is_err());

        // WorkerActiveGuard must have released `worker_active` so subsequent toggles can spawn.
        assert!(coordinator.enqueue_toggle(false));
        let mut recovered = Vec::new();
        coordinator.run_worker(|desired| recovered.push(desired));
        assert_eq!(recovered, vec![false]);
    }
}
