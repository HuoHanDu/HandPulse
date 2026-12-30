//! 鼠标轨迹存储（0.9.30 POC，v2 delta-varint 编解码）。
//!
//! 表结构见 `schema.rs`：一行 = 一个 `TraceChunk`（批处理合并约 5 秒或 1024 点），
//! `points` 是 `zstd(delta_varint_v2(points))`（解码完全向后兼容历史 `zstd(postcard(Vec<TracePoint>))`）。
//! 查询只解码与时间范围重叠的 chunk，复用单个 `TraceDecoder`，点多时按等步长降采样，
//! 避免一次把整库读进内存。
//!
//! 隐私：只有用户显式开启（meta `trace_enabled=1`）时 helper 才采点；
//! 这里是纯本地存储，数据随保留期清理、随「清空全部数据」清空。

use std::cell::RefCell;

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

/// v2 delta-varint 载荷魔数（8 字节，避免与旧 postcard 首字节碰撞）。
const V2_MAGIC: [u8; 8] = *b"HPTPv2\0\0";
/// 0.9.33 候选期写出的旧 3 字节魔数（`"TR\x02"`）；只读兼容，不再写出。
const V2_MAGIC_LEGACY: [u8; 3] = [0x54, 0x52, 0x02];
/// 单块 v2 点数独立上限（约 16 MiB 解压上限 / 16B 每点）；防止畸形 count 触发内存放大。
const MAX_V2_POINTS: usize = 1_000_000;

/// zstd level 1：在 delta-varint 坐标流上压缩率与 level 3 几乎相同，速度快 3–4×。
const ZSTD_LEVEL: i32 = 1;

/// 解压复用缓冲初始大小（64 KiB）：常规 chunk 零扩容。
const INITIAL_DECODE_SCRATCH: usize = 64 * 1024;

/// 单块轨迹解压上限（16 MiB）：防止畸形 zstd 块触发内存放大（解压炸弹）。
const MAX_DECODE_BYTES: usize = 16 * 1024 * 1024;

