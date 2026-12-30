//! 前端共享的快照 / 实时帧类型。
//!
//! 字段名与 `app/src/ipc/types.ts` 一一对应（`serde(rename_all = "camelCase")`），
//! 任何字段改动都会直接影响现有页面，Phase 1 必须保持逐字不变。

use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LiveAppUsage {
    pub ms: u64,
    pub keys: u64,
    pub clicks: u64,
    pub wheel: u64,
    #[serde(default)]
    pub wheel_up: u64,
    #[serde(default)]
    pub wheel_down: u64,
    pub px: f64,
    #[serde(default)]
    pub peak_speed: f64,
    pub buttons: [u32; 5],
    #[serde(default)]
    pub hold_sum: Vec<(u16, u64)>,
    #[serde(default)]
    pub hold_max: Vec<(u16, u64)>,
    pub key_counts: Vec<(u16, u32)>,
    #[serde(default)]
    pub pad_buttons: Vec<(u8, u32)>,
    pub pair: Vec<(u32, u32)>,
    pub pair_gap: Vec<(u64, u32)>,
    pub click_grid: Vec<(u16, u32)>,
    /// 单格按鼠标键拆分：[cell, [左键, 右键, 中键, 侧1, 侧2]]。
    #[serde(default)]
    pub click_button_grid: Vec<(u16, [u32; 5])>,
    pub move_grid: Vec<(u16, u32)>,
}

/// 实时帧，字段与 `app/src/ipc/types.ts` 的 LiveFrame 一一对应。
#[derive(Clone, Default, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct LiveFrame {
    pub seq: u64,
    pub ts: u64,
    pub keys: Vec<(u16, u32)>,
    pub clicks: [u32; 5],
    pub wheel: [i32; 2],
    pub dx: i32,
    pub dy: i32,
    pub grid: Vec<(u8, u8)>,
    /// 本帧新增的移动热力采样（网格坐标，可能重复表示多次采样）。
    #[serde(default)]
    pub move_grid: Vec<(u8, u8)>,
    /// 本帧新增的无序组合计数。
    #[serde(default)]
    pub pairs: Vec<(u32, u32)>,
    /// 本帧新增的 (pair << 3 | gap_bin) 计数。
    #[serde(default)]
    pub pair_gap: Vec<(u64, u32)>,
    /// 本帧新增的前台应用增量（只含 exe basename）。
    #[serde(default)]
    pub apps: Vec<(String, LiveAppUsage)>,
    /// 当前前台 exe basename；用于页面高亮。
    #[serde(default)]
    pub current_app: Option<String>,
    /// 本帧新增的实时鼠标轨迹点（`[ts_ms, x, y]`，用于 <20ms 低延迟实时绘制）。
    #[serde(default)]
    pub trace: Vec<(i64, i32, i32)>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TopKey {
    pub label: String,
    pub count: u64,
}

/// 采集状态；`error` 非空表示采集不可用（应用仍可启动）。
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct CaptureStats {
    pub running: bool,
    pub paused: bool,
    pub events: u64,
    pub key_events: u64,
    pub mouse_events: u64,
    pub dropped: u64,
    pub unmapped: u64,
    /// 绝对坐标鼠标（RDP / 绘图板 / MOUSE_VIRTUAL_DESKTOP）跳过的移动事件数
    pub absolute_skipped: u64,
    pub latency_p50_ms: u64,
    pub latency_p95_ms: u64,
    pub latency_p99_ms: u64,
    pub uptime_ms: u64,
    /// 最近一次采集事件（epoch ms）；0 表示本次启动/重置以来还没有事件。
    pub last_event_ms: u64,
    /// 前台窗口是否运行在提升后的权限（约等于“管理员”）。
    pub foreground_elevated: bool,
    /// HandPulse 自身是否提升。
    pub app_elevated: bool,
    /// 前台提升、自己未提升：Raw Input 很可能被 UIPI 挡住。
    pub uipi_suspected: bool,
    pub error: Option<String>,
    pub storage_error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub keys: u64,
    pub clicks: u64,
    pub wheel: [u64; 2],
    pub move_px: f64,
    pub chords: u64,
    pub top_keys: Vec<TopKey>,
    pub hold_avg_a_ms: u64,
    pub hold_max_a_ms: u64,
}

#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionKey {
    pub key_id: u16,
    pub count: u64,
    pub hold_sum: u64,
    pub hold_max: u64,
    pub first_min: u32,
    pub last_min: u32,
}

#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub keys: Vec<SessionKey>,
    pub clicks: [u64; 5],
    pub wheel: [u64; 2],
    pub move_px: f64,
    pub peak_speed: f64,
    pub chords: u64,
    pub grid: Vec<(u8, u8, u32)>,
    pub move_grid: Vec<(u8, u8, u32)>,
}

/// 命令侧读取的完整状态：stats + 会话摘要 + 会话键统计。
#[derive(Clone, Default)]
pub struct Snapshot {
    pub stats: CaptureStats,
    pub summary: SessionSummary,
    pub session: SessionSnapshot,
}

/// Xbox / XInput 手柄状态（Phase 3 起由 helper 推给主程序）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GamepadState {
    pub connected: bool,
    /// XInput user index 0..3
    pub index: u32,
    /// 标准 17 键：A/B/X/Y/LB/RB/LT/RT/Back/Start/LS/RS/Up/Down/Left/Right/Home
    pub buttons: Vec<bool>,
    /// 左 X、左 Y、右 X、右 Y，归一化 -1..1
    pub axes: Vec<f32>,
    /// 左扳机、右扳机，0..1
    pub triggers: Vec<f32>,
    /// 本次会话的按下次数，标准 17 键索引
    pub counts: Vec<u64>,
}
