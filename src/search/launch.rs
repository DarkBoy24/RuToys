//! Launch-target validation. Search results are never executed from arbitrary input;
//! every path or URI is validated before being handed to ShellExecute.

use std::fs;
use std::path::{Path, PathBuf};

/// Reasons a launch target can be rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    Empty,
    NotAbsolute,
    Missing,
    NotAFile,
    DisallowedExtension,
    OutsideAllowedRoots,
    InvalidUri,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let msg = match self {
            Self::Empty => "launch target is empty",
            Self::NotAbsolute => "launch target is not an absolute path",
            Self::Missing => "launch target does not exist",
            Self::NotAFile => "launch target is not a regular file",
            Self::DisallowedExtension => "launch target has a disallowed file extension",
            Self::OutsideAllowedRoots => "launch target is outside trusted application roots",
            Self::InvalidUri => "URI is not on the supported allowlist",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for LaunchError {}

/// Case-insensitive Windows path containment check on already-canonicalized paths.
pub fn path_is_within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let Some(path_str) = path.to_str() else {
        return false;
    };
    let path_norm = path_str.to_lowercase();
    roots.iter().any(|root| {
        let Some(root_str) = root.to_str() else {
            return false;
        };
        let mut root_norm = root_str.to_lowercase();
        while root_norm.len() > 3 && root_norm.ends_with('\\') {
            root_norm.pop();
        }
        path_norm == root_norm
            || (path_norm.starts_with(&root_norm)
                && path_norm.as_bytes().get(root_norm.len()) == Some(&b'\\'))
    })
}

fn canonical_existing_file(path: &Path) -> Result<PathBuf, LaunchError> {
    if path.as_os_str().is_empty() {
        return Err(LaunchError::Empty);
    }
    if !path.is_absolute() {
        return Err(LaunchError::NotAbsolute);
    }
    let canonical = fs::canonicalize(path).map_err(|_| LaunchError::Missing)?;
    if !canonical.is_file() {
        return Err(LaunchError::NotAFile);
    }
    Ok(canonical)
}

/// Validates a `.lnk` shortcut: it must exist, be a regular file with a `.lnk`
/// extension, and resolve inside one of the trusted roots discovered at index time.
pub fn validate_shortcut(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, LaunchError> {
    let canonical = canonical_existing_file(path)?;
    let extension_ok = canonical
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    if !extension_ok {
        return Err(LaunchError::DisallowedExtension);
    }
    if !path_is_within_roots(&canonical, roots) {
        return Err(LaunchError::OutsideAllowedRoots);
    }
    Ok(canonical)
}

/// Validates an existing filesystem target for opening from a file search result.
/// Returns the canonical absolute path. Directories are allowed (opened in Explorer).
pub fn validate_file_target(path: &Path) -> Result<PathBuf, LaunchError> {
    if path.as_os_str().is_empty() {
        return Err(LaunchError::Empty);
    }
    if !path.is_absolute() {
        return Err(LaunchError::NotAbsolute);
    }
    let canonical = fs::canonicalize(path).map_err(|_| LaunchError::Missing)?;
    let meta = fs::metadata(&canonical).map_err(|_| LaunchError::Missing)?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(LaunchError::NotAFile);
    }
    Ok(canonical)
}

/// Validates a directly discovered executable (registry App Paths): existing file with
/// an `.exe` or `.com` extension.
pub fn validate_executable(path: &Path) -> Result<PathBuf, LaunchError> {
    let canonical = canonical_existing_file(path)?;
    let extension_ok = canonical
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
    if !extension_ok {
        return Err(LaunchError::DisallowedExtension);
    }
    Ok(canonical)
}

/// Validates that a URI is an exact member of the provider's allowlist.
pub fn validate_uri(uri: &str, allowlist: &[&str]) -> Result<(), LaunchError> {
    if uri.is_empty() {
        return Err(LaunchError::Empty);
    }
    if allowlist.contains(&uri) {
        Ok(())
    } else {
        Err(LaunchError::InvalidUri)
    }
}

/// Hosts trusted for web-search URLs produced by the web provider.
pub const WEB_SEARCH_HOSTS: &[&str] = &[
    "www.google.com",
    "www.bing.com",
    "duckduckgo.com",
    "search.brave.com",
];

const MAX_WEB_SEARCH_URL_LEN: usize = 4096;

