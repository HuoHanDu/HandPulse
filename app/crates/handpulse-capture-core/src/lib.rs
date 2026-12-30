//! HandPulse 采集核心。
//!
//! 从 `app/src-tauri/src/capture` 抽出的采集实现：Raw Input、键鼠低级钩子、
//! 前台 exe 识别、XInput 手柄、keymap、聚合器，以及它们共享的事件 / 快照 /
//! payload 类型。Phase 1 只做搬迁，行为与 v0.9.25 完全一致。
//!
//! 约束（见 docs/07-capture-helper-refactor-plan.md §8.4 / §11）：
//! - 不链接 tauri / wry / reqwest；
//! - 不打开 SQLite、不访问用户文件；
//! - 不执行外部命令；
//! - 日志不记录输入内容、窗口标题或敏感路径。

pub mod aggregator;
pub mod event;
#[cfg(windows)]
pub mod foreground;
#[cfg(windows)]
pub mod gamepad;
#[cfg(windows)]
pub mod keyboard_hook;
pub mod keymap;
#[cfg(windows)]
pub mod mouse_hook;
pub mod payload;
pub mod runtime;
pub mod sink;
pub mod snapshot;
pub mod state;
pub mod trace;
#[cfg(windows)]
pub mod windows_raw;

pub use event::{CapturedEvent, MouseBtn, RawEvent, now_ms};
pub use payload::{
    AppMeta, AppUsage, CurrentBucket, Device, GAP_BIN_COUNT, KEY_COUNT, KbPayload, MousePayload,
    PadPayload, PersistBucket, decode, encode, px_to_cm,
};
pub use runtime::start;
pub use sink::{BucketSink, LiveSink};
pub use snapshot::{
    CaptureStats, GamepadState, LiveAppUsage, LiveFrame, SessionKey, SessionSnapshot,
    SessionSummary, Snapshot, TopKey,
};
pub use state::Shared;
pub use trace::{
    TRACE_BUFFER_CAP, TRACE_MIN_DISTANCE_PX, TRACE_MIN_DISTANCE_SQ_I64, TRACE_MIN_INTERVAL_MS,
    TraceChunk, TracePoint, TraceSink, trace_dist_ge_min, trace_should_sample,
};
