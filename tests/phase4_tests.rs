use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ru_toys::launcher::hotkey::{
    DEFAULT_HOTKEY, HotkeyManager, RegisteredHotkey, validate_hotkey_spec,
};
use ru_toys::launcher::window::{
    LauncherWindow, WM_APP_OPEN_SETTINGS, WM_APP_SEARCH_UPDATE,
};
use ru_toys::providers::SettingsProvider;
use ru_toys::search::{
    EngineConfig, ResultKind, SearchEngine, SearchProvider,
};
use ru_toys::settings::Settings;
use ru_toys::settings::storage::{load_or_create, save_atomic};
use ru_toys::settings_window::{
    DiagnosticsSnapshot, SettingsHost, SettingsSection, SettingsWindow, SettingField,
};
use ru_toys::system::single_instance::{
    AcquireOutcome, IpcCommand, PrimaryInstance,
};
use ru_toys::system::startup::{
    delete_run_value, query_value, query_value_string, set_run_value, startup_command,
};
use ru_toys::system::tray::{
    TrayAction, TrayBackend, TrayController, action_for_command_id, menu_labels,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, IsWindow,
    MSG, PM_REMOVE, PeekMessageW, PostMessageW, RegisterClassExW, SendMessageW, TranslateMessage,
    UnregisterClassW, WM_APP, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WNDCLASSEXW,
};
use windows::core::PCWSTR;

static UI_LOCK: Mutex<()> = Mutex::new(());

fn unique_suffix() -> String {
    format!(
        "{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rutoys_phase4_{label}_{}", unique_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn to_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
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

struct HostState {
    applied: Vec<Settings>,
    fail_apply: Option<String>,
    refresh_applications: usize,
    refresh_files: usize,
    copied: Option<String>,
    diagnostics: DiagnosticsSnapshot,
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            applied: Vec::new(),
            fail_apply: None,
            refresh_applications: 0,
            refresh_files: 0,
            copied: None,
            diagnostics: DiagnosticsSnapshot::default_for(&Settings::default()),
        }
    }
}

struct SharedHost {
    path: PathBuf,
    state: Arc<Mutex<HostState>>,
}

