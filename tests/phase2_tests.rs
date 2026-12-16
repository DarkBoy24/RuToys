use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ru_toys::launcher::window::{LauncherWindow, WM_APP_SEARCH_UPDATE};
use ru_toys::providers::{
    AppEntry, ApplicationIndex, ApplicationProvider, CalculatorProvider, CommandProvider,
    SettingsProvider,
};
use ru_toys::search::{
    Action, CommandId, EngineConfig, ProviderError, ProviderId, ProviderRequest, ResultKind,
    SearchEngine, SearchEvent, SearchProvider, SearchResult,
};
use ru_toys::settings::Settings;
use ru_toys::utils::{copy_text_to_clipboard, read_text_from_clipboard};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN, VK_UP};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW, TranslateMessage,
    WM_CHAR, WM_KEYDOWN, WM_LBUTTONDOWN, WM_PAINT,
};

// `LauncherWindow::create` registers a process-wide class name, so window tests in this
// binary must not overlap.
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

fn synthetic_entries() -> Vec<AppEntry> {
    vec![
        AppEntry::shortcut("Google Chrome", PathBuf::from(r"C:\Start\Chrome.lnk")),
        AppEntry::shortcut("Visual Studio Code", PathBuf::from(r"C:\Start\Code.lnk")),
        AppEntry::shortcut("Notepad", PathBuf::from(r"C:\Start\Notepad.lnk")),
        AppEntry::shortcut("Calculator", PathBuf::from(r"C:\Start\Calculator.lnk")),
        AppEntry::executable("Paint", PathBuf::from(r"C:\Windows\System32\mspaint.exe")),
    ]
}

fn builtin_engine(index: Arc<ApplicationIndex>) -> SearchEngine {
    let providers: Vec<Arc<dyn SearchProvider>> = vec![
        Arc::new(ApplicationProvider::new(index)),
        Arc::new(CalculatorProvider),
        Arc::new(SettingsProvider),
        Arc::new(CommandProvider),
    ];
    SearchEngine::new(providers, EngineConfig::default(), None)
}

#[test]
fn builtin_providers_register_and_search_end_to_end() {
    let index = Arc::new(ApplicationIndex::from_entries(synthetic_entries(), vec![]));
    let engine = builtin_engine(index);

    assert_eq!(
        engine.provider_ids(),
        vec![
            ProviderId::APPLICATIONS,
            ProviderId::CALCULATOR,
            ProviderId::SETTINGS,
            ProviderId::COMMANDS,
        ]
    );
    assert_eq!(engine.config().max_results, 10);

    // Applications: case-insensitive partial + fuzzy acronym.
    let results = run_query(&engine, "CHRO");
    assert_eq!(results[0].title.as_ref(), "Google Chrome");
    assert_eq!(results[0].kind, ResultKind::Application);
    assert!(matches!(results[0].action, Action::LaunchShortcut(_)));

    let results = run_query(&engine, "vsc");
    assert_eq!(results[0].title.as_ref(), "Visual Studio Code");

    let results = run_query(&engine, "paint");
    assert_eq!(results[0].title.as_ref(), "Paint");
    assert!(matches!(results[0].action, Action::LaunchExecutable(_)));

    // Calculator: precedence, error result and invalid/incomplete expression.
    let results = run_query(&engine, "2+2*3");
    assert_eq!(results[0].title.as_ref(), "8");
    assert_eq!(results[0].kind, ResultKind::Calculator);
    assert!(matches!(&results[0].action, Action::CopyText(t) if t.as_ref() == "8"));

    let results = run_query(&engine, "(1+2)*3");
    assert_eq!(results[0].title.as_ref(), "9");

    let results = run_query(&engine, "1/0");
    assert_eq!(results[0].kind, ResultKind::CalculatorError);
    assert!(matches!(results[0].action, Action::None));

    let results = run_query(&engine, "2+");
    assert!(
        results
            .iter()
            .all(|r| r.kind != ResultKind::Calculator && r.kind != ResultKind::CalculatorError)
    );

    // Settings: documented URIs only.
    let results = run_query(&engine, "display");
    assert_eq!(results[0].title.as_ref(), "Display settings");
    assert!(matches!(
        &results[0].action,
        Action::OpenUri(uri) if uri.as_ref() == "ms-settings:display"
    ));

    let results = run_query(&engine, "windows update");
    assert_eq!(results[0].title.as_ref(), "Windows Update");

    // Commands: only via explicit '>' prefix and only registered commands.
    let results = run_query(&engine, ">refresh");
    assert_eq!(results[0].title.as_ref(), "Refresh applications");
    assert_eq!(results[0].kind, ResultKind::Command);
    assert!(matches!(
        results[0].action,
        Action::RunCommand(CommandId::RefreshApplications)
    ));

    let results = run_query(&engine, ">powershell -c whoami");
    assert!(results.is_empty(), "arbitrary commands must not match");

    let results = run_query(&engine, "refresh");
    assert!(
        results.iter().all(|r| r.kind != ResultKind::Command),
        "commands require the '>' mode prefix"
    );

    // Bounded result count for a broad query.
    let results = run_query(&engine, "a");
    assert!(results.len() <= EngineConfig::default().max_results);
}

