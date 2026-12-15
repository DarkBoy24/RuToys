//! Single-instance enforcement via a named mutex and zero-polling named-pipe IPC wake.

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_WRITE, GetLastError, HANDLE, HWND,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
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
    CreateEventW, CreateMutexW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow, PostMessageW};
use windows::core::PCWSTR;

use crate::utils::to_wide_null;

pub const DEFAULT_MUTEX_NAME: &str = r"Local\RuToys.SingleInstance.Mutex";
pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\RuToys.Ipc.v1";

const CLIENT_READ_TIMEOUT_MS: u32 = 250;
const PIPE_MAX_INSTANCES: u32 = 8;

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

        let shutdown_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(err) => {
                unsafe {
                    let _ = CloseHandle(mutex);
                }
                return Err(err);
            }
        };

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

        // Synchronize startup until the first pipe instance is created so rapid immediate
        // secondary launches never observe ERROR_FILE_NOT_FOUND.
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let handle = thread::Builder::new()
            .name("rutoys-ipc".to_string())
            .spawn(move || {
                ipc_listener_loop(&pipe_name, shutdown_event, &target_hwnd, wake_msg, ready_tx);
            });

        match handle {
            Ok(h) => {
                self.listener_thread = Some(h);
                let _ = ready_rx.recv_timeout(Duration::from_millis(500));
            }
            Err(err) => error!(error = %err, "Failed to spawn IPC wake listener thread"),
        }
    }

    /// Returns `true` if the IPC listener background thread is currently active.
    pub fn is_listener_running(&self) -> bool {
        self.listener_thread
            .as_ref()
            .is_some_and(|h| !h.is_finished())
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

fn create_listening_pipe(wide_pipe: &[u16]) -> Option<HANDLE> {
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_pipe.as_ptr()),
            PIPE_ACCESS_INBOUND | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_MAX_INSTANCES,
            0,
            128,
            0,
            None,
        )
    };
    if pipe.is_invalid() {
        None
    } else {
        Some(pipe)
    }
}

/// Cancels an in-flight overlapped operation and waits for the kernel to retire `overlapped`
/// so the stack-allocated `OVERLAPPED` struct is never touched after returning.
unsafe fn cancel_and_retire_overlapped(pipe: HANDLE, overlapped: *const OVERLAPPED) -> Option<u32> {
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
        let mut transferred = 0u32;
        if GetOverlappedResult(pipe, overlapped, &raw mut transferred, true).is_ok() {
            Some(transferred)
        } else {
            None
        }
    }
}

enum ReadOutcome {
    Complete(usize),
    Shutdown,
    TimedOutOrAborted,
}

fn read_client_overlapped(
    pipe: HANDLE,
    shutdown_event: HANDLE,
    io_event: HANDLE,
    buf: &mut [u8],
) -> ReadOutcome {
    let mut total = 0usize;

    while total < buf.len() {
        if unsafe { ResetEvent(io_event) }.is_err() {
            return ReadOutcome::TimedOutOrAborted;
        }

        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };

        let mut bytes_read = 0u32;
        let res = unsafe {
            ReadFile(
                pipe,
                Some(&mut buf[total..]),
                Some(&raw mut bytes_read),
                Some(&raw mut overlapped),
            )
        };

        match res {
            Ok(()) => {
                if bytes_read == 0 {
                    break;
                }
                total += bytes_read as usize;
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_MORE_DATA {
                    total += bytes_read as usize;
                } else if err == ERROR_IO_PENDING {
                    let handles = [shutdown_event, io_event];
                    let wait = unsafe {
                        WaitForMultipleObjects(&handles, false, CLIENT_READ_TIMEOUT_MS)
                    };
                    if wait == WAIT_OBJECT_0 {
                        unsafe {
                            let _ = cancel_and_retire_overlapped(pipe, &raw const overlapped);
                        }
                        return ReadOutcome::Shutdown;
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        let mut transferred = 0u32;
                        if unsafe {
                            GetOverlappedResult(
                                pipe,
                                &raw const overlapped,
                                &raw mut transferred,
                                true,
                            )
                        }
                        .is_ok()
                        {
                            if transferred == 0 {
                                break;
                            }
                            total += transferred as usize;
                        } else {
                            let ov_err = unsafe { GetLastError() };
                            if ov_err == ERROR_MORE_DATA {
                                total += transferred as usize;
                            } else if ov_err == ERROR_BROKEN_PIPE || ov_err == ERROR_HANDLE_EOF {
                                break;
                            } else {
                                return ReadOutcome::TimedOutOrAborted;
                            }
                        }
                    } else if wait == WAIT_TIMEOUT {
                        let retired = unsafe {
                            cancel_and_retire_overlapped(pipe, &raw const overlapped)
                        };
                        if let Some(n) = retired {
                            total += n as usize;
                            break;
                        }
                        return ReadOutcome::TimedOutOrAborted;
                    } else {
                        unsafe {
                            let _ = cancel_and_retire_overlapped(pipe, &raw const overlapped);
                        }
                        return ReadOutcome::TimedOutOrAborted;
                    }
                } else if err == ERROR_BROKEN_PIPE || err == ERROR_HANDLE_EOF {
                    break;
                } else {
                    return ReadOutcome::TimedOutOrAborted;
                }
            }
        }

        if buf[..total].contains(&b'\n') || buf[..total].starts_with(b"WAKE") {
            break;
        }
    }

    ReadOutcome::Complete(total)
}

