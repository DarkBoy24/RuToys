//! Windows notification-area tray icon, context menu and Explorer-restart support.
//!
//! The controller is deliberately thin so the shell interactions can be swapped
//! with a fake backend in tests while the production backend uses
//! `Shell_NotifyIconW` with `NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP`.

use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
    NOTIFYICONDATAW, NOTIFY_ICON_DATA_FLAGS, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, IDI_APPLICATION, LoadIconW, MF_SEPARATOR,
    MF_STRING, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenuEx, WM_CONTEXTMENU, WM_LBUTTONUP, WM_RBUTTONUP,
};
use windows::core::PCWSTR;

use crate::utils::to_wide_null;

/// Callback message sent to the launcher window for tray mouse events.
pub const WM_APP_TRAY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 4;
/// Shell notification area icon id (stable per window).
pub const TRAY_ICON_ID: u32 = 1;
/// Registry-style message broadcast by Explorer after a taskbar restart.
pub const TASKBAR_CREATED_MESSAGE_NAME: &str = "TaskbarCreated";

/// Menu command ids used by the tray context menu.
pub const CMD_OPEN_LAUNCHER: u32 = 1001;
pub const CMD_OPEN_SETTINGS: u32 = 1002;
pub const CMD_REFRESH_APPS: u32 = 1003;
pub const CMD_REFRESH_FILES: u32 = 1004;
pub const CMD_EXIT: u32 = 1005;

/// High-level action represented by a tray menu item or click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    OpenLauncher,
    OpenSettings,
    RefreshApplications,
    RefreshFiles,
    Exit,
}

/// Static tray menu description: `(command_id, label)`. A zero id is a separator.
pub const TRAY_MENU_ITEMS: &[(u32, &str)] = &[
    (CMD_OPEN_LAUNCHER, "Open launcher"),
    (CMD_OPEN_SETTINGS, "Settings"),
    (0, ""),
    (CMD_REFRESH_APPS, "Refresh app index"),
    (CMD_REFRESH_FILES, "Refresh file index"),
    (0, ""),
    (CMD_EXIT, "Exit RuToys"),
];

/// Maps a menu command id to an action.
pub fn action_for_command_id(id: u32) -> Option<TrayAction> {
    match id {
        CMD_OPEN_LAUNCHER => Some(TrayAction::OpenLauncher),
        CMD_OPEN_SETTINGS => Some(TrayAction::OpenSettings),
        CMD_REFRESH_APPS => Some(TrayAction::RefreshApplications),
        CMD_REFRESH_FILES => Some(TrayAction::RefreshFiles),
        CMD_EXIT => Some(TrayAction::Exit),
        _ => None,
    }
}

/// Maps tray callback `lparam` mouse events to an action (left click opens launcher).
pub fn action_for_callback(lparam_isize: isize) -> Option<TrayAction> {
    let event = lparam_isize as u32;
    if event == WM_LBUTTONUP {
        Some(TrayAction::OpenLauncher)
    } else if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
        // Caller should show the context menu; encoded as OpenSettings would be wrong,
        // so return None and let the message handler invoke `show_context_menu`.
        None
    } else {
        None
    }
}

/// Returns true when a tray callback requests the context menu.
pub fn callback_wants_menu(lparam_isize: isize) -> bool {
    let event = lparam_isize as u32;
    event == WM_RBUTTONUP || event == WM_CONTEXTMENU
}

/// Minimum shell operations needed by [`TrayController`].
pub trait TrayBackend {
    fn add(&mut self, hwnd: HWND, icon_id: u32, callback_msg: u32, tooltip: &str)
    -> Result<(), String>;
    fn modify_tooltip(&mut self, hwnd: HWND, icon_id: u32, tooltip: &str) -> Result<(), String>;
    fn remove(&mut self, hwnd: HWND, icon_id: u32) -> Result<(), String>;
}