#[test]
fn engine_rejects_stale_generation_results_from_slow_provider() {
    struct DelayedProvider;

    impl SearchProvider for DelayedProvider {
        fn id(&self) -> ProviderId {
            ProviderId("delayed")
        }
        fn display_name(&self) -> &'static str {
            "Delayed"
        }
        fn is_eligible(&self, query: &ru_toys::search::ParsedQuery) -> bool {
            !query.is_empty()
        }
        fn search(
            &self,
            request: &ProviderRequest<'_>,
        ) -> Result<Vec<SearchResult>, ProviderError> {
            // Deliberately ignores cancellation to prove generation rejection still holds.
            if request.query.raw() == "slow" {
                std::thread::sleep(Duration::from_millis(60));
                return Ok(vec![SearchResult::new(
                    ProviderId("delayed"),
                    "stale",
                    "Stale Result",
                    "",
                    ResultKind::Application,
                    1.0,
                    Action::None,
                )]);
            }
            Ok(vec![SearchResult::new(
                ProviderId("delayed"),
                "fresh",
                "Fresh Result",
                "",
                ResultKind::Application,
                1.0,
                Action::None,
            )])
        }
    }

    let engine = SearchEngine::new(
        vec![Arc::new(DelayedProvider)],
        EngineConfig::default(),
        None,
    );
    let first = engine.search("slow");
    std::thread::sleep(Duration::from_millis(5));
    let second = engine.search("fast");
    assert!(second > first);

    let events = wait_for_generation(&engine, second);
    for event in &events {
        assert_eq!(
            event.generation(),
            second,
            "stale generation event leaked: {event:?}"
        );
    }
    let latest = events
        .iter()
        .rev()
        .find_map(|e| match e {
            SearchEvent::Results { results, .. } => Some(results.clone()),
            _ => None,
        })
        .expect("fresh results");
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].title.as_ref(), "Fresh Result");

    // Drain any late stale event that might have been queued after the second finished.
    std::thread::sleep(Duration::from_millis(100));
    let late = engine.drain_events();
    assert!(
        late.iter().all(|e| e.generation() == second),
        "late stale events leaked: {late:?}"
    );
}

