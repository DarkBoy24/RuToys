//! Windows Settings shortcuts backed by documented `ms-settings:` URIs.

use std::sync::Arc;

use crate::search::launch::validate_uri;
use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode, normalize};
use crate::search::ranking;
use crate::search::result::{Action, ProviderId, ResultKind, SearchResult};

/// One allow-listed Windows Settings page.
#[derive(Debug, Clone, Copy)]
pub struct SettingSpec {
    pub key: &'static str,
    pub title: &'static str,
    pub uri: &'static str,
    pub keywords: &'static str,
}

/// Documented Windows Settings URIs. Only these exact URIs can ever be launched.
pub const SETTINGS: &[SettingSpec] = &[
    SettingSpec {
        key: "display",
        title: "Display settings",
        uri: "ms-settings:display",
        keywords: "display monitor screen resolution brightness scale night light",
    },
    SettingSpec {
        key: "sound",
        title: "Sound settings",
        uri: "ms-settings:sound",
        keywords: "sound audio volume speakers microphone output input devices",
    },
    SettingSpec {
        key: "bluetooth",
        title: "Bluetooth settings",
        uri: "ms-settings:bluetooth",
        keywords: "bluetooth wireless devices pairing",
    },
    SettingSpec {
        key: "network",
        title: "Network settings",
        uri: "ms-settings:network",
        keywords: "network wifi wi-fi ethernet internet connection adapter",
    },
    SettingSpec {
        key: "installed-apps",
        title: "Installed apps",
        uri: "ms-settings:appsfeatures",
        keywords: "installed apps programs uninstall software applications features",
    },
    SettingSpec {
        key: "windows-update",
        title: "Windows Update",
        uri: "ms-settings:windowsupdate",
        keywords: "windows update updates patches security",
    },
    SettingSpec {
        key: "personalization",
        title: "Personalization",
        uri: "ms-settings:personalization",
        keywords: "personalization wallpaper theme background colors lock screen",
    },
    SettingSpec {
        key: "power",
        title: "Power & sleep settings",
        uri: "ms-settings:powersleep",
        keywords: "power sleep battery battery saver energy screen timeout",
    },
    SettingSpec {
        key: "about",
        title: "About your PC",
        uri: "ms-settings:about",
        keywords: "about system information pc specifications device",
    },
    SettingSpec {
        key: "keyboard",
        title: "Keyboard settings",
        uri: "ms-settings:keyboard",
        keywords: "keyboard typing input",
    },
    SettingSpec {
        key: "mouse",
        title: "Mouse & touchpad settings",
        uri: "ms-settings:mousetouchpad",
        keywords: "mouse touchpad cursor pointer scroll",
    },
    SettingSpec {
        key: "date-time",
        title: "Date & time settings",
        uri: "ms-settings:dateandtime",
        keywords: "date time clock timezone calendar",
    },
    SettingSpec {
        key: "language",
        title: "Language & region",
        uri: "ms-settings:regionlanguage",
        keywords: "language region locale keyboard input speech",
    },
    SettingSpec {
        key: "default-apps",
        title: "Default apps",
        uri: "ms-settings:defaultapps",
        keywords: "default apps file associations browser mail",
    },
    SettingSpec {
        key: "taskbar",
        title: "Taskbar settings",
        uri: "ms-settings:taskbar",
        keywords: "taskbar system tray",
    },
    SettingSpec {
        key: "notifications",
        title: "Notifications settings",
        uri: "ms-settings:notifications",
        keywords: "notifications alerts focus assist do not disturb",
    },
    SettingSpec {
        key: "storage",
        title: "Storage settings",
        uri: "ms-settings:storagesense",
        keywords: "storage disk space drives cleanup sense",
    },
    SettingSpec {
        key: "startup-apps",
        title: "Startup apps",
        uri: "ms-settings:startupapps",
        keywords: "startup apps boot startup login",
    },
    SettingSpec {
        key: "privacy",
        title: "Privacy settings",
        uri: "ms-settings:privacy",
        keywords: "privacy permissions location camera microphone",
    },
];

/// Exact allowlist of supported settings URIs.
pub fn supported_uris() -> Vec<&'static str> {
    SETTINGS.iter().map(|s| s.uri).collect()
}

/// Validates a settings URI against the static allowlist.
pub fn is_supported_uri(uri: &str) -> bool {
    validate_uri(uri, &supported_uris()).is_ok()
}

pub struct SettingsProvider;

impl SearchProvider for SettingsProvider {
    fn id(&self) -> ProviderId {
        ProviderId::SETTINGS
    }

    fn display_name(&self) -> &'static str {
        "Windows Settings"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Search && query.normalized().chars().count() >= 2
    }

    fn limit(&self) -> usize {
        4
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let query = request.query.normalized();
        let mut scored: Vec<(f32, &'static SettingSpec)> = Vec::new();
        for spec in SETTINGS {
            if request.cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            let title_lower = normalize(spec.title);
            let combined = format!("{} {}", title_lower, spec.keywords);
            let score = ranking::best_score(query, &combined);
            if let Some(score) = score {
                // Require a reasonably strong match so settings don't drown out applications.
                if score >= 0.62 {
                    scored.push((score, spec));
                }
            }
        }
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.title.to_lowercase().cmp(&b.1.title.to_lowercase()))
        });
        scored.truncate(request.limit);

        Ok(scored
            .into_iter()
            .map(|(score, spec)| {
                SearchResult::new(
                    ProviderId::SETTINGS,
                    Arc::from(spec.key),
                    spec.title,
                    "Windows Settings",
                    ResultKind::Settings,
                    score,
                    Action::OpenUri(Arc::from(spec.uri)),
                )
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;

    fn run(query: &str) -> Vec<SearchResult> {
        let provider = SettingsProvider;
        let cancel = CancellationToken::new();
        let parsed = ParsedQuery::parse(query);
        provider
            .search(&ProviderRequest {
                query: &parsed,
                limit: provider.limit(),
                cancel: &cancel,
            })
            .unwrap()
    }

    #[test]
    fn matches_common_settings_case_insensitively() {
        assert_eq!(run("DISPLAY")[0].title.as_ref(), "Display settings");
        assert_eq!(run("sound")[0].title.as_ref(), "Sound settings");
        assert_eq!(run("bluetooth")[0].title.as_ref(), "Bluetooth settings");
        assert_eq!(run("network")[0].title.as_ref(), "Network settings");
        assert_eq!(run("installed apps")[0].title.as_ref(), "Installed apps");
        assert_eq!(run("windows update")[0].title.as_ref(), "Windows Update");
        assert_eq!(run("personalization")[0].title.as_ref(), "Personalization");
        assert_eq!(run("power")[0].title.as_ref(), "Power & sleep settings");
    }

    #[test]
    fn only_allowlisted_uris_are_supported() {
        for spec in SETTINGS {
            assert!(is_supported_uri(spec.uri), "{}", spec.uri);
        }
        assert!(!is_supported_uri("ms-settings:display;calc"));
        assert!(!is_supported_uri("shell:startup"));
        assert!(!is_supported_uri("https://example.com"));
        assert!(!is_supported_uri(""));
    }

    #[test]
    fn results_only_use_documented_uris() {
        for result in run("settings") {
            match &result.action {
                Action::OpenUri(uri) => assert!(is_supported_uri(uri)),
                other => panic!("unexpected action: {other:?}"),
            }
        }
    }
}
