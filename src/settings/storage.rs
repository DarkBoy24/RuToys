//! Atomic TOML persistence for RuToys settings.
//!
//! Loading is tolerant per field: one invalid value keeps that field's default
//! while every other configured value is preserved. Unknown keys are ignored on
//! load and retained on save. Syntax-invalid files fall back to defaults in
//! memory without being overwritten.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

use super::{
    BackdropMode, Settings, ThemeMode, web_engine_index,
};
use crate::files::config::{
    MAX_MAX_DEPTH, MAX_MAX_ENTRIES, MIN_MAX_DEPTH, MIN_MAX_ENTRIES,
};
use crate::utils::roaming_app_dir;

/// Returns the default `%APPDATA%\RuToys\settings.toml` path.
pub fn default_settings_path() -> PathBuf {
    roaming_app_dir().join("settings.toml")
}

/// Loads settings from `path`, writing defaults if the file does not exist yet.
/// Falls back safely to defaults on syntax error without overwriting user data.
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
        Ok(raw) => match parse_settings_tolerant(&raw) {
            Ok((parsed, warnings)) => {
                for warning in warnings {
                    warn!(path = %path.display(), field = %warning.0, "{warning_msg}", warning_msg = warning.1);
                }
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

/// Result of tolerant field-by-field settings parsing.
pub type ParseSettingsResult = Result<(Settings, Vec<(&'static str, String)>), toml::de::Error>;

/// Parses TOML settings field-by-field so one bad value never discards the rest.
///
/// Returns `Err` only for a TOML syntax error. Unknown keys are ignored.
pub fn parse_settings_tolerant(raw: &str) -> ParseSettingsResult {
    let table: toml::Table = toml::from_str(raw)?;
    let mut settings = Settings::default();
    let mut warnings: Vec<(&'static str, String)> = Vec::new();

    macro_rules! read_field {
        ($key:literal, $field:ident, $ty:ty) => {
            if let Some(value) = table.get($key) {
                match value.clone().try_into::<$ty>() {
                    Ok(parsed) => settings.$field = parsed,
                    Err(_) => warnings.push((
                        $key,
                        format!("invalid value for '{}'; keeping default", $key),
                    )),
                }
            }
        };
    }

    read_field!("hotkey", hotkey, String);
    read_field!("hide_on_focus_loss", hide_on_focus_loss, bool);
    read_field!("clear_on_hide", clear_on_hide, bool);
    read_field!("theme", theme, ThemeMode);
    read_field!("backdrop", backdrop, BackdropMode);
    read_field!("launcher_width_dip", launcher_width_dip, u32);
    read_field!("trim_memory_on_hide", trim_memory_on_hide, bool);
    read_field!("file_search_enabled", file_search_enabled, bool);
    read_field!("file_index_dirs", file_index_dirs, Vec<String>);
    read_field!(
        "file_index_excluded_dirs",
        file_index_excluded_dirs,
        Vec<String>
    );
    read_field!(
        "file_index_excluded_extensions",
        file_index_excluded_extensions,
        Vec<String>
    );
    read_field!("file_index_max_depth", file_index_max_depth, usize);
    read_field!("file_index_max_entries", file_index_max_entries, usize);
    read_field!("web_search_enabled", web_search_enabled, bool);
    read_field!("web_search_engine", web_search_engine, String);
    read_field!("start_with_windows", start_with_windows, bool);
    read_field!("start_hidden", start_hidden, bool);

    // Normalize and clamp ranges in memory; never silently replace unrelated fields.
    let width = settings.launcher_width_dip;
    settings.clamp_bounds();
    if settings.launcher_width_dip != width {
        warnings.push((
            "launcher_width_dip",
            format!(
                "launcher_width_dip {width} clamped to {}",
                settings.launcher_width_dip
            ),
        ));
    }
    let depth = settings.file_index_max_depth;
    if !(MIN_MAX_DEPTH..=MAX_MAX_DEPTH).contains(&depth) {
        settings.file_index_max_depth = depth.clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH);
        warnings.push(("file_index_max_depth", "file_index_max_depth out of range; clamped to bounds".to_string()));
    }
    let entries = settings.file_index_max_entries;
    if !(MIN_MAX_ENTRIES..=MAX_MAX_ENTRIES).contains(&entries) {
        settings.file_index_max_entries = entries.clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES);
        warnings.push(("file_index_max_entries", "file_index_max_entries out of range; clamped to bounds".to_string()));
    }
    if web_engine_index(&settings.web_search_engine).is_none() {
        // Keep an explicit invalid engine value visible rather than resetting it silently
        // in memory; runtime falls back to the default engine when constructing providers.
        warnings.push((
            "web_search_engine",
            format!(
                "unknown web_search_engine '{}'; provider will stay disabled until fixed",
                settings.web_search_engine
            ),
        ));
    }

    Ok((settings, warnings))
}

/// Atomically writes settings to disk via a temporary sibling file and rename/replace.
///
/// Unknown top-level keys already present in the file are preserved.
pub fn save_atomic(path: &Path, settings: &Settings) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create settings dir {}: {e}", parent.display()))?;
    }

    let mut table: toml::Table = fs::read_to_string(path)
        .ok()
        .and_then(|existing| toml::from_str::<toml::Table>(&existing).ok())
        .unwrap_or_default();

    let serialized_settings = toml::to_string(settings)
        .map_err(|e| format!("failed to serialize settings: {e}"))?;
    let settings_table: toml::Table = toml::from_str(&serialized_settings)
        .map_err(|e| format!("failed to serialize settings table: {e}"))?;
    for (key, value) in settings_table {
        table.insert(key, value);
    }

    let serialized = toml::to_string_pretty(&table)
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
    use crate::settings::{BackdropMode, Settings, ThemeMode};

    fn temp_settings_path(label: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_settings_test_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.toml");
        (dir, path)
    }

    #[test]
    fn roundtrip_and_clamp_settings() {
        let (dir, path) = temp_settings_path("roundtrip");

        let custom = Settings {
            hotkey: "Ctrl+Space".to_string(),
            theme: ThemeMode::Dark,
            backdrop: BackdropMode::Mica,
            launcher_width_dip: 800,
            start_with_windows: true,
            start_hidden: false,
            ..Default::default()
        };

        save_atomic(&path, &custom).expect("save_atomic should succeed");
        let loaded = load_or_create(&path);
        assert_eq!(loaded, custom);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_toml_falls_back_safely() {
        let (dir, path) = temp_settings_path("bad_toml");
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

    #[test]
    fn one_invalid_field_keeps_other_user_settings() {
        let (dir, path) = temp_settings_path("partial_invalid");
        fs::write(
            &path,
            r#"
hotkey = "Ctrl+Shift+K"
hide_on_focus_loss = false
launcher_width_dip = 820
file_index_max_depth = "not-a-number"
web_search_engine = "bing"
future_option = "kept"
"#,
        )
        .unwrap();

        let loaded = load_or_create(&path);
        assert_eq!(loaded.hotkey, "Ctrl+Shift+K");
        assert!(!loaded.hide_on_focus_loss);
        assert_eq!(loaded.launcher_width_dip, 820);
        assert_eq!(loaded.web_search_engine, "bing");
        // The single invalid field keeps its default rather than resetting everything.
        assert_eq!(
            loaded.file_index_max_depth,
            Settings::default().file_index_max_depth
        );

        // Saving again must preserve the unknown key.
        save_atomic(&path, &loaded).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("future_option = \"kept\""), "{saved}");
        assert!(saved.contains("hotkey = \"Ctrl+Shift+K\""), "{saved}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_reports_all_invalid_fields_without_mutating() {
        let settings = Settings {
            hotkey: "Space".to_string(),
            launcher_width_dip: 50,
            file_index_max_depth: 0,
            file_index_max_entries: 0,
            web_search_engine: "unknown".to_string(),
            file_index_dirs: vec!["relative\\dir".to_string()],
            file_index_excluded_extensions: vec!["bad/ext".to_string()],
            ..Default::default()
        };
        let before = settings.clone();
        let errors = settings.validate().expect_err("must fail validation");
        assert!(errors.iter().any(|e| e.field == "hotkey"));
        assert!(errors.iter().any(|e| e.field == "launcher_width_dip"));
        assert!(errors.iter().any(|e| e.field == "file_index_max_depth"));
        assert!(errors.iter().any(|e| e.field == "file_index_max_entries"));
        assert!(errors.iter().any(|e| e.field == "web_search_engine"));
        assert!(errors.iter().any(|e| e.field == "file_index_dirs"));
        assert!(
            errors
                .iter()
                .any(|e| e.field == "file_index_excluded_extensions")
        );
        assert_eq!(settings, before, "validation must not rewrite values");
        assert!(Settings::default().validate().is_ok());
    }
}
