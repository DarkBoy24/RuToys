//! Application lifecycle orchestration for RuToys.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW, SetTimer, TranslateMessage,
    WM_CLOSE, WM_TIMER,
};

use crate::files::service::FileIndexService;
use crate::launcher::hotkey::HotkeyManager;
use crate::launcher::window::{
    LauncherWindow, WM_APP_INDEX_READY, WM_APP_OPEN_SETTINGS, WM_APP_SEARCH_UPDATE, WM_APP_WAKE,
};
use crate::providers::{
    ApplicationIndex, ApplicationProvider, CalculatorProvider, CommandProvider, FileProvider,
    SettingsProvider, WebProvider,
};
use crate::search::{EngineConfig, SearchEngine, SearchProvider};
use crate::settings::storage::{default_settings_path, load_or_create, save_atomic};
use crate::settings::Settings;
use crate::settings_window::{
    DiagnosticsSnapshot, SettingsHost, SettingsWindow,
};
use crate::system::single_instance::{
    AcquireOutcome, IpcCommand, PrimaryInstance,
};
use crate::system::startup::{
    disable_startup, enable_startup, is_startup_enabled, sync_startup_setting,
};
use crate::system::tray::{
    show_context_menu_for, TrayAction, TrayController, Win32TrayBackend,
};
use crate::utils::{copy_text_to_clipboard, current_memory_stats, local_app_dir, trim_working_set};

const SMOKE_EXIT_TIMER_ID: usize = 99;

/// Runtime options parsed from CLI arguments.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// If `Some(duration)`, show the launcher once and exit cleanly after `duration` for verification.
    pub smoke_exit_after: Option<Duration>,
    /// Start hidden in background waiting for hotkey or IPC wake.
    pub start_hidden: bool,
    /// Open the in-process settings window on launch (or signal the primary instance).
    pub open_settings: bool,
}

struct ComGuard;

impl ComGuard {
    fn init() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

type RuntimeRef = Rc<RefCell<AppRuntime>>;

/// Owns every runtime subsystem that settings can change or that must be
/// torn down in a deterministic order at exit.
struct AppRuntime {
    settings: Settings,
    settings_path: PathBuf,
    log_dir: PathBuf,
    started_at: Instant,
    hwnd: HWND,
    exe_path: Option<PathBuf>,
    app_index: Arc<ApplicationIndex>,
    file_service: Arc<FileIndexService>,
    engine: Arc<SearchEngine>,
    hotkey: HotkeyManager,
    tray: Option<TrayController<Win32TrayBackend>>,
    settings_window: Option<SettingsWindow>,
    launcher: Rc<LauncherWindow>,
}

impl AppRuntime {
    fn diagnostics(&self) -> DiagnosticsSnapshot {
        DiagnosticsSnapshot {
            config_path: self.settings_path.clone(),
            log_dir: self.log_dir.clone(),
            app_index_status: app_index_status(&self.app_index),
            file_index_status: self.file_service.status_label(),
            providers: self
                .engine
                .provider_ids()
                .into_iter()
                .map(|id| id.as_str().to_string())
                .collect(),
            theme: self.settings.theme.label().to_string(),
            hotkey: self.settings.hotkey.clone(),
            hotkey_active: self.hotkey.is_registered(),
            tray_registered: self
                .tray
                .as_ref()
                .is_some_and(TrayController::is_registered),
            startup_registered: is_startup_enabled().unwrap_or(self.settings.start_with_windows),
            uptime: self.started_at.elapsed(),
        }
    }

    /// Releases OS resources in a safe order. Idempotent.
    fn shutdown(&mut self) {
        self.engine.cancel_current();
        if let Some(window) = self.settings_window.take() {
            drop(window);
        }
        if let Some(mut tray) = self.tray.take() {
            tray.shutdown();
        }
        self.hotkey.unregister();
        self.file_service.shutdown();
    }
}

impl Drop for AppRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// `SettingsHost` implementation backed by the live runtime.
struct RuntimeSettingsHost {
    runtime: std::rc::Weak<RefCell<AppRuntime>>,
}

impl RuntimeSettingsHost {
    fn with_runtime<R>(
        &self,
        f: impl FnOnce(&RuntimeRef) -> R,
    ) -> Result<R, String> {
        let runtime = self
            .runtime
            .upgrade()
            .ok_or_else(|| "RuToys runtime is shutting down".to_string())?;
        Ok(f(&runtime))
    }
}

impl SettingsHost for RuntimeSettingsHost {
    fn apply_and_save(&mut self, candidate: &Settings) -> Result<(), String> {
        let runtime = self
            .runtime
            .upgrade()
            .ok_or_else(|| "RuToys runtime is shutting down".to_string())?;
        apply_candidate_settings(&runtime, candidate)
    }

