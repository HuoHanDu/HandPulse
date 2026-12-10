//! 显示器布局：轨迹页用来画「屏幕范围」边界（0.9.30）。
//!
//! 返回虚拟桌面坐标与每台显示器的矩形；主程序与 helper 都按虚拟桌面坐标记录轨迹，
//! 因此这里不需要 DPI 换算（坐标是物理像素）。

use serde::Serialize;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MonitorLayout {
    pub virtual_x: i32,
    pub virtual_y: i32,
    pub virtual_width: i32,
    pub virtual_height: i32,
    pub monitors: Vec<MonitorRect>,
}

/// 当前显示器布局（虚拟桌面坐标，单位物理像素）。
#[tauri::command]
pub fn get_monitor_layout() -> MonitorLayout {
    imp::collect()
}

#[cfg(windows)]
mod imp {
    use super::{MonitorLayout, MonitorRect};
    use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, MONITORINFOF_PRIMARY, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn monitor_cb(
        monitor: HMONITOR,
        _hdc: HDC,
        _clip: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<MonitorRect>) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let r = info.rcMonitor;
            out.push(MonitorRect {
                x: r.left,
                y: r.top,
                width: r.right - r.left,
                height: r.bottom - r.top,
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        TRUE
    }

    pub fn collect() -> MonitorLayout {
        let mut monitors: Vec<MonitorRect> = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(
                None,
                None,
                Some(monitor_cb),
                LPARAM(&mut monitors as *mut _ as isize),
            );
        }

        // 虚拟桌面范围优先用系统指标（多屏可为负坐标）。
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        let (vx, vy, vw, vh) = if vw > 0 && vh > 0 {
            (vx, vy, vw, vh)
        } else {
            let min_x = monitors.iter().map(|m| m.x).min().unwrap_or(0);
            let min_y = monitors.iter().map(|m| m.y).min().unwrap_or(0);
            let max_x = monitors
                .iter()
                .map(|m| m.x + m.width)
                .max()
                .unwrap_or_else(|| unsafe { GetSystemMetrics(SM_CXSCREEN) });
            let max_y = monitors
                .iter()
                .map(|m| m.y + m.height)
                .max()
                .unwrap_or_else(|| unsafe { GetSystemMetrics(SM_CYSCREEN) });
            (min_x, min_y, max_x - min_x, max_y - min_y)
        };

        if monitors.is_empty() {
            monitors.push(MonitorRect {
                x: vx,
                y: vy,
                width: vw.max(1),
                height: vh.max(1),
                primary: true,
            });
        }

        MonitorLayout {
            virtual_x: vx,
            virtual_y: vy,
            virtual_width: vw.max(1),
            virtual_height: vh.max(1),
            monitors,
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{MonitorLayout, MonitorRect};

    pub fn collect() -> MonitorLayout {
        MonitorLayout {
            virtual_x: 0,
            virtual_y: 0,
            virtual_width: 1920,
            virtual_height: 1080,
            monitors: vec![MonitorRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                primary: true,
            }],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::get_monitor_layout;

    #[test]
    fn layout_reports_positive_virtual_desktop() {
        let layout = get_monitor_layout();
        assert!(layout.virtual_width > 0, "虚拟桌面宽度必须为正");
        assert!(layout.virtual_height > 0, "虚拟桌面高度必须为正");
        assert!(!layout.monitors.is_empty(), "至少有一台显示器");
        assert!(
            layout.monitors.iter().any(|m| m.primary),
            "必须有一台主显示器"
        );
        for m in &layout.monitors {
            assert!(m.width > 0 && m.height > 0, "显示器尺寸必须为正");
        }
    }
}
