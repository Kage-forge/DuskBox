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
}
