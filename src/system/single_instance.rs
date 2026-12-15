//! Single-instance enforcement via a named mutex and zero-polling named-pipe IPC wake.

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread::{self, JoinHandle};
use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED,
    GENERIC_WRITE, GetLastError, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, INFINITE, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, PostMessageW};
use windows::core::PCWSTR;

use crate::utils::to_wide_null;

pub const DEFAULT_MUTEX_NAME: &str = r"Local\RuToys.SingleInstance.Mutex";
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\RuToys.Ipc.v1";

/// Outcome of attempting to acquire the single-instance lock.
pub enum AcquireOutcome {
    /// This process is the primary instance and owns the mutex + shutdown handle.
    Primary(PrimaryInstance),
    /// Another instance is already running; an IPC wake signal was sent if possible.
    SecondaryNotified { woke_primary: bool },
}

#[derive(Clone, Copy)]
struct SendHandle(isize);

impl SendHandle {
    fn from_handle(h: HANDLE) -> Self {
        Self(h.0 as isize)
    }

    fn as_handle(self) -> HANDLE {
        HANDLE(self.0 as *mut core::ffi::c_void)
    }
}

/// Guard owning the primary instance mutex and the background IPC wake listener.
pub struct PrimaryInstance {
    mutex: SendHandle,
    pipe_name: String,
    shutdown_event: SendHandle,
    target_hwnd: Arc<AtomicIsize>,
    wake_msg: u32,
    listener_thread: Option<JoinHandle<()>>,
}

impl PrimaryInstance {
    /// Attempts to claim the default RuToys mutex; on conflict, wakes the existing instance.
    pub fn acquire(wake_msg: u32) -> windows::core::Result<AcquireOutcome> {
        Self::acquire_named(DEFAULT_MUTEX_NAME, DEFAULT_PIPE_NAME, wake_msg)
    }

    /// Named variant for deterministic isolated testing.
    pub fn acquire_named(
        mutex_name: &str,
        pipe_name: &str,
        wake_msg: u32,
    ) -> windows::core::Result<AcquireOutcome> {
        let wide_mutex = to_wide_null(mutex_name);
        let mutex = unsafe { CreateMutexW(None, false, PCWSTR(wide_mutex.as_ptr()))? };
        let last_err = unsafe { GetLastError() };

        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(mutex);
            }
            let woke_primary = send_wake_signal(pipe_name);
            return Ok(AcquireOutcome::SecondaryNotified { woke_primary });
        }

        let shutdown_event = unsafe { CreateEventW(None, true, false, None)? };

        Ok(AcquireOutcome::Primary(PrimaryInstance {
            mutex: SendHandle::from_handle(mutex),
            pipe_name: pipe_name.to_string(),
            shutdown_event: SendHandle::from_handle(shutdown_event),
            target_hwnd: Arc::new(AtomicIsize::new(0)),
            wake_msg,
            listener_thread: None,
        }))
    }

    /// Starts the event-driven overlapped named-pipe listener targeting `hwnd`.
    pub fn start_ipc_listener(&mut self, hwnd: HWND) {
        self.target_hwnd.store(hwnd.0 as isize, Ordering::Release);
        if self.listener_thread.is_some() {
            return;
        }

        let pipe_name = self.pipe_name.clone();
        let shutdown_event = self.shutdown_event;
        let target_hwnd = Arc::clone(&self.target_hwnd);
        let wake_msg = self.wake_msg;

        let handle = thread::Builder::new()
            .name("rutoys-ipc".to_string())
            .spawn(move || {
                ipc_listener_loop(&pipe_name, shutdown_event, &target_hwnd, wake_msg);
            });

        match handle {
            Ok(h) => self.listener_thread = Some(h),
            Err(err) => error!(error = %err, "Failed to spawn IPC wake listener thread"),
        }
    }

    /// Signals the IPC listener thread to stop and waits for it to join.
    pub fn shutdown(&mut self) {
        self.target_hwnd.store(0, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.shutdown_event.as_handle());
        }
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PrimaryInstance {
    fn drop(&mut self) {
        self.shutdown();
        unsafe {
            let _ = CloseHandle(self.shutdown_event.as_handle());
            let _ = CloseHandle(self.mutex.as_handle());
        }
    }
}

