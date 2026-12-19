//! Direct2D/DirectWrite renderer and shared layout/hit-testing for the settings window.

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows::core::w;
use windows_numerics::Vector2;

use crate::launcher::renderer::ThemePalette;
use crate::settings::BackdropMode;
use crate::system::monitor::px_to_dip;

use super::model::{
    Control, ControlKind, SettingsSection, SettingsUiModel,
};

pub const SIDEBAR_WIDTH_DIP: f32 = 210.0;
pub const HEADER_HEIGHT_DIP: f32 = 78.0;
pub const FOOTER_HEIGHT_DIP: f32 = 56.0;
pub const MIN_WINDOW_WIDTH_DIP: f32 = 820.0;
pub const MIN_WINDOW_HEIGHT_DIP: f32 = 540.0;
const SIDEBAR_TOP_DIP: f32 = 22.0;
const SIDEBAR_ITEM_HEIGHT_DIP: f32 = 38.0;
const CONTENT_PADDING_LEFT_DIP: f32 = 28.0;
const CONTENT_PADDING_RIGHT_DIP: f32 = 24.0;
const INFO_ROW_HEIGHT_DIP: f32 = 34.0;
const BUTTON_ROW_HEIGHT_DIP: f32 = 62.0;
const INTERACTIVE_ROW_HEIGHT_DIP: f32 = 82.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsHit {
    Section(SettingsSection),
    Control(usize),
    Apply,
    Revert,
    None,
}

#[derive(Debug, Clone)]
pub struct RowLayout {
    pub control: Control,
    pub interactive_index: Option<usize>,
    pub top: f32,
    pub height: f32,
    /// Widget/interaction rectangle in window DIP coordinates.
    pub widget_rect: D2D_RECT_F,
}

pub struct SettingsLayout {
    pub rows: Vec<RowLayout>,
    pub apply_rect: D2D_RECT_F,
    pub revert_rect: D2D_RECT_F,
    pub content_width: f32,
}

/// Computes control row positions and widget rectangles for the current model,
/// window size and scroll offset. Shared by painting and hit-testing.
pub fn compute_layout(
    model: &SettingsUiModel,
    width_dip: f32,
    height_dip: f32,
) -> SettingsLayout {
    let content_left = SIDEBAR_WIDTH_DIP + CONTENT_PADDING_LEFT_DIP;
    let content_right = (width_dip - CONTENT_PADDING_RIGHT_DIP).max(content_left + 200.0);
    let content_width = content_right - content_left;
    let widget_width = (content_width * 0.42).clamp(180.0, 300.0);
    let widget_left = content_right - widget_width;

    let controls = model.controls();
    let mut rows = Vec::with_capacity(controls.len());
    let mut interactive = 0usize;
    let mut y = HEADER_HEIGHT_DIP + 8.0 - model.scroll_offset_dip();

    for control in controls {
        let (height, is_interactive) = match control.kind {
            ControlKind::Info(_, _) => (INFO_ROW_HEIGHT_DIP, false),
            ControlKind::Button(_) => (BUTTON_ROW_HEIGHT_DIP, true),
            _ => (INTERACTIVE_ROW_HEIGHT_DIP, true),
        };
        let interactive_index = is_interactive.then_some(interactive);
        if is_interactive {
            interactive += 1;
        }
        let widget_rect = match control.kind {
            ControlKind::Info(_, _) => D2D_RECT_F {
                left: content_left,
                top: y,
                right: content_right,
                bottom: y + height,
            },
            ControlKind::Button(_) => D2D_RECT_F {
                left: content_left,
                top: y + 8.0,
                right: (content_left + 250.0).min(content_right - 40.0),
                bottom: y + 42.0,
            },
            ControlKind::Toggle(_) | ControlKind::Cycle(_) => D2D_RECT_F {
                left: widget_left,
                top: y + 18.0,
                right: content_right,
                bottom: y + height - 16.0,
            },
            ControlKind::Text(_) | ControlKind::Number(_) => D2D_RECT_F {
                left: widget_left,
                top: y + 16.0,
                right: content_right,
                bottom: y + 48.0,
            },
        };
        rows.push(RowLayout {
            control,
            interactive_index,
            top: y,
            height,
            widget_rect,
        });
        y += height;
    }

    let footer_top = (height_dip - FOOTER_HEIGHT_DIP).max(HEADER_HEIGHT_DIP);
    let apply_rect = D2D_RECT_F {
        left: content_right - 196.0,
        top: footer_top + 12.0,
        right: content_right - 104.0,
        bottom: footer_top + 44.0,
    };
    let revert_rect = D2D_RECT_F {
        left: content_right - 96.0,
        top: footer_top + 12.0,
        right: content_right,
        bottom: footer_top + 44.0,
    };
    SettingsLayout {
        rows,
        apply_rect,
        revert_rect,
        content_width,
    }
}

