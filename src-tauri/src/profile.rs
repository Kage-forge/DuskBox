use std::path::{Path, PathBuf};

/// Window label for the primary DuskBox account (preserved from v0.1.0–v0.3.1).
pub const PRIMARY_WINDOW_LABEL: &str = "main";

/// Window label for the isolated secondary DuskBox account.
pub const SECONDARY_WINDOW_LABEL: &str = "secondary";

/// System tray icon ID for the primary DuskBox account.
pub const PRIMARY_TRAY_ID: &str = "duskbox-tray";

/// System tray icon ID for the secondary DuskBox account.
pub const SECONDARY_TRAY_ID: &str = "duskbox-tray-secondary";

/// Native window title for the primary account.
pub const PRIMARY_WINDOW_TITLE: &str = "DuskBox";

/// Native window title (and Windows taskbar label) for the secondary account.
pub const SECONDARY_WINDOW_TITLE: &str = "DuskBox [2]";

/// Window label prefix for managed Primary account call popup windows.
pub const PRIMARY_CALL_LABEL_PREFIX: &str = "call-primary-";

/// Window label prefix for managed Secondary account call popup windows.
pub const SECONDARY_CALL_LABEL_PREFIX: &str = "call-secondary-";

/// Native window title for Primary account call popup windows.
pub const PRIMARY_CALL_WINDOW_TITLE: &str = "DuskBox Call";

/// Native window title for Secondary account call popup windows.
pub const SECONDARY_CALL_WINDOW_TITLE: &str = "DuskBox [2] Call";

/// Maximum concurrent managed call popup windows permitted per profile (anti-DoS cap).
pub const MAX_CALL_WINDOWS_PER_PROFILE: usize = 2;

/// Leaf directory inside `%LOCALAPPDATA%\io.github.kageforge.duskbox\` preserved for Primary
/// so upgrades from v0.3.1 never log users out.
pub const PRIMARY_DATA_DIR_LEAF: &str = "webview2";

/// App directory name under `%LOCALAPPDATA%` for the isolated Secondary profile.
pub const SECONDARY_DATA_DIR_APP: &str = "DuskBox";

/// Leaf directory name under `%LOCALAPPDATA%\DuskBox\` for the isolated Secondary profile.
pub const SECONDARY_DATA_DIR_LEAF: &str = "profile-secondary";

/// Minimal CSS-only 3px Amber/Gold (`#F59E0B`) top accent strip injected strictly into the
/// Secondary webview so Account 2 is visually unmistakable without touching DOM structure
/// or pointer events.
pub const SECONDARY_TOP_ACCENT_CSS: &str = "\
html::before {\n\
  content: \"\" !important;\n\
  display: block !important;\n\
  position: fixed !important;\n\
  top: 0 !important;\n\
  left: 0 !important;\n\
  right: 0 !important;\n\
  width: 100% !important;\n\
  height: 3px !important;\n\
  background: #F59E0B !important;\n\
  pointer-events: none !important;\n\
  z-index: 2147483647 !important;\n\
}\n";

/// Identifies one of DuskBox's two isolated account profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfileId {
    Primary,
    Secondary,
}

impl ProfileId {
    /// Ordered list of all supported profiles, sized for lock-free `[T; 2]` indexing.
    pub const ALL: [Self; 2] = [Self::Primary, Self::Secondary];

