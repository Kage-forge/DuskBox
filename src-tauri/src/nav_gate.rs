use url::Url;

/// Primary Messenger entry URL (restores native collapsible Communities sidebar).
pub const MESSENGER_URL: &str = "https://www.messenger.com/";

/// Automatic Facebook Messenger fallback URL (used when redirecting Facebook distraction routes).
pub const FACEBOOK_MESSAGES_URL: &str = "https://www.facebook.com/messages/";

/// Bundled local offline/sleep-wake fallback page served by Tauri's custom protocol.
pub const OFFLINE_FALLBACK_URL: &str = "http://tauri.localhost/";

/// Exact hostname for Tauri's bundled local asset origin on Windows.
const LOCAL_FALLBACK_HOST: &str = "tauri.localhost";

/// Maximum recursive link-shim unwrapping hops before failing closed.
const MAX_SHIM_DEPTH: usize = 3;

/// Strict exact-match allowlist for in-app HTTPS navigation.
const ALLOWLISTED_HOSTS: &[&str] = &[
    // Primary Messenger Hosts
    "www.messenger.com",
    "messenger.com",
    // Automatic Fallback & Auth Hosts
    "www.facebook.com",
    "web.facebook.com",
    "m.facebook.com",
    // Meta Accounts Center, 2FA & SSO Hosts
    "accountscenter.facebook.com",
    "accountscenter.meta.com",
    "auth.meta.com",
    "www.meta.com",
];

/// Hosts that apply Meta's outbound link-shim redirect (`/l.php?u=...`).
const LINK_SHIM_HOSTS: &[&str] = &["l.messenger.com", "l.facebook.com", "lm.facebook.com"];

/// Exact HTTPS hostnames permitted for Messenger/Facebook audio & video call popups and
/// WebView2 media permissions.
pub const META_CALL_HOSTS: &[&str] = &[
    "www.messenger.com",
    "messenger.com",
    "www.facebook.com",
    "web.facebook.com",
    "m.facebook.com",
];

/// Segment-bounded call path prefixes shared by Messenger and Facebook web hosts.
const ALLOWED_CALL_PATH_PREFIXES: &[&str] = &["/groupcall", "/videocall", "/call", "/msgr_call"];

/// Allowed segment-bounded prefixes on `www.messenger.com` and `messenger.com`.
const ALLOWED_MESSENGER_PATH_PREFIXES: &[&str] = &[
    "/t",
    "/c",
    "/e2ee",
    "/requests",
    "/archived",
    "/marketplace",
    "/login",
    "/checkpoint",
    "/two_step_verification",
    "/recover",
    "/device",
    "/groupcall",
    "/videocall",
    "/call",
    "/msgr_call",
    "/messenger_media",
    "/privacy/consent",
    "/cookie",
];

/// Allowed segment-bounded prefixes on `www.facebook.com`, `web.facebook.com`, and `m.facebook.com`.
const ALLOWED_FB_PATH_PREFIXES: &[&str] = &[
    "/messages",
    "/login",
    "/checkpoint",
    "/two_step_verification",
    "/recover",
    "/device",
    "/x/oauth",
    "/groupcall",
    "/videocall",
    "/call",
    "/msgr_call",
    "/messenger_media",
    "/privacy/consent",
    "/cookie",
];

/// Allowed segment-bounded auth/consent prefixes on `www.meta.com`.
const ALLOWED_META_WEB_PATH_PREFIXES: &[&str] = &[
    "/login",
    "/auth",
    "/checkpoint",
    "/two_step_verification",
    "/recover",
    "/device",
    "/privacy",
    "/cookie",
    "/consent",
];

/// Distraction path prefixes on Facebook web hosts that redirect back to `/messages/`.
const DISTRACTION_FB_PATH_PREFIXES: &[&str] = &[
    "/watch",
    "/reel",
    "/reels",
    "/marketplace",
    "/gaming",
    "/groups",
    "/friends",
    "/stories",
    "/home.php",
];

/// Navigation decision returned by [`decide_navigation`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NavAction {
    /// Permit navigation inside the DuskBox WebView2 window.
    Allow,
    /// Redirect Facebook distraction routes back to Facebook Messenger.
    RedirectToMessages,
    /// Hand off to the user's default OS browser via trusted Rust code.
    OpenExternal(Url),
    /// Fail-closed rejection (never navigate in-app and never open externally).
    Block,
}

/// Evaluates a target URL against DuskBox's fail-closed scheme, exact-host,
/// path containment, and `l.messenger.com` / `l.facebook.com` unwrapping policy.
///
/// Unconditionally fails closed (`NavAction::Block`) on `tauri.localhost` so untrusted web
/// navigation or popups can never spoof the local offline screen. Only Rust's offline
/// `NavigationCompleted` handler may authorize `http://tauri.localhost/` via
/// [`decide_navigation_with_fallback`].
#[must_use]
pub fn decide_navigation(url: &Url) -> NavAction {
    decide_navigation_with_fallback(url, false)
}

