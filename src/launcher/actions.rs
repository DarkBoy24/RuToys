//! Action validation and execution for selected search results.
//!
//! Every result action is validated immediately before execution:
//! - shortcuts must be `.lnk` files under trusted Start Menu / Desktop roots,
//! - executables must be existing `.exe` / `.com` files,
//! - settings URIs must be on the provider's exact allowlist,
//! - commands are restricted to the registered [`CommandId`] enum.

use std::fs;
use std::path::{Path, PathBuf};

use tracing::{info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use crate::providers::commands::validate_command_id;
use crate::providers::settings::supported_uris;
use crate::search::launch::{LaunchError, validate_executable, validate_shortcut, validate_uri};
use crate::search::result::{Action, CommandId};
use crate::settings::storage::default_settings_path;
use crate::utils::{copy_text_to_clipboard, local_app_dir, to_wide_null};

/// Validates a shell-backed action and returns the exact target string to pass to
/// `ShellExecuteW`, or `Ok(None)` for non-shell actions (copy / command / none).
pub fn resolve_shell_target(
    action: &Action,
    trusted_roots: &[PathBuf],
) -> Result<Option<String>, LaunchError> {
    match action {
        Action::LaunchShortcut(path) => {
            let canonical = validate_shortcut(path, trusted_roots)?;
            Ok(Some(canonical.to_string_lossy().into_owned()))
        }
        Action::LaunchExecutable(path) => {
            let canonical = validate_executable(path)?;
            Ok(Some(canonical.to_string_lossy().into_owned()))
        }
        Action::OpenUri(uri) => {
            let allowlist = supported_uris();
            validate_uri(uri, &allowlist)?;
            Ok(Some(uri.to_string()))
        }
        Action::None | Action::CopyText(_) | Action::RunCommand(_) => Ok(None),
    }
}

/// Opens a validated target using the Windows shell.
pub fn shell_open(target: &str) -> Result<(), String> {
    let wide = to_wide_null(target);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed with code {code}"))
    }
}

/// Result of executing a result action. The caller decides whether to hide the launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// A shell target was launched.
    Launched,
    /// Text was copied to the clipboard.
    Copied,
    /// The command was handled (refresh, open file, quit, ...).
    CommandExecuted,
    /// Nothing to do (e.g. calculator error row).
    NoOp,
    /// The action was rejected or failed; includes a short reason for logging.
    Rejected(String),
}

/// Executes a selected result's action after validating it.
///
/// `app_index` is only used by the refresh command; `hwnd` is the launcher window
/// that owns any clipboard operation.
pub fn execute_action(
    hwnd: HWND,
    action: &Action,
    trusted_roots: &[PathBuf],
    refresh_applications: Option<&dyn Fn()>,
) -> ActionOutcome {
    match action {
        Action::None => ActionOutcome::NoOp,
        Action::CopyText(text) => {
            if copy_text_to_clipboard(Some(hwnd), text).is_ok() {
                ActionOutcome::Copied
            } else {
                ActionOutcome::Rejected("clipboard copy failed".to_string())
            }
        }
        Action::RunCommand(id) => execute_command(hwnd, *id, refresh_applications),
        Action::LaunchShortcut(_) | Action::LaunchExecutable(_) | Action::OpenUri(_) => {
            match resolve_shell_target(action, trusted_roots) {
                Ok(Some(target)) => match shell_open(&target) {
                    Ok(()) => ActionOutcome::Launched,
                    Err(err) => ActionOutcome::Rejected(err),
                },
                Ok(None) => ActionOutcome::NoOp,
                Err(err) => {
                    warn!(error = %err, "Rejected launch target");
                    ActionOutcome::Rejected(err.to_string())
                }
            }
        }
    }
}

fn execute_command(
    hwnd: HWND,
    id: CommandId,
    refresh_applications: Option<&dyn Fn()>,
) -> ActionOutcome {
    if !validate_command_id(id) {
        return ActionOutcome::Rejected("unknown command".to_string());
    }
    match id {
        CommandId::RefreshApplications => {
            if let Some(refresh) = refresh_applications {
                refresh();
                info!("Application index refresh requested from command palette");
            }
            ActionOutcome::CommandExecuted
        }
        CommandId::OpenSettingsFile => {
            let path = default_settings_path();
            match open_existing(&path) {
                Ok(()) => ActionOutcome::CommandExecuted,
                Err(err) => ActionOutcome::Rejected(err),
            }
        }
        CommandId::OpenLogFolder => {
            let dir = local_app_dir().join("logs");
            let _ = fs::create_dir_all(&dir);
            match open_existing(&dir) {
                Ok(()) => ActionOutcome::CommandExecuted,
                Err(err) => ActionOutcome::Rejected(err),
            }
        }
        CommandId::CopyVersion => {
            let version = format!("RuToys {}", env!("CARGO_PKG_VERSION"));
            if copy_text_to_clipboard(Some(hwnd), &version).is_ok() {
                ActionOutcome::Copied
            } else {
                ActionOutcome::Rejected("clipboard copy failed".to_string())
            }
        }
        CommandId::Quit => {
            crate::launcher::window::request_quit(hwnd);
            ActionOutcome::CommandExecuted
        }
    }
}

fn open_existing(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("path does not exist: {}", path.display()));
    }
    shell_open(&path.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_actions_test_{label}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn rejects_invalid_launch_targets_before_shell() {
        let root = temp_root("root");
        let outside = temp_root("outside");
        let valid_lnk = root.join("App.lnk");
        fs::write(&valid_lnk, b"x").unwrap();
        let outside_lnk = outside.join("Evil.lnk");
        fs::write(&outside_lnk, b"x").unwrap();
        let script = root.join("run.cmd");
        fs::write(&script, b"@echo off").unwrap();

        // Valid trusted shortcut resolves to its canonical path.
        let resolved = resolve_shell_target(
            &Action::LaunchShortcut(valid_lnk.clone().into()),
            std::slice::from_ref(&root),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            resolved.to_lowercase(),
            fs::canonicalize(&valid_lnk)
                .unwrap()
                .to_string_lossy()
                .to_lowercase()
        );

        // Outside trusted roots, wrong extension, missing and non-absolute targets are rejected.
        for action in [
            Action::LaunchShortcut(outside_lnk.into()),
            Action::LaunchShortcut(script.clone().into()),
            Action::LaunchShortcut(root.join("missing.lnk").into()),
            Action::LaunchShortcut(PathBuf::from("relative.lnk").into()),
            Action::LaunchExecutable(script.into()),
            Action::OpenUri("shell:startup".into()),
            Action::OpenUri("ms-settings:display;calc".into()),
            Action::OpenUri("https://example.com".into()),
        ] {
            assert!(
                resolve_shell_target(&action, std::slice::from_ref(&root)).is_err(),
                "action should be rejected: {action:?}"
            );
        }

        // Valid allow-listed settings URI resolves unchanged.
        let resolved = resolve_shell_target(&Action::OpenUri("ms-settings:display".into()), &[])
            .unwrap()
            .unwrap();
        assert_eq!(resolved, "ms-settings:display");

        // Non-shell actions produce no shell target.
        assert_eq!(
            resolve_shell_target(&Action::CopyText("4".into()), &[]).unwrap(),
            None
        );
        assert_eq!(resolve_shell_target(&Action::None, &[]).unwrap(), None);

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }
}
