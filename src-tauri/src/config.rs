use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::profile::ProfileId;

/// Local JSON preference filename stored inside `%LOCALAPPDATA%\io.github.kageforge.duskbox\`.
pub const CONFIG_FILE_NAME: &str = "config.json";

/// Upper bound on `config.json` read size to prevent unbounded memory allocation on corrupt files.
pub const MAX_CONFIG_BYTES: u64 = 16 * 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

const fn default_bubble_snap_to_edge() -> bool {
    true
}

/// Per-profile persisted preferences (floating bubble and call media permissions).
///
/// Defaults to `bubble_enabled = false` (opt-in, zero RAM when OFF), `bubble_position = None`
/// (places first-run bubbles in non-overlapping right-edge slots), `allow_microphone = false`,
/// and `allow_camera = false` (privacy-first opt-in for calls).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProfileBubbleConfig {
    #[serde(default)]
    pub bubble_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bubble_position: Option<(i32, i32)>,
    #[serde(default)]
    pub allow_microphone: bool,
    #[serde(default)]
    pub allow_camera: bool,
}

/// Persisted DuskBox local preferences.
///
/// Defaults to `secondary_enabled = false`, per-profile `bubble_enabled = false`, and
/// `bubble_snap_to_edge = true` so upgrades from v0.4.0 incur zero idle overhead while
/// preserving backward compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub secondary_enabled: bool,
    #[serde(default = "default_bubble_snap_to_edge")]
    pub bubble_snap_to_edge: bool,
    #[serde(default)]
    pub primary: ProfileBubbleConfig,
    #[serde(default)]
    pub secondary: ProfileBubbleConfig,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            secondary_enabled: false,
            bubble_snap_to_edge: default_bubble_snap_to_edge(),
            primary: ProfileBubbleConfig::default(),
            secondary: ProfileBubbleConfig::default(),
        }
    }
}

impl AppConfig {
    /// Returns the persisted floating bubble settings for `profile`.
    #[must_use]
    pub const fn profile_bubble(&self, profile: ProfileId) -> &ProfileBubbleConfig {
        match profile {
            ProfileId::Primary => &self.primary,
            ProfileId::Secondary => &self.secondary,
        }
    }

    /// Returns a mutable reference to the persisted floating bubble settings for `profile`.
    pub const fn profile_bubble_mut(&mut self, profile: ProfileId) -> &mut ProfileBubbleConfig {
        match profile {
            ProfileId::Primary => &mut self.primary,
            ProfileId::Secondary => &mut self.secondary,
        }
    }

    /// Returns whether the floating bubble is enabled for `profile`.
    #[must_use]
    pub const fn bubble_enabled(&self, profile: ProfileId) -> bool {
        self.profile_bubble(profile).bubble_enabled
    }

    /// Updates whether the floating bubble is enabled for `profile` without wiping its saved position.
    pub const fn set_bubble_enabled(&mut self, profile: ProfileId, enabled: bool) {
        self.profile_bubble_mut(profile).bubble_enabled = enabled;
    }

    /// Returns the saved physical screen coordinates for `profile`'s bubble, if any.
    #[must_use]
    pub const fn bubble_position(&self, profile: ProfileId) -> Option<(i32, i32)> {
        self.profile_bubble(profile).bubble_position
    }

    /// Saves physical screen coordinates for `profile`'s bubble.
    pub const fn set_bubble_position(&mut self, profile: ProfileId, pos: Option<(i32, i32)>) {
        self.profile_bubble_mut(profile).bubble_position = pos;
    }

    /// Returns whether microphone access is allowed for `profile` on allowlisted Meta origins.
    #[must_use]
    pub const fn allow_microphone(&self, profile: ProfileId) -> bool {
        self.profile_bubble(profile).allow_microphone
    }

    /// Updates whether microphone access is allowed for `profile`.
    pub const fn set_allow_microphone(&mut self, profile: ProfileId, allowed: bool) {
        self.profile_bubble_mut(profile).allow_microphone = allowed;
    }

    /// Returns whether camera access is allowed for `profile` on allowlisted Meta origins.
    #[must_use]
    pub const fn allow_camera(&self, profile: ProfileId) -> bool {
        self.profile_bubble(profile).allow_camera
    }

