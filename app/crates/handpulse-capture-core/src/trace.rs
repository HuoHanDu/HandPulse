//! 鼠标轨迹（0.9.30 POC）。
//!
//! 只在用户显式开启「记录鼠标轨迹」后启用：
//! - 采集线程按时间/距离抽稀采样光标屏幕坐标（虚拟桌面坐标）；
//! - 通过命名管道以 [`TraceChunk`] 发给主程序，由主程序写本地 SQLite；
//! - helper 自己不写文件/数据库，保持 docs/09 的安全约束。
//!
//! 默认关闭；关闭后不再采点，已有数据由主程序按保留期清理。

use serde::{Deserialize, Serialize};

/// 抽稀：两次采样最小间隔（毫秒）。
pub const TRACE_MIN_INTERVAL_MS: i64 = 8;
/// 抽稀：两次采样最小光标位移（像素）。
pub const TRACE_MIN_DISTANCE_PX: f64 = 4.0;
/// 抽稀：两次采样最小光标位移平方（`4px * 4px`），供纯整数快路径使用。
pub const TRACE_MIN_DISTANCE_SQ_I64: i64 = 16;
/// helper 侧缓冲上限：未连接/来不及发送时最多缓存这么多点，超出丢最旧。
pub const TRACE_BUFFER_CAP: usize = 4096;

/// 单个轨迹点：epoch 毫秒 + 虚拟桌面屏幕坐标（可为负）。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TracePoint {
    pub ts: i64,
    pub x: i32,
    pub y: i32,
}

/// 一段轨迹（约 0.5 秒）。`start_ts` 同时作为落库主键与范围索引。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TraceChunk {
    pub start_ts: i64,
    pub points: Vec<TracePoint>,
}

impl TraceChunk {
    /// 用一组按时间升序的点构造；空点返回 None。
    pub fn from_points(points: Vec<TracePoint>) -> Option<Self> {
        let start_ts = points.first()?.ts;
        Some(Self { start_ts, points })
    }

    pub fn end_ts(&self) -> i64 {
        self.points.last().map(|p| p.ts).unwrap_or(self.start_ts)
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

/// 轨迹出口：helper 用管道实现；主程序收到后交给 Writer。
pub trait TraceSink: Send + Sync {
    fn send(&self, chunk: TraceChunk) -> bool;
}

/// 纯整数快路径：判定光标位移平方是否 ≥ [`TRACE_MIN_DISTANCE_SQ_I64`]（无浮点转换）。
#[inline]
pub fn trace_dist_ge_min(last: (i32, i32), cur: (i32, i32)) -> bool {
    let dx = i64::from(cur.0) - i64::from(last.0);
    let dy = i64::from(cur.1) - i64::from(last.1);
    dx * dx + dy * dy >= TRACE_MIN_DISTANCE_SQ_I64
}

/// 纯函数：是否需要记录一个新的轨迹点。
///
/// 规则：第一次采样总是记录；之后必须同时满足间隔 ≥ [`TRACE_MIN_INTERVAL_MS`]
/// 且位移 ≥ [`TRACE_MIN_DISTANCE_PX`] 才记录，避免静止/微抖或 1kHz 鼠标把库撑爆。
pub fn trace_should_sample(
    last_ts: Option<i64>,
    last_pos: Option<(i32, i32)>,
    now_ts: i64,
    pos: (i32, i32),
) -> bool {
    let (Some(last_ts), Some(last_pos)) = (last_ts, last_pos) else {
        return true;
    };
    if now_ts.saturating_sub(last_ts) < TRACE_MIN_INTERVAL_MS {
        return false;
    }
    trace_dist_ge_min(last_pos, pos)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(ts: i64, x: i32, y: i32) -> TracePoint {
        TracePoint { ts, x, y }
    }

    #[test]
    fn chunk_uses_first_point_as_start() {
        let chunk = TraceChunk::from_points(vec![p(100, 1, 2), p(108, 5, 6)]).expect("非空");
        assert_eq!(chunk.start_ts, 100);
        assert_eq!(chunk.end_ts(), 108);
        assert!(TraceChunk::from_points(Vec::new()).is_none());
    }

    #[test]
    fn empty_chunk_end_equals_start() {
        let chunk = TraceChunk {
            start_ts: 42,
            points: Vec::new(),
        };
        assert_eq!(chunk.end_ts(), 42);
        assert!(chunk.is_empty());
    }

    #[test]
    fn first_sample_is_always_taken() {
        assert!(trace_should_sample(None, None, 1000, (10, 10)));
    }

    #[test]
    fn requires_both_interval_and_distance() {
        // 时间够且位移够 -> 采样
        assert!(trace_should_sample(
            Some(1000),
            Some((10, 10)),
            1000 + TRACE_MIN_INTERVAL_MS,
            (14, 10)
        ));
        // 时间够但零位移 -> 不采样
        assert!(!trace_should_sample(
            Some(1000),
            Some((10, 10)),
            1000 + TRACE_MIN_INTERVAL_MS,
            (10, 10)
        ));
        // 时间够但位移不足 -> 不采样
        assert!(!trace_should_sample(
            Some(1000),
            Some((10, 10)),
            1000 + TRACE_MIN_INTERVAL_MS,
            (12, 10)
        ));
        // 位移够但间隔不足 -> 不采样
        assert!(!trace_should_sample(
            Some(1000),
            Some((10, 10)),
            1000 + TRACE_MIN_INTERVAL_MS - 1,
            (30, 10)
        ));
    }

    #[test]
    fn trace_dist_ge_min_uses_exact_integer_threshold() {
        assert!(!trace_dist_ge_min((0, 0), (0, 0)));
        assert!(!trace_dist_ge_min((0, 0), (3, 2))); // 9 + 4 = 13 < 16
        assert!(trace_dist_ge_min((0, 0), (4, 0))); // 16 == 16
        assert!(trace_dist_ge_min((0, 0), (3, 3))); // 9 + 9 = 18 >= 16
        // 负坐标（左侧副屏）与大位移不能溢出 i32
        assert!(trace_dist_ge_min((-1920, -1080), (-1924, -1080)));
        assert!(trace_dist_ge_min((i32::MIN / 2, 0), (i32::MAX / 2, 0)));
    }
}
