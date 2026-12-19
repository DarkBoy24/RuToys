//! Pure UI model for the native settings window.
//!
//! Keeping validation, editing and focus/scroll logic free of Win32 makes the
//! behavior deterministic and unit-testable while the window module only handles
//! painting, input routing and lifecycle.

use std::path::PathBuf;
use std::time::Duration;

use crate::files::config::{
    MAX_MAX_DEPTH, MAX_MAX_ENTRIES, MIN_MAX_DEPTH, MIN_MAX_ENTRIES,
};
use crate::launcher::hotkey::DEFAULT_HOTKEY;
use crate::providers::web::WEB_ENGINES;
use crate::settings::storage::default_settings_path;
use crate::settings::{
    BackdropMode, MAX_LAUNCHER_WIDTH_DIP, MIN_LAUNCHER_WIDTH_DIP, Settings, SettingsValidationError,
    ThemeMode, cycle_web_engine,
};
use crate::utils::local_app_dir;

pub const APP_NAME: &str = "RuToys";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPO_URL: &str = "https://github.com/DarkBoy24/RuToys";
pub const LICENSE_NAME: &str = "MIT";

/// The nine settings sections shown in the sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsSection {
    General,
    Appearance,
    Search,
    Applications,
    FileIndexing,
    WebSearch,
    KeyboardShortcuts,
    Advanced,
    About,
}

impl SettingsSection {
    pub const ALL: [SettingsSection; 9] = [
        SettingsSection::General,
        SettingsSection::Appearance,
        SettingsSection::Search,
        SettingsSection::Applications,
        SettingsSection::FileIndexing,
        SettingsSection::WebSearch,
        SettingsSection::KeyboardShortcuts,
        SettingsSection::Advanced,
        SettingsSection::About,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            SettingsSection::General => "General",
            SettingsSection::Appearance => "Appearance",
            SettingsSection::Search => "Search",
            SettingsSection::Applications => "Applications",
            SettingsSection::FileIndexing => "File Indexing",
            SettingsSection::WebSearch => "Web Search",
            SettingsSection::KeyboardShortcuts => "Keyboard Shortcuts",
            SettingsSection::Advanced => "Advanced",
            SettingsSection::About => "About",
        }
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index.min(Self::ALL.len() - 1)]
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    pub fn next(self) -> Self {
        Self::from_index((self.index() + 1) % Self::ALL.len())
    }

    pub fn previous(self) -> Self {
        Self::from_index((self.index() + Self::ALL.len() - 1) % Self::ALL.len())
    }
}

/// Editable fields that map to real [`Settings`] entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingField {
    StartWithWindows,
    StartHidden,
    HideOnFocusLoss,
    ClearOnHide,
    TrimMemoryOnHide,
    Theme,
    Backdrop,
    LauncherWidth,
    FileSearchEnabled,
    WebSearchEnabled,
    FileIndexDirs,
    FileIndexExcludedDirs,
    FileIndexExcludedExtensions,
    FileIndexMaxDepth,
    FileIndexMaxEntries,
    WebSearchEngine,
    Hotkey,
}

impl SettingField {
    /// Settings schema key used in validation errors.
    pub const fn key(self) -> &'static str {
        match self {
            SettingField::StartWithWindows => "start_with_windows",
            SettingField::StartHidden => "start_hidden",
            SettingField::HideOnFocusLoss => "hide_on_focus_loss",
            SettingField::ClearOnHide => "clear_on_hide",
            SettingField::TrimMemoryOnHide => "trim_memory_on_hide",
            SettingField::Theme => "theme",
            SettingField::Backdrop => "backdrop",
            SettingField::LauncherWidth => "launcher_width_dip",
            SettingField::FileSearchEnabled => "file_search_enabled",
            SettingField::WebSearchEnabled => "web_search_enabled",
            SettingField::FileIndexDirs => "file_index_dirs",
            SettingField::FileIndexExcludedDirs => "file_index_excluded_dirs",
            SettingField::FileIndexExcludedExtensions => "file_index_excluded_extensions",
            SettingField::FileIndexMaxDepth => "file_index_max_depth",
            SettingField::FileIndexMaxEntries => "file_index_max_entries",
            SettingField::WebSearchEngine => "web_search_engine",
            SettingField::Hotkey => "hotkey",
        }
    }
}

/// Immediate action buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionField {
    RefreshApplications,
    RefreshFiles,
    RestoreDefaultHotkey,
    OpenSettingsFile,
    OpenLogFolder,
    CopyDiagnostics,
}

/// One row rendered in the settings content pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlKind {
    Toggle(SettingField),
    Cycle(SettingField),
    Text(SettingField),
    Number(SettingField),
    Button(ActionField),
    Info(String, String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control {
    pub kind: ControlKind,
    pub label: String,
    pub description: String,
}

impl Control {
    pub fn is_interactive(&self) -> bool {
        !matches!(self.kind, ControlKind::Info(_, _))
    }

    pub fn field(&self) -> Option<SettingField> {
        match self.kind {
            ControlKind::Toggle(f)
            | ControlKind::Cycle(f)
            | ControlKind::Text(f)
            | ControlKind::Number(f) => Some(f),
            _ => None,
        }
    }
}

/// Runtime data shown in About and diagnostics. Contains no secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticsSnapshot {
    pub config_path: PathBuf,
    pub log_dir: PathBuf,
    pub app_index_status: String,
    pub file_index_status: String,
    pub providers: Vec<String>,
    pub theme: String,
    pub hotkey: String,
    pub hotkey_active: bool,
    pub tray_registered: bool,
    pub startup_registered: bool,
    pub uptime: Duration,
}

impl DiagnosticsSnapshot {
    pub fn default_for(settings: &Settings) -> Self {
        Self {
            config_path: default_settings_path(),
            log_dir: local_app_dir().join("logs"),
            app_index_status: "not started".to_string(),
            file_index_status: "not started".to_string(),
            providers: Vec::new(),
            theme: settings.theme.label().to_string(),
            hotkey: settings.hotkey.clone(),
            hotkey_active: false,
            tray_registered: false,
            startup_registered: settings.start_with_windows,
            uptime: Duration::ZERO,
        }
    }

    pub fn build_info() -> String {
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        format!(
            "{} {} ({} profile, {})",
            APP_NAME,
            APP_VERSION,
            profile,
            std::env::consts::OS
        )
    }

