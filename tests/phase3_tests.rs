use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ru_toys::files::{FileIndex, FileIndexConfig};
use ru_toys::launcher::actions::{
    ActionContext, ActionOutcome, execute_action_with_context, resolve_shell_target,
};
use ru_toys::launcher::window::{LauncherWindow, WM_APP_SEARCH_UPDATE};
use ru_toys::providers::commands::{ConfirmationDecision, ConfirmationState};
use ru_toys::providers::settings::supported_uris;
use ru_toys::providers::{CommandProvider, FileProvider, SettingsProvider, WebProvider};
use ru_toys::search::{
    Action, CommandId, EngineConfig, ProviderId, ResultKind, SearchEngine, SearchEvent,
    SearchProvider, SearchResult,
};
use ru_toys::settings::Settings;
use ru_toys::utils::current_memory_stats;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW, TranslateMessage,
    WM_CHAR, WM_KEYDOWN,
};

// `LauncherWindow::create` registers a process-wide class name; keep window tests serialized.
static UI_LOCK: Mutex<()> = Mutex::new(());

fn wait_for_generation(engine: &SearchEngine, generation: u64) -> Vec<SearchEvent> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        if let Some(event) = engine.wait_for_event(Duration::from_millis(100)) {
            let done = matches!(
                event,
                SearchEvent::Finished { generation: g } if g == generation
            );
            events.push(event);
            if done {
                break;
            }
        }
    }
    assert!(
        events
            .iter()
            .any(|e| matches!(e, SearchEvent::Finished { generation: g } if *g == generation)),
        "timed out waiting for generation {generation}"
    );
    events
}

fn run_query(engine: &SearchEngine, query: &str) -> Vec<SearchResult> {
    let generation = engine.search(query);
    let events = wait_for_generation(engine, generation);
    let mut latest = Vec::new();
    for event in events {
        if let SearchEvent::Results {
            generation: g,
            results,
        } = event
        {
            assert_eq!(g, generation, "stale generation event leaked");
            latest = results;
        }
    }
    latest
}

fn engine_with(provider: Arc<dyn SearchProvider>) -> SearchEngine {
    SearchEngine::new(vec![provider], EngineConfig::default(), None)
}

fn pump_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    let mut msg = MSG::default();
    loop {
        if condition() {
            return true;
        }
        unsafe {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn send_key(hwnd: HWND, vk: u16) {
    unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk as usize)), Some(LPARAM(0)));
    }
}

