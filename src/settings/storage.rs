//! Atomic TOML persistence for RuToys settings.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use super::Settings;
use crate::utils::roaming_app_dir;

/// Returns the default `%APPDATA%\RuToys\settings.toml` path.
pub fn default_settings_path() -> PathBuf {
    roaming_app_dir().join("settings.toml")
}

/// Loads settings from `path`, writing defaults if the file does not exist yet.
/// Falls back safely to defaults on parse error without overwriting user data.
pub fn load_or_create(path: &Path) -> Settings {
    if !path.exists() {
        let defaults = Settings::default();
        if let Err(err) = save_atomic(path, &defaults) {
            warn!(error = %err, "Failed to persist initial default settings");
        } else {
            info!(path = %path.display(), "Created default settings file");
        }
        return defaults;
    }

    match fs::read_to_string(path) {
        Ok(raw) => match toml::from_str::<Settings>(&raw) {
            Ok(mut parsed) => {
                // Clamp dimensions and index limits to sane bounds.
                parsed.launcher_width_dip = parsed.launcher_width_dip.clamp(440, 1200);
                parsed.file_index_max_depth = parsed.file_index_max_depth.clamp(1, 16);
                parsed.file_index_max_entries = parsed.file_index_max_entries.clamp(1, 500_000);
                parsed
            }
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "Settings file is malformed; using defaults in memory"
                );
                Settings::default()
            }
        },
        Err(err) => {
            warn!(
                path = %path.display(),
                error = %err,
                "Unable to read settings file; using defaults"
            );
            Settings::default()
        }
    }
}

/// Atomically writes settings to disk via a temporary sibling file and rename/replace.
pub fn save_atomic(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create settings dir {}: {e}", parent.display()))?;
    }

    let serialized = toml::to_string_pretty(settings)
        .map_err(|e| format!("failed to serialize settings: {e}"))?;

    let tmp_path = path.with_extension("toml.tmp");
    {
        let mut file = fs::File::create(&tmp_path)
            .map_err(|e| format!("failed to create {}: {e}", tmp_path.display()))?;
        file.write_all(serialized.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", tmp_path.display()))?;
        file.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", tmp_path.display()))?;
    }

    // On Windows, fs::rename replaces an existing target since Rust 1.x (MoveFileExW MOVEFILE_REPLACE_EXISTING).
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("failed to replace {}: {e}", path.display())
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{BackdropMode, ThemeMode};

    #[test]
    fn roundtrip_and_clamp_settings() {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_settings_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("settings.toml");

        let custom = Settings {
            hotkey: "Ctrl+Space".to_string(),
            theme: ThemeMode::Dark,
            backdrop: BackdropMode::Mica,
            launcher_width_dip: 800,
            ..Default::default()
        };

        save_atomic(&path, &custom).expect("save_atomic should succeed");
        let loaded = load_or_create(&path);
        assert_eq!(loaded, custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_toml_falls_back_safely() {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_bad_toml_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        fs::write(&path, "hotkey = [not valid toml").unwrap();

        let loaded = load_or_create(&path);
        assert_eq!(loaded, Settings::default());
        // Original malformed file must remain untouched rather than being clobbered.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "hotkey = [not valid toml"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
