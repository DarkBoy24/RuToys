//! Multi-monitor and Per-Monitor DPI v2 window positioning helpers.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromRect, MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

pub const BASELINE_DPI: u32 = 96;

/// Physical pixel rectangle for positioning the launcher on a target monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorPlacement {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub dpi: u32,
}

/// Snapshot of a monitor's work area and effective DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorMetrics {
    pub work_area: RECT,
    pub dpi: u32,
}

/// Returns the scale factor for `dpi` clamped to at least `96` (1.0x).
#[inline]
pub fn dpi_scale(dpi: u32) -> f32 {
    dpi.max(BASELINE_DPI) as f32 / BASELINE_DPI as f32
}

/// Converts DIPs to rounded physical pixels for a given DPI (`96` = 100%).
#[inline]
pub fn dip_to_px(dip: u32, dpi: u32) -> i32 {
    ((dip as f64) * (dpi.max(BASELINE_DPI) as f64) / (BASELINE_DPI as f64)).round() as i32
}

/// Converts physical pixels to DIPs for a given DPI (`96` = 100%).
#[inline]
pub fn px_to_dip(px: i32, dpi: u32) -> f32 {
    px as f32 / dpi_scale(dpi)
}

/// Queries the effective DPI for a specific window under Per-Monitor DPI Awareness V2.
pub fn window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASELINE_DPI } else { dpi }
}

/// Resolves the active monitor (cursor monitor first, foreground window fallback)
/// and returns its work area and effective DPI.
pub fn active_monitor_metrics() -> MonitorMetrics {
    let mut pt = POINT::default();
    let hmonitor: HMONITOR = if unsafe { GetCursorPos(&raw mut pt) }.is_ok() {
        unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) }
    } else {
        let fg = unsafe { GetForegroundWindow() };
        unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) }
    };

    metrics_for_monitor(hmonitor)
}

/// Queries the work area and effective DPI for a specific `HMONITOR`.
pub fn metrics_for_monitor(hmonitor: HMONITOR) -> MonitorMetrics {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(hmonitor, &raw mut info) }.as_bool();
    let work_area = if ok {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        }
    };

    let mut dpi_x = BASELINE_DPI;
    let mut dpi_y = BASELINE_DPI;
    if unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }
        .is_err()
        || dpi_x == 0
    {
        dpi_x = BASELINE_DPI;
    }

    MonitorMetrics {
        work_area,
        dpi: dpi_x,
    }
}

/// Computes centered launcher placement on the monitor containing `reference_rect`,
/// using the authoritative per-window DPI (for example from `GetDpiForWindow`) instead of
/// the monitor-query DPI.
pub fn placement_for_dpi_change(
    reference_rect: &RECT,
    authoritative_dpi: u32,
    width_dip: u32,
    height_dip: u32,
) -> MonitorPlacement {
    let hmon = unsafe { MonitorFromRect(reference_rect, MONITOR_DEFAULTTONEAREST) };
    let mut metrics = metrics_for_monitor(hmon);
    metrics.dpi = authoritative_dpi.max(BASELINE_DPI);
    compute_placement(metrics, width_dip, height_dip)
}