    /// Zero-based array index (`0` for Primary, `1` for Secondary).
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Secondary => 1,
        }
    }

    /// Returns the Tauri window label for this profile.
    #[must_use]
    pub const fn window_label(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_WINDOW_LABEL,
            Self::Secondary => SECONDARY_WINDOW_LABEL,
        }
    }

    /// Returns the Tauri `TrayIconBuilder` ID for this profile.
    #[must_use]
    pub const fn tray_id(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_TRAY_ID,
            Self::Secondary => SECONDARY_TRAY_ID,
        }
    }

    /// Returns the native Windows titlebar string for this profile.
    #[must_use]
    pub const fn window_title(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_WINDOW_TITLE,
            Self::Secondary => SECONDARY_WINDOW_TITLE,
        }
    }

    /// Returns the managed call popup window label prefix for this profile.
    #[must_use]
    pub const fn call_label_prefix(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_CALL_LABEL_PREFIX,
            Self::Secondary => SECONDARY_CALL_LABEL_PREFIX,
        }
    }

    /// Returns the native Windows titlebar string for managed call popup windows of this profile.
    #[must_use]
    pub const fn call_window_title(self) -> &'static str {
        match self {
            Self::Primary => PRIMARY_CALL_WINDOW_TITLE,
            Self::Secondary => SECONDARY_CALL_WINDOW_TITLE,
        }
    }

    /// Formats a unique managed call popup window label (`call-primary-<seq>` / `call-secondary-<seq>`).
    #[must_use]
    pub fn format_call_window_label(self, seq: u64) -> String {
        format!("{}{seq}", self.call_label_prefix())
    }

    /// Resolves a managed call popup window label to its owning [`ProfileId`].
    ///
    /// Returns `None` for non-call labels (including `"main"`, `"secondary"`, and `"updater"`)
    /// or malformed suffixes that are not non-empty ASCII digits.
    #[must_use]
    pub fn call_owner_from_window_label(label: &str) -> Option<Self> {
        if let Some(seq) = label.strip_prefix(PRIMARY_CALL_LABEL_PREFIX)
            && !seq.is_empty()
            && seq.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(Self::Primary);
        }
        if let Some(seq) = label.strip_prefix(SECONDARY_CALL_LABEL_PREFIX)
            && !seq.is_empty()
            && seq.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(Self::Secondary);
        }
        None
    }

    /// Returns `true` if `label` identifies a DuskBox managed call popup window.
    #[must_use]
    pub fn is_call_window_label(label: &str) -> bool {
        Self::call_owner_from_window_label(label).is_some()
    }

    /// Returns `true` when this profile is [`ProfileId::Secondary`].
    #[must_use]
    pub const fn is_secondary(self) -> bool {
        matches!(self, Self::Secondary)
    }

    /// Resolves a Tauri window label to its owning [`ProfileId`], returning `None` for
    /// non-profile windows such as `"updater"`.
    #[must_use]
    pub fn from_window_label(label: &str) -> Option<Self> {
        match label {
            PRIMARY_WINDOW_LABEL => Some(Self::Primary),
            SECONDARY_WINDOW_LABEL => Some(Self::Secondary),
            _ => None,
        }
    }

    /// Resolves a Tauri tray icon ID to its owning [`ProfileId`].
    #[must_use]
    pub fn from_tray_id(tray_id: &str) -> Option<Self> {
        match tray_id {
            PRIMARY_TRAY_ID => Some(Self::Primary),
            SECONDARY_TRAY_ID => Some(Self::Secondary),
            _ => None,
        }
    }

    /// Resolves the WebView2 user data directory for this profile.
    ///
    /// - `Primary` keeps the exact v0.3.1 directory (`<app_local_data_dir>/webview2`) so
    ///   existing users upgrading to v0.4.0 are never logged out.
    /// - `Secondary` uses `%LOCALAPPDATA%\DuskBox\profile-secondary` (`<local_data_dir>/DuskBox/profile-secondary`)
    ///   so cookies, IndexedDB, and Messenger E2EE sessions never touch `Primary`.
    #[must_use]
    pub fn resolve_data_dir(self, app_local_data_dir: &Path, local_data_dir: &Path) -> PathBuf {
        match self {
            Self::Primary => primary_data_dir(app_local_data_dir),
            Self::Secondary => secondary_data_dir(local_data_dir),
        }
    }

    /// Resolves and validates the isolated WebView2 user data directory for this profile.
    ///
    /// Fails closed if either base directory is not absolute or if the resolved `Primary` and
    /// `Secondary` directories overlap, ensuring cookies, IndexedDB, and Messenger E2EE sessions
    /// remain strictly isolated and never fall back to a relative working directory.
    pub fn resolve_isolated_data_dir(
        self,
        app_local_data_dir: &Path,
        local_data_dir: &Path,
    ) -> Result<PathBuf, &'static str> {
        if !app_local_data_dir.is_absolute() || !local_data_dir.is_absolute() {
            return Err("WebView2 base data directories must be absolute");
        }
        let primary = primary_data_dir(app_local_data_dir);
        let secondary = secondary_data_dir(local_data_dir);
        if primary == secondary
            || primary.starts_with(&secondary)
            || secondary.starts_with(&primary)
        {
            return Err("Primary and Secondary WebView2 data directories must not overlap");
        }
        Ok(match self {
            Self::Primary => primary,
            Self::Secondary => secondary,
        })
    }

    /// Returns the optional CSS-only profile accent strip injected into the top-level webview.
    #[must_use]
    pub const fn top_accent_css(self) -> &'static str {
        match self {
            Self::Primary => "",
            Self::Secondary => SECONDARY_TOP_ACCENT_CSS,
        }
    }

    /// Formats the system tray hover tooltip for this profile and its current unread count.
    #[must_use]
    pub fn format_tray_tooltip(self, unread_count: u32) -> String {
        let base = self.window_title();
        match unread_count {
            0 => base.to_string(),
            1 => format!("{base} — 1 unread message"),
            count => format!("{base} — {count} unread messages"),
        }
    }
}

