use std::path::Path;
use std::sync::atomic::Ordering;

use tauri::{AppHandle, Manager, WebviewWindow};

use crate::nav_gate;
use crate::profile::ProfileId;
use crate::tray::AppState;

/// Converts an `(r, g, b)` color to a Win32 `COLORREF` (`0x00BBGGRR`).
#[must_use]
pub const fn rgb_to_colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// Warm amber/gold DWM border color (`#D97706`) applied to the Secondary Account window.
pub const SECONDARY_DWM_BORDER_COLOR: u32 = rgb_to_colorref(0xD9, 0x77, 0x06);

/// Dark warm amber/gold DWM caption tint (`#2B1D0B`) applied to the Secondary Account window.
pub const SECONDARY_DWM_CAPTION_COLOR: u32 = rgb_to_colorref(0x2B, 0x1D, 0x0B);

/// Registry value name under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub const AUTOSTART_VALUE_NAME: &str = "DuskBox";

/// Windows taskbar theme derived from `SystemUsesLightTheme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarTheme {
    Dark,
    Light,
}

/// WebView2 `ICoreWebView2_19::SetMemoryUsageTargetLevel` target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryTarget {
    Normal,
    Low,
}

/// Per-profile media permission toggle snapshot enforced by WebView2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CallPermissions {
    pub allow_microphone: bool,
    pub allow_camera: bool,
}

/// Decision returned by DuskBox's fail-closed WebView2 permission evaluator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Deny,
}

/// Exact HTTPS origins allowed to request Microphone, Camera, and Autoplay permissions.
pub const PERMISSION_ALLOWLISTED_ORIGINS: &[&str] = &[
    "https://www.messenger.com",
    "https://messenger.com",
    "https://www.facebook.com",
    "https://web.facebook.com",
    "https://m.facebook.com",
];

/// WebView2 `COREWEBVIEW2_PERMISSION_KIND` integer values verified against SDK bindings.
pub const PERMISSION_KIND_UNKNOWN: i32 = 0;
pub const PERMISSION_KIND_MICROPHONE: i32 = 1;
pub const PERMISSION_KIND_CAMERA: i32 = 2;
pub const PERMISSION_KIND_GEOLOCATION: i32 = 3;
pub const PERMISSION_KIND_NOTIFICATIONS: i32 = 4;
pub const PERMISSION_KIND_OTHER_SENSORS: i32 = 5;
pub const PERMISSION_KIND_CLIPBOARD_READ: i32 = 6;
pub const PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS: i32 = 7;
pub const PERMISSION_KIND_FILE_READ_WRITE: i32 = 8;
pub const PERMISSION_KIND_AUTOPLAY: i32 = 9;
pub const PERMISSION_KIND_LOCAL_FONTS: i32 = 10;
pub const PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES: i32 = 11;
pub const PERMISSION_KIND_WINDOW_MANAGEMENT: i32 = 12;

/// Returns `true` ONLY when `raw_uri` is a valid HTTPS URL whose exact origin (default port,
/// no userinfo, no trailing DNS dot) matches [`PERMISSION_ALLOWLISTED_ORIGINS`].
#[must_use]
pub fn is_permission_allowlisted_uri(raw_uri: &str) -> bool {
    let Ok(url) = url::Url::parse(raw_uri) else {
        return false;
    };
    if url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    if raw_host.ends_with('.') {
        return false;
    }
    let origin = url.origin().ascii_serialization();
    PERMISSION_ALLOWLISTED_ORIGINS.contains(&origin.as_str())
}

/// Evaluates a WebView2 `PermissionRequested` event against DuskBox's fail-closed origin and
/// permission-kind policy.
#[must_use]
pub fn evaluate_permission_request(
    raw_uri: &str,
    permission_kind: i32,
    permissions: CallPermissions,
) -> PermissionDecision {
    if !is_permission_allowlisted_uri(raw_uri) {
        return PermissionDecision::Deny;
    }

    match permission_kind {
        PERMISSION_KIND_MICROPHONE => {
            if permissions.allow_microphone {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Deny
            }
        }
        PERMISSION_KIND_CAMERA => {
            if permissions.allow_camera {
                PermissionDecision::Allow
            } else {
                PermissionDecision::Deny
            }
        }
        PERMISSION_KIND_AUTOPLAY => PermissionDecision::Allow,
        _ => PermissionDecision::Deny,
    }
}

/// Returns `true` when a stored non-default WebView2 profile permission (`raw_origin`,
/// `permission_kind`) is NOT one of DuskBox's explicitly managed Meta call permissions and
/// must be reset to `COREWEBVIEW2_PERMISSION_STATE_DEFAULT` on startup so legacy `v0.5.0`
/// profile grants (such as Notifications, Geolocation, ClipboardRead, or non-allowlisted
/// origins) can never silently bypass `PermissionRequested`.
#[must_use]
pub fn should_reset_stored_profile_permission(raw_origin: &str, permission_kind: i32) -> bool {
    !(is_permission_allowlisted_uri(raw_origin)
        && matches!(
            permission_kind,
            PERMISSION_KIND_MICROPHONE | PERMISSION_KIND_CAMERA | PERMISSION_KIND_AUTOPLAY
        ))
}

/// WebView2 `COREWEBVIEW2_WEB_ERROR_STATUS` integer values used for offline filtering.
pub const WEB_ERROR_SERVER_UNREACHABLE: i32 = 6;
pub const WEB_ERROR_TIMEOUT: i32 = 7;
pub const WEB_ERROR_CONNECTION_ABORTED: i32 = 9;
pub const WEB_ERROR_CONNECTION_RESET: i32 = 10;
pub const WEB_ERROR_DISCONNECTED: i32 = 11;
pub const WEB_ERROR_CANNOT_CONNECT: i32 = 12;
pub const WEB_ERROR_HOST_NAME_NOT_RESOLVED: i32 = 13;
pub const WEB_ERROR_OPERATION_CANCELED: i32 = 14;

/// Maps Windows `SystemUsesLightTheme` registry DWORD to [`TaskbarTheme`].
/// Defaults to [`TaskbarTheme::Dark`] when unavailable.
#[must_use]
pub const fn parse_system_uses_light_theme(dword: Option<u32>) -> TaskbarTheme {
    match dword {
        Some(1) => TaskbarTheme::Light,
        _ => TaskbarTheme::Dark,
    }
}

/// Returns `true` ONLY for genuine network/offline WebView2 navigation errors.
///
/// Explicitly returns `false` for `COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED` (14)
/// so intentional cancellations from `nav_gate.rs` (such as opening external links in the OS
/// browser) or SPA transitions never trigger a false offline screen.
#[must_use]
pub const fn is_offline_web_error_code(status_code: i32) -> bool {
    matches!(
        status_code,
        WEB_ERROR_SERVER_UNREACHABLE
            | WEB_ERROR_TIMEOUT
            | WEB_ERROR_CONNECTION_ABORTED
            | WEB_ERROR_CONNECTION_RESET
            | WEB_ERROR_DISCONNECTED
            | WEB_ERROR_CANNOT_CONNECT
            | WEB_ERROR_HOST_NAME_NOT_RESOLVED
    )
}

/// Decides whether a top-frame WebView2 `NavigationCompleted` event should display the
/// local offline fallback page.
#[must_use]
pub const fn should_show_offline_fallback(is_success: bool, web_error_status: i32) -> bool {
    !is_success && is_offline_web_error_code(web_error_status)
}

