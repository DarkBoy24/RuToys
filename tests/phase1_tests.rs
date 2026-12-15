use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ru_toys::launcher::hotkey::{HotkeySpec, RegisteredHotkey};
use ru_toys::launcher::window::LauncherWindow;
use ru_toys::settings::storage::{load_or_create, save_atomic};
use ru_toys::settings::{BackdropMode, Settings, ThemeMode};
use ru_toys::system::monitor::{
    MonitorMetrics, compute_placement, dip_to_px, dpi_scale, metrics_for_monitor, px_to_dip,
    window_dpi,
};
use ru_toys::system::single_instance::{AcquireOutcome, PrimaryInstance, send_wake_signal};
use ru_toys::utils::{copy_text_to_clipboard, read_text_from_clipboard, to_wide_null};
use windows::Win32::Foundation::{CloseHandle, GENERIC_WRITE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_NONE, OPEN_EXISTING, WriteFile};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowRect, HWND_MESSAGE,
    MSG, PM_REMOVE, PeekMessageW, PostMessageW, RegisterClassExW, SendMessageW, TranslateMessage,
    UNICODE_NOCHAR, UnregisterClassW, WM_APP, WM_CHAR, WM_CLOSE, WM_PAINT, WM_QUIT, WM_UNICHAR,
    WNDCLASSEXW,
};
use windows::core::PCWSTR;

const TEST_WAKE_MSG: u32 = WM_APP + 42;

// LauncherWindow::create registers a process-wide window class name, so tests that
// create the launcher must not run concurrently with each other.
static WINDOW_CLASS_LOCK: Mutex<()> = Mutex::new(());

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

unsafe extern "system" fn test_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_message_window(class_name: &str) -> (HWND, Vec<u16>) {
    let class_wide: Vec<u16> = class_name.encode_utf16().chain(Some(0)).collect();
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
        .expect("CreateWindowExW message-only window failed")
    };
    (hwnd, class_wide)
}

fn destroy_message_window(hwnd: HWND, class_wide: &[u16]) {
    let hinstance = unsafe { GetModuleHandleW(None).unwrap() };
    unsafe {
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(PCWSTR(class_wide.as_ptr()), Some(hinstance.into()));
    }
}