/// Computes Primary's exact legacy WebView2 user data directory (`<app_local_data_dir>/webview2`).
#[must_use]
pub fn primary_data_dir(app_local_data_dir: &Path) -> PathBuf {
    app_local_data_dir.join(PRIMARY_DATA_DIR_LEAF)
}

/// Computes Secondary's isolated WebView2 user data directory
/// (`<local_data_dir>/DuskBox/profile-secondary`, i.e., `%LOCALAPPDATA%\DuskBox\profile-secondary`).
#[must_use]
pub fn secondary_data_dir(local_data_dir: &Path) -> PathBuf {
    local_data_dir
        .join(SECONDARY_DATA_DIR_APP)
        .join(SECONDARY_DATA_DIR_LEAF)
}

/// Tracks active managed call popup window labels for a single profile and enforces
/// [`MAX_CALL_WINDOWS_PER_PROFILE`] to prevent popup-spam DoS.
#[derive(Debug, Default)]
pub struct CallWindowTracker {
    next_seq: u64,
    active_labels: Vec<String>,
}

impl CallWindowTracker {
    /// Drops any tracked labels whose underlying Tauri window is no longer live.
    pub fn retain_live<F>(&mut self, mut is_live: F)
    where
        F: FnMut(&str) -> bool,
    {
        self.active_labels.retain(|label| is_live(label));
    }

    /// Attempts to allocate the next unique call window label for `profile`, returning `None`
    /// if [`MAX_CALL_WINDOWS_PER_PROFILE`] concurrent call windows are already active.
    #[must_use]
    pub fn try_allocate(&mut self, profile: ProfileId) -> Option<String> {
        if self.active_labels.len() >= MAX_CALL_WINDOWS_PER_PROFILE {
            return None;
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let label = profile.format_call_window_label(self.next_seq);
        self.active_labels.push(label.clone());
        Some(label)
    }

    /// Releases a tracked call window label once its window is destroyed or fails to build.
    pub fn release(&mut self, label: &str) -> bool {
        let before = self.active_labels.len();
        self.active_labels.retain(|active| active != label);
        self.active_labels.len() != before
    }

    /// Returns a snapshot of currently tracked call window labels.
    #[must_use]
    pub fn active_labels(&self) -> Vec<String> {
        self.active_labels.clone()
    }

    /// Returns the number of currently active tracked call windows.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.active_labels.len()
    }

