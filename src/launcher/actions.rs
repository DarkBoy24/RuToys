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
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
    SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Shutdown::{
    EWX_FORCEIFHUNG, EWX_REBOOT, EWX_SHUTDOWN, ExitWindowsEx, SHTDN_REASON_FLAG_PLANNED,
    SHTDN_REASON_MAJOR_APPLICATION, SHTDN_REASON_MINOR_OTHER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{
    SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHEmptyRecycleBinW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

use crate::providers::commands::validate_command_id;
use crate::providers::settings::supported_uris;
use crate::search::launch::{
    LaunchError, validate_executable, validate_file_target, validate_shortcut, validate_uri,
    validate_web_search_url,
};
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
        Action::OpenFile(path) => {
            let canonical = validate_file_target(path)?;
            Ok(Some(canonical.to_string_lossy().into_owned()))
        }
        // Revealing a file needs `/select,<path>` shell parameters and is handled
        // separately in `execute_action`.
        Action::OpenContainingFolder(_) => Ok(None),
        Action::OpenWebSearch(url) => {
            validate_web_search_url(url)?;
            Ok(Some(url.to_string()))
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
    /// Informational message to show on the launcher footer without hiding.
    Status(String),
    /// Nothing to do (e.g. calculator error row).
    NoOp,
    /// The action was rejected or failed; includes a short reason for logging.
    Rejected(String),
}

/// Callbacks required by actions that trigger background work in the app.
pub struct ActionContext<'a> {
    pub trusted_roots: &'a [PathBuf],
    pub refresh_applications: Option<&'a dyn Fn()>,
    /// Returns `true` when a file-index scan was actually started.
    pub refresh_files: Option<&'a dyn Fn() -> bool>,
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
    execute_action_with_context(
        hwnd,
        action,
        ActionContext {
            trusted_roots,
            refresh_applications,
            refresh_files: None,
        },
    )
}

/// Executes an action with the full set of application callbacks.
pub fn execute_action_with_context(
    hwnd: HWND,
    action: &Action,
    ctx: ActionContext<'_>,
) -> ActionOutcome {
    let trusted_roots = ctx.trusted_roots;
    match action {
        Action::None => ActionOutcome::NoOp,
        Action::CopyText(text) => {
            if copy_text_to_clipboard(Some(hwnd), text).is_ok() {
                ActionOutcome::Copied
            } else {
                ActionOutcome::Rejected("clipboard copy failed".to_string())
            }
        }
        Action::RunCommand(id) => {
            execute_command(hwnd, *id, ctx.refresh_applications, ctx.refresh_files)
        }
        Action::OpenContainingFolder(path) => match validate_file_target(path) {
            Ok(canonical) => match reveal_in_explorer(&canonical) {
                Ok(()) => ActionOutcome::Launched,
                Err(err) => ActionOutcome::Rejected(err),
            },
            Err(err) => {
                warn!(error = %err, "Rejected containing-folder target");
                ActionOutcome::Rejected(err.to_string())
            }
        },
        Action::LaunchShortcut(_)
        | Action::LaunchExecutable(_)
        | Action::OpenUri(_)
        | Action::OpenFile(_)
        | Action::OpenWebSearch(_) => match resolve_shell_target(action, trusted_roots) {
            Ok(Some(target)) => match shell_open(&target) {
                Ok(()) => ActionOutcome::Launched,
                Err(err) => ActionOutcome::Rejected(err),
            },
            Ok(None) => ActionOutcome::NoOp,
            Err(err) => {
                warn!(error = %err, "Rejected launch target");
                ActionOutcome::Rejected(err.to_string())
            }
        },
    }
}

/// Opens Explorer with the given file or folder selected.
fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    let parameters = format!("/select,\"{}\"", path.display());
    let file = to_wide_null("explorer.exe");
    let params = to_wide_null(&parameters);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW explorer failed with code {code}"))
    }
}

fn execute_command(
    hwnd: HWND,
    id: CommandId,
    refresh_applications: Option<&dyn Fn()>,
    refresh_files: Option<&dyn Fn() -> bool>,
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
        CommandId::RefreshFiles => match refresh_files {
            Some(refresh) if refresh() => {
                ActionOutcome::Status("File index refresh started".to_string())
            }
            Some(_) => ActionOutcome::Rejected(
                "File index refresh could not start (disabled or already running)".to_string(),
            ),
            None => ActionOutcome::Rejected("File index is not available".to_string()),
        },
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
        CommandId::Shutdown => request_system_power(false),
        CommandId::Restart => request_system_power(true),
        CommandId::EmptyRecycleBin => empty_recycle_bin(),
    }
}

/// Enables `SeShutdownPrivilege` for the current process token without elevation.
fn enable_shutdown_privilege() -> Result<(), String> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &raw mut token,
        )
    }
    .map_err(|err| format!("OpenProcessToken failed: {err}"))?;

    let result = (|| -> Result<(), String> {
        let mut luid = LUID::default();
        unsafe { LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &raw mut luid) }
            .map_err(|err| format!("LookupPrivilegeValueW failed: {err}"))?;
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        unsafe { AdjustTokenPrivileges(token, false, Some(&raw const privileges), 0, None, None) }
            .map_err(|err| format!("AdjustTokenPrivileges failed: {err}"))?;
        // AdjustTokenPrivileges can succeed while leaving the privilege unassigned.
        let last = unsafe { GetLastError() };
        if last != ERROR_SUCCESS {
            return Err(format!(
                "AdjustTokenPrivileges did not enable privilege: {last:?}"
            ));
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseHandle(token);
    }
    result
}

fn request_system_power(restart: bool) -> ActionOutcome {
    if let Err(err) = enable_shutdown_privilege() {
        return ActionOutcome::Rejected(format!("system power action unavailable: {err}"));
    }
    let flags = if restart { EWX_REBOOT } else { EWX_SHUTDOWN } | EWX_FORCEIFHUNG;
    let reason =
        SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED;
    match unsafe { ExitWindowsEx(flags, reason) } {
        Ok(()) => ActionOutcome::Status(if restart {
            "Restarting Windows…".to_string()
        } else {
            "Shutting down Windows…".to_string()
        }),
        Err(err) => ActionOutcome::Rejected(format!(
            "{} failed: {err} (the action may have been denied by the system)",
            if restart { "Restart" } else { "Shut down" }
        )),
    }
}

fn empty_recycle_bin() -> ActionOutcome {
    let flags = SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND;
    match unsafe { SHEmptyRecycleBinW(None, PCWSTR::null(), flags) } {
        Ok(()) => ActionOutcome::Status("Recycle Bin emptied".to_string()),
        Err(err) => ActionOutcome::Rejected(format!("failed to empty Recycle Bin: {err}")),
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
