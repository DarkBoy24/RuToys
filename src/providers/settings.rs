//! Windows Settings shortcuts backed by documented `ms-settings:` URIs, plus
//! RuToys preference entries for settings that actually exist in `settings.toml`.
//!
//! Windows Settings entries are *open* actions (`Action::OpenUri`, kind
//! `Settings`). RuToys preference entries are *edit* actions: they open the real
//! `settings.toml` file in the user's default editor via the registered
//! `OpenSettingsFile` command (`Action::RunCommand`, kind `SettingsEdit`). There
//! is no in-app settings UI, so no preference is presented as directly toggleable.

use std::sync::Arc;

use crate::search::launch::validate_uri;
use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode, normalize};
use crate::search::ranking;
use crate::search::result::{Action, CommandId, ProviderId, ResultKind, SearchResult};

/// One allow-listed Windows Settings page.
#[derive(Debug, Clone, Copy)]
pub struct SettingSpec {
    pub key: &'static str,
    pub title: &'static str,
    pub uri: &'static str,
    pub keywords: &'static str,
}

/// One RuToys preference backed by a real `Settings` field in `settings.toml`.
#[derive(Debug, Clone, Copy)]
pub struct PreferenceSpec {
    pub key: &'static str,
    pub title: &'static str,
    /// Actual `settings.toml` key that this entry helps the user edit.
    pub setting_name: &'static str,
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
        keywords: "network ethernet internet connection adapter status",
    },
    SettingSpec {
        key: "wifi",
        title: "Wi-Fi settings",
        uri: "ms-settings:network-wifi",
        keywords: "wifi wi-fi wireless network internet connection hotspot",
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
        keywords: "power sleep battery saver energy screen timeout",
    },
    SettingSpec {
        key: "battery-saver",
        title: "Battery saver",
        uri: "ms-settings:batterysaver",
        keywords: "battery saver battery level power energy charge",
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
    SettingSpec {
        key: "accessibility",
        title: "Accessibility settings",
        uri: "ms-settings:easeofaccess",
        keywords: "accessibility ease of access narrator magnifier contrast text cursor keyboard",
    },
    SettingSpec {
        key: "accounts",
        title: "Account settings",
        uri: "ms-settings:yourinfo",
        keywords: "accounts account user profile sign in your info email",
    },
    SettingSpec {
        key: "email-accounts",
        title: "Email & accounts",
        uri: "ms-settings:emailandaccounts",
        keywords: "email accounts work school microsoft account exchange",
    },
    SettingSpec {
        key: "sign-in-options",
        title: "Sign-in options",
        uri: "ms-settings:signinoptions",
        keywords: "sign in options password pin windows hello security login",
    },
];

