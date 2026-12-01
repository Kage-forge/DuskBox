use std::sync::atomic::{AtomicBool, Ordering};

use tauri::image::Image;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindow};
use url::Url;

use crate::nav_gate;

pub const MAIN_WINDOW_LABEL: &str = "main";
pub const TRAY_ID: &str = "duskbox-tray";

const MENU_TOGGLE_VISIBILITY: &str = "toggle_visibility";
const MENU_SAFE_MODE: &str = "safe_mode";
const MENU_RELOAD_MESSAGES: &str = "reload_messages";
const MENU_QUIT: &str = "quit";

const TRAY_IDLE_PNG: &[u8] = include_bytes!("../icons/tray_idle.png");
const TRAY_UNREAD_PNG: &[u8] = include_bytes!("../icons/tray_unread.png");

/// Shared runtime state managed by Tauri.
#[derive(Default)]
pub struct AppState {
    pub safe_mode: AtomicBool,
    pub has_unread: AtomicBool,
}

/// Initializes the Windows system tray icon and context menu.
pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let toggle_item = MenuItem::with_id(
        app,
        MENU_TOGGLE_VISIBILITY,
        "Show / Hide DuskBox",
        true,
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
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_QUIT, "Quit DuskBox", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &toggle_item,
            &safe_mode_item,
            &reload_item,
            &separator,
            &quit_item,
        ],
    )?;

    let idle_icon = Image::from_bytes(TRAY_IDLE_PNG)?;
    let safe_mode_handle = safe_mode_item.clone();

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(idle_icon)
        .tooltip("DuskBox")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            MENU_TOGGLE_VISIBILITY => toggle_main_visibility(app),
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
            MENU_QUIT => app.exit(0),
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

/// Shows, unminimizes, and focuses the main DuskBox window.
pub fn show_and_focus_main(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    if let Err(err) = window.unminimize() {
        eprintln!("DuskBox: failed to unminimize main window: {err}");
    }
    if let Err(err) = window.show() {
        eprintln!("DuskBox: failed to show main window: {err}");
    }
    if let Err(err) = window.set_focus() {
        eprintln!("DuskBox: failed to focus main window: {err}");
    }
}

/// Toggles main window visibility (hide if visible, show + focus if hidden).
pub fn toggle_main_visibility(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) else {
        return;
    };

    let is_visible = window.is_visible().unwrap_or(false);
    let is_minimized = window.is_minimized().unwrap_or(false);

    if is_visible && !is_minimized {
        if let Err(err) = window.hide() {
            eprintln!("DuskBox: failed to hide main window: {err}");
        }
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

/// Updates the tray icon only when transitioning between idle and unread states.
pub fn set_unread_indicator(app: &AppHandle, has_unread: bool) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let previous = state.has_unread.swap(has_unread, Ordering::AcqRel);
    if previous == has_unread {
        return;
    }

    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };

    let icon_bytes = if has_unread {
        TRAY_UNREAD_PNG
    } else {
        TRAY_IDLE_PNG
    };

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

    let tooltip = if has_unread {
        "DuskBox — Unread messages"
    } else {
        "DuskBox"
    };
    if let Err(err) = tray.set_tooltip(Some(tooltip)) {
        eprintln!("DuskBox: failed to update tray tooltip: {err}");
    }
}