    /// Clears all active tracked labels (preserving `next_seq` so future labels remain unique).
    pub fn clear(&mut self) {
        self.active_labels.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_identifiers_and_mappings_are_unique_and_bijective() {
        assert_ne!(
            ProfileId::Primary.window_label(),
            ProfileId::Secondary.window_label()
        );
        assert_ne!(ProfileId::Primary.tray_id(), ProfileId::Secondary.tray_id());
        assert_ne!(
            ProfileId::Primary.window_title(),
            ProfileId::Secondary.window_title()
        );
        assert_ne!(ProfileId::Primary.index(), ProfileId::Secondary.index());

        assert_eq!(ProfileId::Primary.window_label(), "main");
        assert_eq!(ProfileId::Secondary.window_label(), "secondary");
        assert_eq!(ProfileId::Primary.window_title(), "DuskBox");
        assert_eq!(ProfileId::Secondary.window_title(), "DuskBox [2]");

        assert_eq!(
            ProfileId::from_window_label("main"),
            Some(ProfileId::Primary)
        );
        assert_eq!(
            ProfileId::from_window_label("secondary"),
            Some(ProfileId::Secondary)
        );
        assert_eq!(ProfileId::from_window_label("updater"), None);
        assert_eq!(ProfileId::from_window_label("unknown"), None);

        assert_eq!(
            ProfileId::from_tray_id(PRIMARY_TRAY_ID),
            Some(ProfileId::Primary)
        );
        assert_eq!(
            ProfileId::from_tray_id(SECONDARY_TRAY_ID),
            Some(ProfileId::Secondary)
        );
        assert_eq!(ProfileId::from_tray_id("other-tray"), None);
    }

    #[test]
    fn data_directories_preserve_primary_and_isolate_secondary() {
        let local_app_data = PathBuf::from(r"C:\Users\Alex\AppData\Local");
        let app_local_data = local_app_data.join("io.github.kageforge.duskbox");

        let primary = ProfileId::Primary.resolve_data_dir(&app_local_data, &local_app_data);
        let secondary = ProfileId::Secondary.resolve_data_dir(&app_local_data, &local_app_data);

        assert_eq!(
            primary,
            PathBuf::from(r"C:\Users\Alex\AppData\Local\io.github.kageforge.duskbox\webview2")
        );
        assert_eq!(
            secondary,
            PathBuf::from(r"C:\Users\Alex\AppData\Local\DuskBox\profile-secondary")
        );
        assert_ne!(primary, secondary);
        assert!(!secondary.starts_with(&primary));
        assert!(!primary.starts_with(&secondary));

        assert_eq!(
            ProfileId::Primary.resolve_isolated_data_dir(&app_local_data, &local_app_data),
            Ok(primary)
        );
        assert_eq!(
            ProfileId::Secondary.resolve_isolated_data_dir(&app_local_data, &local_app_data),
            Ok(secondary)
        );
    }

    #[test]
    fn isolated_data_dir_validation_rejects_relative_and_overlapping_paths() {
        let local_app_data = PathBuf::from(r"C:\Users\Alex\AppData\Local");
        let relative = PathBuf::from("relative");

        assert!(
            ProfileId::Primary
                .resolve_isolated_data_dir(&relative, &local_app_data)
                .is_err()
        );
        assert!(
            ProfileId::Secondary
                .resolve_isolated_data_dir(&local_app_data, &relative)
                .is_err()
        );

        // Misconfigured app_local_data_dir nested inside Secondary's isolated profile must fail closed.
        let overlapping_app_dir = local_app_data.join("DuskBox").join("profile-secondary");
        assert!(
            ProfileId::Secondary
                .resolve_isolated_data_dir(&overlapping_app_dir, &local_app_data)
                .is_err()
        );
        assert!(
            ProfileId::Primary
                .resolve_isolated_data_dir(&overlapping_app_dir, &local_app_data)
                .is_err()
        );
    }

    #[test]
    fn top_accent_css_is_strictly_scoped_to_secondary() {
        assert!(ProfileId::Primary.top_accent_css().is_empty());

        let css = ProfileId::Secondary.top_accent_css();
        assert!(css.contains("#F59E0B"));
        assert!(css.contains("height: 3px"));
        assert!(css.contains("position: fixed"));
        assert!(css.contains("top: 0"));
        assert!(css.contains("pointer-events: none"));
        assert!(css.contains("z-index:"));
    }

    #[test]
    fn tray_tooltips_format_independent_unread_counts_per_profile() {
        assert_eq!(ProfileId::Primary.format_tray_tooltip(0), "DuskBox");
        assert_eq!(
            ProfileId::Primary.format_tray_tooltip(1),
            "DuskBox — 1 unread message"
        );
        assert_eq!(
            ProfileId::Primary.format_tray_tooltip(5),
            "DuskBox — 5 unread messages"
        );

        assert_eq!(ProfileId::Secondary.format_tray_tooltip(0), "DuskBox [2]");
        assert_eq!(
            ProfileId::Secondary.format_tray_tooltip(1),
            "DuskBox [2] — 1 unread message"
        );
        assert_eq!(
            ProfileId::Secondary.format_tray_tooltip(12),
            "DuskBox [2] — 12 unread messages"
        );
    }

    #[test]
    fn call_window_labels_titles_and_per_profile_cap_stay_isolated() {
        assert_eq!(ProfileId::Primary.call_window_title(), "DuskBox Call");
        assert_eq!(ProfileId::Secondary.call_window_title(), "DuskBox [2] Call");
        assert_eq!(ProfileId::Primary.call_label_prefix(), "call-primary-");
        assert_eq!(ProfileId::Secondary.call_label_prefix(), "call-secondary-");

        assert_eq!(
            ProfileId::call_owner_from_window_label("call-primary-1"),
            Some(ProfileId::Primary)
        );
        assert_eq!(
            ProfileId::call_owner_from_window_label("call-secondary-42"),
            Some(ProfileId::Secondary)
        );
        assert!(ProfileId::is_call_window_label("call-primary-1"));
        assert!(ProfileId::is_call_window_label("call-secondary-42"));

        // Non-call and malformed labels must return None, and call labels never alias main/secondary.
        for non_call in [
            "main",
            "secondary",
            "updater",
            "call-primary-",
            "call-secondary-",
            "call-primary-abc",
            "call-secondary-1a",
            "call-other-1",
            "xcall-primary-1",
        ] {
            assert_eq!(
                ProfileId::call_owner_from_window_label(non_call),
                None,
                "expected None for non-call label {non_call:?}"
            );
            assert!(!ProfileId::is_call_window_label(non_call));
        }
        assert_eq!(ProfileId::from_window_label("call-primary-1"), None);
        assert_eq!(ProfileId::from_window_label("call-secondary-1"), None);

        // Enforce MAX_CALL_WINDOWS_PER_PROFILE = 2 independently per profile.
        let mut primary_tracker = CallWindowTracker::default();
        let mut secondary_tracker = CallWindowTracker::default();

        let p1 = primary_tracker.try_allocate(ProfileId::Primary);
        let p2 = primary_tracker.try_allocate(ProfileId::Primary);
        assert_eq!(p1.as_deref(), Some("call-primary-1"));
        assert_eq!(p2.as_deref(), Some("call-primary-2"));
        assert_eq!(primary_tracker.active_count(), MAX_CALL_WINDOWS_PER_PROFILE);
        assert_eq!(
            primary_tracker.try_allocate(ProfileId::Primary),
            None,
            "third concurrent Primary call window must be capped"
        );

        // Secondary's cap is completely independent of Primary's.
        let s1 = secondary_tracker.try_allocate(ProfileId::Secondary);
        assert_eq!(s1.as_deref(), Some("call-secondary-1"));
        assert_eq!(secondary_tracker.active_count(), 1);

        // Releasing one Primary call window allows allocating a fresh sequence number.
        assert!(primary_tracker.release("call-primary-1"));
        assert!(!primary_tracker.release("call-primary-1"));
        let p3 = primary_tracker.try_allocate(ProfileId::Primary);
        assert_eq!(p3.as_deref(), Some("call-primary-3"));
        assert_eq!(primary_tracker.try_allocate(ProfileId::Primary), None);

        // Stale window reconciliation frees slots if a window vanished without a release callback.
        primary_tracker.retain_live(|label| label == "call-primary-3");
        assert_eq!(primary_tracker.active_labels(), vec!["call-primary-3"]);
        assert_eq!(
            primary_tracker.try_allocate(ProfileId::Primary).as_deref(),
            Some("call-primary-4")
        );
    }

    #[test]
    fn call_window_tracker_clear_and_idempotent_release_preserve_monotonic_sequence() {
        let mut tracker = CallWindowTracker::default();

        // Simulate two active windows, then failed build / repeated Destroyed release idempotency.
        let first = tracker
            .try_allocate(ProfileId::Secondary)
            .unwrap_or_else(|| panic!("first slot must allocate"));
        let second = tracker
            .try_allocate(ProfileId::Secondary)
            .unwrap_or_else(|| panic!("second slot must allocate"));
        assert_eq!(first, "call-secondary-1");
        assert_eq!(second, "call-secondary-2");
        assert_eq!(tracker.try_allocate(ProfileId::Secondary), None);

        // Releasing a label twice must return true once and false on duplicate release without
        // disturbing the remaining active slot.
        assert!(tracker.release(&first));
        assert!(!tracker.release(&first));
        assert_eq!(tracker.active_count(), 1);
        assert_eq!(tracker.active_labels(), vec!["call-secondary-2"]);

        // Clearing (e.g. Second Account disable, Quit, or updater cleanup) frees all slots while
        // preserving `next_seq` so newly created windows never collide with a still-closing label.
        tracker.clear();
        assert_eq!(tracker.active_count(), 0);
        assert!(tracker.active_labels().is_empty());
        assert!(!tracker.release(&second));

        let next = tracker
            .try_allocate(ProfileId::Secondary)
            .unwrap_or_else(|| panic!("slot after clear must allocate"));
        assert_eq!(next, "call-secondary-3");
    }
}
