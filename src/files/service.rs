//! Background file-index service: configuration, worker lifecycle, status and
//! cooperative cancellation around the SQLite fallback index.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use tracing::{info, warn};

use crate::files::config::FileIndexConfig;
use crate::files::sqlite::{FileIndex, IndexError, IndexReport};
use crate::search::cancellation::CancellationToken;
use crate::search::engine::WakeCallback;
use crate::settings::Settings;

/// Snapshot of background indexing state for status display and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileIndexStatus {
    pub enabled: bool,
    pub scanning: bool,
    pub ready: bool,
    pub scans: usize,
    pub files: usize,
    pub dirs: usize,
    pub truncated: bool,
    pub last_error: Option<String>,
}

/// Owns the SQLite fallback index and a single background scan worker.
///
/// Scans never run on the UI thread. At most one scan runs at a time, a manual
/// refresh while a scan is in flight is coalesced (returns `false`), and
/// [`FileIndexService::shutdown`] cancels and joins the worker.
pub struct FileIndexService {
    index: FileIndex,
    config: RwLock<FileIndexConfig>,
    enabled: AtomicBool,
    scanning: AtomicBool,
    ready: AtomicBool,
    scan_count: AtomicUsize,
    files_indexed: AtomicUsize,
    dirs_indexed: AtomicUsize,
    truncated: AtomicBool,
    last_error: Mutex<Option<String>>,
    on_ready: Mutex<Option<WakeCallback>>,
    cancel: Mutex<Option<CancellationToken>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl FileIndexService {
    /// Creates a service persisting to `%LOCALAPPDATA%\RuToys\rutoys.db`.
    pub fn new(settings: &Settings) -> Self {
        Self::with_db_path(settings, FileIndex::default_path())
    }

    /// Creates a service using an explicit SQLite database path (tests/tools).
    pub fn with_db_path(settings: &Settings, db_path: PathBuf) -> Self {
        Self {
            index: FileIndex::new(db_path),
            config: RwLock::new(FileIndexConfig::from_settings(settings)),
            enabled: AtomicBool::new(settings.file_search_enabled),
            scanning: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            scan_count: AtomicUsize::new(0),
            files_indexed: AtomicUsize::new(0),
            dirs_indexed: AtomicUsize::new(0),
            truncated: AtomicBool::new(false),
            last_error: Mutex::new(None),
            on_ready: Mutex::new(None),
            cancel: Mutex::new(None),
            worker: Mutex::new(None),
        }
    }

    pub fn db_path(&self) -> &std::path::Path {
        self.index.db_path()
    }

    pub fn index(&self) -> &FileIndex {
        &self.index
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.load(Ordering::SeqCst)
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    pub fn scan_count(&self) -> usize {
        self.scan_count.load(Ordering::SeqCst)
    }

    pub fn config(&self) -> FileIndexConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Applies updated settings (used at startup and if settings are reloaded).
    pub fn apply_settings(&self, settings: &Settings) {
        *self.config.write().unwrap_or_else(|e| e.into_inner()) =
            FileIndexConfig::from_settings(settings);
        self.enabled
            .store(settings.file_search_enabled, Ordering::SeqCst);
    }

    /// Callback invoked after a background scan finishes (success, failure or cancel).
    pub fn set_on_ready(&self, callback: WakeCallback) {
        *self.on_ready.lock().unwrap_or_else(|e| e.into_inner()) = Some(callback);
    }

    /// Returns current status for footer display and diagnostics.
    pub fn status(&self) -> FileIndexStatus {
        FileIndexStatus {
            enabled: self.is_enabled(),
            scanning: self.is_scanning(),
            ready: self.is_ready(),
            scans: self.scan_count(),
            files: self.files_indexed.load(Ordering::SeqCst),
            dirs: self.dirs_indexed.load(Ordering::SeqCst),
            truncated: self.truncated.load(Ordering::SeqCst),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }

    /// Compact status text for the launcher footer.
    pub fn status_label(&self) -> String {
        if !self.is_enabled() {
            return "File index off".to_string();
        }
        if self.is_scanning() {
            return "Indexing files…".to_string();
        }
        if let Some(err) = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return format!("File index error: {err}");
        }
        if self.is_ready() {
            return format!(
                "{} files indexed",
                self.files_indexed.load(Ordering::SeqCst)
            );
        }
        "File index pending".to_string()
    }

    /// Compact status text for the launcher footer.
    pub fn footer_status(&self) -> String {
        if !self.is_enabled() {
            return "Index off".to_string();
        }
        if self.is_scanning() {
            return "Indexing…".to_string();
        }
        if self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            return "Index error".to_string();
        }
        if self.is_ready() {
            return format!(
                "{} files indexed",
                self.files_indexed.load(Ordering::SeqCst)
            );
        }
        "Index pending".to_string()
    }

    /// Starts a background incremental reindex if none is in flight.
    ///
    /// Returns `true` if a new worker was spawned. Returns `false` when file search
    /// is disabled or a scan is already running.
    pub fn refresh(self: &Arc<Self>) -> bool {
        if !self.is_enabled() {
            return false;
        }
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_scanning() {
            return false;
        }
        // Reap the previous finished worker before replacing the handle.
        if let Some(previous) = worker.take() {
            let _ = previous.join();
        }
        if !self.enabled.load(Ordering::SeqCst) {
            return false;
        }
        if self
            .scanning
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }

        let token = CancellationToken::new();
        {
            let mut cancel = self.cancel.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = cancel.take() {
                previous.cancel();
            }
            *cancel = Some(token.clone());
        }
        let config = self.config();
        let this = Arc::clone(self);
        let spawn = thread::Builder::new()
            .name("rutoys-file-index".to_string())
            .spawn(move || {
                let started = Instant::now();
                let outcome = this.index.reindex(&config, &token);
                match outcome {
                    Ok(report) => this.record_success(report, started),
                    Err(IndexError::Cancelled) => {
                        info!("File index scan cancelled");
                    }
                    Err(IndexError::Failed(message)) => {
                        warn!(error = %message, "File index scan failed");
                        *this.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                    }
                }
                this.scanning.store(false, Ordering::SeqCst);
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
            Ok(handle) => {
                *worker = Some(handle);
                true
            }
            Err(err) => {
                warn!(error = %err, "Failed to spawn file index worker thread");
                self.scanning.store(false, Ordering::SeqCst);
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(format!("failed to spawn index worker: {err}"));
                false
            }
        }
    }

    fn record_success(&self, report: IndexReport, started: Instant) {
        let stats = match self.index.stats() {
            Ok(stats) => stats,
            Err(err) => {
                let message = err.to_string();
                warn!(error = %message, "Failed to read file index statistics");
                *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(message);
                return;
            }
        };
        self.files_indexed
            .store(stats.files as usize, Ordering::SeqCst);
        self.dirs_indexed
            .store(stats.dirs as usize, Ordering::SeqCst);
        self.truncated.store(report.truncated, Ordering::SeqCst);
        *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.ready.store(true, Ordering::SeqCst);
        self.scan_count.fetch_add(1, Ordering::SeqCst);
        info!(
            files = stats.files,
            dirs = stats.dirs,
            scanned = report.scanned,
            upserted = report.upserted,
            unchanged = report.unchanged,
            removed = report.removed,
            skipped = report.skipped,
            truncated = report.truncated,
            db_bytes = stats.db_size_bytes,
            scan_ms = format_args!("{:.1}", started.elapsed().as_secs_f64() * 1000.0),
            "File index refreshed"
        );
    }

    /// Cancels any in-flight scan and waits for the worker thread to exit.
    ///
    /// Safe to call multiple times and during application shutdown.
    pub fn shutdown(&self) {
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut cancel = self.cancel.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(token) = cancel.take() {
                token.cancel();
            }
        }
        if let Some(handle) = worker.take() {
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
        self.scanning.store(false, Ordering::SeqCst);
    }
}

impl Drop for FileIndexService {
    fn drop(&mut self) {
        // Cancel cooperatively; never join from a possible worker-thread drop.
        if let Some(token) = self.cancel.lock().unwrap_or_else(|e| e.into_inner()).take() {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_files_service_{label}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    fn wait_scan(service: &Arc<FileIndexService>) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while service.is_scanning() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!service.is_scanning(), "background scan did not finish");
    }