fn send_char(hwnd: HWND, ch: char) {
    let mut buf = [0u16; 2];
    for unit in ch.encode_utf16(&mut buf) {
        unsafe {
            SendMessageW(hwnd, WM_CHAR, Some(WPARAM(*unit as usize)), Some(LPARAM(0)));
        }
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rutoys_phase3_{label}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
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

#[test]
fn file_provider_end_to_end_returns_validated_structured_results() {
    let dir = TempDir::new("files");
    let root = dir.0.join("root");
    std::fs::create_dir_all(root.join("Project Notes")).unwrap();
    std::fs::write(root.join("Project Notes").join("Budget 2026.xlsx"), b"x").unwrap();
    std::fs::write(root.join("Café Menu.pdf"), b"x").unwrap();

    let index = Arc::new(FileIndex::new(dir.0.join("rutoys.db")));
    let cancel = ru_toys::search::CancellationToken::new();
    let report = index
        .reindex(&FileIndexConfig::for_roots(vec![root.clone()]), &cancel)
        .unwrap();
    assert_eq!(report.upserted, 3, "one folder and two files indexed");

    let engine = engine_with(Arc::new(FileProvider::sqlite_only(Arc::clone(&index))));
    let folders = run_query(&engine, "project");
    let folder = folders
        .iter()
        .find(|r| r.kind == ResultKind::Folder)
        .expect("folder result");
    assert_eq!(folder.provider, ProviderId::FILES);
    assert!(folder.icon.is_some());
    assert!(!folder.subtitle.is_empty());
    match &folder.action {
        Action::OpenFile(path) => {
            assert!(path.is_dir());
            let resolved = resolve_shell_target(&folder.action, &[]).unwrap().unwrap();
            assert_eq!(
                resolved.to_lowercase(),
                path.to_string_lossy().to_lowercase()
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }

    let files = run_query(&engine, "budget");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].kind, ResultKind::File);
    match &files[0].action {
        Action::OpenFile(path) => {
            assert!(path.is_file());
            assert!(
                resolve_shell_target(&files[0].action, &[])
                    .unwrap()
                    .is_some()
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }

    let unicode = run_query(&engine, "café");
    assert_eq!(unicode.len(), 1);
    assert_eq!(unicode[0].title.as_ref(), "Café Menu.pdf");

    // Open-containing-folder needs `/select` parameters so it is not a plain shell
    // target; invalid paths are rejected before Explorer is invoked.
    let missing = Arc::new(PathBuf::from(r"C:\RuToys-does-not-exist\missing.txt"));
    let action = Action::OpenContainingFolder(missing);
    assert_eq!(resolve_shell_target(&action, &[]).unwrap(), None);
    let outcome = execute_action_with_context(
        HWND::default(),
        &action,
        ActionContext {
            trusted_roots: &[],
            refresh_applications: None,
            refresh_files: None,
        },
    );
    assert!(matches!(outcome, ActionOutcome::Rejected(_)));

    // Pending-like query text never runs file search outside normal search mode.
    assert!(run_query(&engine, ">budget").is_empty());
    assert!(run_query(&engine, "?budget").is_empty());
}

#[test]
fn file_refresh_command_reports_started_or_rejected() {
    let always_true = || true;
    let started = execute_action_with_context(
        HWND::default(),
        &Action::RunCommand(CommandId::RefreshFiles),
        ActionContext {
            trusted_roots: &[],
            refresh_applications: None,
            refresh_files: Some(&always_true),
        },
    );
    assert_eq!(
        started,
        ActionOutcome::Status("File index refresh started".to_string())
    );

    let always_false = || false;
    let busy_or_disabled = execute_action_with_context(
        HWND::default(),
        &Action::RunCommand(CommandId::RefreshFiles),
        ActionContext {
            trusted_roots: &[],
            refresh_applications: None,
            refresh_files: Some(&always_false),
        },
    );
    assert!(matches!(
        busy_or_disabled,
        ActionOutcome::Rejected(ref reason) if reason.contains("already running") || reason.contains("disabled")
    ));

    let unavailable = execute_action_with_context(
        HWND::default(),
        &Action::RunCommand(CommandId::RefreshFiles),
        ActionContext {
            trusted_roots: &[],
            refresh_applications: None,
            refresh_files: None,
        },
    );
    assert_eq!(
        unavailable,
        ActionOutcome::Rejected("File index is not available".to_string())
    );
}

#[test]
fn web_provider_end_to_end_and_launch_validation() {
    let engine = engine_with(Arc::new(WebProvider::new("duckduckgo")));

    let results = run_query(&engine, "?rust 全角");
    assert_eq!(results.len(), 1);
    let result = &results[0];
    assert_eq!(result.provider, ProviderId::WEB);
    assert_eq!(result.kind, ResultKind::Web);
    assert_eq!(result.title.as_ref(), "Search DuckDuckGo for \"rust 全角\"");
    match &result.action {
        Action::OpenWebSearch(url) => {
            assert_eq!(
                url.as_ref(),
                "https://duckduckgo.com/?q=rust%20%E5%85%A8%E8%A7%92"
            );
            assert_eq!(
                resolve_shell_target(&result.action, &[])
                    .unwrap()
                    .as_deref(),
                Some(url.as_ref())
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }

    // Empty queries are rejected: no result and no URL.
    assert!(run_query(&engine, "?").is_empty());
    assert!(run_query(&engine, "?   ").is_empty());

    // Arbitrary schemes/hosts can never be launched even if constructed directly.
    for bad in [
        "http://www.bing.com/search?q=x",
        "https://evil.example/search?q=x",
        "https://www.google.com@evil.example/?q=x",
        "javascript:alert(1)",
    ] {
        let action = Action::OpenWebSearch(Arc::from(bad));
        assert!(resolve_shell_target(&action, &[]).is_err(), "{bad}");
        let outcome = execute_action_with_context(
            HWND::default(),
            &action,
            ActionContext {
                trusted_roots: &[],
                refresh_applications: None,
                refresh_files: None,
            },
        );
        assert!(matches!(outcome, ActionOutcome::Rejected(_)), "{bad}");
    }

    // Web mode does not activate command or search providers.
    let mixed = SearchEngine::new(
        vec![
            Arc::new(WebProvider::new("google")),
            Arc::new(CommandProvider),
        ],
        EngineConfig::default(),
        None,
    );
    let results = run_query(&mixed, "?refresh");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].provider, ProviderId::WEB);
    assert!(results.iter().all(|r| r.kind != ResultKind::Command));
}

#[test]
fn settings_search_distinguishes_open_pages_from_edit_preferences() {
    let engine = engine_with(Arc::new(SettingsProvider));

    // Open: Windows Settings pages keep OpenUri + Settings kind.
    let wifi = run_query(&engine, "wifi");
    assert_eq!(wifi[0].kind, ResultKind::Settings);
    assert!(matches!(
        &wifi[0].action,
        Action::OpenUri(uri) if uri.as_ref() == "ms-settings:network-wifi"
    ));
    assert_eq!(
        resolve_shell_target(&wifi[0].action, &[])
            .unwrap()
            .as_deref(),
        Some("ms-settings:network-wifi")
    );

    for query in [
        "accessibility",
        "accounts",
        "storage",
        "default apps",
        "notifications",
    ] {
        let results = run_query(&engine, query);
        assert!(
            results.iter().any(|r| r.kind == ResultKind::Settings
                && matches!(&r.action, Action::OpenUri(uri) if supported_uris().contains(&uri.as_ref()))),
            "no documented settings page for {query}"
        );
    }
    for required in [
        "ms-settings:display",
        "ms-settings:sound",
        "ms-settings:bluetooth",
        "ms-settings:network",
        "ms-settings:network-wifi",
        "ms-settings:appsfeatures",
        "ms-settings:windowsupdate",
        "ms-settings:personalization",
        "ms-settings:powersleep",
        "ms-settings:privacy",
        "ms-settings:easeofaccess",
        "ms-settings:storagesense",
        "ms-settings:defaultapps",
        "ms-settings:notifications",
        "ms-settings:yourinfo",
    ] {
        assert!(supported_uris().contains(&required), "missing {required}");
    }

    // Edit: RuToys preference entries are SettingsEdit and open settings.toml.
    let hotkey = run_query(&engine, "hotkey");
    let edit = hotkey
        .iter()
        .find(|r| r.kind == ResultKind::SettingsEdit)
        .expect("hotkey edit preference");
    assert_eq!(edit.provider, ProviderId::SETTINGS);
    assert!(edit.subtitle.contains("settings.toml"));
    assert!(matches!(
        edit.action,
        Action::RunCommand(CommandId::OpenSettingsFile)
    ));
    assert!(resolve_shell_target(&edit.action, &[]).unwrap().is_none());

    let web_engine = run_query(&engine, "search engine");
    assert!(web_engine.iter().any(|r| {
        r.kind == ResultKind::SettingsEdit
            && r.subtitle.contains("web_search_engine")
            && matches!(r.action, Action::RunCommand(CommandId::OpenSettingsFile))
    }));
}

#[test]
fn confirmation_state_cancels_on_switch_and_requires_same_command_twice() {
    let mut state = ConfirmationState::new();
    assert_eq!(
        state.gate(CommandId::Shutdown),
        ConfirmationDecision::NeedsConfirmation
    );
    assert_eq!(state.pending(), Some(CommandId::Shutdown));

    // Activating a different destructive command arms that one instead of executing.
    assert_eq!(
        state.gate(CommandId::Restart),
        ConfirmationDecision::NeedsConfirmation
    );
    assert_eq!(state.pending(), Some(CommandId::Restart));

    // Only activating the same command again executes and clears the armed state.
    assert_eq!(
        state.gate(CommandId::Restart),
        ConfirmationDecision::Execute
    );
    assert!(!state.is_pending());

    // Cancel (Escape/query change/selection change) disarms without executing.
    assert_eq!(
        state.gate(CommandId::EmptyRecycleBin),
        ConfirmationDecision::NeedsConfirmation
    );
    state.cancel();
    state.cancel(); // idempotent
    assert!(!state.is_pending());

    // Non-destructive commands execute immediately and clear stale armed state.
    assert_eq!(
        state.gate(CommandId::Shutdown),
        ConfirmationDecision::NeedsConfirmation
    );
    assert_eq!(state.gate(CommandId::Quit), ConfirmationDecision::Execute);
    assert!(!state.is_pending());
}

fn command_window() -> LauncherWindow {
    let window = LauncherWindow::create(Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        trim_memory_on_hide: false,
        ..Default::default()
    })
    .expect("create launcher window");
    let bits = window.hwnd().0 as usize;
    let engine = Arc::new(SearchEngine::new(
        vec![Arc::new(CommandProvider)],
        EngineConfig::default(),
        Some(Arc::new(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(bits as *mut core::ffi::c_void)),
                WM_APP_SEARCH_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        })),
    ));
    window.attach_search(engine, None);
    window.show();
    window
}

#[test]
fn ui_destructive_command_requires_second_confirmation_and_cancel_disarms() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let window = command_window();
    let hwnd = window.hwnd();

    for ch in ">shutdown".chars() {
        send_char(hwnd, ch);
    }
    assert!(
        pump_until(Duration::from_secs(2), || {
            window.result_count() == 1
                && window
                    .selected_result()
                    .is_some_and(|r| r.title.as_ref() == "Shut down")
        }),
        "shutdown command result did not arrive"
    );
    assert!(
        window
            .selected_result()
            .unwrap()
            .subtitle
            .contains("confirmation")
    );

    // First Enter arms the destructive command and shows the prompt; it must NOT execute.
    send_key(hwnd, VK_RETURN.0);
    assert!(window.is_visible(), "first Enter must not execute shutdown");
    assert_eq!(window.confirmation_pending(), Some(CommandId::Shutdown));
    let prompt = window.feedback_text().expect("confirmation prompt shown");
    assert!(prompt.contains("Shut down Windows?") && prompt.contains("confirm"));
    assert_eq!(window.result_count(), 1);

    // Escape disarms without hiding the launcher.
    send_key(hwnd, VK_ESCAPE.0);
    assert!(window.is_visible(), "Escape while armed only cancels");
    assert_eq!(window.confirmation_pending(), None);
    assert!(window.feedback_text().is_none());

    // Re-arm, then editing the query cancels the pending confirmation.
    send_key(hwnd, VK_RETURN.0);
    assert_eq!(window.confirmation_pending(), Some(CommandId::Shutdown));
    send_char(hwnd, 'x');
    assert_eq!(window.confirmation_pending(), None);
    assert!(window.feedback_text().is_none());
    assert!(pump_until(Duration::from_secs(2), || window.result_count() == 0));

    // Escape with nothing armed hides the launcher as before.
    send_key(hwnd, VK_ESCAPE.0);
    assert!(!window.is_visible());
    drop(window);

    // Every other destructive command arms on the first Enter and can be cancelled.
    for (query, title, id, prompt_fragment) in [
        (
            ">restart",
            "Restart",
            CommandId::Restart,
            "Restart Windows?",
        ),
        (
            ">empty recycle bin",
            "Empty Recycle Bin",
            CommandId::EmptyRecycleBin,
            "Empty Recycle Bin permanently?",
        ),
    ] {
        let window = command_window();
        let hwnd = window.hwnd();
        for ch in query.chars() {
            send_char(hwnd, ch);
        }
        assert!(
            pump_until(Duration::from_secs(2), || {
                window.result_count() == 1
                    && window
                        .selected_result()
                        .is_some_and(|r| r.title.as_ref() == title)
            }),
            "command result for {query} did not arrive"
        );
        send_key(hwnd, VK_RETURN.0);
        assert!(
            window.is_visible(),
            "{query} must not execute on first Enter"
        );
        assert_eq!(window.confirmation_pending(), Some(id));
        assert!(
            window
                .feedback_text()
                .expect("confirmation prompt")
                .contains(prompt_fragment)
        );
        send_key(hwnd, VK_ESCAPE.0);
        assert_eq!(window.confirmation_pending(), None);
        assert!(window.is_visible());
        send_key(hwnd, VK_ESCAPE.0);
        assert!(!window.is_visible());
        drop(window);
    }
}

