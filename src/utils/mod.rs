//! Shared Windows and general utility helpers for RuToys.

use std::path::PathBuf;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, K32EmptyWorkingSet, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::Shell::{FOLDERID_RoamingAppData, FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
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

fn known_folder_path(folder_id: &GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let path = PathBuf::from(raw.to_string().ok()?);
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        Some(path)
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
                return Err(windows::core::Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), locked.cast::<u16>(), wide.len());
            let _ = GlobalUnlock(hmem);
            // Once SetClipboardData succeeds, the system owns hmem.
            SetClipboardData(CF_UNICODETEXT_FMT, Some(HANDLE(hmem.0)))?;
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
            let locked = GlobalLock(hmem);
            if locked.is_null() {
                return None;
            }
            let ptr = locked.cast::<u16>();
            let mut len = 0usize;
            // Bound scan to 1 MiB of UTF-16 code units to guard malformed buffers.
            while len < 512 * 1024 && *ptr.add(len) != 0 {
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
