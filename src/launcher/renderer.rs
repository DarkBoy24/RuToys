//! Direct2D and DirectWrite renderer for the floating RuToys launcher window.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory,
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DrawIconEx};
use windows::core::w;
use windows_numerics::Vector2;

use crate::launcher::icons::IconCache;
use crate::launcher::input::SearchInput;
use crate::search::result::{ProviderId, ResultKind, SearchResult};
use crate::settings::BackdropMode;
use crate::system::monitor::{BASELINE_DPI, dpi_scale, px_to_dip};

/// Logical DIP dimensions of the collapsed launcher bar.
pub const SEARCH_ROW_HEIGHT_DIP: f32 = 64.0;
pub const FOOTER_HEIGHT_DIP: f32 = 34.0;
pub const TOTAL_LAUNCHER_HEIGHT_DIP: u32 = 98;

/// Maximum number of result rows visible at once; additional rows scroll.
pub const MAX_VISIBLE_RESULTS: usize = 6;
/// Height of one result row in DIPs.
pub const RESULT_ROW_HEIGHT_DIP: f32 = 46.0;
/// Padding above/below the result rows in DIPs.
pub const RESULTS_PANEL_TOP_PAD_DIP: f32 = 4.0;
pub const RESULTS_PANEL_BOTTOM_PAD_DIP: f32 = 6.0;

const PADDING_X: f32 = 18.0;
const ICON_BOX_WIDTH: f32 = 28.0;
const TEXT_LEFT: f32 = PADDING_X + ICON_BOX_WIDTH + 10.0;
const CLEAR_BTN_SIZE: f32 = 24.0;
const RESULT_ICON_LEFT: f32 = PADDING_X + 2.0;
const RESULT_ICON_SIZE: f32 = 24.0;
const RESULT_TEXT_LEFT: f32 = RESULT_ICON_LEFT + RESULT_ICON_SIZE + 12.0;
const RESULT_BADGE_WIDTH: f32 = 46.0;
const RESULT_BADGE_HEIGHT: f32 = 18.0;

/// Height of the results panel in DIPs for `result_count` results.
pub fn results_panel_height_dip(result_count: usize) -> f32 {
    if result_count == 0 {
        0.0
    } else {
        let rows = result_count.min(MAX_VISIBLE_RESULTS) as f32;
        RESULTS_PANEL_TOP_PAD_DIP + RESULTS_PANEL_BOTTOM_PAD_DIP + rows * RESULT_ROW_HEIGHT_DIP
    }
}

/// Total window height in DIPs for a given result count (collapsed bar = 98 DIP).
pub fn launcher_height_dip(result_count: usize) -> u32 {
    (TOTAL_LAUNCHER_HEIGHT_DIP as f32 + results_panel_height_dip(result_count)).round() as u32
}

/// Top DIP coordinate of a visible row (relative to the result list, not scroll offset).
pub fn result_row_top_dip(list_row: usize) -> f32 {
    SEARCH_ROW_HEIGHT_DIP + RESULTS_PANEL_TOP_PAD_DIP + list_row as f32 * RESULT_ROW_HEIGHT_DIP
}

fn provider_badge(provider: ProviderId, kind: ResultKind) -> &'static str {
    match (provider, kind) {
        (_, ResultKind::Calculator | ResultKind::CalculatorError) => "CALC",
        (_, ResultKind::Settings) => "SET",
        (_, ResultKind::SettingsEdit) => "EDIT",
        (_, ResultKind::Command) => "CMD",
        (_, ResultKind::File) => "FILE",
        (_, ResultKind::Folder) => "DIR",
        (_, ResultKind::Web) => "WEB",
        (ProviderId::APPLICATIONS, _) => "APP",
        (ProviderId::FILES, _) => "FILE",
        (ProviderId::WEB, _) => "WEB",
        _ => "APP",
    }
}

/// Color palette resolved for dark/light mode and backdrop translucency.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub bg_tint: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub divider: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub selection_bg: D2D1_COLOR_F,
    pub clear_hover_bg: D2D1_COLOR_F,
    pub badge_bg: D2D1_COLOR_F,
}