/// Evaluates a target URL, permitting the exact bundled offline fallback (`http://tauri.localhost/`)
/// only when `allow_offline_fallback` was explicitly armed by DuskBox's offline handler.
#[must_use]
pub fn decide_navigation_with_fallback(url: &Url, allow_offline_fallback: bool) -> NavAction {
    let scheme = url.scheme();
    if scheme != "https" && scheme != "http" {
        return NavAction::Block;
    }

    let Some(raw_host) = url.host_str() else {
        return NavAction::Block;
    };
    let canonical_host = raw_host.trim_end_matches('.');
    if canonical_host.is_empty() {
        return NavAction::Block;
    }
    let has_trailing_dot = raw_host.len() != canonical_host.len();

    // Bundled local offline fallback (`http://tauri.localhost/` ONLY; `use_https_scheme` is false).
    // Fail closed unless Rust explicitly armed `allow_offline_fallback`, and reject `https://`,
    // trailing DNS dots, non-default ports, embedded userinfo, non-root paths, queries, or fragments.
    if canonical_host == LOCAL_FALLBACK_HOST {
        if allow_offline_fallback && !has_trailing_dot && is_local_fallback_url(url) {
            return NavAction::Allow;
        }
        return NavAction::Block;
    }

    // Route ALL URLs on Meta link-shim hosts through the hardened unwrapper,
    // regardless of path encoding or double slashes (`//l.php`, `/%6c.php`).
    if is_link_shim_host(canonical_host) {
        if has_trailing_dot {
            return NavAction::Block;
        }
        return unwrap_meta_link_shim(url);
    }

    // Strict exact host allowlist (never `.contains()`).
    if is_allowlisted_host(canonical_host) {
        // Block trailing DNS dots, HTTP downgrades, non-default ports, and embedded userinfo.
        if has_trailing_dot || scheme != "https" || url.port().is_some() || !has_no_userinfo(url) {
            return NavAction::Block;
        }

        if canonical_host == "www.messenger.com" || canonical_host == "messenger.com" {
            return evaluate_messenger_web_path(url);
        }

        if matches!(
            canonical_host,
            "www.facebook.com" | "web.facebook.com" | "m.facebook.com"
        ) {
            // Never allow Facebook `/l.php` (including double-slash or percent-encoded variants).
            if is_link_shim_path(url.path()) {
                return unwrap_meta_link_shim(url);
            }
            return evaluate_facebook_web_path(url);
        }

        if canonical_host == "www.meta.com" {
            return evaluate_meta_web_path(url);
        }

        return NavAction::Allow;
    }

    // Non-allowlisted HTTP/HTTPS URLs open in the default OS browser.
    NavAction::OpenExternal(url.clone())
}

/// Returns `true` if `host` is in the exact in-app allowlist.
#[must_use]
pub fn is_allowlisted_host(host: &str) -> bool {
    ALLOWLISTED_HOSTS.contains(&host)
}

/// Returns `true` strictly for exact `about:blank` (no query or fragment), used ONLY for
/// Meta call popup opener handoffs (`window.open("")` / `window.open("about:blank")`).
///
/// Main and Secondary profile windows remain strictly fail-closed on `about:blank` via
/// [`decide_navigation`].
#[must_use]
pub fn is_about_blank_url(url: &Url) -> bool {
    url.scheme() == "about"
        && url.path().eq_ignore_ascii_case("blank")
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Returns `true` if `url` is a strict HTTPS Meta audio/video call URL on an allowlisted
/// Messenger or Facebook host matching a segment-bounded call path prefix (`/groupcall`,
/// `/videocall`, `/call`, or `/msgr_call`).
#[must_use]
pub fn is_meta_call_url(url: &Url) -> bool {
    if url.scheme() != "https" || url.port().is_some() || !has_no_userinfo(url) {
        return false;
    }
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    if raw_host.ends_with('.') || !META_CALL_HOSTS.contains(&raw_host) {
        return false;
    }
    let path = url.path().to_ascii_lowercase();
    ALLOWED_CALL_PATH_PREFIXES
        .iter()
        .any(|prefix| matches_path_prefix(&path, prefix))
}

/// Returns `true` when an `on_new_window` request from a profile window should spawn a
/// DuskBox-managed `call-*` popup window (either a Meta call URL or an `about:blank`
/// opener handoff from Messenger).
#[must_use]
pub fn is_call_popup_request(url: &Url) -> bool {
    is_about_blank_url(url) || is_meta_call_url(url)
}

/// Fail-closed navigation policy for managed `call-*` popup windows.
///
/// Permits only initial `about:blank` opener handoffs and allowlisted HTTPS Meta call URLs,
/// unwraps/routes non-call HTTP(S) links to the OS default browser, and blocks `tauri.localhost`,
/// downgraded/spoofed allowlisted hosts, and all non-HTTP(S) schemes.
#[must_use]
pub fn decide_call_window_navigation(url: &Url) -> NavAction {
    if is_about_blank_url(url) || is_meta_call_url(url) {
        return NavAction::Allow;
    }

    let scheme = url.scheme();
    if scheme != "https" && scheme != "http" {
        return NavAction::Block;
    }

    let Some(raw_host) = url.host_str() else {
        return NavAction::Block;
    };
    let canonical_host = raw_host.trim_end_matches('.');
    if canonical_host.is_empty() {
        return NavAction::Block;
    }
    let has_trailing_dot = raw_host.len() != canonical_host.len();

    if canonical_host == LOCAL_FALLBACK_HOST {
        return NavAction::Block;
    }

    if is_link_shim_host(canonical_host) {
        if has_trailing_dot {
            return NavAction::Block;
        }
        return unwrap_meta_link_shim(url);
    }

    if matches!(
        canonical_host,
        "www.facebook.com" | "web.facebook.com" | "m.facebook.com"
    ) && is_link_shim_path(url.path())
    {
        if has_trailing_dot {
            return NavAction::Block;
        }
        return unwrap_meta_link_shim(url);
    }

    if is_allowlisted_host(canonical_host)
        && (has_trailing_dot || scheme != "https" || url.port().is_some() || !has_no_userinfo(url))
    {
        return NavAction::Block;
    }

    NavAction::OpenExternal(url.clone())
}

/// Returns `true` if `url` points strictly to DuskBox's bundled local offline fallback origin
/// (`http://tauri.localhost/` with no port override, userinfo, sub-path, query, or fragment).
///
/// `https://tauri.localhost/` is intentionally rejected because `use_https_scheme` is `false`:
/// WebView2 only intercepts `http://tauri.localhost/`, while `https://tauri.localhost/` resolves
/// to `127.0.0.1:443` over the network.
#[must_use]
pub fn is_local_fallback_url(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some(LOCAL_FALLBACK_HOST)
        && url.port().is_none()
        && has_no_userinfo(url)
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

fn is_link_shim_host(host: &str) -> bool {
    LINK_SHIM_HOSTS.contains(&host)
}

fn has_no_userinfo(url: &Url) -> bool {
    url.username().is_empty() && url.password().is_none()
}

fn is_shim_url(url: &Url) -> bool {
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let canonical = raw_host.trim_end_matches('.');
    if is_link_shim_host(canonical) {
        return true;
    }
    matches!(
        canonical,
        "m.facebook.com" | "www.facebook.com" | "web.facebook.com"
    ) && is_link_shim_path(url.path())
}

fn unwrap_meta_link_shim(initial_url: &Url) -> NavAction {
    let mut current = initial_url.clone();

    for depth in 0..MAX_SHIM_DEPTH {
        let Some(raw_host) = current.host_str() else {
            return NavAction::Block;
        };
        if raw_host.ends_with('.')
            || current.scheme() != "https"
            || current.port().is_some()
            || !has_no_userinfo(&current)
        {
            return NavAction::Block;
        }

        let u_values: Vec<String> = current
            .query_pairs()
            .filter(|(key, _)| key.eq_ignore_ascii_case("u"))
            .map(|(_, value)| value.into_owned())
            .collect();

        match u_values.as_slice() {
            [] => {
                // Only fall back to the original shim URL when zero `u` parameters exist at top level.
                if depth == 0 {
                    return NavAction::OpenExternal(current);
                }
                return NavAction::Block;
            }
            [raw_target] => {
                let trimmed = raw_target.trim();
                let Ok(unwrapped) = Url::parse(trimmed) else {
                    return NavAction::Block;
                };

                if !matches!(unwrapped.scheme(), "http" | "https")
                    || unwrapped.host_str().is_none_or(str::is_empty)
                    || unwrapped
                        .host_str()
                        .is_some_and(|h| h.trim_end_matches('.') == LOCAL_FALLBACK_HOST)
                    || !has_no_userinfo(&unwrapped)
                {
                    return NavAction::Block;
                }

                if is_shim_url(&unwrapped) {
                    current = unwrapped;
                    continue;
                }

                return NavAction::OpenExternal(unwrapped);
            }
            // Multiple `u` parameters (HTTP Parameter Pollution attack) -> fail closed.
            _ => return NavAction::Block,
        }
    }

    // Still a link shim after MAX_SHIM_DEPTH hops -> fail closed.
    NavAction::Block
}

/// Detects `/l.php` even when obfuscated with repeated slashes (`//l.php`)
/// or percent-encoded ASCII characters (`/%6c.php`).
fn is_link_shim_path(raw_path: &str) -> bool {
    let decoded = percent_decode_ascii_lossy(raw_path);
    let mut collapsed = String::with_capacity(decoded.len());
    let mut prev_slash = false;
    for ch in decoded.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch.to_ascii_lowercase());
            prev_slash = false;
        }
    }

    collapsed == "/l.php" || collapsed.starts_with("/l.php/")
}