    fn refresh_applications(&mut self) {
        let _ = self.with_runtime(|runtime| {
            let app_index = runtime.borrow().app_index.clone();
            if app_index.refresh() {
                info!("Application index refresh requested from settings");
            } else {
                info!("Application index scan already running");
            }
        });
    }

    fn refresh_files(&mut self) -> bool {
        self.with_runtime(|runtime| {
            let service = runtime.borrow().file_service.clone();
            let started = service.refresh();
            if started {
                info!("File index refresh requested from settings");
            }
            started
        })
        .unwrap_or(false)
    }

    fn diagnostics(&self) -> DiagnosticsSnapshot {
        self.with_runtime(|runtime| runtime.borrow().diagnostics())
            .unwrap_or_else(|_| DiagnosticsSnapshot::default_for(&Settings::default()))
    }

    fn open_settings_file(&mut self) -> Result<(), String> {
        let path = self.with_runtime(|runtime| runtime.borrow().settings_path.clone())?;
        if !path.exists() {
            save_atomic(&path, &self.diagnostics_settings())?;
        }
        crate::launcher::actions::shell_open(&path.to_string_lossy())
    }

    fn open_log_folder(&mut self) -> Result<(), String> {
        let dir = self
            .with_runtime(|runtime| runtime.borrow().log_dir.clone())
            .unwrap_or_else(|_| local_app_dir().join("logs"));
        std::fs::create_dir_all(&dir)
            .map_err(|err| format!("could not create log folder {}: {err}", dir.display()))?;
        crate::launcher::actions::shell_open(&dir.to_string_lossy())
    }

