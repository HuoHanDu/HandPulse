//! Writer 线程：独占 SQLite 写连接，后台落盘 + 预聚合 + 保留期清理。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{Local, TimeZone, Timelike};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use handpulse_capture_core::{AppMeta, TraceChunk};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, Transaction};

use super::payload::{Device, KbPayload, MousePayload, PadPayload, PersistBucket, decode, encode};
use super::trace;
use super::{
    PendingTrace, bump_data_version, purge_tx, read_meta_u64, retention_cutoff_ts, set_meta,
};

/// 轨迹内存批处理上限：累计达到该点数立刻合块落库。
const TRACE_BATCH_MAX_POINTS: usize = 1024;
/// 轨迹内存批处理最大延迟：有未落盘轨迹点时最多攒 5 秒再合块落库（减少约 10× WAL 提交）。
const TRACE_BATCH_MAX_DELAY: Duration = Duration::from_secs(5);
/// 无未落盘轨迹点时的通道休眠超时（兼顾每小时保留期清理检查）。
const IDLE_RECV_TIMEOUT: Duration = Duration::from_secs(30);
/// 轨迹落盘失败后的首次重试退避；连续失败按 2× 增长，封顶 30s，避免磁盘满/只读时忙等。
const TRACE_RETRY_MIN: Duration = Duration::from_secs(1);
const TRACE_RETRY_MAX: Duration = Duration::from_secs(30);

/// 轨迹批处理的调度状态：正常攒批 5s / 1024 点，失败后指数退避。
struct TraceFlushState {
    /// 下一次允许落盘的时间；None 表示当前没有待落盘点。
    due: Option<Instant>,
    /// 失败退避时长（成功后重置为 [`TRACE_RETRY_MIN`]）。
    retry_delay: Duration,
    /// 是否处于失败退避中（退避期间不因点数达到批量上限而立即重试）。
    in_backoff: bool,
}

impl TraceFlushState {
    fn new() -> Self {
        Self {
            due: None,
            retry_delay: TRACE_RETRY_MIN,
            in_backoff: false,
        }
    }

    fn note_points(&mut self, now: Instant, total_len: usize) {
        if self.due.is_none() {
            self.due = Some(now + TRACE_BATCH_MAX_DELAY);
        }
        if !self.in_backoff && total_len >= TRACE_BATCH_MAX_POINTS {
            self.due = Some(now);
        }
    }

    fn due_now(&self, now: Instant) -> bool {
        self.due.is_some_and(|due| now >= due)
    }

    fn timeout(&self, now: Instant) -> Duration {
        match self.due {
            Some(due) => due.saturating_duration_since(now).min(IDLE_RECV_TIMEOUT),
            None => IDLE_RECV_TIMEOUT,
        }
    }

    fn on_success(&mut self, now: Instant, remaining: usize) {
        self.in_backoff = false;
        self.retry_delay = TRACE_RETRY_MIN;
        self.due = (remaining > 0).then(|| now + TRACE_BATCH_MAX_DELAY);
    }

    fn on_failure(&mut self, now: Instant) {
        let delay = self.retry_delay;
        self.retry_delay = (self.retry_delay * 2).min(TRACE_RETRY_MAX);
        self.in_backoff = true;
        self.due = Some(now + delay);
    }

    fn clear(&mut self) {
        self.due = None;
        self.in_backoff = false;
        self.retry_delay = TRACE_RETRY_MIN;
    }
}

pub enum WriteMsg {
    Bucket(Box<PersistBucket>),
    /// 采集组件新发现的应用元信息（exe_name + exe_path），写入 app_registry。
    AppsDiscovered(Vec<AppMeta>),
    /// 鼠标轨迹块（0.9.30 POC）；落库失败只记 storage_error，不影响采集。
    Trace(TraceChunk),
    Clear(Sender<Result<(), String>>),
    ClearTrace(Sender<Result<(), String>>),
    Purge,
    Shutdown(Sender<()>),
}

/// 降低后台落盘线程优先级，确保压缩与 SQLite 提交不抢占前台应用/游戏 CPU。
#[cfg(windows)]
fn set_below_normal_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
fn set_below_normal_priority() {}

/// 启动 writer 线程；调用方持有 sender（Aggregator 克隆一份）与 JoinHandle（退出时 join）。
pub fn spawn(
    path: std::path::PathBuf,
    storage_error: Arc<Mutex<Option<String>>>,
    data_version: Arc<AtomicU64>,
    pending_trace: Arc<Mutex<PendingTrace>>,
) -> (Sender<WriteMsg>, std::thread::JoinHandle<()>) {
    let (tx, rx) = crossbeam_channel::bounded(1024);
    // 游戏配置自动解析在独立低优线程运行，AppsDiscovered 只入队，不阻塞写桶/purge。
    let (profile_tx, profile_rx) = crossbeam_channel::unbounded();
    let profile_worker =
        super::game_profile::spawn_profile_worker(path.clone(), data_version.clone(), profile_rx);
    let handle = std::thread::Builder::new()
        .name("hp-writer".into())
        .spawn(move || {
            set_below_normal_priority();
            let conn = match Connection::open(&path) {
                Ok(c) => c,
                Err(err) => {
                    *storage_error.lock() = Some(format!("数据库打开失败：{err}"));
                    return;
                }
            };
            let _ = conn.busy_timeout(Duration::from_millis(5000));
            let _ = conn.pragma_update(None, "journal_mode", "WAL");
            let _ = conn.pragma_update(None, "synchronous", "NORMAL");
            let _ = conn.pragma_update(None, "foreign_keys", "ON");
            let _ = conn.pragma_update(None, "secure_delete", "ON");
            if let Ok(ret) = read_meta_u64(&conn, "retention_days") {
                let _ = purge_all(&conn, ret.unwrap_or(30) as u32);
            }
            run(
                conn,
                rx,
                storage_error,
                data_version,
                pending_trace,
                profile_tx,
            );
            let _ = profile_worker.join();
        })
        .expect("spawn hp-writer");
    (tx, handle)
}

/// 保留期清理：现有桶/聚合（epoch 秒）+ 轨迹（epoch 毫秒，同一保留期口径）。
fn purge_all(conn: &Connection, retention_days: u32) -> Result<()> {
    purge_tx(conn, retention_days)?;
    let cutoff_ms = retention_cutoff_ts(retention_days).saturating_mul(1000);
    trace::purge_before(conn, cutoff_ms)?;
    Ok(())
}