impl ThemePalette {
    pub fn resolve(dark: bool, backdrop: BackdropMode, dwm_backdrop_supported: bool) -> Self {
        let translucent = dwm_backdrop_supported && backdrop != BackdropMode::Solid;
        if dark {
            Self {
                bg_tint: D2D1_COLOR_F {
                    r: 0.11,
                    g: 0.11,
                    b: 0.13,
                    a: if translucent { 0.72 } else { 0.97 },
                },
                border: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.10,
                },
                divider: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.08,
                },
                text_primary: D2D1_COLOR_F {
                    r: 0.96,
                    g: 0.96,
                    b: 0.98,
                    a: 1.0,
                },
                text_muted: D2D1_COLOR_F {
                    r: 0.65,
                    g: 0.67,
                    b: 0.72,
                    a: 1.0,
                },
                accent: D2D1_COLOR_F {
                    r: 0.38,
                    g: 0.68,
                    b: 1.0,
                    a: 1.0,
                },
                selection_bg: D2D1_COLOR_F {
                    r: 0.38,
                    g: 0.68,
                    b: 1.0,
                    a: 0.32,
                },
                clear_hover_bg: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.10,
                },
                badge_bg: D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 0.07,
                },
            }
        } else {
            Self {
                bg_tint: D2D1_COLOR_F {
                    r: 0.97,
                    g: 0.97,
                    b: 0.99,
                    a: if translucent { 0.78 } else { 0.98 },
                },
                border: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.10,
                },
                divider: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.08,
                },
                text_primary: D2D1_COLOR_F {
                    r: 0.10,
                    g: 0.11,
                    b: 0.13,
                    a: 1.0,
                },
                text_muted: D2D1_COLOR_F {
                    r: 0.42,
                    g: 0.44,
                    b: 0.48,
                    a: 1.0,
                },
                accent: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.42,
                    b: 0.84,
                    a: 1.0,
                },
                selection_bg: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.42,
                    b: 0.84,
                    a: 0.22,
                },
                clear_hover_bg: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.07,
                },
                badge_bg: D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.05,
                },
            }
        }
    }
}

/// Interactive hit-test zones in DIP coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitZone {
    SearchInput,
    ClearButton,
    /// Zero-based index into the full result list (already includes scroll offset).
    ResultRow(usize),
    Outside,
}

/// Holds Direct2D + DirectWrite factories, DC render target, and typography formats.
pub struct LauncherRenderer {
    _d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: ID2D1DCRenderTarget,
    input_format: IDWriteTextFormat,
    footer_format: IDWriteTextFormat,
    badge_format: IDWriteTextFormat,
    result_title_format: IDWriteTextFormat,
    result_subtitle_format: IDWriteTextFormat,
    scroll_x_dip: f32,
    icon_cache: IconCache,
}

