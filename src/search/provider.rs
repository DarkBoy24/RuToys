//! Common provider interface for all search sources.

use std::fmt;

use crate::search::cancellation::CancellationToken;
use crate::search::query::ParsedQuery;
use crate::search::result::{ProviderId, SearchResult};

/// A provider failure. The engine reports it without aborting other providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub message: String,
}

impl ProviderError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

/// Inputs available to a provider for a single query execution.
pub struct ProviderRequest<'a> {
    pub query: &'a ParsedQuery,
    /// Maximum number of results this execution should return.
    pub limit: usize,
    pub cancel: &'a CancellationToken,
}

/// A source of search results.
///
/// Providers are `Send + Sync` because the engine executes eligible providers on
/// independent threads. They return structured results and never touch the UI.
pub trait SearchProvider: Send + Sync {
    /// Stable identifier.
    fn id(&self) -> ProviderId;

    /// Human-readable display name.
    fn display_name(&self) -> &'static str;

    /// Whether this provider should run for the parsed query.
    fn is_eligible(&self, query: &ParsedQuery) -> bool;

    /// Provider-specific upper bound on results (combined with the engine limit).
    fn limit(&self) -> usize {
        8
    }

    /// Executes the query, checking `request.cancel` cooperatively.
    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError>;
}
