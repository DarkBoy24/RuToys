//! Web search provider (`?...` prefix).
//!
//! The provider never scrapes pages and never accepts a user-supplied URL or host.
//! It only substitutes the percent-encoded query into one of the static `https`
//! templates below; the resulting URL is validated against [`WEB_SEARCH_HOSTS`]
//! again by the action layer immediately before `ShellExecuteW`.

use std::sync::Arc;

use crate::search::launch::validate_web_search_url;
use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode};
use crate::search::result::{Action, ProviderId, ResultKind, SearchResult};
use crate::settings::Settings;

/// One allow-listed web search engine with a fixed `https` URL template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebEngineSpec {
    pub key: &'static str,
    pub name: &'static str,
    pub template: &'static str,
}

/// Built-in search engines. `{query}` is replaced with a percent-encoded query.
pub const WEB_ENGINES: &[WebEngineSpec] = &[
    WebEngineSpec {
        key: "google",
        name: "Google",
        template: "https://www.google.com/search?q={query}",
    },
    WebEngineSpec {
        key: "bing",
        name: "Bing",
        template: "https://www.bing.com/search?q={query}",
    },
    WebEngineSpec {
        key: "duckduckgo",
        name: "DuckDuckGo",
        template: "https://duckduckgo.com/?q={query}",
    },
    WebEngineSpec {
        key: "brave",
        name: "Brave Search",
        template: "https://search.brave.com/search?q={query}",
    },
];

/// Engine key used when settings are missing or name an unknown engine.
pub const DEFAULT_WEB_ENGINE: &str = "google";

/// Resolves an engine key case-insensitively, falling back to the default engine.
pub fn engine_spec(key: &str) -> &'static WebEngineSpec {
    let wanted = key.trim();
    WEB_ENGINES
        .iter()
        .find(|spec| spec.key.eq_ignore_ascii_case(wanted))
        .or_else(|| {
            WEB_ENGINES
                .iter()
                .find(|spec| spec.key == DEFAULT_WEB_ENGINE)
        })
        .unwrap_or(&WEB_ENGINES[0])
}

/// RFC 3986 percent-encodes UTF-8 bytes, leaving only unreserved characters intact.
/// Spaces become `%20` and Unicode is encoded byte-for-byte.
pub fn percent_encode_query(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0F) as usize] as char);
        }
    }
    out
}

/// Builds and validates the search URL. Empty/whitespace-only queries return `None`.
pub fn build_search_url(engine: &WebEngineSpec, query: &str) -> Option<String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let encoded = percent_encode_query(trimmed);
    let url = engine.template.replace("{query}", &encoded);
    validate_web_search_url(&url).ok()?;
    Some(url)
}

/// Web search provider bound to one configured engine.
pub struct WebProvider {
    engine: &'static WebEngineSpec,
}

impl WebProvider {
    /// Creates a provider for `engine_key`, falling back to the default engine.
    pub fn new(engine_key: &str) -> Self {
        Self {
            engine: engine_spec(engine_key),
        }
    }

    /// Creates a provider from stored settings, or `None` when web search is disabled.
    pub fn from_settings(settings: &Settings) -> Option<Self> {
        settings
            .web_search_enabled
            .then(|| Self::new(&settings.web_search_engine))
    }

    pub fn engine(&self) -> &'static WebEngineSpec {
        self.engine
    }
}

impl SearchProvider for WebProvider {
    fn id(&self) -> ProviderId {
        ProviderId::WEB
    }