    fn copy_to_clipboard(&mut self, text: &str) -> Result<(), String> {
        let hwnd = self
            .with_runtime(|runtime| runtime.borrow().hwnd)
            .unwrap_or(HWND(std::ptr::null_mut()));
        copy_text_to_clipboard(Some(hwnd), text).map_err(|err| err.to_string())
    }
}

impl RuntimeSettingsHost {
    fn diagnostics_settings(&self) -> Settings {
        self.with_runtime(|runtime| runtime.borrow().settings.clone())
            .unwrap_or_default()
    }
}

fn app_index_status(index: &ApplicationIndex) -> String {
    if index.is_scanning() {
        "scanning".to_string()
    } else if index.is_ready() {
        format!("ready ({} apps)", index.entry_count())
    } else {
        "pending".to_string()
    }
}

fn tray_tooltip(settings: &Settings) -> String {
    format!("RuToys — {}", settings.hotkey)
}

fn build_engine(
    settings: &Settings,
    app_index: &Arc<ApplicationIndex>,
    file_service: &Arc<FileIndexService>,
    hwnd: HWND,
) -> Arc<SearchEngine> {
    let mut providers: Vec<Arc<dyn SearchProvider>> = vec![
        Arc::new(ApplicationProvider::new(Arc::clone(app_index))),
        Arc::new(CalculatorProvider),
        Arc::new(SettingsProvider),
    ];
    if settings.file_search_enabled {
        providers.push(Arc::new(FileProvider::new(Arc::new(
            file_service.index().clone(),
        ))));
    }
    if let Some(web) = WebProvider::from_settings(settings) {
        providers.push(Arc::new(web));
    }
    providers.push(Arc::new(CommandProvider));
    let hwnd_bits = hwnd.0 as usize;
    Arc::new(SearchEngine::new(
        providers,
        EngineConfig::default(),
        Some(Arc::new(move || {
            post_window_message(hwnd_bits, WM_APP_SEARCH_UPDATE);
        })),
    ))
}

fn sync_startup_registration(
    desired: &Settings,
    exe_path: Option<&Path>,
    only_if_changed: bool,
) -> Result<(), String> {
    if desired.start_with_windows {
        let exe = exe_path
            .ok_or_else(|| "current executable path is unavailable for startup registration".to_string())?;
        if only_if_changed {
            sync_startup_setting(true, desired.start_hidden, exe)
        } else {
            enable_startup(exe, desired.start_hidden)
        }
    } else if only_if_changed {
        sync_startup_setting(false, desired.start_hidden, Path::new(""))
    } else {
        disable_startup()
    }
}

fn rollback_hotkey(runtime: &mut AppRuntime, previous: &Settings, was_active: bool) {
    if was_active {
        if let Err(err) = runtime.hotkey.apply(&previous.hotkey) {
            warn!(
                error = %err,
                "Failed to restore previous hotkey; leaving it unregistered"
            );
            runtime.hotkey.unregister();
        }
    } else {
        runtime.hotkey.unregister();
    }
}

/// Transactional apply: validate runtime state, apply hotkey/startup with rollback,
/// persist atomically, then update live providers and window state.
fn apply_candidate_settings(runtime: &RuntimeRef, candidate: &Settings) -> Result<(), String> {
    candidate.validate().map_err(|errors| {
        errors
            .iter()
            .map(|error| error.to_string())
            .collect::<Vec<_>>()
            .join("; ")
    })?;

    let mut rt = runtime.borrow_mut();
    let old = rt.settings.clone();

    let hotkey_changed = old.hotkey != candidate.hotkey;
    let old_hotkey_active = rt.hotkey.is_registered();
    let mut hotkey_touched = false;
    if hotkey_changed || !old_hotkey_active {
        match rt.hotkey.apply(&candidate.hotkey) {
            Ok(()) => {
                hotkey_touched = true;
            }
            Err(err) if hotkey_changed => {
                return Err(format!("Hotkey not applied: {err}"));
            }
            Err(err) => {
                // Unchanged hotkey still conflicts with another app; don't block unrelated edits.
                warn!(error = %err, "Previous hotkey is still unavailable");
            }
        }
    }

    let startup_changed = old.start_with_windows != candidate.start_with_windows
        || old.start_hidden != candidate.start_hidden;
    if startup_changed {
        if let Err(err) = sync_startup_registration(candidate, rt.exe_path.as_deref(), false) {
            if hotkey_touched {
                rollback_hotkey(&mut rt, &old, old_hotkey_active);
            }
            return Err(format!("Startup setting not applied: {err}"));
        }
    }

    if let Err(err) = save_atomic(&rt.settings_path, candidate) {
        if startup_changed {
            if let Err(rollback_err) =
                sync_startup_registration(&old, rt.exe_path.as_deref(), false)
            {
                warn!(
                    error = %rollback_err,
                    "Failed to roll back startup registration after save failure"
                );
            }
        }
        if hotkey_touched {
            rollback_hotkey(&mut rt, &old, old_hotkey_active);
        }
        return Err(format!("Could not save settings: {err}"));
    }

    // Persisted successfully: commit live runtime state.
    rt.settings = candidate.clone();
    rt.launcher.apply_settings(candidate.clone());

    let engine_needs_rebuild = old.file_search_enabled != candidate.file_search_enabled
        || old.web_search_enabled != candidate.web_search_enabled
        || old.web_search_engine != candidate.web_search_engine;
    if engine_needs_rebuild {
        let engine = build_engine(candidate, &rt.app_index, &rt.file_service, rt.hwnd);
        rt.launcher
            .replace_search(Arc::clone(&engine), Some(Arc::clone(&rt.app_index)));
        rt.engine = engine;
    }

    let file_config_changed = old.file_search_enabled != candidate.file_search_enabled
        || old.file_index_dirs != candidate.file_index_dirs
        || old.file_index_excluded_dirs != candidate.file_index_excluded_dirs
        || old.file_index_excluded_extensions != candidate.file_index_excluded_extensions
        || old.file_index_max_depth != candidate.file_index_max_depth
        || old.file_index_max_entries != candidate.file_index_max_entries;
    if file_config_changed {
        rt.file_service.apply_settings(candidate);
        if candidate.file_search_enabled {
            let service = Arc::clone(&rt.file_service);
            if service.refresh() {
                info!("File index refresh started after settings change");
            }
        }
    }

    if let Some(tray) = rt.tray.as_mut() {
        if let Err(err) = tray.set_tooltip(&tray_tooltip(candidate)) {
            warn!(error = %err, "Failed to update tray tooltip");
        }
    }

    info!(hotkey = %candidate.hotkey, "Applied and saved settings");
    Ok(())
}

/// Lazily creates or focuses the single in-process settings window.
fn open_settings_window(runtime: &RuntimeRef) {
    {
        let mut rt = runtime.borrow_mut();
        if let Some(window) = rt.settings_window.as_ref() {
            if window.is_open() {
                window.show_and_focus();
                return;
            }
        }
        // Drop any destroyed window so its Win32 class registration is released
        // before creating a fresh window of the same class.
        rt.settings_window = None;
    }

    let (settings, host) = {
        let rt = runtime.borrow();
        (
            rt.settings.clone(),
            Box::new(RuntimeSettingsHost {
                runtime: Rc::downgrade(runtime),
            }) as Box<dyn SettingsHost>,
        )
    };

    match SettingsWindow::create(settings, host) {
        Ok(window) => {
            let mut rt = runtime.borrow_mut();
            if let Some(existing) = rt.settings_window.as_ref() {
                if existing.is_open() {
                    existing.show_and_focus();
                    return;
                }
            }
            rt.settings_window = Some(window);
        }
        Err(err) => {
            error!(error = %err, "Failed to create settings window");
        }
    }
}

fn handle_tray_action(runtime: &RuntimeRef, action: TrayAction) {
    match action {
        TrayAction::OpenLauncher => {
            let launcher = runtime.borrow().launcher.clone();
            launcher.show();
        }
        TrayAction::OpenSettings => open_settings_window(runtime),
        TrayAction::RefreshApplications => {
            let index = runtime.borrow().app_index.clone();
            if index.refresh() {
                info!("Application index refresh requested from tray");
            }
        }
        TrayAction::RefreshFiles => {
            let service = runtime.borrow().file_service.clone();
            let started = service.refresh();
            info!(started, "File index refresh requested from tray");
        }
        TrayAction::Exit => {
            let hwnd = runtime.borrow().hwnd;
            crate::launcher::window::request_quit(hwnd);
        }
    }
}

fn handle_tray_menu(runtime: &RuntimeRef) {
    let hwnd = runtime.borrow().hwnd;
    let action = show_context_menu_for(hwnd);
    if let Some(action) = action {
        handle_tray_action(runtime, action);
    }
}

/// Runs the RuToys application lifecycle.
pub fn run(options: RunOptions) -> Result<(), String> {
    // Reinforce Per-Monitor DPI Awareness V2 at runtime (manifest also declares it).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let secondary_command = if options.open_settings {
        IpcCommand::OpenSettings
    } else {
        IpcCommand::Wake
    };
    let mut primary = match PrimaryInstance::acquire_with_command(WM_APP_WAKE, secondary_command) {
        Ok(AcquireOutcome::Primary(instance)) => instance,
        Ok(AcquireOutcome::SecondaryNotified { woke_primary }) => {
            info!(
                woke_primary,
                command = ?secondary_command,
                "Another RuToys instance is already running; signal delivered and exiting secondary process"
            );
            return Ok(());
        }
        Err(err) => {
            return Err(format!("failed to acquire single-instance mutex: {err}"));
        }
    };

