//! Windows application discovery, caching and search.
//!
//! Applications are discovered once on a background thread from Start Menu / Desktop
//! shortcuts and registered App Paths, deduplicated, sorted and cached in an immutable
//! snapshot. Queries only scan the in-memory cache.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Instant;

use tracing::{info, warn};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs, FOLDERID_PublicDesktop,
    IShellLinkW, ShellLink,
};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::search::engine::WakeCallback;
use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode};
use crate::search::ranking;
use crate::search::result::{Action, IconKey, ProviderId, ResultKind, SearchResult};
use crate::utils::{from_wide_null, known_folder_path, to_wide_null};

const MAX_SCAN_DEPTH: usize = 6;
const MAX_SCAN_ENTRIES: usize = 5000;

/// Cached, immutable application entry.
#[derive(Debug, Clone)]
pub struct AppEntry {
    /// Stable identifier derived from the launch path.
    pub id_key: Arc<str>,
    pub name: Arc<str>,
    /// Pre-normalized text used for matching (name plus executable stem).
    pub search_text: Arc<str>,
    pub shortcut: Option<Arc<PathBuf>>,
    pub executable: Option<Arc<PathBuf>>,
}

impl AppEntry {
    pub fn shortcut(name: &str, path: PathBuf) -> Self {
        let normalized_name = crate::search::query::normalize(name);
        let id_key: Arc<str> = format!("shortcut:{}", path.to_string_lossy().to_lowercase()).into();
        Self {
            id_key,
            name: Arc::from(name),
            search_text: Arc::from(normalized_name),
            shortcut: Some(Arc::new(path)),
            executable: None,
        }
    }

    pub fn executable(name: &str, path: PathBuf) -> Self {
        let normalized_name = crate::search::query::normalize(name);
        let id_key: Arc<str> = format!("exe:{}", path.to_string_lossy().to_lowercase()).into();
        Self {
            id_key,
            name: Arc::from(name),
            search_text: Arc::from(normalized_name),
            shortcut: None,
            executable: Some(Arc::new(path)),
        }
    }
}

/// Result of one application scan.
#[derive(Debug)]
struct ScanOutcome {
    entries: Vec<AppEntry>,
    roots: Vec<PathBuf>,
}

/// Thread-safe application cache with background refresh.
pub struct ApplicationIndex {
    entries: RwLock<Arc<Vec<AppEntry>>>,
    roots: RwLock<Arc<Vec<PathBuf>>>,
    scanning: AtomicBool,
    ready: AtomicBool,
    scan_count: AtomicUsize,
    on_ready: Mutex<Option<WakeCallback>>,
}

