//! Persistent user configuration for RuToys.

pub mod storage;

use std::fmt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::files::config::{
    MAX_MAX_DEPTH, MAX_MAX_ENTRIES, MIN_MAX_DEPTH, MIN_MAX_ENTRIES, normalize_extension,
};
use crate::launcher::hotkey::HotkeySpec;
use crate::providers::web::WEB_ENGINES;

/// Hard bounds for the launcher width in DIPs.
pub const MIN_LAUNCHER_WIDTH_DIP: u32 = 440;
pub const MAX_LAUNCHER_WIDTH_DIP: u32 = 1200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];

    pub const fn label(self) -> &'static str {
        match self {
            ThemeMode::System => "System",
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropMode {
    Acrylic,
    Mica,
    Solid,
}

impl BackdropMode {
    pub const ALL: [BackdropMode; 3] = [BackdropMode::Acrylic, BackdropMode::Mica, BackdropMode::Solid];

    pub const fn label(self) -> &'static str {
        match self {
            BackdropMode::Acrylic => "Acrylic",
            BackdropMode::Mica => "Mica",
            BackdropMode::Solid => "Solid",
        }
    }
}

/// One field-level validation failure. Values are never silently rewritten by validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsValidationError {
    pub field: &'static str,
    pub message: String,
}

impl fmt::Display for SettingsValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Global activation hotkey (e.g. "Alt+Space", "Ctrl+Space", "Win+Shift+P").
    pub hotkey: String,
    /// Automatically hide launcher when focus moves to another window.
    pub hide_on_focus_loss: bool,
    /// Clear the search query whenever the launcher is hidden.
    pub clear_on_hide: bool,
    /// Color theme preference.
    pub theme: ThemeMode,
    /// Windows 11 backdrop preference (gracefully degrades on Windows 10).
    pub backdrop: BackdropMode,
    /// Launcher window width in device-independent pixels (DIPs).
    pub launcher_width_dip: u32,
    /// Trim process working set when launcher hides to minimize idle RAM.
    pub trim_memory_on_hide: bool,
    /// Enable the local file search provider and its SQLite fallback index.
    pub file_search_enabled: bool,
    /// Directories to index. Empty means the default user document folders.
    pub file_index_dirs: Vec<String>,
    /// Directory subtrees excluded from indexing.
    pub file_index_excluded_dirs: Vec<String>,
    /// Lower-case file extensions (with or without a leading dot) to exclude.
    pub file_index_excluded_extensions: Vec<String>,
    /// Maximum directory recursion depth below each indexed root.
    pub file_index_max_depth: usize,
    /// Hard cap on indexed files and directories per scan.
    pub file_index_max_entries: usize,
    /// Enable the `?query` web search provider.
    pub web_search_enabled: bool,
    /// Default web search engine key (`google`, `bing`, `duckduckgo`, `brave`).
    pub web_search_engine: String,
    /// Register RuToys under the current user's Run key so it starts with Windows.
    pub start_with_windows: bool,
    /// Start hidden in the tray when launched with `--hidden` / at login.
    pub start_hidden: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Shift+Space".to_string(),
            hide_on_focus_loss: true,
            clear_on_hide: true,
            theme: ThemeMode::System,
            backdrop: BackdropMode::Acrylic,
            launcher_width_dip: 680,
            trim_memory_on_hide: true,
            file_search_enabled: true,
            file_index_dirs: Vec::new(),
            file_index_excluded_dirs: Vec::new(),
            file_index_excluded_extensions: vec![
                "tmp".to_string(),
                "temp".to_string(),
                "log".to_string(),
                "dmp".to_string(),
                "partial".to_string(),
                "crdownload".to_string(),
            ],
            file_index_max_depth: 5,
            file_index_max_entries: 20_000,
            web_search_enabled: true,
            web_search_engine: "google".to_string(),
            start_with_windows: false,
            start_hidden: true,
        }
    }
}

/// Returns the index of a web engine key in [`WEB_ENGINES`].
pub fn web_engine_index(key: &str) -> Option<usize> {
    let normalized = key.trim().to_ascii_lowercase();
    WEB_ENGINES.iter().position(|spec| spec.key == normalized)
}

