//! Core search engine: data model, providers, ranking, cancellation and execution.

pub mod cancellation;
pub mod engine;
pub mod launch;
pub mod provider;
pub mod query;
pub mod ranking;
pub mod result;

pub use cancellation::CancellationToken;
pub use engine::{EngineConfig, SearchEngine, SearchEvent, WakeCallback};
pub use provider::{ProviderError, ProviderRequest, SearchProvider};
pub use query::{ParsedQuery, QueryMode};
pub use result::{Action, CommandId, IconKey, ProviderId, ResultId, ResultKind, SearchResult};
