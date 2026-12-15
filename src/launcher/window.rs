//! Native Win32 floating launcher window with DWM Acrylic/Mica backdrop and Per-Monitor DPI v2.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_SYSTEMBACKDROP_TYPE, DWM_WINDOW_CORNER_PREFERENCE, DWMSBT_MAINWINDOW, DWMSBT_NONE,
    DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_V, VK_X, VK_A,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, KillTimer, LoadCursorW,
    PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UnregisterClassW,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCHITTEST, WM_PAINT,
    WM_SETFOCUS, WM_TIMER, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::launcher::hotkey::LAUNCHER_HOTKEY_ID;
use crate::launcher::input::{InputOutcome, SearchInput};
use crate::launcher::renderer::{
    HitZone, LauncherRenderer, TOTAL_LAUNCHER_HEIGHT_DIP, ThemePalette,
};
use crate::settings::{BackdropMode, Settings, ThemeMode};
use crate::system::monitor::{active_monitor_metrics, compute_placement, metrics_for_monitor};
use crate::utils::{
    copy_text_to_clipboard, current_memory_stats, is_windows_dark_mode, read_text_from_clipboard,
    to_wide_null, trim_working_set,
};

pub const WM_APP_WAKE: u32 = WM_APP + 1;
const CARET_TIMER_ID: usize = 1;
const CARET_BLINK_MS: u32 = 530;
const CLASS_NAME: &str = "RuToys.LauncherWindow";

struct WindowState {
    settings: Settings,
    renderer: Option<LauncherRenderer>,
    input: SearchInput,
    visible: bool,
    caret_visible: bool,
    clear_hovered: bool,
    current_dpi: u32,
    dwm_backdrop_supported: bool,
}

/// Owns the hidden-by-default floating Win32 launcher window and its Direct2D renderer.
pub struct LauncherWindow {
    hwnd: HWND,
    class_name_wide: Vec<u16>,
    hinstance: HINSTANCE,
    state: Rc<RefCell<WindowState>>,
}

impl LauncherWindow {
    pub fn create(settings: Settings) -> windows::core::Result<Self> {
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

        let initial_metrics = active_monitor_metrics();
        let placement = compute_placement(
            initial_metrics,
            settings.launcher_width_dip,
            TOTAL_LAUNCHER_HEIGHT_DIP,
        );

        let state = Rc::new(RefCell::new(WindowState {
            settings,
            renderer: None,
            input: SearchInput::new(),
            visible: false,
            caret_visible: true,
            clear_hovered: false,
            current_dpi: placement.dpi,
            dwm_backdrop_supported: false,
        }));

        let raw_state = Rc::into_raw(Rc::clone(&state));
        let title_wide = to_wide_null("RuToys");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class_name_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                None,
                None,
                Some(hinstance),
                Some(raw_state.cast()),
            )?
        };

        // Initialize DWM attributes (rounded corners, theme, Acrylic/Mica) if supported.
        let dwm_supported = {
            let st = state.borrow();
            configure_dwm_attributes(hwnd, &st.settings)
        };
        state.borrow_mut().dwm_backdrop_supported = dwm_supported;

        Ok(Self {
            hwnd,
            class_name_wide,
            hinstance,
            state,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_visible(&self) -> bool {
        self.state.borrow().visible
    }

    /// Shows and focuses the launcher centered on the active monitor.
    pub fn show(&self) {
        let start = Instant::now();
        let metrics = active_monitor_metrics();
        let (width_dip, dark_mode) = {
            let mut st = self.state.borrow_mut();
            st.current_dpi = metrics.dpi;
            st.caret_visible = true;
            st.visible = true;
            let dark = resolve_dark_mode(&st.settings);
            (st.settings.launcher_width_dip, dark)
        };

        apply_dwm_dark_mode(self.hwnd, dark_mode);

        let placement = compute_placement(metrics, width_dip, TOTAL_LAUNCHER_HEIGHT_DIP);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            SetTimer(Some(self.hwnd), CARET_TIMER_ID, CARET_BLINK_MS, None);
        }

        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        info!(
            appearance_ms = format_args!("{elapsed_ms:.2}"),
            dpi = placement.dpi,
            x = placement.x,
            y = placement.y,
            "Launcher shown"
        );
    }

    /// Hides the launcher, stops idle timers, and optionally trims working set.
    pub fn hide(&self) {
        hide_hwnd(self.hwnd, &self.state);
    }

    pub fn toggle(&self) {
        if self.is_visible() {
            self.hide();
        } else {
            self.show();
        }
    }
}