/// 将内存批处理的未落盘轨迹点合并为单个 chunk 写入 SQLite。
///
/// 先快照写入再 drain 前缀，配合读端「先快照 pending 再查 SQLite」消除并发刷新可见性空洞。
fn flush_pending_trace(
    conn: &Connection,
    compressor: &mut Option<zstd::bulk::Compressor<'static>>,
    pending_trace: &Arc<Mutex<PendingTrace>>,
    state: &mut TraceFlushState,
    storage_error: &Arc<Mutex<Option<String>>>,
) {
    let now = Instant::now();
    let snapshot = {
        let buf = pending_trace.lock();
        if buf.is_empty() {
            state.clear();
            return;
        }
        buf.snapshot()
    };
    let count = snapshot.points.len();
    let mut points = snapshot.points;
    points.sort_by_key(|p| p.ts);
    let Some(chunk) = TraceChunk::from_points(points) else {
        state.clear();
        return;
    };
    let res = match compressor.as_mut() {
        Some(comp) => trace::insert_chunk_merge_with(conn, comp, &chunk),
        None => trace::insert_chunk_merge(conn, &chunk),
    };
    match res {
        Ok(()) => {
            *storage_error.lock() = None;
            let mut buf = pending_trace.lock();
            // 只删除快照对应的前缀；若期间发生过 clear（generation 变化）则不动新点。
            buf.drain_snapshot_prefix(snapshot.generation, count);
            let remaining = buf.len();
            drop(buf);
            state.on_success(now, remaining);
        }
        Err(err) => {
            *storage_error.lock() = Some(format!("写入轨迹失败：{err}"));
            let mut buf = pending_trace.lock();
            if buf.len() >= TRACE_BATCH_MAX_POINTS * 4 {
                // 快照前缀删除失败（期间被清空过）时仍要压回内存上限，只丢最旧的点。
                if !buf.drain_snapshot_prefix(snapshot.generation, count) {
                    buf.trim_to(TRACE_BATCH_MAX_POINTS * 2);
                }
            }
            let remaining = buf.len();
            drop(buf);
            if remaining == 0 {
                state.clear();
            } else {
                state.on_failure(now);
            }
        }
    }
}

