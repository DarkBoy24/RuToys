//! Multi-monitor and Per-Monitor DPI v2 window positioning helpers.

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow};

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

    let mut dpi_x = 96u32;
    let mut dpi_y = 96u32;
    if unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }
        .is_err()
        || dpi_x == 0
    {
        dpi_x = 96;
    }

    MonitorMetrics {
        work_area,
        dpi: dpi_x,
    }
}

/// Converts DIPs to rounded physical pixels for a given DPI (96 = 100%).
#[inline]
pub fn dip_to_px(dip: u32, dpi: u32) -> i32 {
    ((dip as f64) * (dpi as f64) / 96.0).round() as i32
}

/// Computes a horizontally centered, upper-third vertical placement inside `metrics.work_area`.
/// Supports negative coordinates for monitors positioned left/above the primary display.
pub fn compute_placement(
    metrics: MonitorMetrics,
    width_dip: u32,
    height_dip: u32,
) -> MonitorPlacement {
    let work = metrics.work_area;
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);

    let desired_w = dip_to_px(width_dip, metrics.dpi);
    let desired_h = dip_to_px(height_dip, metrics.dpi);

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
        dpi: metrics.dpi,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centers_on_standard_1080p_at_100_percent() {
        let metrics = MonitorMetrics {
            work_area: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032, // 48px taskbar
            },
            dpi: 96,
        };
        let p = compute_placement(metrics, 680, 108);
        assert_eq!(p.width, 680);
        assert_eq!(p.height, 108);
        assert_eq!(p.x, (1920 - 680) / 2);
        assert!(p.y >= 0 && p.y + p.height <= 1032);
    }

    #[test]
    fn scales_and_centers_on_negative_secondary_hidpi_monitor() {
        // Secondary 4K monitor positioned to the left of primary at 150% DPI (144).
        let metrics = MonitorMetrics {
            work_area: RECT {
                left: -3840,
                top: 0,
                right: 0,
                bottom: 2088,
            },
            dpi: 144,
        };
        let p = compute_placement(metrics, 680, 108);
        assert_eq!(p.width, 1020);
        assert_eq!(p.height, 162);
        assert_eq!(p.x, -3840 + (3840 - 1020) / 2);
        assert!(p.x < 0);
        assert!(p.y >= 0 && p.y + p.height <= 2088);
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
}