/// Formats a quoted Windows `Run` registry command line (`"<exe_path>" <arg>`).
///
/// Fails closed if `exe_path` is not absolute, contains non-UTF-8 sequences, quotes, NUL,
/// or control characters, or if `arg` contains whitespace, quotes, NUL, or control characters.
pub fn format_autostart_command(exe_path: &Path, arg: &str) -> Result<String, &'static str> {
    if !exe_path.is_absolute() {
        return Err("autostart executable path must be absolute");
    }
    let exe = exe_path
        .to_str()
        .ok_or("autostart executable path must be valid UTF-8")?;
    if exe.is_empty()
        || exe
            .chars()
            .any(|ch| ch == '"' || ch == '\0' || ch.is_control())
    {
        return Err("autostart executable path contains forbidden characters");
    }
    if arg.is_empty()
        || arg
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\0' || ch.is_control())
    {
        return Err("autostart argument contains forbidden characters");
    }

    Ok(format!("\"{exe}\" {arg}"))
}

/// Evaluates a Windows `StartupApproved\Run` binary value to determine whether startup is enabled.
///
/// Windows encodes enabled entries with an even status byte (e.g., `0x02`) and an all-zero
/// 8-byte FILETIME tail (`bytes[4..12]`); disabled entries set bit 0 (`0x03`) and a timestamp.
#[must_use]
pub fn is_startup_approved_enabled(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return true;
    }
    (bytes[0] & 1) == 0 && bytes[4..12].iter().all(|&b| b == 0)
}

/// Returns `true` if DuskBox autostart is registered and enabled under `HKCU` ONLY.
#[must_use]
pub fn is_autostart_enabled() -> bool {
    #[cfg(target_os = "windows")]
    {
        is_hkcu_autostart_enabled()
    }
    #[cfg(not(target_os = "windows"))]
    {
        false
    }
}

/// Enables or disables DuskBox autostart strictly under `HKCU\...\Run` with a quoted exe path.
pub fn set_autostart_enabled(enabled: bool, arg: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        set_hkcu_autostart_enabled(enabled, arg)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (enabled, arg);
        Err("Windows autostart is only supported on Windows".into())
    }
}