fn run(
    mut conn: Connection,
    rx: Receiver<WriteMsg>,
    storage_error: Arc<Mutex<Option<String>>>,
    data_version: Arc<AtomicU64>,
    pending_trace: Arc<Mutex<PendingTrace>>,
    profile_tx: Sender<Vec<AppMeta>>,
) {
    let mut last_purge = Instant::now();
    // 整个 writer 线程生命周期复用同一个 zstd level-1 Compressor，避免每次落盘分配 ~1 MiB CCtx。
    let mut trace_compressor = trace::new_compressor().ok();
    let mut trace_state = TraceFlushState::new();

    loop {
        let timeout = trace_state.timeout(Instant::now());
        match rx.recv_timeout(timeout) {
            Ok(WriteMsg::Bucket(bucket)) => match apply_bucket_versioned(&mut conn, &bucket) {
                Ok(Some(version)) => {
                    data_version.store(version, Ordering::Release);
                    *storage_error.lock() = None;
                }
                Ok(None) => *storage_error.lock() = None,
                Err(err) => *storage_error.lock() = Some(format!("写入数据库失败：{err}")),
            },
            Ok(WriteMsg::AppsDiscovered(apps)) => {
                match apply_discovered_apps(&mut conn, &apps) {
                    Ok(()) => {
                        *storage_error.lock() = None;
                        let _ = profile_tx.try_send(apps);
                    }
                    Err(err) => {
                        *storage_error.lock() = Some(format!("写入应用元信息失败：{err}"));
                    }
                }
                continue;
            }
            Ok(WriteMsg::Trace(chunk)) => {
                if !chunk.points.is_empty() {
                    let total = {
                        let mut buf = pending_trace.lock();
                        buf.extend_from_slice(&chunk.points)
                    };
                    let now = Instant::now();
                    trace_state.note_points(now, total);
                    if trace_state.due_now(now) {
                        flush_pending_trace(
                            &conn,
                            &mut trace_compressor,
                            &pending_trace,
                            &mut trace_state,
                            &storage_error,
                        );
                    }
                }
                continue;
            }
            Ok(WriteMsg::Clear(ack)) => {
                pending_trace.lock().clear();
                trace_state.clear();
                let res = match clear_conn_versioned(&mut conn) {
                    Ok(version) => {
                        data_version.store(version, Ordering::Release);
                        *storage_error.lock() = None;
                        Ok(())
                    }
                    Err(e) => Err(e.to_string()),
                };
                let _ = ack.send(res);
                continue;
            }
            Ok(WriteMsg::ClearTrace(ack)) => {
                pending_trace.lock().clear();
                trace_state.clear();
                let res = match clear_trace_conn_versioned(&mut conn) {
                    Ok(version) => {
                        data_version.store(version, Ordering::Release);
                        *storage_error.lock() = None;
                        Ok(())
                    }
                    Err(e) => Err(e.to_string()),
                };
                let _ = ack.send(res);
                continue;
            }
            Ok(WriteMsg::Purge) => {
                flush_pending_trace(
                    &conn,
                    &mut trace_compressor,
                    &pending_trace,
                    &mut trace_state,
                    &storage_error,
                );
                let ret = read_meta_u64(&conn, "retention_days")
                    .ok()
                    .flatten()
                    .unwrap_or(30) as u32;
                match purge_all(&conn, ret) {
                    Ok(()) => *storage_error.lock() = None,
                    Err(err) => *storage_error.lock() = Some(format!("清理旧数据失败：{err}")),
                }
                last_purge = Instant::now();
                continue;
            }
            Ok(WriteMsg::Shutdown(ack)) => {
                // channel 是 FIFO：先刷完内存批处理的轨迹点，再截断 WAL 避免数据丢失或残留。
                flush_pending_trace(
                    &conn,
                    &mut trace_compressor,
                    &pending_trace,
                    &mut trace_state,
                    &storage_error,
                );
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                let _ = ack.send(());
                break;
            }
            Err(RecvTimeoutError::Timeout) => {
                if trace_state.due_now(Instant::now()) {
                    flush_pending_trace(
                        &conn,
                        &mut trace_compressor,
                        &pending_trace,
                        &mut trace_state,
                        &storage_error,
                    );
                }
                // 启动清理 + 运行中每小时检查（04:00 的语义由清理窗口覆盖）
                if last_purge.elapsed() >= Duration::from_secs(3600) {
                    let ret = read_meta_u64(&conn, "retention_days")
                        .ok()
                        .flatten()
                        .unwrap_or(30) as u32;
                    match purge_all(&conn, ret) {
                        Ok(()) => *storage_error.lock() = None,
                        Err(err) => *storage_error.lock() = Some(format!("清理旧数据失败：{err}")),
                    }
                    last_purge = Instant::now();
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => {
                flush_pending_trace(
                    &conn,
                    &mut trace_compressor,
                    &pending_trace,
                    &mut trace_state,
                    &storage_error,
                );
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                break;
            }
        }
        // 处理完 Bucket 等消息后若批处理窗口已到，顺带落盘。
        if trace_state.due_now(Instant::now()) {
            flush_pending_trace(
                &conn,
                &mut trace_compressor,
                &pending_trace,
                &mut trace_state,
                &storage_error,
            );
        }
    }
}

/// 删除与数据库同目录下的导入残留备份文件（`data.db.bak-*` / `data.db.pre-import-*`）。
fn remove_residual_backups(conn: &Connection) {
    let db_path: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    if db_path.is_empty() {
        return;
    }
    let Some(dir) = std::path::Path::new(&db_path).parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("data.db.bak-") || name.starts_with("data.db.pre-import-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 只供 writer 自身使用；避免 Db::clear_all 再开写连接。
#[cfg_attr(not(test), allow(dead_code))]
pub fn clear_conn(conn: &mut Connection) -> Result<()> {
    clear_conn_versioned(conn).map(|_| ())
}

fn clear_conn_versioned(conn: &mut Connection) -> Result<u64> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "DELETE FROM bucket;
         DELETE FROM agg_hour;
         DELETE FROM agg_day;
         DELETE FROM key_day;
         DELETE FROM grid_day;
         DELETE FROM move_grid_day;
         DELETE FROM gap_day;
         DELETE FROM agg_mouse_day;
         DELETE FROM pad_bucket;
         DELETE FROM app_registry;
         DELETE FROM app_day;
         DELETE FROM app_session;
         DELETE FROM game_profile_snapshot;",
    )?;
    // 轨迹与其它统计一起清空（用户可在「轨迹」页单独清除，见 clear_trace_conn）。
    trace::clear(&tx)?;
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
    remove_residual_backups(conn);
    Ok(version)
}

/// 只清空轨迹表并回收磁盘/WAL 空间（由 hp-writer 串行执行，避免写锁冲突）。
fn clear_trace_conn_versioned(conn: &mut Connection) -> Result<u64> {
    let tx = conn.transaction()?;
    trace::clear(&tx)?;
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
    Ok(version)
}

/// 落一个桶：事务内写 bucket + 预聚合。
///
/// 同一分钟内正常关闭→重开→再关闭会产生两个不完整桶；这里把新 payload
/// 合并到旧 payload，并把**新 payload 的增量**加到预聚合。旧桶行不能被
/// `INSERT OR REPLACE` 覆盖，否则最近一分钟会“回档”。
#[cfg_attr(not(test), allow(dead_code))]
pub fn apply_bucket(conn: &mut Connection, bucket: &PersistBucket) -> Result<()> {
    apply_bucket_versioned(conn, bucket).map(|_| ())
}

fn apply_bucket_versioned(conn: &mut Connection, bucket: &PersistBucket) -> Result<Option<u64>> {
    if bucket.device == Device::Pad {
        return apply_pad_versioned(conn, bucket);
    }
    let tx = conn.transaction()?;
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT payload FROM bucket WHERE ts=?1 AND granularity=?2 AND device=?3",
            rusqlite::params![bucket.ts, bucket.granularity, bucket.device.as_str()],
            |r| r.get(0),
        )
        .optional()?;

    let (payload, actions) = match existing {
        Some(old_payload) => {
            if is_replay(bucket.device, &old_payload, &bucket.payload)? {
                // 同一个桶被重放（例如退出流程重复投递）：不要合并，也不要再加预聚合。
                return Ok(None);
            }
            let merged = merge_payload(bucket.device, &old_payload, &bucket.payload)?;
            let actions = payload_actions(bucket.device, &merged)?;
            (merged, actions)
        }
        None => (bucket.payload.clone(), bucket.actions),
    };

    tx.execute(
        "INSERT OR REPLACE INTO bucket(ts,granularity,device,actions,payload)
         VALUES(?1,?2,?3,?4,?5)",
        rusqlite::params![
            bucket.ts,
            bucket.granularity,
            bucket.device.as_str(),
            actions,
            payload
        ],
    )?;

    // 预聚合只加新 payload 的增量：旧 payload 的预聚合已经在旧桶落盘时加过。
    match bucket.device {
        Device::Kb => {
            let p: KbPayload = decode(&bucket.payload)?;
            apply_kb(&tx, bucket.ts, &p)?;
            apply_app_rollups(&tx, bucket.ts, bucket.granularity, &p)?;
        }
        Device::Mouse => {
            let p: MousePayload = decode(&bucket.payload)?;
            apply_mouse(&tx, bucket.ts, &p)?;
        }
        Device::Pad => {}
    }
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    Ok(Some(version))
}

fn merge_payload(device: Device, old: &[u8], new: &[u8]) -> Result<Vec<u8>> {
    match device {
        Device::Kb => {
            let mut old: KbPayload = decode(old)?;
            let new: KbPayload = decode(new)?;
            old.merge(&new);
            encode(&old)
        }
        Device::Mouse => {
            let mut old: MousePayload = decode(old)?;
            let new: MousePayload = decode(new)?;
            old.merge(&new);
            encode(&old)
        }
        Device::Pad => {
            let mut old: PadPayload = decode(old)?;
            let new: PadPayload = decode(new)?;
            old.merge(&new);
            encode(&old)
        }
    }
}

fn payload_session(device: Device, blob: &[u8]) -> Result<u64> {
    match device {
        Device::Kb => Ok(decode::<KbPayload>(blob)?.session),
        Device::Mouse => Ok(decode::<MousePayload>(blob)?.session),
        Device::Pad => Ok(decode::<PadPayload>(blob)?.session),
    }
}

fn is_replay(device: Device, old: &[u8], new: &[u8]) -> Result<bool> {
    if old == new {
        return Ok(true);
    }
    let old_session = payload_session(device, old)?;
    let new_session = payload_session(device, new)?;
    Ok(old_session != 0 && old_session == new_session)
}

fn payload_actions(device: Device, blob: &[u8]) -> Result<u64> {
    match device {
        Device::Kb => Ok(decode::<KbPayload>(blob)?.actions()),
        Device::Mouse => Ok(decode::<MousePayload>(blob)?.actions()),
        Device::Pad => Ok(decode::<PadPayload>(blob)?.actions()),
    }
}

/// 手柄桶没有预聚合，直接合并进 pad_bucket；Data 页按自定义范围再聚合。
fn apply_pad_versioned(conn: &mut Connection, bucket: &PersistBucket) -> Result<Option<u64>> {
    let tx = conn.transaction()?;
    let old: Option<Vec<u8>> = tx
        .query_row(
            "SELECT payload FROM pad_bucket WHERE ts=?1 AND granularity=?2 AND device='pad'",
            rusqlite::params![bucket.ts, bucket.granularity],
            |r| r.get(0),
        )
        .optional()?;
    let payload = match old {
        Some(old) => {
            if is_replay(Device::Pad, &old, &bucket.payload)? {
                return Ok(None);
            }
            merge_payload(Device::Pad, &old, &bucket.payload)?
        }
        None => bucket.payload.clone(),
    };
    tx.execute(
        "INSERT OR REPLACE INTO pad_bucket(ts,granularity,device,payload) VALUES(?1,?2,'pad',?3)",
        rusqlite::params![bucket.ts, bucket.granularity, payload],
    )?;
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    Ok(Some(version))
}

fn local_hour_start(ts: i64) -> i64 {
    let dt = Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Local::now);
    dt.date_naive()
        .and_hms_opt(dt.hour(), 0, 0)
        .and_then(|d| {
            let mapped = d.and_local_timezone(Local);
            mapped.earliest().or_else(|| mapped.latest())
        })
        .map(|d| d.timestamp())
        .unwrap_or(ts)
}

