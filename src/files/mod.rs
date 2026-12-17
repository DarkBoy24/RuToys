//! File search foundation: configuration, Windows Search backend and SQLite fallback index.

pub mod config;
pub mod search_api;
pub mod service;
pub mod sqlite;

pub use config::FileIndexConfig;
pub use search_api::{WindowsSearchHit, build_contains_query, query_windows_search};
pub use service::{FileIndexService, FileIndexStatus};
pub use sqlite::{FileHit, FileIndex, IndexError, IndexReport, IndexStats};
