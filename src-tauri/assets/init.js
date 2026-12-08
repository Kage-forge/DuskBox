(() => { if (window.top !== window.self) return;
  const ALLOWLISTED_HOSTS = new Set([
    "www.messenger.com",
    "messenger.com",
    "www.facebook.com",
    "web.facebook.com",
    "m.facebook.com",
    "accountscenter.facebook.com",
    "accountscenter.meta.com",
    "auth.meta.com",
    "www.meta.com",
  ]);
  const isAllowlistedHttpsOrigin =
    window.location.protocol === "https:" &&
    window.location.port === "" &&
    ALLOWLISTED_HOSTS.has(window.location.hostname.toLowerCase());
  if (!isAllowlistedHttpsOrigin) return;

  const PROFILE_ACCENT_CSS = __DUSKBOX_PROFILE_ACCENT_CSS__;
  const PROFILE_ACCENT_STYLE_ID = "duskbox-profile-accent-css";
  if (PROFILE_ACCENT_CSS) {
    const syncProfileAccent = () => {
      if (document.getElementById(PROFILE_ACCENT_STYLE_ID)) return;
      const target = document.head || document.documentElement;
      if (!target) return;
      const style = document.createElement("style");
      style.id = PROFILE_ACCENT_STYLE_ID;
      style.textContent = PROFILE_ACCENT_CSS;
      target.appendChild(style);
    };
    syncProfileAccent();
    document.addEventListener("DOMContentLoaded", syncProfileAccent, { once: true });
  }

  const MESSENGER_ORIGIN = "https://www.messenger.com";
  const FACEBOOK_ORIGINS = new Set([
    "https://www.facebook.com",
    "https://web.facebook.com",
  ]);
  const ALLOWED_ORIGINS = new Set([MESSENGER_ORIGIN, ...FACEBOOK_ORIGINS]);
  if (!ALLOWED_ORIGINS.has(window.location.origin)) return;

  const STYLE_ID = "duskbox-focus-css";
  const SPLIT_MARKER = "/* === DUSKBOX_FACEBOOK_FALLBACK_ONLY === */";
  const FULL_FOCUS_CSS = __DUSKBOX_FOCUS_CSS__;
  const MESSENGER_SCROLLBAR_CSS = FULL_FOCUS_CSS.split(SPLIT_MARKER)[0];
  let safeMode = false;

  const isFacebookMessagesRoute = () => {
    const path = window.location.pathname.toLowerCase();
    return path === "/messages" || path.startsWith("/messages/");
  };

  const getDesiredCss = () => {
    if (safeMode) return null;
    if (window.location.origin === MESSENGER_ORIGIN) {
      return MESSENGER_SCROLLBAR_CSS;
    }
    if (FACEBOOK_ORIGINS.has(window.location.origin) && isFacebookMessagesRoute()) {
      return FULL_FOCUS_CSS;
    }
    return null;
  };

  const syncFocusStyle = () => {
    const existing = document.getElementById(STYLE_ID);
    const desiredCss = getDesiredCss();

    if (!desiredCss) {
      if (existing) existing.remove();
      return;
    }

    if (existing) {
      if (existing.textContent !== desiredCss) {
        existing.textContent = desiredCss;
      }
      return;
    }

    const target = document.head || document.documentElement;
    if (!target) return;

    const style = document.createElement("style");
    style.id = STYLE_ID;
    style.textContent = desiredCss;
    target.appendChild(style);
  };

  // Expose Safe Mode toggle invoked only via Rust `webview.eval(...)`.
  Object.defineProperty(window, "__duskboxSetSafeMode", {
    value: (enabled) => {
      safeMode = Boolean(enabled);
      syncFocusStyle();
    },
    configurable: false,
    writable: false,
  });

  // Re-evaluate origin/route CSS on SPA history transitions without polling timers.
  const wrapHistoryMethod = (methodName) => {
    const original = history[methodName];
    if (typeof original !== "function") return;
    history[methodName] = function (...args) {
      const result = original.apply(this, args);
      syncFocusStyle();
      return result;
    };
  };

  wrapHistoryMethod("pushState");
  wrapHistoryMethod("replaceState");
  window.addEventListener("popstate", syncFocusStyle, { passive: true });
  document.addEventListener("DOMContentLoaded", syncFocusStyle, { once: true });

  // External anchor fallback for Windows WebView2 non-`_self` target clicks
  // on both messenger.com and facebook.com/messages.
  document.addEventListener(
    "click",
    (event) => {
      if (event.defaultPrevented) return;
      if (!(event.target instanceof Element)) return;

      const anchor = event.target.closest("a[href]");
      if (!anchor) return;

      const targetAttr = (anchor.getAttribute("target") || "").trim().toLowerCase();
      if (!targetAttr || targetAttr === "_self") return;

      let parsed;
      try {
        parsed = new URL(anchor.href, window.location.href);
      } catch {
        return;
      }

      if (parsed.protocol !== "https:" && parsed.protocol !== "http:") return;
      const isAllowlisted =
        parsed.protocol === "https:" &&
        parsed.port === "" &&
        ALLOWLISTED_HOSTS.has(parsed.hostname.toLowerCase());
      if (isAllowlisted) return;

      event.preventDefault();
      event.stopPropagation();
      window.location.assign(parsed.href);
    },
    true,
  );

  syncFocusStyle();
})();
