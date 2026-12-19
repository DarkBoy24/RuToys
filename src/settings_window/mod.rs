//! Native settings window: pure UI model, Direct2D renderer and Win32 window.
//!
//! The module is deliberately split so that all state transitions (validation,
//! apply/revert, diagnostics) can be tested without a live window, while the
//! Win32 layer only translates messages into model operations.

pub mod model;
pub mod renderer;
pub mod window;

pub use model::{
    ActionField, Control, ControlKind, DiagnosticsSnapshot, SettingField, SettingsHost,
    SettingsSection, SettingsUiModel, StatusMessage, TextDraft, APP_NAME, APP_VERSION,
    LICENSE_NAME, REPO_URL,
};
pub use renderer::{
    compute_layout, hit_test, SettingsHit, SettingsLayout, SettingsRenderer, FOOTER_HEIGHT_DIP,
    HEADER_HEIGHT_DIP, MIN_WINDOW_HEIGHT_DIP, MIN_WINDOW_WIDTH_DIP, SIDEBAR_WIDTH_DIP,
};
pub use window::SettingsWindow;