    let _com = ComGuard::init().map_err(|e| format!("CoInitializeEx failed: {e}"))?;

    let settings_path = default_settings_path();
    let log_dir = local_app_dir().join("logs");
    let settings = load_or_create(&settings_path);
    info!(
        settings_path = %settings_path.display(),
        hotkey = %settings.hotkey,
        "Loaded RuToys configuration"
    );

    let exe_path = std::env::current_exe().ok();
    if let Err(err) = sync_startup_registration(&settings, exe_path.as_deref(), true) {
        warn!(
            error = %err,
            enabled = settings.start_with_windows,
            "Startup registration reconciliation failed"
        );
    }

    let launcher = Rc::new(
        LauncherWindow::create(settings.clone())
            .map_err(|e| format!("failed to create launcher window: {e}"))?,
    );
    let window = Rc::clone(&launcher);
    let hwnd = window.hwnd();
    let hwnd_bits = hwnd.0 as usize;

    // Phase 2: application cache + multi-threaded search engine.
    let app_index = Arc::new(ApplicationIndex::new());
    app_index.set_on_ready(Arc::new(move || {
        post_window_message(hwnd_bits, WM_APP_INDEX_READY);
    }));

    // Phase 3: background SQLite fallback file index (Windows Search is queried live).
    let file_service = Arc::new(FileIndexService::new(&settings));
    file_service.set_on_ready(Arc::new(move || {
        post_window_message(hwnd_bits, WM_APP_INDEX_READY);
    }));

    let engine = build_engine(&settings, &app_index, &file_service, hwnd);
    window.attach_search(Arc::clone(&engine), Some(Arc::clone(&app_index)));
    window.attach_file_index(Arc::clone(&file_service));
    app_index.refresh();
    file_service.refresh();

