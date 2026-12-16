//! Restricted built-in command provider.
//!
//! Commands must be explicitly registered in [`COMMANDS`]. Query text is only used to
//! match against that static table; it never becomes a command line, script, or shell
//! invocation. Execution requires deliberate selection in the launcher.

use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode};
use crate::search::ranking;
use crate::search::result::{Action, CommandId, ProviderId, ResultKind, SearchResult};

/// A registered command. The `id` is the only thing ever executed.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub id: CommandId,
    pub name: &'static str,
    pub description: &'static str,
    pub keywords: &'static str,
}

/// The complete command allowlist.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: CommandId::RefreshApplications,
        name: "Refresh applications",
        description: "Rescan Start Menu and registered application shortcuts",
        keywords: "refresh reload rescan applications apps index",
    },
    CommandSpec {
        id: CommandId::OpenSettingsFile,
        name: "Open settings file",
        description: "Open RuToys settings.toml in the default editor",
        keywords: "open settings config configuration toml",
    },
    CommandSpec {
        id: CommandId::OpenLogFolder,
        name: "Open log folder",
        description: "Open the RuToys log directory",
        keywords: "open logs log folder directory diagnostics",
    },
    CommandSpec {
        id: CommandId::CopyVersion,
        name: "Copy version",
        description: "Copy the RuToys version string to the clipboard",
        keywords: "copy version about info",
    },
    CommandSpec {
        id: CommandId::Quit,
        name: "Quit RuToys",
        description: "Exit the launcher process",
        keywords: "quit exit close shutdown",
    },
];

/// Finds a registered command by identifier.
pub fn command_spec(id: CommandId) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.id == id)
}

pub struct CommandProvider;

impl SearchProvider for CommandProvider {
    fn id(&self) -> ProviderId {
        ProviderId::COMMANDS
    }

    fn display_name(&self) -> &'static str {
        "Commands"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Commands
    }

    fn limit(&self) -> usize {
        6
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let text = request.query.normalized();
        let mut scored: Vec<(f32, &'static CommandSpec)> = Vec::new();
        for spec in COMMANDS {
            if request.cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            if text.is_empty() {
                scored.push((0.9, spec));
                continue;
            }
            let haystack = format!(
                "{} {} {}",
                crate::search::query::normalize(spec.name),
                spec.keywords,
                spec.id.key()
            );
            if let Some(score) = ranking::best_score(text, &haystack) {
                if score >= 0.45 {
                    scored.push((score, spec));
                }
            }
        }
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
        });
        scored.truncate(request.limit);

        Ok(scored
            .into_iter()
            .map(|(score, spec)| {
                SearchResult::new(
                    ProviderId::COMMANDS,
                    spec.id.key(),
                    spec.name,
                    spec.description,
                    ResultKind::Command,
                    score,
                    Action::RunCommand(spec.id),
                )
            })
            .collect())
    }
}

/// Validates that a command result is one of the registered identifiers before execution.
pub fn validate_command_id(id: CommandId) -> bool {
    command_spec(id).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;

    fn run(query: &str) -> Vec<SearchResult> {
        let provider = CommandProvider;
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
    fn requires_command_prefix() {
        assert!(run("refresh").is_empty());
        assert!(run("quit").is_empty());
        assert!(!run(">refresh").is_empty());
    }

    #[test]
    fn only_registered_commands_are_returned() {
        let results = run(">");
        assert_eq!(results.len(), COMMANDS.len());
        for result in &results {
            match result.action {
                Action::RunCommand(id) => assert!(validate_command_id(id)),
                _ => panic!("command result must carry a RunCommand action"),
            }
        }
    }

    #[test]
    fn unknown_commands_return_nothing() {
        assert!(run(">definitely-not-a-command").is_empty());
        assert!(run(">powershell -c calc").is_empty());
        assert!(run(">cmd /c dir").is_empty());
    }

    #[test]
    fn matches_aliases_and_descriptions() {
        let results = run(">reload");
        assert_eq!(results[0].title.as_ref(), "Refresh applications");
        let results = run(">quit");
        assert_eq!(results[0].title.as_ref(), "Quit RuToys");
    }
}
