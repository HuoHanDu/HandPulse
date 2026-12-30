//! 鼠标轨迹 IPC 命令（0.9.30 POC）。
//!
//! 命令层只做参数校验与开关同步，编解码 / 查询 / 清理都在 `storage::trace`。
//! 轨迹开关持久化在 DB meta（`trace_enabled`），切换后同步给 helper；
//! `get_trajectory` 返回 camelCase 的 [`TrajectoryView`]（前端直接消费）。

use tauri::State;

use crate::capture::CaptureHandle;
use crate::storage::Db;
use crate::storage::trace::{self, TrajectoryView};

fn get_db(state: &State<'_, CaptureHandle>) -> Result<std::sync::Arc<Db>, String> {
    state
        .db
        .clone()
        .ok_or_else(|| "数据库不可用，请重启应用或检查数据目录权限".to_string())
}

/// 轨迹记录是否开启（默认关闭）。
#[tauri::command]
pub fn get_trace_enabled(state: State<'_, CaptureHandle>) -> Result<bool, String> {
    let db = get_db(&state)?;
    Ok(trace::is_enabled(&db))
}

/// 开启 / 关闭轨迹记录：先落 meta，再同步给 helper（未连接时等下次握手），返回最终值。
#[tauri::command]
pub fn set_trace_enabled(enabled: bool, state: State<'_, CaptureHandle>) -> Result<bool, String> {
    let db = get_db(&state)?;
    trace::set_enabled(&db, enabled)?;
    // DB 已持久化；同步失败（helper 刚断开等）如实上报，设置本身保留。
    state.sync_trace_enabled(enabled)?;
    Ok(enabled)
}

/// 查询 `[start_ts, end_ts]`（epoch 毫秒）内的轨迹点。
///
/// `max_points` 缺省 200_000；超出时按等步长抽稀并置 `truncated=true`。
/// 大范围要流式解码大量 chunk，和 history 命令一样走 `spawn_blocking`，不卡主线程。
#[tauri::command]
pub async fn get_trajectory(
    start_ts: i64,
    end_ts: i64,
    max_points: Option<u32>,
    since_ts: Option<i64>,
    state: State<'_, CaptureHandle>,
) -> Result<TrajectoryView, String> {
    let db = get_db(&state)?;
    // 先快照未落盘的内存轨迹点，再查 SQLite：与 hp-writer 先落库再 drain 配合，保证无可见性空洞。
    let pending = state.pending_trace.lock().points_snapshot();
    tauri::async_runtime::spawn_blocking(move || {
        // 轨迹查询走独立只读连接，避免长查询阻塞 get_settings / get_trace_enabled 等高频读。
        db.with_trace_conn(|conn| {
            trace::query_range_with_pending(conn, start_ts, end_ts, max_points, since_ts, &pending)
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("查询线程失败：{e}"))?
}

/// 清空全部轨迹（不影响其它统计与开关）；走 `hp-writer` 串行清理并执行 VACUUM / WAL checkpoint。
#[tauri::command]
pub fn clear_trajectory(state: State<'_, CaptureHandle>) -> Result<(), String> {
    let db = get_db(&state)?;
    let was_enabled = trace::is_enabled(&db);
    // 屏障：先让 helper 停止采样并确认（SetTraceEnabled(false) 的 Ack 在聚合器/状态线程
    // 都观察到关闭并清空缓冲后才返回）；禁用期间主程序丢弃迟到的 Trace 帧。
    if was_enabled && let Err(err) = state.sync_trace_enabled(false) {
        // 停止失败时恢复本地期望状态，避免 helper 仍在采样而主程序以为已关闭。
        let _ = state.sync_trace_enabled(true);
        return Err(format!("停止轨迹采集失败：{err}"));
    }
    state.shared.trace_buf.lock().clear();
    state.pending_trace.lock().clear();
    let result = state.clear_trajectory();
    if was_enabled {
        let _ = state.sync_trace_enabled(true);
    }
    result
}