/// RuToys preferences that exist in [`crate::settings::Settings`]. Each entry
/// helps the user edit its real `settings.toml` key; nothing here pretends to
/// toggle a value directly.
pub const PREFERENCES: &[PreferenceSpec] = &[
    PreferenceSpec {
        key: "pref-hotkey",
        title: "Activation hotkey",
        setting_name: "hotkey",
        keywords: "hotkey shortcut activation keybinding toggle launcher keyboard alt space",
    },
    PreferenceSpec {
        key: "pref-theme",
        title: "RuToys theme",
        setting_name: "theme",
        keywords: "theme dark light system appearance color color scheme",
    },
    PreferenceSpec {
        key: "pref-backdrop",
        title: "RuToys backdrop",
        setting_name: "backdrop",
        keywords: "backdrop acrylic mica solid transparency blur material",
    },
    PreferenceSpec {
        key: "pref-launcher-width",
        title: "Launcher width",
        setting_name: "launcher_width_dip",
        keywords: "launcher width size dimension window pixels dip wide narrow",
    },
    PreferenceSpec {
        key: "pref-hide-on-focus-loss",
        title: "Hide on focus loss",
        setting_name: "hide_on_focus_loss",
        keywords: "hide focus loss blur deactivate hide automatically",
    },
    PreferenceSpec {
        key: "pref-clear-on-hide",
        title: "Clear query on hide",
        setting_name: "clear_on_hide",
        keywords: "clear query text hide reset launcher",
    },
    PreferenceSpec {
        key: "pref-trim-memory",
        title: "Trim memory on hide",
        setting_name: "trim_memory_on_hide",
        keywords: "trim memory working set ram hide idle",
    },
    PreferenceSpec {
        key: "pref-file-search",
        title: "File search",
        setting_name: "file_search_enabled",
        keywords: "file search files enabled enable disable toggle index",
    },
    PreferenceSpec {
        key: "pref-index-dirs",
        title: "Indexed folders",
        setting_name: "file_index_dirs",
        keywords: "indexed folders directories roots file index locations include",
    },
    PreferenceSpec {
        key: "pref-excluded-dirs",
        title: "Excluded folders",
        setting_name: "file_index_excluded_dirs",
        keywords: "excluded folders directories skip file index exclude",
    },
    PreferenceSpec {
        key: "pref-excluded-ext",
        title: "Excluded file extensions",
        setting_name: "file_index_excluded_extensions",
        keywords: "excluded extensions file types skip file index exclude",
    },
    PreferenceSpec {
        key: "pref-index-depth",
        title: "File index depth",
        setting_name: "file_index_max_depth",
        keywords: "depth recursion subfolders nested file index max limit",
    },
    PreferenceSpec {
        key: "pref-index-entries",
        title: "File index entry cap",
        setting_name: "file_index_max_entries",
        keywords: "entries cap limit files file index max maximum",
    },
    PreferenceSpec {
        key: "pref-web-search",
        title: "Web search",
        setting_name: "web_search_enabled",
        keywords: "web search internet enabled enable disable toggle browser",
    },
    PreferenceSpec {
        key: "pref-web-engine",
        title: "Default search engine",
        setting_name: "web_search_engine",
        keywords: "default search engine web google bing duckduckgo brave browser internet",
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

#[derive(Clone, Copy)]
enum Entry {
    Windows(&'static SettingSpec),
    Preference(&'static PreferenceSpec),
}

pub struct SettingsProvider;

impl SettingsProvider {
    fn score_windows(spec: &'static SettingSpec, query: &str) -> Option<f32> {
        let title_lower = normalize(spec.title);
        let combined = format!("{} {}", title_lower, spec.keywords);
        ranking::best_score(query, &combined)
    }

    fn score_preference(spec: &'static PreferenceSpec, query: &str) -> Option<f32> {
        let title_lower = normalize(spec.title);
        let combined = format!("{} {}", title_lower, spec.keywords);
        ranking::best_score(query, &combined)
    }
}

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
        6
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let query = request.query.normalized();
        let mut scored: Vec<(f32, Entry)> = Vec::new();
        for spec in SETTINGS {
            if request.cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            if let Some(score) = Self::score_windows(spec, query) {
                // Require a reasonably strong match so settings don't drown out applications.
                if score >= 0.62 {
                    scored.push((score, Entry::Windows(spec)));
                }
            }
        }
        for spec in PREFERENCES {
            if request.cancel.is_cancelled() {
                return Ok(Vec::new());
            }
            if let Some(score) = Self::score_preference(spec, query) {
                if score >= 0.62 {
                    // Slight discount so Windows Settings pages win ties.
                    scored.push((score * 0.99, Entry::Preference(spec)));
                }
            }
        }
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0).then_with(|| match (&a.1, &b.1) {
                (Entry::Windows(a), Entry::Windows(b)) => {
                    a.title.to_lowercase().cmp(&b.title.to_lowercase())
                }
                (Entry::Preference(a), Entry::Preference(b)) => {
                    a.title.to_lowercase().cmp(&b.title.to_lowercase())
                }
                (Entry::Windows(_), Entry::Preference(_)) => std::cmp::Ordering::Less,
                (Entry::Preference(_), Entry::Windows(_)) => std::cmp::Ordering::Greater,
            })
        });
        scored.truncate(request.limit);

        Ok(scored
            .into_iter()
            .map(|(score, entry)| match entry {
                Entry::Windows(spec) => SearchResult::new(
                    ProviderId::SETTINGS,
                    Arc::from(spec.key),
                    spec.title,
                    "Windows Settings · opens page",
                    ResultKind::Settings,
                    score,
                    Action::OpenUri(Arc::from(spec.uri)),
                ),
                Entry::Preference(spec) => SearchResult::new(
                    ProviderId::SETTINGS,
                    Arc::from(spec.key),
                    spec.title,
                    format!(
                        "RuToys preference · edit `{}` in settings.toml",
                        spec.setting_name
                    ),
                    ResultKind::SettingsEdit,
                    score,
                    Action::RunCommand(CommandId::OpenSettingsFile),
                ),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;
    use crate::settings::Settings;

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
        assert_eq!(run("wifi")[0].title.as_ref(), "Wi-Fi settings");
        assert_eq!(run("wi-fi")[0].title.as_ref(), "Wi-Fi settings");
        assert_eq!(run("installed apps")[0].title.as_ref(), "Installed apps");
        assert_eq!(run("windows update")[0].title.as_ref(), "Windows Update");
        assert_eq!(run("personalization")[0].title.as_ref(), "Personalization");
        assert_eq!(run("power")[0].title.as_ref(), "Power & sleep settings");
        assert_eq!(run("battery")[0].title.as_ref(), "Battery saver");
        assert_eq!(
            run("accessibility")[0].title.as_ref(),
            "Accessibility settings"
        );
        assert!(
            run("accounts")
                .iter()
                .any(|r| r.title.as_ref() == "Account settings")
        );
        assert!(
            run("email accounts")
                .iter()
                .any(|r| r.title.as_ref() == "Email & accounts")
        );
        assert_eq!(run("storage")[0].title.as_ref(), "Storage settings");
        assert_eq!(run("default apps")[0].title.as_ref(), "Default apps");
        assert_eq!(
            run("notifications")[0].title.as_ref(),
            "Notifications settings"
        );
        assert_eq!(run("privacy")[0].title.as_ref(), "Privacy settings");
    }

    #[test]
    fn only_allowlisted_uris_are_supported() {
        for spec in SETTINGS {
            assert!(is_supported_uri(spec.uri), "{}", spec.uri);
            assert!(spec.uri.starts_with("ms-settings:"), "{}", spec.uri);
        }
        assert!(!is_supported_uri("ms-settings:display;calc"));
        assert!(!is_supported_uri("shell:startup"));
        assert!(!is_supported_uri("https://example.com"));
        assert!(!is_supported_uri(""));
        assert_eq!(supported_uris().len(), SETTINGS.len());
    }

    #[test]
    fn results_only_use_documented_uris() {
        for result in run("settings") {
            match &result.action {
                Action::OpenUri(uri) => {
                    assert!(is_supported_uri(uri));
                    assert_eq!(result.kind, ResultKind::Settings);
                }
                other => panic!("unexpected action: {other:?}"),
            }
        }
    }

    #[test]
    fn preferences_map_to_real_settings_fields_and_mark_edit() {
        // Every preference must correspond to an actual serialized Settings field.
        let serialized = toml::to_string(&Settings::default()).unwrap();
        for pref in PREFERENCES {
            assert!(
                serialized.contains(&format!("{} =", pref.setting_name)),
                "preference {} points at missing setting {}",
                pref.key,
                pref.setting_name
            );
        }

        let results = run("hotkey");
        assert!(!results.is_empty());
        let pref = results
            .iter()
            .find(|r| r.kind == ResultKind::SettingsEdit)
            .expect("hotkey preference");
        assert_eq!(pref.provider, ProviderId::SETTINGS);
        assert_eq!(pref.title.as_ref(), "Activation hotkey");
        assert!(pref.subtitle.contains("`hotkey`"));
        // Edit entries open the real settings file through the registered command.
        assert!(matches!(
            pref.action,
            Action::RunCommand(CommandId::OpenSettingsFile)
        ));

        let results = run("search engine");
        assert!(results.iter().any(
            |r| r.kind == ResultKind::SettingsEdit && r.subtitle.contains("web_search_engine")
        ));

        let results = run("file index depth");
        assert!(
            results.iter().any(|r| r.kind == ResultKind::SettingsEdit
                && r.subtitle.contains("file_index_max_depth"))
        );

        // Open entries keep their OpenUri action and Settings kind.
        let results = run("wifi");
        assert_eq!(results[0].kind, ResultKind::Settings);
        assert!(matches!(
            &results[0].action,
            Action::OpenUri(uri) if uri.as_ref() == "ms-settings:network-wifi"
        ));
    }
}
