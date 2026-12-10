use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindow};
use tauri_plugin_window_state::{AppHandleExt as WindowStateAppExt, StateFlags, WindowExt};
use url::Url;

use crate::bubble::{
    self, NormalWindowSnapshot, POPOVER_LOGICAL_HEIGHT, POPOVER_LOGICAL_WIDTH,
    PopoverGeometryTracker, ScreenPoint, ScreenSize,
};
use crate::bubble_win::{BubbleManager, BubbleRuntimeBridge};
use crate::config::{self, AppConfig};
use crate::nav_gate;
use crate::platform_win::{self, CallPermissions, MemoryTarget, TaskbarTheme};
use crate::profile::{
    CallWindowTracker, PRIMARY_TRAY_ID, PRIMARY_WINDOW_LABEL, ProfileId, SECONDARY_TRAY_ID,
};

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
const MENU_PRIMARY_TOGGLE_BUBBLE: &str = "primary:toggle_bubble";
const MENU_PRIMARY_TOGGLE_SECONDARY: &str = "primary:toggle_secondary";
const MENU_PRIMARY_CALL_PERMISSIONS: &str = "primary:call_permissions";
const MENU_PRIMARY_ALLOW_MICROPHONE: &str = "primary:allow_microphone";
const MENU_PRIMARY_ALLOW_CAMERA: &str = "primary:allow_camera";
const MENU_PRIMARY_AUTOSTART: &str = "primary:autostart";
const MENU_PRIMARY_SAFE_MODE: &str = "primary:safe_mode";
const MENU_PRIMARY_RELOAD_MESSAGES: &str = "primary:reload_messages";
const MENU_PRIMARY_CHECK_UPDATES: &str = "primary:check_updates";
const MENU_PRIMARY_QUIT: &str = "primary:quit";

const MENU_SECONDARY_TOGGLE_VISIBILITY: &str = "secondary:toggle_visibility";
const MENU_SECONDARY_TOGGLE_BUBBLE: &str = "secondary:toggle_bubble";
const MENU_SECONDARY_CALL_PERMISSIONS: &str = "secondary:call_permissions";
const MENU_SECONDARY_ALLOW_MICROPHONE: &str = "secondary:allow_microphone";
const MENU_SECONDARY_ALLOW_CAMERA: &str = "secondary:allow_camera";
const MENU_SECONDARY_RELOAD_MESSAGES: &str = "secondary:reload_messages";
const MENU_SECONDARY_DISABLE: &str = "secondary:disable";

/// Distinguishes microphone vs camera toggles inside each profile's `Call Permissions` submenu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallMediaKind {
    Microphone,
    Camera,
}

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

/// Independent per-profile runtime state (tray unread tracking, memory timer, bubble bridge,
/// and Compact Popover vs Normal window geometry protection).
pub struct ProfileState {
    pub unread_count: AtomicU32,
    pub pending_state_restore: AtomicBool,
    pub allow_offline_fallback: AtomicBool,
    memory_timer_gen: AtomicU64,
    memory_cancel: Mutex<Option<mpsc::Sender<()>>>,
    bubble_bridge: Arc<BubbleRuntimeBridge>,
    popover_geometry: Mutex<PopoverGeometryTracker>,
    /// Preserves window-state save protection across `reset_runtime()` if a profile window
    /// vanished or failed hidden normal-bounds restoration while in Compact Popover Mode.
    unrestored_popover_cache_guard: AtomicBool,
    last_normal_bounds: Mutex<Option<(i32, i32, u32, u32)>>,
    bubble_menu_toggle: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    allow_microphone: AtomicBool,
    allow_camera: AtomicBool,
    mic_menu_toggle: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    cam_menu_toggle: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    call_windows: Mutex<CallWindowTracker>,
}

impl Default for ProfileState {
    fn default() -> Self {
        Self {
            unread_count: AtomicU32::new(0),
            pending_state_restore: AtomicBool::new(false),
            allow_offline_fallback: AtomicBool::new(false),
            memory_timer_gen: AtomicU64::new(0),
            memory_cancel: Mutex::new(None),
            bubble_bridge: Arc::new(BubbleRuntimeBridge::new(true)),
            popover_geometry: Mutex::new(PopoverGeometryTracker::default()),
            unrestored_popover_cache_guard: AtomicBool::new(false),
            last_normal_bounds: Mutex::new(None),
            bubble_menu_toggle: Mutex::new(None),
            allow_microphone: AtomicBool::new(false),
            allow_camera: AtomicBool::new(false),
            mic_menu_toggle: Mutex::new(None),
            cam_menu_toggle: Mutex::new(None),
            call_windows: Mutex::new(CallWindowTracker::default()),
        }
    }
}

