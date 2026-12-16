//! Query parsing and normalization shared by providers and ranking.

/// Leading character that switches the launcher into restricted command mode.
pub const COMMAND_PREFIX: char = '>';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    /// Normal application / calculator / settings search.
    Search,
    /// Restricted built-in command search (`>...`).
    Commands,
}

/// Parsed and pre-normalized query passed to every eligible provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    raw: String,
    trimmed: String,
    normalized: String,
    tokens: Vec<String>,
    mode: QueryMode,
    command_text: Option<String>,
}

impl ParsedQuery {
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim().to_string();
        if let Some(rest) = trimmed.strip_prefix(COMMAND_PREFIX) {
            let command_text = rest.trim().to_string();
            let normalized = normalize(&command_text);
            let tokens = normalized
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            Self {
                raw: raw.to_string(),
                trimmed,
                normalized,
                tokens,
                mode: QueryMode::Commands,
                command_text: Some(command_text),
            }
        } else {
            let normalized = normalize(&trimmed);
            let tokens = normalized
                .split_whitespace()
                .map(str::to_string)
                .collect::<Vec<_>>();
            Self {
                raw: raw.to_string(),
                trimmed,
                normalized,
                tokens,
                mode: QueryMode::Search,
                command_text: None,
            }
        }
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Trimmed original-cased query (used by the calculator evaluator).
    pub fn expression(&self) -> &str {
        &self.trimmed
    }

    /// Lower-cased, whitespace-collapsed query.
    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    pub fn mode(&self) -> QueryMode {
        self.mode
    }

    /// Command text without the leading `>` in command mode.
    pub fn command_text(&self) -> Option<&str> {
        self.command_text.as_deref()
    }

    pub fn is_empty(&self) -> bool {
        self.trimmed.is_empty()
    }
}

/// Normalizes text for case-insensitive matching: trims, lowercases and collapses whitespace.
pub fn normalize(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (idx, word) in input.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        for ch in word.chars() {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_whitespace_tokens_and_case() {
        let q = ParsedQuery::parse("  Visual   Studio\tCODE ");
        assert_eq!(q.raw(), "  Visual   Studio\tCODE ");
        assert_eq!(q.expression(), "Visual   Studio\tCODE");
        assert_eq!(q.normalized(), "visual studio code");
        assert_eq!(q.tokens(), &["visual", "studio", "code"]);
        assert_eq!(q.mode(), QueryMode::Search);
        assert!(q.command_text().is_none());
        assert!(!q.is_empty());
    }

    #[test]
    fn empty_query_is_detected() {
        assert!(ParsedQuery::parse("").is_empty());
        assert!(ParsedQuery::parse("   \t").is_empty());
        // A bare command prefix is not empty: it lists all registered commands.
        let commands = ParsedQuery::parse(">");
        assert!(!commands.is_empty());
        assert_eq!(commands.mode(), QueryMode::Commands);
        assert_eq!(commands.command_text(), Some(""));
    }

    #[test]
    fn command_mode_strips_prefix() {
        let q = ParsedQuery::parse(">  Refresh  Apps");
        assert_eq!(q.mode(), QueryMode::Commands);
        assert_eq!(q.command_text(), Some("Refresh  Apps"));
        assert_eq!(q.normalized(), "refresh apps");
        assert_eq!(q.tokens(), &["refresh", "apps"]);
    }

    #[test]
    fn unicode_case_folding() {
        let q = ParsedQuery::parse("Café ÉCOLE");
        assert_eq!(q.normalized(), "café école");
        assert_eq!(q.tokens(), &["café", "école"]);
    }
}
