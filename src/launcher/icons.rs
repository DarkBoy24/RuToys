//! Bounded, lazy shell-icon cache for application results.

use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows::core::PCWSTR;

use crate::search::IconKey;
use crate::utils::to_wide_null;

/// Maximum number of icon handles kept alive at once.
pub const MAX_CACHED_ICONS: usize = 96;

/// Extracts and caches small shell icons keyed by shortcut/executable path.
///
/// The cache is owned by the UI thread and only touched during painting, so no
/// locking is required. Failed extractions are cached as `None` so a missing or
/// invalid shortcut is never queried on every frame.
pub struct IconCache {
    entries: Vec<(IconKey, Option<HICON>)>,
}

impl Default for IconCache {
    fn default() -> Self {
        Self::new()
    }
}

impl IconCache {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a cached icon or extracts it once via `SHGetFileInfoW`.
    pub fn get_or_load(&mut self, key: &IconKey) -> Option<HICON> {
        if let Some((_, cached)) = self.entries.iter().find(|(existing, _)| existing == key) {
            return *cached;
        }
        let loaded = load_icon(&key.0);
        if self.entries.len() >= MAX_CACHED_ICONS {
            if let Some((_, Some(hicon))) = self.entries.first() {
                unsafe {
                    let _ = DestroyIcon(*hicon);
                }
            }
            self.entries.remove(0);
        }
        self.entries.push((key.clone(), loaded));
        loaded
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        for (_, icon) in self.entries.drain(..) {
            if let Some(hicon) = icon {
                unsafe {
                    let _ = DestroyIcon(hicon);
                }
            }
        }
    }
}

fn load_icon(path: &str) -> Option<HICON> {
    if path.is_empty() {
        return None;
    }
    let wide = to_wide_null(path);
    let mut info = SHFILEINFOW::default();
    let result = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&raw mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON,
        )
    };
    if result != 0 && !info.hIcon.0.is_null() {
        Some(info.hIcon)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_missing_icons_without_growing_unbounded() {
        let mut cache = IconCache::new();
        let missing = IconKey("Z:\\definitely\\missing\\rutoys-test-app.lnk".into());
        assert!(cache.get_or_load(&missing).is_none());
        assert_eq!(cache.len(), 1);
        // Second lookup must hit the cached `None` and keep the same entry count.
        assert!(cache.get_or_load(&missing).is_none());
        assert_eq!(cache.len(), 1);

        for i in 0..(MAX_CACHED_ICONS + 10) {
            let key = IconKey(format!("Z:\\missing\\app-{i}.lnk").into());
            assert!(cache.get_or_load(&key).is_none());
        }
        assert_eq!(cache.len(), MAX_CACHED_ICONS);
    }
}
