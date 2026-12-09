use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tauri::AppHandle;

use crate::bubble::{ScreenPoint, ScreenRect};
use crate::profile::ProfileId;

/// Bounded wait for a newly spawned Win32 bubble worker thread to register and create its HWND.
const BUBBLE_SPAWN_TIMEOUT: Duration = Duration::from_secs(3);

/// Serialized lifecycle coordinator for one profile's floating bubble toggles.
///
/// Coalesces rapid tray or right-click toggle bursts onto a single worker so rapid toggling can
/// never race create/destroy, leak worker threads, or leave orphaned HWNDs.
#[derive(Debug, Default)]
pub struct BubbleToggleCoordinator {
    queue: Mutex<BubbleToggleQueue>,
}

#[derive(Debug, Default)]
struct BubbleToggleQueue {
    pending_desired: Option<bool>,
    worker_active: bool,
}

impl BubbleToggleCoordinator {
    fn lock_queue(&self) -> std::sync::MutexGuard<'_, BubbleToggleQueue> {
        match self.queue.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Records the latest desired `bubble_enabled` state.
    ///
    /// Returns `true` if the caller must spawn the serialized worker, or `false` if an active
    /// worker is already draining queued toggle requests.
    #[must_use]
    pub fn enqueue_toggle(&self, desired: bool) -> bool {
        let mut queue = self.lock_queue();
        queue.pending_desired = Some(desired);
        if queue.worker_active {
            false
        } else {
            queue.worker_active = true;
            true
        }
    }

    /// Returns `true` when another toggle request is queued behind the currently executing step.
    #[must_use]
    pub fn has_pending_toggle(&self) -> bool {
        self.lock_queue().pending_desired.is_some()
    }

    fn take_next(&self) -> Option<bool> {
        let mut queue = self.lock_queue();
        if let Some(desired) = queue.pending_desired.take() {
            Some(desired)
        } else {
            queue.worker_active = false;
            None
        }
    }

    /// Runs the serialized toggle loop until no newer desired states remain.
    ///
    /// Guarantees `worker_active` is cleared even on panic so future toggles can never wedge.
    pub fn run_worker<F>(&self, mut apply: F)
    where
        F: FnMut(bool),
    {
        struct ActiveGuard<'a> {
            coordinator: &'a BubbleToggleCoordinator,
            finished: bool,
        }

        impl Drop for ActiveGuard<'_> {
            fn drop(&mut self) {
                if !self.finished {
                    self.coordinator.lock_queue().worker_active = false;
                }
            }
        }

        let mut guard = ActiveGuard {
            coordinator: self,
            finished: false,
        };
        while let Some(desired) = self.take_next() {
            apply(desired);
        }
        guard.finished = true;
    }
}

/// Shared lock-free runtime bridge read by a profile's native Win32 bubble thread.
#[derive(Debug, Default)]
pub struct BubbleRuntimeBridge {
    /// Raw Win32 `HWND` (`0` when Compact Popover Mode is not open) used for lock-free coupled
    /// dragging via `SetWindowPos(SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER)`.
    pub popover_hwnd: AtomicIsize,
    /// Latest unread count sourced from `document.title`.
    pub unread_count: AtomicU32,
    /// Latest `bubble_snap_to_edge` preference synced across both bubbles.
    pub snap_to_edge: AtomicBool,
}

impl BubbleRuntimeBridge {
    #[must_use]
    pub fn new(snap_to_edge: bool) -> Self {
        Self {
            popover_hwnd: AtomicIsize::new(0),
            unread_count: AtomicU32::new(0),
            snap_to_edge: AtomicBool::new(snap_to_edge),
        }
    }
}

/// Lock-free lifecycle and modal-menu coordination shared between [`BubbleManager`] and a single
/// floating bubble worker thread.
///
/// Uses a `SeqCst` handshake between `try_enter_menu` / `begin_destroy` and `set_hwnd` /
/// `request_destroy` so teardown or spawn-timeout abort can never miss an active modal menu or
/// a late-starting bubble HWND.
#[derive(Debug, Default)]
pub(crate) struct BubbleThreadControl {
    hwnd_raw: AtomicIsize,
    menu_open: AtomicBool,
    destroy_requested: AtomicBool,
}

pub(crate) struct MenuOpenGuard<'a> {
    control: &'a BubbleThreadControl,
}

impl Drop for MenuOpenGuard<'_> {
    fn drop(&mut self) {
        self.control
            .menu_open
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl BubbleThreadControl {
    pub(crate) fn set_hwnd(&self, hwnd_raw: isize) {
        self.hwnd_raw
            .store(hwnd_raw, std::sync::atomic::Ordering::SeqCst);
    }

    #[must_use]
    pub(crate) fn hwnd_raw(&self) -> isize {
        self.hwnd_raw.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn request_destroy(&self) {
        self.destroy_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    #[must_use]
    pub(crate) fn is_destroy_requested(&self) -> bool {
        self.destroy_requested
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[must_use]
    pub(crate) fn is_menu_open(&self) -> bool {
        self.menu_open.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Marks the context menu active if no menu is already open and teardown has not been
    /// requested.
    ///
    /// Uses an atomic `compare_exchange` so re-entrant `WM_RBUTTONUP` events pumped inside
    /// `TrackPopupMenuEx`'s modal loop can never open a nested menu, overwrite thread-local hook
    /// state, or clear `menu_open` prematurely.
    pub(crate) fn try_enter_menu(&self) -> Option<MenuOpenGuard<'_>> {
        if self
            .menu_open
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return None;
        }
        if self
            .destroy_requested
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.menu_open
                .store(false, std::sync::atomic::Ordering::SeqCst);
            return None;
        }
        Some(MenuOpenGuard { control: self })
    }

    /// Signals teardown and returns `(published_hwnd, should_cancel_menu)` so callers cancel any
    /// active modal popup menu before posting `WM_APP_DESTROY`.
    #[must_use]
    pub(crate) fn begin_destroy(&self) -> (isize, bool) {
        self.destroy_requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let cancel_menu = self.menu_open.load(std::sync::atomic::Ordering::SeqCst);
        let hwnd_raw = self.hwnd_raw.load(std::sync::atomic::Ordering::SeqCst);
        (hwnd_raw, cancel_menu)
    }
}

/// Returns `true` when `point` lies inside the half-open rectangle `[left, right) x [top, bottom)`.
#[must_use]
pub(crate) const fn point_in_screen_rect(point: ScreenPoint, rect: ScreenRect) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

struct RunningBubble {
    control: Arc<BubbleThreadControl>,
    thread: Option<JoinHandle<()>>,
}

/// Manages optional native Win32 layered floating bubble windows for Primary and Secondary.
///
/// Zero idle cost when OFF: no Win32 HWND and no worker thread exist for a profile until its
/// floating bubble is enabled.
#[derive(Default)]
pub struct BubbleManager {
    slots: [Mutex<Option<RunningBubble>>; 2],
    toggles: [BubbleToggleCoordinator; 2],
}

impl BubbleManager {
    fn lock_slot(&self, profile: ProfileId) -> std::sync::MutexGuard<'_, Option<RunningBubble>> {
        match self.slots[profile.index()].lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Returns the serialized toggle coordinator for `profile`.
    #[must_use]
    pub fn toggle_coordinator(&self, profile: ProfileId) -> &BubbleToggleCoordinator {
        &self.toggles[profile.index()]
    }

    /// Returns `true` if `profile` currently has a live floating bubble window.
    #[must_use]
    pub fn is_running(&self, profile: ProfileId) -> bool {
        self.lock_slot(profile)
            .as_ref()
            .is_some_and(|running| running.control.hwnd_raw() != 0)
    }

    /// Creates and displays `profile`'s native Win32 layered floating bubble if not already live.
    ///
    /// Serialized per profile so rapid toggles can never create duplicate HWNDs or leak threads.
    pub fn ensure_started(
        &self,
        app: &AppHandle,
        profile: ProfileId,
        saved_pos: Option<(i32, i32)>,
        bridge: Arc<BubbleRuntimeBridge>,
    ) -> Result<(), String> {
        let mut slot = self.lock_slot(profile);
        if let Some(running) = slot.as_ref() {
            let live_hwnd = running.control.hwnd_raw();
            if live_hwnd != 0 {
                post_refresh_message(live_hwnd);
                return Ok(());
            }
            if let Some(mut dead) = slot.take()
                && let Some(handle) = dead.thread.take()
                && handle.thread().id() != std::thread::current().id()
            {
                let _ = handle.join();
            }
        }

        let running = spawn_platform_bubble(app.clone(), profile, saved_pos, bridge)?;
        *slot = Some(running);
        Ok(())
    }

    /// Cleanly destroys `profile`'s floating bubble HWND and joins its worker thread.
    ///
    /// Idempotent and serialized per profile; never deletes saved bubble coordinates.
    pub fn destroy_bubble(&self, profile: ProfileId) {
        let mut slot = self.lock_slot(profile);
        let Some(mut running) = slot.take() else {
            return;
        };

        post_destroy_message(&running.control);
        if let Some(handle) = running.thread.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }

    /// Cleanly destroys all active floating bubbles (used on app exit and update install).
    pub fn destroy_all(&self) {
        for profile in ProfileId::ALL {
            self.destroy_bubble(profile);
        }
    }

    /// Notifies `profile`'s live bubble (if any) to redraw with its updated unread badge.
    pub fn notify_unread_changed(&self, profile: ProfileId) {
        let slot = self.lock_slot(profile);
        if let Some(running) = slot.as_ref() {
            post_refresh_message(running.control.hwnd_raw());
        }
    }

    /// Notifies active bubbles that `bubble_snap_to_edge` changed; optionally snaps `snap_target`
    /// immediately to the nearest screen edge when toggled ON.
    pub fn notify_snap_changed(&self, enabled: bool, snap_target: Option<ProfileId>) {
        for profile in ProfileId::ALL {
            let slot = self.lock_slot(profile);
            if let Some(running) = slot.as_ref() {
                let snap_now = enabled && snap_target == Some(profile);
                post_snap_update_message(running.control.hwnd_raw(), enabled, snap_now);
            }
        }
    }

    /// Re-asserts `profile`'s bubble in topmost Z-order without activating or stealing focus.
    pub fn reassert_topmost(&self, profile: ProfileId) {
        let slot = self.lock_slot(profile);
        if let Some(running) = slot.as_ref() {
            post_topmost_message(running.control.hwnd_raw());
        }
    }
}

/// Queries the work area and effective DPI for the monitor nearest to `point`.
#[must_use]
pub fn monitor_work_area_and_dpi_for_point(point: ScreenPoint) -> (ScreenRect, u32) {
    #[cfg(target_os = "windows")]
    {
        win32_impl::monitor_work_area_and_dpi_for_point(point)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = point;
        (ScreenRect::new(0, 0, 1920, 1040), crate::bubble::BASE_DPI)
    }
}

fn spawn_platform_bubble(
    app: AppHandle,
    profile: ProfileId,
    saved_pos: Option<(i32, i32)>,
    bridge: Arc<BubbleRuntimeBridge>,
) -> Result<RunningBubble, String> {
    #[cfg(target_os = "windows")]
    {
        win32_impl::spawn_bubble(app, profile, saved_pos, bridge)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, profile, saved_pos, bridge);
        Err("Native Win32 floating bubbles are only supported on Windows".to_string())
    }
}

fn post_destroy_message(control: &BubbleThreadControl) {
    #[cfg(target_os = "windows")]
    win32_impl::post_destroy_message(control);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = control.begin_destroy();
    }
}