fn percent_decode_ascii_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[idx + 1]), hex_val(bytes[idx + 2]))
        {
            out.push((hi << 4) | lo);
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn evaluate_messenger_web_path(url: &Url) -> NavAction {
    let path = url.path().to_ascii_lowercase();

    if path == "/" {
        return NavAction::Allow;
    }

    if ALLOWED_MESSENGER_PATH_PREFIXES
        .iter()
        .any(|prefix| matches_path_prefix(&path, prefix))
    {
        return NavAction::Allow;
    }

    // Non-chat Messenger pages (e.g. marketing/help) open in the OS browser.
    NavAction::OpenExternal(url.clone())
}

fn evaluate_facebook_web_path(url: &Url) -> NavAction {
    let path = url.path().to_ascii_lowercase();

    // Allow root `/` so Meta login/2FA bounces never loop infinitely.
    if path == "/" {
        return NavAction::Allow;
    }

    // Allow `/messages`, auth, 2FA, recovery, OAuth, calls, media, and consent flows.
    if ALLOWED_FB_PATH_PREFIXES
        .iter()
        .any(|prefix| matches_path_prefix(&path, prefix))
    {
        return NavAction::Allow;
    }

    // Redirect distraction routes back to Messenger.
    if DISTRACTION_FB_PATH_PREFIXES
        .iter()
        .any(|prefix| matches_path_prefix(&path, prefix))
    {
        return NavAction::RedirectToMessages;
    }

    // Non-chat Facebook paths (e.g. shared posts/profiles) open in the OS browser.
    NavAction::OpenExternal(url.clone())
}

fn evaluate_meta_web_path(url: &Url) -> NavAction {
    let path = url.path().to_ascii_lowercase();

    if ALLOWED_META_WEB_PATH_PREFIXES
        .iter()
        .any(|prefix| matches_path_prefix(&path, prefix))
    {
        return NavAction::Allow;
    }

    NavAction::OpenExternal(url.clone())
}

fn matches_path_prefix(path: &str, prefix: &str) -> bool {
    let Some(rest) = path.strip_prefix(prefix) else {
        return false;
    };
    if rest.is_empty() || rest.starts_with('/') {
        return true;
    }
    if !prefix.ends_with(".php")
        && let Some(after_php) = rest.strip_prefix(".php")
    {
        return after_php.is_empty() || after_php.starts_with('/');
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Url {
        Url::parse(raw).unwrap_or_else(|err| panic!("test URL must parse: {raw:?} ({err})"))
    }

    #[test]
    fn blocks_dangerous_and_non_http_schemes() {
        for raw in [
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "data:text/html,hi",
            "blob:https://www.facebook.com/550e8400-e29b-41d4-a716-446655440000",
            "vbscript:msgbox(1)",
            "ftp://example.com/file.zip",
            "mailto:user@example.com",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::Block,
                "expected Block for scheme in {raw}"
            );
        }
    }

    #[test]
    fn rejects_subdomain_and_query_spoofing_attacks() {
        let subdomain_spoof = parse("https://www.facebook.com.evil.com/messages");
        assert_eq!(
            decide_navigation(&subdomain_spoof),
            NavAction::OpenExternal(subdomain_spoof)
        );

        let messenger_spoof = parse("https://www.messenger.com.evil.com/t/12345");
        assert_eq!(
            decide_navigation(&messenger_spoof),
            NavAction::OpenExternal(messenger_spoof)
        );

        let query_spoof = parse("https://evil.com/?next=https://www.facebook.com/messages");
        assert_eq!(
            decide_navigation(&query_spoof),
            NavAction::OpenExternal(query_spoof)
        );

        let userinfo_spoof = parse("https://www.facebook.com@evil.com/messages");
        assert_eq!(
            decide_navigation(&userinfo_spoof),
            NavAction::OpenExternal(userinfo_spoof)
        );
    }

    #[test]
    fn blocks_http_downgrade_non_default_ports_trailing_dots_and_userinfo() {
        for raw in [
            "http://www.facebook.com/messages/",
            "http://www.messenger.com/",
            "http://l.facebook.com/l.php?u=https%3A%2F%2Fexample.com",
            "https://www.facebook.com:8443/messages/",
            "https://www.messenger.com:8443/t/12345",
            "https://l.facebook.com:8443/l.php?u=https%3A%2F%2Fexample.com",
            "https://www.facebook.com./messages/",
            "https://www.messenger.com./",
            "https://l.facebook.com./l.php?u=javascript%3Aalert(1)",
            "https://l.facebook.com./l.php?u=https%3A%2F%2Fexample.com",
            "https://user:pass@www.messenger.com/",
            "https://attacker@www.facebook.com/messages/",
            "https://user@l.facebook.com/l.php?h=abc",
            "https://l.messenger.com/l.php?u=https%3A%2F%2Fuser%3Apass%40example.com%2F",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::Block,
                "expected Block for {raw}"
            );
        }
    }

    #[test]
    fn allows_primary_messenger_chat_community_and_auth_routes() {
        for raw in [
            "https://www.messenger.com/",
            "https://messenger.com/",
            "https://www.messenger.com/t/12345",
            "https://www.messenger.com/c/635358402960681",
            "https://www.messenger.com/e2ee/t/12345",
            "https://www.messenger.com/requests",
            "https://www.messenger.com/requests/t/11111",
            "https://www.messenger.com/archived",
            "https://www.messenger.com/archived/t/22222",
            "https://www.messenger.com/marketplace/t/33333",
            "https://www.messenger.com/login/",
            "https://www.messenger.com/login.php",
            "https://www.messenger.com/checkpoint/",
            "https://www.messenger.com/two_step_verification/two_factor/",
            "https://www.messenger.com/recover/initiate/",
            "https://www.messenger.com/device",
            "https://www.messenger.com/groupcall/ROOM:123",
            "https://www.messenger.com/messenger_media/?attachment_id=1",
            "https://www.messenger.com/privacy/consent/",
            "https://www.messenger.com/cookie/consent/",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::Allow,
                "expected Allow for {raw}"
            );
        }

        // Non-chat Messenger pages and segment-boundary lookalikes open externally.
        for raw in [
            "https://www.messenger.com/features",
            "https://www.messenger.com/desktop",
            "https://www.messenger.com/terms",
            "https://www.messenger.com/login-evil",
            "https://www.messenger.com/device-deals",
            "https://www.messenger.com/requests-spam",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::OpenExternal(url),
                "expected OpenExternal for {raw}"
            );
        }
    }

    #[test]
    fn allows_facebook_fallback_auth_and_constrained_meta_routes() {
        for raw in [
            "https://www.facebook.com/messages",
            "https://www.facebook.com/messages/t/12345",
            "https://www.facebook.com/messages/c/67890",
            "https://www.facebook.com/messages/e2ee/t/12345",
            "https://www.facebook.com/messages/requests",
            "https://www.facebook.com/messages/requests/t/11111",
            "https://www.facebook.com/messages/archived",
            "https://www.facebook.com/messages/archived/t/22222",
            "https://web.facebook.com/messages/t/99999",
            "https://web.facebook.com/messages/e2ee/t/99999",
            "https://m.facebook.com/login/",
            "https://m.facebook.com/checkpoint/",
            "https://m.facebook.com/messages/t/12345",
            "https://accountscenter.facebook.com/",
            "https://accountscenter.meta.com/profiles",
            "https://auth.meta.com/login",
            "https://www.meta.com/login/",
            "https://www.meta.com/auth/sso",
            "https://www.meta.com/checkpoint/",
            "https://www.meta.com/privacy/policy/",
            "https://www.meta.com/cookie/settings/",
            "https://www.meta.com/consent/",
            "https://www.facebook.com/checkpoint/",
            "https://www.facebook.com/login.php",
            "https://www.facebook.com/two_step_verification/two_factor/",
            "https://www.facebook.com/recover/initiate/",
            "https://www.facebook.com/device",
            "https://www.facebook.com/x/oauth/status",
            "https://www.facebook.com/groupcall/ROOM:123",
            "https://www.facebook.com/messenger_media/?attachment_id=1",
            "https://www.facebook.com/privacy/consent/",
            "https://www.facebook.com/cookie/consent/",
            "https://www.facebook.com/",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::Allow,
                "expected Allow for {raw}"
            );
        }

        // Segment-boundary lookalikes and non-auth www.meta.com / m.facebook.com paths open externally.
        for raw in [
            "https://www.facebook.com/messages-evil",
            "https://www.facebook.com/login-evil",
            "https://www.facebook.com/device-deals",
            "https://www.meta.com/",
            "https://www.meta.com/quest/",
            "https://www.meta.com/login-evil",
            "https://m.facebook.com/zuck",
            "https://m.facebook.com/login-evil",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::OpenExternal(url),
                "expected OpenExternal for {raw}"
            );
        }
    }

    #[test]
    fn redirects_facebook_and_mobile_distraction_routes_to_messages() {
        for raw in [
            "https://www.facebook.com/reels/123",
            "https://www.facebook.com/reel/456",
            "https://www.facebook.com/marketplace",
            "https://www.facebook.com/marketplace/item/789",
            "https://www.facebook.com/watch/?v=123",
            "https://www.facebook.com/gaming/play",
            "https://www.facebook.com/groups/feed/",
            "https://www.facebook.com/friends",
            "https://www.facebook.com/stories/123",
            "https://www.facebook.com/home.php",
            "https://web.facebook.com/REELS/123",
            "https://m.facebook.com/watch/?v=123",
            "https://m.facebook.com/reels/456",
            "https://m.facebook.com/marketplace",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::RedirectToMessages,
                "expected RedirectToMessages for {raw}"
            );
        }
    }

    #[test]
    fn unwraps_safe_messenger_facebook_and_mobile_link_shim_urls() {
        let messenger_shim =
            parse("https://l.messenger.com/l.php?u=https%3A%2F%2Fexample.com%2Fdoc&h=abc");
        let expected = parse("https://example.com/doc");
        assert_eq!(
            decide_navigation(&messenger_shim),
            NavAction::OpenExternal(expected.clone())
        );

        let fb_shim = parse("https://l.facebook.com/l.php?u=https%3A%2F%2Fexample.com%2Fdoc&h=abc");
        assert_eq!(
            decide_navigation(&fb_shim),
            NavAction::OpenExternal(expected.clone())
        );

        let mobile_l_php =
            parse("https://m.facebook.com/l.php?u=https%3A%2F%2Fexample.com%2Fdoc&h=abc");
        assert_eq!(
            decide_navigation(&mobile_l_php),
            NavAction::OpenExternal(expected.clone())
        );

        let nested_safe = parse(
            "https://l.messenger.com/l.php?u=https%3A%2F%2Fl.facebook.com%2Fl.php%3Fu%3Dhttps%253A%252F%252Fexample.com%252Fdoc",
        );
        assert_eq!(
            decide_navigation(&nested_safe),
            NavAction::OpenExternal(expected)
        );

        let lm_shim = parse("https://lm.facebook.com/l.php?u=http%3A%2F%2Fexample.org%2Fpage");
        let expected_mobile = parse("http://example.org/page");
        assert_eq!(
            decide_navigation(&lm_shim),
            NavAction::OpenExternal(expected_mobile)
        );
    }

    #[test]
    fn blocks_adversarial_link_shim_hpp_encoding_nesting_and_scheme_payloads() {
        for raw in [
            // Audit Proof Checklist cases
            "https://l.facebook.com/l.php?u=&u=javascript%3Aalert(1)",
            "https://l.messenger.com/l.php?u=invalid&u=file%3A%2F%2F%2FC%3A%2FWindows%2Fwin.ini",
            "https://l.messenger.com/l.php?u=https%3A%2F%2Fl.facebook.com%2Fl.php%3Fu%3Djavascript%253Aalert(1)",
            "https://l.facebook.com//l.php?u=javascript%3Aalert(1)",
            "https://l.messenger.com/%6c.php?u=javascript%3Aalert(1)",
            "https://l.facebook.com./l.php?u=javascript%3Aalert(1)",
            // Additional HPP, case-variant `U`, empty/invalid `u`, m.facebook.com /l.php, and depth > 3
            "https://l.facebook.com/l.php?u=https%3A%2F%2Fexample.com&U=https%3A%2F%2Fevil.com",
            "https://l.facebook.com/l.php?u=",
            "https://l.facebook.com/l.php?u=not-a-valid-url",
            "https://l.messenger.com/l.php?u=javascript%3Aalert(1)",
            "https://l.messenger.com/l.php?u=file%3A%2F%2F%2FC%3A%2FWindows%2Fwin.ini",
            "https://l.messenger.com/l.php?u=data%3Atext%2Fhtml%2Chi",
            "https://l.facebook.com/l.php?u=javascript%3Aalert(1)",
            "https://l.facebook.com/l.php?u=file%3A%2F%2F%2FC%3A%2FWindows%2Fwin.ini",
            "https://l.facebook.com/l.php?u=data%3Atext%2Fhtml%2Chi",
            "https://lm.facebook.com/l.php?u=vbscript%3Amsgbox(1)",
            "https://m.facebook.com/l.php?u=javascript%3Aalert(1)",
            "https://m.facebook.com//l.php?u=javascript%3Aalert(1)",
            "https://m.facebook.com/%6c.php?u=javascript%3Aalert(1)",
            "https://www.facebook.com/%6c.php?u=javascript%3Aalert(1)",
            // Exceeds MAX_SHIM_DEPTH = 3 (4 nested shims)
            "https://l.messenger.com/l.php?u=https%3A%2F%2Fl.facebook.com%2Fl.php%3Fu%3Dhttps%253A%252F%252Flm.facebook.com%252Fl.php%253Fu%253Dhttps%25253A%25252F%25252Fl.messenger.com%25252Fl.php%25253Fu%25253Dhttps%2525253A%2525252F%2525252Fexample.com",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_navigation(&url),
                NavAction::Block,
                "expected Block for adversarial shim payload {raw}"
            );
        }
    }

    #[test]
    fn link_shim_fallback_requires_https_and_zero_u_params() {
        let https_missing_u = parse("https://l.facebook.com/l.php?h=abc");
        assert_eq!(
            decide_navigation(&https_missing_u),
            NavAction::OpenExternal(https_missing_u)
        );

        let https_messenger_missing_u = parse("https://l.messenger.com/l.php?h=abc");
        assert_eq!(
            decide_navigation(&https_messenger_missing_u),
            NavAction::OpenExternal(https_messenger_missing_u)
        );

        let http_missing_u = parse("http://l.facebook.com/l.php?h=abc");
        assert_eq!(decide_navigation(&http_missing_u), NavAction::Block);
    }

    #[test]
    fn opens_ordinary_external_links_in_os_browser() {
        let external_https = parse("https://github.com/Kage-forge/DuskBox");
        assert_eq!(
            decide_navigation(&external_https),
            NavAction::OpenExternal(external_https)
        );

        let external_http = parse("http://example.com/article");
        assert_eq!(
            decide_navigation(&external_http),
            NavAction::OpenExternal(external_http)
        );
    }

    #[test]
    fn allows_strict_local_offline_fallback_only_when_armed_and_blocks_spoofing() {
        let exact_fallback = parse(OFFLINE_FALLBACK_URL);
        assert!(is_local_fallback_url(&exact_fallback));

        // Implicit root path and uppercase host normalize to the exact local fallback origin.
        for equivalent in ["http://tauri.localhost", "http://TAURI.LOCALHOST/"] {
            let url = parse(equivalent);
            assert!(is_local_fallback_url(&url));
            assert_eq!(decide_navigation(&url), NavAction::Block);
            assert_eq!(
                decide_navigation_with_fallback(&url, true),
                NavAction::Allow
            );
        }

        // Untrusted navigation and popups MUST fail closed even for exact `http://tauri.localhost/`.
        assert_eq!(decide_navigation(&exact_fallback), NavAction::Block);
        assert_eq!(
            decide_navigation_with_fallback(&exact_fallback, false),
            NavAction::Block
        );

        // Allowed ONLY when Rust's offline NavigationCompleted handler armed the one-shot flag.
        assert_eq!(
            decide_navigation_with_fallback(&exact_fallback, true),
            NavAction::Allow
        );

        // Clicking Retry on the offline screen navigates back to primary Messenger.
        let retry_target = parse(MESSENGER_URL);
        assert_eq!(decide_navigation(&retry_target), NavAction::Allow);

        // Fail closed on `https://tauri.localhost/` (network loopback 127.0.0.1:443),
        // non-root paths, queries, fragments, ports, trailing dots, userinfo, and link shims
        // even when `allow_offline_fallback` is armed.
        for raw in [
            "https://tauri.localhost/",
            "https://tauri.localhost/index.html",
            "http://tauri.localhost/index.html",
            "http://tauri.localhost/?spoof=1",
            "http://tauri.localhost/#frag",
            "http://tauri.localhost./",
            "https://tauri.localhost./",
            "http://tauri.localhost:8080/",
            "https://tauri.localhost:4433/index.html",
            "http://user@tauri.localhost/",
            "http://tauri.localhost/other",
            "https://tauri.localhost/assets/secret.js",
            "https://l.facebook.com/l.php?u=http%3A%2F%2Ftauri.localhost%2F",
            "https://l.messenger.com/l.php?u=https%3A%2F%2Ftauri.localhost%2F",
        ] {
            let url = parse(raw);
            assert!(
                !is_local_fallback_url(&url),
                "unexpected fallback match for {raw}"
            );
            assert_eq!(
                decide_navigation(&url),
                NavAction::Block,
                "expected Block for invalid local fallback URL {raw}"
            );
            assert_eq!(
                decide_navigation_with_fallback(&url, true),
                NavAction::Block,
                "expected Block even when armed for invalid local fallback URL {raw}"
            );
        }

        // Subdomain or lookalike hosts around `tauri.localhost` are never allowed in-app.
        for raw in [
            "https://evil.tauri.localhost/",
            "https://tauri.localhost.evil.com/",
        ] {
            let url = parse(raw);
            assert!(!is_local_fallback_url(&url));
            assert_eq!(
                decide_navigation(&url),
                NavAction::OpenExternal(url),
                "lookalike host {raw} must never be allowed in-app"
            );
        }
    }

    #[test]
    fn allows_segment_bounded_meta_call_routes_and_rejects_lookalikes() {
        for host in META_CALL_HOSTS {
            for path in [
                "/groupcall",
                "/groupcall/ROOM:123",
                "/videocall",
                "/videocall/incall/?peer_id=42",
                "/call",
                "/call/1234567890",
                "/msgr_call",
                "/msgr_call/session/abc",
                "/CALL/UPPERCASE",
            ] {
                let raw = format!("https://{host}{path}");
                let url = parse(&raw);
                assert!(
                    is_meta_call_url(&url),
                    "expected is_meta_call_url == true for {raw}"
                );
                assert!(
                    is_call_popup_request(&url),
                    "expected is_call_popup_request == true for {raw}"
                );
                assert_eq!(
                    decide_navigation(&url),
                    NavAction::Allow,
                    "expected main profile Allow for call route {raw}"
                );
                assert_eq!(
                    decide_call_window_navigation(&url),
                    NavAction::Allow,
                    "expected call window Allow for call route {raw}"
                );
            }

            // Segment-boundary lookalikes must never match call prefixes.
            for lookalike in [
                "/groupcall-evil",
                "/videocall2",
                "/call-spoof",
                "/caller",
                "/msgr_call_fake",
            ] {
                let raw = format!("https://{host}{lookalike}");
                let url = parse(&raw);
                assert!(
                    !is_meta_call_url(&url),
                    "lookalike must not match is_meta_call_url: {raw}"
                );
                assert!(
                    !is_call_popup_request(&url),
                    "lookalike must not match is_call_popup_request: {raw}"
                );
                assert_eq!(
                    decide_navigation(&url),
                    NavAction::OpenExternal(url.clone()),
                    "lookalike must route externally on profile window: {raw}"
                );
                assert_eq!(
                    decide_call_window_navigation(&url),
                    NavAction::OpenExternal(url),
                    "lookalike must route externally on call window: {raw}"
                );
            }
        }

        // Auth-only Meta hosts and non-Meta hosts are never call URLs.
        for non_call_host in [
            "https://accountscenter.meta.com/call/123",
            "https://auth.meta.com/videocall/123",
            "https://www.meta.com/groupcall/123",
            "https://www.messenger.com.evil.com/groupcall/123",
            "https://example.com/call/123",
        ] {
            let url = parse(non_call_host);
            assert!(!is_meta_call_url(&url));
            assert!(!is_call_popup_request(&url));
        }

        // Downgraded HTTP, non-default ports, trailing DNS dots, and userinfo fail closed.
        for bad_call in [
            "http://www.messenger.com/groupcall/ROOM:1",
            "http://www.facebook.com/videocall/123",
            "https://www.messenger.com:8443/call/123",
            "https://www.messenger.com./msgr_call/123",
            "https://user@www.messenger.com/groupcall/123",
            "https://user:pass@www.facebook.com/call/123",
        ] {
            let url = parse(bad_call);
            assert!(!is_meta_call_url(&url));
            assert!(!is_call_popup_request(&url));
            assert_eq!(
                decide_navigation(&url),
                NavAction::Block,
                "expected Block on main window for {bad_call}"
            );
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::Block,
                "expected Block on call window for {bad_call}"
            );
        }
    }

    #[test]
    fn about_blank_is_strictly_blocked_on_profile_windows_and_allowed_only_for_call_handoffs() {
        let blank = parse("about:blank");
        assert!(is_about_blank_url(&blank));
        assert!(is_call_popup_request(&blank));
        assert_eq!(decide_call_window_navigation(&blank), NavAction::Allow);

        // Main and Secondary profile windows MUST remain strictly fail-closed on about:blank.
        assert_eq!(decide_navigation(&blank), NavAction::Block);
        assert_eq!(
            decide_navigation_with_fallback(&blank, false),
            NavAction::Block
        );
        assert_eq!(
            decide_navigation_with_fallback(&blank, true),
            NavAction::Block
        );

        // Non-blank about: URLs and query/fragment variants fail closed everywhere.
        for bad_about in [
            "about:srcdoc",
            "about:settings",
            "about:blank?x=1",
            "about:blank#hash",
        ] {
            let url = parse(bad_about);
            assert!(!is_about_blank_url(&url));
            assert!(!is_call_popup_request(&url));
            assert_eq!(decide_navigation(&url), NavAction::Block);
            assert_eq!(decide_call_window_navigation(&url), NavAction::Block);
        }
    }

    #[test]
    fn call_window_navigation_routes_non_call_http_externally_and_blocks_dangerous_schemes() {
        // Non-call HTTP(S) links inside call windows route to the OS browser.
        for raw in [
            "https://example.com/docs",
            "http://example.org/info",
            "https://www.messenger.com/t/12345",
            "https://www.facebook.com/messages/t/12345",
            "https://www.facebook.com/watch/?v=123",
        ] {
            let url = parse(raw);
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::OpenExternal(url),
                "expected OpenExternal from call window for {raw}"
            );
        }

        // Link shims inside call windows still unwrap safely to external target.
        let shim = parse("https://l.messenger.com/l.php?u=https%3A%2F%2Fexample.com%2Fdoc&h=abc");
        let unwrapped = parse("https://example.com/doc");
        assert_eq!(
            decide_call_window_navigation(&shim),
            NavAction::OpenExternal(unwrapped)
        );

        // Adversarial link shims, tauri.localhost, and dangerous schemes fail closed in call windows.
        for blocked in [
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "data:text/html,hi",
            "blob:https://www.messenger.com/550e8400-e29b-41d4-a716-446655440000",
            "mailto:user@example.com",
            "http://tauri.localhost/",
            "https://tauri.localhost/updater.html",
            "https://l.facebook.com/l.php?u=javascript%3Aalert(1)",
            "https://www.facebook.com/%6c.php?u=file%3A%2F%2F%2FC%3A%2FWindows%2Fwin.ini",
        ] {
            let url = parse(blocked);
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::Block,
                "expected Block in call window for {blocked}"
            );
        }
    }

    #[test]
    fn call_routes_handle_default_port_queries_fragments_and_reject_lookalike_hosts_and_paths() {
        // Explicit default :443, uppercase host, trailing slash, and query+fragment combinations.
        for valid in [
            "https://www.messenger.com:443/groupcall/ROOM:123?audio=1#stage",
            "https://WWW.MESSENGER.COM/videocall/?peer=9#active",
            "https://messenger.com/call/#ringing",
            "https://www.facebook.com:443/msgr_call/session/1?video=0#pip",
            "https://web.facebook.com/groupcall/?thread=42",
            "https://m.facebook.com/call/999?source=chat#top",
        ] {
            let url = parse(valid);
            assert!(
                is_meta_call_url(&url),
                "expected is_meta_call_url == true for {valid}"
            );
            assert_eq!(decide_navigation(&url), NavAction::Allow);
            assert_eq!(decide_call_window_navigation(&url), NavAction::Allow);
        }

        // Extra lookalike hosts, double-leading slashes, and segment-boundary lookalikes.
        for non_call in [
            "https://evilmessenger.com/groupcall/123",
            "https://facebook.com.evil.com/videocall/123",
            "https://www.messenger.com//groupcall/123",
            "https://www.messenger.com/groupcall2",
            "https://www.facebook.com/msgr_call2/session",
            "https://web.facebook.com/call_spoof/123",
            "https://m.facebook.com/videocall-external/123",
        ] {
            let url = parse(non_call);
            assert!(
                !is_meta_call_url(&url),
                "non-call route must not match is_meta_call_url: {non_call}"
            );
            assert!(!is_call_popup_request(&url));
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::OpenExternal(url)
            );
        }

        // Inside call windows, allowlisted non-call Meta routes open externally, while downgraded
        // or spoofed allowlisted hosts fail closed (Block).
        for external_from_call in [
            "https://www.messenger.com/login/",
            "https://accountscenter.meta.com/profiles",
            "https://www.meta.com/login/",
        ] {
            let url = parse(external_from_call);
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::OpenExternal(url)
            );
        }
        for blocked_from_call in [
            "http://accountscenter.meta.com/",
            "https://www.meta.com:8443/login/",
            "https://www.messenger.com./t/123",
            "https://user@www.facebook.com/messages/",
            "https://l.messenger.com:8443/l.php?u=https%3A%2F%2Fexample.com",
            "https://l.facebook.com./l.php?u=https%3A%2F%2Fexample.com",
        ] {
            let url = parse(blocked_from_call);
            assert_eq!(
                decide_call_window_navigation(&url),
                NavAction::Block,
                "spoofed/downgraded allowlisted host must Block in call window: {blocked_from_call}"
            );
        }
    }

    #[test]
    fn matches_php_suffix_only_at_segment_boundary_for_call_and_distraction_routes() {
        // Valid `.php` and `.php/...` call URLs remain allowed.
        for host in META_CALL_HOSTS {
            for valid_call in [
                "/call.php",
                "/call.php/",
                "/call.php/123",
                "/videocall.php",
                "/videocall.php/incall/?peer=1",
                "/groupcall.php",
                "/groupcall.php/ROOM:1",
                "/msgr_call.php/session",
            ] {
                let raw = format!("https://{host}{valid_call}");
                let url = parse(&raw);
                assert!(
                    is_meta_call_url(&url),
                    "expected valid .php call route to match is_meta_call_url: {raw}"
                );
                assert!(
                    is_call_popup_request(&url),
                    "expected valid .php call route to match is_call_popup_request: {raw}"
                );
                assert_eq!(
                    decide_navigation(&url),
                    NavAction::Allow,
                    "expected Allow for valid .php call route {raw}"
                );
                assert_eq!(
                    decide_call_window_navigation(&url),
                    NavAction::Allow,
                    "expected call-window Allow for valid .php call route {raw}"
                );
            }

            // Lookalike `.php` suffixes must be rejected and routed externally.
            for bad_call in [
                "/call.php-evil",
                "/call.php2",
                "/call.php.evil",
                "/videocall.php2",
                "/videocall.php-evil",
                "/groupcall.php-spoof",
                "/msgr_call.php2/session",
            ] {
                let raw = format!("https://{host}{bad_call}");
                let url = parse(&raw);
                assert!(
                    !is_meta_call_url(&url),
                    "lookalike .php suffix must not match is_meta_call_url: {raw}"
                );
                assert!(
                    !is_call_popup_request(&url),
                    "lookalike .php suffix must not match is_call_popup_request: {raw}"
                );
                assert_eq!(
                    decide_navigation(&url),
                    NavAction::OpenExternal(url.clone()),
                    "lookalike .php call suffix must route externally: {raw}"
                );
                assert_eq!(
                    decide_call_window_navigation(&url),
                    NavAction::OpenExternal(url),
                    "lookalike .php call suffix must route externally in call window: {raw}"
                );
            }
        }

        // Valid `.php` and `.php/...` distraction-redirect paths redirect back to messages.
        for valid_distraction in [
            "https://www.facebook.com/home.php",
            "https://www.facebook.com/home.php/",
            "https://www.facebook.com/home.php/feed",
            "https://www.facebook.com/home.php?sk=h_chr",
            "https://web.facebook.com/home.php",
            "https://m.facebook.com/home.php/123",
            "https://www.facebook.com/watch.php",
            "https://www.facebook.com/watch.php/123",
        ] {
            let url = parse(valid_distraction);
            assert_eq!(
                decide_navigation(&url),
                NavAction::RedirectToMessages,
                "expected RedirectToMessages for {valid_distraction}"
            );
        }

        // Lookalike `.php` suffixes on distraction-redirect and auth paths must NOT match prefix.
        for non_matching in [
            "https://www.facebook.com/home.php-foo",
            "https://www.facebook.com/home.php2",
            "https://www.facebook.com/home.php.php",
            "https://www.facebook.com/home.php.evil",
            "https://m.facebook.com/home.php-foo",
            "https://www.facebook.com/watch.php-evil",
            "https://www.facebook.com/watch.php2",
            "https://www.messenger.com/login.php-evil",
            "https://www.facebook.com/login.php2",
        ] {
            let url = parse(non_matching);
            assert_eq!(
                decide_navigation(&url),
                NavAction::OpenExternal(url),
                "lookalike .php suffix must route externally: {non_matching}"
            );
        }
    }
}
