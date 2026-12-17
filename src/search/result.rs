//! Structured, cheaply cloneable search result model.

use std::path::PathBuf;
use std::sync::Arc;

/// Stable identifier of a search provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProviderId(pub &'static str);

impl ProviderId {
    pub const APPLICATIONS: Self = Self("applications");
    pub const CALCULATOR: Self = Self("calculator");
    pub const SETTINGS: Self = Self("settings");
    pub const COMMANDS: Self = Self("commands");
    pub const FILES: Self = Self("files");
    pub const WEB: Self = Self("web");

    #[inline]
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// High-level category of a search result, used for presentation and key handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultKind {
    Application,
    Calculator,
    CalculatorError,
    Settings,
    SettingsEdit,
    Command,
    File,
    Folder,
    Web,
}

/// Stable per-provider result identity used for deduplication.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResultId {
    pub provider: ProviderId,
    pub key: Arc<str>,
}

impl ResultId {
    pub fn new(provider: ProviderId, key: impl Into<Arc<str>>) -> Self {
        Self {
            provider,
            key: key.into(),
        }
    }
}

/// Cache key for an extracted icon (typically a shortcut or executable path).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconKey(pub Arc<str>);

/// Restricted set of built-in commands. Only these identifiers can ever be executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CommandId {
    RefreshApplications,
    RefreshFiles,
    OpenSettingsFile,
    OpenLogFolder,
    CopyVersion,
    Quit,
    Shutdown,
    Restart,
    EmptyRecycleBin,
}

impl CommandId {
    /// Stable wire/identifier string, also used as the result key.
    pub const fn key(self) -> &'static str {
        match self {
            Self::RefreshApplications => "refresh-applications",
            Self::RefreshFiles => "refresh-files",
            Self::OpenSettingsFile => "open-settings-file",
            Self::OpenLogFolder => "open-log-folder",
            Self::CopyVersion => "copy-version",
            Self::Quit => "quit",
            Self::Shutdown => "shutdown",
            Self::Restart => "restart",
            Self::EmptyRecycleBin => "empty-recycle-bin",
        }
    }
}

/// Action attached to a result. Executing an action always requires deliberate selection.
#[derive(Debug, Clone)]
pub enum Action {
    None,
    /// Launch a validated `.lnk` shortcut from a trusted Start Menu / Desktop root.
    LaunchShortcut(Arc<PathBuf>),
    /// Launch a validated executable discovered from registered App Paths.
    LaunchExecutable(Arc<PathBuf>),
    /// Open a validated, allow-listed Windows settings URI.
    OpenUri(Arc<str>),
    /// Copy text to the clipboard.
    CopyText(Arc<str>),
    /// Execute a registered built-in command.
    RunCommand(CommandId),
    /// Open a validated existing file or directory with its default shell handler.
    OpenFile(Arc<PathBuf>),
    /// Open Explorer with the validated file or directory selected.
    OpenContainingFolder(Arc<PathBuf>),
    /// Open a trusted, allow-listed web search URL in the default browser.
    OpenWebSearch(Arc<str>),
}

/// A single search result passed between provider threads and the UI.
#[derive(Debug, Clone)]
pub struct SearchResult {
    pub id: ResultId,
    pub title: Arc<str>,
    pub subtitle: Arc<str>,
    pub provider: ProviderId,
    pub kind: ResultKind,
    pub icon: Option<IconKey>,
    pub score: f32,
    pub action: Action,
}

impl SearchResult {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        provider: ProviderId,
        key: impl Into<Arc<str>>,
        title: impl Into<Arc<str>>,
        subtitle: impl Into<Arc<str>>,
        kind: ResultKind,
        score: f32,
        action: Action,
    ) -> Self {
        Self {
            id: ResultId::new(provider, key),
            title: title.into(),
            subtitle: subtitle.into(),
            provider,
            kind,
            icon: None,
            score: if score.is_finite() { score } else { 0.0 },
            action,
        }
    }

    pub fn with_icon(mut self, icon: IconKey) -> Self {
        self.icon = Some(icon);
        self
    }
}