impl Drop for LauncherWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), CARET_TIMER_ID);
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
            let _ = UnregisterClassW(
                PCWSTR(self.class_name_wide.as_ptr()),
                Some(self.hinstance),
            );
        }
    }
}

fn hide_hwnd(hwnd: HWND, state: &Rc<RefCell<WindowState>>) {
    let should_trim = {
        let mut st = state.borrow_mut();
        if !st.visible {
            return;
        }
        st.visible = false;
        st.clear_hovered = false;
        if st.settings.clear_on_hide {
            st.input.clear();
        }
        st.settings.trim_memory_on_hide
    };

    unsafe {
        let _ = KillTimer(Some(hwnd), CARET_TIMER_ID);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }

    if should_trim {
        trim_working_set();
    }

    if let Some(mem) = current_memory_stats() {
        debug!(
            working_set_mb = format_args!("{:.2}", mem.working_set_bytes as f64 / (1024.0 * 1024.0)),
            private_mb = format_args!("{:.2}", mem.private_bytes as f64 / (1024.0 * 1024.0)),
            "Launcher hidden"
        );
    }
}

fn resolve_dark_mode(settings: &Settings) -> bool {
    match settings.theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => is_windows_dark_mode(),
    }
}

fn apply_dwm_dark_mode(hwnd: HWND, dark: bool) {
    let val: i32 = i32::from(dark);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const val).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

