# DuskBox

DuskBox is a lightweight, open-source Facebook Messenger desktop app for Windows 10 and Windows 11 (64-bit) (`v0.4.0`).

It gives you a clean, fast chat window without browser tabs or a bulky bundled browser. When you hide DuskBox to the system tray, it lowers background memory use automatically. Every line of code is public so you can verify what runs on your PC.

## Why Choose DuskBox?

| Feature | DuskBox | Heavy Alternatives | Closed-Source Alternatives |
| :--- | :--- | :--- | :--- |
| **Installer Size** | **1.78 MB** | 78 MB to 185 MB | 4 MB to 5 MB |
| **Active Chat Memory** | **~388 MB** (uses built-in Windows components) | Higher (bundles a full browser) | Similar |
| **Tray-Idle Memory (after 60s)** | **~115 MB to 155 MB** (up to 70% lower than active chat) | Stays high in background | Varies |
| **Second Account** | **Optional isolated window** (zero extra memory when off) | Separate browser profile needed | Varies |
| **Source Code** | **100% public (GPL-3.0-only)** | Outdated or complex | Hidden (private code) |
| **Communities and Chats** | **Full support** for direct messages, group chats, and Communities | Often limited or outdated | Varies |

DuskBox avoids bundling a separate browser, keeping disk size tiny and active memory lower than bundled-browser apps. Most active memory comes from Messenger's web app running inside built-in Windows components.

## Key Benefits

* **Optional isolated second account:** Turn on **Second Account** from the tray menu to run two Messenger accounts side by side. Account 2 opens as **DuskBox [2]** with an amber-gold icon, window accent, top color strip, and separate saved login. When you turn it off, it uses zero extra memory and keeps your login saved for next time.
* **Tiny disk footprint:** DuskBox uses built-in Windows components instead of bundling a full browser.
* **Automatic low-memory tray mode:** When DuskBox sits in the tray for 60 seconds, it cuts background memory by up to 70%. Your unread dot stays active. When you open DuskBox, your chats restore immediately.
* **Automatic in-app updates:** DuskBox checks for new versions automatically. When you install an update, a compact window shows live download progress and speed.
* **Adaptive tray icon with unread dot:** Transparent dark-mode and light-mode icons blend into your Windows taskbar. When new messages arrive, a coral dot appears on the icon.
* **Remembers your window layout:** DuskBox saves your window size, monitor position, and maximized state between launches.
* **Optional Start with Windows:** Turn on the tray toggle to launch DuskBox quietly in the system tray at Windows login.
* **Clean offline screen:** When your internet drops, DuskBox shows a dark-mode offline screen with a **Retry** button.
* **Distraction-free focus:** Stay in your chats without social feeds, reels, or extra clutter pulling you away.
* **One-click Safe Mode:** If a login screen or layout looks unusual, turn off visual adjustments from the tray menu.
* **Safe link handling:** Links to outside websites open in your default web browser instead of inside DuskBox.
* **Direct Meta login and zero tracking:** You sign in on Meta's official page. DuskBox never sees your password, collects no usage data, and shows no ads.
* **Verifiable GitHub builds:** Public build logs on GitHub let you verify every official Windows release before you install.

## How to Install (Windows 10 and Windows 11, 64-bit)

1. Open the [Releases](https://github.com/Kage-forge/DuskBox/releases) page.
2. Download **DuskBox_0.4.0_x64-setup.exe** under **v0.4.0**.
3. Double-click the file to install DuskBox without administrator permission.
4. Open **DuskBox** from your Start Menu and sign in.

If your PC needs built-in Windows web components, the installer adds them automatically.

## Quick Controls

* **Left-click the tray icon:** Show or hide the matching DuskBox window.
* **Show / Hide DuskBox:** Bring your main chat window to the front or hide it to the tray.
* **Second Account:** Turn your isolated **DuskBox [2]** window and amber-gold tray icon on or off.
* **Start with Windows:** Launch DuskBox quietly in the system tray at Windows login.
* **Safe Mode (Disable UI Hiding):** Turn off visual focus adjustments with one click.
* **Reload Messages:** Return directly to your Messenger inbox.
* **Check for Updates...:** Check for a new version right away and install it inside DuskBox.
* **Quit DuskBox:** Close all DuskBox windows completely.

When **Second Account** is on, right-click the amber-gold tray icon to show, reload, or close Account 2.

## Windows SmartScreen Notice

DuskBox is a free, open-source app without a paid commercial certificate yet. If Windows SmartScreen shows a warning, follow these steps:

1. Click **More info** on the SmartScreen window.
2. Click **Run anyway**.

You can check the file fingerprint (SHA-256) on the [Releases](https://github.com/Kage-forge/DuskBox/releases) page before you install.

## For Security Reviewers and Developers

* Read [SECURITY.md](./SECURITY.md) for our security model, build steps, and vulnerability reporting policy.
* Read [LICENSE](./LICENSE) for the full **GPL-3.0-only** license.

## Support

DuskBox is free to use. If it saves you time, you can buy me a coffee to support ongoing updates:

[![Support me on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/kageforge)