#[inline]
fn zigzag_encode_i64(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
fn zigzag_decode_i64(u: u64) -> i64 {
    ((u >> 1) as i64) ^ (-((u & 1) as i64))
}

#[inline]
fn zigzag_encode_i32(v: i32) -> u32 {
    ((v << 1) ^ (v >> 31)) as u32
}

#[inline]
fn zigzag_decode_i32(u: u32) -> i32 {
    ((u >> 1) as i32) ^ (-((u & 1) as i32))
}

#[inline]
fn write_varint_u64(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

#[inline]
fn write_varint_u32(out: &mut Vec<u8>, v: u32) {
    write_varint_u64(out, v as u64);
}

#[inline]
fn read_varint_u64(input: &[u8], pos: &mut usize) -> Result<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    loop {
        let &byte = input
            .get(*pos)
            .ok_or_else(|| anyhow::anyhow!("轨迹 v2 varint 意外截断"))?;
        *pos += 1;
        if shift == 63 && byte > 1 {
            anyhow::bail!("轨迹 v2 u64 varint 溢出");
        }
        out |= ((byte & 0x7f) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Ok(out);
        }
        shift += 7;
        if shift >= 64 {
            anyhow::bail!("轨迹 v2 u64 varint 过长");
        }
    }
}

#[inline]
fn read_varint_u32(input: &[u8], pos: &mut usize) -> Result<u32> {
    let v = read_varint_u64(input, pos)?;
    u32::try_from(v).map_err(|_| anyhow::anyhow!("轨迹 v2 u32 varint 溢出"))
}

/// 将点序列编码为紧凑的 v2 delta-varint 字节流（未压缩）。
fn encode_v2_points(points: &[TracePoint]) -> Result<Vec<u8>> {
    let count = u32::try_from(points.len()).context("轨迹块点数超出 u32 上限")?;
    let mut out = Vec::with_capacity(V2_MAGIC.len() + 5 + points.len().saturating_mul(4));
    out.extend_from_slice(&V2_MAGIC);
    write_varint_u32(&mut out, count);
    if let Some((first, rest)) = points.split_first() {
        write_varint_u64(&mut out, zigzag_encode_i64(first.ts));
        write_varint_u32(&mut out, zigzag_encode_i32(first.x));
        write_varint_u32(&mut out, zigzag_encode_i32(first.y));
        let mut prev_ts = first.ts;
        let mut prev_x = first.x;
        let mut prev_y = first.y;
        for p in rest {
            write_varint_u64(&mut out, zigzag_encode_i64(p.ts.wrapping_sub(prev_ts)));
            write_varint_u32(&mut out, zigzag_encode_i32(p.x.wrapping_sub(prev_x)));
            write_varint_u32(&mut out, zigzag_encode_i32(p.y.wrapping_sub(prev_y)));
            prev_ts = p.ts;
            prev_x = p.x;
            prev_y = p.y;
        }
    }
    Ok(out)
}

/// 识别 v2 魔数并返回其长度（兼容旧 3 字节魔数）。
fn v2_magic_len(raw: &[u8]) -> Option<usize> {
    if raw.starts_with(&V2_MAGIC) {
        Some(V2_MAGIC.len())
    } else if raw.starts_with(&V2_MAGIC_LEGACY) {
        Some(V2_MAGIC_LEGACY.len())
    } else {
        None
    }
}

/// 流式解码 v2 delta-varint 字节流，逐点回调，避免一次性分配整块 Vec。
fn decode_v2_points_into(
    raw: &[u8],
    magic_len: usize,
    mut f: impl FnMut(TracePoint),
) -> Result<()> {
    let mut pos = magic_len;
    let count = read_varint_u32(raw, &mut pos)? as usize;
    if count == 0 {
        if pos != raw.len() {
            anyhow::bail!("轨迹 v2 空块存在多余尾部字节");
        }
        return Ok(());
    }
    if count > MAX_V2_POINTS {
        anyhow::bail!("轨迹 v2 点数 {count} 超过单块上限 {MAX_V2_POINTS}");
    }
    // 每个点至少占 3 字节（dt/dx/dy 各至少 1 字节 varint），先校验防止畸形 count 触发 OOM。
    let remaining = raw.len().saturating_sub(pos);
    if count > remaining / 3 {
        anyhow::bail!("轨迹 v2 点数与载荷长度不匹配");
    }
    let mut ts = zigzag_decode_i64(read_varint_u64(raw, &mut pos)?);
    let mut x = zigzag_decode_i32(read_varint_u32(raw, &mut pos)?);
    let mut y = zigzag_decode_i32(read_varint_u32(raw, &mut pos)?);
    f(TracePoint { ts, x, y });
    for _ in 1..count {
        let dt = zigzag_decode_i64(read_varint_u64(raw, &mut pos)?);
        let dx = zigzag_decode_i32(read_varint_u32(raw, &mut pos)?);
        let dy = zigzag_decode_i32(read_varint_u32(raw, &mut pos)?);
        ts = ts.wrapping_add(dt);
        x = x.wrapping_add(dx);
        y = y.wrapping_add(dy);
        f(TracePoint { ts, x, y });
    }
    if pos != raw.len() {
        anyhow::bail!("轨迹 v2 存在未消费尾部字节");
    }
    Ok(())
}

/// 解码 v2 delta-varint 字节流（已确认以 v2 魔数开头）。
#[cfg_attr(not(test), allow(dead_code))]
fn decode_v2_points(raw: &[u8]) -> Result<Vec<TracePoint>> {
    let magic_len = v2_magic_len(raw).ok_or_else(|| anyhow::anyhow!("轨迹 v2 魔数缺失"))?;
    let mut points = Vec::new();
    decode_v2_points_into(raw, magic_len, |p| points.push(p))?;
    Ok(points)
}

/// 解码已解压载荷：识别 v2 魔数走 delta-varint，其余透明回退历史 postcard 格式。
///
/// 若载荷以 v2 魔数开头但 v2 解码失败，再尝试 postcard：消除旧 postcard
/// 首字节恰好与魔数相同的极小概率碰撞（旧块仍可读）。
fn decode_raw_points_into(raw: &[u8], mut f: impl FnMut(TracePoint)) -> Result<()> {
    if let Some(magic_len) = v2_magic_len(raw) {
        match decode_v2_points_into(raw, magic_len, &mut f) {
            Ok(()) => return Ok(()),
            Err(v2_err) => {
                return match postcard::from_bytes::<Vec<TracePoint>>(raw) {
                    Ok(points) => {
                        for p in points {
                            f(p);
                        }
                        Ok(())
                    }
                    Err(_) => Err(v2_err),
                };
            }
        }
    }
    let points: Vec<TracePoint> =
        postcard::from_bytes(raw).context("轨迹 postcard 反序列化失败")?;
    for p in points {
        f(p);
    }
    Ok(())
}

fn decode_raw_points(raw: &[u8]) -> Result<Vec<TracePoint>> {
    let mut points = Vec::new();
    decode_raw_points_into(raw, |p| points.push(p))?;
    Ok(points)
}

/// 创建供写线程长期复用的 zstd level-1 压缩器（避免每次落盘分配 ~1 MiB `ZSTD_CCtx`）。
pub fn new_compressor() -> Result<zstd::bulk::Compressor<'static>> {
    zstd::bulk::Compressor::new(ZSTD_LEVEL).context("轨迹 zstd 压缩器初始化失败")
}

