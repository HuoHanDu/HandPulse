//! 桶 payload：zstd(JSON)，只存聚合计数，不存按键顺序/输入内容。
//!
//! Phase 1：payload 类型与编解码已迁到 `handpulse-capture-core::payload`，
//! 这里保留同名 re-export，主程序的 storage / commands 代码路径不变。

pub use handpulse_capture_core::payload::{
    AppUsage, CurrentBucket, Device, GAP_BIN_COUNT, KEY_COUNT, KbPayload, MousePayload, PadPayload,
    PersistBucket, decode, encode, px_to_cm,
};