impl LauncherRenderer {
    pub fn new(initial_dpi: u32) -> windows::core::Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };

        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            // Software DC target avoids initializing D3D11/DXGI GPU driver heaps (~30+ MB RAM),
            // keeping idle memory tiny while preserving full Direct2D + DirectWrite quality.
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: initial_dpi as f32,
            dpiY: initial_dpi as f32,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };

        let render_target = unsafe { d2d_factory.CreateDCRenderTarget(&rt_props)? };
        unsafe {
            render_target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        let input_format = create_text_format(&dwrite_factory, 19.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let footer_format = create_text_format(&dwrite_factory, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let badge_format = create_text_format(&dwrite_factory, 11.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let result_title_format =
            create_text_format(&dwrite_factory, 14.5, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let result_subtitle_format =
            create_text_format(&dwrite_factory, 11.5, DWRITE_FONT_WEIGHT_NORMAL)?;

        Ok(Self {
            _d2d_factory: d2d_factory,
            dwrite_factory,
            render_target,
            input_format,
            footer_format,
            badge_format,
            result_title_format,
            result_subtitle_format,
            scroll_x_dip: 0.0,
            icon_cache: IconCache::new(),
        })
    }

    /// Number of cached shell icons (diagnostic/test hook).
    pub fn cached_icon_count(&self) -> usize {
        self.icon_cache.len()
    }

    pub fn set_dpi(&self, dpi: u32) {
        let d = dpi.max(BASELINE_DPI) as f32;
        unsafe {
            self.render_target.SetDpi(d, d);
        }
    }

    /// Computes the clear button rectangle in DIPs for a given window width in DIPs.
    pub fn clear_button_rect(width_dip: f32) -> D2D_RECT_F {
        let right = width_dip - PADDING_X;
        let left = right - CLEAR_BTN_SIZE;
        let top = (SEARCH_ROW_HEIGHT_DIP - CLEAR_BTN_SIZE) * 0.5;
        D2D_RECT_F {
            left,
            top,
            right,
            bottom: top + CLEAR_BTN_SIZE,
        }
    }

    pub fn hit_test(
        &self,
        x_dip: f32,
        y_dip: f32,
        width_dip: f32,
        has_text: bool,
        result_count: usize,
        scroll_offset: usize,
    ) -> HitZone {
        if has_text {
            let clear = Self::clear_button_rect(width_dip);
            if x_dip >= clear.left
                && x_dip <= clear.right
                && y_dip >= clear.top
                && y_dip <= clear.bottom
            {
                return HitZone::ClearButton;
            }
        }
        if (0.0..=SEARCH_ROW_HEIGHT_DIP).contains(&y_dip) {
            return HitZone::SearchInput;
        }
        if result_count > 0 && y_dip >= result_row_top_dip(0) {
            let row_float = (y_dip - result_row_top_dip(0)) / RESULT_ROW_HEIGHT_DIP;
            if row_float >= 0.0 {
                let visible = result_count
                    .saturating_sub(scroll_offset)
                    .min(MAX_VISIBLE_RESULTS);
                let row = row_float.floor() as usize;
                if row < visible {
                    return HitZone::ResultRow(scroll_offset + row);
                }
            }
        }
        HitZone::Outside
    }

    /// Hit-tests a DIP x-coordinate inside the search box to a UTF-16 text offset.
    pub fn hit_test_text_offset(&self, input: &SearchInput, x_dip: f32) -> u32 {
        if input.is_empty() {
            return 0;
        }
        let utf16: Vec<u16> = input.text().encode_utf16().collect();
        let Ok(layout) = (unsafe {
            self.dwrite_factory.CreateTextLayout(
                &utf16,
                &self.input_format,
                10_000.0,
                SEARCH_ROW_HEIGHT_DIP,
            )
        }) else {
            return input.cursor_utf16();
        };

        let rel_x = (x_dip - TEXT_LEFT + self.scroll_x_dip).max(0.0);
        let mut is_trailing = windows::core::BOOL(0);
        let mut is_inside = windows::core::BOOL(0);
        let mut metrics = DWRITE_HIT_TEST_METRICS::default();
        if unsafe {
            layout.HitTestPoint(
                rel_x,
                SEARCH_ROW_HEIGHT_DIP * 0.5,
                &raw mut is_trailing,
                &raw mut is_inside,
                &raw mut metrics,
            )
        }
        .is_ok()
        {
            metrics.textPosition
                + if is_trailing.as_bool() {
                    metrics.length
                } else {
                    0
                }
        } else {
            input.cursor_utf16()
        }
    }

    /// Renders a single frame to the Win32 `HDC` bound to `client_rect` (physical pixels).
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        hdc: HDC,
        client_rect: RECT,
        dpi: u32,
        palette: ThemePalette,
        input: &SearchInput,
        caret_visible: bool,
        clear_hovered: bool,
        hotkey_label: &str,
        results: &[SearchResult],
        selected: usize,
        scroll_offset: usize,
        pending: bool,
        file_status: Option<&str>,
        feedback: Option<&str>,
        feedback_is_error: bool,
    ) -> windows::core::Result<()> {
        self.set_dpi(dpi);
        let width_dip = px_to_dip(client_rect.right - client_rect.left, dpi);
        let height_dip = px_to_dip(client_rect.bottom - client_rect.top, dpi);

        unsafe {
            self.render_target.BindDC(hdc, &raw const client_rect)?;
            self.render_target.BeginDraw();
            self.render_target.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));
        }

        let draw_result = self.draw_contents(
            width_dip,
            height_dip,
            dpi,
            palette,
            input,
            caret_visible,
            clear_hovered,
            hotkey_label,
            results,
            selected,
            scroll_offset,
            pending,
            file_status,
            feedback,
            feedback_is_error,
        );

        unsafe {
            self.render_target.EndDraw(None, None)?;
        }
        if draw_result.is_ok() {
            self.draw_result_icons(hdc, client_rect, dpi, results, scroll_offset);
        }
        draw_result
    }

    /// Draws cached shell icons onto the GDI DC after Direct2D has finished its frame.
    fn draw_result_icons(
        &mut self,
        hdc: HDC,
        client_rect: RECT,
        dpi: u32,
        results: &[SearchResult],
        scroll_offset: usize,
    ) {
        let visible = results
            .len()
            .saturating_sub(scroll_offset)
            .min(MAX_VISIBLE_RESULTS);
        if visible == 0 {
            return;
        }
        let scale = dpi_scale(dpi);
        let size_px = (RESULT_ICON_SIZE * scale).round().max(1.0) as i32;
        let x_px = client_rect.left + (RESULT_ICON_LEFT * scale).round() as i32;
        for list_row in 0..visible {
            let result = &results[scroll_offset + list_row];
            let Some(key) = result.icon.as_ref() else {
                continue;
            };
            let Some(hicon) = self.icon_cache.get_or_load(key) else {
                continue;
            };
            let row_top = result_row_top_dip(list_row);
            let y_px = client_rect.top
                + ((row_top + (RESULT_ROW_HEIGHT_DIP - RESULT_ICON_SIZE) * 0.5) * scale).round()
                    as i32;
            unsafe {
                let _ = DrawIconEx(hdc, x_px, y_px, hicon, size_px, size_px, 0, None, DI_NORMAL);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_contents(
        &mut self,
        width_dip: f32,
        height_dip: f32,
        dpi: u32,
        palette: ThemePalette,
        input: &SearchInput,
        caret_visible: bool,
        clear_hovered: bool,
        hotkey_label: &str,
        results: &[SearchResult],
        selected: usize,
        scroll_offset: usize,
        pending: bool,
        file_status: Option<&str>,
        feedback: Option<&str>,
        feedback_is_error: bool,
    ) -> windows::core::Result<()> {
        let rt = &self.render_target;
        let bg_brush = create_brush(rt, palette.bg_tint)?;
        let border_brush = create_brush(rt, palette.border)?;
        let divider_brush = create_brush(rt, palette.divider)?;
        let primary_brush = create_brush(rt, palette.text_primary)?;
        let muted_brush = create_brush(rt, palette.text_muted)?;
        let accent_brush = create_brush(rt, palette.accent)?;
        let selection_brush = create_brush(rt, palette.selection_bg)?;

        let full_rect = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: width_dip,
            bottom: height_dip,
        };
        let border_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: width_dip - 0.5,
                bottom: height_dip - 0.5,
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };

        unsafe {
            rt.FillRectangle(&full_rect, &bg_brush);
            rt.DrawRoundedRectangle(&border_rect, &border_brush, 1.0, None);

            // Search magnifier icon (crisp vector geometry).
            let cx = PADDING_X + 10.0;
            let cy = SEARCH_ROW_HEIGHT_DIP * 0.5 - 1.5;
            let ellipse = D2D1_ELLIPSE {
                point: Vector2 { x: cx, y: cy },
                radiusX: 7.5,
                radiusY: 7.5,
            };
            rt.DrawEllipse(&ellipse, &accent_brush, 1.9, None);
            rt.DrawLine(
                Vector2 {
                    x: cx + 5.4,
                    y: cy + 5.4,
                },
                Vector2 {
                    x: cx + 10.8,
                    y: cy + 10.8,
                },
                &accent_brush,
                2.0,
                None,
            );
        }

        // Compute text viewport excluding clear button when non-empty.
        let clear_rect = Self::clear_button_rect(width_dip);
        let text_right = if input.is_empty() {
            width_dip - PADDING_X
        } else {
            clear_rect.left - 8.0
        };
        let viewport_w = (text_right - TEXT_LEFT).max(40.0);

        if input.is_empty() {
            self.scroll_x_dip = 0.0;
            let placeholder: Vec<u16> = "Search RuToys...".encode_utf16().collect();
            let layout = unsafe {
                self.dwrite_factory.CreateTextLayout(
                    &placeholder,
                    &self.input_format,
                    viewport_w,
                    SEARCH_ROW_HEIGHT_DIP,
                )?
            };
            unsafe {
                rt.DrawTextLayout(
                    Vector2 {
                        x: TEXT_LEFT,
                        y: 0.0,
                    },
                    &layout,
                    &muted_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );
            }

            if caret_visible {
                let caret_top = SEARCH_ROW_HEIGHT_DIP * 0.5 - 12.0;
                unsafe {
                    rt.DrawLine(
                        Vector2 {
                            x: TEXT_LEFT + 0.5,
                            y: caret_top,
                        },
                        Vector2 {
                            x: TEXT_LEFT + 0.5,
                            y: caret_top + 24.0,
                        },
                        &accent_brush,
                        1.6,
                        None,
                    );
                }
            }
        } else {
            let utf16: Vec<u16> = input.text().encode_utf16().collect();
            let layout: IDWriteTextLayout = unsafe {
                self.dwrite_factory.CreateTextLayout(
                    &utf16,
                    &self.input_format,
                    10_000.0,
                    SEARCH_ROW_HEIGHT_DIP,
                )?
            };

            let mut caret_x = 0.0f32;
            let mut caret_y = 0.0f32;
            let mut hit_metrics = DWRITE_HIT_TEST_METRICS::default();
            unsafe {
                layout.HitTestTextPosition(
                    input.cursor_utf16(),
                    false,
                    &raw mut caret_x,
                    &raw mut caret_y,
                    &raw mut hit_metrics,
                )?;
            }

            // Keep caret smoothly inside viewport.
            if caret_x - self.scroll_x_dip > viewport_w - 4.0 {
                self.scroll_x_dip = caret_x - (viewport_w - 4.0);
            } else if caret_x - self.scroll_x_dip < 0.0 {
                self.scroll_x_dip = (caret_x - 16.0).max(0.0);
            }

            let clip_rect = D2D_RECT_F {
                left: TEXT_LEFT,
                top: 4.0,
                right: text_right,
                bottom: SEARCH_ROW_HEIGHT_DIP - 4.0,
            };

            unsafe {
                rt.PushAxisAlignedClip(&clip_rect, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

                if let Some((sel_start, sel_len)) = input.selection_utf16() {
                    let mut range_metrics = vec![DWRITE_HIT_TEST_METRICS::default(); 8];
                    let mut actual_count = 0u32;
                    let origin_x = TEXT_LEFT - self.scroll_x_dip;
                    let mut hit_res = layout.HitTestTextRange(
                        sel_start,
                        sel_len,
                        origin_x,
                        0.0,
                        Some(&mut range_metrics),
                        &raw mut actual_count,
                    );
                    if hit_res.is_err() && actual_count as usize > range_metrics.len() {
                        range_metrics
                            .resize(actual_count as usize, DWRITE_HIT_TEST_METRICS::default());
                        hit_res = layout.HitTestTextRange(
                            sel_start,
                            sel_len,
                            origin_x,
                            0.0,
                            Some(&mut range_metrics),
                            &raw mut actual_count,
                        );
                    }
                    if hit_res.is_ok() {
                        let count = (actual_count as usize).min(range_metrics.len());
                        for m in &range_metrics[..count] {
                            let sel_rect = D2D_RECT_F {
                                left: m.left,
                                top: SEARCH_ROW_HEIGHT_DIP * 0.5 - 13.0,
                                right: m.left + m.width,
                                bottom: SEARCH_ROW_HEIGHT_DIP * 0.5 + 13.0,
                            };
                            rt.FillRectangle(&sel_rect, &selection_brush);
                        }
                    }
                }

                rt.DrawTextLayout(
                    Vector2 {
                        x: TEXT_LEFT - self.scroll_x_dip,
                        y: 0.0,
                    },
                    &layout,
                    &primary_brush,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP,
                );

                if caret_visible {
                    let draw_x = TEXT_LEFT - self.scroll_x_dip + caret_x;
                    let caret_top = SEARCH_ROW_HEIGHT_DIP * 0.5 - 12.0;
                    rt.DrawLine(
                        Vector2 {
                            x: draw_x,
                            y: caret_top,
                        },
                        Vector2 {
                            x: draw_x,
                            y: caret_top + 24.0,
                        },
                        &accent_brush,
                        1.6,
                        None,
                    );
                }

                rt.PopAxisAlignedClip();
            }

            // Clear button ("×")
            if clear_hovered {
                let hover_bg = create_brush(rt, palette.clear_hover_bg)?;
                let rounded = D2D1_ROUNDED_RECT {
                    rect: clear_rect,
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                unsafe {
                    rt.FillRoundedRectangle(&rounded, &hover_bg);
                }
            }
            let cx = (clear_rect.left + clear_rect.right) * 0.5;
            let cy = (clear_rect.top + clear_rect.bottom) * 0.5;
            let arm = 4.5;
            unsafe {
                rt.DrawLine(
                    Vector2 {
                        x: cx - arm,
                        y: cy - arm,
                    },
                    Vector2 {
                        x: cx + arm,
                        y: cy + arm,
                    },
                    &muted_brush,
                    1.5,
                    None,
                );
                rt.DrawLine(
                    Vector2 {
                        x: cx + arm,
                        y: cy - arm,
                    },
                    Vector2 {
                        x: cx - arm,
                        y: cy + arm,
                    },
                    &muted_brush,
                    1.5,
                    None,
                );
            }
        }

        // Divider below the search box.
        unsafe {
            rt.DrawLine(
                Vector2 {
                    x: PADDING_X,
                    y: SEARCH_ROW_HEIGHT_DIP,
                },
                Vector2 {
                    x: width_dip - PADDING_X,
                    y: SEARCH_ROW_HEIGHT_DIP,
                },
                &divider_brush,
                1.0,
                None,
            );
        }

        // Result rows (bounded to MAX_VISIBLE_RESULTS, scrolled by scroll_offset).
        let visible_results = results
            .len()
            .saturating_sub(scroll_offset)
            .min(MAX_VISIBLE_RESULTS);
        if visible_results > 0 {
            let badge_bg_brush = create_brush(rt, palette.badge_bg)?;
            let badge_left = width_dip - PADDING_X - RESULT_BADGE_WIDTH;
            let text_right = badge_left - 10.0;
            let text_width = (text_right - RESULT_TEXT_LEFT).max(60.0);
            for list_row in 0..visible_results {
                let result_index = scroll_offset + list_row;
                let result = &results[result_index];
                let row_top = result_row_top_dip(list_row);
                let is_selected = result_index == selected;

                if is_selected {
                    let highlight = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: 8.0,
                            top: row_top + 1.0,
                            right: width_dip - 8.0,
                            bottom: row_top + RESULT_ROW_HEIGHT_DIP - 1.0,
                        },
                        radiusX: 6.0,
                        radiusY: 6.0,
                    };
                    unsafe {
                        rt.FillRoundedRectangle(&highlight, &selection_brush);
                    }
                }

                let icon_top = row_top + (RESULT_ROW_HEIGHT_DIP - RESULT_ICON_SIZE) * 0.5;
                let icon_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: RESULT_ICON_LEFT,
                        top: icon_top,
                        right: RESULT_ICON_LEFT + RESULT_ICON_SIZE,
                        bottom: icon_top + RESULT_ICON_SIZE,
                    },
                    radiusX: 6.0,
                    radiusY: 6.0,
                };
                unsafe {
                    rt.FillRoundedRectangle(&icon_rect, &badge_bg_brush);
                }

                let badge_top = row_top + (RESULT_ROW_HEIGHT_DIP - RESULT_BADGE_HEIGHT) * 0.5;
                let badge_rect = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F {
                        left: badge_left,
                        top: badge_top,
                        right: badge_left + RESULT_BADGE_WIDTH,
                        bottom: badge_top + RESULT_BADGE_HEIGHT,
                    },
                    radiusX: 5.0,
                    radiusY: 5.0,
                };
                unsafe {
                    rt.FillRoundedRectangle(&badge_rect, &badge_bg_brush);
                }
                let badge_label = provider_badge(result.provider, result.kind);
                let badge_text: Vec<u16> = badge_label.encode_utf16().collect();
                let badge_layout = unsafe {
                    self.dwrite_factory.CreateTextLayout(
                        &badge_text,
                        &self.badge_format,
                        RESULT_BADGE_WIDTH,
                        RESULT_BADGE_HEIGHT,
                    )?
                };
                let badge_text_x = badge_left
                    + (RESULT_BADGE_WIDTH - badge_label.chars().count() as f32 * 6.4) * 0.5;
                unsafe {
                    rt.DrawTextLayout(
                        Vector2 {
                            x: badge_text_x,
                            y: badge_top,
                        },
                        &badge_layout,
                        &muted_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }

                let title_u16: Vec<u16> = result.title.encode_utf16().collect();
                let title_layout = unsafe {
                    self.dwrite_factory.CreateTextLayout(
                        &title_u16,
                        &self.result_title_format,
                        text_width,
                        21.0,
                    )?
                };
                let subtitle_u16: Vec<u16> = result.subtitle.encode_utf16().collect();
                let subtitle_layout = unsafe {
                    self.dwrite_factory.CreateTextLayout(
                        &subtitle_u16,
                        &self.result_subtitle_format,
                        text_width,
                        17.0,
                    )?
                };
                unsafe {
                    rt.DrawTextLayout(
                        Vector2 {
                            x: RESULT_TEXT_LEFT,
                            y: row_top + 3.0,
                        },
                        &title_layout,
                        &primary_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                    rt.DrawTextLayout(
                        Vector2 {
                            x: RESULT_TEXT_LEFT,
                            y: row_top + 24.0,
                        },
                        &subtitle_layout,
                        &muted_brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }
            }
        }

        // Footer divider + status line (always pinned to the bottom 34 DIPs).
        let footer_top = height_dip - FOOTER_HEIGHT_DIP;
        unsafe {
            rt.DrawLine(
                Vector2 {
                    x: PADDING_X,
                    y: footer_top,
                },
                Vector2 {
                    x: width_dip - PADDING_X,
                    y: footer_top,
                },
                &divider_brush,
                1.0,
                None,
            );
        }

        let scale_pct = ((dpi as f32 / 96.0) * 100.0).round() as u32;
        let engine_status = if pending {
            "Searching…"
        } else if results.is_empty() {
            "Search Ready"
        } else {
            "Results"
        };
        let detail = if let Some(message) = feedback {
            message.to_string()
        } else if let Some(index_status) = file_status {
            format!("{index_status} · {engine_status}")
        } else {
            engine_status.to_string()
        };
        let status = format!(
            "{hotkey_label} Toggle   ·   Esc Hide   ·   {detail}   ·   {scale_pct}% DPI ({dpi})"
        );
        let status_u16: Vec<u16> = status.encode_utf16().collect();
        let status_layout = unsafe {
            self.dwrite_factory.CreateTextLayout(
                &status_u16,
                &self.footer_format,
                (width_dip - PADDING_X * 2.0 - 92.0).max(60.0),
                FOOTER_HEIGHT_DIP,
            )?
        };
        let status_brush = if feedback_is_error {
            &primary_brush
        } else {
            &muted_brush
        };
        unsafe {
            rt.DrawTextLayout(
                Vector2 {
                    x: PADDING_X,
                    y: footer_top,
                },
                &status_layout,
                status_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }

        // Right-aligned RuToys version pill
        let badge_brush = create_brush(rt, palette.badge_bg)?;
        let badge_rect = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: width_dip - PADDING_X - 78.0,
                top: footer_top + 6.0,
                right: width_dip - PADDING_X,
                bottom: height_dip - 6.0,
            },
            radiusX: 5.0,
            radiusY: 5.0,
        };
        let badge_text: Vec<u16> = "RuToys 0.1".encode_utf16().collect();
        let badge_layout = unsafe {
            self.dwrite_factory.CreateTextLayout(
                &badge_text,
                &self.badge_format,
                78.0,
                FOOTER_HEIGHT_DIP - 12.0,
            )?
        };
        unsafe {
            rt.FillRoundedRectangle(&badge_rect, &badge_brush);
            rt.DrawTextLayout(
                Vector2 {
                    x: badge_rect.rect.left + 8.0,
                    y: badge_rect.rect.top,
                },
                &badge_layout,
                &muted_brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }

        Ok(())
    }
}

fn create_text_format(
    factory: &IDWriteFactory,
    size_dip: f32,
    weight: DWRITE_FONT_WEIGHT,
) -> windows::core::Result<IDWriteTextFormat> {
    let format = unsafe {
        factory.CreateTextFormat(
            w!("Segoe UI Variable"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_dip,
            w!("en-us"),
        )?
    };
    unsafe {
        format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        let _ = format;
    }
    let _ = DWRITE_MEASURING_MODE_NATURAL;
    Ok(format)
}

fn create_brush(
    rt: &ID2D1DCRenderTarget,
    color: D2D1_COLOR_F,
) -> windows::core::Result<ID2D1SolidColorBrush> {
    unsafe { rt.CreateSolidColorBrush(&color, None) }
}