fn configure_dwm_attributes(hwnd: HWND, settings: &Settings) -> bool {
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };
    unsafe {
        let _ = DwmExtendFrameIntoClientArea(hwnd, &raw const margins);
    }

    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }

    apply_dwm_dark_mode(hwnd, resolve_dark_mode(settings));

    let backdrop: DWM_SYSTEMBACKDROP_TYPE = match settings.backdrop {
        BackdropMode::Acrylic => DWMSBT_TRANSIENTWINDOW,
        BackdropMode::Mica => DWMSBT_MAINWINDOW,
        BackdropMode::Solid => DWMSBT_NONE,
    };
    let res = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const backdrop).cast(),
            std::mem::size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32,
        )
    };
    if res.is_err() {
        debug!("DWM system backdrop unsupported on this OS build; using themed surface");
        false
    } else {
        settings.backdrop != BackdropMode::Solid
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_NCCREATE {
        let create_struct = lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
        if !create_struct.is_null() {
            let ptr = unsafe { (*create_struct).lpCreateParams } as isize;
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr) };
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let raw_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<WindowState>;
    if raw_ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    // Borrow a non-owning reference for the duration of this message; ownership is reclaimed on WM_NCDESTROY.
    let state: &RefCell<WindowState> = unsafe { &*raw_ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),

        WM_NCHITTEST => LRESULT(windows::Win32::UI::WindowsAndMessaging::HTCLIENT as isize),

        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
            let mut client = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &raw mut client);
            }
            {
                let mut st = state.borrow_mut();
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                st.current_dpi = dpi;
                let dark = resolve_dark_mode(&st.settings);
                let palette =
                    ThemePalette::resolve(dark, st.settings.backdrop, st.dwm_backdrop_supported);
                let caret_visible = st.caret_visible;
                let clear_hovered = st.clear_hovered;
                let hotkey = st.settings.hotkey.clone();
                let input_snapshot = st.input.clone();
                let renderer_ok = if st.renderer.is_none() {
                    match LauncherRenderer::new(dpi) {
                        Ok(r) => {
                            st.renderer = Some(r);
                            true
                        }
                        Err(err) => {
                            warn!(error = %err, "Failed to initialize Direct2D renderer");
                            false
                        }
                    }
                } else {
                    true
                };
                if renderer_ok {
                    if let Some(renderer) = st.renderer.as_mut() {
                        if let Err(err) = renderer.paint(
                            hdc,
                            client,
                            dpi,
                            palette,
                            &input_snapshot,
                            caret_visible,
                            clear_hovered,
                            &hotkey,
                        ) {
                            warn!(error = %err, "Direct2D paint failed");
                        }
                    }
                }
            }
            unsafe {
                let _ = EndPaint(hwnd, &raw const ps);
            }
            LRESULT(0)
        }

        WM_HOTKEY => {
            if wparam.0 as i32 == LAUNCHER_HOTKEY_ID {
                toggle_from_proc(hwnd, state);
            }
            LRESULT(0)
        }

        WM_APP_WAKE => {
            show_from_proc(hwnd, state);
            LRESULT(0)
        }

        WM_SETFOCUS => {
            {
                let mut st = state.borrow_mut();
                st.caret_visible = true;
            }
            unsafe {
                SetTimer(Some(hwnd), CARET_TIMER_ID, CARET_BLINK_MS, None);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_ACTIVATE => {
            let state_code = (wparam.0 & 0xFFFF) as u32;
            if state_code == WA_INACTIVE {
                let hide_on_blur = state.borrow().settings.hide_on_focus_loss;
                if hide_on_blur {
                    hide_from_proc(hwnd, state);
                }
            }
            LRESULT(0)
        }

        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = lparam.0 as *const RECT;
            let (width_dip, height_dip) = {
                let mut st = state.borrow_mut();
                st.current_dpi = new_dpi.max(96);
                if let Some(renderer) = st.renderer.as_ref() {
                    renderer.set_dpi(st.current_dpi);
                }
                (st.settings.launcher_width_dip, TOTAL_LAUNCHER_HEIGHT_DIP)
            };
            if !suggested.is_null() {
                let hmon = unsafe {
                    windows::Win32::Graphics::Gdi::MonitorFromRect(
                        suggested,
                        windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                    )
                };
                let metrics = metrics_for_monitor(hmon);
                let placement = compute_placement(metrics, width_dip, height_dip);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        placement.x,
                        placement.y,
                        placement.width,
                        placement.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }

        WM_TIMER => {
            if wparam.0 == CARET_TIMER_ID {
                let mut st = state.borrow_mut();
                if st.visible {
                    st.caret_visible = !st.caret_visible;
                    drop(st);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }

        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let ctrl = is_key_down(VK_CONTROL.0);
            let shift = is_key_down(VK_SHIFT.0);

            if vk == VK_ESCAPE.0 {
                hide_from_proc(hwnd, state);
                return LRESULT(0);
            }

            if vk == VK_RETURN.0 {
                let query = state.borrow().input.text().to_string();
                debug!(query_len = query.len(), "Enter pressed in Phase 1 launcher");
                return LRESULT(0);
            }

            let mut outcome = InputOutcome {
                text_changed: false,
                needs_repaint: false,
            };

            if ctrl {
                if vk == VK_A.0 {
                    outcome = state.borrow_mut().input.select_all();
                } else if vk == VK_C.0 {
                    let text_to_copy = {
                        let st = state.borrow();
                        st.input
                            .selected_text()
                            .unwrap_or_else(|| st.input.text())
                            .to_string()
                    };
                    if !text_to_copy.is_empty() {
                        let _ = copy_text_to_clipboard(Some(hwnd), &text_to_copy);
                    }
                } else if vk == VK_X.0 {
                    let selected = state.borrow().input.selected_text().map(str::to_string);
                    if let Some(sel) = selected {
                        let _ = copy_text_to_clipboard(Some(hwnd), &sel);
                        outcome = state.borrow_mut().input.backspace(false);
                    }
                } else if vk == VK_V.0 {
                    if let Some(pasted) = read_text_from_clipboard(Some(hwnd)) {
                        outcome = state.borrow_mut().input.insert_str(&pasted);
                    }
                } else if vk == VK_BACK.0 {
                    outcome = state.borrow_mut().input.backspace(true);
                } else if vk == VK_DELETE.0 {
                    outcome = state.borrow_mut().input.delete(true);
                } else if vk == VK_LEFT.0 {
                    outcome = state.borrow_mut().input.move_left(true, shift);
                } else if vk == VK_RIGHT.0 {
                    outcome = state.borrow_mut().input.move_right(true, shift);
                }
            } else if vk == VK_BACK.0 {
                outcome = state.borrow_mut().input.backspace(false);
            } else if vk == VK_DELETE.0 {
                outcome = state.borrow_mut().input.delete(false);
            } else if vk == VK_LEFT.0 {
                outcome = state.borrow_mut().input.move_left(false, shift);
            } else if vk == VK_RIGHT.0 {
                outcome = state.borrow_mut().input.move_right(false, shift);
            } else if vk == VK_HOME.0 {
                outcome = state.borrow_mut().input.move_home(shift);
            } else if vk == VK_END.0 {
                outcome = state.borrow_mut().input.move_end(shift);
            }

            if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_CHAR => {
            let code_unit = (wparam.0 & 0xFFFF) as u16;
            if let Some(ch) = char::from_u32(code_unit as u32) {
                if !ch.is_control() {
                    let outcome = state.borrow_mut().input.insert_char(ch);
                    if outcome.needs_repaint {
                        reset_caret_and_repaint(hwnd, state);
                    }
                }
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let (x_dip, y_dip) = lparam_to_dip(lparam, state.borrow().current_dpi);
            let mut st = state.borrow_mut();
            let width_dip = st.settings.launcher_width_dip as f32;
            let has_text = !st.input.is_empty();
            let hovered = st
                .renderer
                .as_ref()
                .is_some_and(|r| r.hit_test(x_dip, y_dip, width_dip, has_text) == HitZone::ClearButton);
            if hovered != st.clear_hovered {
                st.clear_hovered = hovered;
                drop(st);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            let (x_dip, y_dip) = lparam_to_dip(lparam, state.borrow().current_dpi);
            let zone = {
                let st = state.borrow();
                let width_dip = st.settings.launcher_width_dip as f32;
                let has_text = !st.input.is_empty();
                st.renderer
                    .as_ref()
                    .map_or(HitZone::Outside, |r| r.hit_test(x_dip, y_dip, width_dip, has_text))
            };
            match zone {
                HitZone::ClearButton => {
                    let outcome = state.borrow_mut().input.clear();
                    if outcome.needs_repaint {
                        reset_caret_and_repaint(hwnd, state);
                    }
                }
                HitZone::SearchInput => {
                    let shift = is_key_down(VK_SHIFT.0);
                    let offset = {
                        let st = state.borrow();
                        st.renderer
                            .as_ref()
                            .map_or_else(|| st.input.cursor_utf16(), |r| r.hit_test_text_offset(&st.input, x_dip))
                    };
                    let outcome = state.borrow_mut().input.set_cursor_utf16(offset, shift);
                    if outcome.needs_repaint {
                        reset_caret_and_repaint(hwnd, state);
                    }
                }
                HitZone::Outside => {}
            }
            LRESULT(0)
        }

        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }

        WM_DESTROY => {
            unsafe {
                let _ = KillTimer(Some(hwnd), CARET_TIMER_ID);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }

        windows::Win32::UI::WindowsAndMessaging::WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(raw_ptr));
            }
            LRESULT(0)
        }

        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn is_key_down(vk: u16) -> bool {
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn lparam_to_dip(lparam: LPARAM, dpi: u32) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as f32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let scale = dpi.max(96) as f32 / 96.0;
    (x_px / scale, y_px / scale)
}

fn reset_caret_and_repaint(hwnd: HWND, state: &RefCell<WindowState>) {
    state.borrow_mut().caret_visible = true;
    unsafe {
        SetTimer(Some(hwnd), CARET_TIMER_ID, CARET_BLINK_MS, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn show_from_proc(hwnd: HWND, state: &RefCell<WindowState>) {
    let start = Instant::now();
    let metrics = active_monitor_metrics();
    let (width_dip, dark_mode) = {
        let mut st = state.borrow_mut();
        st.current_dpi = metrics.dpi;
        st.caret_visible = true;
        st.visible = true;
        (st.settings.launcher_width_dip, resolve_dark_mode(&st.settings))
    };
    apply_dwm_dark_mode(hwnd, dark_mode);
    let placement = compute_placement(metrics, width_dip, TOTAL_LAUNCHER_HEIGHT_DIP);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placement.x,
            placement.y,
            placement.width,
            placement.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
        SetTimer(Some(hwnd), CARET_TIMER_ID, CARET_BLINK_MS, None);
    }
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    info!(
        appearance_ms = format_args!("{elapsed_ms:.2}"),
        dpi = placement.dpi,
        "Launcher shown"
    );
}

fn hide_from_proc(hwnd: HWND, state: &RefCell<WindowState>) {
    let should_trim = {
        let mut st = state.borrow_mut();
        if !st.visible {
            return;
        }
        st.visible = false;
        st.clear_hovered = false;
        if st.settings.clear_on_hide {
            st.input.clear();
        }
        st.settings.trim_memory_on_hide
    };
    unsafe {
        let _ = KillTimer(Some(hwnd), CARET_TIMER_ID);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    if should_trim {
        trim_working_set();
    }
}

fn toggle_from_proc(hwnd: HWND, state: &RefCell<WindowState>) {
    let visible = state.borrow().visible;
    if visible {
        hide_from_proc(hwnd, state);
    } else {
        show_from_proc(hwnd, state);
    }
}
