# Security Policy and Technical Architecture

This document describes the security architecture, multi-profile storage isolation, plugin trust boundaries, signed in-app auto-updater, automated CI release pipeline, verification steps, and vulnerability disclosure process for **DuskBox `v0.4.0`**.

## Supported Versions and Platforms

| Version | Supported | Target OS |
| :--- | :--- | :--- |
| `0.4.0` | Yes | Windows 10 and Windows 11 (64-bit) |
| `0.3.1` | No (upgrade to `0.4.0`) | Legacy |
| `0.3.0` | No (upgrade to `0.4.0`) | Legacy |
| `0.2.0` | No (upgrade to `0.4.0`) | Legacy |
| `0.1.0` | No (upgrade to `0.4.0`) | Legacy |

DuskBox targets **Windows 10 and Windows 11 (`x86_64`)**. Release builds are actively tested on Windows 11.

## Core Security Guarantees

DuskBox is built with pure Rust (Edition 2024) and Tauri v2, with zero Node.js runtime, zero npm packages, and zero JavaScript bundlers. It is structured so security reviewers can audit the entire native boundary before signing in.

### 1. Zero-Remote-IPC Multi-Profile Boundary and Scoped Plugin Surface

* **Global Tauri API disabled:** `app.withGlobalTauri` is set to `false` in `src-tauri/tauri.conf.json`.
* **Empty remote capability surface across both account windows:** `src-tauri/capabilities/default.json` binds strictly to `"windows": ["main", "secondary"]`, defines `"permissions": []`, and grants zero remote URL patterns. Remote pages loaded from Messenger, Facebook, or Meta authentication hosts in either the Primary (`main`) or optional Secondary (`secondary`) account window cannot invoke Tauri IPC commands, filesystem APIs, plugin commands, updater commands, or shell commands.
* **Strictly isolated local `updater` capability:** `src-tauri/capabilities/updater.json` binds solely to `"windows": ["updater"]` with zero remote URLs and grants only `core:event:allow-listen`, `core:event:allow-unlisten`, and `core:window:allow-close`. No window grants `core:event:allow-emit`, `core:event:allow-emit-to`, or any `updater:*` JavaScript plugin permission, preventing event spoofing or frontend-driven updater access.
* **Defense-in-depth Rust command guard:** Every custom updater command (`updater_get_state`, `updater_check_now`, `updater_download_and_install`, `updater_close` in `src-tauri/src/updater.rs`) verifies `window.label() == "updater"` on the trusted Rust `WebviewWindow` parameter before executing.
* **Rust-only plugin invocation:** All four Tauri v2 plugins registered in `src-tauri/Cargo.toml` and `src-tauri/src/lib.rs` operate strictly from trusted Rust code with zero frontend plugin permissions exposed:
  * `tauri-plugin-single-instance`: Registered first so secondary launches focus the existing Primary (`main`) window (unless `--minimized` is passed) using native OS single-instance signaling without opening network sockets.
  * `tauri-plugin-opener`: Invoked exclusively from trusted Rust code after `nav_gate.rs` validates an external `http://` or `https://` target.
  * `tauri-plugin-window-state`: Configured with `.skip_initial_state("main")`, `.skip_initial_state("secondary")`, `.with_denylist(&["updater"])`, and restricted to `StateFlags::SIZE | StateFlags::POSITION | StateFlags::MAXIMIZED` (excluding `VISIBLE`, `DECORATIONS`, and `FULLSCREEN`) so persisted flags never interfere with `--minimized` startup, tray hiding, a disabled Secondary account, or the updater modal.
  * `tauri-plugin-updater`: Invoked exclusively from trusted Rust code in `src-tauri/src/updater.rs` against the static HTTPS GitHub Releases manifest endpoint.
* **Release DevTools disabled:** Production builds do not enable the Tauri `devtools` feature (`src-tauri/Cargo.toml` enables only `["tray-icon", "image-png"]`).
* **Strict local asset CSP:** `src-tauri/tauri.conf.json` enforces `default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src ipc: http://ipc.localhost; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'` for bundled local UI assets (`ui/index.html` and `ui/updater.html`).
* **No native file-drop IPC:** `.disable_drag_drop_handler()` is enabled on the `main`, `secondary`, and `updater` windows so file attachments are handled natively by WebView2 without exposing local filesystem paths through Tauri drag-and-drop events.