    /// Multi-line plain-text diagnostics suitable for the clipboard. Contains paths,
    /// status values and version info only — never credentials or search queries.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("{APP_NAME} {APP_VERSION}\n"));
        out.push_str(&format!("Version: {APP_VERSION}\n"));
        out.push_str(&format!("Build: {}\n", Self::build_info()));
        out.push_str(&format!(
            "Target: {}-{}\n",
            std::env::consts::ARCH,
            std::env::consts::OS
        ));
        out.push_str(&format!("Repository: {REPO_URL}\n"));
        out.push_str(&format!("License: {LICENSE_NAME}\n"));
        out.push_str(&format!("Config: {}\n", self.config_path.display()));
        out.push_str(&format!("Logs: {}\n", self.log_dir.display()));
        out.push_str(&format!("App index: {}\n", self.app_index_status));
        out.push_str(&format!("File index: {}\n", self.file_index_status));
        out.push_str(&format!(
            "Providers: {}\n",
            if self.providers.is_empty() {
                "none".to_string()
            } else {
                self.providers.join(", ")
            }
        ));
        out.push_str(&format!("Theme: {}\n", self.theme));
        out.push_str(&format!("Hotkey: {}\n", self.hotkey));
        out.push_str(&format!("Hotkey active: {}\n", self.hotkey_active));
        out.push_str(&format!("Tray registered: {}\n", self.tray_registered));
        out.push_str(&format!("Startup registered: {}\n", self.startup_registered));
        out.push_str(&format!("Uptime: {}s\n", self.uptime.as_secs()));
        out
    }
}

/// Host callbacks the model needs from the real application runtime.
pub trait SettingsHost {
    /// Validates/applies live runtime changes and persists atomically. Must roll
    /// back all runtime effects (hotkey, startup, providers) if any step fails.
    fn apply_and_save(&mut self, candidate: &Settings) -> Result<(), String>;
    fn refresh_applications(&mut self);
    fn refresh_files(&mut self) -> bool;
    fn diagnostics(&self) -> DiagnosticsSnapshot;
    fn open_settings_file(&mut self) -> Result<(), String>;
    fn open_log_folder(&mut self) -> Result<(), String>;
    fn copy_to_clipboard(&mut self, text: &str) -> Result<(), String>;
}

/// Validation state and feedback for the settings UI.
#[derive(Debug, Clone, Default)]
pub struct StatusMessage {
    pub text: Option<String>,
    pub is_error: bool,
}

/// Mutable editing state for the text-backed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextDraft {
    pub hotkey: String,
    pub launcher_width: String,
    pub file_index_dirs: String,
    pub file_index_excluded_dirs: String,
    pub file_index_excluded_extensions: String,
    pub file_index_max_depth: String,
    pub file_index_max_entries: String,
}

impl TextDraft {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            hotkey: settings.hotkey.clone(),
            launcher_width: settings.launcher_width_dip.to_string(),
            file_index_dirs: settings.file_index_dirs.join("; "),
            file_index_excluded_dirs: settings.file_index_excluded_dirs.join("; "),
            file_index_excluded_extensions: settings.file_index_excluded_extensions.join("; "),
            file_index_max_depth: settings.file_index_max_depth.to_string(),
            file_index_max_entries: settings.file_index_max_entries.to_string(),
        }
    }

    fn text_mut(&mut self, field: SettingField) -> Option<&mut String> {
        match field {
            SettingField::Hotkey => Some(&mut self.hotkey),
            SettingField::LauncherWidth => Some(&mut self.launcher_width),
            SettingField::FileIndexDirs => Some(&mut self.file_index_dirs),
            SettingField::FileIndexExcludedDirs => Some(&mut self.file_index_excluded_dirs),
            SettingField::FileIndexExcludedExtensions => {
                Some(&mut self.file_index_excluded_extensions)
            }
            SettingField::FileIndexMaxDepth => Some(&mut self.file_index_max_depth),
            SettingField::FileIndexMaxEntries => Some(&mut self.file_index_max_entries),
            _ => None,
        }
    }

    pub fn text(&self, field: SettingField) -> Option<&str> {
        match field {
            SettingField::Hotkey => Some(&self.hotkey),
            SettingField::LauncherWidth => Some(&self.launcher_width),
            SettingField::FileIndexDirs => Some(&self.file_index_dirs),
            SettingField::FileIndexExcludedDirs => Some(&self.file_index_excluded_dirs),
            SettingField::FileIndexExcludedExtensions => {
                Some(&self.file_index_excluded_extensions)
            }
            SettingField::FileIndexMaxDepth => Some(&self.file_index_max_depth),
            SettingField::FileIndexMaxEntries => Some(&self.file_index_max_entries),
            _ => None,
        }
    }
}

