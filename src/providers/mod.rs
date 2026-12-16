//! Built-in search providers: applications, calculator, Windows Settings and commands.

pub mod applications;
pub mod calculator;
pub mod commands;
pub mod settings;

pub use applications::{AppEntry, ApplicationIndex, ApplicationProvider};
pub use calculator::CalculatorProvider;
pub use commands::{COMMANDS, CommandProvider};
pub use settings::{SETTINGS, SettingsProvider};