/// 使用外部复用的 zstd 压缩器编码 chunk → v2 delta-varint + zstd(level 1) BLOB。
pub fn encode_chunk_with(
    compressor: &mut zstd::bulk::Compressor<'_>,
    chunk: &TraceChunk,
) -> Result<Vec<u8>> {
    let raw = encode_v2_points(&chunk.points)?;
    compressor.compress(&raw).context("轨迹 zstd 压缩失败")
}

thread_local! {
    static TRACE_COMPRESSOR: RefCell<Option<zstd::bulk::Compressor<'static>>> =
        const { RefCell::new(None) };
}

/// chunk → BLOB：v2 delta-varint 编码后复用线程局部 zstd(level 1) 压缩器。
pub fn encode_chunk(chunk: &TraceChunk) -> Result<Vec<u8>> {
    TRACE_COMPRESSOR.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(new_compressor()?);
        }
        encode_chunk_with(slot.as_mut().expect("compressor initialized"), chunk)
    })
}

/// 可复用轨迹解压器：单次查询跨所有行复用同一个 `ZSTD_DCtx`（~128 KiB）与解压 scratch 缓冲，
/// 同时严格保持 16 MiB 解压炸弹上限且不预先分配 16 MiB。
pub struct TraceDecoder {
    decompressor: zstd::bulk::Decompressor<'static>,
    scratch: Vec<u8>,
}

impl TraceDecoder {
    pub fn new() -> Result<Self> {
        let decompressor = zstd::bulk::Decompressor::new().context("轨迹 zstd 解压器初始化失败")?;
        Ok(Self {
            decompressor,
            scratch: vec![0u8; INITIAL_DECODE_SCRATCH],
        })
    }

    fn decompress_bounded(&mut self, bytes: &[u8]) -> Result<usize> {
        loop {
            match self
                .decompressor
                .decompress_to_buffer(bytes, self.scratch.as_mut_slice())
            {
                Ok(written) => return Ok(written),
                Err(err) => {
                    if err.to_string().contains("Destination buffer is too small") {
                        let cur = self.scratch.len();
                        if cur >= MAX_DECODE_BYTES {
                            anyhow::bail!("轨迹块解压后超过 16 MiB 上限，已拒绝");
                        }
                        let next = cur.saturating_mul(2).min(MAX_DECODE_BYTES);
                        self.scratch.resize(next, 0);
                    } else {
                        return Err(err).context("轨迹 zstd 解压失败");
                    }
                }
            }
        }
    }

    /// BLOB → 点列表（自动识别 v2 delta-varint 或历史 postcard）。
    pub fn decode(&mut self, bytes: &[u8]) -> Result<Vec<TracePoint>> {
        let raw_len = self.decompress_bounded(bytes)?;
        decode_raw_points(&self.scratch[..raw_len])
    }