fn post_refresh_message(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    win32_impl::post_refresh_message(hwnd_raw);
    #[cfg(not(target_os = "windows"))]
    let _ = hwnd_raw;
}

fn post_snap_update_message(hwnd_raw: isize, enabled: bool, snap_now: bool) {
    #[cfg(target_os = "windows")]
    win32_impl::post_snap_update_message(hwnd_raw, enabled, snap_now);
    #[cfg(not(target_os = "windows"))]
    let _ = (hwnd_raw, enabled, snap_now);
}

fn post_topmost_message(hwnd_raw: isize) {
    #[cfg(target_os = "windows")]
    win32_impl::post_topmost_message(hwnd_raw);
    #[cfg(not(target_os = "windows"))]
    let _ = hwnd_raw;
}

#[cfg(target_os = "windows")]
mod win32_impl {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, OnceLock, mpsc};

    use tauri::AppHandle;
    use windows::Win32::Foundation::{
        COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
    };
    use windows::Win32::Graphics::Gdi::{
        AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
        CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
        GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTONEAREST,
        MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, ReleaseDC, SelectObject,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CREATESTRUCTW, CallNextHookEx, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, EnumThreadWindows,
        GWLP_USERDATA, GetClassNameW, GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowRect,
        GetWindowThreadProcessId, HC_ACTION, HHOOK, HMENU, HWND_TOPMOST, IDC_HAND, IsWindow,
        IsWindowVisible, LoadCursorW, MA_NOACTIVATE, MF_CHECKED, MF_SEPARATOR, MF_STRING,
        MF_UNCHECKED, MSG, MSLLHOOKSTRUCT, PostMessageW, PostQuitMessage, RegisterClassExW,
        SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_NOZORDER, SetCursor, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, ShowWindow,
        TPM_NOANIMATION, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
        TranslateMessage, ULW_ALPHA, UnhookWindowsHookEx, UpdateLayeredWindow, WH_MOUSE_LL, WM_APP,
        WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
        WM_NCACTIVATE, WM_NCCREATE, WM_NCDESTROY, WM_NULL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        WM_SETCURSOR, WM_XBUTTONDOWN, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };
    use windows_core::{BOOL, HSTRING, PCWSTR, w};

    const WM_MOUSELEAVE: u32 = 0x02A3;
    const POPUP_MENU_CLASS_UTF16: [u16; 6] = [
        b'#' as u16,
        b'3' as u16,
        b'2' as u16,
        b'7' as u16,
        b'6' as u16,
        b'8' as u16,
    ];

    use super::{
        BUBBLE_SPAWN_TIMEOUT, BubbleRuntimeBridge, BubbleThreadControl, RunningBubble,
        point_in_screen_rect,
    };
    use crate::bubble::{
        ScreenPoint, ScreenRect, ScreenSize, bubble_pixel_size, clamp_rect_to_work_area,
        compute_popover_position, default_bubble_position, exceeds_drag_threshold, normalize_dpi,
        render_bubble_bgra, snap_bubble_to_edge,
    };
    use crate::profile::ProfileId;

    const WM_APP_DESTROY: u32 = WM_APP + 1;
    const WM_APP_REFRESH: u32 = WM_APP + 2;
    const WM_APP_SET_SNAP: u32 = WM_APP + 3;
    const WM_APP_TOPMOST: u32 = WM_APP + 4;

    const CMD_SHOW_HIDE: usize = 1001;
    const CMD_SNAP_TO_EDGE: usize = 1002;
    const CMD_HIDE_BUBBLE: usize = 1003;

    const BUBBLE_CLASS_NAME: PCWSTR = w!("DuskBoxLayeredBubbleClass");

    static CLASS_REGISTERED: OnceLock<Result<(), String>> = OnceLock::new();

    struct OwnedScreenDc(HDC);
    impl Drop for OwnedScreenDc {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was returned by `GetDC(None)` and is exclusively owned here.
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
    }

    struct OwnedMemDc(HDC);
    impl Drop for OwnedMemDc {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was returned by `CreateCompatibleDC` and is exclusively owned here.
                unsafe {
                    let _ = DeleteDC(self.0);
                }
            }
        }
    }

    struct OwnedBitmap(HBITMAP);
    impl Drop for OwnedBitmap {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was returned by `CreateDIBSection` and is deselected before drop.
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0.0));
                }
            }
        }
    }

    struct OwnedMenu(HMENU);
    impl Drop for OwnedMenu {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: `self.0` was created by `CreatePopupMenu` and is exclusively owned here.
                unsafe {
                    let _ = DestroyMenu(self.0);
                }
            }
        }
    }

    #[derive(Clone, Copy, Default)]
    struct MenuHookContext {
        owner_hwnd: isize,
        owner_thread_id: u32,
        cancel_posted: bool,
    }

    thread_local! {
        static MENU_HOOK_CTX: Cell<MenuHookContext> = const {
            Cell::new(MenuHookContext {
                owner_hwnd: 0,
                owner_thread_id: 0,
                cancel_posted: false,
            })
        };
    }

    struct MenuHitSearch {
        point: ScreenPoint,
        found_menu_window: bool,
        hit_inside: bool,
    }

    unsafe extern "system" fn check_popup_menu_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if lparam.0 == 0 {
            return BOOL(0);
        }
        // SAFETY: `hwnd` is provided by `EnumThreadWindows` for our bubble thread.
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return BOOL(1);
        }
        let mut class_buf = [0u16; 16];
        // SAFETY: `class_buf` is a writable UTF-16 stack buffer.
        let len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
        if len != POPUP_MENU_CLASS_UTF16.len() as i32
            || class_buf[..POPUP_MENU_CLASS_UTF16.len()] != POPUP_MENU_CLASS_UTF16
        {
            return BOOL(1);
        }

        // SAFETY: `lparam` points to the stack-owned `MenuHitSearch` in `is_point_inside_thread_popup_menu`.
        let search = unsafe { &mut *(lparam.0 as *mut MenuHitSearch) };
        search.found_menu_window = true;

        let mut rect = RECT::default();
        // SAFETY: `hwnd` is a visible popup menu window and `rect` is a writable stack local.
        if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
            let bounds = ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom);
            if point_in_screen_rect(search.point, bounds) {
                search.hit_inside = true;
                return BOOL(0);
            }
        }
        BOOL(1)
    }

    fn is_point_inside_thread_popup_menu(point: ScreenPoint, owner_thread_id: u32) -> bool {
        if owner_thread_id == 0 {
            return true;
        }
        let mut search = MenuHitSearch {
            point,
            found_menu_window: false,
            hit_inside: false,
        };
        // SAFETY: `search` stays valid on this stack frame for the entire synchronous
        // `EnumThreadWindows` call.
        unsafe {
            let _ = EnumThreadWindows(
                owner_thread_id,
                Some(check_popup_menu_window_proc),
                LPARAM(&raw mut search as isize),
            );
        }
        // If no `#32768` menu window is visible yet, avoid cancelling prematurely.
        !search.found_menu_window || search.hit_inside
    }

    unsafe extern "system" fn menu_mouse_ll_proc(
        code: i32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if code == HC_ACTION as i32 {
            let msg = wparam.0 as u32;
            if matches!(
                msg,
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
            ) && lparam.0 != 0
            {
                let ctx = MENU_HOOK_CTX.get();
                if ctx.owner_hwnd != 0 && !ctx.cancel_posted {
                    // SAFETY: When `code == HC_ACTION` in `WH_MOUSE_LL`, `lparam` points to `MSLLHOOKSTRUCT`.
                    let info = unsafe { *(lparam.0 as *const MSLLHOOKSTRUCT) };
                    let pt = ScreenPoint::new(info.pt.x, info.pt.y);
                    if !is_point_inside_thread_popup_menu(pt, ctx.owner_thread_id) {
                        MENU_HOOK_CTX.set(MenuHookContext {
                            cancel_posted: true,
                            ..ctx
                        });
                        let owner = HWND(ctx.owner_hwnd as *mut c_void);
                        // SAFETY: Non-blocking `PostMessageW` posts `WM_CANCELMODE` to this thread's
                        // bubble HWND so `bubble_wndproc` ends the popup menu via `EndMenu()`
                        // without stealing foreground focus from active apps or games.
                        unsafe {
                            let _ = PostMessageW(Some(owner), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
        }
        // SAFETY: Always pass through the mouse event without swallowing it or stealing focus.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Strictly RAII-scoped low-level mouse dismissal hook installed only for the duration of
    /// `TrackPopupMenuEx` and unhooked immediately on drop.
    struct ScopedMenuDismissHook {
        hook: HHOOK,
    }

    impl ScopedMenuDismissHook {
        fn install(owner_hwnd: HWND) -> Self {
            // SAFETY: `owner_hwnd` is valid on this bubble thread.
            let owner_thread_id = unsafe { GetWindowThreadProcessId(owner_hwnd, None) };
            MENU_HOOK_CTX.set(MenuHookContext {
                owner_hwnd: owner_hwnd.0 as isize,
                owner_thread_id,
                cancel_posted: false,
            });
            // SAFETY: `GetModuleHandleW(None)` retrieves the current process module handle.
            let hmod = unsafe { GetModuleHandleW(None) }
                .ok()
                .map(|m| HINSTANCE(m.0));
            // SAFETY: `WH_MOUSE_LL` is pumped by this thread's modal `TrackPopupMenuEx` loop and
            // is strictly unhooked in `Drop` the moment `TrackPopupMenuEx` returns.
            let hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(menu_mouse_ll_proc), hmod, 0) }
                .unwrap_or_default();
            Self { hook }
        }
    }

    impl Drop for ScopedMenuDismissHook {
        fn drop(&mut self) {
            if !self.hook.is_invalid() {
                // SAFETY: `self.hook` was installed on this thread by `SetWindowsHookExW`.
                unsafe {
                    let _ = UnhookWindowsHookEx(self.hook);
                }
            }
            MENU_HOOK_CTX.set(MenuHookContext::default());
        }
    }

    /// Stack-pinned per-bubble window state owned by `run_bubble_thread` and accessed strictly via
    /// shared `&BubbleWindowState` + `Cell` interior mutability in `bubble_wndproc`.
    ///
    /// This eliminates re-entrant `&mut` aliasing UB, `WM_NCDESTROY` use-after-free, and
    /// `CreateWindowExW` double-free bugs.
    struct BubbleWindowState {
        app: AppHandle,
        profile: ProfileId,
        bridge: Arc<BubbleRuntimeBridge>,
        control: Arc<BubbleThreadControl>,
        dpi: Cell<u32>,
        size: Cell<i32>,
        pos: Cell<ScreenPoint>,
        hovered: Cell<bool>,
        pressed: Cell<bool>,
        dragging: Cell<bool>,
        cancelling_menu: Cell<bool>,
        drag_cursor_start: Cell<ScreenPoint>,
        drag_window_start: Cell<ScreenPoint>,
    }

    fn ensure_window_class_registered() -> Result<(), String> {
        CLASS_REGISTERED
            .get_or_init(|| {
                // SAFETY: `GetModuleHandleW(None)` retrieves the current process module handle.
                let module = unsafe { GetModuleHandleW(None) }
                    .map_err(|err| format!("GetModuleHandleW failed: {err}"))?;
                let hinstance = HINSTANCE(module.0);

                // SAFETY: `IDC_HAND` is a predefined system cursor resource ID.
                let cursor = unsafe { LoadCursorW(None, IDC_HAND) }.unwrap_or_default();

                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(bubble_wndproc),
                    hInstance: hinstance,
                    hCursor: cursor,
                    lpszClassName: BUBBLE_CLASS_NAME,
                    ..Default::default()
                };

                // SAFETY: `wc` is fully initialized with a static UTF-16 class name and valid `wndproc`.
                let atom = unsafe { RegisterClassExW(&wc) };
                if atom == 0 {
                    return Err("RegisterClassExW failed for DuskBoxLayeredBubbleClass".to_string());
                }
                Ok(())
            })
            .clone()
    }

    fn monitor_info_and_dpi(hmon: HMONITOR) -> (ScreenRect, u32) {
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `mi.cbSize` is initialized to `sizeof(MONITORINFO)` and `hmon` is from Win32.
        let ok = unsafe { GetMonitorInfoW(hmon, &raw mut mi) }.as_bool();
        let rect = if ok {
            ScreenRect::new(
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            )
        } else {
            ScreenRect::new(0, 0, 1920, 1040)
        };

        let mut dpi_x: u32 = crate::bubble::BASE_DPI;
        let mut dpi_y: u32 = crate::bubble::BASE_DPI;
        // SAFETY: `hmon` is a valid monitor handle and `dpi_x`/`dpi_y` are writable stack locals.
        let dpi =
            if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }
                .is_ok()
            {
                normalize_dpi(dpi_x)
            } else {
                crate::bubble::BASE_DPI
            };

        (rect, dpi)
    }

    pub fn monitor_work_area_and_dpi_for_point(point: ScreenPoint) -> (ScreenRect, u32) {
        // SAFETY: `MonitorFromPoint` with `MONITOR_DEFAULTTONEAREST` always returns a valid monitor.
        let hmon = unsafe {
            MonitorFromPoint(
                POINT {
                    x: point.x,
                    y: point.y,
                },
                MONITOR_DEFAULTTONEAREST,
            )
        };
        monitor_info_and_dpi(hmon)
    }

    fn primary_monitor_work_area_and_dpi() -> (ScreenRect, u32) {
        // SAFETY: `MonitorFromPoint((0, 0), MONITOR_DEFAULTTOPRIMARY)` returns the primary monitor.
        let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        monitor_info_and_dpi(hmon)
    }

    pub fn spawn_bubble(
        app: AppHandle,
        profile: ProfileId,
        saved_pos: Option<(i32, i32)>,
        bridge: Arc<BubbleRuntimeBridge>,
    ) -> Result<RunningBubble, String> {
        ensure_window_class_registered()?;

        let (startup_tx, startup_rx) = mpsc::sync_channel::<Result<isize, String>>(1);
        let control = Arc::new(BubbleThreadControl::default());
        let worker_control = Arc::clone(&control);
        let thread_name = match profile {
            ProfileId::Primary => "duskbox-bubble-primary",
            ProfileId::Secondary => "duskbox-bubble-secondary",
        };

        let handle = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                run_bubble_thread(app, profile, saved_pos, bridge, worker_control, startup_tx);
            })
            .map_err(|err| format!("failed to spawn bubble thread ({profile:?}): {err}"))?;

        match startup_rx.recv_timeout(BUBBLE_SPAWN_TIMEOUT) {
            Ok(Ok(_hwnd_raw)) => Ok(RunningBubble {
                control,
                thread: Some(handle),
            }),
            Ok(Err(err)) => {
                control.request_destroy();
                let _ = handle.join();
                Err(err)
            }
            Err(err) => {
                // Signal abort/destroy BEFORE joining so a late-starting bubble thread exits
                // immediately instead of hanging `handle.join()` forever in `GetMessageW`.
                post_destroy_message(&control);
                let _ = handle.join();
                Err(format!(
                    "timed out waiting for bubble window startup ({profile:?}): {err}"
                ))
            }
        }
    }

    fn run_bubble_thread(
        app: AppHandle,
        profile: ProfileId,
        saved_pos: Option<(i32, i32)>,
        bridge: Arc<BubbleRuntimeBridge>,
        control: Arc<BubbleThreadControl>,
        startup_tx: mpsc::SyncSender<Result<isize, String>>,
    ) {
        if control.is_destroy_requested() {
            return;
        }

        let (work_area, dpi) = match saved_pos {
            Some((x, y)) => monitor_work_area_and_dpi_for_point(ScreenPoint::new(x, y)),
            None => primary_monitor_work_area_and_dpi(),
        };
        let size = bubble_pixel_size(dpi);
        let initial_pos = match saved_pos {
            Some((x, y)) => {
                clamp_rect_to_work_area(ScreenPoint::new(x, y), ScreenSize::square(size), work_area)
            }
            None => default_bubble_position(profile, work_area, dpi),
        };

        // SAFETY: `GetModuleHandleW(None)` returns the current executable module handle.
        let module = match unsafe { GetModuleHandleW(None) } {
            Ok(m) => m,
            Err(err) => {
                let _ = startup_tx.send(Err(format!("GetModuleHandleW failed: {err}")));
                return;
            }
        };

        // Owned strictly on this thread's stack frame and dropped ONLY AFTER `GetMessageW` exits
        // and the HWND is destroyed (never freed inside `WM_NCDESTROY`).
        let state = BubbleWindowState {
            app,
            profile,
            bridge,
            control: Arc::clone(&control),
            dpi: Cell::new(dpi),
            size: Cell::new(size),
            pos: Cell::new(initial_pos),
            hovered: Cell::new(false),
            pressed: Cell::new(false),
            dragging: Cell::new(false),
            cancelling_menu: Cell::new(false),
            drag_cursor_start: Cell::new(ScreenPoint::new(0, 0)),
            drag_window_start: Cell::new(initial_pos),
        };
        let state_ptr: *const BubbleWindowState = &raw const state;

        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
        let title = HSTRING::from(match profile {
            ProfileId::Primary => "DuskBox Bubble",
            ProfileId::Secondary => "DuskBox [2] Bubble",
        });

        // SAFETY: `BUBBLE_CLASS_NAME` is registered, and `state_ptr` points to the stack-pinned
        // `BubbleWindowState` above which outlives `hwnd` and the entire `GetMessageW` loop.
        let hwnd = match unsafe {
            CreateWindowExW(
                ex_style,
                BUBBLE_CLASS_NAME,
                &title,
                WS_POPUP,
                initial_pos.x,
                initial_pos.y,
                size,
                size,
                None,
                None,
                Some(HINSTANCE(module.0)),
                Some(state_ptr.cast::<c_void>()),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(err) => {
                let _ = startup_tx.send(Err(format!("CreateWindowExW failed: {err}")));
                return;
            }
        };

        // Publish HWND before checking `is_destroy_requested` (`SeqCst` handshake with spawn timeout).
        control.set_hwnd(hwnd.0 as isize);
        if control.is_destroy_requested() {
            // SAFETY: `hwnd` is owned by this thread; synchronously destroys it before returning.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            control.set_hwnd(0);
            return;
        }

        // Sync actual window DPI in case Windows assigned a different monitor DPI on creation.
        // SAFETY: `hwnd` is a valid window owned by this thread.
        let win_dpi = unsafe { GetDpiForWindow(hwnd) };
        if win_dpi >= crate::bubble::MIN_DPI {
            let normalized = normalize_dpi(win_dpi);
            if normalized != state.dpi.get() {
                let new_size = bubble_pixel_size(normalized);
                state.dpi.set(normalized);
                state.size.set(new_size);
                state.pos.set(clamp_rect_to_work_area(
                    state.pos.get(),
                    ScreenSize::square(new_size),
                    work_area,
                ));
            }
        }

        // Paint per-pixel alpha bitmap and reveal without stealing focus.
        update_layered_bubble(hwnd, &state);
        // SAFETY: `hwnd` is a valid `WS_EX_NOACTIVATE | WS_EX_TOPMOST` window on this thread.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }

        let _ = startup_tx.send(Ok(hwnd.0 as isize));

        // Re-check abort right before entering the blocking message loop.
        if control.is_destroy_requested() {
            // SAFETY: `hwnd` is owned by this thread.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            control.set_hwnd(0);
            return;
        }

        // Standard Win32 message loop for this bubble thread.
        let mut msg = MSG::default();
        loop {
            // SAFETY: `msg` is a writable stack `MSG` for this thread's message queue.
            let res = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
            if res.0 <= 0 {
                break;
            }
            // SAFETY: `msg` was retrieved by `GetMessageW` on this thread.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Defensive cleanup if the loop exited without destroying `hwnd` first.
        // SAFETY: `hwnd` belongs to this thread; clear user data and destroy before `state` drops.
        unsafe {
            if IsWindow(Some(hwnd)).as_bool() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
        control.set_hwnd(0);
    }

    pub fn post_destroy_message(control: &BubbleThreadControl) {
        let (published_hwnd, cancel_menu) = control.begin_destroy();
        if published_hwnd == 0 {
            return;
        }
        let hwnd = HWND(published_hwnd as *mut c_void);
        // SAFETY: `PostMessageW` is thread-safe and non-blocking. Because `published_hwnd` is
        // cleared in `WM_NCDESTROY` and on thread exit, destroyed handles are never targeted.
        // Cancel any active modal context menu before requesting window destruction so
        // `destroy_bubble()` `handle.join()` never hangs.
        unsafe {
            if cancel_menu {
                let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
            }
            let _ = PostMessageW(Some(hwnd), WM_APP_DESTROY, WPARAM(0), LPARAM(0));
        }
    }

    pub fn post_refresh_message(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: `PostMessageW` is thread-safe and non-blocking.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
        }
    }

    pub fn post_snap_update_message(hwnd_raw: isize, enabled: bool, snap_now: bool) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: `PostMessageW` is thread-safe and non-blocking.
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_APP_SET_SNAP,
                WPARAM(usize::from(enabled)),
                LPARAM(isize::from(snap_now)),
            );
        }
    }

    pub fn post_topmost_message(hwnd_raw: isize) {
        if hwnd_raw == 0 {
            return;
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        // SAFETY: `PostMessageW` is thread-safe and non-blocking.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_TOPMOST, WPARAM(0), LPARAM(0));
        }
    }

    fn update_layered_bubble(hwnd: HWND, state: &BubbleWindowState) {
        let unread_count = state.bridge.unread_count.load(Ordering::Acquire);
        let dpi = state.dpi.get();
        let hovered = state.hovered.get();
        let pos = state.pos.get();
        let (width, height, bgra) = render_bubble_bgra(state.profile, unread_count, dpi, hovered);
        if width <= 0 || height <= 0 {
            return;
        }

        // SAFETY: `GetDC(None)` acquires the desktop screen DC, released via `OwnedScreenDc`.
        let screen_dc = OwnedScreenDc(unsafe { GetDC(None) });
        if screen_dc.0.is_invalid() {
            return;
        }

        // SAFETY: `CreateCompatibleDC` creates a memory DC compatible with `screen_dc`, freed via `OwnedMemDc`.
        let mem_dc = OwnedMemDc(unsafe { CreateCompatibleDC(Some(screen_dc.0)) });
        if mem_dc.0.is_invalid() {
            return;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // Top-down DIB matching `render_bubble_bgra` row order.
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `bmi` describes a valid 32bpp top-down DIB; `bits_ptr` receives the pixel buffer
        // valid for the lifetime of `dib` (`width * height * 4` bytes).
        let Ok(dib) = (unsafe {
            CreateDIBSection(
                Some(screen_dc.0),
                &bmi,
                DIB_RGB_COLORS,
                &raw mut bits_ptr,
                None,
                0,
            )
        }) else {
            return;
        };
        let dib = OwnedBitmap(dib);
        if bits_ptr.is_null() {
            return;
        }

        let byte_len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        if bgra.len() != byte_len {
            return;
        }

        // SAFETY: `bits_ptr` points to `byte_len` writable bytes owned by `dib`, and `bgra` has
        // exact length `byte_len` with non-overlapping memory.
        unsafe {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits_ptr.cast::<u8>(), byte_len);
        }

        // SAFETY: `mem_dc.0` and `dib.0` are valid GDI handles; old bitmap is restored before `dib` drops.
        let old_obj = unsafe { SelectObject(mem_dc.0, HGDIOBJ(dib.0.0)) };
        if old_obj.is_invalid() {
            return;
        }

        let pt_dst = POINT { x: pos.x, y: pos.y };
        let pt_src = POINT { x: 0, y: 0 };
        let wnd_size = SIZE {
            cx: width,
            cy: height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        // SAFETY: `hwnd` is a `WS_EX_LAYERED` window on this thread, `mem_dc` holds the premultiplied
        // 32bpp BGRA DIB, and all point/size/blend pointers refer to initialized stack locals.
        let _ = unsafe {
            UpdateLayeredWindow(
                hwnd,
                Some(screen_dc.0),
                Some(&pt_dst),
                Some(&wnd_size),
                Some(mem_dc.0),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        };

        // SAFETY: Restore previous GDI object before `OwnedBitmap` deletes `dib`.
        unsafe {
            let _ = SelectObject(mem_dc.0, old_obj);
        }
    }

    /// Repositions the profile's open compact popover smoothly alongside its bubble using
    /// asynchronous cross-thread Win32 `SetWindowPos(SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER |
    /// SWP_ASYNCWINDOWPOS)` so the bubble worker thread never blocks on the Tauri main UI thread.
    fn reposition_coupled_popover(state: &BubbleWindowState, work_area: ScreenRect) {
        let raw_popover = state.bridge.popover_hwnd.load(Ordering::Acquire);
        if raw_popover == 0 {
            return;
        }
        let popover_hwnd = HWND(raw_popover as *mut c_void);

        // SAFETY: Checking `IsWindow`, same-process ownership (`GetWindowThreadProcessId`), and
        // `IsWindowVisible` before querying/moving avoids acting on a hidden, closing, or recycled
        // window handle belonging to another process.
        let mut owner_pid: u32 = 0;
        let valid_visible = unsafe {
            IsWindow(Some(popover_hwnd)).as_bool()
                && GetWindowThreadProcessId(popover_hwnd, Some(&raw mut owner_pid)) != 0
                && owner_pid == std::process::id()
                && IsWindowVisible(popover_hwnd).as_bool()
        };
        if !valid_visible {
            return;
        }

        let mut rect = RECT::default();
        // SAFETY: `popover_hwnd` is verified valid and `rect` is a writable stack local.
        if unsafe { GetWindowRect(popover_hwnd, &raw mut rect) }.is_err() {
            return;
        }
        let popover_size = ScreenSize::new(
            rect.right.saturating_sub(rect.left),
            rect.bottom.saturating_sub(rect.top),
        );
        if popover_size.width <= 0 || popover_size.height <= 0 {
            return;
        }

        let target = compute_popover_position(
            state.pos.get(),
            state.size.get(),
            popover_size,
            work_area,
            state.dpi.get(),
        );

        // SAFETY: `popover_hwnd` belongs to the Tauri main UI thread; `SWP_ASYNCWINDOWPOS` posts
        // the reposition asynchronously so the bubble thread can never AB-BA deadlock with
        // `destroy_bubble()` / `Quit DuskBox` on the main UI thread.
        unsafe {
            let _ = SetWindowPos(
                popover_hwnd,
                None,
                target.x,
                target.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS,
            );
        }
    }

    fn show_bubble_context_menu(
        hwnd: HWND,
        app: AppHandle,
        profile: ProfileId,
        bridge: &BubbleRuntimeBridge,
        control: &BubbleThreadControl,
        pos: ScreenPoint,
        size: i32,
    ) {
        let Some(menu_guard) = control.try_enter_menu() else {
            return;
        };

        // SAFETY: `CreatePopupMenu` creates a native Win32 context menu destroyed via `OwnedMenu`.
        let Ok(raw_menu) = (unsafe { CreatePopupMenu() }) else {
            return;
        };
        let menu = OwnedMenu(raw_menu);

        let show_hide_label = match profile {
            ProfileId::Primary => HSTRING::from("Show / Hide DuskBox"),
            ProfileId::Secondary => HSTRING::from("Show / Hide Account 2"),
        };
        let snap_label = HSTRING::from("Snap to Screen Edge");
        let hide_bubble_label = HSTRING::from("Hide Bubble");

        let snap_checked = bridge.snap_to_edge.load(Ordering::Acquire);
        let snap_flags = MF_STRING
            | if snap_checked {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };

        // SAFETY: `menu.0` is a valid HMENU and all labels are null-terminated UTF-16 `HSTRING`s.
        unsafe {
            let _ = AppendMenuW(menu.0, MF_STRING, CMD_SHOW_HIDE, &show_hide_label);
            let _ = AppendMenuW(menu.0, snap_flags, CMD_SNAP_TO_EDGE, &snap_label);
            let _ = AppendMenuW(menu.0, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu.0, MF_STRING, CMD_HIDE_BUBBLE, &hide_bubble_label);
        }

        let mut cursor = POINT::default();
        // SAFETY: `cursor` is a writable stack `POINT`.
        if unsafe { GetCursorPos(&raw mut cursor) }.is_err() {
            cursor = POINT {
                x: pos.x + size / 2,
                y: pos.y + size / 2,
            };
        }

        if control.is_destroy_requested() {
            return;
        }

        // Security / Focus Invariant: NEVER steal foreground focus before tracking the menu so
        // right-clicking the bubble never interrupts active apps or Borderless Fullscreen games.
        // Instead, install a strictly RAII-scoped mouse dismissal hook that posts `WM_CANCELMODE`
        // when a click lands outside the popup menu bounds and unhooks immediately on return.
        let chosen = {
            let _dismiss_hook = ScopedMenuDismissHook::install(hwnd);
            let tpm_flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_NOANIMATION;
            // SAFETY: `menu.0` and `hwnd` are valid on this thread; `TPM_RETURNCMD` returns the
            // chosen menu item ID synchronously in `BOOL.0`.
            unsafe { TrackPopupMenuEx(menu.0, tpm_flags.0, cursor.x, cursor.y, hwnd, None) }
        };

        // Clear `menu_open` immediately once `TrackPopupMenuEx` returns.
        drop(menu_guard);

        if control.is_destroy_requested() {
            return;
        }

        // SAFETY: Posting `WM_NULL` cleans up menu loop state per Win32 TrackPopupMenuEx guidance.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        }

        let cmd_id = chosen.0 as usize;
        match cmd_id {
            CMD_SHOW_HIDE => {
                let app_ui = app.clone();
                let _ = app.run_on_main_thread(move || {
                    crate::tray::toggle_profile_visibility(&app_ui, profile);
                });
            }
            CMD_SNAP_TO_EDGE => {
                let next_snap = !snap_checked;
                tauri::async_runtime::spawn_blocking(move || {
                    crate::set_bubble_snap_to_edge(&app, next_snap, Some(profile));
                });
            }
            CMD_HIDE_BUBBLE => {
                tauri::async_runtime::spawn_blocking(move || {
                    crate::set_bubble_enabled(&app, profile, false);
                });
            }
            _ => {}
        }
    }

    fn persist_bubble_pos_async(app: &AppHandle, profile: ProfileId, pos: ScreenPoint) {
        let app_clone = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            crate::persist_bubble_position(&app_clone, profile, (pos.x, pos.y));
        });
    }

    fn apply_bubble_move(
        hwnd: HWND,
        state: &BubbleWindowState,
        pos: ScreenPoint,
        work_area: ScreenRect,
    ) {
        state.pos.set(pos);
        // SAFETY: `hwnd` is owned by this thread; `SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER`
        // moves the layered bubble without stealing focus.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                pos.x,
                pos.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            );
        }
        reposition_coupled_popover(state, work_area);
    }

    fn handle_display_change(hwnd: HWND, state: &BubbleWindowState) {
        let old_pos = state.pos.get();
        let old_size = state.size.get();
        let center = ScreenPoint::new(
            old_pos.x.saturating_add(old_size / 2),
            old_pos.y.saturating_add(old_size / 2),
        );
        let (work_area, mon_dpi) = monitor_work_area_and_dpi_for_point(center);
        let new_dpi = normalize_dpi(mon_dpi);
        let new_size = bubble_pixel_size(new_dpi);
        let new_pos = clamp_rect_to_work_area(old_pos, ScreenSize::square(new_size), work_area);

        state.dpi.set(new_dpi);
        state.size.set(new_size);
        state.pos.set(new_pos);

        update_layered_bubble(hwnd, state);
        reposition_coupled_popover(state, work_area);

        if new_pos != old_pos {
            persist_bubble_pos_async(&state.app, state.profile, new_pos);
        }
    }

    fn cancel_active_menu(state: &BubbleWindowState) {
        if state.control.is_menu_open() && !state.cancelling_menu.replace(true) {
            // SAFETY: Guarded against re-entrancy; ends this thread's active popup menu cleanly.
            unsafe {
                let _ = EndMenu();
            }
            state.cancelling_menu.set(false);
        }
    }

    unsafe extern "system" fn bubble_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                // SAFETY: `lparam` points to a valid `CREATESTRUCTW` during `WM_NCCREATE`.
                let create_param = unsafe { (*cs).lpCreateParams };
                // SAFETY: `hwnd` is valid and `GWLP_USERDATA` stores the stack-pinned state pointer.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create_param as isize);
                }
            }
            // SAFETY: Standard Win32 default handling for `WM_NCCREATE`.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        if msg == WM_NCDESTROY {
            // SAFETY: Clear the published HWND immediately while the stack-pinned state is still
            // alive, then detach `GWLP_USERDATA`. `BubbleWindowState` is dropped strictly by
            // `run_bubble_thread` AFTER the `GetMessageW` loop exits.
            unsafe {
                let raw_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const BubbleWindowState;
                if !raw_ptr.is_null() {
                    (*raw_ptr).control.set_hwnd(0);
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
        }

        // SAFETY: `GWLP_USERDATA` holds either 0 or a valid `*const BubbleWindowState` owned by
        // `run_bubble_thread` on this thread's stack until after `GetMessageW` exits.
        let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const BubbleWindowState;
        if raw_ptr.is_null() {
            // SAFETY: No state attached; delegate to default window procedure.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        // SAFETY: Shared `&BubbleWindowState` + `Cell` interior mutability permits arbitrary Win32
        // re-entrant callbacks without `&mut` aliasing UB, and `state` outlives `WM_NCDESTROY`.
        let state = unsafe { &*raw_ptr };

        match msg {
            // Focus protection: NEVER activate the bubble on click or non-client activation.
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_NCACTIVATE => LRESULT(0),
            // Lifecycle protection: ignore external `WM_CLOSE`; bubbles are destroyed strictly
            // via `WM_APP_DESTROY` by `BubbleManager` so slots never desync or hold stale HWNDs.
            WM_CLOSE => LRESULT(0),

            WM_CANCELMODE => {
                cancel_active_menu(state);
                // SAFETY: Standard Win32 default handling for `WM_CANCELMODE`.
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }

            WM_SETCURSOR => {
                // SAFETY: `IDC_HAND` is a predefined system cursor ID.
                if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_HAND) } {
                    // SAFETY: `cursor` is a valid system cursor handle.
                    unsafe {
                        let _ = SetCursor(Some(cursor));
                    }
                }
                LRESULT(1)
            }

            WM_LBUTTONDOWN => {
                let mut cursor = POINT::default();
                // SAFETY: `cursor` is a writable stack `POINT`.
                if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                    state.pressed.set(true);
                    state.dragging.set(false);
                    state
                        .drag_cursor_start
                        .set(ScreenPoint::new(cursor.x, cursor.y));
                    state.drag_window_start.set(state.pos.get());
                    // SAFETY: Captures mouse events until `WM_LBUTTONUP` or `WM_CAPTURECHANGED`.
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                LRESULT(0)
            }

            WM_MOUSEMOVE => {
                if !state.hovered.get() {
                    state.hovered.set(true);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: `tme` is fully initialized with `cbSize` and a valid `hwnd`.
                    unsafe {
                        let _ = TrackMouseEvent(&raw mut tme);
                    }
                    update_layered_bubble(hwnd, state);
                }

                if state.pressed.get() {
                    let mut cursor = POINT::default();
                    // SAFETY: `cursor` is a writable stack `POINT`.
                    if unsafe { GetCursorPos(&raw mut cursor) }.is_ok() {
                        let current = ScreenPoint::new(cursor.x, cursor.y);
                        let drag_start = state.drag_cursor_start.get();
                        if !state.dragging.get()
                            && exceeds_drag_threshold(drag_start, current, state.dpi.get())
                        {
                            state.dragging.set(true);
                        }

                        if state.dragging.get() {
                            let win_start = state.drag_window_start.get();
                            let dx = current.x.saturating_sub(drag_start.x);
                            let dy = current.y.saturating_sub(drag_start.y);
                            let raw_pos = ScreenPoint::new(
                                win_start.x.saturating_add(dx),
                                win_start.y.saturating_add(dy),
                            );
                            let (work_area, _) = monitor_work_area_and_dpi_for_point(current);
                            let clamped = clamp_rect_to_work_area(
                                raw_pos,
                                ScreenSize::square(state.size.get()),
                                work_area,
                            );
                            apply_bubble_move(hwnd, state, clamped, work_area);
                        }
                    }
                }
                LRESULT(0)
            }

            WM_LBUTTONUP => {
                if state.pressed.get() {
                    let was_dragging = state.dragging.get();
                    state.pressed.set(false);
                    state.dragging.set(false);
                    // SAFETY: Releases capture previously acquired in `WM_LBUTTONDOWN`.
                    unsafe {
                        let _ = ReleaseCapture();
                    }

                    let pos = state.pos.get();
                    let size = state.size.get();
                    let dpi = state.dpi.get();
                    if was_dragging {
                        let center = ScreenPoint::new(
                            pos.x.saturating_add(size / 2),
                            pos.y.saturating_add(size / 2),
                        );
                        let (work_area, _) = monitor_work_area_and_dpi_for_point(center);
                        let final_pos = if state.bridge.snap_to_edge.load(Ordering::Acquire) {
                            snap_bubble_to_edge(pos, size, work_area, dpi)
                        } else {
                            clamp_rect_to_work_area(pos, ScreenSize::square(size), work_area)
                        };
                        apply_bubble_move(hwnd, state, final_pos, work_area);
                        persist_bubble_pos_async(&state.app, state.profile, final_pos);
                    } else {
                        // Left click (< 6 logical px movement): toggle Compact Popover Mode.
                        let app = state.app.clone();
                        let app_ui = app.clone();
                        let profile = state.profile;
                        let _ = app.run_on_main_thread(move || {
                            crate::tray::handle_bubble_left_click(&app_ui, profile, pos, size, dpi);
                        });
                    }
                }
                LRESULT(0)
            }

            WM_CAPTURECHANGED => {
                state.pressed.set(false);
                state.dragging.set(false);
                LRESULT(0)
            }

            WM_MOUSELEAVE => {
                if state.hovered.get() {
                    state.hovered.set(false);
                    update_layered_bubble(hwnd, state);
                }
                LRESULT(0)
            }

            WM_RBUTTONUP => {
                if state.control.is_destroy_requested() {
                    return LRESULT(0);
                }
                // Clone owned handles and copy geometry strictly before entering `TrackPopupMenuEx`.
                let app = state.app.clone();
                let profile = state.profile;
                let bridge = Arc::clone(&state.bridge);
                let control = Arc::clone(&state.control);
                let pos = state.pos.get();
                let size = state.size.get();

                show_bubble_context_menu(hwnd, app, profile, &bridge, &control, pos, size);

                if control.is_destroy_requested() {
                    // SAFETY: `TrackPopupMenuEx` and its RAII guards have exited cleanly;
                    // honor the deferred teardown request on this owning thread.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                LRESULT(0)
            }

            WM_DPICHANGED => {
                let old_size = state.size.get();
                let old_pos = state.pos.get();
                let new_dpi = normalize_dpi((wparam.0 & 0xFFFF) as u32);
                let new_size = bubble_pixel_size(new_dpi);
                let target_pos = if state.dragging.get() {
                    let delta = (old_size - new_size) / 2;
                    let win_start = state.drag_window_start.get();
                    state.drag_window_start.set(ScreenPoint::new(
                        win_start.x.saturating_add(delta),
                        win_start.y.saturating_add(delta),
                    ));
                    ScreenPoint::new(
                        old_pos.x.saturating_add(delta),
                        old_pos.y.saturating_add(delta),
                    )
                } else if lparam.0 != 0 {
                    // SAFETY: Windows passes a valid `*const RECT` in `lparam` for `WM_DPICHANGED`.
                    let suggested = unsafe { *(lparam.0 as *const RECT) };
                    ScreenPoint::new(suggested.left, suggested.top)
                } else {
                    old_pos
                };
                let center = ScreenPoint::new(
                    target_pos.x.saturating_add(new_size / 2),
                    target_pos.y.saturating_add(new_size / 2),
                );
                let (work_area, _) = monitor_work_area_and_dpi_for_point(center);
                state.dpi.set(new_dpi);
                state.size.set(new_size);
                state.pos.set(clamp_rect_to_work_area(
                    target_pos,
                    ScreenSize::square(new_size),
                    work_area,
                ));

                update_layered_bubble(hwnd, state);
                reposition_coupled_popover(state, work_area);
                LRESULT(0)
            }

            WM_DISPLAYCHANGE => {
                handle_display_change(hwnd, state);
                LRESULT(0)
            }

            WM_APP_REFRESH => {
                update_layered_bubble(hwnd, state);
                LRESULT(0)
            }

            WM_APP_SET_SNAP => {
                let enabled = wparam.0 != 0;
                let snap_now = lparam.0 != 0;
                state.bridge.snap_to_edge.store(enabled, Ordering::Release);
                if enabled && snap_now {
                    let pos = state.pos.get();
                    let size = state.size.get();
                    let dpi = state.dpi.get();
                    let center = ScreenPoint::new(
                        pos.x.saturating_add(size / 2),
                        pos.y.saturating_add(size / 2),
                    );
                    let (work_area, _) = monitor_work_area_and_dpi_for_point(center);
                    let snapped = snap_bubble_to_edge(pos, size, work_area, dpi);
                    if snapped != pos {
                        apply_bubble_move(hwnd, state, snapped, work_area);
                        persist_bubble_pos_async(&state.app, state.profile, snapped);
                    }
                }
                LRESULT(0)
            }

            WM_APP_TOPMOST => {
                // SAFETY: Re-asserts topmost Z-order without moving, resizing, or activating.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                LRESULT(0)
            }

            WM_APP_DESTROY => {
                state.control.request_destroy();
                if state.control.is_menu_open() {
                    // Cancel the active modal context menu; `WM_RBUTTONUP` will call
                    // `DestroyWindow(hwnd)` immediately once `TrackPopupMenuEx` unwinds.
                    cancel_active_menu(state);
                } else {
                    // SAFETY: `hwnd` is owned by this thread; destroys window and triggers `WM_DESTROY`.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                LRESULT(0)
            }

            WM_DESTROY => {
                // SAFETY: Terminates this bubble thread's `GetMessageW` loop cleanly.
                unsafe {
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }

            // SAFETY: Unhandled messages delegate to the standard Win32 default window procedure.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn bubble_toggle_coordinator_coalesces_rapid_toggles_and_serializes_worker() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;

        let coord = Arc::new(BubbleToggleCoordinator::default());

        // Rapid On -> Off -> On before worker starts coalesces to a single `true`.
        assert!(coord.enqueue_toggle(true));
        assert!(!coord.enqueue_toggle(false));
        assert!(!coord.enqueue_toggle(true));
        assert!(coord.has_pending_toggle());

        let mut applied = Vec::new();
        coord.run_worker(|desired| applied.push(desired));
        assert_eq!(applied, vec![true]);
        assert!(!coord.has_pending_toggle());

        // Concurrent rapid toggle storm never exceeds concurrency 1 and converges cleanly.
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let last_seen = Arc::new(AtomicBool::new(false));

        let mut handles = Vec::new();
        for desired in [true, false, true, false, true, false] {
            let c = Arc::clone(&coord);
            let a = Arc::clone(&active);
            let m = Arc::clone(&max_active);
            let l = Arc::clone(&last_seen);
            handles.push(std::thread::spawn(move || {
                if c.enqueue_toggle(desired) {
                    c.run_worker(|state| {
                        let cur = a.fetch_add(1, Ordering::AcqRel) + 1;
                        m.fetch_max(cur, Ordering::AcqRel);
                        std::thread::sleep(Duration::from_millis(2));
                        l.store(state, Ordering::Release);
                        a.fetch_sub(1, Ordering::AcqRel);
                    });
                }
            }));
        }
        for h in handles {
            assert!(h.join().is_ok());
        }
        assert_eq!(max_active.load(Ordering::Acquire), 1);
    }

    #[test]
    fn bubble_win_never_calls_set_foreground_window_and_uses_noactivate_styles() {
        let prod_source = include_str!("bubble_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");

        assert!(
            !prod_source.contains("SetForegroundWindow"),
            "bubble_win.rs must NEVER call SetForegroundWindow so games/apps never lose focus"
        );
        assert!(
            prod_source.contains("WS_EX_LAYERED")
                && prod_source.contains("WS_EX_TOOLWINDOW")
                && prod_source.contains("WS_EX_NOACTIVATE")
                && prod_source.contains("WS_EX_TOPMOST"),
            "bubble window must use layered toolwindow noactivate topmost extended styles"
        );
        assert!(
            prod_source.contains("UpdateLayeredWindow")
                && prod_source.contains("SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER")
                && prod_source
                    .contains("SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS")
                && prod_source.contains("WM_DPICHANGED")
                && prod_source.contains("WM_DISPLAYCHANGE")
                && prod_source.contains("MA_NOACTIVATE"),
            "bubble_win.rs must implement UpdateLayeredWindow, async cross-thread coupled SetWindowPos, DPI/display handling, and MA_NOACTIVATE"
        );
        assert!(
            !prod_source.contains("Box::into_raw")
                && !prod_source.contains("Box::from_raw")
                && !prod_source.contains("&mut *raw_ptr"),
            "bubble_win.rs must keep BubbleWindowState stack-pinned and never take re-entrant &mut *raw_ptr or Box::from_raw in WM_NCDESTROY"
        );
        assert!(
            prod_source.contains("WH_MOUSE_LL")
                && prod_source.contains("SetWindowsHookExW")
                && prod_source.contains("UnhookWindowsHookEx")
                && prod_source.contains("WM_CANCELMODE")
                && prod_source.contains("EndMenu"),
            "bubble_win.rs must install an RAII-scoped mouse dismissal hook and cancel active popup menus via WM_CANCELMODE / EndMenu"
        );
    }

    #[test]
    fn bubble_toggle_coordinator_recovers_from_panic_and_isolates_profiles() {
        let manager = BubbleManager::default();
        let primary_coord = manager.toggle_coordinator(ProfileId::Primary);
        let secondary_coord = manager.toggle_coordinator(ProfileId::Secondary);

        // Enqueueing on Primary must not affect Secondary's independent coordinator.
        assert!(primary_coord.enqueue_toggle(true));
        assert!(primary_coord.has_pending_toggle());
        assert!(!secondary_coord.has_pending_toggle());
        assert!(secondary_coord.enqueue_toggle(false));

        let panic_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            primary_coord.run_worker(|_| {
                panic!("simulated bubble toggle unwind");
            });
        }));
        assert!(panic_result.is_err());

        // ActiveGuard must clear `worker_active` on panic so Primary toggles never wedge.
        assert!(primary_coord.enqueue_toggle(false));
        let mut primary_applied = Vec::new();
        primary_coord.run_worker(|desired| primary_applied.push(desired));
        assert_eq!(primary_applied, vec![false]);

        // Secondary's queued toggle drains independently.
        let mut secondary_applied = Vec::new();
        secondary_coord.run_worker(|desired| secondary_applied.push(desired));
        assert_eq!(secondary_applied, vec![false]);
    }

    #[test]
    fn bubble_manager_idle_operations_are_safe_and_idempotent() {
        let manager = BubbleManager::default();
        for profile in ProfileId::ALL {
            assert!(!manager.is_running(profile));
            manager.notify_unread_changed(profile);
            manager.reassert_topmost(profile);
            manager.destroy_bubble(profile);
            assert!(!manager.is_running(profile));
        }

        manager.notify_snap_changed(true, Some(ProfileId::Primary));
        manager.notify_snap_changed(false, Some(ProfileId::Secondary));
        manager.destroy_all();
        assert!(!manager.is_running(ProfileId::Primary));
        assert!(!manager.is_running(ProfileId::Secondary));
    }

    #[test]
    fn bubble_runtime_bridge_defaults_and_atomic_updates_are_independent() {
        let bridge_snap_on = BubbleRuntimeBridge::new(true);
        let bridge_snap_off = BubbleRuntimeBridge::new(false);

        assert_eq!(bridge_snap_on.popover_hwnd.load(Ordering::Acquire), 0);
        assert_eq!(bridge_snap_on.unread_count.load(Ordering::Acquire), 0);
        assert!(bridge_snap_on.snap_to_edge.load(Ordering::Acquire));
        assert!(!bridge_snap_off.snap_to_edge.load(Ordering::Acquire));

        bridge_snap_on.popover_hwnd.store(0x1234, Ordering::Release);
        bridge_snap_on.unread_count.store(12, Ordering::Release);
        assert_eq!(bridge_snap_on.popover_hwnd.load(Ordering::Acquire), 0x1234);
        assert_eq!(bridge_snap_on.unread_count.load(Ordering::Acquire), 12);
        assert_eq!(bridge_snap_off.popover_hwnd.load(Ordering::Acquire), 0);
        assert_eq!(bridge_snap_off.unread_count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn bubble_thread_control_tracks_menu_open_and_cancels_on_destroy() {
        let control = BubbleThreadControl::default();
        assert_eq!(control.hwnd_raw(), 0);
        assert!(!control.is_menu_open());
        assert!(!control.is_destroy_requested());

        control.set_hwnd(0x4242);
        assert_eq!(control.hwnd_raw(), 0x4242);

        // Entering context menu marks `menu_open = true`, rejects nested re-entrant entry, and
        // dropping the guard clears it.
        {
            let guard = control
                .try_enter_menu()
                .unwrap_or_else(|| panic!("menu entry must succeed while bubble is alive"));
            assert!(control.is_menu_open());
            assert!(
                control.try_enter_menu().is_none(),
                "nested re-entrant menu entry must fail closed without clobbering menu_open"
            );
            assert!(control.is_menu_open());
            drop(guard);
        }
        assert!(!control.is_menu_open());

        // Calling `begin_destroy` while a context menu is open MUST report `cancel_menu = true`.
        let open_guard = control
            .try_enter_menu()
            .unwrap_or_else(|| panic!("menu entry must succeed before destroy"));
        assert!(control.is_menu_open());
        let (hwnd, cancel_menu) = control.begin_destroy();
        assert_eq!(hwnd, 0x4242);
        assert!(cancel_menu);
        assert!(control.is_destroy_requested());
        drop(open_guard);
        assert!(!control.is_menu_open());

        // Clearing `hwnd` on `WM_NCDESTROY` prevents `begin_destroy` from targeting a stale handle.
        control.set_hwnd(0);
        assert_eq!(control.begin_destroy(), (0, false));

        // Once destroy is requested, subsequent menu attempts fail closed immediately.
        assert!(control.try_enter_menu().is_none());
        assert!(!control.is_menu_open());
    }

    #[test]
    fn bubble_thread_control_handshake_aborts_late_spawn_and_concurrent_menu_entry() {
        // 1. Late-starting spawn thread publishes HWND after timeout requested destroy:
        //    the `SeqCst` handshake ensures the worker observes `is_destroy_requested() == true`
        //    and exits immediately without hanging `handle.join()`.
        let late_control = Arc::new(BubbleThreadControl::default());
        let (abort_sent_tx, abort_sent_rx) = std::sync::mpsc::channel::<()>();
        let worker_ctl = Arc::clone(&late_control);

        let handle = std::thread::spawn(move || {
            // Simulate slow `CreateWindowExW` completing after caller's timeout fired.
            let _ = abort_sent_rx.recv_timeout(Duration::from_secs(2));
            worker_ctl.set_hwnd(0x7777);
            assert!(
                worker_ctl.is_destroy_requested(),
                "late-starting worker must observe spawn-timeout abort before entering GetMessageW"
            );
            worker_ctl.set_hwnd(0);
        });

        let (published_hwnd, cancel_menu) = late_control.begin_destroy();
        assert_eq!(published_hwnd, 0);
        assert!(!cancel_menu);
        let _ = abort_sent_tx.send(());
        assert!(handle.join().is_ok());
        assert_eq!(late_control.hwnd_raw(), 0);

        // 2. Concurrent menu entry vs destroy handshake: every iteration must either reject menu
        //    entry (`None`) OR report `cancel_menu = true` to `begin_destroy()`.
        for _ in 0..64 {
            let ctl = Arc::new(BubbleThreadControl::default());
            ctl.set_hwnd(0x9999);
            let ctl_menu = Arc::clone(&ctl);
            let menu_thread = std::thread::spawn(move || {
                let entered = ctl_menu.try_enter_menu();
                let was_entered = entered.is_some();
                if let Some(guard) = entered {
                    std::thread::yield_now();
                    drop(guard);
                }
                was_entered
            });
            let (_, saw_menu) = ctl.begin_destroy();
            let menu_entered = menu_thread
                .join()
                .unwrap_or_else(|_| panic!("menu thread must not panic"));
            // If `menu_thread` dropped its guard before `begin_destroy` read `menu_open`,
            // `saw_menu` can be false ONLY because the menu already exited! In all cases,
            // `is_menu_open` is false after join and no menu can remain open after destroy.
            assert!(
                !ctl.is_menu_open(),
                "menu_open must be false after teardown (entered={menu_entered}, saw_menu={saw_menu})"
            );
            assert!(ctl.is_destroy_requested());
        }
    }

    #[test]
    fn popup_menu_hit_test_handles_edges_and_negative_monitor_coordinates() {
        let menu_rect = ScreenRect::new(-1200, 300, -1000, 420);
        assert!(point_in_screen_rect(
            ScreenPoint::new(-1200, 300),
            menu_rect
        ));
        assert!(point_in_screen_rect(
            ScreenPoint::new(-1001, 419),
            menu_rect
        ));
        assert!(point_in_screen_rect(
            ScreenPoint::new(-1100, 360),
            menu_rect
        ));

        // Right/bottom edges are exclusive; outside clicks must return false to dismiss menu.
        assert!(!point_in_screen_rect(
            ScreenPoint::new(-1000, 360),
            menu_rect
        ));
        assert!(!point_in_screen_rect(
            ScreenPoint::new(-1100, 420),
            menu_rect
        ));
        assert!(!point_in_screen_rect(
            ScreenPoint::new(-1201, 360),
            menu_rect
        ));
        assert!(!point_in_screen_rect(ScreenPoint::new(500, 500), menu_rect));
    }
}
