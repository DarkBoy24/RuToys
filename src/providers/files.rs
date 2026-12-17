//! File search provider.
//!
//! Windows Search (`SystemIndex`) is the primary backend. If it is unavailable, fails,
//! or returns no hits, the provider falls back to the local SQLite index built by the
//! background [`crate::files::service::FileIndexService`]. Both backends return
//! structured results with stable per-path identifiers; every launch target is
//! re-validated by the action layer before it is handed to the shell.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use tracing::debug;

use crate::files::config::path_key;
use crate::files::search_api::query_windows_search;
use crate::files::sqlite::{FileHit, FileIndex};
use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode, normalize};
use crate::search::ranking;
use crate::search::result::{Action, IconKey, ProviderId, ResultKind, SearchResult};

/// Maximum number of file results returned per query.
const MAX_FILE_RESULTS: usize = 32;

/// Searches files indexed by Windows Search and the local SQLite fallback index.
pub struct FileProvider {
    index: Arc<FileIndex>,
    windows_search: bool,
}

impl FileProvider {
    /// Creates a provider using Windows Search first and the SQLite index as fallback.
    pub fn new(index: Arc<FileIndex>) -> Self {
        Self {
            index,
            windows_search: true,
        }
    }

    /// Creates a provider that only queries the local SQLite index (used in tests and
    /// environments where Windows Search is known to be unavailable).
    pub fn sqlite_only(index: Arc<FileIndex>) -> Self {
        Self {
            index,
            windows_search: false,
        }
    }

    pub fn index(&self) -> &FileIndex {
        &self.index
    }

    fn windows_hits_to_results(
        &self,
        normalized: &str,
        hits: Vec<crate::files::WindowsSearchHit>,
        limit: usize,
    ) -> Vec<SearchResult> {
        let mut scored: Vec<(f32, SearchResult)> = Vec::with_capacity(hits.len());
        let mut seen: HashSet<String> = HashSet::new();
        for hit in hits {
            let Some(key) = path_key(&hit.path) else {
                continue;
            };
            if !seen.insert(key) {
                continue;
            }
            let name = if hit.name.trim().is_empty() {
                hit.path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                hit.name
            };
            if name.is_empty() {
                continue;
            }
            let is_dir = fs::metadata(&hit.path)
                .map(|meta| meta.is_dir())
                .unwrap_or(false);
            let score = ranking::best_score(normalized, &normalize(&name))
                .unwrap_or(0.5)
                .clamp(0.0, 1.0);
            let result = build_result(hit.path, &name, is_dir, score);
            scored.push((score, result));
        }
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.title.to_lowercase().cmp(&b.1.title.to_lowercase()))
                .then_with(|| a.1.id.key.cmp(&b.1.id.key))
        });
        scored.truncate(limit);
        scored.into_iter().map(|(_, result)| result).collect()
    }

    fn sqlite_hits_to_results(&self, hits: Vec<FileHit>, limit: usize) -> Vec<SearchResult> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut results = Vec::with_capacity(hits.len());
        for hit in hits {
            if results.len() >= limit {
                break;
            }
            let Some(key) = path_key(&hit.path) else {
                continue;
            };
            if !seen.insert(key) {
                continue;
            }
            results.push(build_result(
                hit.path,
                &hit.name,
                hit.is_dir,
                hit.score.clamp(0.0, 1.0),
            ));
        }
        results
    }
}

fn build_result(path: PathBuf, name: &str, is_dir: bool, score: f32) -> SearchResult {
    let key = path_key(&path).unwrap_or_else(|| path.to_string_lossy().to_lowercase());
    let subtitle = path
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default();
    let icon_key = IconKey(Arc::from(path.to_string_lossy().into_owned()));
    let kind = if is_dir {
        ResultKind::Folder
    } else {
        ResultKind::File
    };
    SearchResult::new(
        ProviderId::FILES,
        key,
        name,
        subtitle,
        kind,
        score,
        Action::OpenFile(Arc::new(path)),
    )
    .with_icon(icon_key)
}

impl SearchProvider for FileProvider {
    fn id(&self) -> ProviderId {
        ProviderId::FILES
    }