impl SettingsHost for SharedHost {
    fn apply_and_save(&mut self, candidate: &Settings) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        if let Some(err) = &state.fail_apply {
            return Err(err.clone());
        }
        save_atomic(&self.path, candidate)?;
        state.applied.push(candidate.clone());
        Ok(())
    }

    fn refresh_applications(&mut self) {
        self.state.lock().unwrap().refresh_applications += 1;
    }

    fn refresh_files(&mut self) -> bool {
        self.state.lock().unwrap().refresh_files += 1;
        true
    }

    fn diagnostics(&self) -> DiagnosticsSnapshot {
        self.state.lock().unwrap().diagnostics.clone()
    }

    fn open_settings_file(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn open_log_folder(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn copy_to_clipboard(&mut self, text: &str) -> Result<(), String> {
        self.state.lock().unwrap().copied = Some(text.to_string());
        Ok(())
    }
}

fn shared_host(path: PathBuf) -> (Box<dyn SettingsHost>, Arc<Mutex<HostState>>) {
    let state = Arc::new(Mutex::new(HostState::default()));
    (
        Box::new(SharedHost {
            path,
            state: Arc::clone(&state),
        }),
        state,
    )
}

#[test]
fn settings_window_lifecycle_persists_and_never_quits_or_kills_launcher() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("window_lifecycle");
    let path = dir.0.join("settings.toml");
    let launcher = LauncherWindow::create(Settings::default()).expect("create launcher");
    let launcher_hwnd = launcher.hwnd();
    assert!(!launcher.is_visible());

    let (host, host_state) = shared_host(path.clone());
    let window = SettingsWindow::create(Settings::default(), host).expect("create settings");
    assert!(window.is_open());
    assert_eq!(window.state_ref_count(), 2);

    // Light/dark consistency is exposed via the window theme resolution; sections navigate.
    window.select_section_for_test(SettingsSection::KeyboardShortcuts);
    assert_eq!(window.current_section(), SettingsSection::KeyboardShortcuts);

    // Invalid input is rejected before touching disk or the committed settings.
    window.set_text_for_test(SettingField::Hotkey, "Space");
    assert!(window.apply_current().is_err());
    assert!(host_state.lock().unwrap().applied.is_empty());

    // Valid input is persisted atomically and applied through the host.
    window.set_text_for_test(SettingField::Hotkey, "Ctrl+Shift+K");
    window.apply_current().expect("apply valid hotkey");
    assert_eq!(host_state.lock().unwrap().applied.len(), 1);
    let saved = load_or_create(&path);
    assert_eq!(saved.hotkey, "Ctrl+Shift+K");

    // Closing settings destroys only the settings window and posts no WM_QUIT.
    unsafe {
        SendMessageW(window.hwnd(), WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    assert!(!window.is_open());
    assert!(unsafe { IsWindow(Some(launcher_hwnd)).as_bool() });
    assert!(!unsafe {
        let mut msg = MSG::default();
        PeekMessageW(&raw mut msg, None, 0x0012, 0x0012, PM_REMOVE).as_bool()
    });

    // Lazy re-create works after the old window was dropped (class unregistered).
    drop(window);
    let (host2, _) = shared_host(path.clone());
    let recreated = SettingsWindow::create(saved, host2).expect("recreate settings");
    assert!(recreated.is_open());
    assert!(unsafe { IsWindow(Some(launcher_hwnd)).as_bool() });
    unsafe {
        SendMessageW(recreated.hwnd(), WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
    }
    assert!(!recreated.is_open());
    drop(recreated);

    // Hiding/disposing the launcher does not affect settings ownership; here ensure
    // launcher show/hide keeps the same HWND alive (hide is not destroy).
    launcher.show();
    assert!(launcher.is_visible());
    launcher.hide();
    assert!(!launcher.is_visible());
    assert!(unsafe { IsWindow(Some(launcher_hwnd)).as_bool() });

    // Drain the launcher's exit-path WM_QUIT from this test thread.
    let _ = pump_until(Duration::from_millis(20), || false);
    drop(launcher);
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
    }
}

#[test]
fn settings_edit_result_routes_to_in_process_settings_handler_and_ipc_message_opens_it() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let window = LauncherWindow::create(Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        trim_memory_on_hide: false,
        ..Default::default()
    })
    .expect("create launcher");
    let hwnd = window.hwnd();
    let bits = hwnd.0 as usize;
    let engine = Arc::new(SearchEngine::new(
        vec![Arc::new(SettingsProvider) as Arc<dyn SearchProvider>],
        EngineConfig::default(),
        Some(Arc::new(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(bits as *mut c_void)),
                WM_APP_SEARCH_UPDATE,
                WPARAM(0),
                LPARAM(0),
            );
        })),
    ));
    window.attach_search(engine, None);

    let opened = Arc::new(AtomicUsize::new(0));
    let opened_clone = Arc::clone(&opened);
    window.set_open_settings_handler(move || {
        opened_clone.fetch_add(1, Ordering::SeqCst);
    });

    // IPC settings message opens the in-process settings window without a second instance.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
    }
    assert!(pump_until(Duration::from_secs(2), || {
        opened.load(Ordering::SeqCst) == 1
    }));

    // Choosing a SettingsEdit preference result opens settings and hides the launcher.
    window.show();
    for ch in "hotkey".chars() {
        send_char(hwnd, ch);
    }
    assert!(
        pump_until(Duration::from_secs(3), || window.result_count() > 0),
        "hotkey settings results did not arrive"
    );
    let mut guard = 0;
    while !window
        .selected_result()
        .is_some_and(|r| r.kind == ResultKind::SettingsEdit)
    {
        guard += 1;
        assert!(guard < 10, "no SettingsEdit result in hotkey search");
        send_key(hwnd, VK_DOWN.0);
    }
    let before = opened.load(Ordering::SeqCst);
    send_key(hwnd, VK_RETURN.0);
    assert_eq!(opened.load(Ordering::SeqCst), before + 1);
    assert!(!window.is_visible(), "settings activation hides launcher");

    // Live settings application updates the launcher snapshot and width.
    let updated = Settings {
        theme: ru_toys::settings::ThemeMode::Dark,
        backdrop: ru_toys::settings::BackdropMode::Solid,
        launcher_width_dip: 820,
        ..window.settings_snapshot()
    };
    window.apply_settings(updated.clone());
    assert_eq!(window.settings_snapshot(), updated);

    let _ = pump_until(Duration::from_millis(20), || false);
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
    }
    drop(window);
    unsafe {
        while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
    }
}

