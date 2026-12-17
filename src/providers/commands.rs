//! Restricted built-in command provider.
//!
//! Commands must be explicitly registered in [`COMMANDS`]. Query text is only used to
//! match against that static table; it never becomes a command line, script, or shell
//! invocation. Execution requires deliberate selection in the launcher, and
//! destructive commands additionally require an explicit second confirmation.

use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode};
use crate::search::ranking;
use crate::search::result::{Action, CommandId, ProviderId, ResultKind, SearchResult};

/// Coarse grouping used to present commands and reason about their risk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandCategory {
    /// Harmless launcher maintenance and diagnostics.
    Launcher,
    /// System actions that need explicit confirmation because they are disruptive
    /// or irreversible.
    Destructive,
}

/// A registered command. The `id` is the only thing ever executed.
#[derive(Debug, Clone, Copy)]
pub struct CommandSpec {
    pub id: CommandId,
    pub name: &'static str,
    pub description: &'static str,
    pub keywords: &'static str,
    pub category: CommandCategory,
    pub requires_confirmation: bool,
}

/// The complete command allowlist.
pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        id: CommandId::RefreshApplications,
        name: "Refresh applications",
        description: "Rescan Start Menu and registered application shortcuts",
        keywords: "refresh reload rescan applications apps index",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::RefreshFiles,
        name: "Refresh file index",
        description: "Rescan configured document folders in the background",
        keywords: "refresh rescan rebuild files file index sqlite search",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::OpenSettingsFile,
        name: "Open settings file",
        description: "Open RuToys settings.toml in the default editor",
        keywords: "open settings config configuration toml",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::OpenLogFolder,
        name: "Open log folder",
        description: "Open the RuToys log directory",
        keywords: "open logs log folder directory diagnostics",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::CopyVersion,
        name: "Copy version",
        description: "Copy the RuToys version string to the clipboard",
        keywords: "copy version about info",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::Quit,
        name: "Quit RuToys",
        description: "Exit the launcher process",
        keywords: "quit exit close",
        category: CommandCategory::Launcher,
        requires_confirmation: false,
    },
    CommandSpec {
        id: CommandId::Shutdown,
        name: "Shut down",
        description: "Shut down Windows — requires confirmation",
        keywords: "shutdown shut down power off turn off computer pc system",
        category: CommandCategory::Destructive,
        requires_confirmation: true,
    },
    CommandSpec {
        id: CommandId::Restart,
        name: "Restart",
        description: "Restart Windows — requires confirmation",
        keywords: "restart reboot windows computer pc system",
        category: CommandCategory::Destructive,
        requires_confirmation: true,
    },
    CommandSpec {
        id: CommandId::EmptyRecycleBin,
        name: "Empty Recycle Bin",
        description: "Permanently delete Recycle Bin items — requires confirmation",
        keywords: "empty clear recycle bin trash delete permanently",
        category: CommandCategory::Destructive,
        requires_confirmation: true,
    },
];

/// Finds a registered command by identifier.
pub fn command_spec(id: CommandId) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.id == id)
}

/// Returns true when executing `id` requires a second explicit confirmation.
pub fn requires_confirmation(id: CommandId) -> bool {
    command_spec(id).is_some_and(|spec| spec.requires_confirmation)
}

/// Footer prompt shown while a destructive command is armed.
pub fn confirmation_prompt(id: CommandId) -> Option<&'static str> {
    match id {
        CommandId::Shutdown => {
            Some("Shut down Windows? Press Enter again to confirm, Esc to cancel")
        }
        CommandId::Restart => Some("Restart Windows? Press Enter again to confirm, Esc to cancel"),
        CommandId::EmptyRecycleBin => {
            Some("Empty Recycle Bin permanently? Press Enter again to confirm, Esc to cancel")
        }
        _ => None,
    }
}

/// Outcome of gating a selected command through the confirmation state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationDecision {
    /// The command may be executed now.
    Execute,
    /// The command was armed and needs a second confirmation.
    NeedsConfirmation,
}

