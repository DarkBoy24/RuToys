//! Built-in search providers: applications, calculator, Windows Settings and commands.

pub mod applications;
pub mod calculator;
pub mod commands;
pub mod files;
pub mod settings;
pub mod web;

pub use applications::{AppEntry, ApplicationIndex, ApplicationProvider};
pub use calculator::CalculatorProvider;
pub use commands::{COMMANDS, CommandProvider};
pub use files::FileProvider;
pub use settings::{SETTINGS, SettingsProvider};
pub use web::{DEFAULT_WEB_ENGINE, WEB_ENGINES, WebEngineSpec, WebProvider};
