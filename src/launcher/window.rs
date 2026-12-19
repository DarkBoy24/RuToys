//! Native Win32 floating launcher window with DWM Acrylic/Mica backdrop and Per-Monitor DPI v2.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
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
    BeginPaint, EndPaint, InvalidateRect, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_A, VK_BACK, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP, VK_V, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, GetWindowRect, HTCLIENT,
    IDC_ARROW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW, SW_HIDE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, UNICODE_NOCHAR, UnregisterClassW, WA_INACTIVE,
    RegisterWindowMessageW,
    WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_NCHITTEST, WM_PAINT,
    WM_SETFOCUS, WM_TIMER, WM_UNICHAR, WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::PCWSTR;

use crate::files::service::FileIndexService;
use crate::launcher::actions::{ActionContext, ActionOutcome, execute_action_with_context};
use crate::launcher::hotkey::LAUNCHER_HOTKEY_ID;
use crate::launcher::input::{InputOutcome, SearchInput};
use crate::launcher::renderer::{
    HitZone, LauncherRenderer, TOTAL_LAUNCHER_HEIGHT_DIP, ThemePalette, launcher_height_dip,
};
use crate::launcher::results::ResultSelection;
use crate::providers::applications::ApplicationIndex;
use crate::providers::commands::{ConfirmationDecision, ConfirmationState, confirmation_prompt};
use crate::search::engine::{SearchEngine, SearchEvent};
use crate::search::result::{Action, CommandId, ResultKind, SearchResult};
use crate::settings::{BackdropMode, Settings, ThemeMode};
use crate::system::tray::{action_for_callback, callback_wants_menu, TrayAction, WM_APP_TRAY};
use crate::system::monitor::{
    BASELINE_DPI, active_monitor_metrics, compute_placement, dip_to_px, metrics_for_monitor,
    placement_for_dpi_change, px_to_dip, window_dpi,
};
use crate::utils::{
    copy_text_to_clipboard, current_memory_stats, is_windows_dark_mode, read_text_from_clipboard,
    to_wide_null, trim_working_set,
};

pub const WM_APP_WAKE: u32 = WM_APP + 1;
/// Posted by the search engine wake callback when events are ready to drain.
pub const WM_APP_SEARCH_UPDATE: u32 = WM_APP + 2;
/// Posted by the application index background refresh when a new snapshot is ready.
pub const WM_APP_INDEX_READY: u32 = WM_APP + 3;
/// Posted by IPC / app controllers to open the in-process settings window.
pub const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 5;
const CARET_TIMER_ID: usize = 1;
const CARET_BLINK_MS: u32 = 530;
const CLASS_NAME: &str = "RuToys.LauncherWindow";