    /// 流式解码：逐点回调，不分配整块点 Vec（查询直接喂给 Downsampler）。
    pub fn decode_into(&mut self, bytes: &[u8], f: impl FnMut(TracePoint)) -> Result<()> {
        let raw_len = self.decompress_bounded(bytes)?;
        decode_raw_points_into(&self.scratch[..raw_len], f)
    }

    /// 只校验载荷可解码（导入校验用），不保留点。
    pub fn validate(&mut self, bytes: &[u8]) -> Result<()> {
        self.decode_into(bytes, |_| {})
    }
}

/// 使用复用的 [`TraceDecoder`] 解码单块轨迹 BLOB。
pub fn decode_chunk_with(decoder: &mut TraceDecoder, bytes: &[u8]) -> Result<Vec<TracePoint>> {
    decoder.decode(bytes)
}

/// 流式解码单块轨迹 BLOB，逐点交给回调。
pub fn decode_chunk_into(
    decoder: &mut TraceDecoder,
    bytes: &[u8],
    f: impl FnMut(TracePoint),
) -> Result<()> {
    decoder.decode_into(bytes, f)
}

/// BLOB → 点列表（兼容 v2 delta-varint 与历史 postcard）。
#[cfg_attr(not(test), allow(dead_code))]
pub fn decode_chunk(bytes: &[u8]) -> Result<Vec<TracePoint>> {
    let mut decoder = TraceDecoder::new()?;
    decode_chunk_with(&mut decoder, bytes)
}

/// 使用复用压缩器落一个 chunk；同一 `start_ts` 重复写入（重发/重放）用 REPLACE 覆盖。
pub fn insert_chunk_with(
    conn: &Connection,
    compressor: &mut zstd::bulk::Compressor<'_>,
    chunk: &TraceChunk,
) -> Result<()> {
    let points = encode_chunk_with(compressor, chunk)?;
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO trace_chunk(start_ts,end_ts,points) VALUES(?1,?2,?3)",
    )?;
    stmt.execute(rusqlite::params![chunk.start_ts, chunk.end_ts(), points])?;
    Ok(())
}

/// 落一个 chunk；同一 `start_ts` 重复写入（重发/重放）用 REPLACE 覆盖。
pub fn insert_chunk(conn: &Connection, chunk: &TraceChunk) -> Result<()> {
    let points = encode_chunk(chunk)?;
    let mut stmt = conn.prepare_cached(
        "INSERT OR REPLACE INTO trace_chunk(start_ts,end_ts,points) VALUES(?1,?2,?3)",
    )?;
    stmt.execute(rusqlite::params![chunk.start_ts, chunk.end_ts(), points])?;
    Ok(())
}

/// 落一个 chunk；若同一 `start_ts` 已有行（相邻批次首点落在同一毫秒），
/// 合并两点集合并去重，而不是用 REPLACE 覆盖旧批次。
pub fn insert_chunk_merge_with(
    conn: &Connection,
    compressor: &mut zstd::bulk::Compressor<'_>,
    chunk: &TraceChunk,
) -> Result<()> {
    let existing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT points FROM trace_chunk WHERE start_ts=?1",
            [chunk.start_ts],
            |r| r.get(0),
        )
        .optional()?;
    match existing {
        Some(blob) => {
            let mut decoder = TraceDecoder::new()?;
            let mut points = decoder.decode(&blob)?;
            points.extend_from_slice(&chunk.points);
            points.sort_by_key(|p| p.ts);
            points.dedup();
            let merged = TraceChunk {
                start_ts: chunk.start_ts,
                points,
            };
            insert_chunk_with(conn, compressor, &merged)
        }
        None => insert_chunk_with(conn, compressor, chunk),
    }
}