#[test]
fn ui_selection_change_disarms_pending_destructive_confirmation() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let window = command_window();
    let hwnd = window.hwnd();
    send_char(hwnd, '>');
    let arrived = pump_until(Duration::from_secs(2), || window.result_count() >= 2);
    assert!(
        arrived,
        "commands did not arrive for '>': query={:?} count={}",
        window.query_text(),
        window.result_count()
    );

    // Sorted alphabetically for an empty filter: index 1 is "Empty Recycle Bin".
    send_key(hwnd, VK_DOWN.0);
    assert_eq!(
        window.selected_result().unwrap().title.as_ref(),
        "Empty Recycle Bin"
    );
    send_key(hwnd, VK_RETURN.0);
    assert!(window.is_visible());
    assert_eq!(
        window.confirmation_pending(),
        Some(CommandId::EmptyRecycleBin)
    );
    assert!(window.feedback_text().is_some());

    // Moving the selection cancels the armed state and clears the prompt.
    send_key(hwnd, VK_DOWN.0);
    assert_eq!(window.confirmation_pending(), None);
    assert!(window.feedback_text().is_none());
    assert_eq!(
        window.selected_result().unwrap().title.as_ref(),
        "Open log folder"
    );

    send_key(hwnd, VK_ESCAPE.0);
    assert!(!window.is_visible());
    drop(window);
}