fn pump_until(_hwnd: HWND, timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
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

fn pump_for(duration: Duration) {
    let deadline = Instant::now() + duration;
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        unsafe {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn send_key(hwnd: HWND, vk: u16) {
    unsafe {
        SendMessageW(hwnd, WM_KEYDOWN, Some(WPARAM(vk as usize)), Some(LPARAM(0)));
    }
}

fn send_char(hwnd: HWND, ch: char) {
    let mut buf = [0u16; 2];
    let units = ch.encode_utf16(&mut buf);
    for unit in units {
        unsafe {
            SendMessageW(hwnd, WM_CHAR, Some(WPARAM(*unit as usize)), Some(LPARAM(0)));
        }
    }
}

fn test_result(title: &str, action: Action) -> SearchResult {
    SearchResult::new(
        ProviderId::APPLICATIONS,
        title.to_lowercase(),
        title,
        "Test subtitle",
        ResultKind::Application,
        1.0,
        action,
    )
}

#[test]
fn ui_result_selection_keyboard_mouse_and_dynamic_height() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let window = LauncherWindow::create(Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        ..Default::default()
    })
    .expect("create launcher window");
    let hwnd = window.hwnd();
    window.show();
    // Initialize the renderer so mouse hit-testing is available.
    unsafe {
        SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    assert!(window.is_renderer_initialized());
    assert_eq!(window.window_height_dip(), 98);

    // Published results expand the window and clamp selection.
    let results: Vec<SearchResult> = (0..8)
        .map(|i| test_result(&format!("Result {i}"), Action::None))
        .collect();
    window.inject_results_for_test(results);
    assert_eq!(window.result_count(), 8);
    assert_eq!(window.selected_result_index(), 0);
    // 98 + top pad 4 + bottom pad 6 + 6 visible rows * 46 = 384 DIP
    assert_eq!(window.window_height_dip(), 384);
    assert_eq!(window.selected_result().unwrap().title.as_ref(), "Result 0");

    // Down / Up navigation with wrapping and selection staying visible.
    send_key(hwnd, VK_DOWN.0);
    assert_eq!(window.selected_result_index(), 1);
    send_key(hwnd, VK_DOWN.0);
    assert_eq!(window.selected_result_index(), 2);
    send_key(hwnd, VK_UP.0);
    assert_eq!(window.selected_result_index(), 1);
    send_key(hwnd, VK_UP.0);
    assert_eq!(window.selected_result_index(), 0);
    send_key(hwnd, VK_UP.0);
    assert_eq!(window.selected_result_index(), 7);
    assert_eq!(window.selected_result().unwrap().title.as_ref(), "Result 7");
    send_key(hwnd, VK_DOWN.0);
    assert_eq!(window.selected_result_index(), 0);

    // Enter on an Action::None row is a harmless no-op.
    send_key(hwnd, VK_RETURN.0);
    assert!(window.is_visible());

    // Mouse click selects the row under the cursor (row 2, below input/footer area).
    let dpi = window.current_dpi();
    let scale = dpi as f32 / 96.0;
    let row_y_dip = 64.0 + 4.0 + 2.0 * 46.0 + 23.0;
    let x_px = 200i32;
    let y_px = (row_y_dip * scale).round() as i32;
    let lparam = LPARAM((((y_px as usize) << 16) | (x_px as usize & 0xFFFF)) as isize);
    unsafe {
        SendMessageW(
            hwnd,
            WM_LBUTTONDOWN,
            Some(WPARAM(1)),
            Some(LPARAM(lparam.0)),
        );
    }
    assert_eq!(window.selected_result_index(), 2);

    // Enter on a CopyText result copies to the clipboard and hides the launcher.
    let previous_clipboard = read_text_from_clipboard(None);
    window.inject_results_for_test(vec![test_result("42", Action::CopyText("42".into()))]);
    assert_eq!(window.window_height_dip(), 98 + 56);
    send_key(hwnd, VK_RETURN.0);
    assert_eq!(read_text_from_clipboard(None).as_deref(), Some("42"));
    assert!(!window.is_visible());
    assert_eq!(window.window_height_dip(), 98);
    if let Some(previous) = previous_clipboard {
        let _ = copy_text_to_clipboard(None, &previous);
    }
    drop(window);
}

#[test]
fn ui_typing_runs_engine_and_never_shows_stale_results() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    struct MockTypingProvider;
    impl SearchProvider for MockTypingProvider {
        fn id(&self) -> ProviderId {
            ProviderId("typing-mock")
        }
        fn display_name(&self) -> &'static str {
            "Typing mock"
        }
        fn is_eligible(&self, query: &ru_toys::search::ParsedQuery) -> bool {
            !query.is_empty()
        }
        fn search(
            &self,
            request: &ProviderRequest<'_>,
        ) -> Result<Vec<SearchResult>, ProviderError> {
            // "a" is slow and stale once "ab" is typed; ignore cancellation on purpose.
            if request.query.raw() == "a" {
                std::thread::sleep(Duration::from_millis(80));
                return Ok(vec![SearchResult::new(
                    ProviderId("typing-mock"),
                    "stale",
                    "Stale Result",
                    "",
                    ResultKind::Application,
                    1.0,
                    Action::None,
                )]);
            }
            Ok(vec![SearchResult::new(
                ProviderId("typing-mock"),
                "fresh",
                "Fresh Result",
                "",
                ResultKind::Application,
                1.0,
                Action::None,
            )])
        }
    }

    let window = LauncherWindow::create(Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        ..Default::default()
    })
    .expect("create launcher window");
    let hwnd = window.hwnd();
    let bits = hwnd.0 as usize;
    let engine = Arc::new(SearchEngine::new(
        vec![Arc::new(MockTypingProvider)],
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
    window.attach_search(Arc::clone(&engine), None);
    window.show();

    send_char(hwnd, 'a');
    send_char(hwnd, 'b');
    assert_eq!(window.query_text(), "ab");
    assert!(
        pump_until(hwnd, Duration::from_secs(2), || window.result_count() > 0),
        "fresh results were not delivered to the UI"
    );
    assert_eq!(window.result_count(), 1);
    assert_eq!(
        window.selected_result().unwrap().title.as_ref(),
        "Fresh Result"
    );
    // Wait past the slow provider's completion and pump: stale results must never appear.
    pump_for(Duration::from_millis(160));
    assert_eq!(window.result_count(), 1);
    assert_eq!(
        window.selected_result().unwrap().title.as_ref(),
        "Fresh Result"
    );
    drop(window);
}

#[test]
fn ui_builtin_calculator_and_backspace_flow() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let index = Arc::new(ApplicationIndex::from_entries(vec![], vec![]));
    let window = LauncherWindow::create(Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        ..Default::default()
    })
    .expect("create launcher window");
    let hwnd = window.hwnd();
    let bits = hwnd.0 as usize;
    let engine = Arc::new(SearchEngine::new(
        vec![
            Arc::new(ApplicationProvider::new(index)),
            Arc::new(CalculatorProvider),
            Arc::new(SettingsProvider),
            Arc::new(CommandProvider),
        ],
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

    send_char(hwnd, '2');
    send_char(hwnd, '+');
    send_char(hwnd, '2');
    assert!(
        pump_until(hwnd, Duration::from_secs(2), || {
            window.result_count() == 1
                && window
                    .selected_result()
                    .is_some_and(|r| r.title.as_ref() == "4")
        }),
        "calculator result was not rendered in the UI"
    );
    assert_eq!(window.window_height_dip(), 98 + 56);

    // Backspace makes the expression incomplete; stale calculator result disappears.
    send_key(hwnd, 0x08); // VK_BACK
    assert_eq!(window.query_text(), "2+");
    assert!(pump_until(hwnd, Duration::from_secs(2), || {
        window.result_count() == 0
    }));
    assert_eq!(window.window_height_dip(), 98);
    drop(window);
}

#[test]
fn application_cache_serves_queries_without_rescanning() {
    let index = Arc::new(ApplicationIndex::from_entries(synthetic_entries(), vec![]));
    assert_eq!(index.scan_count(), 0);
    assert_eq!(index.entry_count(), 5);
    let provider = ApplicationProvider::new(Arc::clone(&index));
    let cancel = ru_toys::search::CancellationToken::new();
    let query = ru_toys::search::ParsedQuery::parse("chrome");
    let first_snapshot = index.snapshot();
    for _ in 0..200 {
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 8,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results.len(), 1);
    }
    let second_snapshot = index.snapshot();
    assert!(Arc::ptr_eq(&first_snapshot, &second_snapshot));
    assert_eq!(index.scan_count(), 0);
}

