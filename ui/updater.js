(() => {
  "use strict";

  const UPDATER_EVENT = "duskbox://updater-state";
  const UPDATER_WINDOW_LABEL = "updater";

  const panels = {
    checking: document.getElementById("panel-checking"),
    up_to_date: document.getElementById("panel-up-to-date"),
    error: document.getElementById("panel-error"),
    available: document.getElementById("panel-available"),
    downloading: document.getElementById("panel-downloading"),
    installing: document.getElementById("panel-installing"),
  };

  const versionBadge = document.getElementById("version-badge");
  const upToDateDetail = document.getElementById("up-to-date-detail");
  const errorMessage = document.getElementById("error-message");
  const availableHeading = document.getElementById("available-heading");
  const releaseNotes = document.getElementById("release-notes");
  const downloadPercent = document.getElementById("download-percent");
  const downloadProgress = document.getElementById("download-progress");
  const downloadBytes = document.getElementById("download-bytes");
  const downloadSpeed = document.getElementById("download-speed");
  const btnSecondary = document.getElementById("btn-secondary");
  const btnPrimary = document.getElementById("btn-primary");

  let currentKind = "checking";
  let lastFocusedKind = null;
  let isActionPending = false;
  let listenerEventId = null;
  let listenerHandlerId = null;

  function getInternals() {
    return window.__TAURI_INTERNALS__ || null;
  }

  async function invokeCommand(command, args) {
    const internals = getInternals();
    if (!internals || typeof internals.invoke !== "function") {
      throw new Error("Tauri IPC bridge unavailable");
    }
    return internals.invoke(command, args || {});
  }

  function showOnlyPanel(kind) {
    for (const [key, element] of Object.entries(panels)) {
      if (element) {
        element.hidden = key !== kind;
      }
    }
  }

  function configureButtons({
    secondaryText,
    secondaryHidden = false,
    secondaryDisabled = false,
    primaryText = "",
    primaryHidden = true,
    primaryDisabled = false,
  }) {
    btnSecondary.textContent = secondaryText;
    btnSecondary.hidden = secondaryHidden;
    btnSecondary.disabled = secondaryDisabled;

    btnPrimary.textContent = primaryText;
    btnPrimary.hidden = primaryHidden;
    btnPrimary.disabled = primaryDisabled;
  }

  function focusDefaultActionForState(kind) {
    // Only auto-focus settled actionable states; avoid focusing "Cancel" or "Hide" during
    // transient states so a quick double-Enter cannot dismiss an active check or download.
    if (kind === lastFocusedKind) {
      return;
    }
    lastFocusedKind = kind;

    if (kind === "available" || kind === "error") {
      if (!btnPrimary.hidden && !btnPrimary.disabled) {
        btnPrimary.focus({ preventScroll: true });
      } else if (!btnSecondary.hidden && !btnSecondary.disabled) {
        btnSecondary.focus({ preventScroll: true });
      }
    } else if (kind === "up_to_date") {
      if (!btnSecondary.hidden && !btnSecondary.disabled) {
        btnSecondary.focus({ preventScroll: true });
      }
    }
  }

  function renderState(state) {
    if (!state || typeof state.kind !== "string") {
      return;
    }

    currentKind = state.kind;

    switch (state.kind) {
      case "checking": {
        isActionPending = false;
        showOnlyPanel("checking");
        versionBadge.textContent = state.current_version || "";
        versionBadge.dataset.highlight = "false";
        configureButtons({
          secondaryText: "Cancel",
          secondaryHidden: false,
          primaryHidden: true,
        });
        break;
      }

      case "up_to_date": {
        isActionPending = false;
        showOnlyPanel("up_to_date");
        const ver = state.current_version || "";
        versionBadge.textContent = ver;
        versionBadge.dataset.highlight = "false";
        upToDateDetail.textContent = ver
          ? `DuskBox ${ver} is up to date.`
          : "DuskBox is up to date.";
        configureButtons({
          secondaryText: "Close",
          secondaryHidden: false,
          primaryHidden: true,
        });
        break;
      }

      case "error": {
        isActionPending = false;
        showOnlyPanel("error");
        versionBadge.textContent = state.current_version || "";
        versionBadge.dataset.highlight = "false";
        errorMessage.textContent =
          state.message || "Couldn't reach the update server. Please try again.";
        configureButtons({
          secondaryText: "Close",
          secondaryHidden: false,
          primaryText: "Retry",
          primaryHidden: !state.can_retry,
          primaryDisabled: false,
        });
        break;
      }

      case "available": {
        isActionPending = false;
        showOnlyPanel("available");
        versionBadge.textContent = state.version_transition || state.new_version || "";
        versionBadge.dataset.highlight = "true";
        availableHeading.textContent = state.new_version
          ? `DuskBox ${state.new_version} is available`
          : "Update available";
        releaseNotes.textContent = state.notes || "Bug fixes and improvements.";
        configureButtons({
          secondaryText: "Later",
          secondaryHidden: false,
          primaryText: "Download & Install",
          primaryHidden: false,
          primaryDisabled: false,
        });
        break;
      }

      case "downloading": {
        isActionPending = true;
        showOnlyPanel("downloading");
        versionBadge.textContent = state.version_transition || state.new_version || "";
        versionBadge.dataset.highlight = "true";

        if (typeof state.percent === "number") {
          const clamped = Math.max(0, Math.min(100, Math.round(state.percent)));
          downloadProgress.value = clamped;
          downloadPercent.textContent = `${clamped}%`;
        } else {
          downloadProgress.removeAttribute("value");
          downloadPercent.textContent = "";
        }

        downloadBytes.textContent = state.progress_label || "0.00 MB downloaded";
        downloadSpeed.textContent = state.speed_label || "Starting...";
        configureButtons({
          secondaryText: "Hide",
          secondaryHidden: false,
          secondaryDisabled: false,
          primaryText: "Downloading...",
          primaryHidden: false,
          primaryDisabled: true,
        });
        break;
      }

      case "installing": {
        isActionPending = true;
        showOnlyPanel("installing");
        versionBadge.textContent = state.version_transition || state.new_version || "";
        versionBadge.dataset.highlight = "true";
        configureButtons({
          secondaryText: "Close",
          secondaryHidden: true,
          primaryText: "Installing...",
          primaryHidden: false,
          primaryDisabled: true,
        });
        break;
      }

      default:
        break;
    }

    focusDefaultActionForState(state.kind);
  }

  async function closeModal() {
    if (currentKind === "installing") {
      return;
    }
    try {
      await invokeCommand("updater_close");
    } catch (_err) {
      window.close();
    }
  }

  async function handlePrimaryAction() {
    if (isActionPending) {
      return;
    }

    if (currentKind === "available") {
      isActionPending = true;
      btnPrimary.disabled = true;
      btnPrimary.textContent = "Starting...";
      try {
        await invokeCommand("updater_download_and_install");
      } catch (_err) {
        isActionPending = false;
        btnPrimary.disabled = false;
        btnPrimary.textContent = "Download & Install";
      }
      return;
    }

    if (currentKind === "error") {
      isActionPending = true;
      btnPrimary.disabled = true;
      btnPrimary.textContent = "Checking...";
      try {
        await invokeCommand("updater_check_now");
      } catch (_err) {
        isActionPending = false;
        btnPrimary.disabled = false;
        btnPrimary.textContent = "Retry";
      }
    }
  }

  btnSecondary.addEventListener("click", () => {
    void closeModal();
  });

  btnPrimary.addEventListener("click", () => {
    void handlePrimaryAction();
  });

  window.addEventListener("keydown", (event) => {
    if (event.repeat) {
      return;
    }

    if (event.key === "Escape" && currentKind !== "installing") {
      event.preventDefault();
      void closeModal();
      return;
    }

    if (
      event.key === "Enter" &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.shiftKey
    ) {
      // Let native <button> activation handle Enter when a button already holds focus.
      if (event.target instanceof HTMLButtonElement) {
        return;
      }

      if (!btnPrimary.hidden && !btnPrimary.disabled) {
        event.preventDefault();
        void handlePrimaryAction();
      } else if (
        !btnSecondary.hidden &&
        !btnSecondary.disabled &&
        (currentKind === "up_to_date" || currentKind === "error")
      ) {
        event.preventDefault();
        void closeModal();
      }
    }
  });

  async function bootstrap() {
    const internals = getInternals();
    if (
      internals &&
      typeof internals.invoke === "function" &&
      typeof internals.transformCallback === "function"
    ) {
      try {
        const handlerId = internals.transformCallback((event) => {
          if (event && event.payload) {
            renderState(event.payload);
          }
        });
        listenerHandlerId = handlerId;
        listenerEventId = await internals.invoke("plugin:event|listen", {
          event: UPDATER_EVENT,
          target: { kind: "WebviewWindow", label: UPDATER_WINDOW_LABEL },
          handler: handlerId,
        });
      } catch (err) {
        console.error("DuskBox updater: failed to register event listener", err);
      }
    }

    try {
      const initialState = await invokeCommand("updater_get_state");
      renderState(initialState);
    } catch (err) {
      console.error("DuskBox updater: failed to read initial state", err);
      renderState({
        kind: "error",
        current_version: "",
        message: "Unable to communicate with the DuskBox updater service.",
        can_retry: false,
      });
    }
  }

  window.addEventListener("beforeunload", () => {
    const internals = getInternals();
    if (listenerEventId !== null && internals && typeof internals.invoke === "function") {
      void internals
        .invoke("plugin:event|unlisten", {
          event: UPDATER_EVENT,
          eventId: listenerEventId,
        })
        .catch(() => {});
    }
    if (
      listenerHandlerId !== null &&
      internals &&
      typeof internals.unregisterCallback === "function"
    ) {
      internals.unregisterCallback(listenerHandlerId);
    }
  });

  void bootstrap();
})();
