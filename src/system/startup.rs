//! Per-user Windows startup registration under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! All operations are unprivileged, idempotent and limited to the single `RuToys`
//! value so unrelated startup entries are never touched. Paths are always quoted.

use std::path::Path;

use tracing::{info, warn};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::utils::to_wide_null;

/// Current-user Run registry key.
pub const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name owned by RuToys in the Run key.
pub const RUN_VALUE_NAME: &str = "RuToys";
/// Number of UTF-16 units allowed for the registered command line (REG_SZ storage).
const MAX_VALUE_CHARS: usize = 32_768;

/// Builds the quoted Run command for `exe_path`.
pub fn startup_command(exe_path: &Path, start_hidden: bool) -> String {
    let quoted = format!("\"{}\"", exe_path.display());
    if start_hidden {
        format!("{quoted} --hidden")
    } else {
        quoted
    }
}

/// Returns `true` when the current user's Run key contains the RuToys value.
pub fn is_startup_enabled() -> Result<bool, String> {
    query_value(RUN_SUBKEY, RUN_VALUE_NAME)
}

/// Enables per-user startup idempotently, pointing at `exe_path`.
pub fn enable_startup(exe_path: &Path, start_hidden: bool) -> Result<(), String> {
    set_run_value(
        RUN_SUBKEY,
        RUN_VALUE_NAME,
        &startup_command(exe_path, start_hidden),
    )
}

/// Disables per-user startup idempotently. A missing value is treated as success.
pub fn disable_startup() -> Result<(), String> {
    delete_run_value(RUN_SUBKEY, RUN_VALUE_NAME)
}

/// Returns the registered command line for the RuToys value, if present.
pub fn startup_command_registered() -> Result<Option<String>, String> {
    query_value_string(RUN_SUBKEY, RUN_VALUE_NAME)
}

fn win32_error(op: &str, code: windows::Win32::Foundation::WIN32_ERROR) -> String {
    let err = windows::core::Error::from(code);
    format!("{op} failed: {err} (Win32 error {})", code.0)
}

/// Creates/opens `subkey` under HKCU and writes the Run value. Test-injectable subkey.
pub fn set_run_value(subkey: &str, value_name: &str, command: &str) -> Result<(), String> {
    if command.encode_utf16().count() + 1 > MAX_VALUE_CHARS {
        return Err("startup command is too long for the registry".to_string());
    }
    let subkey_wide = to_wide_null(subkey);
    let value_wide = to_wide_null(value_name);
    let command_wide = to_wide_null(command);
    let mut key = HKEY::default();
    let err = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            None,
            &raw mut key,
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return Err(win32_error("RegCreateKeyExW", err));
    }

    let bytes = unsafe {
        std::slice::from_raw_parts(
            command_wide.as_ptr().cast::<u8>(),
            command_wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let err = unsafe { RegSetValueExW(key, PCWSTR(value_wide.as_ptr()), None, REG_SZ, Some(bytes)) };
    let _ = unsafe { RegCloseKey(key) };
    if err != ERROR_SUCCESS {
        return Err(win32_error("RegSetValueExW", err));
    }
    info!(subkey, value = value_name, command, "Registered RuToys startup command");
    Ok(())
}

/// Removes the value if present. Missing key/value is success (idempotent disable).
pub fn delete_run_value(subkey: &str, value_name: &str) -> Result<(), String> {
    let subkey_wide = to_wide_null(subkey);
    let value_wide = to_wide_null(value_name);
    let mut key = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            KEY_SET_VALUE,
            &raw mut key,
        )
    };
    if err != ERROR_SUCCESS {
        // Nothing registered yet -> disable is a no-op.
        return Ok(());
    }
    let err = unsafe { RegDeleteValueW(key, PCWSTR(value_wide.as_ptr())) };
    let _ = unsafe { RegCloseKey(key) };
    if err != ERROR_SUCCESS && err != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Err(win32_error("RegDeleteValueW", err));
    }
    info!(subkey, value = value_name, "Removed RuToys startup registration");
    Ok(())
}

pub fn query_value(subkey: &str, value_name: &str) -> Result<bool, String> {
    query_value_string(subkey, value_name).map(|value| value.is_some())
}