/// Detects the current Windows taskbar theme from
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`.
#[must_use]
pub fn detect_taskbar_theme() -> TaskbarTheme {
    #[cfg(target_os = "windows")]
    {
        parse_system_uses_light_theme(read_system_uses_light_theme_dword())
    }
    #[cfg(not(target_os = "windows"))]
    {
        TaskbarTheme::Dark
    }
}

/// Applies the requested WebView2 `MemoryUsageTargetLevel` without calling `TrySuspend`.
pub fn set_memory_usage_target(window: &WebviewWindow, target: MemoryTarget) {
    set_memory_usage_target_if(window, target, || true);
}

/// Applies the requested WebView2 `MemoryUsageTargetLevel` on the UI thread only if
/// `should_apply()` still returns `true` at the moment the UI thread executes the callback.
pub fn set_memory_usage_target_if<F>(window: &WebviewWindow, target: MemoryTarget, should_apply: F)
where
    F: FnOnce() -> bool + Send + 'static,
{
    #[cfg(target_os = "windows")]
    {
        if let Err(err) = window.with_webview(move |platform_webview| {
            if !should_apply() {
                return;
            }
            apply_webview2_memory_target(&platform_webview.controller(), target);
        }) {
            eprintln!("DuskBox: failed to access WebView2 for memory target ({target:?}): {err}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, target, should_apply);
    }
}

/// Applies a dark warm amber/gold Windows border and caption tint (`DWMWA_BORDER_COLOR` and
/// `DWMWA_CAPTION_COLOR`) to the Secondary Account window via `DwmSetWindowAttribute`.
///
/// Fails gracefully on older Windows 10 builds (prior to Windows 11 22000) where these DWM
/// attributes return `E_INVALIDARG`.
pub fn apply_secondary_window_tint(window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        match window.hwnd() {
            Ok(hwnd) => {
                apply_dwm_window_colors(
                    hwnd.0,
                    SECONDARY_DWM_BORDER_COLOR,
                    SECONDARY_DWM_CAPTION_COLOR,
                );
            }
            Err(err) => {
                eprintln!("DuskBox: HWND unavailable for Secondary DWM tint: {err}");
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
    }
}

/// Hooks WebView2 top-frame `NavigationCompleted` to display `ui/index.html` only on
/// genuine network/offline failures, arming strictly `profile`'s one-shot fallback gate.
pub fn install_offline_navigation_handler(window: &WebviewWindow, profile: ProfileId) {
    #[cfg(target_os = "windows")]
    {
        let app_handle = window.app_handle().clone();
        if let Err(err) = window.with_webview(move |platform_webview| {
            attach_navigation_completed_handler(
                &platform_webview.controller(),
                app_handle,
                profile,
            );
        }) {
            eprintln!("DuskBox: failed to attach offline navigation handler ({profile:?}): {err}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, profile);
    }
}

/// Attaches DuskBox's fail-closed WebView2 `PermissionRequested` handler to `window` (for both
/// profile windows and managed `call-*` child windows) and optionally synchronizes the owning
/// `ICoreWebView2Profile4` permission state across all 5 allowlisted HTTPS Meta origins.
pub fn install_permission_handler(
    window: &WebviewWindow,
    profile: ProfileId,
    sync_profile_state: bool,
) {
    #[cfg(target_os = "windows")]
    {
        let app_handle = window.app_handle().clone();

        if let Err(err) = window.with_webview(move |platform_webview| {
            let controller = platform_webview.controller();
            attach_permission_requested_handler(&controller, app_handle.clone(), profile);
            if sync_profile_state {
                // Read live permissions on the UI thread right before syncing so a rapid toggle
                // cannot be overwritten by a stale pre-dispatch snapshot.
                let live_perms = app_handle
                    .try_state::<AppState>()
                    .map(|state| state.profile(profile).call_permissions())
                    .unwrap_or_default();
                sync_webview2_profile_permissions(&controller, profile, live_perms, true);
            }
        }) {
            eprintln!("DuskBox: failed to attach permission handler ({profile:?}): {err}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, profile, sync_profile_state);
    }
}

/// Immediately synchronizes `profile`'s `ICoreWebView2Profile4` permission state across all 5
/// allowlisted HTTPS Meta origins so Chromium's cached profile permissions (including immediate
/// revocation) match the user's current `Allow Microphone` and `Allow Camera` tray toggles across
/// the profile window and any open `call-*` windows sharing its WebView2 environment.
pub fn sync_profile_permissions(
    app: &AppHandle,
    profile: ProfileId,
    _permissions: CallPermissions,
) {
    #[cfg(target_os = "windows")]
    {
        let target_window = app.get_webview_window(profile.window_label()).or_else(|| {
            app.try_state::<AppState>().and_then(|state| {
                state
                    .profile(profile)
                    .active_call_windows()
                    .into_iter()
                    .find_map(|label| app.get_webview_window(&label))
            })
        });

        let Some(window) = target_window else {
            return;
        };

        let app_handle = app.clone();
        if let Err(err) = window.with_webview(move |platform_webview| {
            // Re-read the latest live toggle state on the UI thread (failing closed if AppState
            // is unavailable) so queued callbacks never write a stale ALLOW after an OFF toggle.
            let live_perms = app_handle
                .try_state::<AppState>()
                .map(|state| state.profile(profile).call_permissions())
                .unwrap_or_default();
            sync_webview2_profile_permissions(
                &platform_webview.controller(),
                profile,
                live_perms,
                false,
            );
        }) {
            eprintln!("DuskBox: failed to sync WebView2 profile permissions ({profile:?}): {err}");
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, profile, _permissions);
    }
}

#[cfg(target_os = "windows")]
struct OwnedHkey(windows::Win32::System::Registry::HKEY);

#[cfg(target_os = "windows")]
impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened or created by `RegOpenKeyExW` / `RegCreateKeyExW`
            // and is exclusively owned by this RAII wrapper.
            unsafe {
                let _ = windows::Win32::System::Registry::RegCloseKey(self.0);
            }
        }
    }
}

#[cfg(target_os = "windows")]
const STARTUP_APPROVED_ENABLED_BYTES: [u8; 12] = [
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

#[cfg(target_os = "windows")]
fn is_hkcu_autostart_enabled() -> bool {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegGetValueW,
    };
    use windows_core::w;

    // 1. Check whether `HKCU\...\Run\DuskBox` exists as a non-empty REG_SZ.
    let mut run_size: u32 = 0;
    // SAFETY: `HKEY_CURRENT_USER` is a predefined root handle, subkey and value names are
    // null-terminated UTF-16 literals, and querying with `pvdata = None` only writes the byte
    // length into `run_size`.
    let run_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            w!("DuskBox"),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&raw mut run_size),
        )
    };
    if run_status != ERROR_SUCCESS || run_size <= 2 {
        return false;
    }

    // 2. Respect Windows Task Manager / Settings disable flag in `HKCU\...\StartupApproved\Run`.
    let mut approved_buf = [0u8; 32];
    let mut approved_size = approved_buf.len() as u32;
    // SAFETY: `approved_buf` is a writable 32-byte stack buffer, `approved_size` holds its exact
    // byte capacity, and `RRF_RT_REG_BINARY` restricts output to binary data.
    let approved_status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"),
            w!("DuskBox"),
            RRF_RT_REG_BINARY,
            None,
            Some(approved_buf.as_mut_ptr().cast::<c_void>()),
            Some(&raw mut approved_size),
        )
    };

    match approved_status {
        ERROR_SUCCESS => {
            let len = (approved_size as usize).min(approved_buf.len());
            is_startup_approved_enabled(&approved_buf[..len])
        }
        ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA => true,
        _ => true,
    }
}

#[cfg(target_os = "windows")]
fn set_hkcu_autostart_enabled(enabled: bool, arg: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_BINARY, REG_OPTION_NON_VOLATILE, REG_SZ,
        RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows_core::{PCWSTR, w};

    if enabled {
        let exe_path = std::env::current_exe()
            .map_err(|err| format!("failed to resolve current executable path: {err}"))?;
        let command = format_autostart_command(&exe_path, arg).map_err(str::to_string)?;
        let utf16_bytes: Vec<u8> = command
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();

        let mut raw_run_key = HKEY::default();
        // SAFETY: `HKEY_CURRENT_USER` is a predefined root handle, the subkey is a static
        // UTF-16 literal, and `raw_run_key` is a valid writable out-pointer closed via `OwnedHkey`.
        let open_status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &raw mut raw_run_key,
                None,
            )
        };
        if open_status != ERROR_SUCCESS {
            return Err(format!(
                "RegCreateKeyExW(HKCU\\...\\Run) failed with Win32 error {}",
                open_status.0
            ));
        }
        let run_key = OwnedHkey(raw_run_key);

        // SAFETY: `run_key.0` is an open HKCU key with `KEY_SET_VALUE`, value name is a static
        // UTF-16 literal, and `utf16_bytes` is a valid null-terminated UTF-16LE `REG_SZ` slice.
        let set_status =
            unsafe { RegSetValueExW(run_key.0, w!("DuskBox"), None, REG_SZ, Some(&utf16_bytes)) };
        if set_status != ERROR_SUCCESS {
            return Err(format!(
                "RegSetValueExW(HKCU\\...\\Run\\DuskBox) failed with Win32 error {}",
                set_status.0
            ));
        }

        // Clear any Task Manager disable override under HKCU if the key exists.
        let mut raw_approved_key = HKEY::default();
        // SAFETY: `HKEY_CURRENT_USER` and the static UTF-16 subkey are valid; `OwnedHkey` closes
        // `raw_approved_key` if opened successfully.
        let approved_open = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"),
                None,
                KEY_SET_VALUE,
                &raw mut raw_approved_key,
            )
        };
        if approved_open == ERROR_SUCCESS {
            let approved_key = OwnedHkey(raw_approved_key);
            // SAFETY: `approved_key.0` is open with `KEY_SET_VALUE` and `STARTUP_APPROVED_ENABLED_BYTES`
            // is a valid 12-byte `REG_BINARY` slice.
            let approved_set = unsafe {
                RegSetValueExW(
                    approved_key.0,
                    w!("DuskBox"),
                    None,
                    REG_BINARY,
                    Some(&STARTUP_APPROVED_ENABLED_BYTES),
                )
            };
            if approved_set != ERROR_SUCCESS {
                return Err(format!(
                    "RegSetValueExW(StartupApproved\\Run\\DuskBox) failed with Win32 error {}",
                    approved_set.0
                ));
            }
        } else if approved_open != ERROR_FILE_NOT_FOUND {
            return Err(format!(
                "RegOpenKeyExW(StartupApproved\\Run) failed with Win32 error {}",
                approved_open.0
            ));
        }

        Ok(())
    } else {
        let mut raw_run_key = HKEY::default();
        // SAFETY: `HKEY_CURRENT_USER` and static UTF-16 literal subkey are valid; `OwnedHkey`
        // closes `raw_run_key` if opened successfully.
        let open_status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
                None,
                KEY_SET_VALUE,
                &raw mut raw_run_key,
            )
        };
        if open_status == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if open_status != ERROR_SUCCESS {
            return Err(format!(
                "RegOpenKeyExW(HKCU\\...\\Run) failed with Win32 error {}",
                open_status.0
            ));
        }
        let run_key = OwnedHkey(raw_run_key);

        // SAFETY: `run_key.0` is an open HKCU key with `KEY_SET_VALUE` and value name is a static
        // UTF-16 literal.
        let del_status = unsafe { RegDeleteValueW(run_key.0, w!("DuskBox")) };
        if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "RegDeleteValueW(HKCU\\...\\Run\\DuskBox) failed with Win32 error {}",
                del_status.0
            ))
        }
    }
}

#[cfg(target_os = "windows")]
fn read_system_uses_light_theme_dword() -> Option<u32> {
    use std::ffi::c_void;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows_core::w;

    let mut value: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;

    // SAFETY: `HKEY_CURRENT_USER` is a predefined root handle, the subkey and value names are
    // null-terminated UTF-16 literals (`w!(...)`), `value` is a valid aligned `u32` buffer,
    // `size` accurately holds `sizeof(u32)`, and `RRF_RT_REG_DWORD` restricts output to 4 bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast::<c_void>()),
            Some(&raw mut size),
        )
    };

    if status == ERROR_SUCCESS && size == std::mem::size_of::<u32>() as u32 {
        Some(value)
    } else {
        None
    }
}

#[cfg(target_os = "windows")]
fn apply_webview2_memory_target(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    target: MemoryTarget,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        ICoreWebView2_19,
    };
    use windows_core::Interface;

    let level = match target {
        MemoryTarget::Normal => COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        MemoryTarget::Low => COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
    };

    // SAFETY: `controller` is a valid COM interface pointer provided by Tauri's `with_webview`
    // on the WebView2 UI thread. `CoreWebView2()` and `SetMemoryUsageTargetLevel` are standard
    // WebView2 COM calls; older runtimes that lack `ICoreWebView2_19` return `Err` from `cast()`
    // and are handled gracefully without panicking.
    let core = match unsafe { controller.CoreWebView2() } {
        Ok(core) => core,
        Err(err) => {
            eprintln!("DuskBox: CoreWebView2 unavailable for memory target ({target:?}): {err}");
            return;
        }
    };

    let Ok(webview19) = core.cast::<ICoreWebView2_19>() else {
        eprintln!(
            "DuskBox: WebView2 runtime does not support ICoreWebView2_19; skipping memory target"
        );
        return;
    };

    // SAFETY: `webview19` was obtained via successful `QueryInterface` on the UI thread,
    // and `level` is a valid `COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL` enum constant.
    if let Err(err) = unsafe { webview19.SetMemoryUsageTargetLevel(level) } {
        eprintln!("DuskBox: SetMemoryUsageTargetLevel({target:?}) failed: {err}");
    }
}

#[cfg(target_os = "windows")]
fn apply_dwm_window_colors(raw_hwnd: *mut std::ffi::c_void, border_color: u32, caption_color: u32) {
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DwmSetWindowAttribute,
    };

    if raw_hwnd.is_null() {
        return;
    }

    let hwnd = HWND(raw_hwnd);
    let size = std::mem::size_of::<u32>() as u32;

    // SAFETY: `hwnd` is a non-null native window handle obtained from Tauri's `WebviewWindow::hwnd()`,
    // `border_color` and `caption_color` are valid stack-allocated Win32 `COLORREF` (`u32`) values,
    // and `size` equals `sizeof(u32)`. Older Windows 10 builds that do not support these attributes
    // return an `Err` HRESULT, which is intentionally ignored so tinting fails gracefully.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_color).cast::<c_void>(),
            size,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&raw const caption_color).cast::<c_void>(),
            size,
        );
    }
}

#[cfg(target_os = "windows")]
fn attach_navigation_completed_handler(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    app_handle: AppHandle,
    profile: ProfileId,
) {
    use url::Url;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_WEB_ERROR_STATUS, ICoreWebView2, ICoreWebView2NavigationCompletedEventArgs,
    };
    use webview2_com::{NavigationCompletedEventHandler, take_pwstr};
    use windows_core::{BOOL, HSTRING, PWSTR};

    // SAFETY: `controller` is a valid COM pointer provided by `with_webview` on the UI thread.
    let core = match unsafe { controller.CoreWebView2() } {
        Ok(core) => core,
        Err(err) => {
            eprintln!("DuskBox: CoreWebView2 unavailable for NavigationCompleted hook: {err}");
            return;
        }
    };

    let handler = NavigationCompletedEventHandler::create(Box::new(
        move |sender: Option<ICoreWebView2>,
              args: Option<ICoreWebView2NavigationCompletedEventArgs>| {
            let (Some(webview), Some(args)) = (sender, args) else {
                return Ok(());
            };

            let mut is_success = BOOL(0);
            let mut web_error_status = COREWEBVIEW2_WEB_ERROR_STATUS(0);

            // SAFETY: `args` is a valid WebView2 event args COM pointer for the duration of
            // this callback; both out-pointers refer to initialized stack locals.
            unsafe {
                args.IsSuccess(&raw mut is_success)?;
                args.WebErrorStatus(&raw mut web_error_status)?;
            }

            if !should_show_offline_fallback(is_success.as_bool(), web_error_status.0) {
                return Ok(());
            }

            // Avoid navigating in a loop if already on the local fallback page.
            let mut raw_source = PWSTR::null();
            // SAFETY: `webview` is a valid `ICoreWebView2` COM pointer; `take_pwstr` frees the
            // CoTaskMem-allocated UTF-16 string returned by `Source`.
            if unsafe { webview.Source(&raw mut raw_source) }.is_ok() {
                let current_uri = take_pwstr(raw_source);
                if let Ok(parsed) = Url::parse(&current_uri)
                    && nav_gate::is_local_fallback_url(&parsed)
                {
                    return Ok(());
                }
            }

            // Arm ONLY this profile's one-shot offline fallback gate immediately before navigating
            // so untrusted remote links/popups can never spoof `http://tauri.localhost/` and
            // offline recovery on one account never unlocks the other account's gate.
            if let Some(state) = app_handle.try_state::<AppState>() {
                state
                    .profile(profile)
                    .allow_offline_fallback
                    .store(true, Ordering::Release);
            }

            let fallback_uri = HSTRING::from(nav_gate::OFFLINE_FALLBACK_URL);
            // SAFETY: `webview` is valid on the UI thread and `fallback_uri` is a valid null-terminated
            // UTF-16 `HSTRING` pointing to the bundled local fallback origin.
            if let Err(err) = unsafe { webview.Navigate(&fallback_uri) } {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    state
                        .profile(profile)
                        .allow_offline_fallback
                        .store(false, Ordering::Release);
                }
                eprintln!(
                    "DuskBox: failed to navigate to offline fallback page ({profile:?}): {err}"
                );
            }

            Ok(())
        },
    ));

    let mut token: i64 = 0;
    // SAFETY: `core` is valid on the UI thread, `handler` is a valid COM event handler, and
    // `token` is a valid writable `i64` out-parameter. The handler lives for the lifetime of the
    // profile's WebView2 window.
    if let Err(err) = unsafe { core.add_NavigationCompleted(&handler, &raw mut token) } {
        eprintln!("DuskBox: failed to register NavigationCompleted handler: {err}");
    }
}