fn fill_tip(data: &mut NOTIFYICONDATAW, tooltip: &str) {
    let wide = to_wide_null(tooltip);
    let count = wide.len().min(data.szTip.len());
    // Keep room for the trailing NUL when truncating.
    let copy_len = if wide.len() > data.szTip.len() {
        data.szTip.len() - 1
    } else {
        count.saturating_sub(1)
    };
    data.szTip[..copy_len].copy_from_slice(&wide[..copy_len]);
    data.szTip[copy_len] = 0;
}

fn base_data(hwnd: HWND, icon_id: u32, callback_msg: u32) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: icon_id,
        uCallbackMessage: callback_msg,
        ..Default::default()
    }
}

/// Production backend backed by `Shell_NotifyIconW`.
pub struct Win32TrayBackend {
    icon: windows::Win32::UI::WindowsAndMessaging::HICON,
    owns_icon: bool,
}

impl Win32TrayBackend {
    pub fn new() -> Result<Self, String> {
        let icon = unsafe { LoadIconW(None, IDI_APPLICATION) }
            .map_err(|e| format!("LoadIconW failed: {e}"))?;
        // Shared system icon: do not destroy on drop.
        Ok(Self {
            icon,
            owns_icon: false,
        })
    }

    fn with_icon(&self, hwnd: HWND, icon_id: u32, callback_msg: u32, tooltip: &str) -> NOTIFYICONDATAW {
        let mut data = base_data(hwnd, icon_id, callback_msg);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.hIcon = self.icon;
        fill_tip(&mut data, tooltip);
        data
    }
}

impl Drop for Win32TrayBackend {
    fn drop(&mut self) {
        if self.owns_icon && !self.icon.0.is_null() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(self.icon);
            }
        }
    }
}

impl TrayBackend for Win32TrayBackend {
    fn add(
        &mut self,
        hwnd: HWND,
        icon_id: u32,
        callback_msg: u32,
        tooltip: &str,
    ) -> Result<(), String> {
        let data = self.with_icon(hwnd, icon_id, callback_msg, tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &raw const data) }.as_bool();
        if !ok {
            return Err("Shell_NotifyIconW(NIM_ADD) failed".to_string());
        }
        // Prefer modern notification behavior; non-fatal if the shell rejects it.
        let version_data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: icon_id,
            Anonymous: windows::Win32::UI::Shell::NOTIFYICONDATAW_0 {
                uVersion: 4,
            },
            ..Default::default()
        };
        let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &raw const version_data) };
        Ok(())
    }

    fn modify_tooltip(&mut self, hwnd: HWND, icon_id: u32, tooltip: &str) -> Result<(), String> {
        let mut data = base_data(hwnd, icon_id, WM_APP_TRAY);
        data.uFlags = NIF_TIP | NIF_SHOWTIP;
        fill_tip(&mut data, tooltip);
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const data) }.as_bool();
        if ok {
            Ok(())
        } else {
            Err("Shell_NotifyIconW(NIM_MODIFY) failed".to_string())
        }
    }

    fn remove(&mut self, hwnd: HWND, icon_id: u32) -> Result<(), String> {
        let data = base_data(hwnd, icon_id, WM_APP_TRAY);
        let ok = unsafe { Shell_NotifyIconW(NIM_DELETE, &raw const data) }.as_bool();
        if ok {
            Ok(())
        } else {
            Err("Shell_NotifyIconW(NIM_DELETE) failed".to_string())
        }
    }
}

/// Owns one tray icon registration and guarantees idempotent add/remove.
pub struct TrayController<B: TrayBackend> {
    hwnd: HWND,
    icon_id: u32,
    callback_msg: u32,
    tooltip: String,
    backend: B,
    registered: bool,
    taskbar_created_msg: u32,
}

impl TrayController<Win32TrayBackend> {
    /// Creates the production tray controller for `hwnd`.
    pub fn new_win32(hwnd: HWND, tooltip: &str) -> Result<Self, String> {
        let backend = Win32TrayBackend::new()?;
        Ok(Self::new(hwnd, backend, tooltip))
    }

    /// Shows the native context menu at the cursor. Returns the selected action.
    pub fn show_context_menu(&self) -> Option<TrayAction> {
        show_context_menu_for(self.hwnd)
    }
}

