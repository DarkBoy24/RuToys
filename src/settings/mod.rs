//! Persistent user configuration for RuToys.

pub mod storage;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    System,
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackdropMode {
    Acrylic,
    Mica,
    Solid,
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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".to_string(),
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
        }
    }
}