/// Sidebar item index at `y_dip`, if any.
pub fn sidebar_section_at(y_dip: f32) -> Option<SettingsSection> {
    if y_dip < SIDEBAR_TOP_DIP {
        return None;
    }
    let index = ((y_dip - SIDEBAR_TOP_DIP) / SIDEBAR_ITEM_HEIGHT_DIP).floor() as usize;
    if index < SettingsSection::ALL.len() {
        Some(SettingsSection::from_index(index))
    } else {
        None
    }
}

pub fn sidebar_item_rect(index: usize) -> D2D_RECT_F {
    let top = SIDEBAR_TOP_DIP + index as f32 * SIDEBAR_ITEM_HEIGHT_DIP;
    D2D_RECT_F {
        left: 10.0,
        top: top + 2.0,
        right: SIDEBAR_WIDTH_DIP - 10.0,
        bottom: top + SIDEBAR_ITEM_HEIGHT_DIP - 2.0,
    }
}

fn in_rect(rect: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
}

/// Hit-tests a window-local DIP point against sections, controls and footer buttons.
pub fn hit_test(
    model: &SettingsUiModel,
    width_dip: f32,
    height_dip: f32,
    x_dip: f32,
    y_dip: f32,
) -> SettingsHit {
    let layout = compute_layout(model, width_dip, height_dip);
    if x_dip <= SIDEBAR_WIDTH_DIP {
        return sidebar_section_at(y_dip)
            .map(SettingsHit::Section)
            .unwrap_or(SettingsHit::None);
    }
    if in_rect(layout.apply_rect, x_dip, y_dip) {
        return SettingsHit::Apply;
    }
    if in_rect(layout.revert_rect, x_dip, y_dip) {
        return SettingsHit::Revert;
    }
    let footer_top = (height_dip - FOOTER_HEIGHT_DIP).max(HEADER_HEIGHT_DIP);
    if y_dip >= footer_top {
        return SettingsHit::None;
    }
    for row in &layout.rows {
        if let Some(index) = row.interactive_index {
            let row_top = row.top;
            let row_bottom = row.top + row.height;
            if y_dip >= row_top && y_dip <= row_bottom {
                let content_left = SIDEBAR_WIDTH_DIP + CONTENT_PADDING_LEFT_DIP;
                if x_dip >= content_left {
                    return SettingsHit::Control(index);
                }
            }
        }
    }
    SettingsHit::None
}

/// Direct2D/DirectWrite renderer for the settings window.
pub struct SettingsRenderer {
    _d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    render_target: ID2D1DCRenderTarget,
    title_format: IDWriteTextFormat,
    section_format: IDWriteTextFormat,
    label_format: IDWriteTextFormat,
    desc_format: IDWriteTextFormat,
    widget_format: IDWriteTextFormat,
    button_format: IDWriteTextFormat,
    info_format: IDWriteTextFormat,
}