/// 同 [`insert_chunk_merge_with`]，使用线程局部压缩器。
pub fn insert_chunk_merge(conn: &Connection, chunk: &TraceChunk) -> Result<()> {
    let existing: Option<Vec<u8>> = conn
        .query_row(
            "SELECT points FROM trace_chunk WHERE start_ts=?1",
            [chunk.start_ts],
            |r| r.get(0),
        )
        .optional()?;
    match existing {
        Some(blob) => {
            let mut decoder = TraceDecoder::new()?;
            let mut points = decoder.decode(&blob)?;
            points.extend_from_slice(&chunk.points);
            points.sort_by_key(|p| p.ts);
            points.dedup();
            let merged = TraceChunk {
                start_ts: chunk.start_ts,
                points,
            };
            insert_chunk(conn, &merged)
        }
        None => insert_chunk(conn, chunk),
    }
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

/// 流式等步长抽稀状态：内存始终有界（≤ 2 * max_points）。
struct Downsampler {
    start_ts: i64,
    end_ts: i64,
    since_ts: Option<i64>,
    max_points: usize,
    points: Vec<TracePoint>,
    stride: i64,
    next_index: i64,
    seen: i64,
}

impl Downsampler {
    fn new(start_ts: i64, end_ts: i64, since_ts: Option<i64>, max_points: usize) -> Self {
        Self {
            start_ts,
            end_ts,
            since_ts,
            max_points,
            points: Vec::new(),
            stride: 1,
            next_index: 0,
            seen: 0,
        }
    }

    #[inline]
    fn push(&mut self, p: TracePoint) {
        if p.ts < self.start_ts || p.ts > self.end_ts {
            return;
        }
        if self.since_ts.is_some_and(|since| p.ts <= since) {
            return;
        }
        if self.seen == self.next_index {
            self.points.push(p);
            self.next_index = self.next_index.saturating_add(self.stride);
        }
        self.seen = self.seen.saturating_add(1);
        // 超过 2 倍上限就把步长翻倍、丢一半，保证内存不随范围线性增长。
        if self.points.len() > self.max_points.saturating_mul(2) {
            self.stride = self.stride.saturating_mul(2);
            self.points = std::mem::take(&mut self.points)
                .into_iter()
                .step_by(2)
                .collect();
            self.next_index = (self.points.len() as i64).saturating_mul(self.stride);
        }
    }

    fn finish(mut self) -> TrajectoryView {
        // chunk 内本身有序，但相邻 chunk 或并发刷盘窗口的 pending 可能重叠，先排序去重。
        self.points.sort_by_key(|p| p.ts);
        self.points.dedup();

        // 最后再按均匀索引采样收敛到 max_points（避免 div_ceil 在略超上限时直接腰斩点数）。
        let len = self.points.len();
        let truncated = self.stride > 1 || len > self.max_points;
        if len > self.max_points {
            self.points = (0..self.max_points)
                .map(|i| self.points[(i as u128 * len as u128 / self.max_points as u128) as usize])
                .collect();
        }

        let view_start = self.points.first().map(|p| p.ts);
        let view_end = self.points.last().map(|p| p.ts);
        TrajectoryView {
            points: self.points,
            truncated,
            start_ts: view_start,
            end_ts: view_end,
        }
    }
}

fn drain_rows(
    rows: &mut rusqlite::Rows<'_>,
    decoder: &mut Option<TraceDecoder>,
    sampler: &mut Downsampler,
) -> Result<()> {
    while let Some(row) = rows.next()? {
        let blob = row.get_ref(0)?.as_blob()?;
        let dec = match decoder.as_mut() {
            Some(d) => d,
            None => decoder.insert(TraceDecoder::new()?),
        };
        // 坏块跳过而不是让整次查询失败；流式解码直接喂给 Downsampler。
        if let Err(err) = decode_chunk_into(dec, blob, |p| sampler.push(p)) {
            eprintln!("[handpulse] 跳过损坏的轨迹块：{err}");
        }
    }
    Ok(())
}

/// 查询 `[start_ts, end_ts]`（含两端）内的轨迹点，并无缝合并尚未落盘的 RAM 缓冲点 `pending`。
///
/// - 按是否提供 `since_ts` 拆成两条无 `OR` 的 SQL 分支，直接命中 `idx_trace_chunk_end_ts`；
/// - 跨所有行复用单个 [`TraceDecoder`] 且直接借用 SQLite row BLOB（零额外堆拷贝）；
/// - 点上界 `max_points`（默认 [`DEFAULT_MAX_POINTS`]）用**流式等步长抽稀**实现：
///   双倍步长压缩 + 末尾精确收敛，内存始终约为 `2 * max_points` 个点；
/// - 返回点按 ts 升序，`start_ts` / `end_ts` 是实际返回点的首尾。
pub fn query_range_with_pending(
    conn: &Connection,
    start_ts: i64,
    end_ts: i64,
    max_points: Option<u32>,
    since_ts: Option<i64>,
    pending: &[TracePoint],
) -> Result<TrajectoryView> {
    if end_ts < start_ts {
        return Ok(TrajectoryView::default());
    }
    let max_points = max_points
        .unwrap_or(DEFAULT_MAX_POINTS)
        .clamp(1, DEFAULT_MAX_POINTS) as usize;
    let mut decoder: Option<TraceDecoder> = None;
    let mut sampler = Downsampler::new(start_ts, end_ts, since_ts, max_points);

    if let Some(since) = since_ts {
        // 无 OR 谓词：end_ts > max(since, start_ts - 1) 数学等价于 end_ts >= start_ts AND end_ts > since。
        let min_end_exclusive = since.max(start_ts.saturating_sub(1));
        let mut stmt = conn.prepare_cached(
            "SELECT points FROM trace_chunk
             WHERE end_ts > ?1 AND start_ts <= ?2
             ORDER BY start_ts",
        )?;
        let mut rows = stmt.query(rusqlite::params![min_end_exclusive, end_ts])?;
        drain_rows(&mut rows, &mut decoder, &mut sampler)?;
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT points FROM trace_chunk
             WHERE end_ts >= ?1 AND start_ts <= ?2
             ORDER BY start_ts",
        )?;
        let mut rows = stmt.query(rusqlite::params![start_ts, end_ts])?;
        drain_rows(&mut rows, &mut decoder, &mut sampler)?;
    }

    for &p in pending {
        sampler.push(p);
    }

    Ok(sampler.finish())
}