/// Computes a horizontally centered, upper-third vertical placement inside `metrics.work_area`.
/// Supports negative coordinates for monitors positioned left/above the primary display.
pub fn compute_placement(
    metrics: MonitorMetrics,
    width_dip: u32,
    height_dip: u32,
) -> MonitorPlacement {
    let dpi = metrics.dpi.max(BASELINE_DPI);
    let work = metrics.work_area;
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);

    let desired_w = dip_to_px(width_dip, dpi);
    let desired_h = dip_to_px(height_dip, dpi);

    let clamped_w = desired_w.min(work_w);
    let clamped_h = desired_h.min(work_h);

    let x = work.left + (work_w - clamped_w) / 2;
    // Place launcher slightly above vertical center (approx 22% down the work area),
    // matching PowerToys Run so result expansions never overflow off-screen.
    let top_offset = (work_h as f64 * 0.22).round() as i32;
    let raw_y = work.top + top_offset;
    let max_y = work.bottom - clamped_h;
    let y = raw_y.clamp(work.top, max_y.max(work.top));

    MonitorPlacement {
        x,
        y,
        width: clamped_w,
        height: clamped_h,
        dpi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaling_conversions_100_125_150_200_percent() {
        let cases = [
            (96u32, 680i32, 98i32, 1.0f32),
            (120u32, 850i32, 123i32, 1.25f32),
            (144u32, 1020i32, 147i32, 1.5f32),
            (192u32, 1360i32, 196i32, 2.0f32),
        ];
        for (dpi, expected_w, expected_h, expected_scale) in cases {
            assert_eq!(dpi_scale(dpi), expected_scale);
            assert_eq!(dip_to_px(680, dpi), expected_w);
            assert_eq!(dip_to_px(98, dpi), expected_h);
            assert!((px_to_dip(expected_w, dpi) - 680.0).abs() < 0.01);
        }
    }

    #[test]
    fn centers_on_standard_1080p_at_100_percent() {
        let metrics = MonitorMetrics {
            work_area: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            },
            dpi: 96,
        };
        let p = compute_placement(metrics, 680, 98);
        assert_eq!(p.width, 680);
        assert_eq!(p.height, 98);
        assert_eq!(p.x, (1920 - 680) / 2);
        assert!(p.y >= 0 && p.y + p.height <= 1032);
    }

    #[test]
    fn scales_and_centers_on_negative_left_and_above_monitors() {
        // Left monitor at 150% DPI (144) and upper-left monitor at 125% DPI (120).
        let left_monitor = MonitorMetrics {
            work_area: RECT {
                left: -3840,
                top: 0,
                right: 0,
                bottom: 2088,
            },
            dpi: 144,
        };
        let p_left = compute_placement(left_monitor, 680, 98);
        assert_eq!(p_left.width, 1020);
        assert_eq!(p_left.height, 147);
        assert_eq!(p_left.x, -3840 + (3840 - 1020) / 2);
        assert!(p_left.x < 0);
        assert!(p_left.y >= 0 && p_left.y + p_left.height <= 2088);

        let top_negative_monitor = MonitorMetrics {
            work_area: RECT {
                left: -1920,
                top: -1080,
                right: 0,
                bottom: -48,
            },
            dpi: 120,
        };
        let p_top = compute_placement(top_negative_monitor, 680, 98);
        assert_eq!(p_top.width, 850);
        assert_eq!(p_top.height, 123);
        assert_eq!(p_top.x, -1920 + (1920 - 850) / 2);
        assert!(p_top.y >= -1080 && p_top.y + p_top.height <= -48);
    }

    #[test]
    fn transitions_cleanly_between_monitors_with_different_dpis() {
        let m100 = MonitorMetrics {
            work_area: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            },
            dpi: 96,
        };
        let m125 = MonitorMetrics {
            work_area: RECT {
                left: 1920,
                top: 0,
                right: 4480,
                bottom: 1392,
            },
            dpi: 120,
        };
        let m200 = MonitorMetrics {
            work_area: RECT {
                left: -3840,
                top: 0,
                right: 0,
                bottom: 2112,
            },
            dpi: 192,
        };

        let p1 = compute_placement(m100, 680, 98);
        let p2 = compute_placement(m125, 680, 98);
        let p3 = compute_placement(m200, 680, 98);

        assert_eq!((p1.width, p1.dpi), (680, 96));
        assert_eq!((p2.width, p2.dpi), (850, 120));
        assert_eq!((p3.width, p3.dpi), (1360, 192));
        // Logical DIP width remains 680 across all DPI transitions.
        assert!((px_to_dip(p1.width, p1.dpi) - 680.0).abs() < 0.5);
        assert!((px_to_dip(p2.width, p2.dpi) - 680.0).abs() < 0.5);
        assert!((px_to_dip(p3.width, p3.dpi) - 680.0).abs() < 0.5);
    }

    #[test]
    fn clamps_to_tiny_work_area() {
        let metrics = MonitorMetrics {
            work_area: RECT {
                left: 100,
                top: 100,
                right: 600,
                bottom: 200,
            },
            dpi: 96,
        };
        let p = compute_placement(metrics, 680, 140);
        assert_eq!(p.width, 500);
        assert_eq!(p.height, 100);
        assert_eq!(p.x, 100);
        assert_eq!(p.y, 100);
    }

    #[test]
    fn placement_for_dpi_change_uses_authoritative_dpi() {
        let suggested = RECT {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        let p = placement_for_dpi_change(&suggested, 144, 680, 98);
        let hmon = unsafe { MonitorFromRect(&suggested, MONITOR_DEFAULTTONEAREST) };
        let monitor_metrics = metrics_for_monitor(hmon);
        let expected = compute_placement(
            MonitorMetrics {
                work_area: monitor_metrics.work_area,
                dpi: 144,
            },
            680,
            98,
        );
        assert_eq!(p, expected);
        assert_eq!(p.dpi, 144);
    }

    #[test]
    fn metrics_for_monitor_queries_effective_dpi_under_per_monitor_v2_thread() {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            SetThreadDpiAwarenessContext,
        };

        struct RestoreDpiContext(DPI_AWARENESS_CONTEXT);
        impl Drop for RestoreDpiContext {
            fn drop(&mut self) {
                unsafe {
                    SetThreadDpiAwarenessContext(self.0);
                }
            }
        }

        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let _restore = RestoreDpiContext(previous);

        let hmon = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONEAREST) };
        let metrics = metrics_for_monitor(hmon);
        assert!(metrics.dpi >= BASELINE_DPI);
        assert!(metrics.work_area.right > metrics.work_area.left);
        assert!(metrics.work_area.bottom > metrics.work_area.top);

        let mut dpi_x = 0u32;
        let mut dpi_y = 0u32;
        let ok =
            unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }
                .is_ok();
        if ok && dpi_x != 0 {
            assert_eq!(metrics.dpi, dpi_x);
        } else {
            assert_eq!(metrics.dpi, BASELINE_DPI);
        }
    }
}
