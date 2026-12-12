//! 鼠标轨迹存储（0.9.30 POC）。
//!
//! 表结构见 `schema.rs`：一行 = 一个 `TraceChunk`（约 0.5 秒），`points` 是
//! `zstd(postcard(Vec<TracePoint>))`。查询只解码与时间范围重叠的 chunk，
//! 点多时按等步长降采样，避免一次把整库读进内存。
//!
//! 隐私：只有用户显式开启（meta `trace_enabled=1`）时 helper 才采点；
//! 这里是纯本地存储，数据随保留期清理、随「清空全部数据」清空。

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use handpulse_capture_core::{TraceChunk, TracePoint};

use super::Db;
use super::read_meta_u64;
use super::set_meta;

/// 单次查询默认上限：超出按等步长抽稀。
pub const DEFAULT_MAX_POINTS: u32 = 200_000;

/// meta 里表示开关的键。
pub const TRACE_ENABLED_KEY: &str = "trace_enabled";

/// chunk → BLOB：postcard 序列化后 zstd 压缩（与桶 payload 同一套做法，但不用 JSON）。
pub fn encode_chunk(chunk: &TraceChunk) -> Result<Vec<u8>> {
    let raw = postcard::to_stdvec(&chunk.points).context("轨迹 postcard 序列化失败")?;
    zstd::stream::encode_all(&raw[..], 3).context("轨迹 zstd 压缩失败")
}

/// 单块轨迹解压上限（16 MiB）：防止畸形 zstd 块触发内存放大（解压炸弹）。
const MAX_DECODE_BYTES: u64 = 16 * 1024 * 1024;

/// BLOB → 点列表。
pub fn decode_chunk(bytes: &[u8]) -> Result<Vec<TracePoint>> {
    use std::io::Read;
    let decoder = zstd::stream::Decoder::new(bytes).context("轨迹 zstd 解压初始化失败")?;
    let mut raw = Vec::new();
    decoder
        .take(MAX_DECODE_BYTES + 1)
        .read_to_end(&mut raw)
        .context("轨迹 zstd 解压失败")?;
    if raw.len() as u64 > MAX_DECODE_BYTES {
        anyhow::bail!("轨迹块解压后超过 16 MiB 上限，已拒绝");
    }
    postcard::from_bytes(&raw).context("轨迹 postcard 反序列化失败")
}

/// 落一个 chunk；同一 `start_ts` 重复写入（重发/重放）用 REPLACE 覆盖。
pub fn insert_chunk(conn: &Connection, chunk: &TraceChunk) -> Result<()> {
    let points = encode_chunk(chunk)?;
    conn.execute(
        "INSERT OR REPLACE INTO trace_chunk(start_ts,end_ts,points) VALUES(?1,?2,?3)",
        rusqlite::params![chunk.start_ts, chunk.end_ts(), points],
    )?;
    Ok(())
}

/// 返回给前端的轨迹视图（camelCase：`startTs` / `endTs`）。
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryView {
    /// 已按 ts 升序（可能被降采样）。
    pub points: Vec<TracePoint>,
    /// 是否因 `max_points` 降采样。
    pub truncated: bool,
    /// 实际返回点的首尾时间戳；无点时为 None。
    pub start_ts: Option<i64>,
    pub end_ts: Option<i64>,
}

/// meta 里表示坐标空间的键。0.9.32 起 helper 改为 Per-Monitor V2，坐标统一为物理像素。
pub const TRACE_SPACE_KEY: &str = "trace_space";