    #[test]
    fn background_refresh_updates_status_and_respects_disable() {
        let dir = temp_dir("refresh");
        let root = dir.join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("alpha.txt"), b"a").unwrap();
        fs::write(root.join("beta.log"), b"b").unwrap();

        let mut settings = Settings {
            file_index_dirs: vec![root.to_string_lossy().into_owned()],
            file_index_excluded_extensions: vec!["log".to_string()],
            ..Default::default()
        };
        let service = Arc::new(FileIndexService::with_db_path(
            &settings,
            dir.join("rutoys.db"),
        ));

        assert!(service.refresh());
        wait_scan(&service);
        let status = service.status();
        assert!(status.enabled);
        assert!(status.ready);
        assert_eq!(status.scans, 1);
        assert_eq!(status.files, 1);
        assert_eq!(status.dirs, 0);
        assert!(status.last_error.is_none());
        assert!(status.last_error.is_none());
        assert_eq!(service.status_label(), "1 files indexed");

        // Cancelling and shutting down is immediate and idempotent.
        service.shutdown();
        service.shutdown();
        assert!(!service.is_scanning());

        // A disabled service never scans.
        settings.file_search_enabled = false;
        let disabled = Arc::new(FileIndexService::with_db_path(
            &settings,
            dir.join("disabled.db"),
        ));
        assert!(!disabled.refresh());
        assert_eq!(disabled.status_label(), "File index off");

        let _ = fs::remove_dir_all(&dir);
    }
}
