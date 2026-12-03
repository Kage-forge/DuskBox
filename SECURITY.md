# Security Policy and Technical Architecture

This document describes the security architecture, plugin trust boundaries, automated CI release pipeline, verification steps, and vulnerability disclosure process for **DuskBox `v0.2.0`**.

## Supported Versions and Platforms

| Version | Supported | Target OS |
| :--- | :--- | :--- |
| `0.2.0` | Yes | Windows 10 and Windows 11 (64-bit) |
| `0.1.0` | No (upgrade to `0.2.0`) | Legacy |

DuskBox targets **Windows 10 and Windows 11 (`x86_64`)**. Release builds are actively tested on Windows 11.

## Core Security Guarantees

DuskBox is built with pure Rust (Edition 2024) and Tauri v2, with zero Node.js runtime, zero npm packages, and zero JavaScript bundlers. It is structured so security reviewers can audit the entire native boundary before signing in.

### 1. Zero-Remote-IPC Boundary and Scoped Plugin Surface

* **Global Tauri API disabled:** `app.withGlobalTauri` is set to `false` in `src-tauri/tauri.conf.json`.
* **Empty remote capability surface:** `src-tauri/capabilities/default.json` defines `"permissions": []` and grants zero remote URL patterns. Remote pages loaded from Messenger, Facebook, or Meta authentication hosts cannot invoke Tauri IPC commands, filesystem APIs, plugin commands, or shell commands.
* **Rust-only plugin invocation:** All three Tauri v2 plugins registered in `src-tauri/Cargo.toml` and `src-tauri/src/lib.rs` operate strictly from trusted Rust code with zero frontend permissions exposed:
  * `tauri-plugin-single-instance`: Registered first so secondary launches focus the existing window (unless `--minimized` is passed) using native OS single-instance signaling without opening network sockets.
  * `tauri-plugin-opener`: Invoked exclusively from trusted Rust code after `nav_gate.rs` validates an external `http://` or `https://` target.
  * `tauri-plugin-window-state`: Configured with `.skip_initial_state("main")` and restricted to `StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED` (excluding `VISIBLE`, `DECORATIONS`, and `FULLSCREEN`) so persisted flags never interfere with `--minimized` startup or tray hiding.
* **Release DevTools disabled:** Production builds do not enable the Tauri `devtools` feature (`src-tauri/Cargo.toml` enables only `["tray-icon", "image-png"]`).
* **Strict local fallback CSP:** `src-tauri/tauri.conf.json` enforces `default-src 'none'; style-src 'unsafe-inline'; img-src 'self' data:; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'` for local fallback assets (`ui/index.html`).
* **No native file-drop IPC:** `.disable_drag_drop_handler()` is enabled on the main window so file attachments are handled natively by WebView2 without exposing local filesystem paths through Tauri drag-and-drop events.

### 2. Isolated `%LOCALAPPDATA%` WebView2 Storage and Local Window State

* DuskBox pins its WebView2 user data directory exclusively to `%LOCALAPPDATA%\io.github.kageforge.duskbox\webview2`.
* Cookies, local storage, and session tokens stay isolated inside DuskBox's own application directory and never touch system browser profiles.
* Window geometry (`SIZE`, `POSITION`, and `MAXIMIZED` only; excluding `VISIBLE`, `DECORATIONS`, and `FULLSCREEN`) is persisted locally via `tauri-plugin-window-state` in `%APPDATA%\io.github.kageforge.duskbox\.window-state.json`. When launched with `--minimized`, full state restoration is deferred until the user opens the window so hidden startup never overwrites a saved maximized state.

### 3. Fail-Closed Rust Navigation, Popup, Offline Fallback, and Link-Shim Gatekeeping

All in-app navigation and popup attempts pass through `src-tauri/src/nav_gate.rs` and `src-tauri/src/lib.rs`:

* **Scheme enforcement:** Only `https://` URLs are eligible for remote in-app navigation. Dangerous or non-HTTP(S) schemes (`javascript:`, `file:`, `data:`, `blob:`, `vbscript:`, `ftp:`, `mailto:`) fail closed (`NavAction::Block`).
* **One-shot Rust-armed offline fallback:** The bundled local offline page (`http://tauri.localhost/`, served by Tauri's custom protocol with zero JS execution under the strict CSP) is only permitted in `on_navigation` when DuskBox's WebView2 `NavigationCompleted` handler (`src-tauri/src/platform_win.rs`) detects a genuine top-frame network failure (explicitly ignoring `OPERATION_CANCELED`) and arms an atomic one-shot flag (`allow_offline_fallback`). Untrusted links, popups, `https://tauri.localhost/` (which would resolve to loopback `127.0.0.1:443`), non-root paths, queries, and fragments all fail closed (`NavAction::Block`).
* **Exact-host allowlisting:** In-app navigation is restricted by exact host match (never substring matching) to:
  * `www.messenger.com`, `messenger.com`
  * `www.facebook.com`, `web.facebook.com`, `m.facebook.com`
  * `accountscenter.facebook.com`, `accountscenter.meta.com`, `auth.meta.com`, `www.meta.com`
* **URL canonicalization and downgrade defense:** Allowlisted hosts block HTTP downgrades, non-default ports, trailing DNS dots (such as `www.messenger.com.`), and embedded URL userinfo (`user:pass@host`).
* **Segment-bounded path containment:** Only chat, community, call, media, login, 2FA, recovery, OAuth, and privacy/cookie consent prefixes are allowed in-app. Distraction routes on Facebook web hosts (`/watch`, `/reel`, `/reels`, `/marketplace`, `/gaming`, `/groups`, `/friends`, `/stories`, `/home.php`) redirect back to `https://www.facebook.com/messages/`. Non-chat pages and third-party HTTP(S) destinations open externally in the user's default OS browser via `tauri-plugin-opener`.
* **Popup containment:** `on_new_window` always returns `NewWindowResponse::Deny` so unmanaged WebView2 popup windows are never spawned. Allowed targets navigate the main window. External links open in the default OS browser. Unsafe targets are blocked.
* **Hardened Meta link-shim unwrapping:** Outbound Meta link-shim URLs (`l.messenger.com`, `l.facebook.com`, `lm.facebook.com`, and `/l.php` on Facebook web hosts, including double-slash `//l.php` and percent-encoded `/%6c.php` variants) are unwrapped recursively up to 3 hops. HTTP Parameter Pollution (multiple `u` parameters, case-insensitive), empty or malformed `u` values, non-HTTP(S) targets, `tauri.localhost` targets, embedded userinfo, HTTP shims, trailing DNS dots, or nesting beyond 3 hops fail closed (`NavAction::Block`).

### 4. Top-Frame, Origin-Locked Injected Script Scope

`src-tauri/assets/init.js` (embedding `src-tauri/assets/focus.css`) enforces strict execution boundaries:

* **Top-frame guard:** Line 1 immediately returns when `window.top !== window.self`, preventing execution in iframes.
* **Origin lock:** Executes only on `https://www.messenger.com`, `https://www.facebook.com`, and `https://web.facebook.com`.
* **Origin-split minimal styling:** On `https://www.messenger.com`, only outer-viewport scrollbar suppression is applied, leaving native Messenger UI and Communities controls untouched. On Facebook `/messages` fallback routes, global banner hiding and header height reclaim are added while preserving `role="dialog"` and `role="alertdialog"` modals (E2EE PIN prompts, 2FA challenges, calls, and media lightboxes).
* **One-way Safe Mode toggle:** Exposes a non-writable, non-configurable `window.__duskboxSetSafeMode` function called solely from trusted Rust code via `webview.eval(...)` when the user toggles **Safe Mode** in the tray menu.
* **No JS-to-Rust IPC for external links or unread state:** External non-`_self` link clicks are routed through standard browser navigation into the Rust `on_navigation` gate. Unread status is detected natively in Rust (`src-tauri/src/unread.rs`) from the `on_document_title_changed` callback.

### 5. Isolated Windows FFI/COM and HKCU-Only Autostart

All `unsafe` Win32/COM calls are isolated inside `src-tauri/src/platform_win.rs` with explicit `// SAFETY:` invariants:

* **Taskbar theme detection:** Read-only `RegGetValueW` (`RRF_RT_REG_DWORD`) on `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme` (defaults to dark theme when unavailable).
* **WebView2 memory target and offline hook:** UI-thread COM calls (`ICoreWebView2_19::SetMemoryUsageTargetLevel`, `ICoreWebView2::add_NavigationCompleted`) with RAII COM refcounting, `CoTaskMemFree` cleanup via `take_pwstr`, UI-thread cancellation verification for the 60-second tray debounce timer (never calling `TrySuspend`, so unread title updates stay live), and graceful fallback on older WebView2 runtimes lacking `ICoreWebView2_19`.
* **HKCU-only quoted autostart:** Optional **Start with Windows** writes exclusively under `HKCU` (never `HKLM`): it manages `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DuskBox` with a fail-closed, explicitly double-quoted executable path (`"<exe_path>" --minimized`) to prevent CWE-428 unquoted-path issues, and reads/updates `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run\DuskBox` so Task Manager startup settings remain consistent.

### 6. Zero Telemetry

* At runtime, DuskBox contains no analytics SDKs, no crash uploaders, no background update servers, and makes no outbound network requests outside user-initiated Messenger and Meta authentication traffic.
* During per-user NSIS installation (`installMode: "currentUser"`), if the Windows WebView2 Runtime is absent (for example, on older Windows 10 installations), the installer invokes Microsoft's official silent WebView2 bootstrapper (`downloadBootstrapper`).
* Single-instance handling (`tauri-plugin-single-instance`) focuses the existing window without opening network sockets.

### 7. Automated GitHub Actions CI and Supply-Chain Hardening

* **Continuous Integration (`.github/workflows/ci.yml`):** Every push and pull request to `main` runs on `windows-latest` with read-only permissions (`contents: read`) and SHA-pinned GitHub Actions, enforcing `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo audit`.
* **Automated Draft Release Pipeline (`.github/workflows/release.yml`):** Tag pushes (`v*`) and manual workflow dispatches build `DuskBox_0.2.0_x64-setup.exe` on clean `windows-latest` runners using SHA-pinned actions, a pinned pure-Rust `tauri-cli` (`=2.13.0 --locked`), path remapping (`CARGO_ENCODED_RUSTFLAGS` with `--remap-path-prefix`), and an automated ASCII/UTF-16LE binary scan verifying zero leaked runner or user paths in `duskbox.exe`.
* **Cryptographic Provenance Attestation:** Before creating or updating a draft GitHub Release (refusing to overwrite already-published releases), the workflow generates `SHA256SUMS.txt` and signs a GitHub Artifact Attestation (`actions/attest-build-provenance`) binding the installer binary to its exact commit and workflow run.

## Build From Source (Windows 10 and Windows 11, 64-bit)

### Prerequisites

* Windows 10 or Windows 11 (`x86_64`) with Windows WebView2 Runtime (pre-installed on Windows 11; installed automatically on Windows 10 via Microsoft's bootstrapper if absent). Release builds are actively tested on Windows 11.
* Rust toolchain (`x86_64-pc-windows-msvc`, Edition 2024 support)
* Tauri CLI v2 (CI pins `cargo install tauri-cli --version "=2.13.0" --locked`)
* Optional dependency audit tool: `cargo-audit`

### Build Commands

Run the following commands from the `src-tauri` directory:

```powershell
cd src-tauri
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo audit
cargo tauri build --bundles nsis
```

The NSIS installer is written to `src-tauri/target/release/bundle/nsis/DuskBox_0.2.0_x64-setup.exe`.

## Verifying Release Integrity and Build Provenance

Before running a downloaded release installer, compute its SHA-256 hash in PowerShell:

```powershell
Get-FileHash .\DuskBox_0.2.0_x64-setup.exe -Algorithm SHA256
```

Confirm that the output matches `SHA256SUMS.txt` on the [GitHub Releases page](https://github.com/Kage-forge/DuskBox/releases) for `v0.2.0`.

To cryptographically verify that the installer was built by DuskBox's official GitHub Actions workflow from this repository's public source, verify its GitHub build provenance attestation with GitHub CLI:

```powershell
gh attestation verify .\DuskBox_0.2.0_x64-setup.exe --repo Kage-forge/DuskBox
```

## Reporting a Vulnerability

1. Do not open a public issue or pull request with exploit details.
2. Use GitHub's **Private Vulnerability Reporting** tab (`Security` -> `Report a vulnerability`, or directly at [Report a vulnerability privately on GitHub](https://github.com/Kage-forge/DuskBox/security/advisories/new)) to report issues privately.

Include as much of the following detail as possible:

* DuskBox version (for example, `0.2.0`) and Windows 10/11 build number
* Clear reproduction steps or a minimal proof of concept
* Expected security boundary versus observed behavior
* Potential impact (such as navigation gate bypass, popup escape, or session exposure)