/// Returns the next/previous web engine key, wrapping around the allowlist.
pub fn cycle_web_engine(current: &str, forward: bool) -> String {
    let index = web_engine_index(current).unwrap_or(0);
    let len = WEB_ENGINES.len();
    let next = if forward {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    };
    WEB_ENGINES[next].key.to_string()
}

impl Settings {
    /// Clamps numeric bounds in memory. Used for tolerant loading; never touches disk.
    pub fn clamp_bounds(&mut self) {
        self.launcher_width_dip = self
            .launcher_width_dip
            .clamp(MIN_LAUNCHER_WIDTH_DIP, MAX_LAUNCHER_WIDTH_DIP);
        self.file_index_max_depth = self
            .file_index_max_depth
            .clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH);
        self.file_index_max_entries = self
            .file_index_max_entries
            .clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES);
        self.web_search_engine = self.web_search_engine.trim().to_ascii_lowercase();
    }

    /// Validates every field before a settings change is applied or persisted.
    ///
    /// All failures are returned together so the UI can point at the exact field
    /// without resetting unrelated user values.
    pub fn validate(&self) -> Result<(), Vec<SettingsValidationError>> {
        let mut errors = Vec::new();
        if let Err(message) = HotkeySpec::parse(&self.hotkey) {
            errors.push(SettingsValidationError {
                field: "hotkey",
                message,
            });
        }
        if !(MIN_LAUNCHER_WIDTH_DIP..=MAX_LAUNCHER_WIDTH_DIP).contains(&self.launcher_width_dip) {
            errors.push(SettingsValidationError {
                field: "launcher_width_dip",
                message: format!(
                    "width must be between {MIN_LAUNCHER_WIDTH_DIP} and {MAX_LAUNCHER_WIDTH_DIP} DIP"
                ),
            });
        }
        if !(MIN_MAX_DEPTH..=MAX_MAX_DEPTH).contains(&self.file_index_max_depth) {
            errors.push(SettingsValidationError {
                field: "file_index_max_depth",
                message: format!("depth must be between {MIN_MAX_DEPTH} and {MAX_MAX_DEPTH}"),
            });
        }
        if !(MIN_MAX_ENTRIES..=MAX_MAX_ENTRIES).contains(&self.file_index_max_entries) {
            errors.push(SettingsValidationError {
                field: "file_index_max_entries",
                message: format!(
                    "entry cap must be between {MIN_MAX_ENTRIES} and {MAX_MAX_ENTRIES}"
                ),
            });
        }
        if web_engine_index(&self.web_search_engine).is_none() {
            let keys: Vec<&str> = WEB_ENGINES.iter().map(|spec| spec.key).collect();
            errors.push(SettingsValidationError {
                field: "web_search_engine",
                message: format!(
                    "unknown search engine '{}' (expected one of: {})",
                    self.web_search_engine,
                    keys.join(", ")
                ),
            });
        }
        for raw in &self.file_index_dirs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                errors.push(SettingsValidationError {
                    field: "file_index_dirs",
                    message: "indexed folder entries must not be empty".to_string(),
                });
            } else if !Path::new(trimmed).is_absolute() {
                errors.push(SettingsValidationError {
                    field: "file_index_dirs",
                    message: format!("indexed folder must be an absolute path: {trimmed}"),
                });
            }
        }
        for raw in &self.file_index_excluded_dirs {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                errors.push(SettingsValidationError {
                    field: "file_index_excluded_dirs",
                    message: "excluded folder entries must not be empty".to_string(),
                });
            } else if !Path::new(trimmed).is_absolute() {
                errors.push(SettingsValidationError {
                    field: "file_index_excluded_dirs",
                    message: format!("excluded folder must be an absolute path: {trimmed}"),
                });
            }
        }
        for raw in &self.file_index_excluded_extensions {
            if raw.trim().is_empty() {
                errors.push(SettingsValidationError {
                    field: "file_index_excluded_extensions",
                    message: "extension entries must not be empty".to_string(),
                });
            } else if normalize_extension(raw).is_empty() {
                errors.push(SettingsValidationError {
                    field: "file_index_excluded_extensions",
                    message: format!("invalid file extension: {raw}"),
                });
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// Convenience helper returning a single human-readable validation message.
    pub fn validate_summary(&self) -> Result<(), String> {
        self.validate().map_err(|errors| {
            errors
                .iter()
                .map(|error| error.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        })
    }
}