/// 0.9.32 一次性维护：旧 helper 是 DPI-unaware，`GetCursorPos` 记录的是缩放后的逻辑坐标；
/// 现在统一为物理像素，旧轨迹与显示器边界不再一致，首次升级清空一次实验轨迹并打标记。
///
/// 返回是否清掉了旧数据；重复调用直接返回 false。
pub fn migrate_legacy_space(db: &Db) -> Result<bool> {
    let conn = db.open_write()?;
    let done: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            [TRACE_SPACE_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if done.is_some() {
        return Ok(false);
    }
    let deleted = conn.execute("DELETE FROM trace_chunk", [])?;
    set_meta(&conn, TRACE_SPACE_KEY, "physical")?;
    Ok(deleted > 0)
}

/// 查询 `[start_ts, end_ts]`（含两端）内的轨迹点。
///
/// - 只解码与范围重叠的 chunk（`end_ts >= start AND start_ts <= end`），一次只持有一个
///   chunk 的 BLOB，避免 30 天范围把整库读进内存；
/// - `since_ts` 非空时只返回 `ts > since_ts` 的点（前端增量刷新），并跳过整块早于 since
///   的 chunk；
/// - 点上界 `max_points`（默认 [`DEFAULT_MAX_POINTS`]）用**流式等步长抽稀**实现：
///   双倍步长压缩 + 末尾精确收敛，内存始终约为 `2 * max_points` 个点；
/// - 返回点按 ts 升序，`start_ts` / `end_ts` 是实际返回点的首尾。
pub fn query_range(
    conn: &Connection,
    start_ts: i64,
    end_ts: i64,
    max_points: Option<u32>,
    since_ts: Option<i64>,
) -> Result<TrajectoryView> {
    if end_ts < start_ts {
        return Ok(TrajectoryView::default());
    }
    let max_points = max_points.unwrap_or(DEFAULT_MAX_POINTS).max(1) as usize;

    let mut stmt = conn.prepare_cached(
        "SELECT points FROM trace_chunk
         WHERE end_ts >= ?1 AND start_ts <= ?2 AND (?3 IS NULL OR end_ts > ?3)
         ORDER BY start_ts",
    )?;
    let mut rows = stmt.query(rusqlite::params![start_ts, end_ts, since_ts])?;

    // 流式降采样状态：stride 是当前抽样步长，next_index 是下一个要保留的全局序号。
    let mut points: Vec<TracePoint> = Vec::new();
    let mut stride: i64 = 1;
    let mut next_index: i64 = 0;
    let mut seen: i64 = 0;

    while let Some(row) = rows.next()? {
        let blob: Vec<u8> = row.get(0)?;
        for p in decode_chunk(&blob)? {
            if p.ts < start_ts || p.ts > end_ts {
                continue;
            }
            if since_ts.is_some_and(|since| p.ts <= since) {
                continue;
            }
            if seen == next_index {
                points.push(p);
                next_index = next_index.saturating_add(stride);
            }
            seen = seen.saturating_add(1);
            // 超过 2 倍上限就把步长翻倍、丢一半，保证内存不随范围线性增长。
            if points.len() > max_points.saturating_mul(2) {
                stride = stride.saturating_mul(2);
                points = points.into_iter().step_by(2).collect();
                next_index = (points.len() as i64).saturating_mul(stride);
            }
        }
    }

    // 最后再按均匀索引采样收敛到 max_points（避免 div_ceil 在略超上限时直接腰斩点数）。
    let len = points.len();
    let truncated = stride > 1 || len > max_points;
    if len > max_points {
        points = (0..max_points)
            .map(|i| points[(i as u128 * len as u128 / max_points as u128) as usize])
            .collect();
    }
    // chunk 内本身有序，但相邻 chunk 的时间可能重叠（重放/补发），排一次保证升序。
    points.sort_by_key(|p| p.ts);

    let view_start = points.first().map(|p| p.ts);
    let view_end = points.last().map(|p| p.ts);
    Ok(TrajectoryView {
        points,
        truncated,
        start_ts: view_start,
        end_ts: view_end,
    })
}

/// 保留期清理：删掉整块都早于 `cutoff_ms`（epoch 毫秒）的 chunk，返回删除行数。
pub fn purge_before(conn: &Connection, cutoff_ms: i64) -> Result<usize> {
    let removed = conn.execute("DELETE FROM trace_chunk WHERE end_ts < ?1", [cutoff_ms])?;
    Ok(removed)
}

/// 清空全部轨迹（不影响其它统计）。
pub fn clear(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM trace_chunk", [])?;
    Ok(())
}

/// 读取开关；meta 缺失 / 读取失败一律视为关闭（隐私默认安全）。
pub fn is_enabled(db: &Db) -> bool {
    let Ok(conn) = db.open_read() else {
        return false;
    };
    read_meta_u64(&conn, TRACE_ENABLED_KEY)
        .ok()
        .flatten()
        .unwrap_or(0)
        != 0
}

/// 写入开关（meta `trace_enabled` = 1 / 0）。
pub fn set_enabled(db: &Db, enabled: bool) -> Result<(), String> {
    let conn = db
        .open_write()
        .map_err(|e| format!("打开数据库失败：{e}"))?;
    super::set_meta(&conn, TRACE_ENABLED_KEY, if enabled { "1" } else { "0" })
        .map_err(|e| format!("写入轨迹开关失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema;
    use rusqlite::OptionalExtension;

    fn mem() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        schema::migrate(&mut c).unwrap();
        c
    }

    fn p(ts: i64, x: i32, y: i32) -> TracePoint {
        TracePoint { ts, x, y }
    }

    fn chunk(start: i64, ts: &[i64]) -> TraceChunk {
        TraceChunk {
            start_ts: start,
            points: ts
                .iter()
                .enumerate()
                .map(|(i, ts)| p(*ts, i as i32, -(i as i32)))
                .collect(),
        }
    }

    /// 每个测试独立的临时库（`Db` 需要文件路径）。
    fn temp_db(name: &str) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "handpulse-trace-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = Db::open(dir.join("test.db")).unwrap();
        (db, dir)
    }

    #[test]
    fn encode_decode_roundtrip() {
        let c = chunk(1000, &[1000, 1008, 1016]);
        let blob = encode_chunk(&c).unwrap();
        assert!(!blob.is_empty());
        let decoded = decode_chunk(&blob).unwrap();
        assert_eq!(decoded, c.points);
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(decode_chunk(&[0xff, 0x00, 0xff]).is_err());
    }

    #[test]
    fn insert_and_query_across_chunks() {
        let c = mem();
        // 故意乱序写入，验证输出按 ts 升序。
        insert_chunk(&c, &chunk(2000, &[2000])).unwrap();
        insert_chunk(&c, &chunk(1000, &[1000, 1010, 1020])).unwrap();
        insert_chunk(&c, &chunk(1030, &[1030, 1040])).unwrap();

        // end_ts 落的是块内最后一个点
        let end: i64 = c
            .query_row(
                "SELECT end_ts FROM trace_chunk WHERE start_ts=1030",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(end, 1040);

        // 跨 chunk + 边界（1020 / 1030 都在范围内）
        let v = query_range(&c, 1000, 1035, None, None).unwrap();
        let ts: Vec<i64> = v.points.iter().map(|p| p.ts).collect();
        assert_eq!(ts, vec![1000, 1010, 1020, 1030]);
        assert!(!v.truncated);
        assert_eq!(v.start_ts, Some(1000));
        assert_eq!(v.end_ts, Some(1030));

        // 只落在中间一段
        let v = query_range(&c, 1015, 1045, None, None).unwrap();
        let ts: Vec<i64> = v.points.iter().map(|p| p.ts).collect();
        assert_eq!(ts, vec![1020, 1030, 1040]);

        // 范围没有点 → 空视图
        let v = query_range(&c, 2005, 2100, None, None).unwrap();
        assert!(v.points.is_empty());
        assert_eq!(v.start_ts, None);
        assert_eq!(v.end_ts, None);

        // start > end 直接空
        assert!(
            query_range(&c, 2000, 1000, None, None)
                .unwrap()
                .points
                .is_empty()
        );
    }

    #[test]
    fn insert_replaces_same_start_ts() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000, 1010])).unwrap();
        insert_chunk(&c, &chunk(1000, &[1000, 1015, 1020])).unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(
            query_range(&c, 1000, 1100, None, None)
                .unwrap()
                .points
                .len(),
            3
        );
    }

    #[test]
    fn query_since_only_returns_newer_points() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000, 1010, 1020])).unwrap();
        insert_chunk(&c, &chunk(1030, &[1030, 1040])).unwrap();

        let v = query_range(&c, 1000, 1045, None, Some(1015)).unwrap();
        let ts: Vec<i64> = v.points.iter().map(|p| p.ts).collect();
        assert_eq!(ts, vec![1020, 1030, 1040], "since 只取严格更新的点");
        assert_eq!((v.start_ts, v.end_ts), (Some(1020), Some(1040)));

        // since 正好等于最后一点 → 没有新点
        assert!(
            query_range(&c, 1000, 1045, None, Some(1040))
                .unwrap()
                .points
                .is_empty()
        );
        // since 早于范围 → 等价全量
        assert_eq!(
            query_range(&c, 1000, 1045, None, Some(0))
                .unwrap()
                .points
                .len(),
            5
        );
    }

    #[test]
    fn downsample_marks_truncated() {
        let c = mem();
        let ts: Vec<i64> = (1..=100).collect();
        insert_chunk(&c, &chunk(1, &ts)).unwrap();

        // 不超上限：全量、不截断
        let v = query_range(&c, 1, 100, Some(200), None).unwrap();
        assert_eq!(v.points.len(), 100);
        assert!(!v.truncated);
        assert_eq!((v.start_ts, v.end_ts), (Some(1), Some(100)));

        // 超上限：均匀索引采样，精确收敛到 max_points，首点保留且严格升序
        let v = query_range(&c, 1, 100, Some(10), None).unwrap();
        assert_eq!(v.points.len(), 10, "len={}", v.points.len());
        assert!(v.truncated);
        assert_eq!(v.start_ts, Some(1));
        let out: Vec<i64> = v.points.iter().map(|p| p.ts).collect();
        assert!(out.windows(2).all(|w| w[0] < w[1]), "必须升序");
        assert_eq!(v.end_ts, out.last().copied());

        // 略超上限（100 点、max_points=99）：均匀抽稀应保留 99 点而不是腰斩为 50 点
        let v = query_range(&c, 1, 100, Some(99), None).unwrap();
        assert_eq!(v.points.len(), 99);
        assert!(v.truncated);

        // max_points = 0 按 1 处理，不 panic
        let v = query_range(&c, 1, 100, Some(0), None).unwrap();
        assert_eq!(v.points.len(), 1);
        assert!(v.truncated);

        // 默认上限不截断小数据
        let v = query_range(&c, 1, 100, None, None).unwrap();
        assert_eq!(v.points.len(), 100);
        assert!(!v.truncated);
    }

    #[test]
    fn purge_before_removes_old_chunks() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000, 1010])).unwrap();
        insert_chunk(&c, &chunk(2000, &[2000, 2010])).unwrap();
        insert_chunk(&c, &chunk(3000, &[3000])).unwrap();

        // 部分清理：整块早于 cutoff 才删（1000 块 end=1010 < 1500）
        assert_eq!(purge_before(&c, 1500).unwrap(), 1);
        let ts: Vec<i64> = query_range(&c, 0, 9999, None, None)
            .unwrap()
            .points
            .iter()
            .map(|p| p.ts)
            .collect();
        assert_eq!(ts, vec![2000, 2010, 3000]);

        // 边界：cutoff 正好等于 end_ts 时不删（end_ts < cutoff）
        assert_eq!(purge_before(&c, 2010).unwrap(), 0);

        // 全部清理
        assert_eq!(purge_before(&c, i64::MAX).unwrap(), 2);
        assert!(
            query_range(&c, 0, 9999, None, None)
                .unwrap()
                .points
                .is_empty()
        );
    }

    #[test]
    fn clear_empties_only_traces() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000])).unwrap();
        c.execute(
            "INSERT INTO bucket(ts,granularity,device,actions,payload) VALUES(1,60,'kb',1,x'00')",
            [],
        )
        .unwrap();
        clear(&c).unwrap();
        let traces: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        let buckets: i64 = c
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get(0))
            .unwrap();
        assert_eq!((traces, buckets), (0, 1));
    }

    #[test]
    fn enabled_defaults_false_and_roundtrips() {
        let (db, dir) = temp_db("enabled");
        assert!(!is_enabled(&db));

        set_enabled(&db, true).unwrap();
        assert!(is_enabled(&db));
        let conn = db.open_read().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM meta WHERE key='trace_enabled'",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(raw.as_deref(), Some("1"));

        set_enabled(&db, false).unwrap();
        assert!(!is_enabled(&db));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_trace_space_clears_once() {
        let (db, dir) = temp_db("legacy-space");
        let c = db.open_write().unwrap();
        insert_chunk(&c, &chunk(1000, &[1000, 1010])).unwrap();
        drop(c);

        assert!(migrate_legacy_space(&db).unwrap(), "首次应清掉旧轨迹");
        let c = db.open_write().unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let space: Option<String> = c
            .query_row("SELECT value FROM meta WHERE key='trace_space'", [], |r| {
                r.get(0)
            })
            .optional()
            .unwrap();
        assert_eq!(space.as_deref(), Some("physical"));
        drop(c);

        assert!(!migrate_legacy_space(&db).unwrap(), "第二次不应再清");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