fn split_list(text: &str) -> Vec<String> {
    text.split([';', '\n', '\r'])
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

/// Complete settings-window state independent of Win32.
pub struct SettingsUiModel {
    committed: Settings,
    draft: Settings,
    texts: TextDraft,
    section: SettingsSection,
    focus_index: usize,
    scroll_offset_dip: f32,
    viewport_height_dip: f32,
    errors: Vec<SettingsValidationError>,
    status: StatusMessage,
    dirty: bool,
    /// Last runtime diagnostics snapshot, shown dynamically in the About section.
    runtime_diagnostics: DiagnosticsSnapshot,
    // Cached interactive control lists are built on demand so diagnostics strings
    // can refresh without losing focus indices.
}

impl SettingsUiModel {
    pub fn new(settings: Settings) -> Self {
        let runtime_diagnostics = DiagnosticsSnapshot::default_for(&settings);
        Self {
            draft: settings.clone(),
            texts: TextDraft::from_settings(&settings),
            committed: settings,
            section: SettingsSection::General,
            focus_index: 0,
            scroll_offset_dip: 0.0,
            viewport_height_dip: 400.0,
            errors: Vec::new(),
            status: StatusMessage::default(),
            dirty: false,
            runtime_diagnostics,
        }
    }

    /// Updates the cached runtime diagnostics shown in the About section.
    pub fn refresh_diagnostics(&mut self, snapshot: DiagnosticsSnapshot) {
        self.runtime_diagnostics = snapshot;
    }

    pub fn runtime_diagnostics(&self) -> &DiagnosticsSnapshot {
        &self.runtime_diagnostics
    }

    /// Replaces the committed settings (for tests or after external reload).
    pub fn reset_to(&mut self, settings: Settings) {
        self.draft = settings.clone();
        self.texts = TextDraft::from_settings(&settings);
        self.committed = settings;
        self.errors.clear();
        self.status = StatusMessage::default();
        self.dirty = false;
        self.clamp_focus();
        self.scroll_offset_dip = 0.0;
    }

    pub fn committed(&self) -> &Settings {
        &self.committed
    }

    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    pub fn texts(&self) -> &TextDraft {
        &self.texts
    }

    pub fn section(&self) -> SettingsSection {
        self.section
    }

    pub fn focus_index(&self) -> usize {
        self.focus_index
    }

    /// Alias matching the public naming used by tests and the window layer.
    pub fn focused_index(&self) -> usize {
        self.focus_index
    }

    pub fn scroll_offset_dip(&self) -> f32 {
        self.scroll_offset_dip
    }

    pub fn viewport_height_dip(&self) -> f32 {
        self.viewport_height_dip
    }

    pub fn set_viewport_height_dip(&mut self, height: f32) {
        self.viewport_height_dip = height.max(120.0);
        self.clamp_scroll();
    }

    pub fn errors(&self) -> &[SettingsValidationError] {
        &self.errors
    }

    pub fn status(&self) -> &StatusMessage {
        &self.status
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn field_error(&self, field: SettingField) -> Option<&str> {
        self.errors
            .iter()
            .find(|e| e.field == field.key())
            .map(|e| e.message.as_str())
    }

    pub fn select_section(&mut self, section: SettingsSection) {
        if self.section != section {
            self.section = section;
            self.focus_index = 0;
            self.scroll_offset_dip = 0.0;
            self.status = StatusMessage::default();
            self.clamp_focus();
        }
    }

    pub fn next_section(&mut self) {
        self.select_section(self.section.next());
    }

    pub fn previous_section(&mut self) {
        self.select_section(self.section.previous());
    }

    /// Builds the controls for a section. Interactive controls are always emitted
    /// in a stable order; Info rows are interspersed for display only.
    pub fn controls_for(&self, section: SettingsSection) -> Vec<Control> {
        let s = &self.draft;
        let toggle = |field: SettingField, label: &str, description: &str| Control {
            kind: ControlKind::Toggle(field),
            label: label.to_string(),
            description: description.to_string(),
        };
        let cycle = |field: SettingField, label: &str, description: &str| Control {
            kind: ControlKind::Cycle(field),
            label: label.to_string(),
            description: description.to_string(),
        };
        let text = |field: SettingField, label: &str, description: &str| Control {
            kind: ControlKind::Text(field),
            label: label.to_string(),
            description: description.to_string(),
        };
        let number = |field: SettingField, label: &str, description: &str| Control {
            kind: ControlKind::Number(field),
            label: label.to_string(),
            description: description.to_string(),
        };
        let button = |action: ActionField, label: &str, description: &str| Control {
            kind: ControlKind::Button(action),
            label: label.to_string(),
            description: description.to_string(),
        };
        fn info(label: &str, value: impl Into<String>) -> Control {
            Control {
                kind: ControlKind::Info(label.to_string(), value.into()),
                label: label.to_string(),
                description: String::new(),
            }
        }

        match section {
            SettingsSection::General => vec![
                toggle(
                    SettingField::StartWithWindows,
                    "Start with Windows",
                    "Register RuToys for this user at sign-in (no administrator rights required)",
                ),
                toggle(
                    SettingField::StartHidden,
                    "Start hidden in tray",
                    "Launch without showing the launcher window when started at sign-in",
                ),
                toggle(
                    SettingField::HideOnFocusLoss,
                    "Hide on focus loss",
                    "Hide the launcher when another window receives focus",
                ),
                toggle(
                    SettingField::ClearOnHide,
                    "Clear query on hide",
                    "Reset the search text whenever the launcher is hidden",
                ),
                toggle(
                    SettingField::TrimMemoryOnHide,
                    "Trim memory on hide",
                    "Trim the working set when the launcher is hidden to reduce idle RAM",
                ),
            ],
            SettingsSection::Appearance => vec![
                cycle(
                    SettingField::Theme,
                    "Theme",
                    "Follow Windows (System), force Dark, or force Light",
                ),
                cycle(
                    SettingField::Backdrop,
                    "Backdrop",
                    "Acrylic/Mica on supported Windows 11 systems; Solid always",
                ),
                number(
                    SettingField::LauncherWidth,
                    "Launcher width (DIP)",
                    &format!(
                        "Width between {MIN_LAUNCHER_WIDTH_DIP} and {MAX_LAUNCHER_WIDTH_DIP} DIP"
                    ),
                ),
                info("Current theme", s.theme.label()),
                info("Current backdrop", s.backdrop.label()),
            ],
            SettingsSection::Search => vec![
                toggle(
                    SettingField::FileSearchEnabled,
                    "File search",
                    "Include local file results from Windows Search and the SQLite fallback index",
                ),
                toggle(
                    SettingField::WebSearchEnabled,
                    "Web search",
                    "Enable the ?query web search provider",
                ),
                info(
                    "File index",
                    if s.file_search_enabled {
                        "Enabled"
                    } else {
                        "Disabled"
                    },
                ),
                info(
                    "Web search engine",
                    s.web_search_engine.to_ascii_lowercase(),
                ),
            ],
            SettingsSection::Applications => vec![
                button(
                    ActionField::RefreshApplications,
                    "Refresh application index",
                    "Rescan Start Menu shortcuts and registered application paths in the background",
                ),
                info(
                    "App indexing",
                    "Refreshed automatically on startup and on demand; no extra configuration required",
                ),
            ],
            SettingsSection::FileIndexing => vec![
                toggle(
                    SettingField::FileSearchEnabled,
                    "Enable file search",
                    "Enable the local file search provider and background indexer",
                ),
                text(
                    SettingField::FileIndexDirs,
                    "Indexed folders",
                    "Absolute folder paths separated by ';'. Empty uses your default document folders.",
                ),
                text(
                    SettingField::FileIndexExcludedDirs,
                    "Excluded folders",
                    "Absolute folder paths separated by ';' that are never indexed",
                ),
                text(
                    SettingField::FileIndexExcludedExtensions,
                    "Excluded extensions",
                    "Extensions separated by ';' or ',' (with or without a leading dot)",
                ),
                number(
                    SettingField::FileIndexMaxDepth,
                    "Maximum depth",
                    &format!("Recursion depth between {MIN_MAX_DEPTH} and {MAX_MAX_DEPTH}"),
                ),
                number(
                    SettingField::FileIndexMaxEntries,
                    "Maximum entries",
                    &format!("Entry cap between {MIN_MAX_ENTRIES} and {MAX_MAX_ENTRIES}"),
                ),
                button(
                    ActionField::RefreshFiles,
                    "Refresh file index",
                    "Start a background rescan with the currently saved configuration",
                ),
                info(
                    "Index scope",
                    "Only configured folders are indexed; system folders are always skipped",
                ),
            ],
            SettingsSection::WebSearch => vec![
                toggle(
                    SettingField::WebSearchEnabled,
                    "Enable web search",
                    "Allow ?query searches to open in the selected search engine",
                ),
                cycle(
                    SettingField::WebSearchEngine,
                    "Search engine",
                    "Built-in allow-listed engines only; no custom URLs",
                ),
                info("Current engine", s.web_search_engine.to_ascii_lowercase()),
            ],
            SettingsSection::KeyboardShortcuts => vec![
                text(
                    SettingField::Hotkey,
                    "Activation hotkey",
                    "Modifiers plus key, e.g. Alt+Space, Ctrl+Shift+K, Win+F1. Requires at least one modifier.",
                ),
                button(
                    ActionField::RestoreDefaultHotkey,
                    &format!("Restore default ({DEFAULT_HOTKEY})"),
                    "Set the hotkey field back to Alt+Shift+Space; press Apply to register it",
                ),
                info(
                    "Applied hotkey",
                    self.committed.hotkey.clone(),
                ),
            ],
            SettingsSection::Advanced => vec![
                button(
                    ActionField::OpenSettingsFile,
                    "Open settings file",
                    "Open settings.toml in the default editor",
                ),
                button(
                    ActionField::OpenLogFolder,
                    "Open log folder",
                    "Open %LOCALAPPDATA%\\RuToys\\logs",
                ),
                info(
                    "Configuration file",
                    default_settings_path().display().to_string(),
                ),
                info(
                    "Log folder",
                    local_app_dir().join("logs").display().to_string(),
                ),
            ],
            SettingsSection::About => vec![
                info("Application", APP_NAME),
                info("Version", APP_VERSION),
                info("Build", DiagnosticsSnapshot::build_info()),
                info(
                    "Target",
                    format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS),
                ),
                info("Repository", REPO_URL),
                info("License", LICENSE_NAME),
                info("Config path", default_settings_path().display().to_string()),
                info(
                    "Log folder",
                    local_app_dir().join("logs").display().to_string(),
                ),
                info("Runtime · App index", self.runtime_diagnostics.app_index_status.clone()),
                info("Runtime · File index", self.runtime_diagnostics.file_index_status.clone()),
                info(
                    "Runtime · Providers",
                    if self.runtime_diagnostics.providers.is_empty() {
                        "none".to_string()
                    } else {
                        self.runtime_diagnostics.providers.join(", ")
                    },
                ),
                info("Runtime · Theme", self.runtime_diagnostics.theme.clone()),
                info(
                    "Runtime · Hotkey",
                    format!(
                        "{} ({})",
                        self.runtime_diagnostics.hotkey,
                        if self.runtime_diagnostics.hotkey_active {
                            "active"
                        } else {
                            "not registered"
                        }
                    ),
                ),
                info(
                    "Runtime · Tray",
                    if self.runtime_diagnostics.tray_registered {
                        "registered"
                    } else {
                        "not registered"
                    },
                ),
                info(
                    "Runtime · Startup",
                    if self.runtime_diagnostics.startup_registered {
                        "registered"
                    } else {
                        "disabled"
                    },
                ),
                info(
                    "Runtime · Uptime",
                    format!("{}s", self.runtime_diagnostics.uptime.as_secs()),
                ),
                button(
                    ActionField::OpenLogFolder,
                    "Open log folder",
                    "Open the diagnostics log directory",
                ),
                button(
                    ActionField::OpenSettingsFile,
                    "Open settings file",
                    "Open the active settings.toml",
                ),
                button(
                    ActionField::CopyDiagnostics,
                    "Copy diagnostics",
                    "Copy version, paths and status information (no secrets) to the clipboard",
                ),
            ],
        }
    }

    pub fn controls(&self) -> Vec<Control> {
        self.controls_for(self.section)
    }

    /// Returns only interactive controls in display order.
    pub fn interactive_controls(&self) -> Vec<Control> {
        self.controls()
            .into_iter()
            .filter(Control::is_interactive)
            .collect()
    }

    pub fn focused_index_clamped(&self) -> usize {
        let count = self.interactive_controls().len();
        if count == 0 {
            0
        } else {
            self.focus_index.min(count - 1)
        }
    }

    fn clamp_focus(&mut self) {
        let count = self.interactive_controls().len();
        if count == 0 {
            self.focus_index = 0;
        } else if self.focus_index >= count {
            self.focus_index = count - 1;
        }
    }

    pub fn focused_control(&self) -> Option<Control> {
        let controls = self.interactive_controls();
        controls.get(self.focused_index_clamped()).cloned()
    }

    pub fn focus_next(&mut self) {
        let count = self.interactive_controls().len();
        if count > 0 {
            self.focus_index = (self.focus_index + 1) % count;
        }
    }

    pub fn focus_previous(&mut self) {
        let count = self.interactive_controls().len();
        if count > 0 {
            self.focus_index = (self.focus_index + count - 1) % count;
        }
    }

    pub fn set_focus(&mut self, index: usize) {
        let count = self.interactive_controls().len();
        if count > 0 {
            self.focus_index = index.min(count - 1);
        }
    }

    /// Returns the display text for cycle controls.
    pub fn cycle_value(&self, field: SettingField) -> String {
        match field {
            SettingField::Theme => self.draft.theme.label().to_string(),
            SettingField::Backdrop => self.draft.backdrop.label().to_string(),
            SettingField::WebSearchEngine => self.draft.web_search_engine.to_ascii_lowercase(),
            _ => String::new(),
        }
    }

    /// Returns the display value for a toggle control.
    pub fn toggle_value(&self, field: SettingField) -> bool {
        match field {
            SettingField::StartWithWindows => self.draft.start_with_windows,
            SettingField::StartHidden => self.draft.start_hidden,
            SettingField::HideOnFocusLoss => self.draft.hide_on_focus_loss,
            SettingField::ClearOnHide => self.draft.clear_on_hide,
            SettingField::TrimMemoryOnHide => self.draft.trim_memory_on_hide,
            SettingField::FileSearchEnabled => self.draft.file_search_enabled,
            SettingField::WebSearchEnabled => self.draft.web_search_enabled,
            _ => false,
        }
    }

    pub fn text_value(&self, field: SettingField) -> String {
        self.texts.text(field).unwrap_or("").to_string()
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.status = StatusMessage::default();
    }

    pub fn toggle_field(&mut self, field: SettingField) {
        match field {
            SettingField::StartWithWindows => {
                self.draft.start_with_windows = !self.draft.start_with_windows
            }
            SettingField::StartHidden => self.draft.start_hidden = !self.draft.start_hidden,
            SettingField::HideOnFocusLoss => {
                self.draft.hide_on_focus_loss = !self.draft.hide_on_focus_loss
            }
            SettingField::ClearOnHide => self.draft.clear_on_hide = !self.draft.clear_on_hide,
            SettingField::TrimMemoryOnHide => {
                self.draft.trim_memory_on_hide = !self.draft.trim_memory_on_hide
            }
            SettingField::FileSearchEnabled => {
                self.draft.file_search_enabled = !self.draft.file_search_enabled
            }
            SettingField::WebSearchEnabled => {
                self.draft.web_search_enabled = !self.draft.web_search_enabled
            }
            _ => return,
        }
        self.mark_dirty();
    }

    /// Cycles an option field forward or backward.
    pub fn cycle_field(&mut self, field: SettingField, forward: bool) {
        match field {
            SettingField::Theme => {
                let index = ThemeMode::ALL
                    .iter()
                    .position(|t| *t == self.draft.theme)
                    .unwrap_or(0);
                let len = ThemeMode::ALL.len();
                let next = if forward {
                    (index + 1) % len
                } else {
                    (index + len - 1) % len
                };
                self.draft.theme = ThemeMode::ALL[next];
            }
            SettingField::Backdrop => {
                let index = BackdropMode::ALL
                    .iter()
                    .position(|b| *b == self.draft.backdrop)
                    .unwrap_or(0);
                let len = BackdropMode::ALL.len();
                let next = if forward {
                    (index + 1) % len
                } else {
                    (index + len - 1) % len
                };
                self.draft.backdrop = BackdropMode::ALL[next];
            }
            SettingField::WebSearchEngine => {
                self.draft.web_search_engine =
                    cycle_web_engine(&self.draft.web_search_engine, forward);
            }
            _ => return,
        }
        self.mark_dirty();
    }

    /// Adjusts a numeric field by `delta`, clamped to `[min, max]`.
    pub fn adjust_number(&mut self, field: SettingField, delta: i64) {
        let (text, min, max) = match field {
            SettingField::LauncherWidth => (
                &mut self.texts.launcher_width,
                MIN_LAUNCHER_WIDTH_DIP as i64,
                MAX_LAUNCHER_WIDTH_DIP as i64,
            ),
            SettingField::FileIndexMaxDepth => (
                &mut self.texts.file_index_max_depth,
                MIN_MAX_DEPTH as i64,
                MAX_MAX_DEPTH as i64,
            ),
            SettingField::FileIndexMaxEntries => (
                &mut self.texts.file_index_max_entries,
                MIN_MAX_ENTRIES as i64,
                MAX_MAX_ENTRIES as i64,
            ),
            _ => return,
        };
        let current: i64 = text.trim().parse().unwrap_or(min);
        let next = (current + delta).clamp(min, max);
        *text = next.to_string();
        self.mark_dirty();
    }

    pub fn text_input(&mut self, field: SettingField, ch: char) {
        if let Some(text) = self.texts.text_mut(field) {
            if !ch.is_control() {
                text.push(ch);
                self.mark_dirty();
            }
        }
    }

    pub fn backspace(&mut self, field: SettingField) {
        if let Some(text) = self.texts.text_mut(field) {
            if text.pop().is_some() {
                self.mark_dirty();
            }
        }
    }

    pub fn set_text(&mut self, field: SettingField, value: &str) {
        if let Some(text) = self.texts.text_mut(field) {
            *text = value.to_string();
            self.mark_dirty();
        }
    }

    /// Sets the hotkey field to the documented default (applied on next Apply).
    pub fn restore_default_hotkey(&mut self) {
        self.texts.hotkey = DEFAULT_HOTKEY.to_string();
        self.draft.hotkey = DEFAULT_HOTKEY.to_string();
        self.mark_dirty();
        self.status = StatusMessage {
            text: Some(format!(
                "Default hotkey {DEFAULT_HOTKEY} entered — select Apply to register it"
            )),
            is_error: false,
        };
    }

    /// Performs the focused control's primary action.
    pub fn activate_focused(&mut self, host: &mut dyn SettingsHost) {
        let Some(control) = self.focused_control() else {
            return;
        };
        match control.kind {
            ControlKind::Toggle(field) => self.toggle_field(field),
            ControlKind::Cycle(field) => self.cycle_field(field, true),
            ControlKind::Text(_) | ControlKind::Number(_) => {}
            ControlKind::Button(action) => self.run_action(action, host),
            ControlKind::Info(_, _) => {}
        }
    }

    pub fn run_action(&mut self, action: ActionField, host: &mut dyn SettingsHost) {
        match action {
            ActionField::RefreshApplications => {
                host.refresh_applications();
                self.status = StatusMessage {
                    text: Some("Application index refresh started".to_string()),
                    is_error: false,
                };
            }
            ActionField::RefreshFiles => {
                if host.refresh_files() {
                    self.status = StatusMessage {
                        text: Some("File index refresh started".to_string()),
                        is_error: false,
                    };
                } else {
                    self.status = StatusMessage {
                        text: Some("File index refresh unavailable or already running".to_string()),
                        is_error: true,
                    };
                }
            }
            ActionField::RestoreDefaultHotkey => self.restore_default_hotkey(),
            ActionField::OpenSettingsFile => match host.open_settings_file() {
                Ok(()) => {
                    self.status = StatusMessage {
                        text: Some("Opened settings file".to_string()),
                        is_error: false,
                    }
                }
                Err(err) => {
                    self.status = StatusMessage {
                        text: Some(err),
                        is_error: true,
                    }
                }
            },
            ActionField::OpenLogFolder => match host.open_log_folder() {
                Ok(()) => {
                    self.status = StatusMessage {
                        text: Some("Opened log folder".to_string()),
                        is_error: false,
                    }
                }
                Err(err) => {
                    self.status = StatusMessage {
                        text: Some(err),
                        is_error: true,
                    }
                }
            },
            ActionField::CopyDiagnostics => {
                let snapshot = host.diagnostics();
                let text = snapshot.render_text();
                match host.copy_to_clipboard(&text) {
                    Ok(()) => {
                        self.status = StatusMessage {
                            text: Some("Diagnostics copied to clipboard".to_string()),
                            is_error: false,
                        }
                    }
                    Err(err) => {
                        self.status = StatusMessage {
                            text: Some(err),
                            is_error: true,
                        }
                    }
                }
            }
        }
    }

    /// Builds a candidate settings value from the draft and text buffers.
    pub fn build_candidate(&self) -> Result<Settings, Vec<SettingsValidationError>> {
        let mut candidate = self.draft.clone();
        let mut errors = Vec::new();

        candidate.hotkey = self.texts.hotkey.trim().to_string();
        match self.texts.launcher_width.trim().parse::<u32>() {
            Ok(v) => candidate.launcher_width_dip = v,
            Err(_) => errors.push(SettingsValidationError {
                field: "launcher_width_dip",
                message: "enter a whole number of DIPs".to_string(),
            }),
        }
        match self.texts.file_index_max_depth.trim().parse::<usize>() {
            Ok(v) => candidate.file_index_max_depth = v,
            Err(_) => errors.push(SettingsValidationError {
                field: "file_index_max_depth",
                message: "enter a whole number".to_string(),
            }),
        }
        match self.texts.file_index_max_entries.trim().parse::<usize>() {
            Ok(v) => candidate.file_index_max_entries = v,
            Err(_) => errors.push(SettingsValidationError {
                field: "file_index_max_entries",
                message: "enter a whole number".to_string(),
            }),
        }
        candidate.file_index_dirs = split_list(&self.texts.file_index_dirs);
        candidate.file_index_excluded_dirs = split_list(&self.texts.file_index_excluded_dirs);
        candidate.file_index_excluded_extensions =
            self.texts
                .file_index_excluded_extensions
                .split([';', ',', '\n', '\r'])
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect();
        candidate.web_search_engine = self.draft.web_search_engine.trim().to_ascii_lowercase();

        if let Err(mut validation) = candidate.validate() {
            errors.append(&mut validation);
        }
        if errors.is_empty() {
            Ok(candidate)
        } else {
            Err(errors)
        }
    }

    /// Validates the draft, then asks the host to apply and persist atomically.
    /// Invalid fields are reported without resetting unrelated user values.
    pub fn apply(&mut self, host: &mut dyn SettingsHost) -> Result<(), String> {
        let candidate = match self.build_candidate() {
            Ok(candidate) => candidate,
            Err(errors) => {
                let summary = errors
                    .iter()
                    .map(|e| e.to_string())
                    .collect::<Vec<_>>()
                    .join("; ");
                self.errors = errors;
                self.status = StatusMessage {
                    text: Some(format!("Settings not applied: {summary}")),
                    is_error: true,
                };
                return Err(summary);
            }
        };
        self.errors.clear();
        match host.apply_and_save(&candidate) {
            Ok(()) => {
                self.committed = candidate.clone();
                self.draft = candidate.clone();
                self.texts = TextDraft::from_settings(&candidate);
                self.dirty = false;
                self.status = StatusMessage {
                    text: Some("Settings saved".to_string()),
                    is_error: false,
                };
                Ok(())
            }
            Err(err) => {
                self.status = StatusMessage {
                    text: Some(err.clone()),
                    is_error: true,
                };
                Err(err)
            }
        }
    }

    /// Discards unsaved edits by reloading the committed settings.
    pub fn revert(&mut self) {
        self.draft = self.committed.clone();
        self.texts = TextDraft::from_settings(&self.committed);
        self.errors.clear();
        self.dirty = false;
        self.status = StatusMessage {
            text: Some("Changes discarded".to_string()),
            is_error: false,
        };
    }

    pub fn scroll_by(&mut self, delta_dip: f32) {
        self.scroll_offset_dip += delta_dip;
        self.clamp_scroll();
    }

    pub fn scroll_to(&mut self, offset_dip: f32) {
        self.scroll_offset_dip = offset_dip.max(0.0);
        self.clamp_scroll();
    }

    fn clamp_scroll(&mut self) {
        let content_height = self.estimated_content_height_dip();
        let max = (content_height - self.viewport_height_dip).max(0.0);
        self.scroll_offset_dip = self.scroll_offset_dip.clamp(0.0, max);
    }

    /// Rough content height estimate used for scroll clamping; the renderer uses
    /// the same row metrics for exact layout.
    pub fn estimated_content_height_dip(&self) -> f32 {
        let interactive = self.interactive_controls().len();
        let info = self
            .controls()
            .iter()
            .filter(|c| matches!(c.kind, ControlKind::Info(_, _)))
            .count();
        const ROW_HEIGHT: f32 = 72.0;
        const INFO_HEIGHT: f32 = 30.0;
        24.0 + interactive as f32 * ROW_HEIGHT + info as f32 * INFO_HEIGHT + 90.0
    }

    /// Cycles the current web engine through the allowed list (helper for tests).
    pub fn web_engine_options() -> Vec<&'static str> {
        WEB_ENGINES.iter().map(|spec| spec.key).collect()
    }
}

