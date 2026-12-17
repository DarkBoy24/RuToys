//! Configuration for the local file index.
//!
//! The index never scans whole drives by default: when no roots are explicitly configured
//! it indexes only the current user's common document folders. Every configured root is
//! validated as an existing directory before scanning.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures,
};

use crate::settings::Settings;
use crate::utils::known_folder_path;

/// Hard upper bounds for configuration values, shared with settings loading.
pub const MIN_MAX_DEPTH: usize = 1;
pub const MAX_MAX_DEPTH: usize = 16;
pub const MIN_MAX_ENTRIES: usize = 1;
pub const MAX_MAX_ENTRIES: usize = 500_000;

/// Directory names that are never traversed regardless of configuration.
const ALWAYS_SKIPPED_DIR_NAMES: &[&str] = &[
    "$recycle.bin",
    "system volume information",
    "system32",
    "winsxs",
];

/// Resolved, validated configuration for one file index scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIndexConfig {
    /// Absolute, canonicalized root directories.
    pub roots: Vec<PathBuf>,
    /// Absolute, canonicalized excluded subtrees.
    pub excluded_dirs: Vec<PathBuf>,
    /// Lower-case excluded file extensions without a leading dot.
    pub excluded_extensions: Vec<String>,
    /// Maximum directory recursion depth below each root.
    pub max_depth: usize,
    /// Hard cap on entries collected during one scan.
    pub max_entries: usize,
}

impl Default for FileIndexConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            excluded_dirs: Vec::new(),
            excluded_extensions: Vec::new(),
            max_depth: 5,
            max_entries: 20_000,
        }
    }
}

impl FileIndexConfig {
    /// Builds a validated configuration from user settings.
    pub fn from_settings(settings: &Settings) -> Self {
        let raw_roots: Vec<PathBuf> = if settings.file_index_dirs.is_empty() {
            default_user_roots()
        } else {
            settings
                .file_index_dirs
                .iter()
                .map(|s| PathBuf::from(s.trim()))
                .collect()
        };
        let roots = normalize_existing_dirs(&raw_roots);
        let excluded_dirs = normalize_existing_dirs(
            &settings
                .file_index_excluded_dirs
                .iter()
                .map(|s| PathBuf::from(s.trim()))
                .collect::<Vec<_>>(),
        );
        let mut excluded_extensions = Vec::new();
        for ext in &settings.file_index_excluded_extensions {
            let normalized = normalize_extension(ext);
            if !normalized.is_empty() && !excluded_extensions.contains(&normalized) {
                excluded_extensions.push(normalized);
            }
        }
        Self {
            roots,
            excluded_dirs,
            excluded_extensions,
            max_depth: settings
                .file_index_max_depth
                .clamp(MIN_MAX_DEPTH, MAX_MAX_DEPTH),
            max_entries: settings
                .file_index_max_entries
                .clamp(MIN_MAX_ENTRIES, MAX_MAX_ENTRIES),
        }
    }

    /// Creates a configuration for explicit roots (used by tests and the indexer).
    pub fn for_roots(roots: Vec<PathBuf>) -> Self {
        Self {
            roots: normalize_existing_dirs(&roots),
            ..Default::default()
        }
    }

    /// Returns true if a directory path or name is excluded.
    pub fn is_excluded_dir(&self, path: &Path) -> bool {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        if ALWAYS_SKIPPED_DIR_NAMES.contains(&lower.as_str()) {
            return true;
        }
        // Also reject paths that pass through an always-skipped component, even when the
        // directory itself has a different name.
        if path.components().any(|component| {
            component.as_os_str().to_str().is_some_and(|part| {
                ALWAYS_SKIPPED_DIR_NAMES.contains(&part.to_ascii_lowercase().as_str())
            })
        }) {
            return true;
        }
        if self.excluded_dirs.is_empty() {
            return false;
        }
        let Some(candidate_key) = path_key(path) else {
            return false;
        };
        self.excluded_dirs.iter().any(|excluded| {
            path_key(excluded).is_some_and(|ex| {
                candidate_key == ex
                    || (candidate_key.starts_with(&ex)
                        && candidate_key.as_bytes().get(ex.len()) == Some(&b'\\'))
            })
        })
    }