fn ipc_listener_loop(
    pipe_name: &str,
    shutdown_event: SendHandle,
    target_hwnd: &Arc<AtomicIsize>,
    wake_msg: u32,
    ready_tx: std::sync::mpsc::SyncSender<()>,
) {
    let wide_pipe = to_wide_null(pipe_name);
    let io_event = match unsafe { CreateEventW(None, true, false, None) } {
        Ok(h) => h,
        Err(err) => {
            error!(error = %err, "Failed to create IPC I/O event");
            let _ = ready_tx.send(());
            return;
        }
    };

    let mut current_pipe = create_listening_pipe(&wide_pipe);
    let _ = ready_tx.send(());

    while let Some(pipe) = current_pipe.take() {
        // Check shutdown before arming a new overlapped connect.
        let shutdown_check = unsafe { WaitForMultipleObjects(&[shutdown_event.as_handle()], false, 0) };
        if shutdown_check == WAIT_OBJECT_0 {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            break;
        }

        // Manual-reset event MUST be reset before each overlapped operation.
        if unsafe { ResetEvent(io_event) }.is_err() {
            unsafe {
                let _ = CloseHandle(pipe);
            }
            break;
        }

        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };

        let mut connected = false;
        let mut shutting_down = false;

        let connect_res = unsafe { ConnectNamedPipe(pipe, Some(&raw mut overlapped)) };
        match connect_res {
            Ok(()) => {
                connected = true;
            }
            Err(err) => {
                let win32_err = unsafe { GetLastError() };
                if win32_err == ERROR_PIPE_CONNECTED {
                    connected = true;
                } else if win32_err == ERROR_IO_PENDING {
                    let handles = [shutdown_event.as_handle(), io_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        // Retire overlapped I/O before leaving scope / closing pipe.
                        let _ = unsafe { cancel_and_retire_overlapped(pipe, &raw const overlapped) };
                        shutting_down = true;
                    } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                        let mut transferred = 0u32;
                        if unsafe {
                            GetOverlappedResult(
                                pipe,
                                &raw const overlapped,
                                &raw mut transferred,
                                true,
                            )
                        }
                        .is_ok()
                        {
                            connected = true;
                        } else if unsafe { GetLastError() } == ERROR_OPERATION_ABORTED {
                            shutting_down = true;
                        }
                    } else {
                        warn!(wait_code = wait.0, "Unexpected WaitForMultipleObjects result in IPC");
                        let _ = unsafe { cancel_and_retire_overlapped(pipe, &raw const overlapped) };
                    }
                } else {
                    debug!(
                        hresult = format_args!("{:#x}", err.code().0 as u32),
                        "ConnectNamedPipe failed"
                    );
                }
            }
        }

        if shutting_down {
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
            break;
        }

        // Pre-create the replacement pipe instance before servicing/closing the active client
        // so consecutive secondary instances never see a zero-instance gap.
        let next_pipe = create_listening_pipe(&wide_pipe);

        if connected {
            let mut buf = [0u8; 32];
            match read_client_overlapped(pipe, shutdown_event.as_handle(), io_event, &mut buf) {
                ReadOutcome::Complete(n) => {
                    let msg = std::str::from_utf8(&buf[..n]).unwrap_or("");
                    if msg.starts_with("WAKE") {
                        let raw_hwnd = target_hwnd.load(Ordering::Acquire);
                        if raw_hwnd != 0 {
                            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
                            unsafe {
                                let _ = PostMessageW(
                                    Some(hwnd),
                                    wake_msg,
                                    Default::default(),
                                    Default::default(),
                                );
                            }
                            info!("Processed IPC wake request from secondary instance");
                        }
                    }
                }
                ReadOutcome::Shutdown => {
                    shutting_down = true;
                }
                ReadOutcome::TimedOutOrAborted => {
                    debug!("Timed out or aborted incomplete IPC client connection");
                }
            }

            unsafe {
                let _ = DisconnectNamedPipe(pipe);
            }
        }

        unsafe {
            let _ = CloseHandle(pipe);
        }

        if shutting_down {
            if let Some(np) = next_pipe {
                unsafe {
                    let _ = CloseHandle(np);
                }
            }
            break;
        }

        current_pipe = next_pipe;
        if current_pipe.is_none() {
            error!(
                error = ?unsafe { GetLastError() },
                "CreateNamedPipeW failed; stopping IPC listener"
            );
            break;
        }
    }

    unsafe {
        let _ = CloseHandle(io_event);
    }
}

/// Sends a `"WAKE\n"` message to an existing primary instance over the named pipe.
pub fn send_wake_signal(pipe_name: &str) -> bool {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }

    let wide_pipe = to_wide_null(pipe_name);
    for attempt in 0..5 {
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
                let payload = b"WAKE\n";
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(handle, Some(payload), Some(&raw mut written), None).is_ok()
                } && written as usize == payload.len();
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return ok;
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if attempt < 4 && (err == ERROR_PIPE_BUSY || err == ERROR_FILE_NOT_FOUND) {
                    if err == ERROR_PIPE_BUSY {
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(wide_pipe.as_ptr()), 250);
                        }
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                } else {
                    return false;
                }
            }
        }
    }
    false
}