impl ProfileState {
    fn lock_memory_cancel(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Sender<()>>> {
        match self.memory_cancel.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_popover_geometry(&self) -> std::sync::MutexGuard<'_, PopoverGeometryTracker> {
        match self.popover_geometry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_normal_bounds(&self) -> std::sync::MutexGuard<'_, Option<(i32, i32, u32, u32)>> {
        match self.last_normal_bounds.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_bubble_menu_toggle(
        &self,
    ) -> std::sync::MutexGuard<'_, Option<CheckMenuItem<tauri::Wry>>> {
        match self.bubble_menu_toggle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_mic_menu_toggle(&self) -> std::sync::MutexGuard<'_, Option<CheckMenuItem<tauri::Wry>>> {
        match self.mic_menu_toggle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_cam_menu_toggle(&self) -> std::sync::MutexGuard<'_, Option<CheckMenuItem<tauri::Wry>>> {
        match self.cam_menu_toggle.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_call_windows(&self) -> std::sync::MutexGuard<'_, CallWindowTracker> {
        match self.call_windows.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Returns this profile's live microphone & camera permission flags.
    #[must_use]
    pub fn call_permissions(&self) -> CallPermissions {
        CallPermissions {
            allow_microphone: self.allow_microphone.load(Ordering::Acquire),
            allow_camera: self.allow_camera.load(Ordering::Acquire),
        }
    }

    /// Updates this profile's cached call permission atomic flag.
    pub fn set_call_permission_flag(&self, media: CallMediaKind, allowed: bool) {
        match media {
            CallMediaKind::Microphone => self.allow_microphone.store(allowed, Ordering::Release),
            CallMediaKind::Camera => self.allow_camera.store(allowed, Ordering::Release),
        }
    }

    fn set_call_permission_menu_toggles(
        &self,
        mic: Option<CheckMenuItem<tauri::Wry>>,
        cam: Option<CheckMenuItem<tauri::Wry>>,
    ) {
        *self.lock_mic_menu_toggle() = mic;
        *self.lock_cam_menu_toggle() = cam;
    }

    /// Synchronizes this profile's `Allow Microphone` / `Allow Camera` tray menu checkbox.
    pub fn sync_call_permission_menu_checked(&self, media: CallMediaKind, enabled: bool) {
        let guard = match media {
            CallMediaKind::Microphone => self.lock_mic_menu_toggle(),
            CallMediaKind::Camera => self.lock_cam_menu_toggle(),
        };
        if let Some(item) = guard.as_ref()
            && let Err(err) = item.set_checked(enabled)
        {
            eprintln!("DuskBox: failed to sync Call Permissions menu checkbox ({media:?}): {err}");
        }
    }

    /// Reconciles live call windows and allocates the next unique label for `profile`, returning
    /// `None` if [`crate::profile::MAX_CALL_WINDOWS_PER_PROFILE`] windows are already open.
    #[must_use]
    pub fn try_allocate_call_window<F>(&self, profile: ProfileId, is_live: F) -> Option<String>
    where
        F: FnMut(&str) -> bool,
    {
        let mut tracker = self.lock_call_windows();
        tracker.retain_live(is_live);
        tracker.try_allocate(profile)
    }

    /// Releases a managed call window label when its window is destroyed or fails to build.
    pub fn release_call_window(&self, label: &str) -> bool {
        self.lock_call_windows().release(label)
    }

    /// Returns a snapshot of currently tracked managed call window labels for this profile.
    #[must_use]
    pub fn active_call_windows(&self) -> Vec<String> {
        self.lock_call_windows().active_labels()
    }

    /// Clears tracked managed call window labels after destroying them.
    pub fn clear_call_windows(&self) {
        self.lock_call_windows().clear();
    }

    /// Returns this profile's shared lock-free bubble runtime bridge.
    #[must_use]
    pub fn bubble_bridge(&self) -> Arc<BubbleRuntimeBridge> {
        Arc::clone(&self.bubble_bridge)
    }

    /// Sets or clears the live Win32 HWND used for coupled dragging in Compact Popover Mode.
    pub fn set_popover_hwnd(&self, raw_hwnd: isize) {
        self.bubble_bridge
            .popover_hwnd
            .store(raw_hwnd, Ordering::Release);
    }

    /// Returns `true` while this profile's window is actively open in Compact Popover Mode.
    #[must_use]
    pub fn is_compact_popover(&self) -> bool {
        self.lock_popover_geometry().is_compact_popover()
    }

    /// Returns `true` when this profile currently holds compact popover geometry (or an
    /// unrestored popover cache entry) that must not be persisted over normal desktop bounds by
    /// `tauri-plugin-window-state`.
    #[must_use]
    pub fn blocks_window_state_save(&self) -> bool {
        self.lock_popover_geometry().blocks_window_state_save()
            || self.unrestored_popover_cache_guard.load(Ordering::Acquire)
    }

    /// Marks that `tauri-plugin-window-state`'s in-memory cache for this profile may still contain
    /// compact popover bounds after window teardown (persists across `reset_runtime()` until the
    /// profile window is cleanly re-created and restored).
    pub fn mark_unrestored_popover_cache_guard(&self) {
        self.unrestored_popover_cache_guard
            .store(true, Ordering::Release);
    }

    /// Clears any lingering unrestored popover cache guard once normal window state is restored.
    pub fn clear_unrestored_popover_cache_guard(&self) {
        self.unrestored_popover_cache_guard
            .store(false, Ordering::Release);
    }

    /// Extracts the saved normal desktop snapshot when a profile is being destroyed while still
    /// carrying compact popover geometry, clearing the live popover HWND and active popover mode.
    #[must_use]
    pub fn prepare_hidden_normal_restore(&self) -> Option<NormalWindowSnapshot> {
        self.set_popover_hwnd(0);
        let mut tracker = self.lock_popover_geometry();
        if !tracker.blocks_window_state_save() {
            return None;
        }
        let snapshot = tracker.enter_normal_mode();
        drop(tracker);
        snapshot.or_else(|| {
            self.last_normal_bounds()
                .map(|(x, y, width, height)| NormalWindowSnapshot {
                    x,
                    y,
                    width: width.max(420),
                    height: height.max(560),
                    maximized: false,
                })
        })
    }

    /// Records the latest unmaximized normal desktop window bounds for snapshot restoration.
    pub fn record_normal_bounds(&self, x: i32, y: i32, width: u32, height: u32) {
        if width > 0 && height > 0 {
            *self.lock_normal_bounds() = Some((x, y, width, height));
        }
    }

    /// Returns the most recently observed unmaximized normal desktop bounds, if any.
    #[must_use]
    pub fn last_normal_bounds(&self) -> Option<(i32, i32, u32, u32)> {
        *self.lock_normal_bounds()
    }

    /// Transitions into Compact Popover Mode, snapshotting normal bounds if not already saved.
    pub fn begin_compact_popover(&self, snapshot: NormalWindowSnapshot) -> bool {
        self.lock_popover_geometry().begin_compact_popover(snapshot)
    }

    /// Marks an active Compact Popover as hidden to tray while keeping normal snapshot protected.
    pub fn exit_popover_to_tray(&self) -> bool {
        self.lock_popover_geometry().exit_popover_to_tray()
    }

    /// Exits Compact Popover Mode back to Normal desktop mode, returning any snapshot to restore.
    pub fn enter_normal_mode(&self) -> Option<NormalWindowSnapshot> {
        self.lock_popover_geometry().enter_normal_mode()
    }

    fn set_bubble_menu_toggle(&self, item: Option<CheckMenuItem<tauri::Wry>>) {
        *self.lock_bubble_menu_toggle() = item;
    }

    /// Synchronizes this profile's `Floating Bubble` tray menu checkbox with runtime state.
    pub fn sync_bubble_menu_checked(&self, enabled: bool) {
        let guard = self.lock_bubble_menu_toggle();
        if let Some(item) = guard.as_ref()
            && let Err(err) = item.set_checked(enabled)
        {
            eprintln!("DuskBox: failed to sync Floating Bubble menu checkbox: {err}");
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
        self.bubble_bridge.unread_count.store(0, Ordering::Release);
        self.bubble_bridge.popover_hwnd.store(0, Ordering::Release);
        self.pending_state_restore.store(false, Ordering::Release);
        self.allow_offline_fallback.store(false, Ordering::Release);
        self.lock_popover_geometry().reset();
        *self.lock_normal_bounds() = None;
        self.clear_call_windows();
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
    config: Mutex<AppConfig>,
    bubbles: BubbleManager,
    secondary_lifecycle: SecondaryLifecycleCoordinator,
    secondary_menu_toggle: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

impl AppState {
    /// Creates an [`AppState`] pre-populated with the persisted `secondary_enabled` flag.
    #[must_use]
    pub fn with_secondary_enabled(secondary_enabled: bool) -> Self {
        Self::from_config(AppConfig {
            secondary_enabled,
            ..AppConfig::default()
        })
    }

    /// Creates an [`AppState`] initialized from a full persisted [`AppConfig`].
    #[must_use]
    pub fn from_config(app_config: AppConfig) -> Self {
        let state = Self {
            config: Mutex::new(app_config),
            ..Self::default()
        };
        state
            .secondary_enabled
            .store(app_config.secondary_enabled, Ordering::Release);
        for profile in ProfileId::ALL {
            let prof = state.profile(profile);
            prof.allow_microphone
                .store(app_config.allow_microphone(profile), Ordering::Release);
            prof.allow_camera
                .store(app_config.allow_camera(profile), Ordering::Release);
        }
        state.sync_snap_to_edge_bridges(app_config.bubble_snap_to_edge);
        state
    }

    fn lock_config(&self) -> std::sync::MutexGuard<'_, AppConfig> {
        match self.config.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Returns a consistent snapshot of the persisted [`AppConfig`].
    #[must_use]
    pub fn config_snapshot(&self) -> AppConfig {
        *self.lock_config()
    }

    /// Atomically mutates the in-memory [`AppConfig`] and persists it to disk under a single lock
    /// so concurrent updates (e.g. bubble drag + Account 2 toggle) can never clobber each other.
    pub fn update_config<F>(&self, app: &AppHandle, mutate: F) -> Result<AppConfig, String>
    where
        F: FnOnce(&mut AppConfig),
    {
        let mut guard = self.lock_config();
        mutate(&mut guard);
        let snapshot = *guard;
        config::save_app_config(app, &snapshot)?;
        Ok(snapshot)
    }

    /// Synchronizes the cached `snap_to_edge` atomic flag on both profiles' bubble bridges.
    pub fn sync_snap_to_edge_bridges(&self, enabled: bool) {
        for profile in ProfileId::ALL {
            self.profile(profile)
                .bubble_bridge
                .snap_to_edge
                .store(enabled, Ordering::Release);
        }
    }

    /// Returns the independent [`ProfileState`] for `profile`.
    #[must_use]
    pub fn profile(&self, profile: ProfileId) -> &ProfileState {
        &self.profiles[profile.index()]
    }

    /// Returns the native Win32 floating bubble manager.
    #[must_use]
    pub fn bubbles(&self) -> &BubbleManager {
        &self.bubbles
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

    /// Returns `true` if any profile has deferred `--minimized` restoration OR active/un-restored
    /// compact popover geometry, preventing `tauri-plugin-window-state` from overwriting saved
    /// normal desktop geometry (including on quit).
    #[must_use]
    pub fn any_protected_window_geometry(&self) -> bool {
        ProfileId::ALL.iter().any(|&p| {
            let prof = self.profile(p);
            prof.pending_state_restore.load(Ordering::Acquire) || prof.blocks_window_state_save()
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
        self.profile(profile)
            .bubble_bridge
            .unread_count
            .store(unread_count, Ordering::Release);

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
pub fn setup_primary_tray(
    app: &AppHandle,
    secondary_enabled: bool,
    primary_bubble_enabled: bool,
) -> tauri::Result<()> {
    let initial_theme = platform_win::detect_taskbar_theme();
    if let Some(state) = app.try_state::<AppState>() {
        state
            .taskbar_is_light
            .store(initial_theme == TaskbarTheme::Light, Ordering::Release);
    }

    let autostart_enabled = platform_win::is_autostart_enabled();
    let primary_perms = app
        .try_state::<AppState>()
        .map(|state| state.profile(ProfileId::Primary).call_permissions())
        .unwrap_or_default();

    let toggle_item = MenuItem::with_id(
        app,
        MENU_PRIMARY_TOGGLE_VISIBILITY,
        "Show / Hide DuskBox",
        true,
        None::<&str>,
    )?;
    let bubble_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_TOGGLE_BUBBLE,
        "Floating Bubble",
        true,
        primary_bubble_enabled,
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
    let mic_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_ALLOW_MICROPHONE,
        "Allow Microphone",
        true,
        primary_perms.allow_microphone,
        None::<&str>,
    )?;
    let cam_item = CheckMenuItem::with_id(
        app,
        MENU_PRIMARY_ALLOW_CAMERA,
        "Allow Camera",
        true,
        primary_perms.allow_camera,
        None::<&str>,
    )?;
    let call_permissions_submenu = Submenu::with_id_and_items(
        app,
        MENU_PRIMARY_CALL_PERMISSIONS,
        "Call Permissions",
        true,
        &[&mic_item, &cam_item],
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
            &bubble_item,
            &secondary_item,
            &call_permissions_submenu,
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
        let primary_state = state.profile(ProfileId::Primary);
        primary_state.set_bubble_menu_toggle(Some(bubble_item.clone()));
        primary_state
            .set_call_permission_menu_toggles(Some(mic_item.clone()), Some(cam_item.clone()));
    }

    let initial_icon = Image::from_bytes(select_tray_icon_bytes(
        ProfileId::Primary,
        initial_theme,
        false,
    ))?;
    let bubble_handle = bubble_item.clone();
    let secondary_handle = secondary_item.clone();
    let mic_handle = mic_item.clone();
    let cam_handle = cam_item.clone();
    let autostart_handle = autostart_item.clone();
    let safe_mode_handle = safe_mode_item.clone();

    TrayIconBuilder::with_id(PRIMARY_TRAY_ID)
        .icon(initial_icon)
        .tooltip(ProfileId::Primary.window_title())
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            MENU_PRIMARY_TOGGLE_VISIBILITY => toggle_profile_visibility(app, ProfileId::Primary),
            MENU_PRIMARY_TOGGLE_BUBBLE => {
                let desired = bubble_handle.is_checked().unwrap_or_else(|_| {
                    app.try_state::<AppState>()
                        .is_none_or(|state| !state.bubbles().is_running(ProfileId::Primary))
                });
                crate::set_bubble_enabled(app, ProfileId::Primary, desired);
            }
            MENU_PRIMARY_TOGGLE_SECONDARY => {
                let desired = secondary_handle.is_checked().unwrap_or_else(|_| {
                    app.try_state::<AppState>()
                        .is_none_or(|state| !state.secondary_enabled.load(Ordering::Acquire))
                });
                crate::set_secondary_enabled(app, desired);
            }
            MENU_PRIMARY_ALLOW_MICROPHONE => {
                handle_call_permission_toggle(
                    app,
                    ProfileId::Primary,
                    CallMediaKind::Microphone,
                    &mic_handle,
                );
            }
            MENU_PRIMARY_ALLOW_CAMERA => {
                handle_call_permission_toggle(
                    app,
                    ProfileId::Primary,
                    CallMediaKind::Camera,
                    &cam_handle,
                );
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
                destroy_all_bubbles(app);
                destroy_all_call_windows(app);
                if app
                    .try_state::<AppState>()
                    .is_some_and(|state| state.any_protected_window_geometry())
                {
                    // Skip `RunEvent::Exit` so `tauri-plugin-window-state` never overwrites
                    // saved normal desktop geometry with compact popover or un-restored bounds.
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
    let (unread_count, secondary_bubble_enabled, secondary_perms) = app
        .try_state::<AppState>()
        .map_or((0, false, CallPermissions::default()), |state| {
            let cfg = state.config_snapshot();
            (
                state.profile(ProfileId::Secondary).unread_count(),
                cfg.bubble_enabled(ProfileId::Secondary),
                state.profile(ProfileId::Secondary).call_permissions(),
            )
        });
    let has_unread = unread_count > 0;

    let toggle_item = MenuItem::with_id(
        app,
        MENU_SECONDARY_TOGGLE_VISIBILITY,
        "Show / Hide Account 2",
        true,
        None::<&str>,
    )?;
    let bubble_item = CheckMenuItem::with_id(
        app,
        MENU_SECONDARY_TOGGLE_BUBBLE,
        "Floating Bubble",
        true,
        secondary_bubble_enabled,
        None::<&str>,
    )?;
    let mic_item = CheckMenuItem::with_id(
        app,
        MENU_SECONDARY_ALLOW_MICROPHONE,
        "Allow Microphone",
        true,
        secondary_perms.allow_microphone,
        None::<&str>,
    )?;
    let cam_item = CheckMenuItem::with_id(
        app,
        MENU_SECONDARY_ALLOW_CAMERA,
        "Allow Camera",
        true,
        secondary_perms.allow_camera,
        None::<&str>,
    )?;
    let call_permissions_submenu = Submenu::with_id_and_items(
        app,
        MENU_SECONDARY_CALL_PERMISSIONS,
        "Call Permissions",
        true,
        &[&mic_item, &cam_item],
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
        &[
            &toggle_item,
            &bubble_item,
            &call_permissions_submenu,
            &reload_item,
            &separator,
            &disable_item,
        ],
    )?;

    if let Some(state) = app.try_state::<AppState>() {
        let secondary_state = state.profile(ProfileId::Secondary);
        secondary_state.set_bubble_menu_toggle(Some(bubble_item.clone()));
        secondary_state
            .set_call_permission_menu_toggles(Some(mic_item.clone()), Some(cam_item.clone()));
    }

    let initial_icon = Image::from_bytes(select_tray_icon_bytes(
        ProfileId::Secondary,
        current_theme,
        has_unread,
    ))?;
    let bubble_handle = bubble_item.clone();
    let mic_handle = mic_item.clone();
    let cam_handle = cam_item.clone();

    TrayIconBuilder::with_id(SECONDARY_TRAY_ID)
        .icon(initial_icon)
        .tooltip(ProfileId::Secondary.format_tray_tooltip(unread_count))
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            MENU_SECONDARY_TOGGLE_VISIBILITY => {
                toggle_profile_visibility(app, ProfileId::Secondary)
            }
            MENU_SECONDARY_TOGGLE_BUBBLE => {
                let desired = bubble_handle.is_checked().unwrap_or_else(|_| {
                    app.try_state::<AppState>()
                        .is_none_or(|state| !state.bubbles().is_running(ProfileId::Secondary))
                });
                crate::set_bubble_enabled(app, ProfileId::Secondary, desired);
            }
            MENU_SECONDARY_ALLOW_MICROPHONE => {
                handle_call_permission_toggle(
                    app,
                    ProfileId::Secondary,
                    CallMediaKind::Microphone,
                    &mic_handle,
                );
            }
            MENU_SECONDARY_ALLOW_CAMERA => {
                handle_call_permission_toggle(
                    app,
                    ProfileId::Secondary,
                    CallMediaKind::Camera,
                    &cam_handle,
                );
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
    if let Some(state) = app.try_state::<AppState>() {
        let secondary_state = state.profile(ProfileId::Secondary);
        secondary_state.set_bubble_menu_toggle(None);
        secondary_state.set_call_permission_menu_toggles(None, None);
    }
    let _ = app.remove_tray_by_id(SECONDARY_TRAY_ID);
}

/// Cleanly destroys all active native Win32 floating bubble windows and joins their threads.
pub fn destroy_all_bubbles(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        state.bubbles().destroy_all();
    }
}

/// Destroys all active managed `call-*` popup windows belonging to `profile` so no hidden
/// WebView2 process keeps microphone or camera handles open.
pub fn destroy_call_windows_for_profile(app: &AppHandle, profile: ProfileId) {
    let mut labels = app
        .try_state::<AppState>()
        .map(|state| state.profile(profile).active_call_windows())
        .unwrap_or_default();

    for label in app.webview_windows().into_keys() {
        if ProfileId::call_owner_from_window_label(&label) == Some(profile)
            && !labels.contains(&label)
        {
            labels.push(label);
        }
    }

    for label in labels {
        if let Some(window) = app.get_webview_window(&label)
            && let Err(err) = window.destroy()
        {
            eprintln!("DuskBox: failed to destroy call window {label}: {err}");
        }
    }

    if let Some(state) = app.try_state::<AppState>() {
        state.profile(profile).clear_call_windows();
    }
}

/// Destroys all active managed `call-*` popup windows across both profiles.
pub fn destroy_all_call_windows(app: &AppHandle) {
    for profile in ProfileId::ALL {
        destroy_call_windows_for_profile(app, profile);
    }
}

/// Removes all profile tray icons cleanly prior to process exit or installer handoff.
pub fn remove_all_trays(app: &AppHandle) {
    for profile in ProfileId::ALL {
        let _ = app.remove_tray_by_id(profile.tray_id());
    }
}

fn handle_call_permission_toggle(
    app: &AppHandle,
    profile: ProfileId,
    media: CallMediaKind,
    item: &CheckMenuItem<tauri::Wry>,
) {
    let Some(state) = app.try_state::<AppState>() else {
        eprintln!("DuskBox: AppState unavailable when toggling Call Permissions ({profile:?})");
        return;
    };

    let current = state.profile(profile).call_permissions();
    let fallback = match media {
        CallMediaKind::Microphone => !current.allow_microphone,
        CallMediaKind::Camera => !current.allow_camera,
    };
    let desired = item.is_checked().unwrap_or(fallback);

    state
        .profile(profile)
        .set_call_permission_flag(media, desired);
    if let Err(err) = state.update_config(app, |cfg| match media {
        CallMediaKind::Microphone => cfg.set_allow_microphone(profile, desired),
        CallMediaKind::Camera => cfg.set_allow_camera(profile, desired),
    }) {
        eprintln!(
            "DuskBox: failed to persist call permission ({profile:?}, {media:?}={desired}): {err}"
        );
    }

    let updated_perms = state.profile(profile).call_permissions();
    platform_win::sync_profile_permissions(app, profile, updated_perms);
    state
        .profile(profile)
        .sync_call_permission_menu_checked(media, desired);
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

/// Saves window size/position/maximized state unless any profile has deferred `--minimized`
/// restoration or active/un-restored compact popover geometry (preventing compact `420x620`
/// coordinates or un-restored hidden geometry from overwriting saved normal desktop bounds).
pub fn save_window_state_safely(app: &AppHandle) {
    if let Some(state) = app.try_state::<AppState>()
        && state.any_protected_window_geometry()
    {
        return;
    }

    if let Err(err) = app.save_window_state(window_state_flags()) {
        eprintln!("DuskBox: failed to save window state: {err}");
    }
}

/// Cancels all pending low-memory timers, destroys floating bubbles and active call windows,
/// and persists normal window geometry (when not protected by compact popover state) before
/// updater exit.
pub fn prepare_for_update_install(app: &AppHandle) {
    cancel_all_low_memory_timers(app);
    destroy_all_bubbles(app);
    destroy_all_call_windows(app);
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

fn read_saved_normal_snapshot_from_disk(
    app: &AppHandle,
    profile: ProfileId,
) -> Option<NormalWindowSnapshot> {
    let app_dir = app.path().app_config_dir().ok()?;
    let state_path = app_dir.join(app.filename());
    let raw = std::fs::read_to_string(state_path).ok()?;
    bubble::parse_window_state_snapshot(&raw, profile.window_label())
}

/// Default fallback normal desktop bounds used only if neither live geometry, cached normal
/// bounds, nor `.window-state.json` are available.
const DEFAULT_NORMAL_SNAPSHOT: NormalWindowSnapshot = NormalWindowSnapshot {
    x: 120,
    y: 80,
    width: 1200,
    height: 820,
    maximized: false,
};

/// Resolves the best [`NormalWindowSnapshot`] before entering Compact Popover Mode.
///
/// Guards against capturing Windows iconic coordinates (`-32000, -32000`) or `0x0` sizes when
/// the normal window is minimized, as well as maximized bounds or deferred `--minimized` startup.
fn resolve_normal_window_snapshot<F>(
    pending_state_restore: bool,
    is_minimized: bool,
    is_maximized: bool,
    last_normal_bounds: Option<(i32, i32, u32, u32)>,
    live_bounds: Option<(i32, i32, u32, u32)>,
    mut read_disk_snapshot: F,
) -> NormalWindowSnapshot
where
    F: FnMut() -> Option<NormalWindowSnapshot>,
{
    // 1. If `--minimized` startup deferred MAXIMIZED restore, read the true saved normal state
    //    straight from `.window-state.json` before resizing to Compact Popover dimensions.
    if pending_state_restore && let Some(disk_snap) = read_disk_snapshot() {
        return disk_snap;
    }

    // 2. If the window is currently minimized (Windows iconic state reports `-32000, -32000` and
    //    `0x0`), NEVER read live bounds. Prefer cached normal bounds, then `.window-state.json`,
    //    then safe defaults.
    if is_minimized {
        if let Some((x, y, width, height)) = last_normal_bounds {
            return NormalWindowSnapshot {
                x,
                y,
                width: width.max(420),
                height: height.max(560),
                maximized: is_maximized,
            };
        }
        if let Some(mut disk_snap) = read_disk_snapshot() {
            disk_snap.maximized = disk_snap.maximized || is_maximized;
            return disk_snap;
        }
        return NormalWindowSnapshot {
            maximized: is_maximized,
            ..DEFAULT_NORMAL_SNAPSHOT
        };
    }

    // 3. If maximized, prefer cached unmaximized normal bounds, then `.window-state.json`.
    if is_maximized {
        if let Some((x, y, width, height)) = last_normal_bounds {
            return NormalWindowSnapshot {
                x,
                y,
                width: width.max(420),
                height: height.max(560),
                maximized: true,
            };
        }
        if let Some(mut disk_snap) = read_disk_snapshot() {
            disk_snap.maximized = true;
            return disk_snap;
        }
    }

    // 4. Normal unminimized, unmaximized window: use live bounds if non-zero.
    if let Some((x, y, width, height)) = live_bounds
        && width > 0
        && height > 0
    {
        return NormalWindowSnapshot {
            x,
            y,
            width: width.max(420),
            height: height.max(560),
            maximized: is_maximized,
        };
    }

    if let Some((x, y, width, height)) = last_normal_bounds {
        return NormalWindowSnapshot {
            x,
            y,
            width: width.max(420),
            height: height.max(560),
            maximized: is_maximized,
        };
    }

    read_disk_snapshot().unwrap_or(NormalWindowSnapshot {
        maximized: is_maximized,
        ..DEFAULT_NORMAL_SNAPSHOT
    })
}

fn capture_normal_window_snapshot(
    app: &AppHandle,
    window: &WebviewWindow,
    state: &AppState,
    profile: ProfileId,
) -> NormalWindowSnapshot {
    let prof_state = state.profile(profile);
    let pending_state_restore = prof_state.pending_state_restore.load(Ordering::Acquire);
    let is_minimized = window.is_minimized().unwrap_or(false);
    let is_maximized = window.is_maximized().unwrap_or(false);
    let last_normal_bounds = prof_state.last_normal_bounds();

    // Never query `outer_position()` / `inner_size()` while minimized (Windows reports
    // `(-32000, -32000)` and `0x0`, which would corrupt the saved normal snapshot).
    let live_bounds = if is_minimized {
        None
    } else {
        match (window.outer_position(), window.inner_size()) {
            (Ok(pos), Ok(size)) => Some((pos.x, pos.y, size.width, size.height)),
            _ => None,
        }
    };

    resolve_normal_window_snapshot(
        pending_state_restore,
        is_minimized,
        is_maximized,
        last_normal_bounds,
        live_bounds,
        || read_saved_normal_snapshot_from_disk(app, profile),
    )
}

/// Restores `profile`'s saved normal desktop bounds while keeping its window hidden BEFORE
/// `window.destroy()` (e.g., when disabling `Second Account` while in Compact Popover Mode) so
/// `tauri-plugin-window-state`'s in-memory cache never retains `420x620` across teardown.
///
/// If the window cannot be restored (e.g., already gone or resize failed), activates a persistent
/// unrestored-popover guard across `reset_runtime()` so `.window-state.json` stays protected.
pub fn restore_hidden_normal_geometry_before_destroy(
    app: &AppHandle,
    profile: ProfileId,
) -> Option<NormalWindowSnapshot> {
    let state = app.try_state::<AppState>()?;
    let prof = state.profile(profile);
    let snapshot = prof.prepare_hidden_normal_restore()?;

    let Some(window) = app.get_webview_window(profile.window_label()) else {
        prof.mark_unrestored_popover_cache_guard();
        return None;
    };

    if let Err(err) = window.set_always_on_top(false) {
        eprintln!("DuskBox: failed to release always_on_top before destroy ({profile:?}): {err}");
    }
    if let Err(err) = window.hide() {
        eprintln!("DuskBox: failed to hide window before destroy ({profile:?}): {err}");
    }
    // `tauri-plugin-window-state` ignores Moved/Resized events while minimized or maximized, so
    // clear iconic/maximized flags while keeping the window hidden before applying normal bounds.
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
        let _ = window.hide();
    }
    if window.is_maximized().unwrap_or(false) {
        let _ = window.unmaximize();
        let _ = window.hide();
    }

    let pos_ok = window
        .set_position(PhysicalPosition::new(snapshot.x, snapshot.y))
        .is_ok();
    let size_ok = window
        .set_size(PhysicalSize::new(snapshot.width, snapshot.height))
        .is_ok();
    let _ = window.hide();

    if pos_ok && size_ok {
        prof.clear_unrestored_popover_cache_guard();
        Some(snapshot)
    } else {
        prof.mark_unrestored_popover_cache_guard();
        None
    }
}

/// Selects the target monitor's effective DPI, preferring the queried monitor DPI over the
/// bubble's cached DPI when valid.
#[must_use]
const fn resolve_target_monitor_dpi(mon_dpi: u32, bubble_dpi: u32) -> u32 {
    if mon_dpi >= bubble::MIN_DPI {
        bubble::normalize_dpi(mon_dpi)
    } else {
        bubble::normalize_dpi(bubble_dpi)
    }
}

/// Computes the Compact Popover physical inner dimensions for `effective_dpi`.
#[must_use]
const fn popover_physical_inner_size(effective_dpi: u32) -> ScreenSize {
    ScreenSize::new(
        bubble::scale_logical(POPOVER_LOGICAL_WIDTH, effective_dpi),
        bubble::scale_logical(POPOVER_LOGICAL_HEIGHT, effective_dpi),
    )
}

/// Resolves the physical outer footprint of the compact popover on the target monitor, clamping
/// against `target_inner` so stale pre-DPI-change outer dimensions can never under-estimate size.
#[must_use]
fn resolve_popover_outer_size(
    observed_outer: Option<(u32, u32)>,
    target_inner: ScreenSize,
) -> ScreenSize {
    match observed_outer {
        Some((w, h)) if w > 0 && h > 0 => {
            let width = i32::try_from(w)
                .unwrap_or(target_inner.width)
                .max(target_inner.width);
            let height = i32::try_from(h)
                .unwrap_or(target_inner.height)
                .max(target_inner.height);
            ScreenSize::new(width, height)
        }
        _ => target_inner,
    }
}

/// Handles a left-click (< 6 logical px drag) on `profile`'s floating bubble.
///
/// - If `profile`'s compact popover is already open and visible, hides it to tray and releases
///   `always_on_top(false)`.
/// - Otherwise snapshots normal desktop geometry, opens `profile`'s existing DuskBox window in
///   Compact Popover Mode (`420x620` logical px scaled to the target monitor's DPI,
///   `always_on_top(true)`), anchored cleanly next to the bubble inside the active monitor work area.
pub fn handle_bubble_left_click(
    app: &AppHandle,
    profile: ProfileId,
    bubble_pos: ScreenPoint,
    bubble_size: i32,
    dpi: u32,
) {
    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);
    let in_popover = state.profile(profile).is_compact_popover();

    if is_visible && !is_minimized && in_popover {
        hide_profile_to_tray(app, profile);
        return;
    }

    refresh_tray_theme(app);
    cancel_low_memory_timer(app, profile);
    platform_win::set_memory_usage_target(&window, MemoryTarget::Normal);

    // Protect normal desktop geometry BEFORE resizing to Compact Popover dimensions.
    if !state.profile(profile).blocks_window_state_save() {
        save_window_state_safely(app);
        let snapshot = capture_normal_window_snapshot(app, &window, &state, profile);
        let _ = state.profile(profile).begin_compact_popover(snapshot);
    } else {
        let _ = state
            .profile(profile)
            .begin_compact_popover(DEFAULT_NORMAL_SNAPSHOT);
    }

    if is_minimized && let Err(err) = window.unminimize() {
        eprintln!("DuskBox: failed to unminimize window for popover ({profile:?}): {err}");
    }
    if window.is_maximized().unwrap_or(false)
        && let Err(err) = window.unmaximize()
    {
        eprintln!("DuskBox: failed to unmaximize window for popover ({profile:?}): {err}");
    }

    // Resolve the target monitor's work area and effective DPI FIRST so mixed-DPI moves (e.g.
    // hidden 100% window -> bubble on 125%/150% monitor) size and anchor accurately.
    let bubble_center = ScreenPoint::new(
        bubble_pos.x.saturating_add(bubble_size / 2),
        bubble_pos.y.saturating_add(bubble_size / 2),
    );
    let (work_area, mon_dpi) =
        crate::bubble_win::monitor_work_area_and_dpi_for_point(bubble_center);
    let effective_dpi = resolve_target_monitor_dpi(mon_dpi, dpi);
    let target_inner = popover_physical_inner_size(effective_dpi);

    // Pass 1: Move onto the target monitor first so Windows switches the window's DPI context,
    // then apply the exact DPI-scaled physical inner size for `effective_dpi`.
    let initial_anchor = bubble::compute_popover_position(
        bubble_pos,
        bubble_size,
        target_inner,
        work_area,
        effective_dpi,
    );
    if let Err(err) = window.set_position(PhysicalPosition::new(initial_anchor.x, initial_anchor.y))
    {
        eprintln!("DuskBox: failed to move compact popover to target monitor ({profile:?}): {err}");
    }
    if let Err(err) = window.set_size(PhysicalSize::new(
        target_inner.width as u32,
        target_inner.height as u32,
    )) {
        eprintln!("DuskBox: failed to size compact popover ({profile:?}): {err}");
    }

    // Pass 2: Read the actual post-DPI outer bounds (including target-DPI non-client chrome) and
    // re-anchor cleanly so the popover never overlaps the bubble or clips off-screen.
    let observed_outer = window.outer_size().ok().map(|s| (s.width, s.height));
    let outer_size = resolve_popover_outer_size(observed_outer, target_inner);
    let final_anchor = bubble::compute_popover_position(
        bubble_pos,
        bubble_size,
        outer_size,
        work_area,
        effective_dpi,
    );
    if final_anchor != initial_anchor
        && let Err(err) = window.set_position(PhysicalPosition::new(final_anchor.x, final_anchor.y))
    {
        eprintln!("DuskBox: failed to anchor compact popover ({profile:?}): {err}");
    }

    if let Err(err) = window.set_always_on_top(true) {
        eprintln!("DuskBox: failed to set always_on_top for popover ({profile:?}): {err}");
    }

    #[cfg(target_os = "windows")]
    if let Ok(hwnd) = window.hwnd() {
        state.profile(profile).set_popover_hwnd(hwnd.0 as isize);
    }

    if let Err(err) = window.show() {
        eprintln!("DuskBox: failed to show compact popover ({profile:?}): {err}");
    }

    // Re-anchor once if revealing a previously hidden window triggered a deferred `WM_DPICHANGED`.
    let post_show_outer = window.outer_size().ok().map(|s| (s.width, s.height));
    if post_show_outer != observed_outer {
        let _ = window.set_size(PhysicalSize::new(
            target_inner.width as u32,
            target_inner.height as u32,
        ));
        let refreshed_outer = resolve_popover_outer_size(
            window.outer_size().ok().map(|s| (s.width, s.height)),
            target_inner,
        );
        let refreshed_anchor = bubble::compute_popover_position(
            bubble_pos,
            bubble_size,
            refreshed_outer,
            work_area,
            effective_dpi,
        );
        let _ = window.set_position(PhysicalPosition::new(
            refreshed_anchor.x,
            refreshed_anchor.y,
        ));
    }

    if let Err(err) = window.set_focus() {
        eprintln!("DuskBox: failed to focus compact popover ({profile:?}): {err}");
    }

    // Keep the bubble visible and topmost alongside the open compact popover.
    state.bubbles().reassert_topmost(profile);
}

/// Restores `MemoryUsageTargetLevel::NORMAL`, exits Compact Popover Mode (releasing
/// `always_on_top(false)` and restoring normal desktop geometry if snapshotted), shows,
/// unminimizes (if needed), and focuses `profile`.
pub fn show_and_focus_profile(app: &AppHandle, profile: ProfileId) {
    refresh_tray_theme(app);
    cancel_low_memory_timer(app, profile);

    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };

    // Always restore NORMAL memory usage target immediately BEFORE showing & focusing.
    platform_win::set_memory_usage_target(&window, MemoryTarget::Normal);

    let saved_normal = if let Some(state) = app.try_state::<AppState>() {
        state.profile(profile).set_popover_hwnd(0);
        state.profile(profile).enter_normal_mode()
    } else {
        None
    };

    if let Err(err) = window.set_always_on_top(false) {
        eprintln!("DuskBox: failed to release always_on_top ({profile:?}): {err}");
    }

    if let Some(snapshot) = saved_normal {
        if let Some(state) = app.try_state::<AppState>() {
            let prof = state.profile(profile);
            prof.pending_state_restore.store(false, Ordering::Release);
            prof.clear_unrestored_popover_cache_guard();
            prof.record_normal_bounds(snapshot.x, snapshot.y, snapshot.width, snapshot.height);
        }

        if window.is_minimized().unwrap_or(false)
            && let Err(err) = window.unminimize()
        {
            eprintln!("DuskBox: failed to unminimize window ({profile:?}): {err}");
        }
        if !snapshot.maximized
            && window.is_maximized().unwrap_or(false)
            && let Err(err) = window.unmaximize()
        {
            eprintln!("DuskBox: failed to unmaximize window ({profile:?}): {err}");
        }

        if let Err(err) = window.set_position(PhysicalPosition::new(snapshot.x, snapshot.y)) {
            eprintln!("DuskBox: failed to restore normal position ({profile:?}): {err}");
        }
        if let Err(err) = window.set_size(PhysicalSize::new(snapshot.width, snapshot.height)) {
            eprintln!("DuskBox: failed to restore normal size ({profile:?}): {err}");
        }
        if let Err(err) = window.show() {
            eprintln!("DuskBox: failed to show window ({profile:?}): {err}");
        }
        if snapshot.maximized
            && let Err(err) = window.maximize()
        {
            eprintln!("DuskBox: failed to restore maximized state ({profile:?}): {err}");
        }
        if let Err(err) = window.set_focus() {
            eprintln!("DuskBox: failed to focus window ({profile:?}): {err}");
        }
        return;
    }

    if let Some(state) = app.try_state::<AppState>()
        && state
            .profile(profile)
            .pending_state_restore
            .swap(false, Ordering::AcqRel)
    {
        if let Err(err) = window.restore_state(window_state_flags()) {
            eprintln!("DuskBox: failed to restore deferred window state ({profile:?}): {err}");
        } else {
            state
                .profile(profile)
                .clear_unrestored_popover_cache_guard();
        }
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

/// Saves normal window state (never compact popover bounds), hides `profile`'s window to the tray,
/// releases `always_on_top(false)` if exiting Compact Popover Mode, and starts its 60s low-memory timer.
pub fn hide_profile_to_tray(app: &AppHandle, profile: ProfileId) {
    let was_popover = if let Some(state) = app.try_state::<AppState>() {
        state.profile(profile).set_popover_hwnd(0);
        state.profile(profile).exit_popover_to_tray()
    } else {
        false
    };

    if !was_popover {
        save_window_state_safely(app);
    }

    if let Some(window) = app.get_webview_window(profile.window_label()) {
        if was_popover && let Err(err) = window.set_always_on_top(false) {
            eprintln!(
                "DuskBox: failed to release always_on_top on popover hide ({profile:?}): {err}"
            );
        }
        if let Err(err) = window.hide() {
            eprintln!("DuskBox: failed to hide window ({profile:?}): {err}");
        }
    }

    refresh_tray_theme(app);
    schedule_low_memory_mode(app, profile);
}

/// Toggles `profile`'s window visibility.
///
/// If hidden, minimized, or currently open in Compact Popover Mode, opens the profile in full
/// Normal desktop mode (exiting Compact Popover Mode, releasing `always_on_top(false)`, and
/// restoring normal desktop geometry). If already visible in Normal mode, hides to tray.
pub fn toggle_profile_visibility(app: &AppHandle, profile: ProfileId) {
    let Some(window) = app.get_webview_window(profile.window_label()) else {
        return;
    };

    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);
    let in_popover = app
        .try_state::<AppState>()
        .is_some_and(|state| state.profile(profile).is_compact_popover());

    if is_visible && !is_minimized && !in_popover {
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

/// Updates `profile`'s unread count, tray icon, hover tooltip, and live floating bubble badge
/// derived strictly from that window's `document.title` (zero DOM scraping).
pub fn set_unread_count(app: &AppHandle, profile: ProfileId, unread_count: u32) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    let current_theme = platform_win::detect_taskbar_theme();
    let Some(transition) = state.transition_unread(profile, current_theme, unread_count) else {
        return;
    };

    if transition.tooltip_changed {
        state
            .profile(profile)
            .bubble_bridge
            .unread_count
            .store(transition.unread_count, Ordering::Release);
        state.bubbles().notify_unread_changed(profile);
    }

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
    fn popover_geometry_protection_blocks_window_state_save_until_normal_mode_restored() {
        let state = AppState::from_config(AppConfig {
            secondary_enabled: true,
            bubble_snap_to_edge: true,
            ..AppConfig::default()
        });
        assert!(!state.any_protected_window_geometry());

        let primary_normal = NormalWindowSnapshot {
            x: 100,
            y: 60,
            width: 1200,
            height: 820,
            maximized: true,
        };
        let secondary_normal = NormalWindowSnapshot {
            x: 320,
            y: 120,
            width: 1100,
            height: 760,
            maximized: false,
        };

        // Entering Compact Popover Mode on Primary immediately guards window-state persistence.
        assert!(
            state
                .profile(ProfileId::Primary)
                .begin_compact_popover(primary_normal)
        );
        assert!(state.profile(ProfileId::Primary).is_compact_popover());
        assert!(!state.profile(ProfileId::Secondary).is_compact_popover());
        assert!(state.any_protected_window_geometry());

        // Hiding Primary's popover to tray exits active popover mode while keeping the guard active
        // so quitting DuskBox cannot overwrite saved normal geometry with 420x620 popover bounds.
        assert!(state.profile(ProfileId::Primary).exit_popover_to_tray());
        assert!(!state.profile(ProfileId::Primary).is_compact_popover());
        assert!(state.profile(ProfileId::Primary).blocks_window_state_save());
        assert!(state.any_protected_window_geometry());

        // Secondary independently enters Compact Popover Mode.
        assert!(
            state
                .profile(ProfileId::Secondary)
                .begin_compact_popover(secondary_normal)
        );
        assert!(state.profile(ProfileId::Secondary).is_compact_popover());

        // Opening Primary from tray restores Primary's normal snapshot, but Secondary still guards saves.
        assert_eq!(
            state.profile(ProfileId::Primary).enter_normal_mode(),
            Some(primary_normal)
        );
        assert!(!state.profile(ProfileId::Primary).blocks_window_state_save());
        assert!(state.any_protected_window_geometry());

        // Disabling Secondary resets its runtime state and immediately unblocks saves.
        state.profile(ProfileId::Secondary).reset_runtime();
        assert!(!state.profile(ProfileId::Secondary).is_compact_popover());
        assert!(
            !state
                .profile(ProfileId::Secondary)
                .blocks_window_state_save()
        );
        assert!(!state.any_protected_window_geometry());
    }

    #[test]
    fn bubble_bridge_syncs_per_profile_unread_counts_and_snap_preference() {
        let state = AppState::from_config(AppConfig {
            secondary_enabled: true,
            bubble_snap_to_edge: false,
            ..AppConfig::default()
        });

        for profile in ProfileId::ALL {
            assert!(
                !state
                    .profile(profile)
                    .bubble_bridge()
                    .snap_to_edge
                    .load(Ordering::Acquire)
            );
            assert_eq!(
                state
                    .profile(profile)
                    .bubble_bridge()
                    .unread_count
                    .load(Ordering::Acquire),
                0
            );
        }

        let _ = state.transition_unread(ProfileId::Primary, TaskbarTheme::Dark, 7);
        let _ = state.transition_unread(ProfileId::Secondary, TaskbarTheme::Dark, 105);
        assert_eq!(
            state
                .profile(ProfileId::Primary)
                .bubble_bridge()
                .unread_count
                .load(Ordering::Acquire),
            7
        );
        assert_eq!(
            state
                .profile(ProfileId::Secondary)
                .bubble_bridge()
                .unread_count
                .load(Ordering::Acquire),
            105
        );

        state.sync_snap_to_edge_bridges(true);
        for profile in ProfileId::ALL {
            assert!(
                state
                    .profile(profile)
                    .bubble_bridge()
                    .snap_to_edge
                    .load(Ordering::Acquire)
            );
        }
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

    #[test]
    fn secondary_reset_runtime_clears_popover_and_bridge_while_preserving_snap_and_primary() {
        let state = AppState::from_config(AppConfig {
            secondary_enabled: true,
            bubble_snap_to_edge: false,
            ..AppConfig::default()
        });

        let primary_snap = NormalWindowSnapshot {
            x: 120,
            y: 80,
            width: 1280,
            height: 840,
            maximized: true,
        };
        let secondary_snap = NormalWindowSnapshot {
            x: 360,
            y: 140,
            width: 1120,
            height: 760,
            maximized: false,
        };

        for (profile, snap, hwnd, unread) in [
            (ProfileId::Primary, primary_snap, 0x1001_isize, 4_u32),
            (ProfileId::Secondary, secondary_snap, 0x2002_isize, 9_u32),
        ] {
            let prof = state.profile(profile);
            prof.record_normal_bounds(snap.x, snap.y, snap.width, snap.height);
            assert!(prof.begin_compact_popover(snap));
            prof.set_popover_hwnd(hwnd);
            let _ = state.transition_unread(profile, TaskbarTheme::Dark, unread);
        }

        // Disabling Account 2 resets Secondary transient runtime state while keeping snap_to_edge.
        state.profile(ProfileId::Secondary).reset_runtime();

        let sec = state.profile(ProfileId::Secondary);
        assert_eq!(sec.unread_count(), 0);
        assert_eq!(sec.bubble_bridge().unread_count.load(Ordering::Acquire), 0);
        assert_eq!(sec.bubble_bridge().popover_hwnd.load(Ordering::Acquire), 0);
        assert!(
            !sec.bubble_bridge().snap_to_edge.load(Ordering::Acquire),
            "reset_runtime must preserve synced snap_to_edge preference"
        );
        assert!(!sec.is_compact_popover());
        assert!(!sec.blocks_window_state_save());
        assert_eq!(sec.last_normal_bounds(), None);

        // Primary runtime state and active popover must remain completely untouched.
        let pri = state.profile(ProfileId::Primary);
        assert_eq!(pri.unread_count(), 4);
        assert_eq!(pri.bubble_bridge().unread_count.load(Ordering::Acquire), 4);
        assert_eq!(
            pri.bubble_bridge().popover_hwnd.load(Ordering::Acquire),
            0x1001
        );
        assert!(pri.is_compact_popover());
        assert!(pri.blocks_window_state_save());
        assert_eq!(pri.last_normal_bounds(), Some((120, 80, 1280, 840)));
        assert!(state.any_protected_window_geometry());
    }

    #[test]
    fn compact_popover_repeated_open_close_cycles_never_clobber_maximized_normal_snapshot() {
        let state = AppState::default();
        let desktop_maximized = NormalWindowSnapshot {
            x: 150,
            y: 75,
            width: 1360,
            height: 860,
            maximized: true,
        };
        let compact_bounds = NormalWindowSnapshot {
            x: 1410,
            y: 210,
            width: 420,
            height: 620,
            maximized: false,
        };

        let primary = state.profile(ProfileId::Primary);
        assert!(primary.begin_compact_popover(desktop_maximized));

        // Repeat Close/Minimize -> Re-open Popover cycles 3 times.
        for _ in 0..3 {
            assert!(primary.exit_popover_to_tray());
            assert!(!primary.is_compact_popover());
            assert!(
                state.any_protected_window_geometry(),
                "quitting while popover is hidden must still protect saved normal geometry"
            );
            assert!(primary.begin_compact_popover(compact_bounds));
            assert!(primary.is_compact_popover());
            assert!(state.any_protected_window_geometry());
        }

        // Restoring via tray / Show-Hide / single-instance must return the original maximized bounds.
        assert_eq!(primary.enter_normal_mode(), Some(desktop_maximized));
        assert!(!primary.is_compact_popover());
        assert!(!primary.blocks_window_state_save());
        assert!(!state.any_protected_window_geometry());
    }

    #[test]
    fn popover_exit_paths_release_always_on_top_and_unread_never_scrapes_dom_or_mutates_titles() {
        let prod_tray = include_str!("tray.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let prod_lib = include_str!("lib.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let prod_bubble = include_str!("bubble.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let prod_bubble_win = include_str!("bubble_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let init_js = include_str!("../assets/init.js");

        // Both normal-mode restore and hide-to-tray must release always_on_top(false).
        let show_start = prod_tray
            .find("pub fn show_and_focus_profile(")
            .unwrap_or_else(|| panic!("show_and_focus_profile must exist"));
        let hide_start = prod_tray
            .find("pub fn hide_profile_to_tray(")
            .unwrap_or_else(|| panic!("hide_profile_to_tray must exist"));
        let toggle_start = prod_tray
            .find("pub fn toggle_profile_visibility(")
            .unwrap_or_else(|| panic!("toggle_profile_visibility must exist"));

        assert!(
            prod_tray[show_start..hide_start].contains("window.set_always_on_top(false)"),
            "show_and_focus_profile must always release always_on_top(false)"
        );
        assert!(
            prod_tray[hide_start..toggle_start].contains("window.set_always_on_top(false)"),
            "hide_profile_to_tray must release always_on_top(false) when closing/minimizing a popover"
        );

        // Quit path must destroy bubbles and guard against overwriting normal window-state.
        let quit_start = prod_tray
            .find("MENU_PRIMARY_QUIT =>")
            .unwrap_or_else(|| panic!("MENU_PRIMARY_QUIT handler must exist"));
        let quit_end = prod_tray[quit_start..]
            .find("app.exit(0);")
            .map_or(prod_tray.len(), |off| quit_start + off + 12);
        let quit_block = &prod_tray[quit_start..quit_end];
        assert!(
            quit_block.contains("destroy_all_bubbles(app)")
                && quit_block.contains("destroy_all_call_windows(app)")
                && quit_block.contains("any_protected_window_geometry()"),
            "Quit DuskBox must destroy bubbles and call windows and protect normal window-state when in popover mode"
        );

        let update_prep_start = prod_tray
            .find("pub fn prepare_for_update_install(")
            .unwrap_or_else(|| panic!("prepare_for_update_install must exist"));
        let update_prep_end = prod_tray[update_prep_start..]
            .find('}')
            .map_or(prod_tray.len(), |off| update_prep_start + off + 1);
        let update_prep_block = &prod_tray[update_prep_start..update_prep_end];
        assert!(
            update_prep_block.contains("destroy_all_bubbles(app)")
                && update_prep_block.contains("destroy_all_call_windows(app)"),
            "prepare_for_update_install must destroy bubbles and call windows before NSIS handoff"
        );

        // Both Primary and Secondary tray menus must expose the Call Permissions submenu.
        let primary_tray_start = prod_tray
            .find("pub fn setup_primary_tray(")
            .unwrap_or_else(|| panic!("setup_primary_tray must exist"));
        let secondary_tray_start = prod_tray
            .find("pub fn setup_secondary_tray(")
            .unwrap_or_else(|| panic!("setup_secondary_tray must exist"));
        let remove_secondary_start = prod_tray
            .find("pub fn remove_secondary_tray(")
            .unwrap_or_else(|| panic!("remove_secondary_tray must exist"));
        for (name, slice) in [
            (
                "Primary",
                &prod_tray[primary_tray_start..secondary_tray_start],
            ),
            (
                "Secondary",
                &prod_tray[secondary_tray_start..remove_secondary_start],
            ),
        ] {
            assert!(
                slice.contains("\"Call Permissions\"")
                    && slice.contains("\"Allow Microphone\"")
                    && slice.contains("\"Allow Camera\""),
                "{name} tray menu must include Call Permissions submenu with Allow Microphone and Allow Camera"
            );
        }

        // Native DuskBox / DuskBox [2] titles must never be overwritten by document.title updates.
        for (name, src) in [
            ("tray.rs", prod_tray),
            ("lib.rs", prod_lib),
            ("bubble.rs", prod_bubble),
            ("bubble_win.rs", prod_bubble_win),
        ] {
            assert!(
                !src.contains(".set_title("),
                "production {name} must never overwrite DuskBox / DuskBox [2] native window titles"
            );
        }

        // Unread counts must remain strictly document.title-driven with zero DOM scraping in init.js.
        assert!(
            !init_js.contains("document.title")
                && !init_js.contains("MutationObserver")
                && !init_js.contains("querySelector"),
            "assets/init.js must never scrape the DOM or mutate document.title for unread tracking"
        );
    }

    #[test]
    fn minimized_window_snapshot_fallback_never_captures_iconic_minus_32000_bounds() {
        let iconic_live = Some((-32000, -32000, 0, 0));
        let disk_snap = NormalWindowSnapshot {
            x: 240,
            y: 110,
            width: 1280,
            height: 840,
            maximized: true,
        };

        // 1. Minimized with cached `last_normal_bounds`: prefers cached normal bounds and ignores
        //    `(-32000, -32000)` / `0x0` iconic live values.
        let from_cached = resolve_normal_window_snapshot(
            false,
            true,
            false,
            Some((160, 90, 1180, 790)),
            iconic_live,
            || Some(disk_snap),
        );
        assert_eq!(
            from_cached,
            NormalWindowSnapshot {
                x: 160,
                y: 90,
                width: 1180,
                height: 790,
                maximized: false,
            }
        );

        // 2. Minimized without cached `last_normal_bounds`: falls back to `.window-state.json`.
        let from_disk =
            resolve_normal_window_snapshot(false, true, false, None, iconic_live, || {
                Some(disk_snap)
            });
        assert_eq!(from_disk, disk_snap);

        // 3. Minimized with neither cached bounds nor disk state: falls back to safe desktop defaults,
        //    never `(-32000, -32000)` or `420x560`.
        let from_default =
            resolve_normal_window_snapshot(false, true, false, None, iconic_live, || None);
        assert_eq!(from_default, DEFAULT_NORMAL_SNAPSHOT);
        assert_ne!(from_default.x, -32000);
        assert_ne!(from_default.y, -32000);
        assert_eq!(from_default.width, 1200);
        assert_eq!(from_default.height, 820);

        // 4. Deferred `--minimized` startup still prefers `.window-state.json` directly.
        let from_deferred = resolve_normal_window_snapshot(
            true,
            false,
            false,
            Some((160, 90, 1180, 790)),
            Some((120, 80, 1200, 820)),
            || Some(disk_snap),
        );
        assert_eq!(from_deferred, disk_snap);
    }

    #[test]
    fn disabled_secondary_popover_geometry_preservation_restores_or_guards_across_reset() {
        let state = AppState::with_secondary_enabled(true);
        let secondary_normal = NormalWindowSnapshot {
            x: 300,
            y: 120,
            width: 1150,
            height: 780,
            maximized: false,
        };

        // Case 1: Secondary is in Compact Popover Mode when disabled -> `prepare_hidden_normal_restore`
        // extracts the saved normal bounds and clears popover HWND so the window can be restored
        // while hidden BEFORE `window.destroy()`.
        let sec = state.profile(ProfileId::Secondary);
        assert!(sec.begin_compact_popover(secondary_normal));
        sec.set_popover_hwnd(0x5555);
        assert!(state.any_protected_window_geometry());

        let restored = sec.prepare_hidden_normal_restore();
        assert_eq!(restored, Some(secondary_normal));
        assert_eq!(sec.bubble_bridge().popover_hwnd.load(Ordering::Acquire), 0);
        assert!(!sec.is_compact_popover());
        assert!(!sec.blocks_window_state_save());

        // Case 2: If Secondary vanished or failed hidden restore while in popover mode,
        // `mark_unrestored_popover_cache_guard` keeps `any_protected_window_geometry()` true
        // ACROSS `reset_runtime()` so `420x620` never leaks into `.window-state.json`.
        assert!(sec.begin_compact_popover(secondary_normal));
        assert_eq!(sec.prepare_hidden_normal_restore(), Some(secondary_normal));
        sec.mark_unrestored_popover_cache_guard();
        sec.reset_runtime();
        assert!(
            sec.blocks_window_state_save(),
            "unrestored popover cache guard must survive reset_runtime()"
        );
        assert!(
            state.any_protected_window_geometry(),
            "global window-state save must remain guarded until Secondary normal state is restored"
        );

        // Once Secondary is re-enabled and its saved state is cleanly restored, the guard clears.
        sec.clear_unrestored_popover_cache_guard();
        assert!(!sec.blocks_window_state_save());
        assert!(!state.any_protected_window_geometry());
    }

    #[test]
    fn mixed_dpi_popover_sizing_and_anchoring_avoids_overlap_and_clipping() {
        // Hidden window previously on 100% (96 DPI) monitor; bubble sits on right edge of a
        // 150% (144 DPI) monitor (`1920..4480` x `0..1400`).
        let mon_150_work = bubble::ScreenRect::new(1920, 0, 4480, 1400);
        let effective_150 = resolve_target_monitor_dpi(144, 96);
        assert_eq!(effective_150, 144);

        let inner_150 = popover_physical_inner_size(effective_150);
        assert_eq!(inner_150, ScreenSize::new(630, 930));

        // Even if `outer_size()` momentarily returns stale 96-DPI dimensions (`436x659`),
        // `resolve_popover_outer_size` clamps up to `target_inner` so the popover never overlaps.
        let clamped_stale = resolve_popover_outer_size(Some((436, 659)), inner_150);
        assert_eq!(clamped_stale, ScreenSize::new(630, 930));

        // Once Windows reports the true 150% outer size (with 150% title bar + borders):
        let actual_outer_150 = resolve_popover_outer_size(Some((654, 988)), inner_150);
        assert_eq!(actual_outer_150, ScreenSize::new(654, 988));

        let bubble_size_150 = bubble::bubble_pixel_size(144);
        let bubble_pos_150 = bubble::default_bubble_position(ProfileId::Primary, mon_150_work, 144);
        let anchor_150 = bubble::compute_popover_position(
            bubble_pos_150,
            bubble_size_150,
            actual_outer_150,
            mon_150_work,
            144,
        );

        // Must stay strictly inside monitor work area and completely to the left of the bubble.
        assert!(anchor_150.x >= mon_150_work.left);
        assert!(anchor_150.y >= mon_150_work.top);
        assert!(anchor_150.x + actual_outer_150.width <= bubble_pos_150.x);
        assert!(anchor_150.y + actual_outer_150.height <= mon_150_work.bottom);

        // Also check a 125% (120 DPI) left-edge bubble on a negative-X secondary monitor.
        let mon_125_work = bubble::ScreenRect::new(-1920, 0, 0, 1040);
        let effective_125 = resolve_target_monitor_dpi(120, 120);
        let inner_125 = popover_physical_inner_size(effective_125);
        assert_eq!(inner_125, ScreenSize::new(525, 775));
        let outer_125 = resolve_popover_outer_size(Some((545, 823)), inner_125);
        let bubble_size_125 = bubble::bubble_pixel_size(120);
        let bubble_pos_125 = ScreenPoint::new(-1912, 320);
        let anchor_125 = bubble::compute_popover_position(
            bubble_pos_125,
            bubble_size_125,
            outer_125,
            mon_125_work,
            120,
        );
        assert!(anchor_125.x >= bubble_pos_125.x + bubble_size_125);
        assert!(anchor_125.x + outer_125.width <= mon_125_work.right);
        assert!(anchor_125.y >= mon_125_work.top);
        assert!(anchor_125.y + outer_125.height <= mon_125_work.bottom);
    }

    #[test]
    fn call_permissions_and_call_window_cap_remain_isolated_per_profile() {
        let cfg = AppConfig {
            secondary_enabled: true,
            primary: config::ProfileBubbleConfig {
                allow_microphone: true,
                allow_camera: false,
                ..config::ProfileBubbleConfig::default()
            },
            secondary: config::ProfileBubbleConfig {
                allow_microphone: false,
                allow_camera: true,
                ..config::ProfileBubbleConfig::default()
            },
            ..AppConfig::default()
        };
        let state = AppState::from_config(cfg);

        assert_eq!(
            state.profile(ProfileId::Primary).call_permissions(),
            CallPermissions {
                allow_microphone: true,
                allow_camera: false,
            }
        );
        assert_eq!(
            state.profile(ProfileId::Secondary).call_permissions(),
            CallPermissions {
                allow_microphone: false,
                allow_camera: true,
            }
        );

        // Per-profile call window allocation cap (max 2) and release stay strictly isolated.
        let p1 = state
            .profile(ProfileId::Primary)
            .try_allocate_call_window(ProfileId::Primary, |_| true);
        let p2 = state
            .profile(ProfileId::Primary)
            .try_allocate_call_window(ProfileId::Primary, |_| true);
        let p3 = state
            .profile(ProfileId::Primary)
            .try_allocate_call_window(ProfileId::Primary, |_| true);
        assert_eq!(p1.as_deref(), Some("call-primary-1"));
        assert_eq!(p2.as_deref(), Some("call-primary-2"));
        assert_eq!(p3, None);

        let s1 = state
            .profile(ProfileId::Secondary)
            .try_allocate_call_window(ProfileId::Secondary, |_| true);
        assert_eq!(s1.as_deref(), Some("call-secondary-1"));

        // Resetting Secondary runtime clears tracked call windows while preserving persisted mic/cam flags.
        state.profile(ProfileId::Secondary).reset_runtime();
        assert!(
            state
                .profile(ProfileId::Secondary)
                .active_call_windows()
                .is_empty()
        );
        assert_eq!(
            state.profile(ProfileId::Secondary).call_permissions(),
            CallPermissions {
                allow_microphone: false,
                allow_camera: true,
            }
        );
        assert_eq!(
            state.profile(ProfileId::Primary).active_call_windows(),
            vec!["call-primary-1", "call-primary-2"]
        );
    }

    #[test]
    fn live_call_permission_toggles_and_popover_plus_call_teardown_preserve_primary_and_bounds() {
        let state = AppState::from_config(AppConfig {
            secondary_enabled: true,
            primary: config::ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: Some((1840, 320)),
                allow_microphone: false,
                allow_camera: false,
            },
            secondary: config::ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: Some((1840, 392)),
                allow_microphone: true,
                allow_camera: false,
            },
            ..AppConfig::default()
        });

        // 1. Live mid-call permission toggles on Primary stay strictly isolated from Secondary.
        state
            .profile(ProfileId::Primary)
            .set_call_permission_flag(CallMediaKind::Microphone, true);
        assert_eq!(
            state.profile(ProfileId::Primary).call_permissions(),
            CallPermissions {
                allow_microphone: true,
                allow_camera: false,
            }
        );
        assert_eq!(
            state.profile(ProfileId::Secondary).call_permissions(),
            CallPermissions {
                allow_microphone: true,
                allow_camera: false,
            }
        );
        state
            .profile(ProfileId::Primary)
            .set_call_permission_flag(CallMediaKind::Microphone, false);
        state
            .profile(ProfileId::Primary)
            .set_call_permission_flag(CallMediaKind::Camera, true);
        assert_eq!(
            state.profile(ProfileId::Primary).call_permissions(),
            CallPermissions {
                allow_microphone: false,
                allow_camera: true,
            }
        );
        assert_eq!(
            state.profile(ProfileId::Secondary).call_permissions(),
            CallPermissions {
                allow_microphone: true,
                allow_camera: false,
            }
        );

        // 2. Both profiles enter Compact Popover Mode while also holding active call-* windows.
        let primary_snap = NormalWindowSnapshot {
            x: 100,
            y: 80,
            width: 1200,
            height: 820,
            maximized: true,
        };
        let secondary_snap = NormalWindowSnapshot {
            x: 340,
            y: 120,
            width: 1100,
            height: 760,
            maximized: false,
        };
        assert!(
            state
                .profile(ProfileId::Primary)
                .begin_compact_popover(primary_snap)
        );
        assert!(
            state
                .profile(ProfileId::Secondary)
                .begin_compact_popover(secondary_snap)
        );
        let p_call = state
            .profile(ProfileId::Primary)
            .try_allocate_call_window(ProfileId::Primary, |_| true);
        let s_call = state
            .profile(ProfileId::Secondary)
            .try_allocate_call_window(ProfileId::Secondary, |_| true);
        assert_eq!(p_call.as_deref(), Some("call-primary-1"));
        assert_eq!(s_call.as_deref(), Some("call-secondary-1"));
        assert!(state.any_protected_window_geometry());

        // 3. Disabling Secondary restores Secondary's hidden normal snapshot and clears Secondary's
        //    call windows, while Primary's Compact Popover Mode geometry protection and active
        //    call-primary-1 window remain completely untouched.
        assert_eq!(
            state
                .profile(ProfileId::Secondary)
                .prepare_hidden_normal_restore(),
            Some(secondary_snap)
        );
        state.profile(ProfileId::Secondary).clear_call_windows();
        state.profile(ProfileId::Secondary).reset_runtime();

        assert!(
            state
                .profile(ProfileId::Secondary)
                .active_call_windows()
                .is_empty()
        );
        assert!(!state.profile(ProfileId::Secondary).is_compact_popover());
        assert_eq!(
            state.profile(ProfileId::Primary).active_call_windows(),
            vec!["call-primary-1"]
        );
        assert!(state.profile(ProfileId::Primary).is_compact_popover());
        assert!(
            state.any_protected_window_geometry(),
            "Primary compact popover must still block .window-state.json overwrite after Secondary disable"
        );

        // 4. Quitting while Primary's popover is hidden to tray and a call window is open still
        //    keeps normal desktop geometry protected after destroying call windows.
        assert!(state.profile(ProfileId::Primary).exit_popover_to_tray());
        state.profile(ProfileId::Primary).clear_call_windows();
        assert!(
            state.any_protected_window_geometry(),
            "Quit must still skip RunEvent::Exit save when popover normal bounds are protected"
        );
    }
}