impl Default for ApplicationIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl ApplicationIndex {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(Arc::new(Vec::new())),
            roots: RwLock::new(Arc::new(Vec::new())),
            scanning: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            scan_count: AtomicUsize::new(0),
            on_ready: Mutex::new(None),
        }
    }

    /// Creates an index directly from synthetic entries (used by tests and benchmarks).
    pub fn from_entries(entries: Vec<AppEntry>, roots: Vec<PathBuf>) -> Self {
        Self {
            entries: RwLock::new(Arc::new(entries)),
            roots: RwLock::new(Arc::new(roots)),
            scanning: AtomicBool::new(false),
            ready: AtomicBool::new(true),
            scan_count: AtomicUsize::new(0),
            on_ready: Mutex::new(None),
        }
    }

    /// Callback invoked after a background refresh publishes a new snapshot.
    pub fn set_on_ready(&self, callback: WakeCallback) {
        *self.on_ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(callback);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.load(Ordering::SeqCst)
    }

    /// Number of completed scans (exposed for cache-behavior tests).
    pub fn scan_count(&self) -> usize {
        self.scan_count.load(Ordering::SeqCst)
    }

    pub fn snapshot(&self) -> Arc<Vec<AppEntry>> {
        Arc::clone(&self.entries.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn roots(&self) -> Arc<Vec<PathBuf>> {
        Arc::clone(&self.roots.read().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn entry_count(&self) -> usize {
        self.entries.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Starts a background refresh if one is not already in flight.
    /// Returns `true` if a new scan was started.
    pub fn refresh(self: &Arc<Self>) -> bool {
        if self
            .scanning
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let this = Arc::clone(self);
        let spawn = thread::Builder::new()
            .name("rutoys-app-index".to_string())
            .spawn(move || {
                let started = Instant::now();
                let (entries, roots) = scan_applications();
                *this.entries.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(entries);
                *this.roots.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(roots);
                this.ready.store(true, Ordering::SeqCst);
                this.scanning.store(false, Ordering::SeqCst);
                this.scan_count.fetch_add(1, Ordering::SeqCst);
                let count = this.entry_count();
                info!(
                    applications = count,
                    scan_ms = format_args!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
                    "Application index refreshed"
                );
                let callback = this
                    .on_ready
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(callback) = callback {
                    callback();
                }
            });
        match spawn {
            Ok(_) => true,
            Err(err) => {
                self.scanning.store(false, Ordering::SeqCst);
                warn!(error = %err, "Failed to spawn application index thread");
                false
            }
        }
    }
}

fn discover_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for id in [
        &FOLDERID_Programs,
        &FOLDERID_CommonPrograms,
        &FOLDERID_Desktop,
        &FOLDERID_PublicDesktop,
    ] {
        if let Some(path) = known_folder_path(id) {
            if let Ok(canonical) = fs::canonicalize(&path) {
                if !roots.contains(&canonical) {
                    roots.push(canonical);
                }
            }
        }
    }
    roots
}

struct ComInit(bool);

impl ComInit {
    fn new() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.0 >= 0)
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Performs the full application scan. Safe to call from a worker thread.
pub fn scan_applications() -> (Vec<AppEntry>, Vec<PathBuf>) {
    let outcome = scan_internal();
    (outcome.entries, outcome.roots)
}

fn scan_internal() -> ScanOutcome {
    let roots = discover_roots();
    let mut entries = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    let _com = ComInit::new();

    for root in &roots {
        let mut shortcuts = Vec::new();
        let mut visited = 0usize;
        walk_shortcuts(root, 0, &mut visited, &mut shortcuts);
        for shortcut in shortcuts {
            let Some((name, target, args)) = resolve_shortcut(&shortcut) else {
                continue;
            };
            let name_key = crate::search::query::normalize(&name);
            if name_key.is_empty() || seen_names.contains(&name_key) {
                continue;
            }
            let dedup_key = if target.is_empty() {
                format!("lnk:{}|{}", args.to_lowercase(), name_key)
            } else {
                format!("target:{}|{}", target.to_lowercase(), args.to_lowercase())
            };
            if !seen_keys.insert(dedup_key) {
                continue;
            }
            seen_names.insert(name_key);
            entries.push(build_shortcut_entry(name, shortcut, &target));
        }
    }

    scan_app_paths(&mut entries, &mut seen_keys, &mut seen_names);

    entries.sort_by(|a, b| {
        let al = a.name.to_lowercase();
        let bl = b.name.to_lowercase();
        al.cmp(&bl).then_with(|| a.id_key.cmp(&b.id_key))
    });

    ScanOutcome { entries, roots }
}

fn build_shortcut_entry(name: String, shortcut: PathBuf, target: &str) -> AppEntry {
    let mut search_text = crate::search::query::normalize(&name);
    if !target.is_empty() {
        if let Some(stem) = Path::new(target)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(crate::search::query::normalize)
        {
            if !stem.is_empty() && !search_text.contains(&stem) {
                search_text.push(' ');
                search_text.push_str(&stem);
            }
        }
    }
    let id_key: Arc<str> = format!("shortcut:{}", shortcut.to_string_lossy().to_lowercase()).into();
    AppEntry {
        id_key,
        name: Arc::from(name),
        search_text: Arc::from(search_text),
        shortcut: Some(Arc::new(shortcut)),
        executable: None,
    }
}

fn walk_shortcuts(dir: &Path, depth: usize, visited: &mut usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_SCAN_DEPTH || *visited >= MAX_SCAN_ENTRIES {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = read_dir.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if *visited >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            walk_shortcuts(&path, depth + 1, visited, out);
        } else if meta.is_file() {
            *visited += 1;
            let is_lnk = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
            if is_lnk {
                out.push(path);
            }
        }
    }
}

/// Resolves a shortcut to `(display_name, target_path, arguments)`.
/// Returns `None` for unreadable, corrupt, or clearly broken shortcuts.
fn resolve_shortcut(shortcut: &Path) -> Option<(String, String, String)> {
    let name = shortcut
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();

    let wide = to_wide_null(&shortcut.to_string_lossy());
    let link: IShellLinkW =
        unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let persist: IPersistFile = link.cast().ok()?;
    unsafe { persist.Load(PCWSTR(wide.as_ptr()), STGM_READ) }.ok()?;

    let mut target_buf = [0u16; 1024];
    let target = match unsafe { link.GetPath(&mut target_buf, std::ptr::null_mut(), 0) } {
        Ok(()) => {
            let raw = from_wide_null(&target_buf);
            raw.trim().to_string()
        }
        Err(_) => String::new(),
    };
    let mut args_buf = [0u16; 1024];
    let args = match unsafe { link.GetArguments(&mut args_buf) } {
        Ok(()) => from_wide_null(&args_buf).trim().to_string(),
        Err(_) => String::new(),
    };

    // An MSI advertised or UWP shortcut may legitimately have an empty target path;
    // those are still launched through the shell via the .lnk itself.
    if !target.is_empty() && !Path::new(&target).exists() {
        return None;
    }

    Some((name, target, args))
}

fn scan_app_paths(
    entries: &mut Vec<AppEntry>,
    seen_keys: &mut HashSet<String>,
    seen_names: &mut HashSet<String>,
) {
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        for view in [KEY_WOW64_64KEY, KEY_WOW64_32KEY] {
            enumerate_app_paths(hive, view, entries, seen_keys, seen_names);
        }
    }
}

fn enumerate_app_paths(
    hive: HKEY,
    view: windows::Win32::System::Registry::REG_SAM_FLAGS,
    entries: &mut Vec<AppEntry>,
    seen_keys: &mut HashSet<String>,
    seen_names: &mut HashSet<String>,
) {
    let subkey = to_wide_null(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths");
    let mut root_key = HKEY::default();
    let open = unsafe {
        RegOpenKeyExW(
            hive,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ | view,
            &raw mut root_key,
        )
    };
    if open != ERROR_SUCCESS {
        return;
    }

    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let res = unsafe {
            RegEnumKeyExW(
                root_key,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &raw mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if res == ERROR_NO_MORE_ITEMS {
            break;
        }
        index += 1;
        if res != ERROR_SUCCESS {
            continue;
        }
        let key_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let Some(display) = display_name_from_app_path_key(&key_name) else {
            continue;
        };
        let Some(exe_path) = query_default_value(root_key, &key_name) else {
            continue;
        };
        let exe = PathBuf::from(exe_path.trim().trim_matches('"'));
        if !exe.is_file() {
            continue;
        }
        let ext_ok = exe
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com"));
        if !ext_ok {
            continue;
        }
        let name_key = crate::search::query::normalize(&display);
        let dedup_key = format!("exe:{}", exe.to_string_lossy().to_lowercase());
        if !seen_keys.insert(dedup_key) || !seen_names.insert(name_key) {
            continue;
        }
        entries.push(AppEntry::executable(&display, exe));
    }

    unsafe {
        let _ = RegCloseKey(root_key);
    }
}

fn display_name_from_app_path_key(key_name: &str) -> Option<String> {
    let has_exe = key_name.to_ascii_lowercase().ends_with(".exe");
    let stem = if has_exe {
        &key_name[..key_name.len() - 4]
    } else {
        key_name
    };
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    let mut out = String::with_capacity(trimmed.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    Some(out)
}

fn query_default_value(key: HKEY, subkey: &str) -> Option<String> {
    let wide = to_wide_null(subkey);
    let mut child = HKEY::default();
    let res = unsafe {
        RegOpenKeyExW(
            key,
            PCWSTR(wide.as_ptr()),
            Some(0),
            KEY_READ,
            &raw mut child,
        )
    };
    if res != ERROR_SUCCESS {
        return None;
    }
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let query = unsafe {
        RegQueryValueExW(
            child,
            PCWSTR::null(),
            None,
            None,
            Some(buf.as_mut_ptr().cast::<u8>()),
            Some(&raw mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(child);
    }
    if query != ERROR_SUCCESS {
        return None;
    }
    let text = from_wide_null(&buf);
    if text.is_empty() { None } else { Some(text) }
}

/// Search provider backed by the cached [`ApplicationIndex`].
pub struct ApplicationProvider {
    index: Arc<ApplicationIndex>,
}

impl ApplicationProvider {
    pub fn new(index: Arc<ApplicationIndex>) -> Self {
        Self { index }
    }
}

impl SearchProvider for ApplicationProvider {
    fn id(&self) -> ProviderId {
        ProviderId::APPLICATIONS
    }

    fn display_name(&self) -> &'static str {
        "Applications"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Search && !query.normalized().is_empty()
    }

    fn limit(&self) -> usize {
        8
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let entries = self.index.snapshot();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let query = request.query.normalized();
        let mut scored: Vec<(f32, usize)> = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if request.cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            if let Some(score) = ranking::best_score(query, &entry.search_text) {
                scored.push((score, idx));
            }
        }
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0).then_with(|| {
                entries[a.1]
                    .name
                    .to_lowercase()
                    .cmp(&entries[b.1].name.to_lowercase())
            })
        });
        scored.truncate(request.limit);

        let mut results = Vec::with_capacity(scored.len());
        for (score, idx) in scored {
            let entry = &entries[idx];
            let (action, icon_path) = if let Some(shortcut) = &entry.shortcut {
                (Action::LaunchShortcut(Arc::clone(shortcut)), shortcut)
            } else if let Some(exe) = &entry.executable {
                (Action::LaunchExecutable(Arc::clone(exe)), exe)
            } else {
                continue;
            };
            let icon = IconKey(Arc::from(icon_path.to_string_lossy().into_owned()));
            results.push(
                SearchResult::new(
                    ProviderId::APPLICATIONS,
                    Arc::clone(&entry.id_key),
                    Arc::clone(&entry.name),
                    "Application",
                    ResultKind::Application,
                    score,
                    action,
                )
                .with_icon(icon),
            );
        }
        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;

    fn entry(name: &str, path: &str) -> AppEntry {
        AppEntry::shortcut(name, PathBuf::from(path))
    }

    #[test]
    fn search_is_case_insensitive_and_partial() {
        let index = Arc::new(ApplicationIndex::from_entries(
            vec![
                entry("Google Chrome", r"C:\Start\Chrome.lnk"),
                entry("Visual Studio Code", r"C:\Start\Code.lnk"),
                entry("Calculator", r"C:\Start\Calc.lnk"),
            ],
            vec![],
        ));
        let provider = ApplicationProvider::new(index);
        let query = ParsedQuery::parse("CHRO");
        let cancel = CancellationToken::new();
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 8,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title.as_ref(), "Google Chrome");

        let query = ParsedQuery::parse("code");
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 8,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results[0].title.as_ref(), "Visual Studio Code");
    }

    #[test]
    fn fuzzy_search_finds_typo_free_abbreviation_and_limits_results() {
        let mut entries = Vec::new();
        for i in 0..30 {
            entries.push(entry(
                &format!("Application {i}"),
                &format!(r"C:\Start\App{i}.lnk"),
            ));
        }
        entries.push(entry("Visual Studio Code", r"C:\Start\Code.lnk"));
        let index = Arc::new(ApplicationIndex::from_entries(entries, vec![]));
        let provider = ApplicationProvider::new(index);

        let query = ParsedQuery::parse("vsc");
        let cancel = CancellationToken::new();
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 8,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results[0].title.as_ref(), "Visual Studio Code");

        let query = ParsedQuery::parse("app");
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 5,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results.len(), 5);
    }

    #[test]
    fn queries_use_cached_snapshot_without_rescanning() {
        let index = Arc::new(ApplicationIndex::from_entries(
            vec![entry("Notepad", r"C:\Start\Notepad.lnk")],
            vec![],
        ));
        assert_eq!(index.scan_count(), 0);
        assert!(index.is_ready());
        let first = index.snapshot();
        let provider = ApplicationProvider::new(Arc::clone(&index));
        let cancel = CancellationToken::new();
        for _ in 0..100 {
            let query = ParsedQuery::parse("note");
            let results = provider
                .search(&ProviderRequest {
                    query: &query,
                    limit: 8,
                    cancel: &cancel,
                })
                .unwrap();
            assert_eq!(results.len(), 1);
        }
        let second = index.snapshot();
        assert!(Arc::ptr_eq(&first, &second), "snapshot should be reused");
        assert_eq!(index.scan_count(), 0, "search must not trigger rescans");
    }

    #[test]
    fn app_path_display_name_is_readable() {
        assert_eq!(
            display_name_from_app_path_key("chrome.exe").as_deref(),
            Some("Chrome")
        );
        assert_eq!(
            display_name_from_app_path_key("Acrobat.exe").as_deref(),
            Some("Acrobat")
        );
        assert_eq!(display_name_from_app_path_key(".exe"), None);
    }
}
