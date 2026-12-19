//! Native Win32 settings window: lazy creation, Per-Monitor DPI v2, resizing,
//! scrolling, keyboard/mouse navigation and clean destroy without quitting the app.

use std::cell::RefCell;
use std::rc::Rc;

use tracing::{info, warn};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IsWindow,
    IsZoomed, LoadCursorW, MINMAXINFO, PostMessageW, RegisterClassExW, SW_SHOW, SW_SHOWMAXIMIZED,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, UnregisterClassW,
    WM_CHAR, WM_CLOSE, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_SETFOCUS, WM_SIZE,
    WNDCLASSEXW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, SWP_NOACTIVATE, SWP_NOZORDER,
};
use windows::core::PCWSTR;

use crate::settings::Settings;
use crate::system::monitor::{
    active_monitor_metrics, compute_placement, dip_to_px, px_to_dip, window_dpi,
};
use crate::utils::{is_windows_dark_mode, to_wide_null};

use super::model::{ControlKind, SettingsHost, SettingsSection, SettingsUiModel};
use super::renderer::{
    FOOTER_HEIGHT_DIP, HEADER_HEIGHT_DIP, MIN_WINDOW_HEIGHT_DIP, MIN_WINDOW_WIDTH_DIP,
    SettingsHit, SettingsRenderer, hit_test,
};

const CLASS_NAME: &str = "RuToys.SettingsWindow";
const DEFAULT_WIDTH_DIP: u32 = 900;
const DEFAULT_HEIGHT_DIP: u32 = 660;

struct SettingsWindowState {
    model: SettingsUiModel,
    host: Box<dyn SettingsHost>,
    renderer: Option<SettingsRenderer>,
    current_dpi: u32,
    dark: bool,
    ncdestroy_reclaimed: bool,
}

/// Owns the native settings window. The window is created lazily by the app
/// controller and may be destroyed/recreated without exiting the process.
pub struct SettingsWindow {
    hwnd: HWND,
    class_name_wide: Vec<u16>,
    hinstance: HINSTANCE,
    state: Rc<RefCell<SettingsWindowState>>,
}

impl SettingsWindow {
    /// Creates and shows the settings window centered on the active monitor.
    pub fn create(settings: Settings, host: Box<dyn SettingsHost>) -> windows::core::Result<Self> {
        let hmodule = unsafe { GetModuleHandleW(None)? };
        let hinstance = HINSTANCE(hmodule.0);
        let class_name_wide = to_wide_null(CLASS_NAME);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
            lpszClassName: PCWSTR(class_name_wide.as_ptr()),
            ..Default::default()
        };
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            return Err(windows::core::Error::from_thread());
        }

        let dark = match settings.theme {
            crate::settings::ThemeMode::Dark => true,
            crate::settings::ThemeMode::Light => false,
            crate::settings::ThemeMode::System => is_windows_dark_mode(),
        };
        let model = SettingsUiModel::new(settings);
        let state = Rc::new(RefCell::new(SettingsWindowState {
            model,
            host,
            renderer: None,
            current_dpi: 96,
            dark,
            ncdestroy_reclaimed: false,
        }));

        let metrics = active_monitor_metrics();
        let placement = compute_placement(metrics, DEFAULT_WIDTH_DIP, DEFAULT_HEIGHT_DIP);
        let raw_state = Rc::into_raw(Rc::clone(&state));
        let title_wide = to_wide_null("RuToys Settings");
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                PCWSTR(class_name_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                None,
                None,
                Some(hinstance),
                Some(raw_state.cast()),
            )
        } {
            Ok(hwnd) => hwnd,
            Err(err) => {
                if !state.borrow().ncdestroy_reclaimed {
                    unsafe {
                        drop(Rc::from_raw(raw_state));
                    }
                }
                unsafe {
                    let _ = UnregisterClassW(PCWSTR(class_name_wide.as_ptr()), Some(hinstance));
                }
                return Err(err);
            }
        };

        let dpi = window_dpi(hwnd);
        {
            let mut st = state.borrow_mut();
            st.current_dpi = dpi;
            let client_height = client_height_dip(hwnd, dpi);
            st.model
                .set_viewport_height_dip(client_height - HEADER_HEIGHT_DIP - FOOTER_HEIGHT_DIP);
        }

        let window = Self {
            hwnd,
            class_name_wide,
            hinstance,
            state,
        };
        window.show_and_focus();
        info!("Settings window created");
        Ok(window)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    /// True while the underlying Win32 window exists (closing destroys it only).
    pub fn is_open(&self) -> bool {
        unsafe { IsWindow(Some(self.hwnd)).as_bool() }
    }

    /// Brings an existing settings window to the foreground.
    pub fn show_and_focus(&self) {
        if !self.is_open() {
            return;
        }
        unsafe {
            if IsZoomed(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_SHOWMAXIMIZED);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Diagnostic/test helper: current model access without exposing ownership.
    pub fn with_model<R>(&self, f: impl FnOnce(&SettingsUiModel) -> R) -> R {
        let st = self.state.borrow();
        f(&st.model)
    }

    /// Diagnostic/test helper: apply the current draft through the configured host.
    pub fn apply_current(&self) -> Result<(), String> {
        let result = apply_with_host(&self.state);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        result
    }

    /// Diagnostic helper: current DPI tracked by the window.
    pub fn current_dpi(&self) -> u32 {
        self.state.borrow().current_dpi
    }

    /// Diagnostic helper: live Rc reference count for leak checks.
    pub fn state_ref_count(&self) -> usize {
        Rc::strong_count(&self.state)
    }

    pub fn is_renderer_initialized(&self) -> bool {
        self.state.borrow().renderer.is_some()
    }

    /// Diagnostic/test helper: model section currently shown.
    pub fn current_section(&self) -> SettingsSection {
        self.state.borrow().model.section()
    }

    /// Test helper: select a section without synthesizing input.
    #[doc(hidden)]
    pub fn select_section_for_test(&self, section: SettingsSection) {
        self.state.borrow_mut().model.select_section(section);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Test helper: toggle a field without synthesizing input.
    #[doc(hidden)]
    pub fn toggle_field_for_test(&self, field: super::model::SettingField) {
        self.state.borrow_mut().model.toggle_field(field);
    }

    /// Test helper: set a text field without synthesizing input.
    #[doc(hidden)]
    pub fn set_text_for_test(&self, field: super::model::SettingField, value: &str) {
        self.state.borrow_mut().model.set_text(field, value);
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        let reclaimed = self.state.borrow().ncdestroy_reclaimed;
        unsafe {
            if !reclaimed && !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
            let _ = UnregisterClassW(PCWSTR(self.class_name_wide.as_ptr()), Some(self.hinstance));
        }
    }
}

fn client_height_dip(hwnd: HWND, dpi: u32) -> f32 {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
    }
    px_to_dip(rect.bottom - rect.top, dpi)
}

fn client_size_dip(hwnd: HWND, dpi: u32) -> (f32, f32) {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &raw mut rect);
    }
    (
        px_to_dip(rect.right - rect.left, dpi),
        px_to_dip(rect.bottom - rect.top, dpi),
    )
}