/// Shows the tray context menu owned by `hwnd` and maps the selection to an action.
pub fn show_context_menu_for(hwnd: HWND) -> Option<TrayAction> {
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    for (id, label) in TRAY_MENU_ITEMS {
        if *id == 0 {
            unsafe {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
        } else {
            let wide = to_wide_null(label);
            unsafe {
                let _ = AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(wide.as_ptr()));
            }
        }
    }
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&raw mut pt) };
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    let flags = TPM_RETURNCMD.0 | TPM_NONOTIFY.0 | TPM_RIGHTBUTTON.0 | TPM_BOTTOMALIGN.0;
    let selected = unsafe { TrackPopupMenuEx(menu, flags, pt.x, pt.y, hwnd, None) };
    unsafe {
        let _ = DestroyMenu(menu);
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(hwnd),
            windows::Win32::UI::WindowsAndMessaging::WM_NULL,
            Default::default(),
            Default::default(),
        );
    }
    action_for_command_id(selected.0 as u32)
}

impl<B: TrayBackend> TrayController<B> {
    pub fn new(hwnd: HWND, backend: B, tooltip: &str) -> Self {
        let taskbar_created_msg = unsafe {
            let name = to_wide_null(TASKBAR_CREATED_MESSAGE_NAME);
            windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(PCWSTR(name.as_ptr()))
        };
        Self {
            hwnd,
            icon_id: TRAY_ICON_ID,
            callback_msg: WM_APP_TRAY,
            tooltip: tooltip.to_string(),
            backend,
            registered: false,
            taskbar_created_msg,
        }
    }

    /// Adds the icon once. Calling again while registered is a no-op (no duplicates).
    pub fn ensure_registered(&mut self) -> Result<(), String> {
        if self.registered {
            return Ok(());
        }
        self.backend
            .add(self.hwnd, self.icon_id, self.callback_msg, &self.tooltip)?;
        self.registered = true;
        info!(icon_id = self.icon_id, "Tray icon registered");
        Ok(())
    }

    /// Updates the hover tooltip, adding the icon first if needed.
    pub fn set_tooltip(&mut self, tooltip: &str) -> Result<(), String> {
        self.tooltip = tooltip.to_string();
        if !self.registered {
            return self.ensure_registered();
        }
        self.backend
            .modify_tooltip(self.hwnd, self.icon_id, &self.tooltip)
    }

    pub fn tooltip(&self) -> &str {
        &self.tooltip
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Returns true when `msg` is the `TaskbarCreated` broadcast.
    pub fn is_taskbar_created(&self, msg: u32) -> bool {
        self.taskbar_created_msg != 0 && msg == self.taskbar_created_msg
    }

    /// Re-adds the icon after Explorer restarts (the shell forgets all icons).
    pub fn handle_taskbar_created(&mut self) -> Result<(), String> {
        self.registered = false;
        self.ensure_registered()
    }

    /// Removes the icon if registered. Safe to call repeatedly.
    pub fn shutdown(&mut self) {
        if self.registered {
            if let Err(err) = self.backend.remove(self.hwnd, self.icon_id) {
                warn!(error = %err, "Failed to remove tray icon");
            }
            self.registered = false;
        }
    }
}

impl<B: TrayBackend> Drop for TrayController<B> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Diagnostic helper: all menu labels in display order (excluding separators).
pub fn menu_labels() -> Vec<&'static str> {
    TRAY_MENU_ITEMS
        .iter()
        .filter(|(id, _)| *id != 0)
        .map(|(_, label)| *label)
        .collect()
}

