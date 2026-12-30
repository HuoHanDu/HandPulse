//! SQLite 存储层：schema 迁移、桶 payload、写入线程。

pub mod game_profile;
pub mod payload;
pub mod query;
pub mod schema;
pub mod trace;
pub mod writer;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension};

use handpulse_capture_core::TracePoint;

/// 未落盘轨迹点缓冲（writer 与命令/查询线程共享）。
///
/// `generation` 在每次清空时递增：writer 先快照再落库，成功后只允许删除
/// **同一 generation 的快照前缀**，避免清库/清空后误删快照之后新到的点。
#[derive(Default)]
pub struct PendingTrace {
    buf: VecDeque<TracePoint>,
    generation: u64,
}

/// writer 落盘用的快照：点列表 + 生成号。
pub struct PendingTraceSnapshot {
    pub generation: u64,
    pub points: Vec<TracePoint>,
}

impl PendingTrace {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// 清空并推进 generation（命令线程 / 清库 / 暂停时调用）。
    pub fn clear(&mut self) {
        self.buf.clear();
        self.generation = self.generation.wrapping_add(1);
    }

    /// 追加一批轨迹点，返回追加后的总点数。
    pub fn extend_from_slice(&mut self, points: &[TracePoint]) -> usize {
        self.buf.extend(points.iter().copied());
        self.buf.len()
    }

    /// 快照当前全部点（按到达顺序）。
    pub fn snapshot(&self) -> PendingTraceSnapshot {
        PendingTraceSnapshot {
            generation: self.generation,
            points: self.buf.iter().copied().collect(),
        }
    }

    /// 查询用点列表快照。
    pub fn points_snapshot(&self) -> Vec<TracePoint> {
        self.buf.iter().copied().collect()
    }

    /// 仅当 generation 未变时删除快照对应的前缀；返回是否删除成功。
    ///
    /// 若期间发生过 clear（generation 变化），说明快照已失效，不能按数量误删新点。
    pub fn drain_snapshot_prefix(&mut self, generation: u64, count: usize) -> bool {
        if generation != self.generation {
            return false;
        }
        let n = count.min(self.buf.len());
        self.buf.drain(..n);
        true
    }

    /// 丢弃最旧的点，把缓冲压回 `max_len` 以内（写库持续失败时的内存保护）。
    pub fn trim_to(&mut self, max_len: usize) {
        let excess = self.buf.len().saturating_sub(max_len);
        if excess > 0 {
            self.buf.drain(..excess);
        }
    }
}

/// 采集/查询共享的数据库句柄。
///
/// - `data_version` 原子缓存与 `meta.data_version` 同步，热点轮询零 SQLite 文件打开；
/// - `read_conn` 复用的只读连接供 `with_read_conn` 复用 prepared statement 缓存。
#[derive(Clone)]
pub struct Db {
    path: PathBuf,
    data_version: Arc<AtomicU64>,
    read_conn: Arc<Mutex<Option<Connection>>>,
    /// 轨迹长查询专用只读连接：与 `read_conn` 分离，避免解码大量 chunk 时阻塞设置读取。
    trace_conn: Arc<Mutex<Option<Connection>>>,
}