impl SettingsRenderer {
    pub fn new(initial_dpi: u32) -> windows::core::Result<Self> {
        let d2d_factory: ID2D1Factory =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite_factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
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

        let title_format = text_format(&dwrite_factory, 22.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
        let section_format = text_format(&dwrite_factory, 13.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;
        let label_format = text_format(&dwrite_factory, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
        let desc_format = text_format(&dwrite_factory, 11.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;
        let widget_format = text_format(&dwrite_factory, 13.0, DWRITE_FONT_WEIGHT_NORMAL, false)?;
        let button_format = text_format(&dwrite_factory, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, true)?;
        let info_format = text_format(&dwrite_factory, 12.5, DWRITE_FONT_WEIGHT_NORMAL, false)?;

        Ok(Self {
            _d2d_factory: d2d_factory,
            dwrite_factory,
            render_target,
            title_format,
            section_format,
            label_format,
            desc_format,
            widget_format,
            button_format,
            info_format,
        })
    }

    pub fn set_dpi(&self, dpi: u32) {
        let d = dpi.max(96) as f32;
        unsafe {
            self.render_target.SetDpi(d, d);
        }
    }

    pub fn paint(
        &mut self,
        hdc: HDC,
        client_rect: RECT,
        dpi: u32,
        model: &SettingsUiModel,
        dark: bool,
    ) -> windows::core::Result<()> {
        self.set_dpi(dpi);
        let width_dip = px_to_dip(client_rect.right - client_rect.left, dpi);
        let height_dip = px_to_dip(client_rect.bottom - client_rect.top, dpi);
        let palette = ThemePalette::resolve(dark, BackdropMode::Solid, false);

        let bg = D2D1_COLOR_F {
            r: if dark { 0.10 } else { 0.965 },
            g: if dark { 0.10 } else { 0.965 },
            b: if dark { 0.12 } else { 0.975 },
            a: 1.0,
        };
        let sidebar_bg = D2D1_COLOR_F {
            r: if dark { 0.075 } else { 0.925 },
            g: if dark { 0.075 } else { 0.925 },
            b: if dark { 0.09 } else { 0.94 },
            a: 1.0,
        };
        let field_bg = D2D1_COLOR_F {
            r: if dark { 0.16 } else { 1.0 },
            g: if dark { 0.16 } else { 1.0 },
            b: if dark { 0.19 } else { 1.0 },
            a: 1.0,
        };
        let error_color = D2D1_COLOR_F {
            r: 0.93,
            g: 0.36,
            b: 0.36,
            a: 1.0,
        };
        let success_color = D2D1_COLOR_F {
            r: 0.36,
            g: 0.78,
            b: 0.52,
            a: 1.0,
        };

        let rt = self.render_target.clone();
        unsafe {
            rt.BindDC(hdc, &raw const client_rect)?;
            rt.BeginDraw();
            rt.Clear(Some(&bg));
        }
        let result = self.draw_contents(
            width_dip,
            height_dip,
            model,
            &palette,
            bg,
            sidebar_bg,
            field_bg,
            error_color,
            success_color,
        );
        unsafe {
            let end = rt.EndDraw(None, None);
            if result.is_ok() {
                end?;
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_contents(
        &mut self,
        width_dip: f32,
        height_dip: f32,
        model: &SettingsUiModel,
        palette: &ThemePalette,
        bg: D2D1_COLOR_F,
        sidebar_bg: D2D1_COLOR_F,
        field_bg: D2D1_COLOR_F,
        error_color: D2D1_COLOR_F,
        success_color: D2D1_COLOR_F,
    ) -> windows::core::Result<()> {
        let rt = &self.render_target;
        let _bg_brush = brush(rt, bg)?;
        let sidebar_brush = brush(rt, sidebar_bg)?;
        let primary_brush = brush(rt, palette.text_primary)?;
        let muted_brush = brush(rt, palette.text_muted)?;
        let accent_brush = brush(rt, palette.accent)?;
        let selection_brush = brush(rt, palette.selection_bg)?;
        let divider_brush = brush(rt, palette.divider)?;
        let border_brush = brush(rt, palette.border)?;
        let field_brush = brush(rt, field_bg)?;
        let error_brush = brush(rt, error_color)?;
        let success_brush = brush(rt, success_color)?;

        unsafe {
            rt.FillRectangle(
                &D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: SIDEBAR_WIDTH_DIP,
                    bottom: height_dip,
                },
                &sidebar_brush,
            );
            rt.DrawLine(
                Vector2 { x: SIDEBAR_WIDTH_DIP, y: 0.0 },
                Vector2 { x: SIDEBAR_WIDTH_DIP, y: height_dip },
                &divider_brush,
                1.0,
                None,
            );
            // Header underline
            rt.DrawLine(
                Vector2 { x: SIDEBAR_WIDTH_DIP, y: HEADER_HEIGHT_DIP },
                Vector2 { x: width_dip, y: HEADER_HEIGHT_DIP },
                &divider_brush,
                1.0,
                None,
            );
            // Footer divider
            let footer_top = (height_dip - FOOTER_HEIGHT_DIP).max(HEADER_HEIGHT_DIP);
            rt.DrawLine(
                Vector2 { x: SIDEBAR_WIDTH_DIP, y: footer_top },
                Vector2 { x: width_dip, y: footer_top },
                &divider_brush,
                1.0,
                None,
            );
        }

        // Sidebar header + sections
        self.draw_text(
            "RuToys",
            18.0,
            24.0,
            SIDEBAR_WIDTH_DIP - 32.0,
            26.0,
            15.0,
            &primary_brush,
            0,
        )?;
        for (index, section) in SettingsSection::ALL.iter().enumerate() {
            let rect = sidebar_item_rect(index);
            let selected = *section == model.section();
            unsafe {
                if selected {
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect,
                            radiusX: 6.0,
                            radiusY: 6.0,
                        },
                        &selection_brush,
                    );
                    rt.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: rect.left,
                                top: rect.top + 6.0,
                                right: rect.left + 3.0,
                                bottom: rect.bottom - 6.0,
                            },
                            radiusX: 1.5,
                            radiusY: 1.5,
                        },
                        &accent_brush,
                    );
                }
            }
            self.draw_text(
                section.label(),
                rect.left + 14.0,
                rect.top,
                (rect.right - rect.left - 20.0).max(10.0),
                rect.bottom - rect.top,
                13.5,
                if selected {
                    &primary_brush
                } else {
                    &muted_brush
                },
                1,
            )?;
        }

        // Header title
        let content_left = SIDEBAR_WIDTH_DIP + CONTENT_PADDING_LEFT_DIP;
        let content_right = (width_dip - CONTENT_PADDING_RIGHT_DIP).max(content_left + 200.0);
        self.draw_text(
            model.section().label(),
            content_left,
            16.0,
            content_right - content_left,
            34.0,
            22.0,
            &primary_brush,
            0,
        )?;
        self.draw_text(
            "Changes are validated before applying and saved atomically to settings.toml",
            content_left,
            48.0,
            content_right - content_left,
            22.0,
            11.5,
            &muted_brush,
            1,
        )?;

        // Content rows clipped between header and footer
        let footer_top = (height_dip - FOOTER_HEIGHT_DIP).max(HEADER_HEIGHT_DIP);
        let layout = compute_layout(model, width_dip, height_dip);
        unsafe {
            rt.PushAxisAlignedClip(
                &D2D_RECT_F {
                    left: SIDEBAR_WIDTH_DIP,
                    top: HEADER_HEIGHT_DIP,
                    right: width_dip,
                    bottom: footer_top,
                },
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        let focused = model.focused_index_clamped();
        for row in &layout.rows {
            match &row.control.kind {
                ControlKind::Info(label, value) => {
                    self.draw_text(
                        label,
                        content_left,
                        row.top,
                        190.0,
                        row.height,
                        12.0,
                        &muted_brush,
                        1,
                    )?;
                    self.draw_text(
                        value,
                        content_left + 196.0,
                        row.top,
                        (content_right - content_left - 196.0).max(80.0),
                        row.height,
                        12.5,
                        &primary_brush,
                        0,
                    )?;
                }
                ControlKind::Button(_) => {
                    let rect = row.widget_rect;
                    let is_focused = row.interactive_index == Some(focused);
                    unsafe {
                        if is_focused {
                            rt.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                                &selection_brush,
                            );
                        }
                        rt.FillRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                            &field_brush,
                        );
                        rt.DrawRoundedRectangle(
                            &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                            if is_focused { &accent_brush } else { &border_brush },
                            if is_focused { 1.6 } else { 1.0 },
                            None,
                        );
                    }
                    self.draw_text_centered(
                        &row.control.label,
                        rect,
                        &primary_brush,
                        13.0,
                    )?;
                    self.draw_text(
                        &row.control.description,
                        (rect.right + 14.0).min(content_right - 80.0),
                        row.top + 8.0,
                        (content_right - rect.right - 14.0).max(60.0),
                        34.0,
                        11.5,
                        &muted_brush,
                        2,
                    )?;
                }
                kind => {
                    let is_focused = row.interactive_index == Some(focused);
                    if is_focused {
                        unsafe {
                            rt.FillRoundedRectangle(
                                &D2D1_ROUNDED_RECT {
                                    rect: D2D_RECT_F {
                                        left: content_left - 10.0,
                                        top: row.top + 4.0,
                                        right: content_right + 8.0,
                                        bottom: row.top + row.height - 4.0,
                                    },
                                    radiusX: 7.0,
                                    radiusY: 7.0,
                                },
                                &selection_brush,
                            );
                        }
                    }
                    let label_width = (row.widget_rect.left - content_left - 14.0).max(100.0);
                    self.draw_text(
                        &row.control.label,
                        content_left,
                        row.top + 14.0,
                        label_width,
                        24.0,
                        14.0,
                        &primary_brush,
                        0,
                    )?;
                    self.draw_text(
                        &row.control.description,
                        content_left,
                        row.top + 38.0,
                        label_width,
                        row.height - 44.0,
                        11.2,
                        &muted_brush,
                        2,
                    )?;

                    match kind {
                        ControlKind::Toggle(field) => {
                            self.draw_toggle(
                                row.widget_rect,
                                model.toggle_value(*field),
                                &field_brush,
                                &accent_brush,
                                &border_brush,
                            )?;
                        }
                        ControlKind::Cycle(field) => {
                            let rect = row.widget_rect;
                            unsafe {
                                rt.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                                    &field_brush,
                                );
                                rt.DrawRoundedRectangle(
                                    &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                                    if is_focused { &accent_brush } else { &border_brush },
                                    if is_focused { 1.6 } else { 1.0 },
                                    None,
                                );
                            }
                            let value = model.cycle_value(*field);
                            self.draw_text(
                                &format!("‹  {value}  ›"),
                                rect.left + 12.0,
                                rect.top,
                                (rect.right - rect.left - 24.0).max(40.0),
                                rect.bottom - rect.top,
                                13.0,
                                &primary_brush,
                                1,
                            )?;
                        }
                        ControlKind::Text(field) | ControlKind::Number(field) => {
                            let rect = row.widget_rect;
                            let error = model.field_error(*field).is_some();
                            unsafe {
                                rt.FillRoundedRectangle(
                                    &D2D1_ROUNDED_RECT { rect, radiusX: 5.0, radiusY: 5.0 },
                                    &field_brush,
                                );
                                rt.DrawRoundedRectangle(
                                    &D2D1_ROUNDED_RECT { rect, radiusX: 5.0, radiusY: 5.0 },
                                    if error {
                                        &error_brush
                                    } else if is_focused {
                                        &accent_brush
                                    } else {
                                        &border_brush
                                    },
                                    if error || is_focused { 1.6 } else { 1.0 },
                                    None,
                                );
                            }
                            let value = model.text_value(*field);
                            let inner_width = (rect.right - rect.left - 16.0).max(20.0);
                            // Show the tail when editing long text so the caret end is visible.
                            let display = truncate_tail(&value, inner_width, 13.0);
                            self.draw_text(
                                &display,
                                rect.left + 8.0,
                                rect.top,
                                inner_width,
                                rect.bottom - rect.top,
                                13.0,
                                &primary_brush,
                                1,
                            )?;
                            if let Some(err) = model.field_error(*field) {
                                self.draw_text(
                                    err,
                                    content_left,
                                    row.top + row.height - 22.0,
                                    content_right - content_left,
                                    18.0,
                                    10.5,
                                    &error_brush,
                                    1,
                                )?;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        unsafe {
            rt.PopAxisAlignedClip();
        }

        // Scrollbar hint
        let content_height = model.estimated_content_height_dip().max(1.0);
        let view_h = (footer_top - HEADER_HEIGHT_DIP).max(1.0);
        if content_height > view_h {
            let track_h = view_h - 12.0;
            let thumb_h = (view_h / content_height * track_h).max(28.0);
            let max_scroll = (content_height - view_h).max(1.0);
            let thumb_top = HEADER_HEIGHT_DIP
                + 6.0
                + (model.scroll_offset_dip() / max_scroll).clamp(0.0, 1.0) * (track_h - thumb_h);
            let rect = D2D_RECT_F {
                left: width_dip - 7.0,
                top: thumb_top,
                right: width_dip - 3.0,
                bottom: thumb_top + thumb_h,
            };
            unsafe {
                rt.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect, radiusX: 2.0, radiusY: 2.0 },
                    &border_brush,
                );
            }
        }

        // Footer buttons
        self.draw_button(model, layout.apply_rect, "Apply", true, model, &accent_brush, &field_brush, &primary_brush)?;
        self.draw_button(model, layout.revert_rect, "Revert", false, model, &accent_brush, &field_brush, &primary_brush)?;

        // Status line in footer left side
        if let Some(status) = model.status().text.as_deref() {
            let brush = if model.status().is_error {
                &error_brush
            } else {
                &success_brush
            };
            self.draw_text(
                status,
                content_left,
                footer_top + 12.0,
                (layout.revert_rect.left - content_left - 12.0).max(80.0),
                32.0,
                11.5,
                brush,
                2,
            )?;
        } else {
            let dirty_hint = if model.is_dirty() {
                "Unsaved changes"
            } else {
                "All changes saved"
            };
            self.draw_text(
                dirty_hint,
                content_left,
                footer_top + 12.0,
                (layout.revert_rect.left - content_left - 12.0).max(80.0),
                32.0,
                11.5,
                &muted_brush,
                1,
            )?;
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_button(
        &self,
        _model: &SettingsUiModel,
        rect: D2D_RECT_F,
        label: &str,
        primary: bool,
        _m: &SettingsUiModel,
        accent_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        field_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        primary_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    ) -> windows::core::Result<()> {
        let rt = &self.render_target;
        unsafe {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                if primary { accent_brush } else { field_brush },
            );
            if !primary {
                rt.DrawRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect, radiusX: 6.0, radiusY: 6.0 },
                    primary_brush,
                    0.8,
                    None,
                );
            }
        }
        let text_brush = if primary {
            brush(rt, D2D1_COLOR_F { r: 0.06, g: 0.06, b: 0.08, a: 1.0 })?
        } else {
            brush(rt, primary_brush_color(primary_brush))?
        };
        self.draw_text_centered(label, rect, &text_brush, 13.0)
    }

    fn draw_toggle(
        &self,
        rect: D2D_RECT_F,
        on: bool,
        field_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        accent_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        border_brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
    ) -> windows::core::Result<()> {
        let rt = &self.render_target;
        let pill_h = 24.0;
        let pill_w = 46.0;
        let pill = D2D_RECT_F {
            left: rect.right - pill_w,
            top: rect.top + (rect.bottom - rect.top - pill_h) * 0.5,
            right: rect.right,
            bottom: rect.top + (rect.bottom - rect.top - pill_h) * 0.5 + pill_h,
        };
        unsafe {
            rt.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: pill, radiusX: 12.0, radiusY: 12.0 },
                if on { accent_brush } else { field_brush },
            );
            rt.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT { rect: pill, radiusX: 12.0, radiusY: 12.0 },
                border_brush,
                1.0,
                None,
            );
            let knob_cx = if on { pill.right - 12.0 } else { pill.left + 12.0 };
            let knob = windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                point: Vector2 { x: knob_cx, y: (pill.top + pill.bottom) * 0.5 },
                radiusX: 8.0,
                radiusY: 8.0,
            };
            rt.FillEllipse(&knob, border_brush);
        }
        let text = if on { "On" } else { "Off" };
        self.draw_text(
            text,
            rect.left,
            rect.top,
            (pill.left - rect.left - 8.0).max(20.0),
            rect.bottom - rect.top,
            12.5,
            border_brush,
            2,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        text: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        size: f32,
        brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        align: u8,
    ) -> windows::core::Result<()> {
        let format = match align {
            0 => &self.title_format,
            1 => &self.label_format,
            2 => &self.desc_format,
            _ => &self.info_format,
        };
        let (format_ref, _guard) = if (size - 22.0).abs() < 0.1 || (size - 14.0).abs() < 2.5 && align == 0 {
            (&self.title_format, ())
        } else if align == 1 && ((size - 13.5).abs() < 0.1 || (size - 13.0).abs() < 0.1) {
            (&self.section_format, ())
        } else if align == 1 && (size - 12.5).abs() < 0.1 {
            (&self.info_format, ())
        } else if align == 0 && (size - 14.0).abs() < 0.1 {
            (&self.label_format, ())
        } else if align == 0 && (size - 12.5).abs() < 0.1 {
            (&self.info_format, ())
        } else if align == 1 && (size - 13.0).abs() < 0.1 {
            (&self.widget_format, ())
        } else if align == 2 && (size - 11.5).abs() < 0.1 {
            (&self.desc_format, ())
        } else {
            // Fallback to the format closest to the requested role.
            (&self.info_format, ())
        };
        let _ = format;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.dwrite_factory
                .CreateTextLayout(&utf16, format_ref, width.max(8.0), height.max(8.0))?
        };
        unsafe {
            self.render_target.DrawTextLayout(
                Vector2 { x, y },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        Ok(())
    }

    fn draw_text_centered(
        &self,
        text: &str,
        rect: D2D_RECT_F,
        brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
        _size: f32,
    ) -> windows::core::Result<()> {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite_factory.CreateTextLayout(
                &utf16,
                &self.button_format,
                (rect.right - rect.left).max(8.0),
                (rect.bottom - rect.top).max(8.0),
            )?;
            let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            self.render_target.DrawTextLayout(
                Vector2 { x: rect.left, y: rect.top },
                &layout,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
        Ok(())
    }
}

fn primary_brush_color(
    _brush: &windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush,
) -> D2D1_COLOR_F {
    // Theme primary text is near-white in dark and near-black in light, but the
    // secondary Revert button needs a neutral readable ink in both themes.
    D2D1_COLOR_F { r: 0.72, g: 0.74, b: 0.78, a: 1.0 }
}

fn truncate_tail(text: &str, width_dip: f32, size_dip: f32) -> String {
    let max_chars = ((width_dip / (size_dip * 0.56)).floor() as usize).max(1);
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }
    let start = chars.len().saturating_sub(max_chars.saturating_sub(1));
    let mut out = String::from("…");
    out.extend(chars[start..].iter());
    out
}

fn text_format(
    factory: &IDWriteFactory,
    size_dip: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    centered: bool,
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
        if centered {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        } else {
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        }
        let _ = format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    }
    Ok(format)
}