#[test]
fn file_index_scale_measurement_reports_latency_size_and_memory() {
    let dir = TempDir::new("perf");
    let root = dir.0.join("root");
    std::fs::create_dir_all(&root).unwrap();

    // 12 folders x 100 files = 1200 files, plus the folders themselves.
    let mut expected_files = 0usize;
    for d in 0..12 {
        let sub = root.join(format!("folder_{d:02}"));
        std::fs::create_dir_all(&sub).unwrap();
        for f in 0..100 {
            std::fs::write(
                sub.join(format!("report_{d:02}_{f:03}.txt")),
                b"phase3 measurement file",
            )
            .unwrap();
            expected_files += 1;
        }
    }
    let _ = expected_files;

    let db_path = dir.0.join("perf.db");
    let index = FileIndex::new(db_path.clone());
    let config = FileIndexConfig::for_roots(vec![root]);
    let cancel = ru_toys::search::CancellationToken::new();
    let mem_before = current_memory_stats().map(|m| m.working_set_bytes);

    let scan_start = Instant::now();
    let report = index.reindex(&config, &cancel).unwrap();
    let scan_ms = scan_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(report.upserted, 1200 + 12);
    assert!(!report.truncated);

    let stats = index.stats().unwrap();
    assert_eq!(stats.files, 1200);
    assert_eq!(stats.dirs, 12);
    let db_bytes = stats
        .db_size_bytes
        .max(std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0));

    // Incremental rescan of unchanged files should update nothing.
    let inc_start = Instant::now();
    let second = index.reindex(&config, &cancel).unwrap();
    let incremental_ms = inc_start.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(second.upserted, 0);
    assert_eq!(second.unchanged, 1200 + 12);

    let queries = ["report", "report 07", "folder_05", "report_11_099"];
    let iterations = 100usize;
    let mut returned = 0usize;
    let search_start = Instant::now();
    for i in 0..iterations {
        let hits = index
            .search(queries[i % queries.len()], 8, &cancel)
            .unwrap();
        assert!(!hits.is_empty());
        returned += hits.len();
    }
    let search_elapsed = search_start.elapsed();
    let avg_query_ms = search_elapsed.as_secs_f64() * 1000.0 / iterations as f64;
    let qps = iterations as f64 / search_elapsed.as_secs_f64();
    let mem_after = current_memory_stats().map(|m| m.working_set_bytes);
    let mem_delta_mb = match (mem_before, mem_after) {
        (Some(a), Some(b)) => Some((b as f64 - a as f64) / (1024.0 * 1024.0)),
        _ => None,
    };

    eprintln!(
        "phase3 perf: files=1200 dirs=12 scan={scan_ms:.1}ms incremental={incremental_ms:.1}ms \
         db={:.1}KiB avg_query={avg_query_ms:.3}ms ({qps:.0} qps) hits={returned} \
         ws_delta={:.2}MiB",
        db_bytes as f64 / 1024.0,
        mem_delta_mb.unwrap_or(0.0)
    );

    // Generous upper bounds for an unoptimized debug test build; release numbers are
    // reported from the dedicated measurement run rather than claimed as targets.
    assert!(scan_ms < 30_000.0, "scan too slow: {scan_ms:.1} ms");
    assert!(avg_query_ms < 25.0, "query too slow: {avg_query_ms:.3} ms");
    assert!(
        db_bytes < 4 * 1024 * 1024,
        "database unexpectedly large: {db_bytes} bytes"
    );
}