    let mut hotkey = HotkeyManager::new(hwnd);
    if let Err(err) = hotkey.register_initial(&settings.hotkey) {
        // Keep running so tray/IPC wake (re-launching RuToys.exe) still opens the window,
        // and log the exact conflict clearly.
        warn!("{err}");
    }

    let tray = match TrayController::new_win32(hwnd, &tray_tooltip(&settings)) {
        Ok(mut tray) => {
            if let Err(err) = tray.ensure_registered() {
                error!(error = %err, "Failed to register tray icon; continuing without tray");
            }
            Some(tray)
        }
        Err(err) => {
            error!(error = %err, "Failed to initialize tray backend; continuing without tray");
            None
        }
    };

    let runtime = Rc::new(RefCell::new(AppRuntime {
        settings: settings.clone(),
        settings_path,
        log_dir,
        started_at: Instant::now(),
        hwnd,
        exe_path,
        app_index,
        file_service: Arc::clone(&file_service),
        engine,
        hotkey,
        tray,
        settings_window: None,
        launcher: Rc::clone(&launcher),
    }));

    {
        let open_weak = Rc::downgrade(&runtime);
        window.set_open_settings_handler(move || {
            if let Some(runtime) = open_weak.upgrade() {
                open_settings_window(&runtime);
            }
        });
        let tray_weak = Rc::downgrade(&runtime);
        window.set_tray_menu_handler(move || {
            if let Some(runtime) = tray_weak.upgrade() {
                handle_tray_menu(&runtime);
            }
        });
        let taskbar_weak = Rc::downgrade(&runtime);
        window.set_taskbar_created_handler(move || {
            if let Some(runtime) = taskbar_weak.upgrade() {
                let mut rt = runtime.borrow_mut();
                if let Some(tray) = rt.tray.as_mut() {
                    if let Err(err) = tray.handle_taskbar_created() {
                        warn!(error = %err, "Failed to re-register tray icon after Explorer restart");
                    }
                }
            }
        });
    }

    primary.start_ipc_listener_with_settings(hwnd, WM_APP_OPEN_SETTINGS);

    if options.open_settings {
        open_settings_window(&runtime);
    } else if options.start_hidden {
        if settings.trim_memory_on_hide {
            trim_working_set();
        }
    } else {
        window.show();
    }

    if let Some(mem) = current_memory_stats() {
        info!(
            idle_ws_mb = format_args!("{:.2}", mem.working_set_bytes as f64 / (1024.0 * 1024.0)),
            idle_private_mb = format_args!("{:.2}", mem.private_bytes as f64 / (1024.0 * 1024.0)),
            "RuToys initialized"
        );
    }

    if let Some(duration) = options.smoke_exit_after {
        let ms = duration.as_millis().clamp(100, u32::MAX as u128) as u32;
        unsafe {
            SetTimer(Some(hwnd), SMOKE_EXIT_TIMER_ID, ms, None);
        }
    }

    let loop_res = run_message_loop(hwnd, options.smoke_exit_after.is_some());

    // Explicit ordered teardown: close settings + tray + hotkey + workers -> stop IPC -> drop runtime/window -> COM.
    {
        let mut rt = runtime.borrow_mut();
        rt.shutdown();
    }
    primary.shutdown();
    drop(runtime);
    drop(window);
    drop(launcher);

    if let Err(err) = loop_res {
        error!(error = %err, "Message loop exited with error");
        return Err(err);
    }

    info!("RuToys exited cleanly");
    Ok(())
}

fn post_window_message(hwnd_bits: usize, message: u32) {
    if hwnd_bits == 0 {
        return;
    }
    let hwnd = HWND(hwnd_bits as *mut core::ffi::c_void);
    unsafe {
        let _ = PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0));
    }
}

fn run_message_loop(hwnd: HWND, smoke_timer_enabled: bool) -> Result<(), String> {
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&raw mut msg, None, 0, 0) };
        if ret.0 == 0 {
            break;
        }
        if ret.0 == -1 {
            return Err(format!(
                "GetMessageW failed: {}",
                windows::core::Error::from_thread()
            ));
        }

        if smoke_timer_enabled && msg.message == WM_TIMER && msg.wParam.0 == SMOKE_EXIT_TIMER_ID {
            unsafe {
                let _ = KillTimer(Some(hwnd), SMOKE_EXIT_TIMER_ID);
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default());
            }
            continue;
        }

        unsafe {
            let _ = TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }
    Ok(())
}