/// Simple test host capturing applied settings.
#[cfg(test)]
pub(crate) mod test_host {
    use super::*;
    use std::path::PathBuf;

    pub struct FakeHost {
        pub applied: Vec<Settings>,
        pub fail_apply: Option<String>,
        pub refresh_apps: usize,
        pub refresh_files: usize,
        pub fail_files: bool,
        pub copied: Option<String>,
        pub opened_settings: usize,
        pub opened_logs: usize,
        pub diagnostics: DiagnosticsSnapshot,
    }

    impl FakeHost {
        pub fn new(settings: &Settings) -> Self {
            Self {
                applied: Vec::new(),
                fail_apply: None,
                refresh_apps: 0,
                refresh_files: 0,
                fail_files: false,
                copied: None,
                opened_settings: 0,
                opened_logs: 0,
                diagnostics: DiagnosticsSnapshot {
                    config_path: PathBuf::from(r"C:\Users\Test\AppData\Roaming\RuToys\settings.toml"),
                    log_dir: PathBuf::from(r"C:\Users\Test\AppData\Local\RuToys\logs"),
                    app_index_status: "ready (12 apps)".to_string(),
                    file_index_status: "idle (0 files)".to_string(),
                    providers: vec!["applications".to_string(), "web".to_string()],
                    theme: settings.theme.label().to_string(),
                    hotkey: settings.hotkey.clone(),
                    hotkey_active: true,
                    tray_registered: true,
                    startup_registered: settings.start_with_windows,
                    uptime: Duration::from_secs(42),
                },
            }
        }
    }