fn theme_is_dark(theme: crate::settings::ThemeMode) -> bool {
    match theme {
        crate::settings::ThemeMode::Dark => true,
        crate::settings::ThemeMode::Light => false,
        crate::settings::ThemeMode::System => is_windows_dark_mode(),
    }
}

fn apply_with_host(state: &RefCell<SettingsWindowState>) -> Result<(), String> {
    let mut st = state.borrow_mut();
    let SettingsWindowState {
        model, host, dark, ..
    } = &mut *st;
    let result = model.apply(host.as_mut());
    if result.is_ok() {
        *dark = theme_is_dark(model.committed().theme);
    }
    result
}

fn is_key_down(vk: u16) -> bool {
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn lparam_to_dip(lparam: LPARAM, dpi: u32) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as i32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (px_to_dip(x_px, dpi), px_to_dip(y_px, dpi))
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let create_struct = lparam.0 as *const CREATESTRUCTW;
        if !create_struct.is_null() {
            let ptr = unsafe { (*create_struct).lpCreateParams } as isize;
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<SettingsWindowState>;
    if raw_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state: &RefCell<SettingsWindowState> = unsafe { &*raw_ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),

        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut client);
            }
            {
                let mut st = state.borrow_mut();
                let dpi = window_dpi(hwnd);
                st.current_dpi = dpi;
                if st.renderer.is_none() {
                    match SettingsRenderer::new(dpi) {
                        Ok(r) => st.renderer = Some(r),
                        Err(err) => warn!(error = %err, "Failed to initialize settings renderer"),
                    }
                }
                let diagnostics = st.host.diagnostics();
                st.model.refresh_diagnostics(diagnostics);
                let dark = st.dark;
                let SettingsWindowState { model, renderer, .. } = &mut *st;
                if let Some(renderer) = renderer.as_mut() {
                    if let Err(err) = renderer.paint(hdc, client, dpi, model, dark) {
                        warn!(error = %err, "Settings Direct2D paint failed");
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &raw const ps);
            }
            LRESULT(0)
        }

        WM_GETMINMAXINFO => {
            let info = lparam.0 as *mut MINMAXINFO;
            if !info.is_null() {
                let dpi = window_dpi(hwnd);
                unsafe {
                    (*info).ptMinTrackSize.x = dip_to_px(MIN_WINDOW_WIDTH_DIP as u32, dpi);
                    (*info).ptMinTrackSize.y = dip_to_px(MIN_WINDOW_HEIGHT_DIP as u32, dpi);
                }
            }
            LRESULT(0)
        }

        WM_SIZE => {
            let dpi = window_dpi(hwnd);
            let (_, height_dip) = client_size_dip(hwnd, dpi);
            state
                .borrow_mut()
                .model
                .set_viewport_height_dip((height_dip - HEADER_HEIGHT_DIP - FOOTER_HEIGHT_DIP).max(120.0));
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                unsafe {
                    let r = &*suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            {
                let mut st = state.borrow_mut();
                st.current_dpi = new_dpi;
                if let Some(renderer) = st.renderer.as_ref() {
                    renderer.set_dpi(new_dpi);
                }
                let (_, height_dip) = client_size_dip(hwnd, new_dpi);
                st.model.set_viewport_height_dip(
                    (height_dip - HEADER_HEIGHT_DIP - FOOTER_HEIGHT_DIP).max(120.0),
                );
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_MOUSEWHEEL => {
            let delta = (((wparam.0 >> 16) & 0xFFFF) as i16) as i32;
            state.borrow_mut().model.scroll_by(-(delta as f32 / 120.0) * 64.0);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            let dpi = window_dpi(hwnd);
            let (x, y) = lparam_to_dip(lparam, dpi);
            let (width, height) = client_size_dip(hwnd, dpi);
            let hit = {
                let st = state.borrow();
                hit_test(&st.model, width, height, x, y)
            };
            match hit {
                SettingsHit::Section(section) => {
                    state.borrow_mut().model.select_section(section);
                }
                SettingsHit::Control(index) => {
                    let mut st = state.borrow_mut();
                    st.model.set_focus(index);
                    let control = st.model.focused_control();
                    if let Some(control) = control {
                        match control.kind {
                            ControlKind::Toggle(field) => st.model.toggle_field(field),
                            ControlKind::Cycle(field) => st.model.cycle_field(field, true),
                            ControlKind::Text(_) | ControlKind::Number(_) => {}
                            ControlKind::Button(_) => {
                                let SettingsWindowState { model, host, .. } = &mut *st;
                                model.activate_focused(host.as_mut());
                            }
                            ControlKind::Info(_, _) => {}
                        }
                    }
                }
                SettingsHit::Apply => {
                    let _ = apply_with_host(state);
                }
                SettingsHit::Revert => {
                    state.borrow_mut().model.revert();
                }
                SettingsHit::None => {}
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_SETFOCUS => {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = is_key_down(VK_CONTROL.0);
            let shift = is_key_down(VK_SHIFT.0);

            if vk == VK_ESCAPE.0 {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            if vk == VK_TAB.0 {
                if ctrl {
                    let mut st = state.borrow_mut();
                    if shift {
                        st.model.previous_section();
                    } else {
                        st.model.next_section();
                    }
                } else {
                    let mut st = state.borrow_mut();
                    if shift {
                        st.model.focus_previous();
                    } else {
                        st.model.focus_next();
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_PRIOR.0 || vk == VK_NEXT.0 {
                let mut st = state.borrow_mut();
                if vk == VK_PRIOR.0 {
                    st.model.previous_section();
                } else {
                    st.model.next_section();
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_DOWN.0 || vk == VK_UP.0 {
                let mut st = state.borrow_mut();
                if vk == VK_DOWN.0 {
                    st.model.focus_next();
                } else {
                    st.model.focus_previous();
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_RETURN.0 {
                let st = state.borrow();
                let focused_field = st.model.focused_control().and_then(|c| c.field());
                drop(st);
                if ctrl || focused_field.is_none() {
                    let _ = apply_with_host(state);
                } else {
                    let mut st = state.borrow_mut();
                    let SettingsWindowState { model, host, .. } = &mut *st;
                    model.activate_focused(host.as_mut());
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_SPACE.0 {
                let mut st = state.borrow_mut();
                let focused = st.model.focused_control();
                if let Some(control) = focused {
                    match control.kind {
                        ControlKind::Toggle(field) => st.model.toggle_field(field),
                        ControlKind::Cycle(field) => st.model.cycle_field(field, true),
                        ControlKind::Button(_) => {
                            let SettingsWindowState { model, host, .. } = &mut *st;
                            model.activate_focused(host.as_mut());
                        }
                        _ => {}
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_LEFT.0 || vk == VK_RIGHT.0 {
                let mut st = state.borrow_mut();
                if let Some(control) = st.model.focused_control() {
                    match control.kind {
                        ControlKind::Cycle(field) => {
                            st.model.cycle_field(field, vk == VK_RIGHT.0);
                        }
                        ControlKind::Number(field) => {
                            let delta = if vk == VK_RIGHT.0 { 1 } else { -1 };
                            st.model.adjust_number(field, delta);
                        }
                        ControlKind::Text(_) => {}
                        _ => {}
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            if vk == VK_BACK.0 {
                let mut st = state.borrow_mut();
                if let Some(field) = st.model.focused_control().and_then(|c| c.field()) {
                    if matches!(
                        st.model.focused_control().map(|c| c.kind),
                        Some(ControlKind::Text(_)) | Some(ControlKind::Number(_))
                    ) {
                        st.model.backspace(field);
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            LRESULT(0)
        }

        WM_CHAR => {
            let code_unit = (wparam.0 & 0xFFFF) as u16;
            if code_unit >= 0x20 && code_unit != 0x7F {
                let ch = char::from_u32(code_unit as u32).unwrap_or('\0');
                let mut st = state.borrow_mut();
                if let Some(control) = st.model.focused_control() {
                    match control.kind {
                        ControlKind::Text(field) => {
                            if ch != '\0' && ch != '\r' && ch != '\n' && ch != '\t' {
                                st.model.text_input(field, ch);
                            }
                        }
                        ControlKind::Number(field) if ch.is_ascii_digit() => {
                            st.model.text_input(field, ch);
                        }
                        _ => {}
                    }
                }
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }

        WM_CLOSE => {
            // Destroy only the settings window. The launcher keeps running.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }

        WM_NCDESTROY => {
            state.borrow_mut().ncdestroy_reclaimed = true;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(raw_ptr));
            }
            LRESULT(0)
        }

        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Posts a close request to the settings window (used by app/tray teardown).
pub fn request_close(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Converts a window-local DIP point to client coordinates (test helper).
pub fn client_point_from_dip(x_dip: f32, y_dip: f32, dpi: u32) -> POINT {
    POINT {
        x: dip_to_px(x_dip.round().max(0.0) as u32, dpi),
        y: dip_to_px(y_dip.round().max(0.0) as u32, dpi),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use std::sync::Mutex;

    // The settings window registers a process-wide class name.
    static UI_LOCK: Mutex<()> = Mutex::new(());

    struct NullHost;
    impl SettingsHost for NullHost {
        fn apply_and_save(&mut self, _candidate: &Settings) -> Result<(), String> {
            Ok(())
        }
        fn refresh_applications(&mut self) {}
        fn refresh_files(&mut self) -> bool {
            true
        }
        fn diagnostics(&self) -> super::super::model::DiagnosticsSnapshot {
            super::super::model::DiagnosticsSnapshot::default_for(&Settings::default())
        }
        fn open_settings_file(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn open_log_folder(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn copy_to_clipboard(&mut self, _text: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn creates_shows_and_destroys_without_posting_quit() {
        let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = SettingsWindow::create(Settings::default(), Box::new(NullHost)).unwrap();
        assert!(window.is_open());
        assert_eq!(window.state_ref_count(), 2);
        let hwnd = window.hwnd();
        assert!(window.current_dpi() >= 96);

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert!(!window.is_open());
        // Drain the queue and verify no WM_QUIT was posted by settings teardown.
        use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_QUIT};
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            assert_ne!(msg.message, WM_QUIT);
        }
    }

    #[test]
    fn closing_settings_does_not_destroy_launcher_like_quit_path() {
        let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = SettingsWindow::create(Settings::default(), Box::new(NullHost)).unwrap();
        let hwnd = window.hwnd();
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        // Dispatch pending close message synchronously.
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, WM_QUIT,
        };
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&raw mut msg, Some(hwnd), 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = DispatchMessageW(&raw const msg);
            }
        }
        assert!(!window.is_open());
        assert!(!unsafe { PeekMessageW(&raw mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool());
    }

    #[test]
    fn model_apply_from_window_uses_host() {
        let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = SettingsWindow::create(Settings::default(), Box::new(NullHost)).unwrap();
        window.toggle_field_for_test(super::super::model::SettingField::StartWithWindows);
        assert!(window.with_model(|m| m.is_dirty()));
        window.apply_current().expect("apply");
        assert!(!window.with_model(|m| m.is_dirty()));
        assert!(window.with_model(|m| m.committed().start_with_windows));
    }

    #[test]
    fn sections_can_be_switched_and_minimum_size_is_reported() {
        let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let window = SettingsWindow::create(Settings::default(), Box::new(NullHost)).unwrap();
        window.select_section_for_test(SettingsSection::About);
        assert_eq!(window.current_section(), SettingsSection::About);
        const { assert!(MIN_WINDOW_WIDTH_DIP >= 700.0) };
        const { assert!(MIN_WINDOW_HEIGHT_DIP >= 480.0) };
    }
}