fn drain_wake_messages(hwnd: HWND, expected_total: usize, timeout: Duration) -> usize {
    let mut count = 0usize;
    let deadline = Instant::now() + timeout;
    let mut msg = MSG::default();
    while Instant::now() < deadline && count < expected_total {
        let mut progressed = false;
        unsafe {
            while PeekMessageW(&raw mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                progressed = true;
                if msg.message == TEST_WAKE_MSG {
                    count += 1;
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        if !progressed {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    count
}

#[test]
fn single_instance_mutex_and_ipc_wake_deliver_message() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.Mutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.Pipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Ipc.{suffix}"));

    let outcome = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed");
    let mut primary = match outcome {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary instance"),
    };
    primary.start_ipc_listener(hwnd);

    let secondary = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("secondary acquire failed");
    match secondary {
        AcquireOutcome::SecondaryNotified { woke_primary } => {
            assert!(
                woke_primary,
                "secondary should successfully wake primary over pipe"
            );
        }
        AcquireOutcome::Primary(_) => panic!("expected secondary detection"),
    }

    let got = drain_wake_messages(hwnd, 1, Duration::from_secs(2));
    assert_eq!(
        got, 1,
        "primary HWND did not receive WM_APP_WAKE from IPC pipe"
    );

    drop(primary);
    destroy_message_window(hwnd, &class_wide);

    let reacquire = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("reacquire after drop failed");
    assert!(matches!(reacquire, AcquireOutcome::Primary(_)));
}

#[test]
fn ipc_100_plus_consecutive_wake_requests_all_succeed() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.BurstMutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.BurstPipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Burst.{suffix}"));

    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener(hwnd);

    const BURST_COUNT: usize = 120;
    for i in 0..BURST_COUNT {
        assert!(send_wake_signal(&pipe_name), "consecutive wake #{i} failed");
    }

    let delivered = drain_wake_messages(hwnd, BURST_COUNT, Duration::from_secs(5));
    assert_eq!(
        delivered, BURST_COUNT,
        "expected all {BURST_COUNT} wake messages, got {delivered}"
    );

    primary.shutdown();
    assert!(!primary.is_listener_running());
    drop(primary);
    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn ipc_fragmented_wake_request_is_assembled_and_delivered() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.FragmentedMutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.FragmentedPipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Fragmented.{suffix}"));
    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener(hwnd);

    let wide_pipe = to_wide_null(&pipe_name);
    let client = unsafe {
        CreateFileW(
            PCWSTR(wide_pipe.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .expect("client failed to connect to pipe")
    };

    let mut written = 0u32;
    unsafe {
        WriteFile(client, Some(b"WA"), Some(&raw mut written), None)
            .expect("first fragment write failed");
    }
    assert_eq!(written, 2);
    // Let the server perform a fresh overlapped read for the remaining bytes.
    std::thread::sleep(Duration::from_millis(40));
    unsafe {
        WriteFile(client, Some(b"KE\n"), Some(&raw mut written), None)
            .expect("second fragment write failed");
        let _ = CloseHandle(client);
    }
    assert_eq!(written, 3);

    let delivered = drain_wake_messages(hwnd, 1, Duration::from_secs(2));
    assert_eq!(delivered, 1, "fragmented WAKE request was not delivered");

    primary.shutdown();
    drop(primary);
    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn ipc_shutdown_while_waiting_for_connection_is_immediate() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.IdleShutdownMutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.IdleShutdownPipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.IdleStop.{suffix}"));
    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener(hwnd);
    assert!(primary.is_listener_running());

    let start = Instant::now();
    primary.shutdown();
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "shutdown while idle waited too long: {elapsed:?}"
    );
    assert!(!primary.is_listener_running());

    drop(primary);
    destroy_message_window(hwnd, &class_wide);

    // Mutex and pipe must be fully released.
    let reacquire = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("reacquire after idle shutdown failed");
    assert!(matches!(reacquire, AcquireOutcome::Primary(_)));
}

#[test]
fn ipc_shutdown_with_incomplete_connected_client_does_not_hang() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.HungClientMutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.HungClientPipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.HungClient.{suffix}"));
    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener(hwnd);

    // Connect a client handle and deliberately send zero bytes without closing it.
    let wide_pipe = to_wide_null(&pipe_name);
    let incomplete_client = unsafe {
        CreateFileW(
            PCWSTR(wide_pipe.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .expect("client failed to connect to pipe")
    };

    // Give the listener a brief moment to enter overlapped ReadFile on this client.
    std::thread::sleep(Duration::from_millis(30));

    let start = Instant::now();
    primary.shutdown();
    let elapsed = start.elapsed();

    unsafe {
        let _ = CloseHandle(incomplete_client);
    }

    assert!(
        elapsed < Duration::from_millis(500),
        "shutdown hung on incomplete connected client: {elapsed:?}"
    );
    assert!(!primary.is_listener_running());

    drop(primary);
    destroy_message_window(hwnd, &class_wide);

    let reacquire = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("reacquire after hung-client shutdown failed");
    assert!(matches!(reacquire, AcquireOutcome::Primary(_)));
}

#[test]
fn ipc_incomplete_client_times_out_and_subsequent_wake_succeeds() {
    let suffix = unique_suffix();
    let mutex_name = format!(r"Local\RuToys.Test.TimeoutMutex.{suffix}");
    let pipe_name = format!(r"\\.\pipe\RuToys.Test.TimeoutPipe.{suffix}");

    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Timeout.{suffix}"));
    let mut primary = match PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("primary acquire failed")
    {
        AcquireOutcome::Primary(p) => p,
        AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
    };
    primary.start_ipc_listener(hwnd);

    let wide_pipe = to_wide_null(&pipe_name);
    let stalled_client = unsafe {
        CreateFileW(
            PCWSTR(wide_pipe.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        )
        .expect("stalled client failed to open pipe")
    };

    // Wait past the 250ms client read timeout while stalled client stays open.
    std::thread::sleep(Duration::from_millis(350));
    assert!(
        send_wake_signal(&pipe_name),
        "healthy wake signal should succeed even while stalled client was timed out"
    );

    unsafe {
        let _ = CloseHandle(stalled_client);
    }

    let got = drain_wake_messages(hwnd, 1, Duration::from_secs(2));
    assert_eq!(got, 1);

    drop(primary);
    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn global_hotkey_register_and_unregister_lifecycle() {
    let suffix = unique_suffix();
    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Hotkey.{suffix}"));

    let spec = "Ctrl+Alt+Shift+F12";
    assert!(HotkeySpec::parse(spec).is_ok());

    let hk = RegisteredHotkey::register(hwnd, 777, spec)
        .expect("RegisterHotKey failed for Ctrl+Alt+Shift+F12");
    assert_eq!(hk.label(), spec);

    assert!(RegisteredHotkey::register(hwnd, 778, spec).is_err());
    drop(hk);

    let hk2 = RegisteredHotkey::register(hwnd, 779, spec)
        .expect("Re-registering after UnregisterHotKey drop should succeed");
    drop(hk2);

    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn multimonitor_dpi_and_settings_integration() {
    let dir = std::env::temp_dir().join(format!("rutoys_phase1_int_{}", unique_suffix()));
    let path = dir.join("settings.toml");
    let cfg = Settings {
        theme: ThemeMode::Light,
        backdrop: BackdropMode::Solid,
        launcher_width_dip: 720,
        ..Default::default()
    };
    save_atomic(&path, &cfg).unwrap();
    let loaded = load_or_create(&path);
    assert_eq!(loaded, cfg);

    for (dpi, scale) in [(96u32, 1.0f32), (120, 1.25), (144, 1.5), (192, 2.0)] {
        assert_eq!(dpi_scale(dpi), scale);
        let px = dip_to_px(loaded.launcher_width_dip, dpi);
        assert!((px_to_dip(px, dpi) - loaded.launcher_width_dip as f32).abs() < 0.5);
    }

    // Dual-monitor layout: negative left monitor at 125%, right 4K monitor at 200% DPI.
    let left_125 = MonitorMetrics {
        work_area: RECT {
            left: -2560,
            top: -200,
            right: 0,
            bottom: 1200,
        },
        dpi: 120,
    };
    let placed_left = compute_placement(left_125, loaded.launcher_width_dip, 98);
    assert_eq!(placed_left.width, 900);
    assert_eq!(placed_left.height, 123);
    assert!(placed_left.x < 0);

    let right_200 = MonitorMetrics {
        work_area: RECT {
            left: 1920,
            top: 0,
            right: 5760,
            bottom: 2080,
        },
        dpi: 192,
    };
    let placed_right = compute_placement(right_200, loaded.launcher_width_dip, 98);
    assert_eq!(placed_right.width, 1440);
    assert_eq!(placed_right.height, 196);
    assert_eq!(placed_right.x, 1920 + (3840 - 1440) / 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn window_show_geometry_matches_actual_per_monitor_dpi() {
    let _window_class_guard = WINDOW_CLASS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct RestoreThreadDpi(DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreThreadDpi {
        fn drop(&mut self) {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
    let previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _restore = RestoreThreadDpi(previous);

    let settings = Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        launcher_width_dip: 680,
        ..Default::default()
    };
    let window = LauncherWindow::create(settings.clone()).expect("LauncherWindow::create failed");
    let hwnd = window.hwnd();

    // Hidden initial geometry must already use the window's actual per-monitor DPI.
    let initial_dpi = window_dpi(hwnd);
    assert_eq!(window.current_dpi(), initial_dpi);
    let initial_monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let initial_metrics = metrics_for_monitor(initial_monitor);
    let expected_initial = compute_placement(
        MonitorMetrics {
            work_area: initial_metrics.work_area,
            dpi: initial_dpi,
        },
        settings.launcher_width_dip,
        98,
    );
    let mut initial_rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &raw mut initial_rect).expect("GetWindowRect failed");
    }
    assert_eq!(initial_rect.left, expected_initial.x);
    assert_eq!(initial_rect.top, expected_initial.y);
    assert_eq!(
        initial_rect.right - initial_rect.left,
        expected_initial.width
    );
    assert_eq!(
        initial_rect.bottom - initial_rect.top,
        expected_initial.height
    );

    window.show();

    let dpi = window_dpi(hwnd);
    assert!(dpi >= 96, "unexpected window DPI: {dpi}");
    assert_eq!(window.current_dpi(), dpi);

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let metrics = metrics_for_monitor(monitor);
    let expected = compute_placement(
        MonitorMetrics {
            work_area: metrics.work_area,
            dpi,
        },
        settings.launcher_width_dip,
        98,
    );
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &raw mut rect).expect("GetWindowRect failed");
    }
    assert_eq!(rect.left, expected.x);
    assert_eq!(rect.top, expected.y);
    assert_eq!(rect.right - rect.left, expected.width);
    assert_eq!(rect.bottom - rect.top, expected.height);

    window.hide();
    drop(window);
}

#[test]
fn window_unicode_surrogate_input_paint_and_resource_cleanup() {
    let _window_class_guard = WINDOW_CLASS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let settings = Settings {
        hide_on_focus_loss: false,
        clear_on_hide: false,
        ..Default::default()
    };

    let window = LauncherWindow::create(settings.clone()).expect("LauncherWindow::create failed");
    let hwnd = window.hwnd();
    assert_eq!(window.state_ref_count(), 2);
    assert!(!window.is_renderer_initialized());
    assert!(window_dpi(hwnd) >= 96);

    window.show();

    // Verify WM_UNICHAR probe (UNICODE_NOCHAR -> 1).
    let unichar_probe = unsafe {
        SendMessageW(
            hwnd,
            WM_UNICHAR,
            Some(WPARAM(UNICODE_NOCHAR as usize)),
            Some(LPARAM(0)),
        )
    };
    assert_eq!(unichar_probe.0, 1);

    // Send UTF-16 surrogate pair for '🚀' via WM_CHAR + non-BMP '𝄞' via WM_UNICHAR.
    let mut rocket_u16 = [0u16; 2];
    '🚀'.encode_utf16(&mut rocket_u16);
    unsafe {
        SendMessageW(
            hwnd,
            WM_CHAR,
            Some(WPARAM(rocket_u16[0] as usize)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd,
            WM_CHAR,
            Some(WPARAM(rocket_u16[1] as usize)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd,
            WM_UNICHAR,
            Some(WPARAM('𝄞' as usize)),
            Some(LPARAM(0)),
        );
        SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
    }

    assert!(
        window.is_renderer_initialized(),
        "Direct2D/DirectWrite renderer should initialize on WM_PAINT"
    );

    // Trigger WM_CLOSE and pump until WM_QUIT so WM_NCDESTROY runs.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let saw_quit = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        unsafe {
            while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    saw_quit.store(true, Ordering::SeqCst);
                    break;
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        if saw_quit.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    assert!(
        saw_quit.load(Ordering::SeqCst),
        "WM_QUIT not received after WM_CLOSE"
    );
    assert_eq!(
        window.state_ref_count(),
        1,
        "HWND must release its Rc<RefCell<WindowState>> in WM_NCDESTROY"
    );
    drop(window);

    // Creating and dropping a second window proves class unregistration and COM release succeeded.
    let window2 = LauncherWindow::create(settings).expect("second LauncherWindow::create failed");
    drop(window2);
}

#[test]
fn unicode_clipboard_roundtrip_preserves_non_bmp() {
    let previous = read_text_from_clipboard(None);
    let sample = "RuToys 🚀 𝕏 𝄞 café";
    if copy_text_to_clipboard(None, sample).is_ok() {
        let roundtrip = read_text_from_clipboard(None);
        assert_eq!(roundtrip.as_deref(), Some(sample));
        if let Some(prev) = previous {
            let _ = copy_text_to_clipboard(None, &prev);
        }
    }
}