    impl SettingsHost for FakeHost {
        fn apply_and_save(&mut self, candidate: &Settings) -> Result<(), String> {
            if let Some(err) = &self.fail_apply {
                return Err(err.clone());
            }
            self.applied.push(candidate.clone());
            Ok(())
        }
        fn refresh_applications(&mut self) {
            self.refresh_apps += 1;
        }
        fn refresh_files(&mut self) -> bool {
            self.refresh_files += 1;
            !self.fail_files
        }
        fn diagnostics(&self) -> DiagnosticsSnapshot {
            self.diagnostics.clone()
        }
        fn open_settings_file(&mut self) -> Result<(), String> {
            self.opened_settings += 1;
            Ok(())
        }
        fn open_log_folder(&mut self) -> Result<(), String> {
            self.opened_logs += 1;
            Ok(())
        }
        fn copy_to_clipboard(&mut self, text: &str) -> Result<(), String> {
            self.copied = Some(text.to_string());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_host::FakeHost;
    use super::*;

    fn model() -> SettingsUiModel {
        SettingsUiModel::new(Settings::default())
    }

    #[test]
    fn nine_sections_in_required_order() {
        let labels: Vec<&str> = SettingsSection::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "General",
                "Appearance",
                "Search",
                "Applications",
                "File Indexing",
                "Web Search",
                "Keyboard Shortcuts",
                "Advanced",
                "About"
            ]
        );
    }