/// 查询 `[start_ts, end_ts]`（含两端）内的已落盘轨迹点。
#[cfg_attr(not(test), allow(dead_code))]
pub fn query_range(
    conn: &Connection,
    start_ts: i64,
    end_ts: i64,
    max_points: Option<u32>,
    since_ts: Option<i64>,
) -> Result<TrajectoryView> {
    query_range_with_pending(conn, start_ts, end_ts, max_points, since_ts, &[])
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
    db.with_read_conn(|conn| read_meta_u64(conn, TRACE_ENABLED_KEY))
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

    #[test]
    fn v2_delta_varint_roundtrip_edge_cases() {
        let mut comp = new_compressor().unwrap();
        let mut dec = TraceDecoder::new().unwrap();

        // 空 chunk
        let empty = TraceChunk {
            start_ts: 1_700_000_000_000,
            points: vec![],
        };
        let blob = encode_chunk_with(&mut comp, &empty).unwrap();
        assert_eq!(decode_chunk_with(&mut dec, &blob).unwrap(), empty.points);

        // 单点 + 负坐标（副屏在主屏左侧/上方）
        let single = TraceChunk {
            start_ts: 1_700_000_000_000,
            points: vec![p(1_700_000_000_000, -1920, -1080)],
        };
        let blob = encode_chunk_with(&mut comp, &single).unwrap();
        assert_eq!(decode_chunk_with(&mut dec, &blob).unwrap(), single.points);

        // 多屏负坐标、大时间间隔、时钟回跳与极值坐标
        let complex = TraceChunk {
            start_ts: 1_700_000_000_000,
            points: vec![
                p(1_700_000_000_000, -2560, -1440),
                p(1_700_000_000_008, -2552, -1435),
                p(1_700_000_000_016, 0, 0),
                p(1_700_086_400_016, 3840, 2160), // +24h 大间隔
                p(1_700_086_399_000, i32::MIN, i32::MAX), // 负时间差 + i32 极值
                p(1_700_086_400_500, i32::MAX, i32::MIN),
            ],
        };
        let blob = encode_chunk_with(&mut comp, &complex).unwrap();
        assert_eq!(decode_chunk_with(&mut dec, &blob).unwrap(), complex.points);
    }

    #[test]
    fn decode_legacy_postcard_blob_transparently() {
        let pts = vec![
            p(1_700_000_000_000, 100, 200),
            p(1_700_000_000_010, -50, 310),
            p(1_700_000_000_025, 1920, 1080),
        ];
        let legacy_raw = postcard::to_stdvec(&pts).unwrap();
        assert!(!legacy_raw.starts_with(&V2_MAGIC));
        let legacy_blob = zstd::stream::encode_all(&legacy_raw[..], 3).unwrap();

        assert_eq!(decode_chunk(&legacy_blob).unwrap(), pts);

        // 同时验证写入库后与 v2 chunk 混合查询完全透明
        let c = mem();
        c.execute(
            "INSERT INTO trace_chunk(start_ts,end_ts,points) VALUES(?1,?2,?3)",
            rusqlite::params![pts[0].ts, pts.last().unwrap().ts, legacy_blob],
        )
        .unwrap();
        let v2_chunk = TraceChunk {
            start_ts: 1_700_000_000_100,
            points: vec![p(1_700_000_000_100, 500, 600)],
        };
        insert_chunk(&c, &v2_chunk).unwrap();

        let view = query_range(&c, 1_700_000_000_000, 1_700_000_000_200, None, None).unwrap();
        assert_eq!(view.points.len(), 4);
        assert_eq!(&view.points[..3], &pts[..]);
        assert_eq!(view.points[3], p(1_700_000_000_100, 500, 600));
    }

    #[test]
    fn query_range_with_pending_merges_sorts_and_dedups() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000, 1010, 1020])).unwrap();

        // pending 包含：与 DB 重叠的 1020、未落盘的 1030/1040、乱序的 1025、以及超范围的 2000
        let pending = vec![
            p(1020, 2, -2), // 与 chunk(1000, &[1000, 1010, 1020]) 第 3 点完全相同
            p(1040, 40, -40),
            p(1025, 25, -25),
            p(1030, 30, -30),
            p(2000, 99, -99),
        ];

        let view = query_range_with_pending(&c, 1000, 1050, None, None, &pending).unwrap();
        let ts: Vec<i64> = view.points.iter().map(|pt| pt.ts).collect();
        assert_eq!(ts, vec![1000, 1010, 1020, 1025, 1030, 1040]);
        assert_eq!((view.start_ts, view.end_ts), (Some(1000), Some(1040)));
        assert!(!view.truncated);

        // 增量刷新 since_ts 越过 DB 最后一点：SQLite 命中 0 行但仍返回 pending 新点
        let live = query_range_with_pending(&c, 1000, 1050, None, Some(1020), &pending).unwrap();
        let ts: Vec<i64> = live.points.iter().map(|pt| pt.ts).collect();
        assert_eq!(ts, vec![1025, 1030, 1040]);
        assert_eq!((live.start_ts, live.end_ts), (Some(1025), Some(1040)));
    }

    #[test]
    fn v2_codec_shrinks_payload_vs_legacy_postcard() {
        // 模拟一段 250 点平滑鼠标移动（~2 秒）
        let mut pts = Vec::with_capacity(250);
        let mut ts = 1_700_000_000_000i64;
        let mut x = 960i32;
        let mut y = 540i32;
        for i in 0..250 {
            ts += 8 + (i % 3) as i64;
            x += 5 + (i % 4);
            y += if i % 2 == 0 { 3 } else { -2 };
            pts.push(p(ts, x, y));
        }
        let legacy_raw = postcard::to_stdvec(&pts).unwrap();
        let v2_raw = encode_v2_points(&pts).unwrap();
        assert!(
            v2_raw.len() * 2 < legacy_raw.len(),
            "v2 未压缩载荷应不到 postcard 的一半：v2={} vs legacy={}",
            v2_raw.len(),
            legacy_raw.len()
        );

        let c = TraceChunk::from_points(pts).unwrap();
        let v2_blob = encode_chunk(&c).unwrap();
        let legacy_blob = zstd::stream::encode_all(&legacy_raw[..], 3).unwrap();
        assert!(
            v2_blob.len() < legacy_blob.len(),
            "v2 zstd(1) 应小于 legacy postcard zstd(3)：v2={} vs legacy={}",
            v2_blob.len(),
            legacy_blob.len()
        );
    }

    #[test]
    fn decode_rejects_decompression_bomb_over_16mib() {
        let oversized = vec![0u8; MAX_DECODE_BYTES + 1024];
        let mut comp = new_compressor().unwrap();
        let bomb = comp.compress(&oversized).unwrap();
        assert!(bomb.len() < 16 * 1024, "高压缩比炸弹体积应很小");

        let err = decode_chunk(&bomb).unwrap_err().to_string();
        assert!(
            err.contains("16 MiB"),
            "超过 16 MiB 必须被明确拒绝，实际错误：{err}"
        );
    }

    #[test]
    fn v2_rejects_count_over_independent_limit() {
        let mut raw = Vec::from(V2_MAGIC);
        write_varint_u32(&mut raw, MAX_V2_POINTS as u32 + 1);
        let err = decode_v2_points(&raw).unwrap_err().to_string();
        assert!(err.contains("超过单块上限"), "实际错误：{err}");
        let err = decode_v2_points(&[0x00, 0x01]).unwrap_err().to_string();
        assert!(err.contains("魔数"), "实际错误：{err}");
    }

    #[test]
    fn legacy_three_byte_magic_still_decodes_and_streams() {
        let pts = vec![p(1_700_000_000_000, 10, 20), p(1_700_000_000_016, 30, 40)];
        let encoded = encode_v2_points(&pts).unwrap();
        assert!(encoded.starts_with(&V2_MAGIC));
        let mut legacy_raw = Vec::from(V2_MAGIC_LEGACY);
        legacy_raw.extend_from_slice(&encoded[V2_MAGIC.len()..]);
        let legacy_blob = zstd::stream::encode_all(&legacy_raw[..], 1).unwrap();
        let mut dec = TraceDecoder::new().unwrap();
        let mut streamed = Vec::new();
        dec.decode_into(&legacy_blob, |pt| streamed.push(pt))
            .unwrap();
        assert_eq!(streamed, pts);
        dec.validate(&legacy_blob).unwrap();
    }

    #[test]
    fn postcard_payload_with_v2_legacy_magic_prefix_falls_back() {
        // 84 点旧 postcard 首字节 0x54（count varint），再让首点 ts=41 (zigzag 0x52)、
        // x=1 (zigzag 0x02)，恰好凑出旧魔数 "TR\x02"；必须回退 postcard 而不是误判失败。
        let mut pts = vec![p(41, 1, 0)];
        for i in 1..84 {
            pts.push(p(100 + i64::from(i), i, -i));
        }
        let raw = postcard::to_stdvec(&pts).unwrap();
        assert!(raw.starts_with(&V2_MAGIC_LEGACY), "构造的碰撞前缀不匹配");
        let decoded = decode_raw_points(&raw).unwrap();
        assert_eq!(decoded, pts);
    }

    #[test]
    fn query_skips_corrupt_chunk_and_still_returns_good_points() {
        let c = mem();
        insert_chunk(&c, &chunk(1000, &[1000, 1010])).unwrap();
        c.execute(
            "INSERT INTO trace_chunk(start_ts,end_ts,points) VALUES(500,2000,?1)",
            rusqlite::params![vec![0xffu8, 0x00, 0x01, 0x02]],
        )
        .unwrap();
        let view = query_range(&c, 0, 3000, None, None).unwrap();
        let ts: Vec<i64> = view.points.iter().map(|p| p.ts).collect();
        assert_eq!(ts, vec![1000, 1010], "坏块应跳过而不是让整次查询失败");
    }

    #[test]
    fn query_clamps_max_points_to_default() {
        let c = mem();
        let ts: Vec<i64> = (1..=100).collect();
        insert_chunk(&c, &chunk(1, &ts)).unwrap();
        let view = query_range(&c, 1, 100, Some(u32::MAX), None).unwrap();
        assert_eq!(view.points.len(), 100);
        assert!(!view.truncated);
    }
}
