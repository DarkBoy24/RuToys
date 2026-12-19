//! Single-instance enforcement via a named mutex and zero-polling named-pipe IPC wake.

use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tracing::{debug, error, info, warn};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_HANDLE_EOF,
    ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_NO_DATA, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, GENERIC_WRITE, GetLastError, HANDLE, HWND, WAIT_OBJECT_0, WAIT_TIMEOUT,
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

/// Commands a secondary process can deliver to the running primary instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpcCommand {
    /// Show/focus the launcher window.
    Wake,
    /// Open the in-process settings window (never spawns another instance).
    OpenSettings,
}

impl IpcCommand {
    pub fn payload(self) -> &'static [u8] {
        match self {
            IpcCommand::Wake => b"WAKE\n",
            IpcCommand::OpenSettings => b"SETTINGS\n",
        }
    }
}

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
    settings_msg: u32,
    listener_thread: Option<JoinHandle<()>>,
}

impl PrimaryInstance {
    /// Attempts to claim the default RuToys mutex; on conflict, wakes the existing instance.
    pub fn acquire(wake_msg: u32) -> windows::core::Result<AcquireOutcome> {
        Self::acquire_named(DEFAULT_MUTEX_NAME, DEFAULT_PIPE_NAME, wake_msg)
    }

    /// Like [`Self::acquire`] but sends a specific IPC command when another instance exists.
    pub fn acquire_with_command(
        wake_msg: u32,
        command: IpcCommand,
    ) -> windows::core::Result<AcquireOutcome> {
        Self::acquire_named_with_command(DEFAULT_MUTEX_NAME, DEFAULT_PIPE_NAME, wake_msg, command)
    }

    /// Named variant for deterministic isolated testing.
    pub fn acquire_named(
        mutex_name: &str,
        pipe_name: &str,
        wake_msg: u32,
    ) -> windows::core::Result<AcquireOutcome> {
        Self::acquire_named_with_command(mutex_name, pipe_name, wake_msg, IpcCommand::Wake)
    }