#[cfg(target_os = "windows")]
fn permission_state_from_decision(
    decision: PermissionDecision,
) -> webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PERMISSION_STATE {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };

    match decision {
        PermissionDecision::Allow => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
        PermissionDecision::Deny => COREWEBVIEW2_PERMISSION_STATE_DENY,
    }
}

#[cfg(target_os = "windows")]
fn attach_permission_requested_handler(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    app_handle: AppHandle,
    profile: ProfileId,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND, ICoreWebView2, ICoreWebView2PermissionRequestedEventArgs,
        ICoreWebView2PermissionRequestedEventArgs2, ICoreWebView2PermissionRequestedEventArgs3,
    };
    use webview2_com::{PermissionRequestedEventHandler, take_pwstr};
    use windows_core::{Interface, PWSTR};

    // SAFETY: `controller` is a valid COM pointer provided by `with_webview` on the UI thread.
    let core = match unsafe { controller.CoreWebView2() } {
        Ok(core) => core,
        Err(err) => {
            eprintln!(
                "DuskBox: CoreWebView2 unavailable for PermissionRequested hook ({profile:?}): {err}"
            );
            return;
        }
    };

    let handler = PermissionRequestedEventHandler::create(Box::new(
        move |_sender: Option<ICoreWebView2>,
              args: Option<ICoreWebView2PermissionRequestedEventArgs>| {
            let Some(args) = args else {
                return Ok(());
            };

            let mut raw_uri = PWSTR::null();
            let mut kind = COREWEBVIEW2_PERMISSION_KIND(0);

            // SAFETY: `args` is a valid WebView2 event args COM pointer for the duration of this
            // callback; `raw_uri` and `kind` are valid stack out-pointers, and `take_pwstr` frees
            // the CoTaskMem-allocated UTF-16 buffer returned by `Uri`.
            let uri = match unsafe { args.Uri(&raw mut raw_uri) } {
                Ok(()) => take_pwstr(raw_uri),
                Err(_) => {
                    if !raw_uri.is_null() {
                        let _ = take_pwstr(raw_uri);
                    }
                    String::new()
                }
            };
            let kind_ok = unsafe { args.PermissionKind(&raw mut kind) }.is_ok();

            let permissions = app_handle
                .try_state::<AppState>()
                .map(|state| state.profile(profile).call_permissions())
                .unwrap_or_default();

            let decision = if kind_ok {
                evaluate_permission_request(&uri, kind.0, permissions)
            } else {
                PermissionDecision::Deny
            };

            let target_state = permission_state_from_decision(decision);

            // SAFETY: `args` is valid on the WebView2 UI thread; `SetSavesInProfile`, `SetState`,
            // and `SetHandled` are standard WebView2 COM calls. Never save ad-hoc decisions in
            // Chromium's profile store from prompts; DuskBox manages profile state explicitly.
            unsafe {
                if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                    let _ = args3.SetSavesInProfile(false);
                }
                let _ = args.SetState(target_state);
                if let Ok(args2) = args.cast::<ICoreWebView2PermissionRequestedEventArgs2>() {
                    let _ = args2.SetHandled(true);
                }
            }

            Ok(())
        },
    ));

    let mut token: i64 = 0;
    // SAFETY: `core` is valid on the UI thread, `handler` is a valid COM event handler, and
    // `token` is a valid writable `i64` out-parameter. The handler lives for the lifetime of the
    // WebView2 window.
    if let Err(err) = unsafe { core.add_PermissionRequested(&handler, &raw mut token) } {
        eprintln!("DuskBox: failed to register PermissionRequested handler ({profile:?}): {err}");
    }
}