/// Two-step confirmation state kept on the UI thread.
///
/// Selecting a destructive command arms it; only activating the exact same command
/// again executes it. Cancelling, changing the query or moving the selection clears
/// the armed state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConfirmationState {
    pending: Option<CommandId>,
}

impl ConfirmationState {
    pub fn new() -> Self {
        Self { pending: None }
    }

    pub fn pending(&self) -> Option<CommandId> {
        self.pending
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// Gates execution of `id`. Non-destructive commands execute immediately and
    /// clear any stale armed state. Destructive commands arm on first activation and
    /// execute only when activated again.
    pub fn gate(&mut self, id: CommandId) -> ConfirmationDecision {
        if !requires_confirmation(id) {
            self.pending = None;
            return ConfirmationDecision::Execute;
        }
        if self.pending == Some(id) {
            self.pending = None;
            ConfirmationDecision::Execute
        } else {
            self.pending = Some(id);
            ConfirmationDecision::NeedsConfirmation
        }
    }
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
        10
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
        assert!(results.len() <= CommandProvider.limit());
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
        assert!(run(">shutdown /s /t 0").is_empty());
    }

    #[test]
    fn matches_aliases_and_descriptions() {
        let results = run(">reload");
        assert_eq!(results[0].title.as_ref(), "Refresh applications");
        let results = run(">quit");
        assert_eq!(results[0].title.as_ref(), "Quit RuToys");
        let results = run(">empty recycle bin");
        assert_eq!(results[0].title.as_ref(), "Empty Recycle Bin");
        assert!(matches!(
            results[0].action,
            Action::RunCommand(CommandId::EmptyRecycleBin)
        ));
    }

    #[test]
    fn destructive_commands_are_flagged_and_prompted() {
        let destructive = [
            CommandId::Shutdown,
            CommandId::Restart,
            CommandId::EmptyRecycleBin,
        ];
        for id in destructive {
            let spec = command_spec(id).expect("registered");
            assert!(spec.requires_confirmation);
            assert_eq!(spec.category, CommandCategory::Destructive);
            assert!(requires_confirmation(id));
            assert!(confirmation_prompt(id).is_some());
            assert!(spec.description.contains("confirmation"));
        }
        for spec in COMMANDS {
            if spec.id == CommandId::RefreshApplications
                || spec.id == CommandId::RefreshFiles
                || spec.id == CommandId::OpenSettingsFile
                || spec.id == CommandId::OpenLogFolder
                || spec.id == CommandId::CopyVersion
                || spec.id == CommandId::Quit
            {
                assert!(!spec.requires_confirmation);
                assert_eq!(spec.category, CommandCategory::Launcher);
            }
        }
    }

    #[test]
    fn confirmation_state_requires_explicit_second_activation() {
        let mut state = ConfirmationState::new();
        // First activation only arms; accidental Enter cannot execute.
        assert_eq!(
            state.gate(CommandId::Shutdown),
            ConfirmationDecision::NeedsConfirmation
        );
        assert_eq!(state.pending(), Some(CommandId::Shutdown));

        // Switching to a different destructive command re-arms that command.
        assert_eq!(
            state.gate(CommandId::Restart),
            ConfirmationDecision::NeedsConfirmation
        );
        assert_eq!(state.pending(), Some(CommandId::Restart));

        // Second activation of the same command executes and clears state.
        assert_eq!(
            state.gate(CommandId::Restart),
            ConfirmationDecision::Execute
        );
        assert!(!state.is_pending());

        // Cancel (Escape / query change) disarms without executing.
        assert_eq!(
            state.gate(CommandId::EmptyRecycleBin),
            ConfirmationDecision::NeedsConfirmation
        );
        state.cancel();
        assert_eq!(
            state.gate(CommandId::EmptyRecycleBin),
            ConfirmationDecision::NeedsConfirmation
        );

        // Non-destructive commands execute immediately and clear pending state.
        assert_eq!(state.gate(CommandId::Quit), ConfirmationDecision::Execute);
        assert!(!state.is_pending());
    }
}
