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
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowRect, HTCLIENT,
    IDC_ARROW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SW_HIDE, SW_SHOW,
    SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, UNICODE_NOCHAR, UnregisterClassW, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT, WM_SETFOCUS, WM_TIMER,
    WM_UNICHAR, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::launcher::hotkey::LAUNCHER_HOTKEY_ID;
use crate::launcher::input::{InputOutcome, SearchInput};
use crate::launcher::renderer::{
    HitZone, LauncherRenderer, TOTAL_LAUNCHER_HEIGHT_DIP, ThemePalette,
};
use crate::settings::{BackdropMode, Settings, ThemeMode};
use crate::system::monitor::{
    BASELINE_DPI, active_monitor_metrics, compute_placement, placement_for_dpi_change, px_to_dip,
    window_dpi,
};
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
    ncdestroy_reclaimed: bool,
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
        Self::create_with_options(settings, CLASS_NAME, None)
    }

    fn create_with_options(
        settings: Settings,
        class_name: &str,
        parent_hwnd: Option<HWND>,
    ) -> windows::core::Result<Self> {
        let hmodule = unsafe { GetModuleHandleW(None)? };
        let hinstance = HINSTANCE(hmodule.0);
        let class_name_wide = to_wide_null(class_name);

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
        let width_dip = settings.launcher_width_dip;
        let placement = compute_placement(initial_metrics, width_dip, TOTAL_LAUNCHER_HEIGHT_DIP);

        let state = Rc::new(RefCell::new(WindowState {
            settings,
            renderer: None,
            input: SearchInput::new(),
            visible: false,
            caret_visible: true,
            clear_hovered: false,
            current_dpi: placement.dpi,
            dwm_backdrop_supported: false,
            ncdestroy_reclaimed: false,
        }));

        let raw_state = Rc::into_raw(Rc::clone(&state));
        let title_wide = to_wide_null("RuToys");
        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                PCWSTR(class_name_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                placement.x,
                placement.y,
                placement.width,
                placement.height,
                parent_hwnd,
                None,
                Some(hinstance),
                Some(raw_state.cast()),
            )
        } {
            Ok(h) => h,
            Err(err) => {
                // Reclaim raw_state only if WM_NCDESTROY did not already run during failure teardown.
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

        let effective_dpi = window_dpi(hwnd);
        // If monitor-metrics DPI and the newly created window's actual DPI disagree,
        // re-run placement with the authoritative window DPI so the initial hidden
        // geometry is already sized for the monitor it landed on.
        if effective_dpi != placement.dpi {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
                let adjusted = placement_for_dpi_change(
                    &rect,
                    effective_dpi,
                    width_dip,
                    TOTAL_LAUNCHER_HEIGHT_DIP,
                );
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        adjusted.x,
                        adjusted.y,
                        adjusted.width,
                        adjusted.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
        let dwm_supported = {
            let mut st = state.borrow_mut();
            st.current_dpi = effective_dpi;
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

    /// Diagnostic helper: returns current `Rc` strong reference count for window state.
    pub fn state_ref_count(&self) -> usize {
        Rc::strong_count(&self.state)
    }

    /// Diagnostic helper: returns `true` once the Direct2D/DirectWrite renderer has been created.
    pub fn is_renderer_initialized(&self) -> bool {
        self.state.borrow().renderer.is_some()
    }

    /// Diagnostic helper: returns the tracked per-window DPI.
    pub fn current_dpi(&self) -> u32 {
        self.state.borrow().current_dpi
    }

    /// Shows and focuses the launcher centered on the active monitor.
    pub fn show(&self) {
        show_from_proc(self.hwnd, &self.state);
    }

    /// Hides the launcher, stops idle timers, and optionally trims working set.
    pub fn hide(&self) {
        hide_from_proc(self.hwnd, &self.state);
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
        let already_reclaimed = self.state.borrow().ncdestroy_reclaimed;
        unsafe {
            if !already_reclaimed && !self.hwnd.0.is_null() {
                let _ = KillTimer(Some(self.hwnd), CARET_TIMER_ID);
                let _ = DestroyWindow(self.hwnd);
            }
            let _ = UnregisterClassW(PCWSTR(self.class_name_wide.as_ptr()), Some(self.hinstance));
        }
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
    if msg == WM_NCCREATE {
        let create_struct = lparam.0 as *const CREATESTRUCTW;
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

        WM_NCHITTEST => LRESULT(HTCLIENT as isize),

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
            let new_dpi = ((wparam.0 & 0xFFFF) as u32).max(BASELINE_DPI);
            let suggested = lparam.0 as *const RECT;
            let is_visible = {
                let mut st = state.borrow_mut();
                st.current_dpi = new_dpi;
                if let Some(renderer) = st.renderer.as_ref() {
                    renderer.set_dpi(new_dpi);
                }
                st.visible
            };
            if is_visible && !suggested.is_null() {
                // Reposition and resize using the DPI-scaled RECT suggested by Windows,
                // as required for per-monitor DPI v2 windows.
                let suggested = unsafe { &*suggested };
                let width = (suggested.right - suggested.left).max(1);
                let height = (suggested.bottom - suggested.top).max(1);
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        width,
                        height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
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

            if vk == VK_HOME.0 {
                outcome = state.borrow_mut().input.move_home(shift);
            } else if vk == VK_END.0 {
                outcome = state.borrow_mut().input.move_end(shift);
            } else if ctrl {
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
            }

            if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_CHAR => {
            let code_unit = (wparam.0 & 0xFFFF) as u16;
            let outcome = state.borrow_mut().input.push_utf16_unit(code_unit);
            if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_UNICHAR => {
            if wparam.0 == UNICODE_NOCHAR as usize {
                return LRESULT(1);
            }
            let outcome = state.borrow_mut().input.insert_scalar(wparam.0 as u32);
            if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let dpi = window_dpi(hwnd);
            let (x_dip, y_dip) = lparam_to_dip(lparam, dpi);
            let width_dip = client_width_dip(hwnd, dpi);
            let mut st = state.borrow_mut();
            st.current_dpi = dpi;
            let has_text = !st.input.is_empty();
            let hovered = st.renderer.as_ref().is_some_and(|r| {
                r.hit_test(x_dip, y_dip, width_dip, has_text) == HitZone::ClearButton
            });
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
            let dpi = window_dpi(hwnd);
            let (x_dip, y_dip) = lparam_to_dip(lparam, dpi);
            let width_dip = client_width_dip(hwnd, dpi);
            let zone = {
                let mut st = state.borrow_mut();
                st.current_dpi = dpi;
                let has_text = !st.input.is_empty();
                st.renderer.as_ref().map_or(HitZone::Outside, |r| {
                    r.hit_test(x_dip, y_dip, width_dip, has_text)
                })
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
                        st.renderer.as_ref().map_or_else(
                            || st.input.cursor_utf16(),
                            |r| r.hit_test_text_offset(&st.input, x_dip),
                        )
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

fn is_key_down(vk: u16) -> bool {
    (unsafe { GetKeyState(vk as i32) } as u16 & 0x8000) != 0
}

fn lparam_to_dip(lparam: LPARAM, dpi: u32) -> (f32, f32) {
    let x_px = (lparam.0 & 0xFFFF) as i16 as i32;
    let y_px = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (px_to_dip(x_px, dpi), px_to_dip(y_px, dpi))
}

fn client_width_dip(hwnd: HWND, dpi: u32) -> f32 {
    let mut client = RECT::default();
    if unsafe { GetClientRect(hwnd, &raw mut client) }.is_ok() {
        px_to_dip((client.right - client.left).max(1), dpi)
    } else {
        0.0
    }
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
        (
            st.settings.launcher_width_dip,
            resolve_dark_mode(&st.settings),
        )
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

    // Re-sync with GetDpiForWindow in case SetWindowPos crossed onto a different-DPI monitor
    // or monitor-query DPI disagreed with the actual per-window DPI.
    let actual_dpi = window_dpi(hwnd);
    let mut final_placement = placement;
    if actual_dpi != placement.dpi {
        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_ok() {
            final_placement =
                placement_for_dpi_change(&rect, actual_dpi, width_dip, TOTAL_LAUNCHER_HEIGHT_DIP);
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    final_placement.x,
                    final_placement.y,
                    final_placement.width,
                    final_placement.height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
        }
    }
    {
        let mut st = state.borrow_mut();
        st.current_dpi = actual_dpi;
        if let Some(renderer) = st.renderer.as_ref() {
            renderer.set_dpi(actual_dpi);
        }
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    info!(
        appearance_ms = format_args!("{elapsed_ms:.2}"),
        dpi = actual_dpi,
        x = final_placement.x,
        y = final_placement.y,
        width = final_placement.width,
        height = final_placement.height,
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
    if let Some(mem) = current_memory_stats() {
        debug!(
            working_set_mb =
                format_args!("{:.2}", mem.working_set_bytes as f64 / (1024.0 * 1024.0)),
            private_mb = format_args!("{:.2}", mem.private_bytes as f64 / (1024.0 * 1024.0)),
            "Launcher hidden"
        );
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
    use windows::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, SendMessageW};

    fn unique_class(prefix: &str) -> String {
        format!(
            "RuToys.Test.{prefix}.{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )
    }

    fn test_settings() -> Settings {
        Settings {
            hide_on_focus_loss: false,
            clear_on_hide: false,
            ..Default::default()
        }
    }

    fn pack_lparam(x: i32, y: i32) -> LPARAM {
        let lo = (x as i16 as u16) as isize;
        let hi = (y as i16 as u16) as isize;
        LPARAM(lo | (hi << 16))
    }

    struct KeyboardStateGuard {
        previous: [u8; 256],
    }

    impl KeyboardStateGuard {
        fn capture() -> Self {
            let mut previous = [0u8; 256];
            unsafe {
                let _ = GetKeyboardState(&mut previous);
            }
            Self { previous }
        }

        fn set_keys(&self, keys: &[u16]) {
            let mut state = self.previous;
            for key in keys {
                state[*key as usize] = 0x80;
            }
            unsafe {
                let _ = SetKeyboardState(&state);
            }
        }
    }

    impl Drop for KeyboardStateGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetKeyboardState(&self.previous);
            }
        }
    }

    #[test]
    fn create_window_failure_reclaims_rc_and_unregisters_class() {
        let class_name = unique_class("FailCreate");
        // Invalid parent HWND forces CreateWindowExW to fail.
        let invalid_parent = HWND(0xDEAD_BEEFusize as *mut core::ffi::c_void);
        let res = LauncherWindow::create_with_options(
            Settings::default(),
            &class_name,
            Some(invalid_parent),
        );
        assert!(
            res.is_err(),
            "CreateWindowExW with invalid parent must fail"
        );

        // Re-registering the exact same class name must succeed, proving UnregisterClassW ran.
        let win = LauncherWindow::create_with_options(Settings::default(), &class_name, None)
            .expect("class should be unregistered on failure and reusable");
        assert_eq!(win.state_ref_count(), 2);
        drop(win);
    }

    #[test]
    fn lparam_to_dip_handles_negative_coordinates_and_scaling() {
        let lparam = pack_lparam(-384, -96);
        for (dpi, scale) in [(96u32, 1.0f32), (120, 1.25), (144, 1.5), (192, 2.0)] {
            let (x_dip, y_dip) = lparam_to_dip(lparam, dpi);
            assert!((x_dip - (-384.0 / scale)).abs() < 0.001);
            assert!((y_dip - (-96.0 / scale)).abs() < 0.001);
        }
    }

    #[test]
    fn clear_button_hit_test_uses_actual_client_width_not_configured_width() {
        let class_name = unique_class("ClearHit");
        let window = LauncherWindow::create_with_options(test_settings(), &class_name, None)
            .expect("create window");
        window.show();
        let hwnd = window.hwnd();
        unsafe {
            SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert!(window.is_renderer_initialized());
        window.hide();

        // Make the physical window substantially narrower than 680 DIPs at the current DPI.
        unsafe {
            let _ = SetWindowPos(hwnd, None, 0, 0, 300, 200, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let dpi = window_dpi(hwnd);
        let mut client = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &raw mut client);
        }
        let actual_width_dip = px_to_dip((client.right - client.left).max(1), dpi);
        assert!(actual_width_dip < 680.0);

        window.state.borrow_mut().input.insert_str("abc");
        let clear = LauncherRenderer::clear_button_rect(actual_width_dip);
        let center_x_dip = (clear.left + clear.right) * 0.5;
        let center_y_dip = (clear.top + clear.bottom) * 0.5;
        let scale = dpi as f32 / BASELINE_DPI as f32;
        let lparam = pack_lparam(
            (center_x_dip * scale).round() as i32,
            (center_y_dip * scale).round() as i32,
        );
        unsafe {
            SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(lparam));
        }
        assert_eq!(
            window.state.borrow().input.text(),
            "",
            "clicking the clear button at the actual client edge must clear the query"
        );
        drop(window);
    }

    #[test]
    fn ctrl_home_end_and_shift_selection_are_routed() {
        let class_name = unique_class("KeyHomeEnd");
        let window = LauncherWindow::create_with_options(test_settings(), &class_name, None)
            .expect("create window");
        window.show();
        let hwnd = window.hwnd();
        window.state.borrow_mut().input.insert_str("abc");

        let keyboard = KeyboardStateGuard::capture();
        keyboard.set_keys(&[VK_CONTROL.0]);
        unsafe {
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_HOME.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(window.state.borrow().input.cursor_utf16(), 0);

        unsafe {
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_END.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(window.state.borrow().input.cursor_utf16(), 3);

        keyboard.set_keys(&[VK_CONTROL.0, VK_SHIFT.0]);
        unsafe {
            SendMessageW(
                hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_HOME.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(window.state.borrow().input.selected_text(), Some("abc"));
        drop(keyboard);
        drop(window);
    }

    #[test]
    fn wm_dpichanged_applies_new_dpi_and_suggested_rect() {
        let class_name = unique_class("DpiChanged");
        let window = LauncherWindow::create_with_options(test_settings(), &class_name, None)
            .expect("create window");
        window.show();
        let hwnd = window.hwnd();
        let work_area = active_monitor_metrics().work_area;
        let new_dpi = 144u32;
        let suggested = RECT {
            left: work_area.left + 40,
            top: work_area.top + 50,
            right: work_area.left + 40 + 500,
            bottom: work_area.top + 50 + 220,
        };
        let wparam = WPARAM(((new_dpi as usize) << 16) | new_dpi as usize);
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(wparam),
                Some(LPARAM(
                    (&raw const suggested).cast::<core::ffi::c_void>() as isize
                )),
            );
        }
        assert_eq!(window.current_dpi(), new_dpi);
        let mut actual = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &raw mut actual).expect("GetWindowRect failed");
        }
        assert_eq!(actual.left, suggested.left);
        assert_eq!(actual.top, suggested.top);
        assert_eq!(actual.right - actual.left, suggested.right - suggested.left);
        assert_eq!(actual.bottom - actual.top, suggested.bottom - suggested.top);

        window.hide();
        drop(window);
    }

    #[test]
    fn hide_and_drop_clean_up_caret_timer() {
        let class_name = unique_class("TimerCleanup");
        let window = LauncherWindow::create_with_options(test_settings(), &class_name, None)
            .expect("create window");
        let hwnd = window.hwnd();
        window.show();
        window.hide();

        // Longer than CARET_BLINK_MS: a surviving timer would enqueue WM_TIMER.
        let deadline = Instant::now() + Duration::from_millis(700);
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let is_our_caret_timer = msg.message == WM_TIMER
                        && msg.hwnd == hwnd
                        && msg.wParam.0 == CARET_TIMER_ID;
                    assert!(!is_our_caret_timer, "caret timer survived hide()");
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        window.show();
        drop(window);

        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline {
            unsafe {
                while PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let is_our_caret_timer = msg.message == WM_TIMER
                        && msg.hwnd == hwnd
                        && msg.wParam.0 == CARET_TIMER_ID;
                    assert!(!is_our_caret_timer, "caret timer survived window drop");
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn drop_releases_window_state_and_renderer_after_paint() {
        let class_name = unique_class("DropRenderer");
        let window = LauncherWindow::create_with_options(test_settings(), &class_name, None)
            .expect("create window");
        window.show();
        let hwnd = window.hwnd();
        unsafe {
            SendMessageW(hwnd, WM_PAINT, Some(WPARAM(0)), Some(LPARAM(0)));
        }
        assert!(window.is_renderer_initialized());
        let weak_state = Rc::downgrade(&window.state);
        assert!(weak_state.upgrade().is_some());
        drop(window);
        assert!(
            weak_state.upgrade().is_none(),
            "dropping LauncherWindow must release WindowState and its COM renderer"
        );
    }
}