fn local_day(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Local::now)
        .format("%Y-%m-%d")
        .to_string()
}

fn apply_kb(tx: &Transaction<'_>, ts: i64, p: &KbPayload) -> Result<()> {
    let day = local_day(ts);
    let hour = local_hour_start(ts);
    let keys = p.keys();
    add_agg(tx, hour, &day, keys, 0, 0.0, p.streak_ms)?;

    for (id, count) in &p.k {
        let first = p.first.get(id).copied().unwrap_or(ts);
        let last = p.last.get(id).copied().unwrap_or(ts);
        let hold_sum = p.hold_sum.get(id).copied().unwrap_or(0);
        let hold_max = p.hold_max.get(id).copied().unwrap_or(0);
        tx.execute(
            "INSERT INTO key_day(day,key_id,count,hold_sum,hold_max,first_ts,last_ts)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(day,key_id) DO UPDATE SET
               count=count+excluded.count,
               hold_sum=hold_sum+excluded.hold_sum,
               hold_max=MAX(hold_max,excluded.hold_max),
               first_ts=MIN(first_ts,excluded.first_ts),
               last_ts=MAX(last_ts,excluded.last_ts)",
            rusqlite::params![
                day,
                id,
                *count as i64,
                hold_sum as i64,
                hold_max as i64,
                first,
                last
            ],
        )?;
    }
    for (bin, count) in p.gap.iter().enumerate() {
        if *count == 0 {
            continue;
        }
        tx.execute(
            "INSERT INTO gap_day(day,bin,count) VALUES(?1,?2,?3)
             ON CONFLICT(day,bin) DO UPDATE SET count=count+excluded.count",
            rusqlite::params![day, bin as i64, *count as i64],
        )?;
    }
    Ok(())
}

fn app_key(name: &str) -> String {
    name.to_lowercase()
}

fn touch_app_registry(conn: &Connection, key: &str, ts: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO app_registry(app_key,exe_name,exe_path,display_name,category,first_seen_ts,last_seen_ts)
         VALUES(?1,?2,'','','unknown',?3,?3)
         ON CONFLICT(app_key) DO UPDATE SET
           exe_name=excluded.exe_name,
           last_seen_ts=MAX(last_seen_ts,excluded.last_seen_ts)",
        rusqlite::params![key, key, ts],
    )?;
    Ok(())
}