impl Db {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建数据库目录失败: {}", parent.display()))?;
        }
        let db = Self {
            path,
            data_version: Arc::new(AtomicU64::new(1)),
            read_conn: Arc::new(Mutex::new(None)),
            trace_conn: Arc::new(Mutex::new(None)),
        };
        let mut conn = db.open_write()?;
        schema::migrate(&mut conn)?;
        writer::ensure_app_rollups(&mut conn)?;
        let version = read_meta_u64(&conn, "data_version")?.unwrap_or(1);
        db.data_version.store(version, Ordering::Release);
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 供 `hp-writer` 共享的 `data_version` 原子句柄，落盘成功后同步推进。
    pub fn data_version_handle(&self) -> Arc<AtomicU64> {
        self.data_version.clone()
    }

    /// 由解析/手动覆写等非 writer 线程更新内存 data_version 缓存。
    pub fn store_data_version(&self, version: u64) {
        self.data_version.store(version, Ordering::Release);
    }

    /// 内存原子读取当前 `data_version`（~1ns，零 SQLite 连接/文件句柄开销）。
    pub fn cached_data_version(&self) -> u64 {
        self.data_version.load(Ordering::Acquire)
    }

    pub fn open_write(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)
            .with_context(|| format!("打开数据库失败: {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "secure_delete", "ON")?;
        Ok(conn)
    }

    /// 查询连接：普通连接 + query_only，避免和 writer 抢写锁。
    pub fn open_read(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path)
            .with_context(|| format!("打开数据库失败: {}", self.path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "query_only", "ON")?;
        Ok(conn)
    }

    /// 复用单个只读连接执行高频查询，避免每次查询重新 open 文件句柄并让 `prepare_cached` 命中缓存。
    pub fn with_read_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.read_conn.lock();
        if guard.is_none() {
            *guard = Some(self.open_read()?);
        }
        let conn = guard.as_ref().expect("read_conn initialized");
        f(conn)
    }

    /// 轨迹查询专用只读连接（独立于 `with_read_conn` 的连接与锁）。
    pub fn with_trace_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.trace_conn.lock();
        if guard.is_none() {
            *guard = Some(self.open_read()?);
        }
        let conn = guard.as_ref().expect("trace_conn initialized");
        f(conn)
    }

    pub fn get_settings(&self) -> Result<Settings> {
        self.with_read_conn(read_settings)
    }

    pub fn set_settings(&self, bucket_seconds: u32, retention_days: u32) -> Result<Settings> {
        if !matches!(bucket_seconds, 10 | 30 | 60) {
            return Err(anyhow!("桶粒度只支持 10 / 30 / 60 秒"));
        }
        if !matches!(retention_days, 7 | 30 | 90) {
            return Err(anyhow!("保留期只支持 7 / 30 / 90 天"));
        }
        let conn = self.open_write()?;
        let tx = conn.unchecked_transaction()?;
        set_meta(&tx, "bucket_seconds", &bucket_seconds.to_string())?;
        set_meta(&tx, "retention_days", &retention_days.to_string())?;
        let next = bump_data_version(&tx)?;
        tx.commit()?;
        self.data_version.store(next, Ordering::Release);
        read_settings(&conn)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn data_version(&self) -> Result<u64> {
        self.with_read_conn(|conn| Ok(read_meta_u64(conn, "data_version")?.unwrap_or(1)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub bucket_seconds: u32,
    pub retention_days: u32,
    pub db_path: String,
    pub schema_version: u32,
    pub data_version: u64,
}

pub fn read_settings(conn: &Connection) -> Result<Settings> {
    // open_read 的 path 在调用方拼接；这里用 PRAGMA database_list 取 main 路径
    let db_path: String = conn
        .query_row(
            "SELECT file FROM pragma_database_list WHERE name='main'",
            [],
            |r| r.get(0),
        )
        .unwrap_or_default();
    Ok(Settings {
        bucket_seconds: read_meta_u64(conn, "bucket_seconds")?.unwrap_or(60) as u32,
        retention_days: read_meta_u64(conn, "retention_days")?.unwrap_or(30) as u32,
        db_path,
        schema_version: user_version(conn)?,
        data_version: read_meta_u64(conn, "data_version")?.unwrap_or(1),
    })
}

pub fn read_meta_u64(conn: &Connection, key: &str) -> Result<Option<u64>> {
    let v: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
        .optional()?;
    Ok(v.and_then(|s| s.parse().ok()))
}

pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [key, value],
    )?;
    Ok(())
}

pub fn bump_data_version(conn: &Connection) -> Result<u64> {
    let next = read_meta_u64(conn, "data_version")?.unwrap_or(0) + 1;
    set_meta(conn, "data_version", &next.to_string())?;
    Ok(next)
}

pub fn user_version(conn: &Connection) -> Result<u32> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))?)
}

/// 保留期 cutoff（epoch 秒）：`purge_tx` 与轨迹清理共用同一口径。
pub fn retention_cutoff_ts(retention_days: u32) -> i64 {
    let days = retention_days.max(1) as i64;
    let now = chrono::Local::now();
    (now - chrono::Duration::days(days)).timestamp()
}

pub fn purge_tx(conn: &Connection, retention_days: u32) -> Result<()> {
    let days = retention_days.max(1) as i64;
    let now = chrono::Local::now();
    let cutoff_ts = retention_cutoff_ts(retention_days);
    let cutoff_day = (now.date_naive() - chrono::Duration::days(days))
        .format("%Y-%m-%d")
        .to_string();
    conn.execute("DELETE FROM bucket WHERE ts < ?1", [cutoff_ts])?;
    conn.execute("DELETE FROM pad_bucket WHERE ts < ?1", [cutoff_ts])?;
    conn.execute("DELETE FROM agg_hour WHERE ts < ?1", [cutoff_ts])?;
    conn.execute("DELETE FROM agg_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM key_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM grid_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM move_grid_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM gap_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM agg_mouse_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM app_day WHERE day < ?1", [&cutoff_day])?;
    conn.execute("DELETE FROM app_session WHERE end_ts < ?1", [cutoff_ts])?;
    conn.execute(
        "DELETE FROM app_registry WHERE last_seen_ts < ?1
           AND NOT EXISTS (SELECT 1 FROM app_day d WHERE d.app_key=app_registry.app_key)",
        [cutoff_ts],
    )?;
    conn.execute(
        "DELETE FROM game_profile_snapshot
           WHERE app_key NOT IN (SELECT app_key FROM app_registry)",
        [],
    )?;
    Ok(())
}
