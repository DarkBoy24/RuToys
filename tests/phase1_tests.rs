use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ru_toys::launcher::hotkey::{HotkeySpec, RegisteredHotkey};
use ru_toys::settings::{BackdropMode, Settings, ThemeMode};
use ru_toys::settings::storage::{load_or_create, save_atomic};
use ru_toys::system::monitor::{MonitorMetrics, compute_placement};
use ru_toys::system::single_instance::{AcquireOutcome, PrimaryInstance};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, HWND_MESSAGE, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassExW, TranslateMessage, UnregisterClassW, WM_APP,
    WNDCLASSEXW,
};
use windows::core::PCWSTR;

const TEST_WAKE_MSG: u32 = WM_APP + 42;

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

#[test]
fn single_instance_mutex_and_ipc_wake_deliver_message() {
    let suffix = format!(
        "{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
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

    // Give pipe listener a brief moment to create the pipe instance before secondary connects.
    std::thread::sleep(Duration::from_millis(50));

    let secondary = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("secondary acquire failed");
    match secondary {
        AcquireOutcome::SecondaryNotified { woke_primary } => {
            assert!(woke_primary, "secondary should successfully wake primary over pipe");
        }
        AcquireOutcome::Primary(_) => panic!("expected secondary detection"),
    }

    let got_wake = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut msg = MSG::default();
    while Instant::now() < deadline {
        unsafe {
            while PeekMessageW(&raw mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == TEST_WAKE_MSG {
                    got_wake.store(true, Ordering::SeqCst);
                }
                let _ = TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
        if got_wake.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(
        got_wake.load(Ordering::SeqCst),
        "primary HWND did not receive WM_APP_WAKE from IPC pipe"
    );

    drop(primary);
    destroy_message_window(hwnd, &class_wide);

    // After primary drops, mutex must be released cleanly.
    let reacquire = PrimaryInstance::acquire_named(&mutex_name, &pipe_name, TEST_WAKE_MSG)
        .expect("reacquire after drop failed");
    assert!(matches!(reacquire, AcquireOutcome::Primary(_)));
}

#[test]
fn global_hotkey_register_and_unregister_lifecycle() {
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let (hwnd, class_wide) = create_message_window(&format!("RuToys.Test.Hotkey.{suffix}"));

    // Use a non-intrusive chord unlikely to conflict on any desktop.
    let spec = "Ctrl+Alt+Shift+F12";
    assert!(HotkeySpec::parse(spec).is_ok());

    let hk = RegisteredHotkey::register(hwnd, 777, spec)
        .expect("RegisterHotKey failed for Ctrl+Alt+Shift+F12");
    assert_eq!(hk.label(), spec);

    // Registering the exact same chord again should fail while active, and succeed after drop.
    assert!(RegisteredHotkey::register(hwnd, 778, spec).is_err());
    drop(hk);

    let hk2 = RegisteredHotkey::register(hwnd, 779, spec)
        .expect("Re-registering after UnregisterHotKey drop should succeed");
    drop(hk2);

    destroy_message_window(hwnd, &class_wide);
}

#[test]
fn multimonitor_and_settings_integration() {
    let dir = std::env::temp_dir().join(format!(
        "rutoys_phase1_int_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let path = dir.join("settings.toml");
    let mut cfg = Settings::default();
    cfg.theme = ThemeMode::Light;
    cfg.backdrop = BackdropMode::Solid;
    cfg.launcher_width_dip = 720;
    save_atomic(&path, &cfg).unwrap();
    let loaded = load_or_create(&path);
    assert_eq!(loaded, cfg);

    // Dual-monitor layout: primary 100%, right monitor 200% DPI.
    let right_4k = MonitorMetrics {
        work_area: RECT {
            left: 1920,
            top: 0,
            right: 5760,
            bottom: 2080,
        },
        dpi: 192,
    };
    let placed = compute_placement(right_4k, loaded.launcher_width_dip, 98);
    assert_eq!(placed.width, 1440);
    assert_eq!(placed.height, 196);
    assert_eq!(placed.x, 1920 + (3840 - 1440) / 2);

    let _ = std::fs::remove_dir_all(&dir);
}
