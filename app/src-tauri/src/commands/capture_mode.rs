//! 采集权限模式相关 IPC 命令（docs/12-capture-privilege-modes.md §6）。
//!
//! 所有命令都很快返回：真正需要 UAC / 启动进程的动作由 `CaptureClient` 的后台重连线程
//! 按 [`crate::capture_mode::LaunchPolicy`] 执行，前端通过 `get_capture_mode_status` 轮询结果。

use tauri::Manager;
use tauri::State;

use crate::capture::CaptureHandle;
use crate::capture_mode::{CaptureModeStatus, CapturePrefsView};

fn with_handle<F>(app: &tauri::AppHandle, f: F) -> Result<CaptureModeStatus, String>
where
    F: FnOnce(&CaptureHandle) -> Result<CaptureModeStatus, String>,
{
    let handle = app.state::<CaptureHandle>();
    f(&handle)
}

#[tauri::command]
pub async fn get_capture_mode_status(
    app: tauri::AppHandle,
) -> Result<CaptureModeStatus, String> {
    // 该状态会查询计划任务（schtasks /Query /XML）和前台窗口权限；
    // 不能占用 Tauri IPC 线程，否则 2 秒轮询会周期性卡 UI。
    tauri::async_runtime::spawn_blocking(move || {
        let handle = app.state::<CaptureHandle>();
        crate::capture_mode::capture_status(&handle)
    })
    .await
    .map_err(|err| format!("查询采集模式状态失败：{err}"))
}

#[tauri::command]
pub fn get_capture_prefs(state: State<'_, CaptureHandle>) -> CapturePrefsView {
    crate::capture_mode::prefs_view(&state)
}

/// 首次选择窗口：`mode` 为 `full` / `standard` / `later`。
#[tauri::command]
pub async fn set_capture_prefs(
    app: tauri::AppHandle,
    mode: String,
) -> Result<CaptureModeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_handle(&app, |handle| {
            crate::capture_mode::apply_prefs_choice(handle, &mode)
        })
    })
    .await
    .map_err(|err| format!("切换采集模式失败：{err}"))?
}

/// 设置页切换：`mode` 为 `full` / `standard`，写配置并切换。
#[tauri::command]
pub async fn set_capture_mode(
    app: tauri::AppHandle,
    mode: String,
) -> Result<CaptureModeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_handle(&app, |handle| {
            crate::capture_mode::set_capture_mode(handle, &mode)
        })
    })
    .await
    .map_err(|err| format!("切换采集模式失败：{err}"))?
}

/// 提示条「提升采集权限」：有任务则触发，没有任务则一次 UAC 注册按需任务。
#[tauri::command]
pub async fn elevate_capture(app: tauri::AppHandle) -> Result<CaptureModeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_handle(&app, crate::capture_mode::elevate_capture)
    })
    .await
    .map_err(|err| format!("提升采集权限失败：{err}"))?
}