fn brush(
    rt: &ID2D1DCRenderTarget,
    color: D2D1_COLOR_F,
) -> windows::core::Result<windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush> {
    unsafe { rt.CreateSolidColorBrush(&color, None) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn sidebar_hit_test_maps_all_sections() {
        for (index, section) in SettingsSection::ALL.iter().enumerate() {
            let y = SIDEBAR_TOP_DIP + index as f32 * SIDEBAR_ITEM_HEIGHT_DIP + 10.0;
            assert_eq!(sidebar_section_at(y), Some(*section));
        }
        assert_eq!(sidebar_section_at(0.0), None);
    }

    #[test]
    fn hit_test_finds_footer_buttons_and_controls() {
        let model = SettingsUiModel::new(Settings::default());
        let width = 900.0;
        let height = 640.0;
        let layout = compute_layout(&model, width, height);
        let apply_center = (
            (layout.apply_rect.left + layout.apply_rect.right) * 0.5,
            (layout.apply_rect.top + layout.apply_rect.bottom) * 0.5,
        );
        assert_eq!(
            hit_test(&model, width, height, apply_center.0, apply_center.1),
            SettingsHit::Apply
        );
        let row = layout
            .rows
            .iter()
            .find(|r| r.interactive_index == Some(0))
            .unwrap();
        let x = row.widget_rect.left + 10.0;
        let y = row.widget_rect.top + 8.0;
        assert_eq!(
            hit_test(&model, width, height, x, y),
            SettingsHit::Control(0)
        );
    }

    #[test]
    fn scrolling_moves_rows_up() {
        let mut model = SettingsUiModel::new(Settings::default());
        model.set_viewport_height_dip(300.0);
        model.select_section(SettingsSection::FileIndexing);
        let before = compute_layout(&model, 900.0, 640.0)
            .rows
            .first()
            .unwrap()
            .top;
        model.scroll_by(80.0);
        let after = compute_layout(&model, 900.0, 640.0)
            .rows
            .first()
            .unwrap()
            .top;
        assert!((before - after - 80.0).abs() < 0.01);
    }
}