    fn display_name(&self) -> &'static str {
        "Files"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Search && query.normalized().chars().count() >= 2
    }

    fn limit(&self) -> usize {
        6
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let normalized = request.query.normalized();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }
        let limit = request.limit.clamp(1, MAX_FILE_RESULTS);

        if self.windows_search {
            match query_windows_search(normalized, limit, request.cancel) {
                Ok(hits) if !hits.is_empty() => {
                    if request.cancel.is_cancelled() {
                        return Ok(Vec::new());
                    }
                    return Ok(self.windows_hits_to_results(normalized, hits, limit));
                }
                Ok(_) => {}
                Err(err) => {
                    debug!(error = %err, "Windows Search unavailable; using SQLite file index");
                }
            }
        }
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }

        match self.index.search(normalized, limit, request.cancel) {
            Ok(hits) => Ok(self.sqlite_hits_to_results(hits, limit)),
            Err(crate::files::IndexError::Cancelled) => Ok(Vec::new()),
            Err(err) => {
                if request.cancel.is_cancelled() {
                    Ok(Vec::new())
                } else {
                    Err(ProviderError::new(format!(
                        "local file index query failed: {err}"
                    )))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::config::FileIndexConfig;
    use crate::search::cancellation::CancellationToken;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rutoys_file_provider_{label}_{}_{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(std::fs::canonicalize(&dir).unwrap())
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn search(provider: &FileProvider, query: &str, limit: usize) -> Vec<SearchResult> {
        let parsed = ParsedQuery::parse(query);
        if !provider.is_eligible(&parsed) {
            return Vec::new();
        }
        let cancel = CancellationToken::new();
        provider
            .search(&ProviderRequest {
                query: &parsed,
                limit,
                cancel: &cancel,
            })
            .unwrap()
    }

    #[test]
    fn sqlite_fallback_returns_structured_file_and_folder_results() {
        let dir = TempDir::new("fallback");
        let root = dir.0.join("root");
        std::fs::create_dir_all(root.join("Project Notes")).unwrap();
        std::fs::write(root.join("Project Notes").join("Budget 2026.xlsx"), b"data").unwrap();
        std::fs::write(root.join("Café Menu.pdf"), b"pdf").unwrap();

        let index = Arc::new(FileIndex::new(dir.0.join("rutoys.db")));
        let config = FileIndexConfig::for_roots(vec![root.clone()]);
        let cancel = CancellationToken::new();
        index.reindex(&config, &cancel).unwrap();

        let provider = FileProvider::sqlite_only(Arc::clone(&index));
        let folders = search(&provider, "project", 8);
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].kind, ResultKind::Folder);
        let files = search(&provider, "budget", 8);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].kind, ResultKind::File);
        let results: Vec<SearchResult> = folders.into_iter().chain(files).collect();
        for result in &results {
            assert_eq!(result.provider, ProviderId::FILES);
            assert!(result.icon.is_some());
            match (&result.kind, &result.action) {
                (ResultKind::Folder, Action::OpenFile(path)) => {
                    assert!(path.is_dir(), "folder results open a directory")
                }
                (ResultKind::File, Action::OpenFile(path)) => assert!(path.is_file()),
                other => panic!("unexpected result shape: {other:?}"),
            }
            assert!(!result.subtitle.is_empty());
            assert!(result.score >= 0.0 && result.score <= 1.0);
        }
        // Stable ID is the lower-cased path.
        let first = &results[0];
        let Action::OpenFile(path) = &first.action else {
            panic!("expected OpenFile action");
        };
        assert_eq!(first.id.key.as_ref(), path.to_string_lossy().to_lowercase());

        let unicode = search(&provider, "café", 8);
        assert_eq!(unicode.len(), 1);
        assert_eq!(unicode[0].title.as_ref(), "Café Menu.pdf");
        assert_eq!(unicode[0].kind, ResultKind::File);

        // Short and punctuation-only queries are ineligible or return nothing.
        assert!(search(&provider, "p", 8).is_empty());
        assert!(search(&provider, "??", 8).is_empty());
        assert!(search(&provider, "&&", 8).is_empty());
    }

    #[test]
    fn honors_cancellation_and_result_limit() {
        let dir = TempDir::new("cancel");
        let root = dir.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..10 {
            std::fs::write(root.join(format!("report {i:02}.txt")), b"x").unwrap();
        }
        let index = Arc::new(FileIndex::new(dir.0.join("rutoys.db")));
        let cancel = CancellationToken::new();
        index
            .reindex(&FileIndexConfig::for_roots(vec![root]), &cancel)
            .unwrap();
        let provider = FileProvider::sqlite_only(index);

        let results = search(&provider, "report", 3);
        assert_eq!(results.len(), 3);

        let parsed = ParsedQuery::parse("report");
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let results = provider
            .search(&ProviderRequest {
                query: &parsed,
                limit: 6,
                cancel: &cancelled,
            })
            .unwrap();
        assert!(results.is_empty());
    }

    #[test]
    fn query_mode_and_non_file_providers_are_unaffected() {
        let dir = TempDir::new("modes");
        let index = Arc::new(FileIndex::new(dir.0.join("rutoys.db")));
        let provider = FileProvider::sqlite_only(index);
        assert!(!provider.is_eligible(&ParsedQuery::parse("")));
        assert!(!provider.is_eligible(&ParsedQuery::parse("a")));
        assert!(provider.is_eligible(&ParsedQuery::parse("ab")));
        assert!(!provider.is_eligible(&ParsedQuery::parse(">ab")));
    }
}
