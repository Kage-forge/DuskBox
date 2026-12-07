pub mod nav_gate;
pub mod platform_win;
pub mod tray;
pub mod unread;
pub mod updater;

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_window_state::{StateFlags, WindowExt};
use url::Url;

use crate::nav_gate::{MESSENGER_URL, NavAction};
use crate::tray::{AppState, MAIN_WINDOW_LABEL};

/// CLI flag passed by Windows autostart to launch DuskBox silently in the system tray.
pub const MINIMIZED_ARG: &str = "--minimized";

const FOCUS_CSS: &str = include_str!("../assets/focus.css");
const INIT_JS_TEMPLATE: &str = include_str!("../assets/init.js");
const FOCUS_CSS_PLACEHOLDER: &str = "__DUSKBOX_FOCUS_CSS__";

/// Returns `true` if the CLI arguments contain an exact `--minimized` flag.
#[must_use]
pub fn has_minimized_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    args.into_iter().any(|arg| arg.as_ref() == MINIMIZED_ARG)
}

/// Pure side-effect plan for `on_new_window`; every branch denies unmanaged popups.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NewWindowEffect {
    NavigateMain(Url),
    RedirectToMessages,
    OpenExternal(Url),
    Block,
}

fn plan_new_window_effect(url: &Url, action: NavAction) -> NewWindowEffect {
    match action {
        NavAction::Allow => NewWindowEffect::NavigateMain(url.clone()),
        NavAction::RedirectToMessages => NewWindowEffect::RedirectToMessages,
        NavAction::OpenExternal(target) => NewWindowEffect::OpenExternal(target),
        NavAction::Block => NewWindowEffect::Block,
    }
}

/// Builds the full initialization script by embedding `assets/focus.css` as a JS string literal.
fn build_init_script() -> String {
    let escaped_css = encode_js_string_literal(FOCUS_CSS);
    INIT_JS_TEMPLATE.replace(FOCUS_CSS_PLACEHOLDER, &escaped_css)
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

/// Returns `true` when closing the main window should hide DuskBox to the system tray.
/// Returns `false` during an active update handoff so the NSIS installer is never blocked.
#[must_use]
const fn should_intercept_main_close(is_updating: bool) -> bool {
    !is_updating
}

fn handle_navigation_decision(app: &AppHandle, action: NavAction) -> bool {
    match action {
        NavAction::Allow => true,
        NavAction::RedirectToMessages => {
            tray::redirect_to_facebook_messages(app);
            false
        }
        NavAction::OpenExternal(target) => {
            open_external_url(app, &target);
            false
        }
        NavAction::Block => false,
    }
}

/// Handles `on_new_window` without ever spawning an unmanaged WebView2 popup.
fn handle_new_window_decision(
    app: &AppHandle,
    url: &Url,
    action: NavAction,
) -> NewWindowResponse<tauri::Wry> {
    match plan_new_window_effect(url, action) {
        NewWindowEffect::NavigateMain(allowed_url) => {
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL)
                && let Err(err) = window.navigate(allowed_url.clone())
            {
                eprintln!(
                    "DuskBox: failed to navigate main window ({}://{}): {err}",
                    allowed_url.scheme(),
                    allowed_url.host_str().unwrap_or("<none>")
                );
            }
        }
        NewWindowEffect::RedirectToMessages => {
            tray::redirect_to_facebook_messages(app);
        }
        NewWindowEffect::OpenExternal(target) => {
            open_external_url(app, &target);
        }
        NewWindowEffect::Block => {}
    }

    // Security invariant: never allow unmanaged WebView2 popup windows.
    NewWindowResponse::Deny
}

