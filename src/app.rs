//! Application lifecycle orchestration for RuToys.

use std::time::Duration;
use tracing::{error, info, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, KillTimer, MSG, PostMessageW, SetTimer, TranslateMessage,
    WM_CLOSE, WM_TIMER,
};

use crate::launcher::hotkey::{LAUNCHER_HOTKEY_ID, RegisteredHotkey};
use crate::launcher::window::{LauncherWindow, WM_APP_WAKE};
use crate::settings::storage::{default_settings_path, load_or_create};
use crate::system::single_instance::{AcquireOutcome, PrimaryInstance};
use crate::utils::{current_memory_stats, trim_working_set};

const SMOKE_EXIT_TIMER_ID: usize = 99;

/// Runtime options parsed from CLI arguments.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// If `Some(duration)`, show the launcher once and exit cleanly after `duration` for verification.
    pub smoke_exit_after: Option<Duration>,
    /// Start hidden in background waiting for hotkey or IPC wake (default true).
    pub start_hidden: bool,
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

/// Runs the RuToys application lifecycle.
pub fn run(options: RunOptions) -> Result<(), String> {
    // Reinforce Per-Monitor DPI Awareness V2 at runtime (manifest also declares it).
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let mut primary = match PrimaryInstance::acquire(WM_APP_WAKE) {
        Ok(AcquireOutcome::Primary(instance)) => instance,
        Ok(AcquireOutcome::SecondaryNotified { woke_primary }) => {
            info!(
                woke_primary,
                "Another RuToys instance is already running; exiting secondary process"
            );
            return Ok(());
        }
        Err(err) => {
            return Err(format!("failed to acquire single-instance mutex: {err}"));
        }
    };

    let _com = ComGuard::init().map_err(|e| format!("CoInitializeEx failed: {e}"))?;

    let settings_path = default_settings_path();
    let settings = load_or_create(&settings_path);
    info!(
        settings_path = %settings_path.display(),
        hotkey = %settings.hotkey,
        "Loaded RuToys configuration"
    );

    let window = LauncherWindow::create(settings.clone())
        .map_err(|e| format!("failed to create launcher window: {e}"))?;
    let hwnd = window.hwnd();

    primary.start_ipc_listener(hwnd);

    let mut _hotkey = match RegisteredHotkey::register(hwnd, LAUNCHER_HOTKEY_ID, &settings.hotkey) {
        Ok(hk) => Some(hk),
        Err(err) => {
            // Keep running so IPC wake (re-launching RuToys.exe) still opens the window,
            // and log the exact conflict clearly.
            warn!("{err}");
            None
        }
    };

    if options.start_hidden {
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

    // Explicit ordered teardown: unregister hotkey -> stop IPC listener -> drop window -> drop COM.
    if let Some(mut hk) = _hotkey.take() {
        hk.unregister();
    }
    primary.shutdown();
    drop(window);

    if let Err(err) = loop_res {
        error!(error = %err, "Message loop exited with error");
        return Err(err);
    }

    info!("RuToys exited cleanly");
    Ok(())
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

        if smoke_timer_enabled
            && msg.message == WM_TIMER
            && msg.wParam.0 == SMOKE_EXIT_TIMER_ID
        {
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
