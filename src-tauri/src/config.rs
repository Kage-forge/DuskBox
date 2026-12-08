use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

/// Local JSON preference filename stored inside `%LOCALAPPDATA%\io.github.kageforge.duskbox\`.
pub const CONFIG_FILE_NAME: &str = "config.json";

/// Upper bound on `config.json` read size to prevent unbounded memory allocation on corrupt files.
pub const MAX_CONFIG_BYTES: u64 = 16 * 1024;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persisted DuskBox local preferences.
///
/// Defaults to `secondary_enabled = false` so users who never enable Account 2 incur zero
/// idle WebView2 RAM overhead and see only a single system tray icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AppConfig {
    #[serde(default)]
    pub secondary_enabled: bool,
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
    fn default_config_disables_secondary_for_zero_idle_cost() {
        let cfg = AppConfig::default();
        assert!(!cfg.secondary_enabled);

        // Empty JSON object or unknown extra fields deserialize safely to defaults.
        assert_eq!(
            parse_config("{}").unwrap_or_else(|err| panic!("empty object must parse: {err}")),
            AppConfig {
                secondary_enabled: false
            }
        );
        assert_eq!(
            parse_config(r#"{"future_flag": true}"#)
                .unwrap_or_else(|err| panic!("forward-compatible JSON must parse: {err}")),
            AppConfig {
                secondary_enabled: false
            }
        );
    }

    #[test]
    fn config_round_trips_and_overwrites_atomically() {
        let dir = unique_test_dir("roundtrip");
        let path = config_file_path(&dir);

        // Missing file loads cleanly as default (`secondary_enabled: false`).
        assert_eq!(
            load_config_from_path(&path),
            AppConfig {
                secondary_enabled: false
            }
        );

        let enabled = AppConfig {
            secondary_enabled: true,
        };
        save_config_to_path(&path, &enabled)
            .unwrap_or_else(|err| panic!("initial config save must succeed: {err}"));
        assert_eq!(load_config_from_path(&path), enabled);

        // Overwriting existing file atomically succeeds and leaves no stray `.tmp` files.
        let disabled = AppConfig {
            secondary_enabled: false,
        };
        save_config_to_path(&path, &disabled)
            .unwrap_or_else(|err| panic!("overwrite config save must succeed: {err}"));
        assert_eq!(load_config_from_path(&path), disabled);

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

        assert_eq!(
            load_config_from_path(&path),
            AppConfig {
                secondary_enabled: false
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn oversized_or_type_confused_config_fails_closed_to_default() {
        for invalid in [
            r#"{"secondary_enabled": "true"}"#,
            r#"{"secondary_enabled": 1}"#,
            r#"{"secondary_enabled": null}"#,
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

        // Repeatedly enable and disable Second Account across 10 full cycles.
        for cycle in 0..10 {
            let enabled = cycle % 2 == 0;
            let cfg = AppConfig {
                secondary_enabled: enabled,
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
        };
        save_config_to_path(&path, &enabled)
            .unwrap_or_else(|err| panic!("Unicode path with spaces must save cleanly: {err}"));
        assert_eq!(load_config_from_path(&path), enabled);

        // Paths without a file name (e.g. root or empty path) must fail closed without panicking.
        assert!(save_config_to_path(Path::new(""), &enabled).is_err());
        assert!(save_config_to_path(Path::new(r"C:\"), &enabled).is_err());

        let _ = fs::remove_dir_all(dir.parent().unwrap_or(&dir));
    }
}