#[derive(Debug, Clone)]
struct Feedback {
    text: String,
    is_error: bool,
}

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
    engine: Option<Arc<SearchEngine>>,
    app_index: Option<Arc<ApplicationIndex>>,
    file_index: Option<Arc<FileIndexService>>,
    results: Vec<SearchResult>,
    result_selection: ResultSelection,
    pending_search: bool,
    search_generation: u64,
    /// Generation that produced the currently displayed results.
    results_generation: u64,
    feedback: Option<Feedback>,
    confirmation: ConfirmationState,
    open_settings: Option<Rc<dyn Fn()>>,
    tray_menu: Option<Rc<dyn Fn()>>,
    taskbar_created: Option<Rc<dyn Fn()>>,
    taskbar_created_msg: u32,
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
        let placement = compute_placement(
            initial_metrics,
            settings.launcher_width_dip,
            TOTAL_LAUNCHER_HEIGHT_DIP,
        );

        let taskbar_created_msg = {
            let name = to_wide_null("TaskbarCreated");
            unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
        };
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
            engine: None,
            app_index: None,
            file_index: None,
            results: Vec::new(),
            result_selection: ResultSelection::new(),
            pending_search: false,
            search_generation: 0,
            results_generation: 0,
            feedback: None,
            confirmation: ConfirmationState::new(),
            open_settings: None,
            tray_menu: None,
            taskbar_created: None,
            taskbar_created_msg,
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

    /// Attaches the asynchronous search engine and optional application index.
    /// Called once by `app::run`; Phase 1 style window creation without an engine
    /// keeps working unchanged.
    pub fn attach_search(
        &self,
        engine: Arc<SearchEngine>,
        app_index: Option<Arc<ApplicationIndex>>,
    ) {
        {
            let mut st = self.state.borrow_mut();
            st.engine = Some(engine);
            st.app_index = app_index;
        }
        if self.is_visible() && !self.state.borrow().input.is_empty() {
            trigger_search(self.hwnd, &self.state);
        }
    }

    /// Attaches the background file-index service for status display and the
    /// `refresh-files` command.
    pub fn attach_file_index(&self, service: Arc<FileIndexService>) {
        self.state.borrow_mut().file_index = Some(service);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Registers the app callback that opens/focuses the in-process settings window.
    pub fn set_open_settings_handler(&self, handler: impl Fn() + 'static) {
        self.state.borrow_mut().open_settings = Some(Rc::new(handler));
    }

    /// Registers the app callback that shows and dispatches the tray context menu.
    pub fn set_tray_menu_handler(&self, handler: impl Fn() + 'static) {
        self.state.borrow_mut().tray_menu = Some(Rc::new(handler));
    }

    /// Registers the callback invoked when Explorer broadcasts `TaskbarCreated`.
    pub fn set_taskbar_created_handler(&self, handler: impl Fn() + 'static) {
        self.state.borrow_mut().taskbar_created = Some(Rc::new(handler));
    }

    /// Replaces the search engine after settings changed which providers are active.
    pub fn replace_search(
        &self,
        engine: Arc<SearchEngine>,
        app_index: Option<Arc<ApplicationIndex>>,
    ) {
        let has_query = {
            let mut st = self.state.borrow_mut();
            st.engine = Some(engine);
            st.app_index = app_index;
            st.pending_search = false;
            st.search_generation = 0;
            st.results_generation = 0;
            st.results.clear();
            st.result_selection.reset();
            st.confirmation.cancel();
            st.feedback = None;
            st.visible && !st.input.is_empty()
        };
        if has_query {
            trigger_search(self.hwnd, &self.state);
        } else {
            sync_window_height(self.hwnd, &self.state);
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    /// Applies updated settings live (theme, backdrop, width, hotkey label, behavior).
    pub fn apply_settings(&self, settings: Settings) {
        let (visible, width_dip) = {
            let mut st = self.state.borrow_mut();
            st.settings = settings;
            let dwm_supported = configure_dwm_attributes(self.hwnd, &st.settings);
            st.dwm_backdrop_supported = dwm_supported;
            (st.visible, st.settings.launcher_width_dip)
        };
        if visible {
            let dpi = window_dpi(self.hwnd);
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(self.hwnd, &raw mut rect) }.is_ok() {
                let new_width = dip_to_px(width_dip, dpi).max(1);
                if rect.right - rect.left != new_width {
                    unsafe {
                        let _ = SetWindowPos(
                            self.hwnd,
                            None,
                            0,
                            0,
                            new_width,
                            rect.bottom - rect.top,
                            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                }
            }
            sync_window_height(self.hwnd, &self.state);
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Diagnostic helper: committed settings snapshot held by the window.
    pub fn settings_snapshot(&self) -> Settings {
        self.state.borrow().settings.clone()
    }

    /// Diagnostic helper: compact file-index status shown in the footer.
    pub fn file_index_status(&self) -> Option<String> {
        self.state
            .borrow()
            .file_index
            .as_ref()
            .map(|service| service.footer_status())
    }

    /// Diagnostic helper: current footer feedback message, if any.
    pub fn feedback_text(&self) -> Option<String> {
        self.state
            .borrow()
            .feedback
            .as_ref()
            .map(|feedback| feedback.text.clone())
    }

    /// Diagnostic helper: destructive command currently awaiting confirmation.
    pub fn confirmation_pending(&self) -> Option<CommandId> {
        self.state.borrow().confirmation.pending()
    }

    pub fn is_search_attached(&self) -> bool {
        self.state.borrow().engine.is_some()
    }

    /// Diagnostic helper: number of currently displayed results.
    pub fn result_count(&self) -> usize {
        self.state.borrow().results.len()
    }

    /// Diagnostic helper: currently selected result row index.
    pub fn selected_result_index(&self) -> usize {
        self.state.borrow().result_selection.selected()
    }

    /// Diagnostic helper: clone of the currently selected result.
    pub fn selected_result(&self) -> Option<SearchResult> {
        let st = self.state.borrow();
        st.results.get(st.result_selection.selected()).cloned()
    }

    /// Diagnostic helper: current query buffer text.
    pub fn query_text(&self) -> String {
        self.state.borrow().input.text().to_string()
    }

    /// Diagnostic/test helper: current window height in DIPs.
    pub fn window_height_dip(&self) -> u32 {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &raw mut rect);
        }
        let dpi = window_dpi(self.hwnd);
        px_to_dip(rect.bottom - rect.top, dpi).round().max(0.0) as u32
    }

    /// Diagnostic/test helper: synchronously publishes a result snapshot as if it
    /// arrived from the search engine. Used by UI navigation tests.
    #[doc(hidden)]
    pub fn inject_results_for_test(&self, results: Vec<SearchResult>) {
        {
            let mut st = self.state.borrow_mut();
            let len = results.len();
            st.results = results;
            st.result_selection.sync_len(len);
            st.pending_search = false;
            st.search_generation = st.engine.as_ref().map_or(0, |e| e.current_generation());
            st.results_generation = st.search_generation;
            st.confirmation.cancel();
            st.feedback = None;
        }
        sync_window_height(self.hwnd, &self.state);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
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

    if state.borrow().taskbar_created_msg != 0
        && msg == state.borrow().taskbar_created_msg
    {
        let handler = state.borrow().taskbar_created.clone();
        if let Some(handler) = handler {
            handler();
        }
        return LRESULT(0);
    }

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
                let results_snapshot = st.results.clone();
                let selected = st.result_selection.selected();
                let scroll_offset = st.result_selection.scroll_offset();
                let pending = st.pending_search;
                let file_status = st
                    .file_index
                    .as_ref()
                    .map(|service| service.footer_status());
                let (feedback, feedback_is_error) = match st.feedback.as_ref() {
                    Some(feedback) => (Some(feedback.text.clone()), feedback.is_error),
                    None => (None, false),
                };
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
                            &results_snapshot,
                            selected,
                            scroll_offset,
                            pending,
                            file_status.as_deref(),
                            feedback.as_deref(),
                            feedback_is_error,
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

        WM_APP_SEARCH_UPDATE => {
            drain_search_events(hwnd, state);
            LRESULT(0)
        }

        WM_APP_INDEX_READY => {
            let should_search = {
                let st = state.borrow();
                st.visible && !st.input.is_empty() && st.engine.is_some()
            };
            if should_search {
                trigger_search(hwnd, state);
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }

        WM_APP_OPEN_SETTINGS => {
            let handler = state.borrow().open_settings.clone();
            if let Some(handler) = handler {
                handler();
            }
            LRESULT(0)
        }

        WM_APP_TRAY => {
            let callback = lparam.0;
            if callback_wants_menu(callback) {
                let handler = state.borrow().tray_menu.clone();
                if let Some(handler) = handler {
                    handler();
                }
            } else if let Some(TrayAction::OpenLauncher) = action_for_callback(callback) {
                show_from_proc(hwnd, state);
            }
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
            let (width_dip, height_dip, is_visible) = {
                let mut st = state.borrow_mut();
                st.current_dpi = new_dpi;
                if let Some(renderer) = st.renderer.as_ref() {
                    renderer.set_dpi(new_dpi);
                }
                (
                    st.settings.launcher_width_dip,
                    launcher_height_dip(st.results.len()),
                    st.visible,
                )
            };
            if is_visible && !suggested.is_null() {
                let placement = placement_for_dpi_change(
                    unsafe { &*suggested },
                    new_dpi,
                    width_dip,
                    height_dip,
                );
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
                let cancelled = {
                    let mut st = state.borrow_mut();
                    if st.confirmation.is_pending() {
                        st.confirmation.cancel();
                        st.feedback = None;
                        true
                    } else {
                        false
                    }
                };
                if cancelled {
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                } else {
                    hide_from_proc(hwnd, state);
                }
                return LRESULT(0);
            }

            if vk == VK_RETURN.0 {
                activate_selected(hwnd, state, ctrl);
                return LRESULT(0);
            }

            if vk == VK_DOWN.0 || vk == VK_UP.0 {
                let changed = {
                    let mut st = state.borrow_mut();
                    let len = st.results.len();
                    if len == 0 {
                        false
                    } else {
                        let before = st.result_selection;
                        if vk == VK_DOWN.0 {
                            st.result_selection.move_down(len);
                        } else {
                            st.result_selection.move_up(len);
                        }
                        st.result_selection != before
                    }
                };
                if changed {
                    let mut st = state.borrow_mut();
                    st.confirmation.cancel();
                    st.feedback = None;
                    drop(st);
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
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

            if outcome.text_changed {
                trigger_search(hwnd, state);
                reset_caret_and_repaint(hwnd, state);
            } else if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_CHAR => {
            let code_unit = (wparam.0 & 0xFFFF) as u16;
            let outcome = state.borrow_mut().input.push_utf16_unit(code_unit);
            if outcome.text_changed {
                trigger_search(hwnd, state);
                reset_caret_and_repaint(hwnd, state);
            } else if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_UNICHAR => {
            if wparam.0 == UNICODE_NOCHAR as usize {
                return LRESULT(1);
            }
            let outcome = state.borrow_mut().input.insert_scalar(wparam.0 as u32);
            if outcome.text_changed {
                trigger_search(hwnd, state);
                reset_caret_and_repaint(hwnd, state);
            } else if outcome.needs_repaint {
                reset_caret_and_repaint(hwnd, state);
            }
            LRESULT(0)
        }

        WM_MOUSEMOVE => {
            let dpi = window_dpi(hwnd);
            let (x_dip, y_dip) = lparam_to_dip(lparam, dpi);
            let zone = {
                let mut st = state.borrow_mut();
                st.current_dpi = dpi;
                let width_dip = st.settings.launcher_width_dip as f32;
                let has_text = !st.input.is_empty();
                let result_count = st.results.len();
                let scroll_offset = st.result_selection.scroll_offset();
                st.renderer.as_ref().map_or(HitZone::Outside, |r| {
                    r.hit_test(
                        x_dip,
                        y_dip,
                        width_dip,
                        has_text,
                        result_count,
                        scroll_offset,
                    )
                })
            };
            let mut changed = false;
            {
                let mut st = state.borrow_mut();
                let hovered = zone == HitZone::ClearButton;
                if hovered != st.clear_hovered {
                    st.clear_hovered = hovered;
                    changed = true;
                }
                if let HitZone::ResultRow(index) = zone {
                    let len = st.results.len();
                    if index < len && st.result_selection.selected() != index {
                        st.result_selection.select(index, len);
                        st.confirmation.cancel();
                        st.feedback = None;
                        changed = true;
                    }
                }
            }
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }

        WM_LBUTTONDOWN => {
            let dpi = window_dpi(hwnd);
            let (x_dip, y_dip) = lparam_to_dip(lparam, dpi);
            let zone = {
                let mut st = state.borrow_mut();
                st.current_dpi = dpi;
                let width_dip = st.settings.launcher_width_dip as f32;
                let has_text = !st.input.is_empty();
                let result_count = st.results.len();
                let scroll_offset = st.result_selection.scroll_offset();
                st.renderer.as_ref().map_or(HitZone::Outside, |r| {
                    r.hit_test(
                        x_dip,
                        y_dip,
                        width_dip,
                        has_text,
                        result_count,
                        scroll_offset,
                    )
                })
            };
            match zone {
                HitZone::ClearButton => {
                    let outcome = state.borrow_mut().input.clear();
                    if outcome.text_changed {
                        trigger_search(hwnd, state);
                        reset_caret_and_repaint(hwnd, state);
                    } else if outcome.needs_repaint {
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
                HitZone::ResultRow(index) => {
                    {
                        let mut st = state.borrow_mut();
                        let len = st.results.len();
                        st.result_selection.select(index, len);
                    }
                    activate_selected(hwnd, state, false);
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

fn reset_caret_and_repaint(hwnd: HWND, state: &RefCell<WindowState>) {
    state.borrow_mut().caret_visible = true;
    unsafe {
        SetTimer(Some(hwnd), CARET_TIMER_ID, CARET_BLINK_MS, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Starts a search for the current input text, invalidating and cancelling any
/// previous generation. Previous results stay on screen only while the next
/// snapshot is pending (Enter is ignored meanwhile) so the panel does not
/// collapse and re-expand on every keystroke; an empty query clears immediately.
fn trigger_search(hwnd: HWND, state: &RefCell<WindowState>) {
    let (text, engine) = {
        let st = state.borrow();
        (st.input.text().to_string(), st.engine.clone())
    };
    let trimmed_empty = text.trim().is_empty();
    {
        let mut st = state.borrow_mut();
        st.result_selection.reset();
        st.confirmation.cancel();
        st.feedback = None;
        if let Some(engine) = engine {
            st.search_generation = engine.search(&text);
            if trimmed_empty {
                st.results.clear();
                st.pending_search = false;
            } else {
                st.pending_search = true;
            }
        } else {
            st.results.clear();
            st.search_generation = 0;
            st.pending_search = false;
        }
    }
    sync_window_height(hwnd, state);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Drains queued engine events on the UI thread. Only events matching the latest
/// generation may update the result list; older-generation events are discarded.
fn drain_search_events(hwnd: HWND, state: &RefCell<WindowState>) {
    let engine = state.borrow().engine.clone();
    let Some(engine) = engine else {
        return;
    };
    let events = engine.drain_events();
    if events.is_empty() {
        return;
    }
    let mut changed = false;
    {
        let mut st = state.borrow_mut();
        let latest = st.search_generation;
        for event in events {
            if event.generation() != latest {
                continue;
            }
            match event {
                SearchEvent::Results {
                    generation: event_generation,
                    results,
                } => {
                    let len = results.len();
                    st.results = results;
                    st.results_generation = event_generation;
                    st.result_selection.sync_len(len);
                    st.confirmation.cancel();
                    st.feedback = None;
                    changed = true;
                }
                SearchEvent::ProviderFailed {
                    generation: _,
                    provider,
                    message,
                } => {
                    warn!(
                        provider = provider.as_str(),
                        message = %message,
                        "Search provider failed"
                    );
                }
                SearchEvent::Finished {
                    generation: event_generation,
                } => {
                    st.pending_search = false;
                    if st.results_generation != event_generation && !st.results.is_empty() {
                        // No provider produced a snapshot for this generation; drop the
                        // previous query's results rather than leaving them on screen.
                        st.results.clear();
                        st.result_selection.reset();
                    }
                    changed = true;
                }
            }
        }
    }
    if changed {
        sync_window_height(hwnd, state);
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Grows or shrinks the window vertically to fit the current result count, keeping
/// the top-left anchored and clamping the height to the monitor work area.
fn sync_window_height(hwnd: HWND, state: &RefCell<WindowState>) {
    let desired_dip = {
        let st = state.borrow();
        launcher_height_dip(st.results.len())
    };
    let dpi = window_dpi(hwnd);
    let desired_px = dip_to_px(desired_dip, dpi);
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &raw mut rect) }.is_err() {
        return;
    }
    let current_h = rect.bottom - rect.top;
    let current_w = rect.right - rect.left;
    if current_h <= 0 || current_w <= 0 {
        return;
    }
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let metrics = metrics_for_monitor(monitor);
    let min_h = dip_to_px(TOTAL_LAUNCHER_HEIGHT_DIP, dpi);
    let max_h = (metrics.work_area.bottom - rect.top).max(min_h);
    let target_h = desired_px.min(max_h).max(min_h);
    if target_h != current_h {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                current_w,
                target_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

/// Activates the currently selected result with Enter or a mouse click.
/// `insert_into_query` (Ctrl+Enter) inserts a calculator result into the query or
/// reveals a file/folder result in Explorer.
fn activate_selected(hwnd: HWND, state: &RefCell<WindowState>, insert_into_query: bool) {
    let result = {
        let st = state.borrow();
        if st.pending_search {
            return;
        }
        st.results.get(st.result_selection.selected()).cloned()
    };
    let Some(result) = result else {
        return;
    };
    if result.kind == ResultKind::CalculatorError {
        return;
    }
    if insert_into_query && result.kind == ResultKind::Calculator {
        {
            let mut st = state.borrow_mut();
            let _ = st.input.clear();
            let _ = st.input.insert_str(&result.title);
        }
        trigger_search(hwnd, state);
        reset_caret_and_repaint(hwnd, state);
        return;
    }

    // Ctrl+Enter on a file/folder result reveals it in Explorer instead of opening it.
    let action = if insert_into_query {
        match &result.action {
            Action::OpenFile(path) => Action::OpenContainingFolder(Arc::clone(path)),
            other => other.clone(),
        }
    } else {
        result.action.clone()
    };

    // Settings preference results open the in-process settings window directly.
    // The standalone "Open settings file" command keeps editing settings.toml.
    if result.kind == ResultKind::SettingsEdit
        && matches!(action, Action::RunCommand(CommandId::OpenSettingsFile))
    {
        let handler = state.borrow().open_settings.clone();
        if let Some(handler) = handler {
            handler();
            hide_from_proc(hwnd, state);
            return;
        }
    }

    // Destructive commands need an explicit second activation. The first Enter
    // only arms the command and shows a prompt; Esc, typing, moving the selection
    // or hiding the launcher disarms it. Execution is never triggered by the
    // keystroke that revealed the command.
    if let Action::RunCommand(id) = &action {
        let id = *id;
        let decision = {
            let mut st = state.borrow_mut();
            let decision = st.confirmation.gate(id);
            if decision == ConfirmationDecision::NeedsConfirmation {
                st.feedback = Some(Feedback {
                    text: confirmation_prompt(id)
                        .unwrap_or("Press Enter again to confirm")
                        .to_string(),
                    is_error: false,
                });
            } else {
                st.feedback = None;
            }
            decision
        };
        if decision == ConfirmationDecision::NeedsConfirmation {
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            return;
        }
    }
    let (roots, app_index, file_index) = {
        let st = state.borrow();
        let roots = st
            .app_index
            .as_ref()
            .map(|index| (*index.roots()).clone())
            .unwrap_or_default();
        (roots, st.app_index.clone(), st.file_index.clone())
    };
    let refresh_closure = app_index.map(|index| {
        let index = Arc::clone(&index);
        move || {
            index.refresh();
        }
    });
    let refresh_ref: Option<&dyn Fn()> = refresh_closure.as_ref().map(|f| f as &dyn Fn());
    let refresh_files_closure = file_index.map(|service| {
        let service = Arc::clone(&service);
        move || service.refresh()
    });
    let refresh_files_ref: Option<&dyn Fn() -> bool> = refresh_files_closure
        .as_ref()
        .map(|f| f as &dyn Fn() -> bool);
    let outcome = execute_action_with_context(
        hwnd,
        &action,
        ActionContext {
            trusted_roots: &roots,
            refresh_applications: refresh_ref,
            refresh_files: refresh_files_ref,
        },
    );
    match outcome {
        ActionOutcome::Launched | ActionOutcome::Copied | ActionOutcome::CommandExecuted => {
            hide_from_proc(hwnd, state);
        }
        ActionOutcome::Status(message) => {
            set_feedback(hwnd, state, message, false);
        }
        ActionOutcome::NoOp => {}
        ActionOutcome::Rejected(reason) => {
            warn!(
                title = %result.title,
                reason = %reason,
                "Result action rejected"
            );
            set_feedback(hwnd, state, reason, true);
        }
    }
}

fn set_feedback(hwnd: HWND, state: &RefCell<WindowState>, text: String, is_error: bool) {
    state.borrow_mut().feedback = Some(Feedback { text, is_error });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Requests the launcher window to close (used by the Quit built-in command).
pub fn request_quit(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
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

    // Re-sync with GetDpiForWindow in case SetWindowPos crossed onto a different-DPI monitor.
    let actual_dpi = window_dpi(hwnd);
    {
        let mut st = state.borrow_mut();
        st.current_dpi = actual_dpi;
        if let Some(renderer) = st.renderer.as_ref() {
            renderer.set_dpi(actual_dpi);
        }
    }

    // If text was preserved across hide, re-run the search for the current query.
    let needs_search = {
        let st = state.borrow();
        !st.input.is_empty() && st.engine.is_some() && st.results.is_empty()
    };
    if needs_search {
        trigger_search(hwnd, state);
    }

    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    info!(
        appearance_ms = format_args!("{elapsed_ms:.2}"),
        dpi = actual_dpi,
        x = placement.x,
        y = placement.y,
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
        if let Some(engine) = st.engine.as_ref() {
            engine.cancel_current();
            st.search_generation = engine.current_generation();
        }
        st.results.clear();
        st.result_selection.reset();
        st.pending_search = false;
        st.results_generation = 0;
        st.feedback = None;
        st.confirmation.cancel();
        if st.settings.clear_on_hide {
            st.input.clear();
        }
        st.settings.trim_memory_on_hide
    };
    sync_window_height(hwnd, state);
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

    #[test]
    fn create_window_failure_reclaims_rc_and_unregisters_class() {
        let class_name = format!(
            "RuToys.Test.FailCreate.{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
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
}