    /// Named variant with an explicit secondary command for deterministic testing.
    pub fn acquire_named_with_command(
        mutex_name: &str,
        pipe_name: &str,
        wake_msg: u32,
        command: IpcCommand,
    ) -> windows::core::Result<AcquireOutcome> {
        let wide_mutex = to_wide_null(mutex_name);
        let mutex = unsafe { CreateMutexW(None, false, PCWSTR(wide_mutex.as_ptr()))? };
        let last_err = unsafe { GetLastError() };

        if last_err == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(mutex);
            }
            let woke_primary = send_command_signal(pipe_name, command);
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
            settings_msg: 0,
            listener_thread: None,
        }))
    }

    /// Starts the event-driven overlapped named-pipe listener targeting `hwnd`.
    pub fn start_ipc_listener(&mut self, hwnd: HWND) {
        self.start_ipc_listener_with_settings(hwnd, 0);
    }

    /// Starts the listener and also routes `SETTINGS` requests to `settings_msg`.
    pub fn start_ipc_listener_with_settings(&mut self, hwnd: HWND, settings_msg: u32) {
        self.target_hwnd.store(hwnd.0 as isize, Ordering::Release);
        self.settings_msg = settings_msg;
        if self.listener_thread.is_some() {
            return;
        }

        let pipe_name = self.pipe_name.clone();
        let shutdown_event = self.shutdown_event;
        let target_hwnd = Arc::clone(&self.target_hwnd);
        let wake_msg = self.wake_msg;
        let settings_msg = self.settings_msg;

        // Synchronize startup until the first pipe instance is created so rapid immediate
        // secondary launches never observe ERROR_FILE_NOT_FOUND.
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let handle = thread::Builder::new()
            .name("rutoys-ipc".to_string())
            .spawn(move || {
                ipc_listener_loop(
                    &pipe_name,
                    shutdown_event,
                    &target_hwnd,
                    wake_msg,
                    settings_msg,
                    ready_tx,
                );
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
    if pipe.is_invalid() { None } else { Some(pipe) }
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
        // Manual-reset event must be reset before every overlapped read.
        if unsafe { ResetEvent(io_event) }.is_err() {
            return ReadOutcome::TimedOutOrAborted;
        }

        let mut overlapped = OVERLAPPED {
            hEvent: io_event,
            ..Default::default()
        };

        // For overlapped I/O, pass NULL for lpNumberOfBytesRead and obtain the count
        // from GetOverlappedResult to avoid undefined/partial byte counts.
        let read_res = unsafe {
            ReadFile(
                pipe,
                Some(&mut buf[total..]),
                None,
                Some(&raw mut overlapped),
            )
        };

        let mut io_pending = false;
        let mut more_data = false;
        match read_res {
            Ok(()) => {
                // Completed synchronously; bytes transferred are retrieved below.
            }
            Err(_) => {
                let err = unsafe { GetLastError() };
                if err == ERROR_IO_PENDING {
                    io_pending = true;
                } else if err == ERROR_MORE_DATA {
                    // Synchronous completion with more data pending (rare for byte pipes).
                    more_data = true;
                } else if err == ERROR_BROKEN_PIPE || err == ERROR_HANDLE_EOF {
                    break;
                } else {
                    return ReadOutcome::TimedOutOrAborted;
                }
            }
        }

        let mut transferred = 0u32;
        if io_pending {
            let handles = [shutdown_event, io_event];
            let wait = unsafe { WaitForMultipleObjects(&handles, false, CLIENT_READ_TIMEOUT_MS) };
            if wait == WAIT_OBJECT_0 {
                unsafe {
                    let _ = cancel_and_retire_overlapped(pipe, &raw const overlapped);
                }
                return ReadOutcome::Shutdown;
            } else if wait.0 == WAIT_OBJECT_0.0 + 1 {
                let ok = unsafe {
                    GetOverlappedResult(pipe, &raw const overlapped, &raw mut transferred, false)
                }
                .is_ok();
                if !ok {
                    let ov_err = unsafe { GetLastError() };
                    if ov_err == ERROR_MORE_DATA {
                        more_data = true;
                    } else if ov_err == ERROR_BROKEN_PIPE || ov_err == ERROR_HANDLE_EOF {
                        break;
                    } else if ov_err == ERROR_OPERATION_ABORTED {
                        return ReadOutcome::Shutdown;
                    } else {
                        unsafe {
                            let _ = cancel_and_retire_overlapped(pipe, &raw const overlapped);
                        }
                        return ReadOutcome::TimedOutOrAborted;
                    }
                }
            } else if wait == WAIT_TIMEOUT {
                let retired = unsafe { cancel_and_retire_overlapped(pipe, &raw const overlapped) };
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
        } else {
            // Synchronous completion (success or ERROR_MORE_DATA): retrieve transferred count.
            let ok = unsafe {
                GetOverlappedResult(pipe, &raw const overlapped, &raw mut transferred, false)
            }
            .is_ok();
            if !ok {
                let ov_err = unsafe { GetLastError() };
                if ov_err == ERROR_MORE_DATA {
                    more_data = true;
                } else if ov_err == ERROR_BROKEN_PIPE || ov_err == ERROR_HANDLE_EOF {
                    break;
                } else {
                    return ReadOutcome::TimedOutOrAborted;
                }
            }
        }

        if transferred == 0 && !more_data {
            break;
        }
        total += transferred as usize;

        if buf[..total].contains(&b'\n')
            || buf[..total].starts_with(b"WAKE")
            || buf[..total].starts_with(b"SETTINGS")
        {
            break;
        }

        // ERROR_MORE_DATA means there is more data; continue reading.
        let _ = more_data;
    }

    ReadOutcome::Complete(total)
}

fn ipc_listener_loop(
    pipe_name: &str,
    shutdown_event: SendHandle,
    target_hwnd: &Arc<AtomicIsize>,
    wake_msg: u32,
    settings_msg: u32,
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
        let shutdown_check =
            unsafe { WaitForMultipleObjects(&[shutdown_event.as_handle()], false, 0) };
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
                } else if win32_err == ERROR_NO_DATA {
                    // A client connected to the pre-created pipe instance and closed before
                    // ConnectNamedPipe ran. Buffered data may still be readable; discard-check
                    // via the read path rather than silently dropping the wake request.
                    connected = true;
                } else if win32_err == ERROR_IO_PENDING {
                    let handles = [shutdown_event.as_handle(), io_event];
                    let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                    if wait == WAIT_OBJECT_0 {
                        // Retire overlapped I/O before leaving scope / closing pipe.
                        let _ =
                            unsafe { cancel_and_retire_overlapped(pipe, &raw const overlapped) };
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
                        warn!(
                            wait_code = wait.0,
                            "Unexpected WaitForMultipleObjects result in IPC"
                        );
                        let _ =
                            unsafe { cancel_and_retire_overlapped(pipe, &raw const overlapped) };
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
                    let (wants_wake, wants_settings) = (
                        msg.starts_with("WAKE"),
                        msg.starts_with("SETTINGS") && settings_msg != 0,
                    );
                    if wants_wake || wants_settings {
                        let raw_hwnd = target_hwnd.load(Ordering::Acquire);
                        if raw_hwnd != 0 {
                            let out_msg = if wants_settings { settings_msg } else { wake_msg };
                            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
                            unsafe {
                                let _ = PostMessageW(
                                    Some(hwnd),
                                    out_msg,
                                    Default::default(),
                                    Default::default(),
                                );
                            }
                            if wants_settings {
                                info!("Processed IPC settings request from secondary instance");
                            } else {
                                info!("Processed IPC wake request from secondary instance");
                            }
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
    send_command_signal(pipe_name, IpcCommand::Wake)
}

/// Sends one IPC command payload to an existing primary instance.
pub fn send_command_signal(pipe_name: &str, command: IpcCommand) -> bool {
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
                let payload = command.payload();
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{CloseHandle, HWND, WAIT_OBJECT_0};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING, WriteFile,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;

    fn unique_name(prefix: &str) -> String {
        format!(
            "{}.{}.{}",
            prefix,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn unique_pipe_name() -> String {
        format!(r"\\.\pipe\{}", unique_name("rutoys_test"))
    }

    fn unique_mutex_name() -> String {
        format!(r"Local\{}", unique_name("rutoys_mutex"))
    }

    fn connect_raw_pipe(pipe_name: &str) -> HANDLE {
        let wide = to_wide_null(pipe_name);
        for _ in 0..100 {
            let file = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            };
            match file {
                Ok(h) => return h,
                Err(_) => {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_PIPE_BUSY {
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 500);
                        }
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
        panic!("failed to connect to test pipe {pipe_name}");
    }

    fn connect_raw_pipe_overlapped(pipe_name: &str) -> (HANDLE, HANDLE) {
        let wide = to_wide_null(pipe_name);
        let mut handle = None;
        for _ in 0..100 {
            let file = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED,
                    None,
                )
            };
            match file {
                Ok(h) => {
                    handle = Some(h);
                    break;
                }
                Err(_) => {
                    let err = unsafe { GetLastError() };
                    if err == ERROR_PIPE_BUSY {
                        unsafe {
                            let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 500);
                        }
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
            }
        }
        let handle = handle.expect("failed to connect overlapped test pipe");
        let event = unsafe { CreateEventW(None, true, false, None).expect("create event") };
        (handle, event)
    }

    fn start_primary(pipe_name: &str) -> PrimaryInstance {
        let mutex = unique_mutex_name();
        match PrimaryInstance::acquire_named(&mutex, pipe_name, 0x0400 + 1).unwrap() {
            AcquireOutcome::Primary(mut primary) => {
                // Dummy HWND: PostMessageW to an invalid window is harmless but exercises code path.
                primary.start_ipc_listener(HWND(std::ptr::null_mut::<c_void>()));
                thread::sleep(Duration::from_millis(30));
                primary
            }
            AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
        }
    }

    #[test]
    fn listener_starts_and_shutdown_joins_cleanly() {
        let pipe = unique_pipe_name();
        let mut primary = start_primary(&pipe);
        assert!(primary.is_listener_running());
        primary.shutdown();
        assert!(!primary.is_listener_running());
        primary.shutdown(); // idempotent
        assert!(!primary.is_listener_running());
    }

    #[test]
    fn shutdown_while_waiting_for_connection_does_not_hang() {
        let pipe = unique_pipe_name();
        let mut primary = start_primary(&pipe);
        let start = Instant::now();
        primary.shutdown();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!primary.is_listener_running());
    }

    #[test]
    fn shutdown_while_client_connected_but_incomplete_request_unblocks() {
        let pipe = unique_pipe_name();
        let mut primary = start_primary(&pipe);

        let client = connect_raw_pipe(&pipe);
        // Leave connection incomplete (no WAKE payload).
        thread::sleep(Duration::from_millis(50));

        let start = Instant::now();
        primary.shutdown();
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!primary.is_listener_running());

        unsafe {
            let _ = CloseHandle(client);
        }
    }

    #[test]
    fn one_hundred_consecutive_wake_requests_all_succeed() {
        let pipe = unique_pipe_name();
        let mut primary = start_primary(&pipe);

        for i in 0..100 {
            let ok = send_wake_signal(&pipe);
            assert!(ok, "wake request {i} failed");
        }

        thread::sleep(Duration::from_millis(50));
        assert!(primary.is_listener_running());
        primary.shutdown();
        assert!(!primary.is_listener_running());
    }

    #[test]
    fn overlapped_partial_write_then_completion_is_read() {
        // Regression: overlapped ReadFile path must not depend on lpNumberOfBytesRead.
        let pipe = unique_pipe_name();
        let mut primary = start_primary(&pipe);

        let (client, ev) = connect_raw_pipe_overlapped(&pipe);
        let payload = b"WAKE\n";
        let mut overlapped = OVERLAPPED {
            hEvent: ev,
            ..Default::default()
        };
        let mut written = 0u32;
        let write_res = unsafe {
            WriteFile(
                client,
                Some(payload),
                Some(&raw mut written),
                Some(&raw mut overlapped),
            )
        };
        if write_res.is_err() {
            let err = unsafe { GetLastError() };
            if err == ERROR_IO_PENDING {
                let wait = unsafe { WaitForSingleObject(ev, 1000) };
                assert_eq!(wait, WAIT_OBJECT_0);
                let mut transferred = 0u32;
                let ok = unsafe {
                    GetOverlappedResult(client, &raw const overlapped, &raw mut transferred, false)
                }
                .is_ok();
                assert!(ok);
                written = transferred;
            } else {
                panic!("overlapped write failed: {err:?}");
            }
        }
        assert_eq!(written as usize, payload.len());

        thread::sleep(Duration::from_millis(40));
        assert!(primary.is_listener_running());

        unsafe {
            let _ = CloseHandle(ev);
            let _ = CloseHandle(client);
        }
        primary.shutdown();
    }

    #[test]
    fn shutdown_during_pending_overlapped_connect_is_safe() {
        for _ in 0..10 {
            let pipe = unique_pipe_name();
            let mut primary = start_primary(&pipe);
            // Immediately shutdown while ConnectNamedPipe is likely pending.
            primary.shutdown();
            assert!(!primary.is_listener_running());
        }
    }

    #[test]
    fn shutdown_closes_listener_pipe_and_drop_releases_mutex() {
        let pipe = unique_pipe_name();
        let mutex = unique_mutex_name();
        let mut primary = match PrimaryInstance::acquire_named(&mutex, &pipe, 0x0400 + 1).unwrap() {
            AcquireOutcome::Primary(mut p) => {
                p.start_ipc_listener(HWND(std::ptr::null_mut::<c_void>()));
                p
            }
            AcquireOutcome::SecondaryNotified { .. } => panic!("expected primary"),
        };
        assert!(primary.is_listener_running());

        primary.shutdown();
        assert!(!primary.is_listener_running());

        // With the listener thread joined and all server pipe handles closed, no pipe
        // instance may remain connectable.
        let wide = to_wide_null(&pipe);
        let open = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };
        assert!(open.is_err(), "pipe should not exist after shutdown");
        assert_eq!(unsafe { GetLastError() }, ERROR_FILE_NOT_FOUND);

        // Dropping the guard must close the mutex so another primary can acquire it.
        drop(primary);
        let reacquired = PrimaryInstance::acquire_named(&mutex, &pipe, 0x0400 + 1).unwrap();
        assert!(matches!(reacquired, AcquireOutcome::Primary(_)));
        drop(reacquired);
    }
}
