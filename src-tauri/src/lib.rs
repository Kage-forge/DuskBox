pub mod nav_gate;
pub mod tray;
pub mod unread;

use tauri::webview::{NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_opener::OpenerExt;
use url::Url;

use crate::nav_gate::{MESSENGER_URL, NavAction};
use crate::tray::{AppState, MAIN_WINDOW_LABEL};

const FOCUS_CSS: &str = include_str!("../assets/focus.css");
const INIT_JS_TEMPLATE: &str = include_str!("../assets/init.js");
const FOCUS_CSS_PLACEHOLDER: &str = "__DUSKBOX_FOCUS_CSS__";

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
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_and_focus_main(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            app.manage(AppState::default());

            let app_handle = app.handle().clone();
            tray::setup_tray(&app_handle)?;

            let webview_data_dir = app.path().app_local_data_dir()?.join("webview2");
            let start_url = Url::parse(MESSENGER_URL)?;
            let init_script = build_init_script();

            let nav_handle = app_handle.clone();
            let popup_handle = app_handle.clone();

            WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::External(start_url))
                .title("DuskBox")
                .inner_size(1200.0, 820.0)
                .min_inner_size(420.0, 560.0)
                .data_directory(webview_data_dir)
                .disable_drag_drop_handler()
                .initialization_script(&init_script)
                .on_navigation(move |url| {
                    let action = nav_gate::decide_navigation(url);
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

            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == MAIN_WINDOW_LABEL
                && let WindowEvent::CloseRequested { api, .. } = event
            {
                api.prevent_close();
                if let Err(err) = window.hide() {
                    eprintln!("DuskBox: failed to hide window to tray: {err}");
                }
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
}