#[cfg(target_os = "windows")]
fn sync_webview2_profile_permissions(
    controller: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller,
    profile: ProfileId,
    permissions: CallPermissions,
    purge_stale_overrides: bool,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, ICoreWebView2_13, ICoreWebView2Profile4,
    };
    use webview2_com::SetPermissionStateCompletedHandler;
    use windows_core::{HSTRING, Interface};

    // SAFETY: `controller` is a valid COM pointer provided by `with_webview` on the UI thread.
    let core = match unsafe { controller.CoreWebView2() } {
        Ok(core) => core,
        Err(err) => {
            eprintln!(
                "DuskBox: CoreWebView2 unavailable for profile permission sync ({profile:?}): {err}"
            );
            return;
        }
    };

    let Ok(webview13) = core.cast::<ICoreWebView2_13>() else {
        eprintln!(
            "DuskBox: WebView2 runtime does not support ICoreWebView2_13; skipping profile permission sync"
        );
        return;
    };

    // SAFETY: `webview13` was obtained via successful `QueryInterface` on the UI thread.
    let wv_profile = match unsafe { webview13.Profile() } {
        Ok(p) => p,
        Err(err) => {
            eprintln!("DuskBox: ICoreWebView2_13::Profile unavailable ({profile:?}): {err}");
            return;
        }
    };

    let Ok(profile4) = wv_profile.cast::<ICoreWebView2Profile4>() else {
        eprintln!(
            "DuskBox: WebView2 runtime does not support ICoreWebView2Profile4; skipping profile permission sync"
        );
        return;
    };

    let mic_state = permission_state_from_decision(if permissions.allow_microphone {
        PermissionDecision::Allow
    } else {
        PermissionDecision::Deny
    });
    let cam_state = permission_state_from_decision(if permissions.allow_camera {
        PermissionDecision::Allow
    } else {
        PermissionDecision::Deny
    });
    let autoplay_state = permission_state_from_decision(PermissionDecision::Allow);

    let entries = [
        (COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, mic_state),
        (COREWEBVIEW2_PERMISSION_KIND_CAMERA, cam_state),
        (COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, autoplay_state),
    ];

    for origin in PERMISSION_ALLOWLISTED_ORIGINS {
        let origin_hstring = HSTRING::from(*origin);
        for (kind, state) in entries {
            let completed = SetPermissionStateCompletedHandler::create(Box::new(move |res| {
                if let Err(err) = res {
                    eprintln!(
                        "DuskBox: SetPermissionState async completion failed ({profile:?}, {origin}, kind={}): {err}",
                        kind.0
                    );
                }
                Ok(())
            }));

            // SAFETY: `profile4` is valid on the UI thread, `origin_hstring` is a valid UTF-16
            // `HSTRING`, `kind` and `state` are valid WebView2 enum constants, and `completed` is
            // a valid COM callback handler.
            if let Err(err) =
                unsafe { profile4.SetPermissionState(kind, &origin_hstring, state, &completed) }
            {
                eprintln!(
                    "DuskBox: SetPermissionState failed ({profile:?}, {origin}, kind={}): {err}",
                    kind.0
                );
            }
        }
    }

    if purge_stale_overrides {
        purge_stale_webview2_profile_permissions(&profile4, profile);
    }
}