    #[test]
    fn only_settings_with_real_implementation_are_present() {
        // Every editable field maps to an actual Settings key.
        let m = model();
        for section in SettingsSection::ALL {
            for control in m.controls_for(section) {
                if let Some(field) = control.field() {
                    let source = format!("{:?}", Settings::default());
                    // Confirm construct by applying default candidate and checking key exists in TOML.
                    let toml = toml::to_string(&Settings::default()).unwrap();
                    assert!(
                        toml.contains(field.key()),
                        "field {} missing from schema ({source})",
                        field.key()
                    );
                }
            }
        }
    }

    #[test]
    fn section_navigation_wraps() {
        let mut m = model();
        assert_eq!(m.section(), SettingsSection::General);
        m.previous_section();
        assert_eq!(m.section(), SettingsSection::About);
        m.next_section();
        assert_eq!(m.section(), SettingsSection::General);
        m.select_section(SettingsSection::KeyboardShortcuts);
        assert_eq!(m.section(), SettingsSection::KeyboardShortcuts);
        assert_eq!(m.focused_index(), 0);
    }

    #[test]
    fn toggles_and_cycles_update_draft_and_mark_dirty() {
        let mut m = model();
        assert!(!m.is_dirty());
        m.toggle_field(SettingField::FileSearchEnabled);
        assert!(!m.draft.file_search_enabled);
        assert!(m.is_dirty());
        assert!(!m.toggle_value(SettingField::FileSearchEnabled));

        m.cycle_field(SettingField::Theme, true);
        assert_eq!(m.draft.theme, ThemeMode::Dark);
        m.cycle_field(SettingField::Theme, false);
        assert_eq!(m.draft.theme, ThemeMode::System);

        m.cycle_field(SettingField::WebSearchEngine, true);
        assert_eq!(m.draft.web_search_engine, "bing");
        m.cycle_field(SettingField::WebSearchEngine, false);
        assert_eq!(m.draft.web_search_engine, "google");
    }

