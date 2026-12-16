//! Shared Windows and general utility helpers for RuToys.

use std::path::PathBuf;
use windows::Win32::Foundation::{ERROR_SUCCESS, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, K32EmptyWorkingSet, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows::core::{GUID, PCWSTR};

const CF_UNICODETEXT_FMT: u32 = 13;

/// Encodes a Rust `&str` into a null-terminated UTF-16 `Vec<u16>`.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    wide.push(0);
    wide
}

/// Decodes a null-terminated UTF-16 slice (or buffer up to the first NUL) into a `String`.
pub fn from_wide_null(wide: &[u16]) -> String {
    let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..len])
}

/// Resolves a Windows Known Folder GUID to a filesystem path.
pub fn known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        path
    }
}

/// Returns `%APPDATA%\RuToys`, falling back to `./config` only if Shell API fails.
pub fn roaming_app_dir() -> PathBuf {
    known_folder_path(&FOLDERID_RoamingAppData)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RuToys")
}

/// Returns `%LOCALAPPDATA%\RuToys`.
pub fn local_app_dir() -> PathBuf {
    known_folder_path(&FOLDERID_LocalAppData)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RuToys")
}

/// Process memory snapshot in bytes.
#[derive(Debug, Clone, Copy)]
pub struct MemoryStats {
    pub working_set_bytes: usize,
    pub peak_working_set_bytes: usize,
    pub private_bytes: usize,
}

/// Queries the current process working set and private commit usage.
pub fn current_memory_stats() -> Option<MemoryStats> {
    unsafe {
        let mut counters = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let ptr = (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>();
        GetProcessMemoryInfo(GetCurrentProcess(), ptr, counters.cb).ok()?;
        Some(MemoryStats {
            working_set_bytes: counters.WorkingSetSize,
            peak_working_set_bytes: counters.PeakWorkingSetSize,
            private_bytes: counters.PrivateUsage,
        })
    }
}

/// Politely trims unused pages from the working set when the launcher hides.
pub fn trim_working_set() {
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

/// Queries Windows `AppsUseLightTheme` registry key. Returns `true` when dark mode is active.
pub fn is_windows_dark_mode() -> bool {
    let subkey = to_wide_null(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = to_wide_null("AppsUseLightTheme");
    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value_name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&raw mut size),
        )
    };
    if err == ERROR_SUCCESS {
        data == 0
    } else {
        true
    }
}

/// Copies UTF-8 text to the Windows clipboard as `CF_UNICODETEXT`.
pub fn copy_text_to_clipboard(owner: Option<HWND>, text: &str) -> windows::core::Result<()> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    unsafe {
        OpenClipboard(owner)?;
        let result = (|| -> windows::core::Result<()> {
            EmptyClipboard()?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)?;
            let locked = GlobalLock(hmem);
            if locked.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), locked.cast::<u16>(), wide.len());
            let _ = GlobalUnlock(hmem);
            // Once SetClipboardData succeeds, the system owns hmem. Free it on failure.
            let set_result = SetClipboardData(CF_UNICODETEXT_FMT, Some(HANDLE(hmem.0)));
            if set_result.is_err() {
                let _ = GlobalFree(Some(hmem));
            }
            set_result?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Reads `CF_UNICODETEXT` from the Windows clipboard if present.
pub fn read_text_from_clipboard(owner: Option<HWND>) -> Option<String> {
    unsafe {
        OpenClipboard(owner).ok()?;
        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT_FMT).ok()?;
            let hmem = HGLOBAL(handle.0);
            let max_units = (GlobalSize(hmem) / std::mem::size_of::<u16>()).min(512 * 1024);
            let locked = GlobalLock(hmem);
            if locked.is_null() {
                return None;
            }
            let ptr = locked.cast::<u16>();
            let mut len = 0usize;
            // Bound scan to the real allocation size (and a 1 MiB safety cap).
            while len < max_units && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hmem);
            Some(text)
        })();
        let _ = CloseClipboard();
        result
    }
}