fn ipc_listener_loop(
    pipe_name: &str,
    shutdown_event: SendHandle,
    target_hwnd: &Arc<AtomicIsize>,
    wake_msg: u32,
) {
    let wide_pipe = to_wide_null(pipe_name);
    let connect_event = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(h) => h,
        Err(err) => {
            error!(error = %err, "Failed to create IPC connect event");
            return;
        }
    };

    loop {
        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_pipe.as_ptr()),
                PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                4,
                0,
                128,
                0,
                None,
            )
        };

        if pipe.is_invalid() {
            error!(
                error = ?unsafe { GetLastError() },
                "CreateNamedPipeW failed; stopping IPC listener"
            );
            break;
        }

        let mut overlapped = OVERLAPPED {
            hEvent: connect_event,
            ..Default::default()
        };

        let mut connected = false;
        let connect_res = unsafe { ConnectNamedPipe(pipe, Some(&raw mut overlapped)) };
        match connect_res {
            Ok(()) => {
                connected = true;
            }
            Err(err) => {
                let code = err.code().0 as u32;
                let win32_err = unsafe { GetLastError() };
                if win32_err == ERROR_PIPE_CONNECTED {
                    connected = true;
                } else if win32_err == ERROR_IO_PENDING {
                    let handles = [shutdown_event.as_handle(), connect_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        // Shutdown requested cleanly.
                        unsafe {
                            let _ = CancelIoEx(pipe, Some(&raw const overlapped));
                            let _ = CloseHandle(pipe);
                        }
                        break;
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        let mut transferred = 0u32;
                        if unsafe { GetOverlappedResult(pipe, &raw const overlapped, &raw mut transferred, false) }.is_ok() {
                            connected = true;
                        }
                    } else {
                        warn!(wait_code = wait.0, "Unexpected WaitForMultipleObjects result in IPC");
                    }
                } else {
                    debug!(hresult = format_args!("{code:#x}"), "ConnectNamedPipe failed");
                }
            }
        }

        if connected {
            let mut buf = [0u8; 32];
            let mut read = 0u32;
            let _ = unsafe { ReadFile(pipe, Some(&mut buf), Some(&raw mut read), None) };
            let msg = std::str::from_utf8(&buf[..read as usize]).unwrap_or("");
            if msg.starts_with("WAKE") {
                let raw_hwnd = target_hwnd.load(Ordering::Acquire);
                if raw_hwnd != 0 {
                    let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
                    unsafe {
                        let _ = PostMessageW(Some(hwnd), wake_msg, Default::default(), Default::default());
                    }
                    info!("Processed IPC wake request from secondary instance");
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
            }
        }

        unsafe {
            let _ = CloseHandle(pipe);
        }
    }

    unsafe {
        let _ = CloseHandle(connect_event);
    }
}

/// Sends a `"WAKE\n"` message to an existing primary instance over the named pipe.
pub fn send_wake_signal(pipe_name: &str) -> bool {
    // Grant foreground rights to the primary process before waking it.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }

    let wide_pipe = to_wide_null(pipe_name);
    for attempt in 0..2 {
        let file = unsafe {
            CreateFileW(
                PCWSTR(wide_pipe.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            )
        };

        match file {
            Ok(handle) => {
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(handle, Some(b"WAKE\n"), Some(&raw mut written), None).is_ok()
                };
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return ok;
            }
            Err(_) if attempt == 0 && unsafe { GetLastError() } == ERROR_PIPE_BUSY => {
                unsafe {
                    let _ = WaitNamedPipeW(PCWSTR(wide_pipe.as_ptr()), 1000);
                }
            }
            Err(_) => return false,
        }
    }
    false
}