    /// Updates whether camera access is allowed for `profile`.
    pub const fn set_allow_camera(&mut self, profile: ProfileId, allowed: bool) {
        self.profile_bubble_mut(profile).allow_camera = allowed;
    }
}

/// Resolves the local configuration file path inside `app_local_data_dir`.
#[must_use]
pub fn config_file_path(app_local_data_dir: &Path) -> PathBuf {
    app_local_data_dir.join(CONFIG_FILE_NAME)
}

/// Parses an [`AppConfig`] JSON object payload, rejecting non-object roots (such as JSON arrays)
/// and applying safe defaults for missing optional fields.
pub fn parse_config(raw: &str) -> Result<AppConfig, serde_json::Error> {
    let map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(raw)?;
    serde_json::from_value(serde_json::Value::Object(map))
}

/// Serializes an [`AppConfig`] to pretty-printed JSON with a trailing newline.
pub fn serialize_config(config: &AppConfig) -> Result<String, serde_json::Error> {
    let mut json = serde_json::to_string_pretty(config)?;
    json.push('\n');
    Ok(json)
}

/// Loads [`AppConfig`] from `path`, falling back cleanly to [`AppConfig::default`] when
/// the file does not exist, exceeds [`MAX_CONFIG_BYTES`], or cannot be parsed.
#[must_use]
pub fn load_config_from_path(path: &Path) -> AppConfig {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return AppConfig::default(),
        Err(err) => {
            eprintln!(
                "DuskBox: failed to open config at {} (using defaults): {err}",
                path.display()
            );
            return AppConfig::default();
        }
    };

    let mut raw_bytes = Vec::new();
    if let Err(err) = file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut raw_bytes) {
        eprintln!(
            "DuskBox: failed to read config at {} (using defaults): {err}",
            path.display()
        );
        return AppConfig::default();
    }

    if raw_bytes.len() as u64 > MAX_CONFIG_BYTES {
        eprintln!(
            "DuskBox: config at {} exceeds {} bytes (using defaults)",
            path.display(),
            MAX_CONFIG_BYTES
        );
        return AppConfig::default();
    }

    let raw = match String::from_utf8(raw_bytes) {
        Ok(raw) => raw,
        Err(err) => {
            eprintln!(
                "DuskBox: non-UTF-8 config at {} (using defaults): {err}",
                path.display()
            );
            return AppConfig::default();
        }
    };

    match parse_config(&raw) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!(
                "DuskBox: invalid config at {} (using defaults): {err}",
                path.display()
            );
            AppConfig::default()
        }
    }
}

/// Atomically persists [`AppConfig`] to `path` by writing an exclusively created sibling temp
/// file in the same directory, syncing it to disk, and renaming it into place.
pub fn save_config_to_path(path: &Path, config: &AppConfig) -> Result<(), String> {
    if path.file_name().is_none() {
        return Err("config path must include a file name".to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "config path must have a parent directory".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|err| format!("failed to create config directory: {err}"))?;

    let payload =
        serialize_config(config).map_err(|err| format!("failed to serialize config: {err}"))?;

    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp_name = format!("{CONFIG_FILE_NAME}.tmp.{pid}.{seq}");
    let tmp_path = parent.join(tmp_name);

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| format!("failed to create temporary config file: {err}"))?;

    let write_result = (|| -> std::io::Result<()> {
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to write temporary config file: {err}"));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to finalize config file: {err}"));
    }

    Ok(())
}

/// Loads DuskBox's persisted local config via Tauri's `app_local_data_dir`.
#[must_use]
pub fn load_app_config(app: &AppHandle) -> AppConfig {
    match app.path().app_local_data_dir() {
        Ok(dir) => load_config_from_path(&config_file_path(&dir)),
        Err(err) => {
            eprintln!("DuskBox: app_local_data_dir unavailable when loading config: {err}");
            AppConfig::default()
        }
    }
}