    fn display_name(&self) -> &'static str {
        "Web Search"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Web && !query.normalized().is_empty()
    }

    fn limit(&self) -> usize {
        1
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() || request.query.mode() != QueryMode::Web {
            return Ok(Vec::new());
        }
        let Some(raw_text) = request.query.web_text() else {
            return Ok(Vec::new());
        };
        let Some(url) = build_search_url(self.engine, raw_text) else {
            // Empty queries are rejected: no URL is constructed and nothing is returned.
            return Ok(Vec::new());
        };

        let trimmed = raw_text.trim();
        let display: String = if trimmed.chars().count() > 80 {
            let mut short: String = trimmed.chars().take(79).collect();
            short.push('…');
            short
        } else {
            trimmed.to_string()
        };
        let normalized_key: String = request.query.normalized().chars().take(200).collect();
        let key = format!("{}:{}", self.engine.key, normalized_key);
        let result = SearchResult::new(
            ProviderId::WEB,
            key,
            format!("Search {} for \"{}\"", self.engine.name, display),
            format!("Open {} in your default browser", self.engine.name),
            ResultKind::Web,
            1.0,
            Action::OpenWebSearch(Arc::from(url)),
        );
        Ok(vec![result])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;

    fn run(provider: &WebProvider, query: &str) -> Vec<SearchResult> {
        let cancel = CancellationToken::new();
        let parsed = ParsedQuery::parse(query);
        if !provider.is_eligible(&parsed) {
            return Vec::new();
        }
        provider
            .search(&ProviderRequest {
                query: &parsed,
                limit: provider.limit(),
                cancel: &cancel,
            })
            .unwrap()
    }

    #[test]
    fn engine_table_and_default_selection_are_trusted() {
        assert_eq!(engine_spec("").key, "google");
        assert_eq!(engine_spec("unknown").key, "google");
        assert_eq!(engine_spec("DuckDuckGo").key, "duckduckgo");
        assert_eq!(engine_spec("BING").key, "bing");
        assert_eq!(engine_spec("brave").key, "brave");
        assert_eq!(
            WebProvider::new(&Settings::default().web_search_engine)
                .engine()
                .key,
            "google"
        );
        assert_eq!(WebProvider::new("brave").engine().name, "Brave Search");

        for spec in WEB_ENGINES {
            let url = build_search_url(spec, "rust lang").expect("valid url");
            assert!(url.starts_with("https://"), "{url}");
            assert!(validate_web_search_url(&url).is_ok(), "{url}");
        }
        let settings = Settings {
            web_search_enabled: false,
            ..Default::default()
        };
        assert!(WebProvider::from_settings(&settings).is_none());
    }

    #[test]
    fn percent_encodes_unicode_and_reserved_characters() {
        assert_eq!(percent_encode_query("rust lang"), "rust%20lang");
        assert_eq!(
            percent_encode_query("a&b=c?d#e/f%g"),
            "a%26b%3Dc%3Fd%23e%2Ff%25g"
        );
        assert_eq!(percent_encode_query("全角"), "%E5%85%A8%E8%A7%92");
        assert_eq!(percent_encode_query("café"), "caf%C3%A9");
        assert_eq!(percent_encode_query("safe-._~AZaz09"), "safe-._~AZaz09");

        let url = build_search_url(engine_spec("duckduckgo"), "  全角 & = ?  ").unwrap();
        assert_eq!(
            url,
            "https://duckduckgo.com/?q=%E5%85%A8%E8%A7%92%20%26%20%3D%20%3F"
        );
        assert!(validate_web_search_url(&url).is_ok());
    }

    #[test]
    fn empty_queries_and_other_modes_are_rejected() {
        let provider = WebProvider::new("google");
        assert!(run(&provider, "?").is_empty());
        assert!(run(&provider, "?    ").is_empty());
        assert!(run(&provider, "rust").is_empty());
        assert!(run(&provider, ">refresh").is_empty());
        assert!(build_search_url(provider.engine(), "  ").is_none());

        let parsed = ParsedQuery::parse("?");
        assert!(!provider.is_eligible(&parsed));
        let cancel = CancellationToken::new();
        let results = provider
            .search(&ProviderRequest {
                query: &parsed,
                limit: 1,
                cancel: &cancel,
            })
            .unwrap();
        assert!(results.is_empty());
        assert!(!provider.is_eligible(&ParsedQuery::parse(">?")));
    }

    #[test]
    fn returns_single_structured_web_result_with_stable_id() {
        let provider = WebProvider::new("bing");
        let first = run(&provider, "?  Rust 全角 ");
        assert_eq!(first.len(), 1);
        let result = &first[0];
        assert_eq!(result.provider, ProviderId::WEB);
        assert_eq!(result.kind, ResultKind::Web);
        assert_eq!(result.id.key.as_ref(), "bing:rust 全角");
        assert_eq!(result.title.as_ref(), "Search Bing for \"Rust 全角\"");
        assert!(result.subtitle.contains("Bing"));
        assert_eq!(result.score, 1.0);
        match &result.action {
            Action::OpenWebSearch(url) => {
                assert_eq!(
                    url.as_ref(),
                    "https://www.bing.com/search?q=Rust%20%E5%85%A8%E8%A7%92"
                );
                assert!(validate_web_search_url(url).is_ok());
            }
            other => panic!("unexpected action: {other:?}"),
        }
        // Same query produces the same stable ID.
        let second = run(&provider, "?rust 全角");
        assert_eq!(first[0].id, second[0].id);
        // A different engine yields a different ID.
        let google = WebProvider::new("google");
        assert_ne!(first[0].id, run(&google, "?rust 全角")[0].id);
        assert_eq!(
            run(&google, "?rust 全角")[0].action_url().as_deref(),
            Some("https://www.google.com/search?q=rust%20%E5%85%A8%E8%A7%92")
        );
    }

    #[test]
    fn long_query_is_truncated_in_title_but_complete_in_url() {
        let provider = WebProvider::new("brave");
        let long = format!("?{}", "é".repeat(120));
        let result = &run(&provider, &long)[0];
        assert!(result.title.chars().count() <= 110);
        match &result.action {
            Action::OpenWebSearch(url) => assert!(url.contains("%C3%A9".repeat(120).as_str())),
            other => panic!("unexpected action: {other:?}"),
        }
        assert!(result.id.key.chars().count() <= 210);
    }

    impl SearchResult {
        fn action_url(&self) -> Option<String> {
            match &self.action {
                Action::OpenWebSearch(url) => Some(url.to_string()),
                _ => None,
            }
        }
    }
}