/// Reads a REG_SZ value; returns `Ok(None)` when the key or value is absent.
pub fn query_value_string(subkey: &str, value_name: &str) -> Result<Option<String>, String> {
    let subkey_wide = to_wide_null(subkey);
    let value_wide = to_wide_null(value_name);
    let mut key = HKEY::default();
    let err = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_wide.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &raw mut key,
        )
    };
    if err != ERROR_SUCCESS {
        return Ok(None);
    }

    let mut value_type = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    let err = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(value_wide.as_ptr()),
            None,
            Some(&raw mut value_type),
            None,
            Some(&raw mut byte_len),
        )
    };
    if err != ERROR_SUCCESS {
        let _ = unsafe { RegCloseKey(key) };
        return Ok(None);
    }
    if value_type != REG_SZ && value_type != windows::Win32::System::Registry::REG_EXPAND_SZ {
        let _ = unsafe { RegCloseKey(key) };
        return Err(format!("startup value has unexpected registry type {value_type:?}"));
    }
    if byte_len as usize > MAX_VALUE_CHARS * std::mem::size_of::<u16>() {
        let _ = unsafe { RegCloseKey(key) };
        return Err("startup value exceeds safe size limit".to_string());
    }
    let mut buf = vec![0u16; (byte_len as usize).div_ceil(2).max(1)];
    let mut actual_len = byte_len;
    let err = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(value_wide.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&raw mut actual_len),
        )
    };
    let _ = unsafe { RegCloseKey(key) };
    if err != ERROR_SUCCESS {
        return Err(win32_error("RegQueryValueExW", err));
    }
    let units = (actual_len as usize / 2).min(buf.len());
    let end = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
    Ok(Some(String::from_utf16_lossy(&buf[..end])))
}

/// Best-effort reconciliation at application startup against the loaded setting.
pub fn sync_startup_setting(
    desired_enabled: bool,
    start_hidden: bool,
    exe_path: &Path,
) -> Result<(), String> {
    if desired_enabled {
        let command = startup_command(exe_path, start_hidden);
        match query_value_string(RUN_SUBKEY, RUN_VALUE_NAME) {
            Ok(Some(existing)) if existing == command => Ok(()),
            Ok(_) => enable_startup(exe_path, start_hidden),
            Err(err) => {
                warn!(error = %err, "Unable to query startup registration; rewriting it");
                enable_startup(exe_path, start_hidden)
            }
        }
    } else {
        disable_startup()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_subkey(label: &str) -> String {
        format!(
            r"Software\RuToys\Tests\Startup\{label}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn cleanup(subkey: &str) {
        let wide = to_wide_null(subkey);
        unsafe {
            let _ = windows::Win32::System::Registry::RegDeleteTreeW(
                HKEY_CURRENT_USER,
                PCWSTR(wide.as_ptr()),
            );
        }
    }

    #[test]
    fn startup_command_quotes_path_and_hidden_flag() {
        let exe = Path::new(r"C:\Program Files\Ru Toys\RuToys.exe");
        assert_eq!(
            startup_command(exe, false),
            r#""C:\Program Files\Ru Toys\RuToys.exe""#
        );
        assert_eq!(
            startup_command(exe, true),
            r#""C:\Program Files\Ru Toys\RuToys.exe" --hidden"#
        );
    }

    #[test]
    fn registry_enable_disable_is_idempotent_and_preserves_other_values() {
        let subkey = test_subkey("roundtrip");
        let other_name = "OtherApp";
        let other_cmd = r#""C:\Other\app.exe" --flag"#;

        set_run_value(&subkey, other_name, other_cmd).unwrap();
        assert_eq!(
            query_value_string(&subkey, other_name).unwrap().as_deref(),
            Some(other_cmd)
        );

        let exe = Path::new(r"C:\Tools\RuToys\RuToys.exe");
        let expected = startup_command(exe, true);
        set_run_value(&subkey, RUN_VALUE_NAME, &expected).unwrap();
        set_run_value(&subkey, RUN_VALUE_NAME, &expected).unwrap();
        assert_eq!(query_value(&subkey, RUN_VALUE_NAME).unwrap(), true);
        assert_eq!(
            query_value_string(&subkey, RUN_VALUE_NAME).unwrap().as_deref(),
            Some(expected.as_str())
        );

        delete_run_value(&subkey, RUN_VALUE_NAME).unwrap();
        delete_run_value(&subkey, RUN_VALUE_NAME).unwrap();
        assert_eq!(query_value(&subkey, RUN_VALUE_NAME).unwrap(), false);
        // Unrelated startup entries remain untouched.
        assert_eq!(
            query_value_string(&subkey, other_name).unwrap().as_deref(),
            Some(other_cmd)
        );

        cleanup(&subkey);
    }

    #[test]
    fn missing_key_query_is_false_not_error() {
        let subkey = test_subkey("missing");
        assert_eq!(query_value(&subkey, RUN_VALUE_NAME).unwrap(), false);
        assert!(query_value_string(&subkey, RUN_VALUE_NAME).unwrap().is_none());
    }
}
