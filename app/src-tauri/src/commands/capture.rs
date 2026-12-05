//! 采集相关 IPC 命令。
//!
//! 命令层只与 `CaptureHandle` 交互；采集固定走 helper（`CaptureClient`），前端协议零改动。

use tauri::State;
use tauri::ipc::Channel;

use crate::capture::{CaptureHandle, CaptureStats, LiveFrame, SessionSummary};

#[tauri::command]
pub fn subscribe_live(
    channel: Channel<LiveFrame>,
    state: State<'_, CaptureHandle>,
) -> Result<(), String> {
    crate::capture::subscribe_live_sink(&state.shared, channel);
    Ok(())
}

#[tauri::command]
pub fn unsubscribe_live(state: State<'_, CaptureHandle>) -> Result<(), String> {
    crate::capture::unsubscribe_live_sink(&state.shared);
    Ok(())
}

#[tauri::command]
pub fn set_paused(paused: bool, state: State<'_, CaptureHandle>) -> Result<(), String> {
    state.set_paused(paused)
}

#[tauri::command]
pub fn set_foreground_enabled(
    enabled: bool,
    state: State<'_, CaptureHandle>,
) -> Result<(), String> {
    state.set_foreground_enabled(enabled)
}

#[tauri::command]
pub fn get_capture_stats(state: State<'_, CaptureHandle>) -> CaptureStats {
    let mut stats = state.shared.snapshot.lock().stats.clone();
    // 采集线程启动失败 / 连接断开时，快照可能还没刷新；以 error 为准
    if let Some(err) = state.shared.error.lock().clone() {
        stats.running = false;
        stats.error = Some(err);
    }
    #[cfg(windows)]
    {
        let (foreground_elevated, local_elevated) = crate::capture::windows_raw::elevation_status();
        // helper 模式下“采集进程”是否提权由 helper 汇报；local 模式就是自己。
        let app_elevated = state.helper_elevated().unwrap_or(local_elevated);
        stats.foreground_elevated = foreground_elevated;
        stats.app_elevated = app_elevated;
        stats.uipi_suspected = foreground_elevated && !app_elevated;
    }
    stats
}

#[tauri::command]
pub fn get_session_summary(state: State<'_, CaptureHandle>) -> SessionSummary {
    state.shared.snapshot.lock().summary.clone()
}

#[cfg(windows)]
#[tauri::command]
pub fn get_gamepad_state(state: State<'_, CaptureHandle>) -> handpulse_capture_core::GamepadState {
    state.gamepad_state()
}

#[cfg(windows)]
#[tauri::command]
pub fn reset_gamepad_counts(state: State<'_, CaptureHandle>) -> Result<(), String> {
    state.reset_gamepad_counts()
}

#[tauri::command]
pub fn reset_session(state: State<'_, CaptureHandle>) -> Result<(), String> {
    state.reset_session()
}

/// 安装更新前让采集组件退出（播放器/安装器才能替换 helper.exe）。
#[tauri::command]
pub fn prepare_update(state: State<'_, CaptureHandle>) {
    state.prepare_update();
}

/// 启动/唤醒采集组件（不改变“开机自启”设置；需要管理员权限时会弹 UAC）。
#[tauri::command]
pub fn ensure_capture(state: State<'_, CaptureHandle>) -> Result<(), String> {
    state.ensure_capture()
}

/// 仅 diagnostic：主程序不再装钩子，钩子状态恒为 false（保留命令兼容前端）。
#[tauri::command]
pub fn get_hook_status() -> (bool, bool) {
    (false, false)
}