/// 接收 helper 新发现的应用元信息；只更新路径字段，不覆盖已有的首次发现时间。
fn apply_discovered_apps(conn: &mut Connection, apps: &[AppMeta]) -> Result<()> {
    let now = Local::now().timestamp();
    let tx = conn.transaction()?;
    for meta in apps {
        let key = app_key(&meta.exe_name);
        if key.is_empty() {
            continue;
        }
        tx.execute(
            "INSERT INTO app_registry(app_key,exe_name,exe_path,display_name,category,first_seen_ts,last_seen_ts)
             VALUES(?1,?2,?3,'','unknown',?4,?4)
             ON CONFLICT(app_key) DO UPDATE SET
               exe_name=excluded.exe_name,
               exe_path=CASE WHEN excluded.exe_path<>'' THEN excluded.exe_path ELSE app_registry.exe_path END,
               last_seen_ts=MAX(last_seen_ts,excluded.last_seen_ts)",
            rusqlite::params![key, meta.exe_name, meta.exe_path, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// 更新 app_day 与 app_session；`p.apps` 是本次增量 payload，重放桶不会到这里。
fn apply_app_rollups(conn: &Connection, ts: i64, granularity: u32, p: &KbPayload) -> Result<()> {
    if p.apps.is_empty() {
        return Ok(());
    }
    let day = local_day(ts);
    let max_span = u64::from(granularity.max(1));
    for (raw_name, usage) in &p.apps {
        let key = app_key(raw_name);
        if key.is_empty() {
            continue;
        }
        touch_app_registry(conn, &key, ts)?;
        let active_profile_id: Option<i64> = conn
            .query_row(
                "SELECT active_profile_id FROM app_registry WHERE app_key=?1",
                rusqlite::params![key],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten();

        // buttons_json 保存分项累计；先读旧值累加，再整体写回，避免依赖 SQLite JSON 扩展。
        let existing_buttons: Option<String> = conn
            .query_row(
                "SELECT buttons_json FROM app_day WHERE day=?1 AND app_key=?2",
                rusqlite::params![day, key],
                |r| r.get(0),
            )
            .optional()?;
        let mut buttons: [u64; 5] = existing_buttons
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or([0; 5]);
        for (i, count) in usage.buttons.iter().enumerate() {
            buttons[i] = buttons[i].saturating_add(*count);
        }
        let buttons_json = serde_json::to_string(&buttons)?;

        // 老数据只有 wheel 总数：把无法拆分的余量并入 wheel_up 以保住总数。
        let legacy = usage
            .wheel
            .saturating_sub(usage.wheel_up.saturating_add(usage.wheel_down));
        let wheel_up = usage.wheel_up.saturating_add(legacy);
        let pad_total: u64 = usage.pad_buttons.values().map(|v| *v as u64).sum();
        conn.execute(
            "INSERT INTO app_day(day,app_key,ms,keys,clicks,wheel_up,wheel_down,move_px,peak_speed,buttons_json,pad_total)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(day,app_key) DO UPDATE SET
               ms=ms+excluded.ms,
               keys=keys+excluded.keys,
               clicks=clicks+excluded.clicks,
               wheel_up=wheel_up+excluded.wheel_up,
               wheel_down=wheel_down+excluded.wheel_down,
               move_px=move_px+excluded.move_px,
               peak_speed=MAX(peak_speed,excluded.peak_speed),
               buttons_json=excluded.buttons_json,
               pad_total=pad_total+excluded.pad_total",
            rusqlite::params![
                day,
                key,
                usage.ms as i64,
                usage.keys as i64,
                usage.clicks as i64,
                wheel_up as i64,
                usage.wheel_down as i64,
                usage.px,
                usage.peak_speed,
                buttons_json,
                pad_total as i64,
            ],
        )?;

        // 连续活跃 <=300s 延续当前会话；>300s 新建。
        let span = usage.ms.saturating_add(999) / 1000;
        let span = span.clamp(1, max_span) as i64;
        let end_ts = ts.saturating_add(span);
        let last: Option<(i64, i64)> = conn
            .query_row(
                "SELECT id,end_ts FROM app_session WHERE app_key=?1
                 ORDER BY start_ts DESC, id DESC LIMIT 1",
                rusqlite::params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((id, last_end)) = last
            && ts.saturating_sub(last_end) <= 300
        {
            conn.execute(
                "UPDATE app_session SET
                   end_ts=MAX(end_ts,?1),
                   active_ms=active_ms+?2,
                   keys=keys+?3,
                   clicks=clicks+?4,
                   move_px=move_px+?5,
                   peak_speed=MAX(peak_speed,?6),
                   profile_id=?7
                 WHERE id=?8",
                rusqlite::params![
                    end_ts,
                    usage.ms as i64,
                    usage.keys as i64,
                    usage.clicks as i64,
                    usage.px,
                    usage.peak_speed,
                    active_profile_id,
                    id,
                ],
            )?;
        } else {
            conn.execute(
                "INSERT INTO app_session(app_key,start_ts,end_ts,active_ms,keys,clicks,move_px,peak_speed,profile_id)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
                rusqlite::params![
                    key,
                    ts,
                    end_ts,
                    usage.ms as i64,
                    usage.keys as i64,
                    usage.clicks as i64,
                    usage.px,
                    usage.peak_speed,
                    active_profile_id,
                ],
            )?;
        }
    }
    Ok(())
}

/// 首次升级到 v3 时，从已有 KB 桶重建 app_day/app_session；事务内完成且只执行一次。
pub fn ensure_app_rollups(conn: &mut Connection) -> Result<()> {
    if read_meta_u64(conn, "app_rollups_v3")?.unwrap_or(0) >= 1 {
        return Ok(());
    }
    let rows: Vec<(i64, u32, Vec<u8>)> = {
        let mut stmt = conn.prepare(
            "SELECT ts,granularity,payload FROM bucket WHERE device='kb'
             ORDER BY ts ASC, granularity ASC",
        )?;
        let mapped = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let tx = conn.transaction()?;
    tx.execute_batch("DELETE FROM app_day; DELETE FROM app_session;")?;
    for (ts, granularity, blob) in rows {
        let p: KbPayload = decode(&blob)?;
        apply_app_rollups(&tx, ts, granularity, &p)?;
    }
    set_meta(&tx, "app_rollups_v3", "1")?;
    tx.commit()?;
    Ok(())
}

fn apply_mouse(tx: &Transaction<'_>, ts: i64, p: &MousePayload) -> Result<()> {
    let day = local_day(ts);
    let hour = local_hour_start(ts);
    add_agg(tx, hour, &day, 0, p.clicks(), p.px, 0)?;
    tx.execute(
        "INSERT INTO agg_mouse_day(day,left,right,middle,side1,side2,wheel_up,wheel_down,peak_speed)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)
         ON CONFLICT(day) DO UPDATE SET
           left=left+excluded.left, right=right+excluded.right,
           middle=middle+excluded.middle, side1=side1+excluded.side1, side2=side2+excluded.side2,
           wheel_up=wheel_up+excluded.wheel_up, wheel_down=wheel_down+excluded.wheel_down,
           peak_speed=MAX(peak_speed,excluded.peak_speed)",
        rusqlite::params![
            day,
            p.cl[0] as i64,
            p.cl[1] as i64,
            p.cl[2] as i64,
            p.cl[3] as i64,
            p.cl[4] as i64,
            p.wh[0] as i64,
            p.wh[1] as i64,
            p.vmax
        ],
    )?;
    for (key, count) in &p.grid {
        let Some((x, y)) = key.split_once(',') else {
            continue;
        };
        let (Ok(x), Ok(y)) = (x.parse::<i64>(), y.parse::<i64>()) else {
            continue;
        };
        tx.execute(
            "INSERT INTO grid_day(day,x,y,count) VALUES(?1,?2,?3,?4)
             ON CONFLICT(day,x,y) DO UPDATE SET count=count+excluded.count",
            rusqlite::params![day, x, y, *count as i64],
        )?;
    }
    for (key, count) in &p.mgrid {
        let Some((x, y)) = key.split_once(',') else {
            continue;
        };
        let (Ok(x), Ok(y)) = (x.parse::<i64>(), y.parse::<i64>()) else {
            continue;
        };
        tx.execute(
            "INSERT INTO move_grid_day(day,x,y,count) VALUES(?1,?2,?3,?4)
             ON CONFLICT(day,x,y) DO UPDATE SET count=count+excluded.count",
            rusqlite::params![day, x, y, *count as i64],
        )?;
    }
    Ok(())
}

fn add_agg(
    tx: &Transaction<'_>,
    hour: i64,
    day: &str,
    keys: u64,
    clicks: u64,
    move_px: f64,
    streak_ms: u64,
) -> Result<()> {
    let actions = keys + clicks;
    tx.execute(
        "INSERT INTO agg_hour(ts,actions,keys,clicks,move_px,streak_ms)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(ts) DO UPDATE SET
           actions=actions+excluded.actions,
           keys=keys+excluded.keys,
           clicks=clicks+excluded.clicks,
           move_px=move_px+excluded.move_px,
           streak_ms=MAX(streak_ms,excluded.streak_ms)",
        rusqlite::params![
            hour,
            actions as i64,
            keys as i64,
            clicks as i64,
            move_px,
            streak_ms as i64
        ],
    )?;
    tx.execute(
        "INSERT INTO agg_day(day,actions,keys,clicks,move_px,streak_ms)
         VALUES(?1,?2,?3,?4,?5,?6)
         ON CONFLICT(day) DO UPDATE SET
           actions=actions+excluded.actions,
           keys=keys+excluded.keys,
           clicks=clicks+excluded.clicks,
           move_px=move_px+excluded.move_px,
           streak_ms=MAX(streak_ms,excluded.streak_ms)",
        rusqlite::params![
            day,
            actions as i64,
            keys as i64,
            clicks as i64,
            move_px,
            streak_ms as i64
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::payload::{KbPayload, MousePayload, encode, px_to_cm};
    use crate::storage::schema;
    use crate::storage::set_meta;
    use handpulse_capture_core::TracePoint;

    fn test_conn() -> Connection {
        let mut c = Connection::open_in_memory().unwrap();
        schema::migrate(&mut c).unwrap();
        c
    }

    #[test]
    fn bucket_and_preaggregates_single_write() {
        let mut c = test_conn();
        let now = Local::now().timestamp();
        let mut p = KbPayload::default();
        p.k.insert(30, 3);
        p.hold_sum.insert(30, 300);
        p.hold_max.insert(30, 150);
        p.first.insert(30, now);
        p.last.insert(30, now);
        p.chord = 2;
        let b = PersistBucket::new(
            now - now.rem_euclid(60),
            60,
            Device::Kb,
            p.actions(),
            encode(&p).unwrap(),
        );
        apply_bucket(&mut c, &b).unwrap();

        let day = local_day(now);
        let (actions, keys, clicks): (i64, i64, i64) = c
            .query_row(
                "SELECT actions,keys,clicks FROM agg_day WHERE day=?1",
                [&day],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((actions, keys, clicks), (3, 3, 0));
        let cnt: i64 = c
            .query_row(
                "SELECT count FROM key_day WHERE day=?1 AND key_id=30",
                [&day],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cnt, 3);
    }

    #[test]
    fn duplicate_bucket_does_not_double_preaggregates() {
        let mut c = test_conn();
        let now = Local::now().timestamp();
        let mut p = KbPayload::default();
        p.k.insert(30, 5);
        let b = PersistBucket::new(
            now - now.rem_euclid(60),
            60,
            Device::Kb,
            p.actions(),
            encode(&p).unwrap(),
        );
        apply_bucket(&mut c, &b).unwrap();
        apply_bucket(&mut c, &b).unwrap();
        let day = local_day(now);
        let actions: i64 = c
            .query_row("SELECT actions FROM agg_day WHERE day=?1", [&day], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(actions, 5);
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    fn app_bucket(ts: i64, app: &str, usage: handpulse_capture_core::AppUsage) -> PersistBucket {
        let mut kb = KbPayload {
            v: 2,
            ..Default::default()
        };
        kb.apps.insert(app.to_string(), usage);
        PersistBucket::new(ts, 60, Device::Kb, 1, encode(&kb).unwrap())
    }

    #[test]
    fn app_rollups_accumulate_day_and_split_sessions_after_idle_gap() {
        let mut c = test_conn();
        let ts = 1_700_000_000i64;
        let mut first = handpulse_capture_core::AppUsage {
            ms: 60_000,
            keys: 10,
            clicks: 3,
            wheel: 2,
            wheel_up: 1,
            wheel_down: 1,
            px: 100.0,
            peak_speed: 500.0,
            buttons: [1, 2, 0, 0, 0],
            ..Default::default()
        };
        first.pad_buttons.insert(0, 3);
        let b1 = app_bucket(ts, "Code.exe", first.clone());
        apply_bucket(&mut c, &b1).unwrap();
        // 重放同一桶不得重复累计 app_day / app_session。
        apply_bucket(&mut c, &b1).unwrap();
        let day = local_day(ts);
        let (ms, keys, buttons, pad): (i64, i64, String, i64) = c
            .query_row(
                "SELECT ms,keys,buttons_json,pad_total FROM app_day WHERE day=?1 AND app_key='code.exe'",
                [&day],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((ms, keys, pad), (60_000, 10, 3));
        assert_eq!(
            serde_json::from_str::<[u64; 5]>(&buttons).unwrap(),
            [1, 2, 0, 0, 0]
        );

        let second = handpulse_capture_core::AppUsage {
            ms: 10_000,
            keys: 2,
            clicks: 1,
            wheel: 2,
            wheel_up: 2,
            px: 40.0,
            peak_speed: 800.0,
            buttons: [1, 1, 0, 0, 0],
            ..Default::default()
        };
        apply_bucket(&mut c, &app_bucket(ts + 60, "Code.exe", second)).unwrap();
        let active: i64 = c
            .query_row(
                "SELECT SUM(active_ms) FROM app_session WHERE app_key='code.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(active, 70_000);
        let sessions: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM app_session WHERE app_key='code.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sessions, 1, "48 秒内应延续同一会话");

        let third = handpulse_capture_core::AppUsage {
            ms: 5_000,
            keys: 1,
            ..Default::default()
        };
        apply_bucket(&mut c, &app_bucket(ts + 460, "Code.exe", third)).unwrap();
        let sessions: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM app_session WHERE app_key='code.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sessions, 2, "空闲超过 300 秒应新建会话");
        let (ms, keys, clicks, up, down, peak, buttons): (i64, i64, i64, i64, i64, f64, String) = c
            .query_row(
                "SELECT SUM(ms),SUM(keys),SUM(clicks),SUM(wheel_up),SUM(wheel_down),MAX(peak_speed),MAX(buttons_json)
                 FROM app_day WHERE app_key='code.exe'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!((ms, keys, clicks, up, down), (75_000, 13, 4, 3, 1));
        assert_eq!(peak, 800.0);
        assert_eq!(
            serde_json::from_str::<[u64; 5]>(&buttons).unwrap(),
            [2, 3, 0, 0, 0]
        );
    }

    #[test]
    fn backfill_rebuilds_app_rollups_once_from_existing_buckets() {
        let mut c = test_conn();
        let ts = 1_700_000_000i64;
        let usage = handpulse_capture_core::AppUsage {
            ms: 12_000,
            keys: 4,
            clicks: 2,
            wheel: 1,
            wheel_up: 1,
            px: 80.0,
            peak_speed: 320.0,
            buttons: [1, 1, 0, 0, 0],
            ..Default::default()
        };
        let b = app_bucket(ts, "legacy.exe", usage);
        c.execute(
            "INSERT INTO bucket(ts,granularity,device,actions,payload) VALUES(?1,60,'kb',?2,?3)",
            rusqlite::params![b.ts, b.actions as i64, b.payload],
        )
        .unwrap();
        c.execute_batch(
            "DELETE FROM app_day; DELETE FROM app_session; DELETE FROM app_registry;
             DELETE FROM meta WHERE key='app_rollups_v3';",
        )
        .unwrap();

        ensure_app_rollups(&mut c).unwrap();
        assert_eq!(read_meta_u64(&c, "app_rollups_v3").unwrap(), Some(1));
        let (ms, keys): (i64, i64) = c
            .query_row(
                "SELECT ms,keys FROM app_day WHERE app_key='legacy.exe'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((ms, keys), (12_000, 4));
        let path: String = c
            .query_row(
                "SELECT exe_path FROM app_registry WHERE app_key='legacy.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(path, "");
        // 标记已写入，重复调用不再扫描/累加。
        ensure_app_rollups(&mut c).unwrap();
        let ms2: i64 = c
            .query_row("SELECT SUM(ms) FROM app_day", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ms2, 12_000);
    }

    #[test]
    fn discovered_apps_update_registry_path_without_losing_first_seen() {
        let mut c = test_conn();
        let app = handpulse_capture_core::AppMeta {
            app_id: 1,
            exe_name: "code.exe".into(),
            exe_path: r"C:\Apps\Code.exe".into(),
        };
        apply_discovered_apps(&mut c, std::slice::from_ref(&app)).unwrap();
        let (path, name): (String, String) = c
            .query_row(
                "SELECT exe_path,exe_name FROM app_registry WHERE app_key='code.exe'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(path, r"C:\Apps\Code.exe");
        assert_eq!(name, "code.exe");
        let mut moved = app;
        moved.exe_path = r"D:\New\Code.exe".into();
        apply_discovered_apps(&mut c, &[moved]).unwrap();
        let (path2, first, last): (String, i64, i64) = c
            .query_row(
                "SELECT exe_path,first_seen_ts,last_seen_ts FROM app_registry WHERE app_key='code.exe'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(path2, r"D:\New\Code.exe");
        assert!(last >= first);
    }

    #[test]
    fn mouse_payload_writes_grid_and_move() {
        let mut c = test_conn();
        let now = Local::now().timestamp();
        let mut p = MousePayload::default();
        p.cl = [2, 1, 0, 0, 0];
        p.wh = [3, 1];
        p.px = 960.0;
        p.cm = px_to_cm(p.px);
        p.grid.insert("16,9".into(), 2);
        let b = PersistBucket::new(
            now - now.rem_euclid(60),
            60,
            Device::Mouse,
            p.actions(),
            encode(&p).unwrap(),
        );
        apply_bucket(&mut c, &b).unwrap();
        let day = local_day(now);
        let (actions, clicks, move_px): (i64, i64, f64) = c
            .query_row(
                "SELECT actions,clicks,move_px FROM agg_day WHERE day=?1",
                [&day],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((actions, clicks), (3, 3));
        assert!((move_px - 960.0).abs() < 1e-6);
        let cnt: i64 = c
            .query_row(
                "SELECT count FROM grid_day WHERE day=?1 AND x=16 AND y=9",
                [&day],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cnt, 2);
    }

    #[test]
    fn bad_payload_does_not_write() {
        let mut c = test_conn();
        let b = PersistBucket::new(0, 60, Device::Kb, 1, vec![1, 2, 3]);
        assert!(apply_bucket(&mut c, &b).is_err());
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn clear_empties_tables_and_keeps_meta() {
        let mut c = test_conn();
        set_meta(&c, "bucket_seconds", "10").unwrap();
        c.execute(
            "INSERT INTO bucket(ts,granularity,device,actions,payload) VALUES(1,60,'kb',1,x'00')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO trace_chunk(start_ts,end_ts,points) VALUES(1,2,x'00')",
            [],
        )
        .unwrap();
        clear_conn(&mut c).unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get(0))
            .unwrap();
        let traces: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        let keys: i64 = c
            .query_row("SELECT COUNT(*) FROM key_def", [], |r| r.get(0))
            .unwrap();
        let meta: String = c
            .query_row(
                "SELECT value FROM meta WHERE key='bucket_seconds'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((n, traces, keys, meta.as_str()), (0, 0, 104, "10"));
    }

    #[test]
    fn purge_all_removes_old_traces_too() {
        let c = test_conn();
        // retention_days=7：轨迹时间戳是 epoch 毫秒，30 天前的块被删，现在的保留。
        let now_ms = Local::now().timestamp_millis();
        let old_ms = now_ms - 30 * 24 * 3600 * 1000;
        for chunk in [
            handpulse_capture_core::TraceChunk {
                start_ts: old_ms,
                points: vec![handpulse_capture_core::TracePoint {
                    ts: old_ms,
                    x: 1,
                    y: 2,
                }],
            },
            handpulse_capture_core::TraceChunk {
                start_ts: now_ms,
                points: vec![handpulse_capture_core::TracePoint {
                    ts: now_ms,
                    x: 3,
                    y: 4,
                }],
            },
        ] {
            trace::insert_chunk(&c, &chunk).unwrap();
        }
        purge_all(&c, 7).unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn flush_failure_backs_off_instead_of_busy_loop() {
        // 没有 trace_chunk 表的连接：写入必然失败。
        let c = Connection::open_in_memory().unwrap();
        let pending = Arc::new(Mutex::new(PendingTrace::new()));
        pending.lock().extend_from_slice(&[
            TracePoint {
                ts: 1000,
                x: 1,
                y: 2,
            },
            TracePoint {
                ts: 1010,
                x: 3,
                y: 4,
            },
        ]);
        let storage_error = Arc::new(Mutex::new(None));
        let mut compressor = None;
        let mut state = TraceFlushState::new();
        flush_pending_trace(&c, &mut compressor, &pending, &mut state, &storage_error);
        assert!(storage_error.lock().is_some(), "失败必须记录 storage_error");
        assert_eq!(pending.lock().len(), 2, "失败且未超上限时保留待重试点");
        let now = Instant::now();
        let first_due = state.due.expect("失败后必须安排下一次重试时间");
        assert!(
            first_due >= now + Duration::from_millis(800),
            "失败后至少退避 ~1s，不能在下一轮 100ms 立即重试"
        );
        assert!(!state.due_now(now), "退避期内不应到期");
        assert!(state.due_now(first_due), "到期后允许重试");

        // 连续失败：指数退避（下一次 2s）。
        state.on_failure(first_due);
        let second_due = state.due.unwrap();
        let second_wait = second_due.saturating_duration_since(first_due);
        assert!(
            second_wait >= Duration::from_millis(1900)
                && second_wait <= Duration::from_millis(2100),
            "第二次失败退避应翻倍到 2s，实际 {second_wait:?}"
        );
        assert_eq!(state.retry_delay, Duration::from_secs(4));
        assert!(!state.due_now(first_due + Duration::from_millis(500)));
    }

    #[test]
    fn pending_trace_drain_respects_generation_after_clear() {
        let mut pending = PendingTrace::new();
        pending.extend_from_slice(&[TracePoint {
            ts: 1000,
            x: 1,
            y: 1,
        }]);
        let snapshot = pending.snapshot();
        // 清库/清空后 generation 推进，再到达新点。
        pending.clear();
        pending.extend_from_slice(&[TracePoint {
            ts: 2000,
            x: 9,
            y: 9,
        }]);
        assert!(
            !pending.drain_snapshot_prefix(snapshot.generation, snapshot.points.len()),
            "generation 变化后不得按旧快照数量删除新点"
        );
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.points_snapshot()[0].ts, 2000);

        // 同 generation：只删快照对应的前缀，保留快照之后新追加的点。
        let mut pending = PendingTrace::new();
        pending.extend_from_slice(&[TracePoint {
            ts: 3000,
            x: 1,
            y: 1,
        }]);
        let snapshot = pending.snapshot();
        pending.extend_from_slice(&[TracePoint {
            ts: 3010,
            x: 2,
            y: 2,
        }]);
        assert!(pending.drain_snapshot_prefix(snapshot.generation, snapshot.points.len()));
        assert_eq!(pending.points_snapshot()[0].ts, 3010);
    }

    #[test]
    fn flush_merges_batches_with_same_start_ts() {
        let c = test_conn();
        let pending = Arc::new(Mutex::new(PendingTrace::new()));
        let storage_error = Arc::new(Mutex::new(None));
        let mut compressor = trace::new_compressor().ok();
        let mut state = TraceFlushState::new();

        // 两批首点同为 ts=1000（单调时间戳钳制/同毫秒可能发生）。
        pending.lock().extend_from_slice(&[
            TracePoint {
                ts: 1000,
                x: 1,
                y: 1,
            },
            TracePoint {
                ts: 1010,
                x: 2,
                y: 2,
            },
        ]);
        flush_pending_trace(&c, &mut compressor, &pending, &mut state, &storage_error);
        pending.lock().extend_from_slice(&[
            TracePoint {
                ts: 1000,
                x: 5,
                y: 5,
            },
            TracePoint {
                ts: 1020,
                x: 6,
                y: 6,
            },
        ]);
        flush_pending_trace(&c, &mut compressor, &pending, &mut state, &storage_error);
        assert!(storage_error.lock().is_none());
        assert!(pending.lock().is_empty());

        let rows: i64 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1, "同一 start_ts 应合并为一行而不是覆盖");
        let ts_list: Vec<i64> = {
            let view = trace::query_range(&c, 0, 2000, None, None).unwrap();
            view.points.iter().map(|p| p.ts).collect()
        };
        assert_eq!(ts_list, vec![1000, 1000, 1010, 1020]);
    }

    #[test]
    fn writer_batches_traces_and_syncs_data_version() {
        let dir = std::env::temp_dir().join(format!(
            "handpulse-writer-batch-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db = crate::storage::Db::open(dir.join("test.db")).unwrap();
        let initial_ver = db.cached_data_version();
        assert_eq!(initial_ver, db.data_version().unwrap());

        // set_settings 必须同步更新原子 data_version
        db.set_settings(30, 30).unwrap();
        assert_eq!(db.cached_data_version(), initial_ver + 1);
        assert_eq!(db.cached_data_version(), db.data_version().unwrap());

        let storage_error = Arc::new(Mutex::new(None));
        let pending = Arc::new(Mutex::new(PendingTrace::new()));
        let (tx, handle) = spawn(
            db.path().to_path_buf(),
            storage_error.clone(),
            db.data_version_handle(),
            pending.clone(),
        );

        let now_ms = Local::now().timestamp_millis();
        tx.send(WriteMsg::Trace(TraceChunk {
            start_ts: now_ms,
            points: vec![
                TracePoint {
                    ts: now_ms,
                    x: 10,
                    y: 20,
                },
                TracePoint {
                    ts: now_ms + 10,
                    x: 20,
                    y: 30,
                },
            ],
        }))
        .unwrap();
        tx.send(WriteMsg::Trace(TraceChunk {
            start_ts: now_ms + 20,
            points: vec![TracePoint {
                ts: now_ms + 20,
                x: 30,
                y: 40,
            }],
        }))
        .unwrap();

        // Shutdown 会把两批内存轨迹合并为 1 行刷盘，再做 WAL checkpoint
        let (ack_tx, ack_rx) = crossbeam_channel::bounded(1);
        tx.send(WriteMsg::Shutdown(ack_tx)).unwrap();
        ack_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();

        assert!(pending.lock().is_empty());
        let (rows, pts_len): (i64, usize) = db
            .with_read_conn(|conn| {
                let rows: i64 =
                    conn.query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))?;
                let view = trace::query_range(conn, now_ms - 10, now_ms + 100, None, None)?;
                Ok((rows, view.points.len()))
            })
            .unwrap();
        assert_eq!(rows, 1, "两小块应合并为 1 次 SQLite 写入");
        assert_eq!(pts_len, 3);

        // 再启动一次验证 ClearTrace 清空内存 pending + 推进原子 data_version
        let (tx, handle) = spawn(
            db.path().to_path_buf(),
            storage_error,
            db.data_version_handle(),
            pending.clone(),
        );
        tx.send(WriteMsg::Trace(TraceChunk {
            start_ts: now_ms + 50,
            points: vec![TracePoint {
                ts: now_ms + 50,
                x: 50,
                y: 60,
            }],
        }))
        .unwrap();
        let (clear_tx, clear_rx) = crossbeam_channel::bounded(1);
        tx.send(WriteMsg::ClearTrace(clear_tx)).unwrap();
        clear_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();

        assert!(pending.lock().is_empty());
        assert_eq!(db.cached_data_version(), initial_ver + 2);
        assert_eq!(db.cached_data_version(), db.data_version().unwrap());

        let (ack_tx, ack_rx) = crossbeam_channel::bounded(1);
        tx.send(WriteMsg::Shutdown(ack_tx)).unwrap();
        ack_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        handle.join().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }
}
