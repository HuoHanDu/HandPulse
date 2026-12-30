//! schema 迁移与 key_def 种子。

use anyhow::{Context, Result, anyhow};
use rusqlite::Connection;

use super::set_meta;

/// 4 = Phase 2 游戏键位配置快照与应用绑定。
pub const SCHEMA_VERSION: u32 = 4;

const MIGRATION_V1: &str = r#"
CREATE TABLE bucket (
  ts INTEGER NOT NULL,
  granularity INTEGER NOT NULL,
  device TEXT NOT NULL CHECK(device IN ('kb','mouse')),
  actions INTEGER NOT NULL,
  payload BLOB NOT NULL,
  PRIMARY KEY (ts, granularity, device)
);
CREATE INDEX idx_bucket_device_ts ON bucket(device, ts);

CREATE TABLE key_def (
  layout TEXT, key_id INTEGER, label TEXT,
  row INTEGER, col INTEGER, w REAL,
  PRIMARY KEY (layout, key_id)
);

CREATE TABLE pad_bucket (
  ts INTEGER, granularity INTEGER, device TEXT, payload BLOB,
  PRIMARY KEY (ts, granularity, device)
);

CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE agg_hour (
  ts INTEGER PRIMARY KEY,
  actions INTEGER NOT NULL,
  keys INTEGER NOT NULL,
  clicks INTEGER NOT NULL,
  move_px REAL NOT NULL,
  streak_ms INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE agg_day (
  day TEXT PRIMARY KEY,
  actions INTEGER NOT NULL,
  keys INTEGER NOT NULL,
  clicks INTEGER NOT NULL,
  move_px REAL NOT NULL,
  streak_ms INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE key_day (
  day TEXT NOT NULL,
  key_id INTEGER NOT NULL,
  count INTEGER NOT NULL,
  hold_sum INTEGER NOT NULL,
  hold_max INTEGER NOT NULL,
  first_ts INTEGER NOT NULL,
  last_ts INTEGER NOT NULL,
  PRIMARY KEY (day, key_id)
);

CREATE TABLE grid_day (
  day TEXT NOT NULL,
  x INTEGER NOT NULL,
  y INTEGER NOT NULL,
  count INTEGER NOT NULL,
  PRIMARY KEY (day, x, y)
);

CREATE TABLE IF NOT EXISTS move_grid_day (
  day TEXT NOT NULL,
  x INTEGER NOT NULL,
  y INTEGER NOT NULL,
  count INTEGER NOT NULL,
  PRIMARY KEY (day, x, y)
);

CREATE TABLE gap_day (
  day TEXT NOT NULL,
  bin INTEGER NOT NULL,
  count INTEGER NOT NULL,
  PRIMARY KEY (day, bin)
);

-- 鼠标分项日聚合（避免 30 天查询解 4 万+ payload）
CREATE TABLE IF NOT EXISTS agg_mouse_day (
  day TEXT PRIMARY KEY,
  left INTEGER NOT NULL,
  right INTEGER NOT NULL,
  middle INTEGER NOT NULL,
  side1 INTEGER NOT NULL,
  side2 INTEGER NOT NULL,
  wheel_up INTEGER NOT NULL,
  wheel_down INTEGER NOT NULL,
  peak_speed REAL NOT NULL
);
"#;

/// v2：鼠标轨迹块。`points` 是 zstd(delta-varint v2 或历史 postcard)，
/// `start_ts` 作为 `INTEGER PRIMARY KEY` 已自带 rowid B-tree 范围索引；`end_ts` 索引用于范围查询与保留期清理。
const MIGRATION_V2: &str = r#"
CREATE TABLE IF NOT EXISTS trace_chunk (
  start_ts INTEGER PRIMARY KEY,
  end_ts   INTEGER NOT NULL,
  points   BLOB NOT NULL
);
DROP INDEX IF EXISTS idx_trace_chunk_ts;
CREATE INDEX IF NOT EXISTS idx_trace_chunk_end_ts ON trace_chunk(end_ts);
"#;

/// v3：应用路径元信息、应用级日预聚合（避免 7d/30d 全表解压）与连续活跃会话。
const MIGRATION_V3: &str = r#"
CREATE TABLE IF NOT EXISTS app_registry (
  app_key TEXT PRIMARY KEY,
  exe_name TEXT NOT NULL,
  exe_path TEXT NOT NULL DEFAULT '',
  display_name TEXT NOT NULL DEFAULT '',
  category TEXT NOT NULL DEFAULT 'unknown',
  first_seen_ts INTEGER NOT NULL,
  last_seen_ts INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS app_day (
  day TEXT NOT NULL,
  app_key TEXT NOT NULL,
  ms INTEGER NOT NULL,
  keys INTEGER NOT NULL,
  clicks INTEGER NOT NULL,
  wheel_up INTEGER NOT NULL,
  wheel_down INTEGER NOT NULL,
  move_px REAL NOT NULL,
  peak_speed REAL NOT NULL,
  buttons_json TEXT NOT NULL,
  pad_total INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (day, app_key)
);
CREATE INDEX IF NOT EXISTS idx_app_day_app ON app_day(app_key, day);

CREATE TABLE IF NOT EXISTS app_session (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  app_key TEXT NOT NULL,
  start_ts INTEGER NOT NULL,
  end_ts INTEGER NOT NULL,
  active_ms INTEGER NOT NULL,
  keys INTEGER NOT NULL,
  clicks INTEGER NOT NULL,
  move_px REAL NOT NULL,
  peak_speed REAL NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_app_session_app_ts ON app_session(app_key, start_ts);
"#;

/// v4：游戏键位配置快照；app_registry/app_session 的关联列通过幂等 ensure_column 补齐。
const MIGRATION_V4: &str = r#"
CREATE TABLE IF NOT EXISTS game_profile_snapshot (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  app_key TEXT NOT NULL,
  game_id TEXT NOT NULL,
  display_name TEXT NOT NULL,
  genre TEXT NOT NULL DEFAULT 'other',
  source_type TEXT NOT NULL,
  instance_label TEXT NOT NULL DEFAULT '',
  config_hash TEXT NOT NULL,
  config_path TEXT NOT NULL DEFAULT '',
  file_mtime_ts INTEGER,
  bindings_json TEXT NOT NULL,
  warnings_json TEXT NOT NULL DEFAULT '[]',
  captured_at INTEGER NOT NULL,
  UNIQUE(app_key, config_hash, source_type, instance_label)
);
CREATE INDEX IF NOT EXISTS idx_game_profile_app ON game_profile_snapshot(app_key, captured_at DESC);
"#;

/// 老库补表（幂等）：v1 早期版本缺 `agg_mouse_day` / `move_grid_day`。
const MIGRATION_REPAIR: &str = r#"
CREATE TABLE IF NOT EXISTS agg_mouse_day (
  day TEXT PRIMARY KEY,
  left INTEGER NOT NULL, right INTEGER NOT NULL, middle INTEGER NOT NULL,
  side1 INTEGER NOT NULL, side2 INTEGER NOT NULL,
  wheel_up INTEGER NOT NULL, wheel_down INTEGER NOT NULL,
  peak_speed REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS move_grid_day (
  day TEXT NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL,
  count INTEGER NOT NULL, PRIMARY KEY(day,x,y)
);
"#;

#[derive(serde::Deserialize)]
struct KeySeed {
    id: u16,
    label: String,
}

pub fn migrate(conn: &mut Connection) -> Result<()> {
    let v: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v > SCHEMA_VERSION {
        return Err(anyhow!(
            "数据库 schema 版本 {v} 高于当前程序支持的 {SCHEMA_VERSION}，请升级 HandPulse"
        ));
    }
    // 0 → 1 建全表；1 / 2 只做幂等补齐。所有路径都落在同一个事务里，重复执行无副作用，
    // 现有表与数据都不动（只 CREATE IF NOT EXISTS）。
    let tx = conn.transaction()?;
    if v == 0 {
        tx.execute_batch(MIGRATION_V1)?;
    }
    tx.execute_batch(MIGRATION_REPAIR)?;
    tx.execute_batch(MIGRATION_V2)?;
    tx.execute_batch(MIGRATION_V3)?;
    tx.execute_batch(MIGRATION_V4)?;
    ensure_column(&tx, "app_registry", "game_id", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "app_registry", "active_profile_id", "INTEGER")?;
    ensure_column(&tx, "app_session", "profile_id", "INTEGER")?;
    seed_key_def(&tx)?;
    seed_meta(&tx)?;
    // 老库的 meta.schema_version 是 1，跟随实际版本更新（read_settings 用 user_version，
    // 这里只是保持 meta 自描述一致）。
    set_meta(&tx, "schema_version", &SCHEMA_VERSION.to_string())?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}

fn seed_key_def(conn: &Connection) -> Result<()> {
    let keys: Vec<KeySeed> = serde_json::from_str(include_str!("../../keymap/qwerty-104.json"))
        .context("解析 keymap/qwerty-104.json 失败")?;
    let mut stmt = conn.prepare(
        "INSERT OR IGNORE INTO key_def(layout,key_id,label,row,col,w) VALUES('qwerty-104',?1,?2,?3,?4,?5)",
    )?;
    for k in keys {
        stmt.execute(rusqlite::params![k.id, k.label, 0, 0, 1.0])?;
    }
    Ok(())
}

fn seed_meta(conn: &Connection) -> Result<()> {
    for (k, v) in [
        ("schema_version", SCHEMA_VERSION.to_string()),
        ("retention_days", "30".to_string()),
        ("bucket_seconds", "60".to_string()),
        ("data_version", "1".to_string()),
        ("game_scan_dirs", "[]".to_string()),
    ] {
        conn.execute(
            "INSERT OR IGNORE INTO meta(key,value) VALUES(?1,?2)",
            [k, &v],
        )?;
    }
    Ok(())
}

/// 幂等补列：旧库升级/重复执行不报 duplicate column。
fn ensure_column(conn: &Connection, table: &str, column: &str, decl: &str) -> Result<()> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !names.iter().any(|n| n.eq_ignore_ascii_case(column)) {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        Connection::open_in_memory().unwrap()
    }

    fn user_version(c: &Connection) -> u32 {
        c.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap()
    }

    fn has_table(c: &Connection, name: &str) -> bool {
        c.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [name],
            |r| r.get::<_, u32>(0),
        )
        .unwrap()
            > 0
    }

    fn has_index(c: &Connection, name: &str) -> bool {
        c.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name=?1",
            [name],
            |r| r.get::<_, u32>(0),
        )
        .unwrap()
            > 0
    }

    fn meta_value(c: &Connection, key: &str) -> String {
        c.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0))
            .unwrap()
    }

    fn has_column(c: &Connection, table: &str, column: &str) -> bool {
        let mut stmt = c.prepare(&format!("PRAGMA table_info({table})")).unwrap();
        let rows = stmt.query_map([], |r| r.get::<_, String>(1)).unwrap();
        rows.filter_map(Result::ok)
            .any(|name| name.eq_ignore_ascii_case(column))
    }

    #[test]
    fn migrate_empty_v0_and_reopen() {
        let mut c = mem();
        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), SCHEMA_VERSION);
        assert_eq!(user_version(&c), 4);
        let keys: u32 = c
            .query_row("SELECT COUNT(*) FROM key_def", [], |r| r.get(0))
            .unwrap();
        assert_eq!(keys, 104);
        let pad: u32 = c
            .query_row("SELECT COUNT(*) FROM pad_bucket", [], |r| r.get(0))
            .unwrap();
        assert_eq!(pad, 0);
        // v2 的轨迹表与索引（start_ts 是 INTEGER PRIMARY KEY，不再建冗余 idx_trace_chunk_ts）
        assert!(has_table(&c, "trace_chunk"));
        assert!(!has_index(&c, "idx_trace_chunk_ts"));
        assert!(has_index(&c, "idx_trace_chunk_end_ts"));
        assert!(has_table(&c, "app_registry"));
        assert!(has_table(&c, "app_day"));
        assert!(has_table(&c, "app_session"));
        assert!(has_index(&c, "idx_app_day_app"));
        assert!(has_index(&c, "idx_app_session_app_ts"));
        assert!(has_table(&c, "game_profile_snapshot"));
        assert!(has_index(&c, "idx_game_profile_app"));
        assert!(has_column(&c, "app_registry", "game_id"));
        assert!(has_column(&c, "app_registry", "active_profile_id"));
        assert!(has_column(&c, "app_session", "profile_id"));
        assert_eq!(meta_value(&c, "schema_version"), "4");
        // 再次迁移 no-op
        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        assert!(has_table(&c, "trace_chunk"));
        assert!(has_table(&c, "app_day"));
    }

    #[test]
    fn migrate_v1_to_v2_keeps_data_and_is_idempotent() {
        // 手工搭一个 0.9.29 的 v1 库：v1 结构 + 种子 + 一条现有数据。
        let mut c = mem();
        c.execute_batch(MIGRATION_V1).unwrap();
        seed_key_def(&c).unwrap();
        seed_meta(&c).unwrap();
        c.execute_batch(
            "INSERT INTO meta(key,value) VALUES('schema_version','1')
               ON CONFLICT(key) DO UPDATE SET value='1';
             INSERT INTO bucket(ts,granularity,device,actions,payload)
               VALUES(123,60,'kb',7,x'00');",
        )
        .unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        assert!(!has_table(&c, "trace_chunk"));

        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        assert!(has_table(&c, "trace_chunk"));
        assert!(has_table(&c, "app_registry"));
        assert!(has_table(&c, "app_day"));
        assert!(has_table(&c, "app_session"));
        assert!(!has_index(&c, "idx_trace_chunk_ts"));
        assert!(has_index(&c, "idx_trace_chunk_end_ts"));
        assert_eq!(meta_value(&c, "schema_version"), "4");
        // 现有数据不丢
        let (actions, payload): (i64, Vec<u8>) = c
            .query_row("SELECT actions,payload FROM bucket WHERE ts=123", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((actions, payload), (7, vec![0]));
        let keys: u32 = c
            .query_row("SELECT COUNT(*) FROM key_def", [], |r| r.get(0))
            .unwrap();
        assert_eq!(keys, 104);
        // 写进 v1 库升级后的 trace_chunk 可用
        c.execute(
            "INSERT INTO trace_chunk(start_ts,end_ts,points) VALUES(1,2,x'00')",
            [],
        )
        .unwrap();

        // 重复迁移幂等：版本、数据、轨迹行都不变
        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        let trace_rows: u32 = c
            .query_row("SELECT COUNT(*) FROM trace_chunk", [], |r| r.get(0))
            .unwrap();
        assert_eq!(trace_rows, 1);
    }

    #[test]
    fn migrate_repairs_v1_missing_aux_tables() {
        // 更早的 v1 库可能缺 agg_mouse_day / move_grid_day：迁移时补齐且不动数据。
        let mut c = mem();
        c.execute_batch(MIGRATION_V1).unwrap();
        seed_key_def(&c).unwrap();
        seed_meta(&c).unwrap();
        c.execute_batch("DROP TABLE agg_mouse_day; DROP TABLE move_grid_day;")
            .unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        migrate(&mut c).unwrap();
        assert!(has_table(&c, "agg_mouse_day"));
        assert!(has_table(&c, "move_grid_day"));
        assert_eq!(user_version(&c), 4);
    }

    #[test]
    fn migrate_v2_to_v3_keeps_history_and_is_idempotent() {
        let mut c = mem();
        c.execute_batch(MIGRATION_V1).unwrap();
        c.execute_batch(MIGRATION_REPAIR).unwrap();
        c.execute_batch(MIGRATION_V2).unwrap();
        seed_key_def(&c).unwrap();
        seed_meta(&c).unwrap();
        set_meta(&c, "schema_version", "2").unwrap();
        c.execute_batch(
            "INSERT INTO bucket(ts,granularity,device,actions,payload)
               VALUES(456,60,'kb',9,x'0102');
             INSERT INTO trace_chunk(start_ts,end_ts,points) VALUES(10,20,x'03');",
        )
        .unwrap();
        c.pragma_update(None, "user_version", 2).unwrap();
        assert!(!has_table(&c, "app_day"));

        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        assert_eq!(meta_value(&c, "schema_version"), "4");
        assert!(has_table(&c, "app_registry"));
        assert!(has_table(&c, "app_day"));
        assert!(has_table(&c, "app_session"));
        let bucket: (i64, Vec<u8>) = c
            .query_row("SELECT actions,payload FROM bucket WHERE ts=456", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        let trace: Vec<u8> = c
            .query_row(
                "SELECT points FROM trace_chunk WHERE start_ts=10",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bucket, (9, vec![1, 2]));
        assert_eq!(trace, vec![3]);

        migrate(&mut c).unwrap();
        let count: u32 = c
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn migrate_v3_to_v4_adds_profile_schema_and_columns_idempotently() {
        let mut c = mem();
        c.execute_batch(MIGRATION_V1).unwrap();
        c.execute_batch(MIGRATION_REPAIR).unwrap();
        c.execute_batch(MIGRATION_V2).unwrap();
        c.execute_batch(MIGRATION_V3).unwrap();
        seed_key_def(&c).unwrap();
        seed_meta(&c).unwrap();
        set_meta(&c, "schema_version", "3").unwrap();
        c.execute_batch(
            "INSERT INTO app_registry(app_key,exe_name,exe_path,first_seen_ts,last_seen_ts)
               VALUES('game.exe','game.exe','C:\\Games\\game.exe',100,100);
             INSERT INTO app_session(app_key,start_ts,end_ts,active_ms,keys,clicks,move_px,peak_speed)
               VALUES('game.exe',100,120,1000,2,1,10.0,100.0);",
        )
        .unwrap();
        c.pragma_update(None, "user_version", 3).unwrap();
        assert!(!has_table(&c, "game_profile_snapshot"));
        assert!(!has_column(&c, "app_registry", "game_id"));

        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        assert_eq!(meta_value(&c, "schema_version"), "4");
        assert!(has_table(&c, "game_profile_snapshot"));
        assert!(has_index(&c, "idx_game_profile_app"));
        assert!(has_column(&c, "app_registry", "game_id"));
        assert!(has_column(&c, "app_registry", "active_profile_id"));
        assert!(has_column(&c, "app_session", "profile_id"));
        assert_eq!(meta_value(&c, "game_scan_dirs"), "[]");
        let reg_path: String = c
            .query_row(
                "SELECT exe_path FROM app_registry WHERE app_key='game.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reg_path, r"C:\Games\game.exe");
        let session_ms: i64 = c
            .query_row(
                "SELECT active_ms FROM app_session WHERE app_key='game.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(session_ms, 1000);

        // 重复迁移不因 ALTER TABLE 已补列而报错，数据不动。
        migrate(&mut c).unwrap();
        assert_eq!(user_version(&c), 4);
        let rows: i64 = c
            .query_row("SELECT COUNT(*) FROM app_session", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn migrate_rejects_newer_version() {
        let mut c = mem();
        c.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
        let err = migrate(&mut c).unwrap_err().to_string();
        assert!(err.contains("高于当前程序支持"));
    }

    #[test]
    fn migrate_drops_redundant_trace_start_ts_index() {
        let mut c = mem();
        migrate(&mut c).unwrap();
        // 模拟老库存在冗余的 idx_trace_chunk_ts 索引
        c.execute_batch("CREATE INDEX idx_trace_chunk_ts ON trace_chunk(start_ts);")
            .unwrap();
        assert!(has_index(&c, "idx_trace_chunk_ts"));
        migrate(&mut c).unwrap();
        assert!(!has_index(&c, "idx_trace_chunk_ts"));
        assert!(has_index(&c, "idx_trace_chunk_end_ts"));
    }

    #[test]
    fn meta_defaults() {
        let mut c = mem();
        migrate(&mut c).unwrap();
        assert_eq!(meta_value(&c, "retention_days"), "30");
        assert_eq!(meta_value(&c, "bucket_seconds"), "60");
    }
}