    /// Returns true if a file extension is excluded.
    pub fn is_excluded_extension(&self, path: &Path) -> bool {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let lower = ext.to_ascii_lowercase();
        self.excluded_extensions
            .iter()
            .any(|excluded| excluded == &lower)
    }
}

/// Normalizes a single extension setting (" .TMP " -> "tmp").
pub fn normalize_extension(raw: &str) -> String {
    let mut value = raw.trim().to_ascii_lowercase();
    while let Some(stripped) = value.strip_prefix('.') {
        value = stripped.to_string();
    }
    // Reject anything that is not a plausible extension token.
    if value.is_empty() || value.len() > 16 || value.chars().any(|c| !c.is_ascii_alphanumeric()) {
        return String::new();
    }
    value
}

/// Lower-cased path key used for case-insensitive comparisons on Windows.
pub fn path_key(path: &Path) -> Option<String> {
    path.to_str().map(|s| s.to_lowercase())
}

/// Default roots: the user's Desktop, Documents, Downloads and Pictures known folders.
pub fn default_user_roots() -> Vec<PathBuf> {
    [
        &FOLDERID_Desktop,
        &FOLDERID_Documents,
        &FOLDERID_Downloads,
        &FOLDERID_Pictures,
    ]
    .into_iter()
    .filter_map(known_folder_path)
    .collect()
}

/// Canonicalizes and deduplicates existing directories, preserving order.
pub fn normalize_existing_dirs(raw: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for candidate in raw {
        if candidate.as_os_str().is_empty() {
            continue;
        }
        let Ok(canonical) = fs::canonicalize(candidate) else {
            continue;
        };
        if !canonical.is_dir() {
            continue;
        }
        let Some(key) = path_key(&canonical) else {
            continue;
        };
        if seen.insert(key) {
            out.push(canonical);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_files_config_{label}_{}_{}",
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
    fn normalizes_extensions_and_paths() {
        assert_eq!(normalize_extension(" .TMP "), "tmp");
        assert_eq!(normalize_extension("pdf"), "pdf");
        assert_eq!(normalize_extension("..log"), "log");
        assert_eq!(normalize_extension("bad/ext"), "");
        assert_eq!(normalize_extension(""), "");

        let root = temp_dir("normalize");
        let missing = root.join("missing");
        let file = root.join("file.txt");
        fs::write(&file, b"x").unwrap();
        let dirs = normalize_existing_dirs(&[root.clone(), root.clone(), missing, file]);
        assert_eq!(dirs, vec![root.clone()]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn excludes_configured_subtrees_and_extensions() {
        let root = temp_dir("exclude");
        let excluded = root.join("skip");
        let nested = excluded.join("inner");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join("keep.PDF"), b"x").unwrap();
        fs::write(root.join("drop.TMP"), b"x").unwrap();

        let config = FileIndexConfig {
            roots: vec![root.clone()],
            excluded_dirs: vec![excluded.clone()],
            excluded_extensions: vec!["tmp".to_string()],
            max_depth: 3,
            max_entries: 100,
        };
        assert!(config.is_excluded_dir(&excluded));
        assert!(config.is_excluded_dir(&nested));
        assert!(!config.is_excluded_dir(&root));
        assert!(config.is_excluded_extension(&root.join("drop.TMP")));
        assert!(!config.is_excluded_extension(&root.join("keep.PDF")));
        assert!(config.is_excluded_dir(Path::new(r"C:\Windows\System32\drivers")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_are_clamped_and_defaults_stay_off_drives() {
        let settings = Settings {
            file_index_max_depth: 0,
            file_index_max_entries: 0,
            file_index_dirs: vec!["   ".to_string()],
            ..Default::default()
        };
        let config = FileIndexConfig::from_settings(&settings);
        assert_eq!(config.max_depth, MIN_MAX_DEPTH);
        assert_eq!(config.max_entries, MIN_MAX_ENTRIES);
        assert!(config.roots.is_empty());
        for root in default_user_roots() {
            let text = root.to_string_lossy();
            assert!(
                text.len() > 3,
                "known folder should not be a drive root: {text}"
            );
        }
    }
}