/// Validates a web-search URL before it is handed to `ShellExecuteW`.
///
/// Only `https://` URLs on the trusted search-engine host allowlist composed of
/// URL-safe ASCII characters (templates plus percent-encoded user text) pass.
/// This rejects arbitrary schemes, hosts, credentials, ports and whitespace.
pub fn validate_web_search_url(url: &str) -> Result<(), LaunchError> {
    if url.is_empty() {
        return Err(LaunchError::Empty);
    }
    if url.len() > MAX_WEB_SEARCH_URL_LEN {
        return Err(LaunchError::InvalidUri);
    }
    let allowed_char = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b':' | b'/' | b'?' | b'&' | b'=' | b'%'
            )
    };
    if !url.bytes().all(allowed_char) {
        return Err(LaunchError::InvalidUri);
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or(LaunchError::InvalidUri)?;
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    if !WEB_SEARCH_HOSTS
        .iter()
        .any(|trusted| host.eq_ignore_ascii_case(trusted))
    {
        return Err(LaunchError::InvalidUri);
    }
    Ok(())
}

/// Validates an existing file or directory that lives under a trusted root.
pub fn validate_path_under_roots(
    path: &Path,
    roots: &[PathBuf],
    expect_dir: bool,
) -> Result<PathBuf, LaunchError> {
    if path.as_os_str().is_empty() {
        return Err(LaunchError::Empty);
    }
    if !path.is_absolute() {
        return Err(LaunchError::NotAbsolute);
    }
    let canonical = fs::canonicalize(path).map_err(|_| LaunchError::Missing)?;
    if canonical.is_file() == expect_dir {
        return Err(LaunchError::NotAFile);
    }
    if !path_is_within_roots(&canonical, roots) {
        return Err(LaunchError::OutsideAllowedRoots);
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_launch_test_{label}_{}_{}",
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
    fn rejects_shortcut_outside_roots_and_bad_extensions() {
        let root = temp_root("root");
        let outside = temp_root("outside");
        let inside_lnk = root.join("App.lnk");
        fs::write(&inside_lnk, b"not a real shortcut").unwrap();
        let outside_lnk = outside.join("Evil.lnk");
        fs::write(&outside_lnk, b"x").unwrap();
        let inside_exe = root.join("tool.exe");
        fs::write(&inside_exe, b"x").unwrap();

        assert_eq!(
            validate_shortcut(&inside_lnk, std::slice::from_ref(&root)),
            Ok(fs::canonicalize(&inside_lnk).unwrap())
        );
        assert_eq!(
            validate_shortcut(&outside_lnk, std::slice::from_ref(&root)),
            Err(LaunchError::OutsideAllowedRoots)
        );
        assert_eq!(
            validate_shortcut(&inside_exe, std::slice::from_ref(&root)),
            Err(LaunchError::DisallowedExtension)
        );
        assert_eq!(
            validate_shortcut(&root.join("missing.lnk"), std::slice::from_ref(&root)),
            Err(LaunchError::Missing)
        );
        assert_eq!(
            validate_shortcut(Path::new("relative.lnk"), std::slice::from_ref(&root)),
            Err(LaunchError::NotAbsolute)
        );
        assert_eq!(
            validate_shortcut(&inside_lnk, &[]),
            Err(LaunchError::OutsideAllowedRoots)
        );

        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn validates_executables_and_uris() {
        let root = temp_root("exe");
        let exe = root.join("app.exe");
        let script = root.join("script.bat");
        fs::write(&exe, b"MZ").unwrap();
        fs::write(&script, b"@echo off").unwrap();

        assert!(validate_executable(&exe).is_ok());
        assert_eq!(
            validate_executable(&script),
            Err(LaunchError::DisallowedExtension)
        );
        assert_eq!(
            validate_executable(Path::new(r"C:\does\not\exist\rutoys.exe")),
            Err(LaunchError::Missing)
        );

        let allow = ["ms-settings:display", "ms-settings:sound"];
        assert!(validate_uri("ms-settings:display", &allow).is_ok());
        assert_eq!(
            validate_uri("shell:startup", &allow),
            Err(LaunchError::InvalidUri)
        );
        assert_eq!(validate_uri("", &allow), Err(LaunchError::Empty));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validates_web_search_urls_against_trusted_hosts() {
        for ok in [
            "https://www.google.com/search?q=rust%20%E5%85%A8%E8%A7%92",
            "https://www.bing.com/search?q=test",
            "https://duckduckgo.com/?q=test",
            "https://search.brave.com/search?q=test",
        ] {
            assert!(validate_web_search_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "http://www.google.com/search?q=test",
            "javascript:alert(1)",
            "https://evil.com/?q=test",
            "https://www.google.com.evil.com/search?q=test",
            "https://www.google.com@evil.com/search?q=test",
            "https://www.google.com:8443/search?q=test",
            "https://www.google.com/search?q=hello world",
            "https://www.google.com/search?q=\"quote\"",
            "https://www.google.com/search?q=back\\slash",
            "file:///C:/Windows/System32/calc.exe",
        ] {
            assert!(validate_web_search_url(bad).is_err(), "{bad}");
        }
    }
}