#[allow(dead_code)]
fn _assert_flags(_: NOTIFY_ICON_DATA_FLAGS) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeBackend {
        adds: usize,
        removes: usize,
        modifies: usize,
        last_tooltip: String,
        fail_add: bool,
    }

    impl TrayBackend for FakeBackend {
        fn add(
            &mut self,
            _hwnd: HWND,
            _icon_id: u32,
            _callback_msg: u32,
            tooltip: &str,
        ) -> Result<(), String> {
            if self.fail_add {
                return Err("simulated add failure".to_string());
            }
            self.adds += 1;
            self.last_tooltip = tooltip.to_string();
            Ok(())
        }
        fn modify_tooltip(&mut self, _hwnd: HWND, _icon_id: u32, tooltip: &str) -> Result<(), String> {
            self.modifies += 1;
            self.last_tooltip = tooltip.to_string();
            Ok(())
        }
        fn remove(&mut self, _hwnd: HWND, _icon_id: u32) -> Result<(), String> {
            self.removes += 1;
            Ok(())
        }
    }

    #[test]
    fn menu_contains_required_entries_in_order() {
        assert_eq!(
            menu_labels(),
            vec![
                "Open launcher",
                "Settings",
                "Refresh app index",
                "Refresh file index",
                "Exit RuToys"
            ]
        );
        assert_eq!(action_for_command_id(CMD_OPEN_LAUNCHER), Some(TrayAction::OpenLauncher));
        assert_eq!(action_for_command_id(CMD_OPEN_SETTINGS), Some(TrayAction::OpenSettings));
        assert_eq!(
            action_for_command_id(CMD_REFRESH_APPS),
            Some(TrayAction::RefreshApplications)
        );
        assert_eq!(
            action_for_command_id(CMD_REFRESH_FILES),
            Some(TrayAction::RefreshFiles)
        );
        assert_eq!(action_for_command_id(CMD_EXIT), Some(TrayAction::Exit));
        assert_eq!(action_for_command_id(9999), None);
    }

    #[test]
    fn duplicate_init_is_prevented_and_shutdown_is_idempotent() {
        let hwnd = HWND(std::ptr::null_mut());
        let mut tray = TrayController::new(hwnd, FakeBackend::default(), "RuToys");
        tray.ensure_registered().unwrap();
        tray.ensure_registered().unwrap();
        assert!(tray.is_registered());
        assert_eq!(tray.backend.adds, 1);

        tray.shutdown();
        tray.shutdown();
        assert!(!tray.is_registered());
        assert_eq!(tray.backend.removes, 1);
    }

    #[test]
    fn taskbar_restart_re_registers_icon() {
        let hwnd = HWND(std::ptr::null_mut());
        let mut tray = TrayController::new(hwnd, FakeBackend::default(), "RuToys");
        tray.ensure_registered().unwrap();
        tray.handle_taskbar_created().unwrap();
        assert!(tray.is_registered());
        assert_eq!(tray.backend.adds, 2);
        // TaskbarCreated is a registered window message (non-zero in a real session).
        let msg = tray.taskbar_created_msg;
        if msg != 0 {
            assert!(tray.is_taskbar_created(msg));
        }
        assert!(!tray.is_taskbar_created(WM_APP_TRAY));
        tray.shutdown();
        assert_eq!(tray.backend.removes, 1);
    }

    #[test]
    fn failed_add_leaves_icon_unregistered_for_retry() {
        let hwnd = HWND(std::ptr::null_mut());
        let backend = FakeBackend {
            fail_add: true,
            ..Default::default()
        };
        let mut tray = TrayController::new(hwnd, backend, "RuToys");
        assert!(tray.ensure_registered().is_err());
        assert!(!tray.is_registered());
        tray.backend.fail_add = false;
        tray.ensure_registered().unwrap();
        assert!(tray.is_registered());
        assert_eq!(tray.backend.adds, 1);
    }

    #[test]
    fn tooltip_updates_both_registered_and_unregistered_paths() {
        let hwnd = HWND(std::ptr::null_mut());
        let mut tray = TrayController::new(hwnd, FakeBackend::default(), "RuToys");
        tray.set_tooltip("RuToys ready").unwrap();
        assert_eq!(tray.backend.adds, 1);
        assert_eq!(tray.backend.last_tooltip, "RuToys ready");
        tray.set_tooltip("RuToys indexing").unwrap();
        assert_eq!(tray.backend.modifies, 1);
        assert_eq!(tray.backend.last_tooltip, "RuToys indexing");
    }
}
