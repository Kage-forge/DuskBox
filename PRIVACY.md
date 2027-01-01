# Privacy Policy for DuskBox

**Effective Date:** January 1, 2027  
**Applies To:** DuskBox v0.6.0 and later (Windows 10 and Windows 11, 64-bit)  
**Publisher:** Kage-forge ([https://github.com/Kage-forge/DuskBox](https://github.com/Kage-forge/DuskBox))

---

## 1. Scope and Product Identity

DuskBox is a free, open-source (`GPL-3.0-only`) Windows desktop client for Facebook Messenger published by Kage-forge for 64-bit Windows 10 and Windows 11 systems.

DuskBox is an independent, unofficial desktop wrapper. It is not affiliated with, endorsed by, sponsored by, or officially connected to Meta Platforms, Inc. Facebook and Messenger are trademarks of Meta Platforms, Inc.

This Privacy Policy explains what DuskBox does and does not collect, what data is stored locally on your PC, how third-party services are contacted, how microphone and camera permissions work, and how you can remove all local data.

## 2. Data We Do Not Collect

Kage-forge operates zero backend servers, zero relay servers, zero databases, and zero user accounts for DuskBox.

DuskBox does **not** collect, log, sell, or transmit:

* Usage analytics, telemetry, or behavioral metrics
* Advertising IDs, device fingerprints, or tracking identifiers
* Automated crash dumps or diagnostic reports
* Your Facebook or Messenger passwords, session cookies, or authentication tokens
* Your messages, contacts, chat history, call media, or file attachments

You sign in directly on Meta's official web pages inside Windows' built-in Microsoft Edge WebView2 component.

**Local-only unread badges:** DuskBox displays unread message indicators on the system tray icon, tray hover tooltip, and optional floating bubble by reading only the leading parenthesized count (for example, `(3) Messenger`) from the local page title (`document.title`) via WebView2's native title-change event. DuskBox performs zero DOM scraping and never reads message content or sender names.

**Local-only menu dismissal:** While an optional floating bubble's right-click context menu is open, DuskBox briefly registers a standard Windows mouse hook solely to detect clicks outside that menu so it closes without stealing focus from other apps. Zero mouse coordinates, clicks, or keyboard inputs are ever logged, stored, or transmitted.

## 3. Local Persistence and Storage

All persistent application state stays exclusively on your Windows PC under your current Windows user profile:

| Data Category | Exact Path on Windows | What Is Stored |
| :--- | :--- | :--- |
| **Primary account WebView2 profile (`DuskBox`)** | `%LOCALAPPDATA%\io.github.kageforge.duskbox\webview2` | WebView2 browser profile for Account 1 (cookies, local storage, IndexedDB, cached assets, and Messenger end-to-end encrypted session state), isolated from your regular web browsers. |
| **Optional Account 2 isolated WebView2 profile (`DuskBox [2]`)** | `%LOCALAPPDATA%\DuskBox\profile-secondary` | Created only if you enable **Second Account**. Keeps Account 2's cookies, IndexedDB, and session storage strictly separate from Account 1. |
| **Isolated local updater storage** | `%LOCALAPPDATA%\io.github.kageforge.duskbox\webview2_updater` | Separate WebView2 storage used only by the local **DuskBox Updates** modal, isolated from both Messenger account profiles. |
| **Local preferences (`config.json`)** | `%LOCALAPPDATA%\io.github.kageforge.duskbox\config.json` | Bounded (max 16 KB), atomically written JSON preferences: `secondary_enabled`, `bubble_snap_to_edge`, and per-account `primary` and `secondary` settings (`bubble_enabled`, optional `bubble_position` screen coordinates, `allow_microphone`, and `allow_camera`). Contains zero credentials or personal profile data. |
| **Local window layout (`.window-state.json`)** | `%APPDATA%\io.github.kageforge.duskbox\.window-state.json` | Saved window size, monitor position, and maximized state for the Primary and Secondary chat windows only (excluding call popups and the updater window). |

**Optional Windows Registry access (current user only):**

* If you enable **Start with Windows**, DuskBox writes a quoted launch entry at `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DuskBox` (`"<exe_path>" --minimized`) and keeps `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run\DuskBox` aligned with Windows Startup Apps. DuskBox never writes to machine-wide `HKLM` registry keys.
* To match your Windows taskbar icon color, DuskBox performs a read-only lookup of `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`.

## 4. Third-Party Data Flows

Because DuskBox connects directly to external services on your behalf, your traffic with those services is governed by their respective privacy policies:

* **Meta Platforms, Inc. (Messenger and Facebook):** All login requests, messages, media uploads and downloads, and voice or video call streams (WebRTC) travel directly between your PC and Meta's servers over encrypted connections. Kage-forge never proxies, intercepts, or receives this traffic. See the [Meta Privacy Policy](https://www.facebook.com/privacy/policy/).
* **Microsoft Corporation (Microsoft Edge WebView2 Runtime):** DuskBox renders Messenger using Windows' Microsoft Edge WebView2 Runtime. During per-user installation, if WebView2 is not yet installed on your PC (for example, on older Windows 10 installations), the installer runs Microsoft's official silent WebView2 bootstrapper to install it. See the [Microsoft Privacy Statement](https://privacy.microsoft.com/privacystatement).
* **GitHub, Inc. (GitHub Releases):** Used solely for checking release metadata (`latest.json`) and downloading signed installers when you choose to update. See the [GitHub Privacy Statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement).
* **External websites:** Links to domains outside Meta's allowlisted chat and authentication hosts open in your default Windows web browser instead of inside DuskBox.

## 5. Microphone and Camera Access

DuskBox enforces strict, fail-closed device controls for Messenger voice and video calls at the native WebView2 COM layer:

* **OFF by default per account:** Both `allow_microphone` and `allow_camera` default to `false` for Account 1 and Account 2, including after upgrades from earlier versions.
* **Explicit opt-in per account:** You can turn **Allow Microphone** and **Allow Camera** on or off independently for each account through its **Call Permissions** system tray submenu.
* **Strictly scoped to 5 verified HTTPS Meta origins:** Media permissions can only be granted to these five exact HTTPS origins (default HTTPS port only, with no embedded userinfo and no trailing DNS dot):
  * `https://www.messenger.com`
  * `https://messenger.com`
  * `https://www.facebook.com`
  * `https://web.facebook.com`
  * `https://m.facebook.com`
* **No unmanaged browser prompts or hidden grants:** DuskBox intercepts WebView2 permission requests, sets `SetSavesInProfile(false)` so Chromium never stores ad-hoc prompt grants, and purges stale non-managed WebView2 profile permissions on startup.
* **Immediate revocation:** Turning **Allow Microphone** or **Allow Camera** OFF immediately revokes that permission across all five allowlisted origins for that account's chat window and any open managed call windows (`DuskBox Call` or `DuskBox [2] Call`). Disabling Account 2, quitting DuskBox, or starting an update installation destroys all active call windows immediately so microphone and camera hardware handles are released.
* **Non-call browser permissions denied:** All other browser permission types (including Geolocation, Notifications, Clipboard Read, File Read/Write, Local Fonts, MIDI, Other Sensors, Multiple Automatic Downloads, and Window Management) are denied fail-closed. Autoplay is allowed only on the five allowlisted Meta origins so call audio and media playback function normally.
* **Zero local recording:** DuskBox never records, saves, inspects, or processes your microphone audio or camera video. Media streams flow directly between WebView2 and Meta during calls you place or answer.
* **Windows OS privacy master switches apply:** Windows system settings (**Settings -> Privacy & security -> Microphone** and **Camera**) always act as the OS-level master switches above DuskBox.

## 6. Update Behavior

* **Unauthenticated HTTPS check:** Approximately 5 seconds after launch, DuskBox performs a single read-only HTTPS `GET` request to `https://github.com/Kage-forge/DuskBox/releases/latest/download/latest.json`. If you are up to date or offline, the check stays silent. You can also trigger a manual check anytime via **Check for Updates...** in the tray menu.
* **Zero tracking identifiers:** DuskBox sends no account IDs, installation IDs, cookies, or telemetry parameters in update requests. Standard network metadata (such as your IP address and HTTP request headers) is handled directly by GitHub under GitHub's Privacy Statement.
* **User-controlled download and cryptographic verification:** DuskBox never downloads or installs updates automatically in the background. Downloads begin only when you click **Download & Install** in the **DuskBox Updates** window. Before launching the passive per-user NSIS installer, DuskBox verifies the downloaded package cryptographically against the embedded Ed25519 Minisign public key (`EF00BD8DFC153EEE`). Any signature mismatch, missing signature, or non-HTTPS transport aborts installation immediately.

## 7. Data Retention and Deletion

* **Remote retention:** Kage-forge retains zero user data because no data is collected or transmitted to Kage-forge. Data stored by Meta is managed directly through your Facebook and Messenger account settings.
* **Managing data while DuskBox is installed:**
  * Sign out directly inside Messenger in either account window to end your session.
  * Revoke microphone or camera access anytime from each account's **Call Permissions** tray submenu.
  * Turn off **Start with Windows** in the primary tray menu to delete `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\DuskBox`.
  * Turning off **Second Account** closes Account 2's window, call windows, tray icon, and floating bubble, while preserving `%LOCALAPPDATA%\DuskBox\profile-secondary` so your saved login remains intact if you re-enable it later.
* **Uninstalling DuskBox and wiping all local state:**
  1. Right-click the primary DuskBox tray icon and turn off **Start with Windows** (if enabled), then click **Quit DuskBox** to close all windows, call windows, and floating bubbles.
  2. Uninstall DuskBox through **Windows Settings -> Apps -> Installed apps -> DuskBox -> Uninstall** (or via `winget uninstall`). This runs the per-user NSIS uninstaller (`installMode: "currentUser"`).
  3. During interactive uninstallation, select the option to delete application data if prompted. Note that silent or automated uninstalls preserve user data by default, and the optional Account 2 profile folder (`%LOCALAPPDATA%\DuskBox\profile-secondary`) lives separately from the primary AppData bundle directory.
  4. To permanently delete all remaining profiles, cookies, caches, preferences, and saved window state, delete these folders if they still exist:
     * `%LOCALAPPDATA%\io.github.kageforge.duskbox` (Primary WebView2 profile, updater storage, and `config.json`)
     * `%LOCALAPPDATA%\DuskBox` (install directory and optional Account 2 isolated profile `profile-secondary`)
     * `%APPDATA%\io.github.kageforge.duskbox` (saved window geometry `.window-state.json`)
  5. If you uninstalled without first turning off **Start with Windows**, remove the `DuskBox` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (or remove it in Windows Startup Apps).

## 8. Consent, User Controls, and Contact

### Default-OFF Opt-In Controls

DuskBox ships with privacy-first defaults. Every optional capability below starts **OFF** until you explicitly turn it on:

* **Allow Microphone** (Account 1 and Account 2): OFF by default
* **Allow Camera** (Account 1 and Account 2): OFF by default
* **Second Account (`DuskBox [2]`)**: OFF by default
* **Floating Bubble** (Account 1 and Account 2): OFF by default
* **Start with Windows**: OFF by default
* **Download & Install updates**: Manual confirmation required before downloading or installing

### Policy Updates

If DuskBox's privacy practices change in a future release, we will update this `PRIVACY.md` file in the public repository, update the effective date at the top of the document, and record the change in the public Git commit history.

### Contact and Reporting

* **Privacy questions or general inquiries:** Open an issue on [GitHub Issues](https://github.com/Kage-forge/DuskBox/issues).
* **Security or privacy vulnerability reports:** Report privately through [GitHub Private Vulnerability Reporting](https://github.com/Kage-forge/DuskBox/security/advisories/new) (see [SECURITY.md](./SECURITY.md) for our security architecture and disclosure policy).