/// Enumerates all non-default permissions stored in `profile4` and resets any non-managed entry
/// (such as legacy `v0.5.0` Notifications/Geolocation/ClipboardRead grants or permissions saved
/// for non-allowlisted origins) back to `COREWEBVIEW2_PERMISSION_STATE_DEFAULT` so they can never
/// silently bypass `PermissionRequested`.
#[cfg(target_os = "windows")]
fn purge_stale_webview2_profile_permissions(
    profile4: &webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Profile4,
    profile: ProfileId,
) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
        ICoreWebView2PermissionSettingCollectionView,
    };
    use webview2_com::{
        GetNonDefaultPermissionSettingsCompletedHandler, SetPermissionStateCompletedHandler,
        take_pwstr,
    };
    use windows_core::{HSTRING, PWSTR};

    // Clone `profile4` into the one-shot completion callback (dropped as soon as WebView2 invokes
    // the handler, avoiding any persistent COM reference cycle).
    let profile4_for_cb = profile4.clone();
    let handler = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(
        move |res: windows_core::Result<()>,
              collection: Option<ICoreWebView2PermissionSettingCollectionView>| {
            if let Err(err) = res {
                eprintln!(
                    "DuskBox: GetNonDefaultPermissionSettings completion failed ({profile:?}): {err}"
                );
                return Ok(());
            }
            let Some(collection) = collection else {
                return Ok(());
            };

            let mut count: u32 = 0;
            // SAFETY: `collection` is a valid WebView2 COM interface on the UI thread and
            // `count` is a valid stack out-pointer.
            if let Err(err) = unsafe { collection.Count(&raw mut count) } {
                eprintln!(
                    "DuskBox: ICoreWebView2PermissionSettingCollectionView::Count failed ({profile:?}): {err}"
                );
                return Ok(());
            }

            for index in 0..count {
                // SAFETY: `index < count` and `collection` is valid on the UI thread.
                let Ok(setting) = (unsafe { collection.GetValueAtIndex(index) }) else {
                    continue;
                };

                let mut raw_origin = PWSTR::null();
                let mut kind = COREWEBVIEW2_PERMISSION_KIND(0);

                // SAFETY: `setting` is a valid COM pointer; `take_pwstr` frees the CoTaskMem
                // UTF-16 buffer returned by `PermissionOrigin`.
                let origin = match unsafe { setting.PermissionOrigin(&raw mut raw_origin) } {
                    Ok(()) => take_pwstr(raw_origin),
                    Err(_) => {
                        if !raw_origin.is_null() {
                            let _ = take_pwstr(raw_origin);
                        }
                        continue;
                    }
                };
                if unsafe { setting.PermissionKind(&raw mut kind) }.is_err() {
                    continue;
                }

                if !should_reset_stored_profile_permission(&origin, kind.0) {
                    continue;
                }

                let origin_hstring = HSTRING::from(origin.as_str());
                let completed = SetPermissionStateCompletedHandler::create(Box::new(move |err| {
                    if let Err(err) = err {
                        eprintln!(
                            "DuskBox: failed to purge stale profile permission ({profile:?}, kind={}): {err}",
                            kind.0
                        );
                    }
                    Ok(())
                }));

                // SAFETY: `profile4_for_cb` is valid on the UI thread, `origin_hstring` is a valid
                // UTF-16 `HSTRING`, `kind` and `COREWEBVIEW2_PERMISSION_STATE_DEFAULT` are valid
                // enum values, and `completed` is a valid COM callback handler.
                if let Err(err) = unsafe {
                    profile4_for_cb.SetPermissionState(
                        kind,
                        &origin_hstring,
                        COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
                        &completed,
                    )
                } {
                    eprintln!(
                        "DuskBox: SetPermissionState(DEFAULT) failed while purging stale permission ({profile:?}, kind={}): {err}",
                        kind.0
                    );
                }
            }

            Ok(())
        },
    ));

    // SAFETY: `profile4` is valid on the UI thread and `handler` is a valid one-shot COM callback.
    if let Err(err) = unsafe { profile4.GetNonDefaultPermissionSettings(&handler) } {
        eprintln!("DuskBox: GetNonDefaultPermissionSettings failed ({profile:?}): {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn autostart_command_quotes_paths_with_spaces_and_rejects_unsafe_inputs() {
        let with_spaces = PathBuf::from(r"C:\Users\John Doe\AppData\Local\DuskBox\duskbox.exe");
        assert_eq!(
            format_autostart_command(&with_spaces, "--minimized"),
            Ok(r#""C:\Users\John Doe\AppData\Local\DuskBox\duskbox.exe" --minimized"#.to_string())
        );

        // Relative paths, quotes, NULs, control chars, or whitespace in args must fail closed.
        assert!(format_autostart_command(Path::new("duskbox.exe"), "--minimized").is_err());
        assert!(format_autostart_command(Path::new(r"\duskbox.exe"), "--minimized").is_err());
        assert!(format_autostart_command(Path::new(r"C:duskbox.exe"), "--minimized").is_err());
        assert!(
            format_autostart_command(Path::new(r#"C:\Bad"Path\duskbox.exe"#), "--minimized")
                .is_err()
        );
        assert!(
            format_autostart_command(Path::new("C:\\Bad\0Path\\duskbox.exe"), "--minimized")
                .is_err()
        );
        assert!(
            format_autostart_command(Path::new("C:\\Bad\nPath\\duskbox.exe"), "--minimized")
                .is_err()
        );
        assert!(format_autostart_command(&with_spaces, "--minimized --extra").is_err());
        assert!(format_autostart_command(&with_spaces, "--minimized\t--extra").is_err());
        assert!(format_autostart_command(&with_spaces, "--minimized\r\n").is_err());
        assert!(format_autostart_command(&with_spaces, "").is_err());
        assert!(format_autostart_command(&with_spaces, "\"--minimized\"").is_err());

        // Unicode, parentheses, and Windows extended-length paths quote cleanly.
        let unicode_and_parens =
            PathBuf::from(r"C:\Program Files (x86)\Jöhn 日本語\DuskBox\duskbox.exe");
        assert_eq!(
            format_autostart_command(&unicode_and_parens, "--minimized"),
            Ok(
                r#""C:\Program Files (x86)\Jöhn 日本語\DuskBox\duskbox.exe" --minimized"#
                    .to_string()
            )
        );
        let extended_path = PathBuf::from(r"\\?\C:\Users\John Doe\DuskBox\duskbox.exe");
        assert_eq!(
            format_autostart_command(&extended_path, "--minimized"),
            Ok(r#""\\?\C:\Users\John Doe\DuskBox\duskbox.exe" --minimized"#.to_string())
        );

        // Source invariant: autostart must stay strictly scoped to HKCU and never reference HKLM.
        let prod_source = include_str!("platform_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(
            !prod_source.contains("HKEY_LOCAL_MACHINE"),
            "production code in platform_win.rs must never touch HKLM"
        );
    }

    #[test]
    fn startup_approved_parser_distinguishes_enabled_and_disabled_flags() {
        assert!(is_startup_approved_enabled(&[
            0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));
        assert!(is_startup_approved_enabled(&[
            0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));
        assert!(is_startup_approved_enabled(&[0u8; 12]));
        assert!(is_startup_approved_enabled(&[
            0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff
        ]));

        assert!(!is_startup_approved_enabled(&[
            0x03, 0x00, 0x00, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0x01
        ]));
        assert!(!is_startup_approved_enabled(&[
            0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));
        assert!(!is_startup_approved_enabled(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));
        assert!(!is_startup_approved_enabled(&[
            0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));
        assert!(!is_startup_approved_enabled(&[
            0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00
        ]));

        // Empty or truncated buffers fail open to enabled (Windows only honors 12-byte entries).
        assert!(is_startup_approved_enabled(&[]));
        assert!(is_startup_approved_enabled(&[0x02, 0x00]));
        assert!(is_startup_approved_enabled(&[0x03; 11]));

        #[cfg(target_os = "windows")]
        assert!(is_startup_approved_enabled(&STARTUP_APPROVED_ENABLED_BYTES));
    }

    #[test]
    fn taskbar_theme_parser_handles_light_dark_and_missing_values() {
        assert_eq!(parse_system_uses_light_theme(Some(0)), TaskbarTheme::Dark);
        assert_eq!(parse_system_uses_light_theme(Some(1)), TaskbarTheme::Light);
        assert_eq!(parse_system_uses_light_theme(None), TaskbarTheme::Dark);
        assert_eq!(parse_system_uses_light_theme(Some(2)), TaskbarTheme::Dark);
    }

    #[test]
    fn dwm_colorref_encoding_uses_win32_bgr_byte_order() {
        // Win32 COLORREF layout is 0x00BBGGRR (not 0x00RRGGBB).
        assert_eq!(rgb_to_colorref(0x12, 0x34, 0x56), 0x0056_3412);
        assert_eq!(SECONDARY_DWM_BORDER_COLOR, 0x0006_77D9); // #D97706
        assert_eq!(SECONDARY_DWM_CAPTION_COLOR, 0x000B_1D2B); // #2B1D0B
    }

    #[test]
    fn offline_error_filter_matches_only_genuine_network_failures() {
        for offline_code in [
            WEB_ERROR_SERVER_UNREACHABLE,
            WEB_ERROR_TIMEOUT,
            WEB_ERROR_CONNECTION_ABORTED,
            WEB_ERROR_CONNECTION_RESET,
            WEB_ERROR_DISCONNECTED,
            WEB_ERROR_CANNOT_CONNECT,
            WEB_ERROR_HOST_NAME_NOT_RESOLVED,
        ] {
            assert!(
                is_offline_web_error_code(offline_code),
                "expected offline match for WebView2 error code {offline_code}"
            );
            assert!(
                should_show_offline_fallback(false, offline_code),
                "expected fallback when navigation fails with error code {offline_code}"
            );
            assert!(
                !should_show_offline_fallback(true, offline_code),
                "successful navigation must never show offline fallback"
            );
        }
    }

    #[test]
    fn offline_error_filter_explicitly_ignores_operation_canceled_and_non_network_errors() {
        // Explicit invariant: nav_gate.rs cancellations (external link handoffs) and SPA transitions
        // produce OPERATION_CANCELED (14) and must NEVER trigger the offline screen.
        assert!(!is_offline_web_error_code(WEB_ERROR_OPERATION_CANCELED));
        assert!(!should_show_offline_fallback(
            false,
            WEB_ERROR_OPERATION_CANCELED
        ));

        for ignored_code in [0, 1, 2, 3, 4, 5, 8, 14, 15, 16, 17, 18, 999] {
            assert!(
                !is_offline_web_error_code(ignored_code),
                "non-network WebView2 error code {ignored_code} must not trigger offline screen"
            );
            assert!(
                !should_show_offline_fallback(false, ignored_code),
                "non-network error code {ignored_code} must be ignored"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn web_error_constants_match_webview2_sdk_bindings() {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET,
            COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED,
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
            COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE,
            COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT,
        };

        assert_eq!(
            WEB_ERROR_SERVER_UNREACHABLE,
            COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE.0
        );
        assert_eq!(WEB_ERROR_TIMEOUT, COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT.0);
        assert_eq!(
            WEB_ERROR_CONNECTION_ABORTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0
        );
        assert_eq!(
            WEB_ERROR_CONNECTION_RESET,
            COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET.0
        );
        assert_eq!(
            WEB_ERROR_DISCONNECTED,
            COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED.0
        );
        assert_eq!(
            WEB_ERROR_CANNOT_CONNECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT.0
        );
        assert_eq!(
            WEB_ERROR_HOST_NAME_NOT_RESOLVED,
            COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED.0
        );
        assert_eq!(
            WEB_ERROR_OPERATION_CANCELED,
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0
        );

        // Verify all other non-offline WebView2 SDK error statuses never trigger the offline screen.
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS,
            COREWEBVIEW2_WEB_ERROR_STATUS_ERROR_HTTP_INVALID_SERVER_RESPONSE,
            COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED,
            COREWEBVIEW2_WEB_ERROR_STATUS_UNEXPECTED_ERROR, COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN,
            COREWEBVIEW2_WEB_ERROR_STATUS_VALID_AUTHENTICATION_CREDENTIALS_REQUIRED,
            COREWEBVIEW2_WEB_ERROR_STATUS_VALID_PROXY_AUTHENTICATION_REQUIRED,
        };
        for non_offline in [
            COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_COMMON_NAME_IS_INCORRECT,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CLIENT_CERTIFICATE_CONTAINS_ERRORS,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_REVOKED,
            COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID,
            COREWEBVIEW2_WEB_ERROR_STATUS_ERROR_HTTP_INVALID_SERVER_RESPONSE,
            COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED,
            COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED,
            COREWEBVIEW2_WEB_ERROR_STATUS_UNEXPECTED_ERROR,
            COREWEBVIEW2_WEB_ERROR_STATUS_VALID_AUTHENTICATION_CREDENTIALS_REQUIRED,
            COREWEBVIEW2_WEB_ERROR_STATUS_VALID_PROXY_AUTHENTICATION_REQUIRED,
        ] {
            assert!(
                !should_show_offline_fallback(false, non_offline.0),
                "WebView2 SDK error status {} must not trigger offline fallback",
                non_offline.0
            );
        }
    }

    #[test]
    fn permission_origin_validator_matches_only_exact_https_meta_origins() {
        assert_eq!(PERMISSION_ALLOWLISTED_ORIGINS.len(), 5);
        for valid in [
            "https://www.messenger.com",
            "https://www.messenger.com/",
            "https://www.messenger.com/groupcall/ROOM:123?audio=1",
            "https://WWW.MESSENGER.COM/videocall/123",
            "https://messenger.com/call/42",
            "https://www.facebook.com/messages/t/1",
            "https://web.facebook.com/msgr_call/99",
            "https://m.facebook.com/groupcall/abc",
        ] {
            assert!(
                is_permission_allowlisted_uri(valid),
                "expected permission allowlist match for {valid}"
            );
        }

        for rejected in [
            "",
            "about:blank",
            "http://tauri.localhost/",
            "https://tauri.localhost/",
            "http://www.messenger.com/",
            "http://www.facebook.com/groupcall/123",
            "https://www.messenger.com:8443/groupcall/123",
            "https://www.messenger.com./groupcall/123",
            "https://user@www.messenger.com/groupcall/123",
            "https://user:pass@www.facebook.com/call/1",
            "https://www.messenger.com.evil.com/groupcall/1",
            "https://evil.com/?next=https://www.messenger.com",
            "https://accountscenter.facebook.com/",
            "https://accountscenter.meta.com/",
            "https://auth.meta.com/",
            "https://www.meta.com/",
            "blob:https://www.messenger.com/550e8400-e29b-41d4-a716-446655440000",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            assert!(
                !is_permission_allowlisted_uri(rejected),
                "permission allowlist must reject {rejected:?}"
            );
        }
    }

    #[test]
    fn permission_policy_enforces_per_profile_mic_cam_autoplay_and_denies_all_others() {
        let meta_uri = "https://www.messenger.com/groupcall/ROOM:123";
        let evil_uri = "https://evil.example.com/call";

        let both_off = CallPermissions {
            allow_microphone: false,
            allow_camera: false,
        };
        let mic_only = CallPermissions {
            allow_microphone: true,
            allow_camera: false,
        };
        let cam_only = CallPermissions {
            allow_microphone: false,
            allow_camera: true,
        };
        let both_on = CallPermissions {
            allow_microphone: true,
            allow_camera: true,
        };

        // 1. Microphone follows allow_microphone strictly on allowlisted HTTPS Meta origins.
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_MICROPHONE, both_off),
            PermissionDecision::Deny
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_MICROPHONE, mic_only),
            PermissionDecision::Allow
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_MICROPHONE, cam_only),
            PermissionDecision::Deny
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_MICROPHONE, both_on),
            PermissionDecision::Allow
        );

        // 2. Camera follows allow_camera strictly on allowlisted HTTPS Meta origins.
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_CAMERA, both_off),
            PermissionDecision::Deny
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_CAMERA, mic_only),
            PermissionDecision::Deny
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_CAMERA, cam_only),
            PermissionDecision::Allow
        );
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_CAMERA, both_on),
            PermissionDecision::Allow
        );

        // 3. Autoplay is allowed on verified HTTPS Meta origins even when mic & cam are off.
        assert_eq!(
            evaluate_permission_request(meta_uri, PERMISSION_KIND_AUTOPLAY, both_off),
            PermissionDecision::Allow
        );

        // 4. All other permission kinds are ALWAYS explicitly denied, even on Meta origins with both_on.
        for denied_kind in [
            PERMISSION_KIND_UNKNOWN,
            PERMISSION_KIND_GEOLOCATION,
            PERMISSION_KIND_NOTIFICATIONS,
            PERMISSION_KIND_OTHER_SENSORS,
            PERMISSION_KIND_CLIPBOARD_READ,
            PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
            PERMISSION_KIND_FILE_READ_WRITE,
            PERMISSION_KIND_LOCAL_FONTS,
            PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
            PERMISSION_KIND_WINDOW_MANAGEMENT,
            13,
            14,
            999,
        ] {
            assert_eq!(
                evaluate_permission_request(meta_uri, denied_kind, both_on),
                PermissionDecision::Deny,
                "permission kind {denied_kind} must always be denied on Meta origins"
            );
        }

        // 5. Non-allowlisted origins are ALWAYS denied even for Microphone, Camera, and Autoplay.
        for kind in [
            PERMISSION_KIND_MICROPHONE,
            PERMISSION_KIND_CAMERA,
            PERMISSION_KIND_AUTOPLAY,
            PERMISSION_KIND_GEOLOCATION,
        ] {
            assert_eq!(
                evaluate_permission_request(evil_uri, kind, both_on),
                PermissionDecision::Deny,
                "non-allowlisted origin must be denied for permission kind {kind}"
            );
            assert_eq!(
                evaluate_permission_request("about:blank", kind, both_on),
                PermissionDecision::Deny,
                "about:blank must be denied for permission kind {kind}"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn permission_kind_constants_match_webview2_sdk_bindings() {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_KIND_CAMERA,
            COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
            COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE, COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
            COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS, COREWEBVIEW2_PERMISSION_KIND_MICROPHONE,
            COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
            COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
            COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS, COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
            COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION,
            COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT,
        };

        assert_eq!(
            PERMISSION_KIND_UNKNOWN,
            COREWEBVIEW2_PERMISSION_KIND_UNKNOWN_PERMISSION.0
        );
        assert_eq!(
            PERMISSION_KIND_MICROPHONE,
            COREWEBVIEW2_PERMISSION_KIND_MICROPHONE.0
        );
        assert_eq!(
            PERMISSION_KIND_CAMERA,
            COREWEBVIEW2_PERMISSION_KIND_CAMERA.0
        );
        assert_eq!(
            PERMISSION_KIND_GEOLOCATION,
            COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION.0
        );
        assert_eq!(
            PERMISSION_KIND_NOTIFICATIONS,
            COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS.0
        );
        assert_eq!(
            PERMISSION_KIND_OTHER_SENSORS,
            COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS.0
        );
        assert_eq!(
            PERMISSION_KIND_CLIPBOARD_READ,
            COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ.0
        );
        assert_eq!(
            PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
            COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS.0
        );
        assert_eq!(
            PERMISSION_KIND_FILE_READ_WRITE,
            COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE.0
        );
        assert_eq!(
            PERMISSION_KIND_AUTOPLAY,
            COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY.0
        );
        assert_eq!(
            PERMISSION_KIND_LOCAL_FONTS,
            COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS.0
        );
        assert_eq!(
            PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
            COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES.0
        );
        assert_eq!(
            PERMISSION_KIND_WINDOW_MANAGEMENT,
            COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT.0
        );

        // Source guard: WebView2 permission handler must never save ad-hoc prompt decisions into
        // the profile and must always mark requests handled.
        let prod_source = include_str!("platform_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(prod_source.contains("SetSavesInProfile(false)"));
        assert!(prod_source.contains("SetHandled(true)"));
        assert!(prod_source.contains("add_PermissionRequested"));
        assert!(prod_source.contains("ICoreWebView2Profile4"));
        assert!(prod_source.contains("SetPermissionState("));
    }

    #[test]
    fn permission_origin_list_matches_meta_call_hosts_and_rejects_ports_userinfo_and_lookalikes() {
        let expected_origins: Vec<String> = nav_gate::META_CALL_HOSTS
            .iter()
            .map(|host| format!("https://{host}"))
            .collect();
        let actual_origins: Vec<String> = PERMISSION_ALLOWLISTED_ORIGINS
            .iter()
            .map(|origin| (*origin).to_string())
            .collect();
        assert_eq!(actual_origins, expected_origins);

        // Explicit default port :443, case variations across all 5 origins, and query/fragment pass.
        for valid in [
            "https://www.messenger.com:443/groupcall/1",
            "https://MESSENGER.COM/call/1?a=1#b",
            "https://WWW.FACEBOOK.COM:443/messages/t/1",
            "https://Web.Facebook.Com/msgr_call/9",
            "https://M.Facebook.Com/videocall/2#pip",
        ] {
            assert!(
                is_permission_allowlisted_uri(valid),
                "expected exact origin match for {valid}"
            );
        }

        // Non-standard ports, password-only userinfo, trailing dots, and lookalike subdomains fail.
        for rejected in [
            "https://www.messenger.com:444/groupcall/1",
            "https://www.messenger.com:0/groupcall/1",
            "https://www.facebook.com:80/call/1",
            "https://:secret@www.messenger.com/groupcall/1",
            "https://user:pass@m.facebook.com/call/1",
            "https://sub.www.messenger.com/groupcall/1",
            "https://evilmessenger.com/groupcall/1",
            "https://www.facebook.com.attacker.tld/call/1",
            "https://web.facebook.com./call/1",
        ] {
            assert!(
                !is_permission_allowlisted_uri(rejected),
                "permission allowlist must reject {rejected:?}"
            );
            assert_eq!(
                evaluate_permission_request(
                    rejected,
                    PERMISSION_KIND_MICROPHONE,
                    CallPermissions {
                        allow_microphone: true,
                        allow_camera: true,
                    }
                ),
                PermissionDecision::Deny,
                "rejected URI must always deny mic: {rejected:?}"
            );
        }

        // Negative and extreme out-of-range permission kinds fail closed even on valid origins.
        let both_on = CallPermissions {
            allow_microphone: true,
            allow_camera: true,
        };
        for invalid_kind in [-1, i32::MIN, i32::MAX] {
            assert_eq!(
                evaluate_permission_request(
                    "https://www.messenger.com/groupcall/1",
                    invalid_kind,
                    both_on
                ),
                PermissionDecision::Deny
            );
        }

        // PermissionRequested closure must not capture controller/webview COM interfaces (prevents
        // reference cycles when call-* windows close), and sync_profile_permissions must fall back
        // to active call windows when needed.
        let prod_source = include_str!("platform_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        let sync_start = prod_source
            .find("pub fn sync_profile_permissions(")
            .unwrap_or_else(|| panic!("sync_profile_permissions must exist"));
        let sync_end = prod_source[sync_start..]
            .find("\n#[cfg(target_os = \"windows\")]\nstruct OwnedHkey")
            .map_or(prod_source.len(), |off| sync_start + off);
        let sync_slice = &prod_source[sync_start..sync_end];
        assert!(
            sync_slice.contains("app.get_webview_window(profile.window_label())")
                && sync_slice.contains("active_call_windows()")
                && sync_slice.contains("sync_webview2_profile_permissions("),
            "sync_profile_permissions must target profile window with active_call_windows fallback"
        );
    }

    #[test]
    fn stale_profile_permission_purge_retains_only_managed_meta_call_entries() {
        // Managed (allowlisted HTTPS Meta origin + Microphone/Camera/Autoplay) entries are synced
        // directly and must NOT be reset to DEFAULT.
        for origin in PERMISSION_ALLOWLISTED_ORIGINS {
            for managed_kind in [
                PERMISSION_KIND_MICROPHONE,
                PERMISSION_KIND_CAMERA,
                PERMISSION_KIND_AUTOPLAY,
            ] {
                assert!(
                    !should_reset_stored_profile_permission(origin, managed_kind),
                    "managed entry ({origin}, kind={managed_kind}) must not be reset to DEFAULT"
                );
            }

            // Legacy v0.5.0 non-call permissions stored on Meta origins MUST be purged so they
            // cannot silently bypass PermissionRequested.
            for legacy_kind in [
                PERMISSION_KIND_UNKNOWN,
                PERMISSION_KIND_GEOLOCATION,
                PERMISSION_KIND_NOTIFICATIONS,
                PERMISSION_KIND_OTHER_SENSORS,
                PERMISSION_KIND_CLIPBOARD_READ,
                PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS,
                PERMISSION_KIND_FILE_READ_WRITE,
                PERMISSION_KIND_LOCAL_FONTS,
                PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES,
                PERMISSION_KIND_WINDOW_MANAGEMENT,
            ] {
                assert!(
                    should_reset_stored_profile_permission(origin, legacy_kind),
                    "stale non-call permission ({origin}, kind={legacy_kind}) must be purged"
                );
            }
        }

        // ANY permission stored for non-allowlisted or downgraded origins MUST be purged.
        for non_allowlisted in [
            "https://accountscenter.facebook.com",
            "https://www.meta.com",
            "https://evil.example.com",
            "http://www.messenger.com",
            "https://www.messenger.com:8443",
            "http://tauri.localhost",
            "",
        ] {
            for kind in [
                PERMISSION_KIND_MICROPHONE,
                PERMISSION_KIND_CAMERA,
                PERMISSION_KIND_AUTOPLAY,
                PERMISSION_KIND_NOTIFICATIONS,
                PERMISSION_KIND_GEOLOCATION,
            ] {
                assert!(
                    should_reset_stored_profile_permission(non_allowlisted, kind),
                    "non-allowlisted stored permission ({non_allowlisted:?}, kind={kind}) must be purged"
                );
            }
        }

        // Source guard: startup sync must purge stale overrides via GetNonDefaultPermissionSettings
        // and re-read live AppState permissions on the UI thread inside with_webview.
        let prod_source = include_str!("platform_win.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("");
        assert!(prod_source.contains("GetNonDefaultPermissionSettings"));
        assert!(prod_source.contains("COREWEBVIEW2_PERMISSION_STATE_DEFAULT"));
    }
}
