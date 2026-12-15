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
        }
    }
}