### 2. Multi-Profile `%LOCALAPPDATA%` WebView2 Isolation, Primary Path Preservation, and Local State

* **Primary (`main`) default-path preservation:** DuskBox preserves the exact legacy WebView2 user data directory at `%LOCALAPPDATA%\io.github.kageforge.duskbox\webview2` for the Primary account (`DuskBox`) so upgrades from `v0.3.1` never log existing users out.
* **Account 2 (`secondary`) isolated storage:** When the optional Second Account (`DuskBox [2]`) is enabled, its WebView2 user data directory is pinned exclusively to `%LOCALAPPDATA%\DuskBox\profile-secondary`. Cookies, local storage, IndexedDB, and Messenger E2EE sessions remain strictly isolated between Account 1, Account 2, and system browser profiles.
* **Fail-closed directory isolation check (`src-tauri/src/profile.rs`):** `ProfileId::resolve_isolated_data_dir()` verifies that both base data directories are absolute and that the resolved Primary and Secondary paths are distinct and non-overlapping (neither equal nor nested) before any WebView2 window is created.
* **Zero-idle-cost lifecycle and serialized teardown (`src-tauri/src/config.rs`, `src-tauri/src/lib.rs`, `src-tauri/src/tray.rs`):** The `secondary_enabled` flag is stored locally in `%LOCALAPPDATA%\io.github.kageforge.duskbox\config.json` (default `false`, bounded 16 KB read limit, strict JSON object parsing with fail-closed fallback to `false`, and atomic write via an exclusively created sibling temp file, `sync_all()`, and `fs::rename`). When disabled, DuskBox creates neither the `secondary` WebView2 window nor its tray icon, incurring zero extra RAM overhead. Disabling Account 2 destroys the `secondary` window and removes its tray icon while leaving `%LOCALAPPDATA%\DuskBox\profile-secondary` intact so the saved session persists for future re-enabling. Rapid enable/disable toggles are coalesced onto a single serialized blocking worker (`SecondaryLifecycleCoordinator`) that waits up to 2 seconds for `WindowEvent::Destroyed` and Tauri window-map removal before any subsequent enable can run, preventing orphaned tray icons or teardown races.
* **Isolated local `updater` storage:** The dedicated local `updater` modal window uses a separate WebView2 user data directory at `%LOCALAPPDATA%\io.github.kageforge.duskbox\webview2_updater` (failing closed if `app_local_data_dir()` is unavailable), isolating it from both Messenger accounts' cookies and session storage.
* **Local window state:** Window geometry (`SIZE`, `POSITION`, and `MAXIMIZED` only, excluding `VISIBLE`, `DECORATIONS`, and `FULLSCREEN`) for `main` and `secondary` is persisted locally via `tauri-plugin-window-state` in `%APPDATA%\io.github.kageforge.duskbox\.window-state.json` (with `updater` denylisted). When launched with `--minimized`, full state restoration is deferred per profile until the user opens that window so hidden startup never overwrites a saved maximized state.

### 3. Fail-Closed Rust Navigation, Popup, Offline Fallback, and Link-Shim Gatekeeping

All in-app navigation and popup attempts across both `main` and `secondary` pass through `src-tauri/src/nav_gate.rs` and `src-tauri/src/lib.rs`:

* **Scheme enforcement:** Only `https://` URLs are eligible for remote in-app navigation. Dangerous or non-HTTP(S) schemes (`javascript:`, `file:`, `data:`, `blob:`, `vbscript:`, `ftp:`, `mailto:`) fail closed (`NavAction::Block`).
* **Per-profile one-shot Rust-armed offline fallback:** The bundled local offline page (`http://tauri.localhost/`, served by Tauri's custom protocol with zero JS execution under the strict CSP) is only permitted in `on_navigation` when DuskBox's WebView2 `NavigationCompleted` handler (`src-tauri/src/platform_win.rs`) detects a genuine top-frame network failure (explicitly ignoring `OPERATION_CANCELED`) and arms that profile's independent atomic one-shot flag (`ProfileState::allow_offline_fallback`). Offline recovery on one account never unlocks the fallback gate for the other account. Untrusted links, popups, `https://tauri.localhost/` (which would resolve to loopback `127.0.0.1:443`), non-root paths, queries, and fragments all fail closed (`NavAction::Block`).
* **Exact-host allowlisting:** In-app navigation is restricted by exact host match (never substring matching) to:
  * `www.messenger.com`, `messenger.com`
  * `www.facebook.com`, `web.facebook.com`, `m.facebook.com`
  * `accountscenter.facebook.com`, `accountscenter.meta.com`, `auth.meta.com`, `www.meta.com`
* **URL canonicalization and downgrade defense:** Allowlisted hosts block HTTP downgrades, non-default ports, trailing DNS dots (such as `www.messenger.com.`), and embedded URL userinfo (`user:pass@host`).
* **Segment-bounded path containment:** Only chat, community, call, media, login, 2FA, recovery, OAuth, and privacy/cookie consent prefixes are allowed in-app. Distraction routes on Facebook web hosts (`/watch`, `/reel`, `/reels`, `/marketplace`, `/gaming`, `/groups`, `/friends`, `/stories`, `/home.php`) redirect back to `https://www.facebook.com/messages/` inside the originating profile window. Non-chat pages and third-party HTTP(S) destinations open externally in the user's default OS browser via `tauri-plugin-opener`.
* **Per-profile popup containment:** `on_new_window` always returns `NewWindowResponse::Deny` so unmanaged WebView2 popup windows are never spawned. Allowed targets and redirects are confined strictly to the originating `ProfileId` window (`plan_new_window_effect`), preventing cross-profile navigation leaks. External links open in the default OS browser. Unsafe targets are blocked.
* **Hardened Meta link-shim unwrapping:** Outbound Meta link-shim URLs (`l.messenger.com`, `l.facebook.com`, `lm.facebook.com`, and `/l.php` on Facebook web hosts, including double-slash `//l.php` and percent-encoded `/%6c.php` variants) are unwrapped recursively up to 3 hops. HTTP Parameter Pollution (multiple `u` parameters, case-insensitive), empty or malformed `u` values, non-HTTP(S) targets, `tauri.localhost` targets, embedded userinfo, HTTP shims, trailing DNS dots, or nesting beyond 3 hops fail closed (`NavAction::Block`).

### 4. Signed In-App Auto-Updater Architecture

DuskBox includes a Rust-driven in-app auto-updater (`src-tauri/src/updater.rs`) backed by `tauri-plugin-updater` and a compact local modal (`ui/updater.html`, `ui/updater.js`):

* **Strict HTTPS endpoint:** Release metadata is fetched strictly over HTTPS from `https://github.com/Kage-forge/DuskBox/releases/latest/download/latest.json`. Release builds enforce TLS transport (`dangerousInsecureTransportProtocol` is never enabled).
* **Cryptographic Minisign verification:** Every update package is cryptographically verified against the embedded Ed25519 Minisign public key (`minisign public key: EF00BD8DFC153EEE`) in `src-tauri/tauri.conf.json` before `update.install` is called. Signature mismatches, missing or malformed signatures, or insecure transport fail closed and abort installation without launching the installer.
* **Isolated local updater window and XSS prevention:** The `updater` window runs in a separate WebView2 data directory (`webview2_updater`), disables drag-and-drop IPC, denies all popups (`NewWindowResponse::Deny`), and enforces `on_navigation` confinement strictly to `http://tauri.localhost/updater.html` in release builds (blocking queries, fragments, userinfo, non-default ports, and all external or loopback hosts). `ui/updater.js` uses `textContent` exclusively (zero `innerHTML` or HTML sinks) under `script-src 'self'` so untrusted release notes cannot inject markup or scripts.
* **User-controlled installation and safe shutdown handoff:** A quiet background check runs 5 seconds after launch and opens the modal only when a newer version exists (staying silent when up to date or offline). Users can also trigger checks manually via **Check for Updates...** in the tray menu. Downloads begin only after clicking **Download & Install**. Only after download and Minisign verification succeed does Rust set `is_updating = true` (yielding close-to-tray interception across all profile windows), cancel all low-memory timers, persist window state safely, remove all active tray icons (`tray::remove_all_trays`), and hand off to the passive NSIS installer (`installMode: "passive"`).

### 5. Top-Frame, Origin-Locked Injected Script Scope

`src-tauri/assets/init.js` (embedding `src-tauri/assets/focus.css` and, strictly for Secondary, `SECONDARY_TOP_ACCENT_CSS`) enforces strict execution boundaries:

* **Top-frame guard:** Line 1 immediately returns when `window.top !== window.self`, preventing execution in iframes.
* **Exact HTTPS allowlist origin lock:** Executes only over `https:` on the default port for the 9 allowlisted Messenger, Facebook, and Meta hosts. This origin lock runs before any style injection so `http://tauri.localhost/` offline fallback pages or non-allowlisted origins are never mutated.
* **Secondary-only CSS accent strip:** Strictly on the `secondary` window, injects a CSS-only 3px Amber/Gold (`#F59E0B`) top accent strip (`html::before`, `position: fixed`, `pointer-events: none`, style ID `duskbox-profile-accent-css`) without modifying DOM structure or intercepting pointer events. The Primary (`main`) window receives an empty accent string.
* **Origin-split minimal focus styling:** On `https://www.messenger.com`, only outer-viewport scrollbar suppression is applied, leaving native Messenger UI and Communities controls untouched. On `https://www.facebook.com/messages` and `https://web.facebook.com/messages` fallback routes, global banner hiding and header height reclaim are added while preserving `role="dialog"` and `role="alertdialog"` modals (E2EE PIN prompts, 2FA challenges, calls, and media lightboxes).
* **One-way Safe Mode toggle:** Exposes a non-writable, non-configurable `window.__duskboxSetSafeMode` function called solely from trusted Rust code via `webview.eval(...)` when the user toggles **Safe Mode** in the tray menu, applying consistently across all active profile windows.
* **No JS-to-Rust IPC for external links or unread state:** External non-`_self` link clicks are routed through standard browser navigation into the Rust `on_navigation` gate. Unread counts are tracked independently per profile natively in Rust (`src-tauri/src/unread.rs`) from the `on_document_title_changed` callback.

### 6. Isolated Windows FFI/COM and HKCU-Only Autostart

All `unsafe` Win32/COM calls are isolated inside `src-tauri/src/platform_win.rs` with explicit `// SAFETY:` invariants:

* **Taskbar theme detection:** Read-only `RegGetValueW` (`RRF_RT_REG_DWORD`) on `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme` (defaults to dark theme when unavailable).
* **Secondary window DWM visual distinction:** `DwmSetWindowAttribute` applies a warm Amber/Gold border (`DWMWA_BORDER_COLOR`, `#D97706`) and dark warm caption tint (`DWMWA_CAPTION_COLOR`, `#2B1D0B`) strictly to the Secondary HWND (`apply_secondary_window_tint`), failing gracefully on Windows 10 builds prior to Windows 11 22000.
* **Per-profile WebView2 memory target and offline hook:** UI-thread COM calls (`ICoreWebView2_19::SetMemoryUsageTargetLevel`, `ICoreWebView2::add_NavigationCompleted`) with RAII COM refcounting, `CoTaskMemFree` cleanup via `take_pwstr`, per-profile UI-thread cancellation verification for each 60-second tray debounce timer (never calling `TrySuspend`, so unread title updates stay live on both accounts), and graceful fallback on older WebView2 runtimes lacking `ICoreWebView2_19`.
* **HKCU-only quoted autostart:** Optional **Start with Windows** writes exclusively under `HKCU` (never `HKLM`): it manages `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DuskBox` with a fail-closed, explicitly double-quoted executable path (`"<exe_path>" --minimized`) to prevent CWE-428 unquoted-path issues, and reads/updates `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run\DuskBox` so Task Manager startup settings remain consistent.

### 7. Zero Telemetry

* At runtime, DuskBox contains no analytics SDKs, no crash uploaders, no tracking identifiers, and collects zero usage data.
* Aside from user-initiated Messenger and Meta authentication traffic, the only runtime network request DuskBox makes is an unauthenticated, read-only HTTPS GET request to GitHub Releases (`https://github.com/Kage-forge/DuskBox/releases/latest/download/latest.json`) to check for newer versions, plus downloading the signed installer from GitHub Releases only when the user explicitly clicks **Download & Install**.
* During per-user NSIS installation (`installMode: "currentUser"`), if the Windows WebView2 Runtime is absent (for example, on older Windows 10 installations), the installer invokes Microsoft's official silent WebView2 bootstrapper (`downloadBootstrapper`).
* Single-instance handling (`tauri-plugin-single-instance`) focuses the existing Primary window without opening network sockets.

### 8. Automated GitHub Actions CI and Supply-Chain Hardening

* **Continuous Integration (`.github/workflows/ci.yml`):** Every push and pull request to `main` runs on `windows-latest` with read-only permissions (`contents: read`) and SHA-pinned GitHub Actions, enforcing `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and `cargo audit`.
* **Automated Signed Draft Release Pipeline (`.github/workflows/release.yml`):** Tag pushes (`v*`) and manual workflow dispatches enforce exact version sync across `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, the Git tag, and the built installer filename, then build `DuskBox_0.4.0_x64-setup.exe`, its Minisign signature (`DuskBox_0.4.0_x64-setup.exe.sig`), `latest.json`, and `SHA256SUMS.txt` on clean `windows-latest` runners using SHA-pinned actions, a pinned pure-Rust `tauri-cli` (`=2.13.0 --locked`), path remapping (`CARGO_ENCODED_RUSTFLAGS` with `--remap-path-prefix`), and an automated ASCII/UTF-16LE binary scan verifying zero leaked runner or user paths in `duskbox.exe`.
* **Scoped signing secret handling:** `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` are scoped exclusively via `env:` to the single build step, never echoed to logs, and fail closed if the signing key is missing.
* **Cryptographic Provenance Attestation:** Before creating or updating a draft GitHub Release (refusing to overwrite already-published releases), the workflow generates `SHA256SUMS.txt` and signs a GitHub Artifact Attestation (`actions/attest-build-provenance`) binding the installer binary to its exact commit and workflow run.

## Build From Source (Windows 10 and Windows 11, 64-bit)

### Prerequisites

* Windows 10 or Windows 11 (`x86_64`) with Windows WebView2 Runtime (pre-installed on Windows 11, or installed automatically on Windows 10 via Microsoft's bootstrapper if absent). Release builds are actively tested on Windows 11.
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

Local unsigned builds from source can pass `--config '{"bundle":{"createUpdaterArtifacts":false}}'` if `TAURI_SIGNING_PRIVATE_KEY` is not set. The NSIS installer is written to `src-tauri/target/release/bundle/nsis/DuskBox_0.4.0_x64-setup.exe`.

## Verifying Release Integrity and Build Provenance

Before running a downloaded release installer, compute its SHA-256 hash in PowerShell:

```powershell
Get-FileHash .\DuskBox_0.4.0_x64-setup.exe -Algorithm SHA256
```

Confirm that the output matches `SHA256SUMS.txt` on the [GitHub Releases page](https://github.com/Kage-forge/DuskBox/releases) for `v0.4.0`.

To cryptographically verify that the installer was built by DuskBox's official GitHub Actions workflow from this repository's public source, verify its GitHub build provenance attestation with GitHub CLI:

```powershell
gh attestation verify .\DuskBox_0.4.0_x64-setup.exe --repo Kage-forge/DuskBox
```

## Reporting a Vulnerability

1. Do not open a public issue or pull request with exploit details.
2. Use GitHub's **Private Vulnerability Reporting** tab (`Security` -> `Report a vulnerability`, or directly at [Report a vulnerability privately on GitHub](https://github.com/Kage-forge/DuskBox/security/advisories/new)) to report issues privately.

Include as much of the following detail as possible:

* DuskBox version (for example, `0.4.0`) and Windows 10/11 build number
* Clear reproduction steps or a minimal proof of concept
* Expected security boundary versus observed behavior
* Potential impact (such as navigation gate bypass, updater signature bypass, popup escape, cross-profile session exposure, or storage isolation bypass)