#[test]
fn search_latency_meets_target_with_large_synthetic_index() {
    let mut entries = Vec::with_capacity(1500);
    entries.push(AppEntry::shortcut(
        "Google Chrome",
        PathBuf::from(r"C:\Start\Chrome.lnk"),
    ));
    entries.push(AppEntry::shortcut(
        "Visual Studio Code",
        PathBuf::from(r"C:\Start\Code.lnk"),
    ));
    for i in 0..1500 {
        entries.push(AppEntry::shortcut(
            &format!("Synthetic Application {i:04}"),
            PathBuf::from(format!(r"C:\Start\App{i}.lnk")),
        ));
    }
    let index = Arc::new(ApplicationIndex::from_entries(entries, vec![]));
    let engine = builtin_engine(Arc::clone(&index));

    // Warm up (thread pool scheduling, caches, allocator).
    let _ = run_query(&engine, "chr");

    let queries = [
        "chrome",
        "code",
        "synthetic app 1200",
        "notepad",
        "display",
        "2+2*3",
        ">refresh",
        "vsc",
    ];
    let iterations = 60usize;
    let start = Instant::now();
    let mut total_queries = 0usize;
    for i in 0..iterations {
        let query = queries[i % queries.len()];
        let _ = run_query(&engine, query);
        total_queries += 1;
    }
    let elapsed = start.elapsed();
    let avg_ms = elapsed.as_secs_f64() * 1000.0 / total_queries as f64;
    eprintln!(
        "perf: {total_queries} engine queries over 1502 synthetic apps: avg {avg_ms:.3} ms/query"
    );
    // Generous upper bound for an unoptimized debug test build; release latency is
    // measured separately in the final report.
    assert!(
        avg_ms < 250.0,
        "average query latency too high: {avg_ms:.2} ms"
    );
    assert_eq!(index.scan_count(), 0);
}