/// Launches the DuskBox desktop application.
pub fn run() {
    let builder = tauri::Builder::default()
        // Register single-instance plugin FIRST so second launches focus the running window.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !has_minimized_arg(&args) {
                tray::show_and_focus_main(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(tray::window_state_flags())
                .skip_initial_state(MAIN_WINDOW_LABEL)
                .with_denylist(&[updater::UPDATER_WINDOW_LABEL])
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

            app.manage(AppState::default());
            app.manage(updater::UpdaterManager::new(
                &app.package_info().version.to_string(),
            ));

            let app_handle = app.handle().clone();
            tray::setup_tray(&app_handle)?;

            let webview_data_dir = app.path().app_local_data_dir()?.join("webview2");
            let start_url = Url::parse(MESSENGER_URL)?;
            let init_script = build_init_script();

            let nav_handle = app_handle.clone();
            let popup_handle = app_handle.clone();

            let window =
                WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::External(start_url))
                    .title("DuskBox")
                    .inner_size(1200.0, 820.0)
                    .min_inner_size(420.0, 560.0)
                    .visible(false)
                    .data_directory(webview_data_dir)
                    .disable_drag_drop_handler()
                    .initialization_script(&init_script)
                    .on_navigation(move |url| {
                        let allow_fallback = nav_handle.try_state::<AppState>().is_some_and(|s| {
                            consume_offline_fallback_gate(url, &s.allow_offline_fallback)
                        });
                        let action = nav_gate::decide_navigation_with_fallback(url, allow_fallback);
                        handle_navigation_decision(&nav_handle, action)
                    })
                    .on_new_window(move |url, _features| {
                        let action = nav_gate::decide_navigation(&url);
                        handle_new_window_decision(&popup_handle, &url, action)
                    })
                    .on_document_title_changed(|window, title| {
                        let has_unread = unread::has_unread(&title);
                        tray::set_unread_indicator(window.app_handle(), has_unread);
                    })
                    .on_page_load(|window, payload| {
                        if matches!(
                            payload.event(),
                            PageLoadEvent::Started | PageLoadEvent::Finished
                        ) {
                            tray::sync_safe_mode_to_window(&window);
                        }
                    })
                    .build()?;

            platform_win::install_offline_navigation_handler(&window);

            if start_minimized {
                // Restore size & monitor-checked position while keeping the window hidden.
                // Full state (including maximized) is deferred until the user first opens DuskBox
                // so maximizing on Windows never pops up a hidden window during silent startup.
                if let Err(err) = window.restore_state(StateFlags::SIZE | StateFlags::POSITION) {
                    eprintln!("DuskBox: failed to pre-restore window geometry: {err}");
                }
                if let Some(state) = app.try_state::<AppState>() {
                    state.pending_state_restore.store(true, Ordering::Release);
                }
                tray::schedule_low_memory_mode(&app_handle);
            } else {
                if let Err(err) = window.restore_state(tray::window_state_flags()) {
                    eprintln!("DuskBox: failed to restore window state: {err}");
                }
                if let Err(err) = window.show() {
                    eprintln!("DuskBox: failed to show main window on startup: {err}");
                }
                if let Err(err) = window.set_focus() {
                    eprintln!("DuskBox: failed to focus main window on startup: {err}");
                }
            }

            updater::schedule_startup_check(&app_handle);

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != MAIN_WINDOW_LABEL {
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let is_updating = window
                        .try_state::<AppState>()
                        .is_some_and(|state| state.is_updating.load(Ordering::Acquire));
                    if should_intercept_main_close(is_updating) {
                        api.prevent_close();
                        tray::hide_to_tray(window.app_handle());
                    }
                }
                WindowEvent::ThemeChanged(_) => {
                    tray::refresh_tray_theme(window.app_handle());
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
    fn new_window_never_spawns_unmanaged_popup_and_routes_allow_to_main() {
        let allowed = Url::parse("https://www.messenger.com/t/12345")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));
        assert_eq!(
            plan_new_window_effect(&allowed, NavAction::Allow),
            NewWindowEffect::NavigateMain(allowed.clone())
        );

        assert_eq!(
            plan_new_window_effect(&allowed, NavAction::RedirectToMessages),
            NewWindowEffect::RedirectToMessages
        );

        let external = Url::parse("https://example.com/doc")
            .unwrap_or_else(|err| panic!("valid URL must parse: {err}"));
        assert_eq!(
            plan_new_window_effect(&external, NavAction::OpenExternal(external.clone())),
            NewWindowEffect::OpenExternal(external)
        );

        assert_eq!(
            plan_new_window_effect(&allowed, NavAction::Block),
            NewWindowEffect::Block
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
    fn init_script_embeds_focus_css_and_keeps_top_frame_guard_on_line_one() {
        let script = build_init_script();
        let first_line = script.lines().next().unwrap_or("");
        assert!(
            first_line.contains("window.top !== window.self"),
            "line 1 must enforce top-frame guard, got: {first_line:?}"
        );
        assert!(
            !script.contains(FOCUS_CSS_PLACEHOLDER),
            "CSS placeholder must be substituted"
        );
        assert!(
            script.contains("div[role=\\\"banner\\\"]"),
            "embedded CSS must include WAI-ARIA banner selector"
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
    fn offline_fallback_gate_is_one_shot_and_blocks_unarmed_or_spoofed_urls() {
        let fallback_url = Url::parse(nav_gate::OFFLINE_FALLBACK_URL)
            .unwrap_or_else(|err| panic!("offline fallback URL must parse: {err}"));
        let spoofed_https = Url::parse("https://tauri.localhost/")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));
        let external_url = Url::parse("https://example.com/")
            .unwrap_or_else(|err| panic!("URL must parse: {err}"));

        // Unarmed gate fails closed.
        let gate = AtomicBool::new(false);
        assert!(!consume_offline_fallback_gate(&fallback_url, &gate));
        assert_eq!(
            nav_gate::decide_navigation_with_fallback(&fallback_url, false),
            NavAction::Block
        );

        // Armed gate allows exactly one navigation to `http://tauri.localhost/` and resets itself.
        gate.store(true, Ordering::Release);
        assert!(!consume_offline_fallback_gate(&spoofed_https, &gate));
        assert!(!consume_offline_fallback_gate(&external_url, &gate));
        assert!(consume_offline_fallback_gate(&fallback_url, &gate));
        assert!(!gate.load(Ordering::Acquire));
        assert!(
            !consume_offline_fallback_gate(&fallback_url, &gate),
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

        // Offline page title must never trigger a false unread indicator in the tray.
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
        assert!(should_intercept_main_close(false));
        assert!(!should_intercept_main_close(true));
        assert!(!AppState::default().is_updating.load(Ordering::Acquire));
    }

    #[test]
    fn capabilities_strictly_isolate_main_and_updater_windows() {
        let default_cap: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json"))
                .unwrap_or_else(|err| panic!("default capability must parse: {err}"));
        assert_eq!(default_cap["windows"], serde_json::json!(["main"]));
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
}