/// Persists DuskBox's local config via Tauri's `app_local_data_dir`.
pub fn save_app_config(app: &AppHandle, config: &AppConfig) -> Result<(), String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .map_err(|err| format!("app_local_data_dir unavailable: {err}"))?;
    save_config_to_path(&config_file_path(&dir), config)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_dir(name: &str) -> PathBuf {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "duskbox_cfg_test_{}_{}_{}",
            name,
            std::process::id(),
            seq
        ))
    }

    #[test]
    fn default_config_disables_secondary_and_bubbles_with_snap_enabled() {
        let cfg = AppConfig::default();
        assert!(!cfg.secondary_enabled);
        assert!(cfg.bubble_snap_to_edge);
        assert!(!cfg.bubble_enabled(ProfileId::Primary));
        assert!(!cfg.bubble_enabled(ProfileId::Secondary));
        assert_eq!(cfg.bubble_position(ProfileId::Primary), None);
        assert_eq!(cfg.bubble_position(ProfileId::Secondary), None);

        // Empty JSON object or unknown extra fields deserialize safely to defaults.
        assert_eq!(
            parse_config("{}").unwrap_or_else(|err| panic!("empty object must parse: {err}")),
            AppConfig::default()
        );
        assert_eq!(
            parse_config(r#"{"future_flag": true}"#)
                .unwrap_or_else(|err| panic!("forward-compatible JSON must parse: {err}")),
            AppConfig::default()
        );
    }

    #[test]
    fn v040_config_migrates_cleanly_with_v050_bubble_defaults() {
        let migrated_on = parse_config(r#"{"secondary_enabled": true}"#)
            .unwrap_or_else(|err| panic!("v0.4.0 config must migrate cleanly: {err}"));
        assert!(migrated_on.secondary_enabled);
        assert!(migrated_on.bubble_snap_to_edge);
        assert!(!migrated_on.bubble_enabled(ProfileId::Primary));
        assert!(!migrated_on.bubble_enabled(ProfileId::Secondary));
        assert_eq!(migrated_on.bubble_position(ProfileId::Primary), None);
        assert_eq!(migrated_on.bubble_position(ProfileId::Secondary), None);

        let migrated_off = parse_config(r#"{"secondary_enabled": false}"#)
            .unwrap_or_else(|err| panic!("v0.4.0 config must migrate cleanly: {err}"));
        assert_eq!(migrated_off, AppConfig::default());

        // Partial v0.5.0 config (only primary bubble enabled) preserves defaults for other fields.
        let partial = parse_config(r#"{"primary": {"bubble_enabled": true}}"#)
            .unwrap_or_else(|err| panic!("partial v0.5.0 config must parse: {err}"));
        assert!(!partial.secondary_enabled);
        assert!(partial.bubble_snap_to_edge);
        assert!(partial.bubble_enabled(ProfileId::Primary));
        assert!(!partial.bubble_enabled(ProfileId::Secondary));
        assert_eq!(partial.bubble_position(ProfileId::Primary), None);
    }

    #[test]
    fn config_round_trips_bubble_settings_including_negative_multimonitor_coords() {
        let dir = unique_test_dir("roundtrip");
        let path = config_file_path(&dir);

        // Missing file loads cleanly as default.
        assert_eq!(load_config_from_path(&path), AppConfig::default());

        let mut custom = AppConfig {
            secondary_enabled: true,
            bubble_snap_to_edge: false,
            primary: ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: Some((-1850, 240)),
                allow_microphone: true,
                allow_camera: false,
            },
            secondary: ProfileBubbleConfig {
                bubble_enabled: true,
                bubble_position: Some((1840, 432)),
                allow_microphone: false,
                allow_camera: true,
            },
        };
        save_config_to_path(&path, &custom)
            .unwrap_or_else(|err| panic!("initial config save must succeed: {err}"));
        assert_eq!(load_config_from_path(&path), custom);

        // Disabling Secondary (or hiding its bubble) preserves its saved position when updated properly.
        custom.secondary_enabled = false;
        custom.set_bubble_enabled(ProfileId::Primary, false);
        save_config_to_path(&path, &custom)
            .unwrap_or_else(|err| panic!("overwrite config save must succeed: {err}"));
        let reloaded = load_config_from_path(&path);
        assert_eq!(reloaded, custom);
        assert_eq!(
            reloaded.bubble_position(ProfileId::Primary),
            Some((-1850, 240))
        );
        assert_eq!(
            reloaded.bubble_position(ProfileId::Secondary),
            Some((1840, 432))
        );

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap_or_else(|err| panic!("test dir must be readable: {err}"))
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "no temp files should remain");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_config_falls_back_to_safe_default() {
        let dir = unique_test_dir("corrupt");
        let path = config_file_path(&dir);
        fs::create_dir_all(&dir)
            .unwrap_or_else(|err| panic!("test dir creation must succeed: {err}"));
        fs::write(&path, "{not valid json!!!")
            .unwrap_or_else(|err| panic!("corrupt fixture write must succeed: {err}"));

        assert_eq!(load_config_from_path(&path), AppConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_or_type_confused_config_fails_closed_to_default() {
        for invalid in [
            r#"{"secondary_enabled": "true"}"#,
            r#"{"secondary_enabled": 1}"#,
            r#"{"secondary_enabled": null}"#,
            r#"{"bubble_snap_to_edge": "false"}"#,
            r#"{"primary": {"bubble_enabled": "yes"}}"#,
            r#"{"secondary": {"bubble_position": [100]}}"#,
            r#"{"secondary": {"bubble_position": ["x", "y"]}}"#,
            "[]",
            "[true]",
            "true",
            "",
        ] {
            assert!(
                parse_config(invalid).is_err(),
                "type-confused or invalid JSON must fail parsing: {invalid:?}"
            );
        }

        let dir = unique_test_dir("oversized");
        let path = config_file_path(&dir);
        fs::create_dir_all(&dir)
            .unwrap_or_else(|err| panic!("test dir creation must succeed: {err}"));

        // Even valid JSON exceeding MAX_CONFIG_BYTES must fail closed to default.
        let padding = " ".repeat(MAX_CONFIG_BYTES as usize);
        let oversized = format!(r#"{{"secondary_enabled": true}}{padding}"#);
        fs::write(&path, oversized)
            .unwrap_or_else(|err| panic!("oversized fixture write must succeed: {err}"));
        assert_eq!(load_config_from_path(&path), AppConfig::default());

        // Non-UTF-8 bytes must also fail closed to default.
        fs::write(&path, [0xff, 0xfe, 0x00, 0x01])
            .unwrap_or_else(|err| panic!("binary fixture write must succeed: {err}"));
        assert_eq!(load_config_from_path(&path), AppConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_secondary_toggles_persist_config_without_touching_secondary_profile_data() {
        let local_app_data = unique_test_dir("toggle_preserves_profile");
        let app_local_data = local_app_data.join("io.github.kageforge.duskbox");
        let config_path = config_file_path(&app_local_data);

        // Simulate saved Account 2 WebView2 cookies, E2EE IndexedDB, and Unicode files.
        let secondary_dir = crate::profile::secondary_data_dir(&local_app_data);
        let cookies_dir = secondary_dir.join("EBWebView").join("Default");
        let e2ee_dir = cookies_dir.join("IndexedDB").join("日本語_session");
        fs::create_dir_all(&e2ee_dir)
            .unwrap_or_else(|err| panic!("secondary fixture dirs must be created: {err}"));

        let cookies_file = cookies_dir.join("Cookies");
        let e2ee_file = e2ee_dir.join("e2ee-key.bin");
        let cookies_payload = b"sqlite-mock-secondary-session-cookie-v1";
        let e2ee_payload = [0xde, 0xad, 0xbe, 0xef, 0x04, 0x00];
        fs::write(&cookies_file, cookies_payload)
            .unwrap_or_else(|err| panic!("cookies fixture write must succeed: {err}"));
        fs::write(&e2ee_file, e2ee_payload)
            .unwrap_or_else(|err| panic!("e2ee fixture write must succeed: {err}"));

        // Repeatedly enable and disable Second Account across 10 full cycles while keeping saved bubble coords.
        for cycle in 0..10 {
            let enabled = cycle % 2 == 0;
            let cfg = AppConfig {
                secondary_enabled: enabled,
                secondary: ProfileBubbleConfig {
                    bubble_enabled: true,
                    bubble_position: Some((1840, 432)),
                    ..ProfileBubbleConfig::default()
                },
                ..AppConfig::default()
            };
            save_config_to_path(&config_path, &cfg).unwrap_or_else(|err| {
                panic!("cycle {cycle} save (enabled={enabled}) must succeed: {err}")
            });
            assert_eq!(load_config_from_path(&config_path), cfg);

            // Saved Account 2 login data must remain byte-for-byte intact after every toggle.
            assert_eq!(
                fs::read(&cookies_file)
                    .unwrap_or_else(|err| panic!("cookies file must remain readable: {err}")),
                cookies_payload
            );
            assert_eq!(
                fs::read(&e2ee_file)
                    .unwrap_or_else(|err| panic!("e2ee file must remain readable: {err}")),
                e2ee_payload
            );
        }

        // No stray temporary files may remain in the config directory after rapid overwrites.
        let leftovers: Vec<_> = fs::read_dir(&app_local_data)
            .unwrap_or_else(|err| panic!("config dir must be readable: {err}"))
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "repeated toggles must leave zero stray temp files"
        );

        let _ = fs::remove_dir_all(&local_app_data);
    }

    #[test]
    fn save_config_handles_unicode_spaces_paths_and_rejects_missing_filename() {
        let dir = unique_test_dir("unicode path").join("Jöhn Doe 日本語");
        let path = config_file_path(&dir);

        let enabled = AppConfig {
            secondary_enabled: true,
            ..AppConfig::default()
        };
        save_config_to_path(&path, &enabled)
            .unwrap_or_else(|err| panic!("Unicode path with spaces must save cleanly: {err}"));
        assert_eq!(load_config_from_path(&path), enabled);

        // Paths without a file name (e.g. root or empty path) must fail closed without panicking.
        assert!(save_config_to_path(Path::new(""), &enabled).is_err());
        assert!(save_config_to_path(Path::new(r"C:\"), &enabled).is_err());

        let _ = fs::remove_dir_all(dir.parent().unwrap_or(&dir));
    }

    #[test]
    fn v040_config_file_on_disk_migrates_with_bubble_defaults_and_persists_snap_toggle() {
        let dir = unique_test_dir("v040_disk_migration");
        let path = config_file_path(&dir);
        fs::create_dir_all(&dir)
            .unwrap_or_else(|err| panic!("test dir creation must succeed: {err}"));

        // Write an exact v0.4.0 config.json payload to disk.
        fs::write(&path, "{\n  \"secondary_enabled\": true\n}\n")
            .unwrap_or_else(|err| panic!("v0.4.0 fixture write must succeed: {err}"));

        let mut migrated = load_config_from_path(&path);
        assert!(migrated.secondary_enabled);
        assert!(migrated.bubble_snap_to_edge);
        assert!(!migrated.bubble_enabled(ProfileId::Primary));
        assert!(!migrated.bubble_enabled(ProfileId::Secondary));
        assert_eq!(migrated.bubble_position(ProfileId::Primary), None);
        assert_eq!(migrated.bubble_position(ProfileId::Secondary), None);

        // Persist Snap to Screen Edge = false, verify round-trip, then re-enable.
        migrated.bubble_snap_to_edge = false;
        save_config_to_path(&path, &migrated)
            .unwrap_or_else(|err| panic!("saving snap=false must succeed: {err}"));
        let reloaded_off = load_config_from_path(&path);
        assert!(!reloaded_off.bubble_snap_to_edge);
        assert!(reloaded_off.secondary_enabled);

        migrated.bubble_snap_to_edge = true;
        save_config_to_path(&path, &migrated)
            .unwrap_or_else(|err| panic!("saving snap=true must succeed: {err}"));
        let reloaded_on = load_config_from_path(&path);
        assert!(reloaded_on.bubble_snap_to_edge);

        // Explicit JSON null for bubble_position deserializes cleanly and is omitted on re-save.
        let with_null = parse_config(
            r#"{"secondary_enabled": false, "primary": {"bubble_enabled": true, "bubble_position": null}}"#,
        )
        .unwrap_or_else(|err| panic!("explicit null bubble_position must parse: {err}"));
        assert!(with_null.bubble_enabled(ProfileId::Primary));
        assert_eq!(with_null.bubble_position(ProfileId::Primary), None);
        let serialized = serialize_config(&with_null)
            .unwrap_or_else(|err| panic!("config must serialize cleanly: {err}"));
        assert!(
            !serialized.contains("bubble_position"),
            "None bubble_position should be omitted via skip_serializing_if"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v050_config_migrates_cleanly_with_call_permissions_defaulting_to_false() {
        let dir = unique_test_dir("v050_disk_migration");
        let path = config_file_path(&dir);
        fs::create_dir_all(&dir)
            .unwrap_or_else(|err| panic!("test dir creation must succeed: {err}"));

        // Exact v0.5.0 config.json payload (no allow_microphone / allow_camera keys).
        let v050_json = r#"{
  "secondary_enabled": true,
  "bubble_snap_to_edge": false,
  "primary": {
    "bubble_enabled": true,
    "bubble_position": [1840, 320]
  },
  "secondary": {
    "bubble_enabled": true,
    "bubble_position": [1840, 392]
  }
}
"#;
        fs::write(&path, v050_json)
            .unwrap_or_else(|err| panic!("v0.5.0 fixture write must succeed: {err}"));

        let mut migrated = load_config_from_path(&path);
        assert!(migrated.secondary_enabled);
        assert!(!migrated.bubble_snap_to_edge);
        assert!(migrated.bubble_enabled(ProfileId::Primary));
        assert_eq!(
            migrated.bubble_position(ProfileId::Primary),
            Some((1840, 320))
        );
        assert!(migrated.bubble_enabled(ProfileId::Secondary));
        assert_eq!(
            migrated.bubble_position(ProfileId::Secondary),
            Some((1840, 392))
        );
        // Privacy-first defaults: mic & camera MUST default to false for both profiles.
        assert!(!migrated.allow_microphone(ProfileId::Primary));
        assert!(!migrated.allow_camera(ProfileId::Primary));
        assert!(!migrated.allow_microphone(ProfileId::Secondary));
        assert!(!migrated.allow_camera(ProfileId::Secondary));

        // Enabling Primary mic & Secondary camera persists independently without cross-bleed.
        migrated.set_allow_microphone(ProfileId::Primary, true);
        migrated.set_allow_camera(ProfileId::Secondary, true);
        save_config_to_path(&path, &migrated)
            .unwrap_or_else(|err| panic!("v0.6.0 config save must succeed: {err}"));

        let reloaded = load_config_from_path(&path);
        assert!(reloaded.allow_microphone(ProfileId::Primary));
        assert!(!reloaded.allow_camera(ProfileId::Primary));
        assert!(!reloaded.allow_microphone(ProfileId::Secondary));
        assert!(reloaded.allow_camera(ProfileId::Secondary));

        // Type-confused call permission values fail closed.
        for bad in [
            r#"{"primary": {"allow_microphone": "true"}}"#,
            r#"{"primary": {"allow_camera": 1}}"#,
            r#"{"secondary": {"allow_microphone": null}}"#,
            r#"{"secondary": {"allow_camera": "yes"}}"#,
        ] {
            assert!(
                parse_config(bad).is_err(),
                "type-confused call permission JSON must fail parsing: {bad:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn v040_and_v050_migrations_preserve_all_legacy_fields_and_default_call_permissions_false() {
        // v0.4.0 config with secondary_enabled=true defaults all bubble & call-permission fields safely.
        let v040 = parse_config(r#"{"secondary_enabled": true}"#)
            .unwrap_or_else(|err| panic!("v0.4.0 config must parse: {err}"));
        assert!(v040.secondary_enabled);
        assert!(v040.bubble_snap_to_edge);
        for profile in ProfileId::ALL {
            assert!(!v040.bubble_enabled(profile));
            assert_eq!(v040.bubble_position(profile), None);
            assert!(!v040.allow_microphone(profile));
            assert!(!v040.allow_camera(profile));
        }

        // v0.5.0 config with secondary_enabled=false and negative multi-monitor bubble coords
        // preserves every v0.5.0 field while defaulting mic & camera to false.
        let v050_disabled_sec = parse_config(
            r#"{
  "secondary_enabled": false,
  "bubble_snap_to_edge": true,
  "primary": {
    "bubble_enabled": false,
    "bubble_position": [-1800, 250]
  },
  "secondary": {
    "bubble_enabled": true,
    "bubble_position": [1840, 410]
  }
}"#,
        )
        .unwrap_or_else(|err| panic!("v0.5.0 config must parse: {err}"));
        assert!(!v050_disabled_sec.secondary_enabled);
        assert!(v050_disabled_sec.bubble_snap_to_edge);
        assert!(!v050_disabled_sec.bubble_enabled(ProfileId::Primary));
        assert_eq!(
            v050_disabled_sec.bubble_position(ProfileId::Primary),
            Some((-1800, 250))
        );
        assert!(v050_disabled_sec.bubble_enabled(ProfileId::Secondary));
        assert_eq!(
            v050_disabled_sec.bubble_position(ProfileId::Secondary),
            Some((1840, 410))
        );
        for profile in ProfileId::ALL {
            assert!(!v050_disabled_sec.allow_microphone(profile));
            assert!(!v050_disabled_sec.allow_camera(profile));
        }
    }
}