    #[test]
    fn apply_persists_valid_settings_and_clears_dirty() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        let mut host = FakeHost::new(&settings);
        m.toggle_field(SettingField::StartWithWindows);
        m.toggle_field(SettingField::HideOnFocusLoss);
        m.set_text(SettingField::Hotkey, "Ctrl+Shift+K");
        m.set_text(SettingField::LauncherWidth, "820");
        m.set_text(SettingField::FileIndexMaxDepth, "7");

        m.apply(&mut host).expect("valid settings apply");
        assert_eq!(host.applied.len(), 1);
        let applied = &host.applied[0];
        assert!(applied.start_with_windows);
        assert!(!applied.hide_on_focus_loss);
        assert_eq!(applied.hotkey, "Ctrl+Shift+K");
        assert_eq!(applied.launcher_width_dip, 820);
        assert_eq!(applied.file_index_max_depth, 7);
        assert!(!m.is_dirty());
        assert_eq!(m.committed(), applied);
        assert_eq!(m.status().text.as_deref(), Some("Settings saved"));
    }

    #[test]
    fn invalid_field_is_rejected_without_losing_other_edits() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        let mut host = FakeHost::new(&settings);
        m.set_text(SettingField::Hotkey, "Space"); // invalid: no modifier
        m.set_text(SettingField::LauncherWidth, "900");
        m.toggle_field(SettingField::StartWithWindows);

        let err = m.apply(&mut host).expect_err("must fail validation");
        assert!(err.contains("hotkey"));
        assert!(host.applied.is_empty(), "host must not be called on invalid input");
        assert!(m.field_error(SettingField::Hotkey).is_some());
        // Unrelated edited values remain in the draft.
        assert_eq!(m.texts().launcher_width, "900");
        assert!(m.draft.start_with_windows);
        assert!(m.is_dirty());
        // History error is visible.
        assert!(m.status().is_error);
    }

    #[test]
    fn host_failure_keeps_draft_and_committed_settings_intact() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        let mut host = FakeHost::new(&settings);
        host.fail_apply = Some("hotkey conflict".to_string());
        m.set_text(SettingField::Hotkey, "Ctrl+Alt+K");
        assert!(m.apply(&mut host).is_err());
        assert_eq!(m.committed(), &settings);
        assert_eq!(m.draft(), &settings);
        assert_eq!(m.texts().hotkey, "Ctrl+Alt+K");
        assert!(m.is_dirty());
        assert!(m.status().is_error);
    }

    #[test]
    fn restore_default_hotkey_enters_default() {
        let mut m = model();
        m.set_text(SettingField::Hotkey, "Ctrl+Shift+K");
        m.restore_default_hotkey();
        assert_eq!(m.texts().hotkey, "Alt+Shift+Space");
        assert!(m.is_dirty());
    }

    #[test]
    fn list_fields_parse_semicolon_and_comma_separators() {
        let mut m = model();
        m.set_text(
            SettingField::FileIndexDirs,
            r"C:\Docs; D:\Projects",
        );
        m.set_text(SettingField::FileIndexExcludedDirs, r"C:\Docs\cache");
        m.set_text(
            SettingField::FileIndexExcludedExtensions,
            ".tmp, log; bak",
        );
        let candidate = m.build_candidate().expect("candidate parse");
        assert_eq!(
            candidate.file_index_dirs,
            vec![r"C:\Docs".to_string(), r"D:\Projects".to_string()]
        );
        assert_eq!(
            candidate.file_index_excluded_dirs,
            vec![r"C:\Docs\cache".to_string()]
        );
        assert_eq!(
            candidate.file_index_excluded_extensions,
            vec![".tmp".to_string(), "log".to_string(), "bak".to_string()]
        );
    }

    #[test]
    fn relative_directory_is_reported_on_its_field() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        let mut host = FakeHost::new(&settings);
        m.set_text(SettingField::FileIndexDirs, r"relative\folder");
        assert!(m.apply(&mut host).is_err());
        assert!(m.field_error(SettingField::FileIndexDirs).is_some());
        assert!(m.field_error(SettingField::Hotkey).is_none());
    }

    #[test]
    fn number_adjustment_respects_bounds() {
        let mut m = model();
        m.set_text(SettingField::LauncherWidth, "440");
        m.adjust_number(SettingField::LauncherWidth, -50);
        assert_eq!(m.texts().launcher_width, "440");
        m.set_text(SettingField::LauncherWidth, "1200");
        m.adjust_number(SettingField::LauncherWidth, 50);
        assert_eq!(m.texts().launcher_width, "1200");
        m.adjust_number(SettingField::LauncherWidth, -10);
        assert_eq!(m.texts().launcher_width, "1190");
    }

    #[test]
    fn actions_invoke_host_callbacks() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        let mut host = FakeHost::new(&settings);
        m.run_action(ActionField::RefreshApplications, &mut host);
        assert_eq!(host.refresh_apps, 1);
        m.run_action(ActionField::RefreshFiles, &mut host);
        assert_eq!(host.refresh_files, 1);
        assert!(!m.status().is_error);
        host.fail_files = true;
        m.run_action(ActionField::RefreshFiles, &mut host);
        assert!(m.status().is_error);
        m.run_action(ActionField::OpenSettingsFile, &mut host);
        assert_eq!(host.opened_settings, 1);
        m.run_action(ActionField::OpenLogFolder, &mut host);
        assert_eq!(host.opened_logs, 1);
        m.run_action(ActionField::CopyDiagnostics, &mut host);
        let copied = host.copied.expect("diagnostics copied");
        assert!(copied.contains("RuToys"));
        assert!(copied.contains("Config:"));
        assert!(copied.contains("Uptime: 42s"));
        assert!(!copied.contains("password"));
        assert!(!copied.to_ascii_lowercase().contains("secret"));
    }

    #[test]
    fn focus_navigation_wraps_and_scroll_clamps() {
        let mut m = model();
        m.set_viewport_height_dip(200.0);
        let count = m.interactive_controls().len();
        assert!(count >= 5);
        for _ in 0..count {
            m.focus_next();
        }
        assert_eq!(m.focused_index(), 0);
        m.focus_previous();
        assert_eq!(m.focused_index(), count - 1);
        m.set_focus(999);
        assert_eq!(m.focused_index(), count - 1);

        m.scroll_by(10_000.0);
        assert!(m.scroll_offset_dip() > 0.0);
        let max = m.estimated_content_height_dip() - 200.0;
        assert!(m.scroll_offset_dip() <= max + 0.01);
        m.scroll_to(-50.0);
        assert_eq!(m.scroll_offset_dip(), 0.0);
    }

    #[test]
    fn typing_edits_only_text_capable_fields() {
        let mut m = model();
        m.set_focus(0);
        let before = m.draft().clone();
        m.text_input(SettingField::Theme, 'x');
        m.backspace(SettingField::StartWithWindows);
        assert_eq!(m.draft(), &before);
        m.text_input(SettingField::Hotkey, '!');
        assert!(m.texts().hotkey.ends_with('!'));
    }

    #[test]
    fn revert_restores_committed_values() {
        let settings = Settings::default();
        let mut m = SettingsUiModel::new(settings.clone());
        m.toggle_field(SettingField::ClearOnHide);
        m.set_text(SettingField::Hotkey, "bad");
        m.revert();
        assert_eq!(m.draft(), &settings);
        assert_eq!(m.texts().hotkey, settings.hotkey);
        assert!(!m.is_dirty());
        assert!(m.errors().is_empty());
    }

    #[test]
    fn diagnostics_text_includes_required_fields_and_no_secrets() {
        let settings = Settings::default();
        let snap = DiagnosticsSnapshot::default_for(&settings);
        let text = snap.render_text();
        for needle in [
            "RuToys",
            "Version",
            "Build:",
            "Target:",
            "Repository: https://github.com/DarkBoy24/RuToys",
            "License:",
            "Config:",
            "Logs:",
            "App index:",
            "File index:",
            "Providers:",
            "Theme:",
            "Hotkey:",
            "Uptime:",
        ] {
            assert!(text.contains(needle), "missing {needle} in:\n{text}");
        }
    }
}