fn create_message_window(class_name: &str) -> (HWND, Vec<u16>) {
    let class_wide = to_wide(class_name);
    let hinstance = unsafe { GetModuleHandleW(None).unwrap() };
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(test_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: PCWSTR(class_wide.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    assert_ne!(atom, 0, "RegisterClassExW failed");
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(class_wide.as_ptr()),
            PCWSTR(class_wide.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance.into()),
            None,
        )
        .expect("message-only window failed")
    };
    (hwnd, class_wide)
}

unsafe extern "system" fn test_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn destroy_message_window(hwnd: HWND, class_wide: &[u16]) {
    let hinstance = unsafe { GetModuleHandleW(None).unwrap() };
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(PCWSTR(class_wide.as_ptr()), Some(hinstance.into()));
    }
}

#[test]
fn ipc_settings_command_reaches_primary_without_spawning_second_instance() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.Phase4.Mutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.Phase4.Pipe.{suffix}");
    let wake_msg = WM_APP + 61;
    let settings_msg = WM_APP + 62;

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Phase4.Ipc.{suffix}"));
    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, wake_msg)
        .expect("primary acquire")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener_with_settings(hwnd, settings_msg);

    // Secondary --settings process does not become primary; it delivers SETTINGS.
    let secondary = PrimaryInstance::acquire_named_with_command(
        &mutex_name,
        &pipe_name,
        wake_msg,
        IpcCommand::OpenSettings,
    )
    .expect("secondary acquire");
    match secondary {
        AcquireOutcome::SecondaryNotified { woke_primary } => assert!(woke_primary),
        AcquireOutcome::Primary(_) => panic!("settings command must not create a second instance"),
    }

    let mut saw_settings = 0usize;
    let mut saw_wake = 0usize;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut msg = MSG::default();
    while Instant::now() < deadline && saw_settings == 0 {
        unsafe {
            while PeekMessageW(&raw mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == settings_msg {
                    saw_settings += 1;
                }
                if msg.message == wake_msg {
                    saw_wake += 1;
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(saw_settings, 1);
    assert_eq!(saw_wake, 0);

    // Existing WAKE behavior is preserved alongside the new command.
    assert!(ru_toys::system::single_instance::send_command_signal(
        &pipe_name,
        IpcCommand::Wake
    ));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && saw_wake == 0 {
        unsafe {
            while PeekMessageW(&raw mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == wake_msg {
                    saw_wake += 1;
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(saw_wake, 1);

    primary.shutdown();
    drop(primary);
    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn settings_persistence_is_tolerant_atomic_and_preserves_unknown_keys() {
    let dir = TempDir::new("persistence");
    let path = dir.0.join("settings.toml");
    std::fs::write(
        &path,
        r#"
hotkey = "Ctrl+Shift+K"
theme = "dark"
hide_on_focus_loss = false
launcher_width_dip = "not-a-number"
future_option = "keep-me"
"#,
    )
    .unwrap();

    let loaded = load_or_create(&path);
    assert_eq!(loaded.hotkey, "Ctrl+Shift+K");
    assert_eq!(loaded.theme, ru_toys::settings::ThemeMode::Dark);
    assert!(!loaded.hide_on_focus_loss);
    // One bad field falls back to its default; unrelated user settings remain intact.
    assert_eq!(loaded.launcher_width_dip, Settings::default().launcher_width_dip);

    let mut updated = loaded.clone();
    updated.clear_on_hide = false;
    updated.start_with_windows = true;
    save_atomic(&path, &updated).unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("future_option"));
    assert!(raw.contains("keep-me"));
    assert_eq!(load_or_create(&path), updated);

    // Malformed syntax falls back in memory without overwriting user data.
    let malformed = "hotkey = [broken";
    std::fs::write(&path, malformed).unwrap();
    assert_eq!(load_or_create(&path), Settings::default());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), malformed);
}

#[test]
fn hotkey_manager_applies_with_conflict_rollback_and_restore_default() {
    let suffix = unique_suffix();
    let (hwnd, class_wide) =
        create_message_window(&format!("RuToys.Test.Phase4.Hotkey.{suffix}"));
    assert!(validate_hotkey_spec("Ctrl+Alt+Shift+F12").is_ok());
    assert!(validate_hotkey_spec("Space").is_err());

    let mut manager = HotkeyManager::new(hwnd);
    manager.register_initial("Ctrl+Alt+Shift+F12").unwrap();
    assert!(manager.is_registered());
    assert_eq!(manager.current_label(), Some("Ctrl+Alt+Shift+F12"));

    // Another owner holds the candidate combo: apply fails and the old hotkey remains.
    let blocker = RegisteredHotkey::register(hwnd, 901, "Ctrl+Alt+Shift+F11")
        .expect("register blocking hotkey");
    let err = manager.apply("Ctrl+Alt+Shift+F11").unwrap_err();
    assert!(err.contains("RegisterHotKey"));
    assert_eq!(manager.current_label(), Some("Ctrl+Alt+Shift+F12"));
    assert_eq!(manager.last_error(), Some(err.as_str()));
    drop(blocker);

    // Once free, the replacement registers under an alternate id and releases the old one.
    manager.apply("Ctrl+Alt+Shift+F11").unwrap();
    assert_eq!(manager.current_label(), Some("Ctrl+Alt+Shift+F11"));
    assert_eq!(manager.last_error(), None);
    let released = RegisteredHotkey::register(hwnd, 902, "Ctrl+Alt+Shift+F12")
        .expect("old hotkey must have been released after successful apply");
    drop(released);

    // Invalid specs never replace a working hotkey.
    assert!(manager.apply("not-a-hotkey").is_err());
    assert_eq!(manager.current_label(), Some("Ctrl+Alt+Shift+F11"));

    manager.restore_default().unwrap();
    assert_eq!(manager.current_label(), Some(DEFAULT_HOTKEY));
    manager.unregister();
    assert!(!manager.is_registered());
    manager.unregister(); // idempotent

    destroy_message_window(hwnd, &class_wide);
}

#[derive(Default)]
struct TrayLog {
    adds: usize,
    removes: usize,
    modifies: usize,
    tooltip: String,
}

struct FakeTrayBackend {
    log: Arc<Mutex<TrayLog>>,
}

impl TrayBackend for FakeTrayBackend {
    fn add(
        &mut self,
        _hwnd: HWND,
        _icon_id: u32,
        _callback_msg: u32,
        tooltip: &str,
    ) -> Result<(), String> {
        let mut log = self.log.lock().unwrap();
        log.adds += 1;
        log.tooltip = tooltip.to_string();
        Ok(())
    }

    fn modify_tooltip(&mut self, _hwnd: HWND, _icon_id: u32, tooltip: &str) -> Result<(), String> {
        let mut log = self.log.lock().unwrap();
        log.modifies += 1;
        log.tooltip = tooltip.to_string();
        Ok(())
    }

    fn remove(&mut self, _hwnd: HWND, _icon_id: u32) -> Result<(), String> {
        self.log.lock().unwrap().removes += 1;
        Ok(())
    }
}

#[test]
fn tray_controller_menu_duplicate_prevention_explorer_restart_and_cleanup() {
    let labels = menu_labels();
    assert_eq!(
        labels,
        vec![
            "Open launcher",
            "Settings",
            "Refresh app index",
            "Refresh file index",
            "Exit RuToys"
        ]
    );
    assert_eq!(action_for_command_id(1001), Some(TrayAction::OpenLauncher));
    assert_eq!(action_for_command_id(1002), Some(TrayAction::OpenSettings));
    assert_eq!(action_for_command_id(1003), Some(TrayAction::RefreshApplications));
    assert_eq!(action_for_command_id(1004), Some(TrayAction::RefreshFiles));
    assert_eq!(action_for_command_id(1005), Some(TrayAction::Exit));

    let log = Arc::new(Mutex::new(TrayLog::default()));
    let hwnd = HWND(std::ptr::null_mut());
    let mut tray = TrayController::new(
        hwnd,
        FakeTrayBackend {
            log: Arc::clone(&log),
        },
        "RuToys",
    );
    tray.ensure_registered().unwrap();
    tray.ensure_registered().unwrap();
    assert_eq!(log.lock().unwrap().adds, 1);

    tray.set_tooltip("RuToys — Ctrl+Shift+K").unwrap();
    assert_eq!(log.lock().unwrap().modifies, 1);
    assert_eq!(log.lock().unwrap().tooltip, "RuToys — Ctrl+Shift+K");

    // Explorer/taskbar restart: icon is re-added exactly once.
    tray.handle_taskbar_created().unwrap();
    assert_eq!(log.lock().unwrap().adds, 2);

    tray.shutdown();
    tray.shutdown();
    assert!(!tray.is_registered());
    assert_eq!(log.lock().unwrap().removes, 1);
    drop(tray);
    assert_eq!(log.lock().unwrap().removes, 1);
}

#[test]
fn startup_registration_is_per_user_idempotent_and_hidden_flag_is_quoted() {
    let exe = std::path::Path::new(r"C:\Program Files\Ru Toys\RuToys.exe");
    assert_eq!(startup_command(exe, false), r#""C:\Program Files\Ru Toys\RuToys.exe""#);
    assert_eq!(
        startup_command(exe, true),
        r#""C:\Program Files\Ru Toys\RuToys.exe" --hidden"#
    );

    let subkey = format!(r"Software\RuToys\Tests\Phase4\Startup\{}", unique_suffix());
    set_run_value(&subkey, "OtherApp", r#""C:\Other\Other.exe""#).unwrap();
    set_run_value(&subkey, "RuToys", &startup_command(exe, true)).unwrap();
    set_run_value(&subkey, "RuToys", &startup_command(exe, true)).unwrap();
    assert!(query_value(&subkey, "RuToys").unwrap());
    assert_eq!(
        query_value_string(&subkey, "RuToys").unwrap().as_deref(),
        Some(r#""C:\Program Files\Ru Toys\RuToys.exe" --hidden"#)
    );
    // Updating hidden preference rewrites only RuToys.
    set_run_value(&subkey, "RuToys", &startup_command(exe, false)).unwrap();
    assert_eq!(
        query_value_string(&subkey, "RuToys").unwrap().as_deref(),
        Some(r#""C:\Program Files\Ru Toys\RuToys.exe""#)
    );
    assert_eq!(
        query_value_string(&subkey, "OtherApp").unwrap().as_deref(),
        Some(r#""C:\Other\Other.exe""#)
    );

    delete_run_value(&subkey, "RuToys").unwrap();
    delete_run_value(&subkey, "RuToys").unwrap();
    assert!(!query_value(&subkey, "RuToys").unwrap());
    delete_run_value(&subkey, "OtherApp").unwrap();

    let wide = to_wide(&subkey);
    unsafe {
        let _ = windows::Win32::System::Registry::RegDeleteTreeW(
            windows::Win32::System::Registry::HKEY_CURRENT_USER,
            PCWSTR(wide.as_ptr()),
        );
    }
}

#[test]
fn diagnostics_snapshot_exposes_runtime_state_without_secrets() {
    let dir = TempDir::new("diagnostics");
    let (host, state) = shared_host(dir.0.join("settings.toml"));
    {
        let mut st = state.lock().unwrap();
        st.diagnostics = DiagnosticsSnapshot {
            config_path: dir.0.join("settings.toml"),
            log_dir: dir.0.join("logs"),
            app_index_status: "ready (42 apps)".to_string(),
            file_index_status: "idle (128 files)".to_string(),
            providers: vec!["applications".into(), "settings".into(), "web".into()],
            theme: "Dark".to_string(),
            hotkey: "Ctrl+Shift+K".to_string(),
            hotkey_active: true,
            tray_registered: true,
            startup_registered: true,
            uptime: Duration::from_secs(77),
        };
    }
    let host = host;
    let snapshot = host.diagnostics();
    let text = snapshot.render_text();
    for needle in [
        "RuToys",
        "Version:",
        "Build:",
        "Target:",
        "Repository: https://github.com/DarkBoy24/RuToys",
        "License: MIT",
        "Config:",
        "Logs:",
        "App index: ready (42 apps)",
        "File index: idle (128 files)",
        "Providers: applications, settings, web",
        "Theme: Dark",
        "Hotkey: Ctrl+Shift+K",
        "Tray registered: true",
        "Startup registered: true",
        "Uptime: 77s",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
    assert!(!text.to_ascii_lowercase().contains("password"));
    assert!(!text.to_ascii_lowercase().contains("secret"));
    assert!(!text.to_ascii_lowercase().contains("token"));
}
