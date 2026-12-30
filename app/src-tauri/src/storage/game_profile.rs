//! Phase 2：游戏键位配置快照的持久化与绑定信息读取。
//!
//! 这里不读取任何游戏配置文件；解析与磁盘扫描由 `handpulse-game-profile` 完成。

use anyhow::{Result, anyhow};
use chrono::Local;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use handpulse_capture_core::AppMeta;
use handpulse_game_profile::{ActionBinding, GameProfile, ProfileSource, match_game};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{Db, bump_data_version, set_meta};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GameProfileSnapshot {
    pub id: i64,
    pub app_key: String,
    pub game_id: String,
    pub display_name: String,
    pub genre: String,
    pub source_type: String,
    pub instance_label: String,
    pub config_hash: String,
    pub config_path: String,
    pub file_mtime_ts: Option<i64>,
    pub bindings: Vec<ActionBinding>,
    pub warnings: Vec<String>,
    pub captured_at: i64,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameProfileCandidate {
    pub instance_label: String,
    pub game_id: String,
    pub display_name: String,
    pub genre: String,
    pub source_type: String,
    pub config_path: String,
    pub config_hash: String,
    pub file_mtime_ts: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppGameProfileView {
    pub app_key: String,
    pub profile: Option<GameProfileSnapshot>,
    pub candidates: Vec<GameProfileCandidate>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameListItem {
    pub app_key: String,
    pub exe_name: String,
    pub display_name: String,
    pub game_id: String,
    pub genre: String,
    pub source_type: String,
    pub warning_count: usize,
}

#[derive(Clone, Debug, Default)]
pub struct AppRegistryInfo {
    pub app_key: String,
    pub exe_name: String,
    pub exe_path: String,
    pub game_id: String,
    pub active_profile_id: Option<i64>,
}

pub fn now_ts() -> i64 {
    Local::now().timestamp()
}

pub fn source_parts(source: &ProfileSource) -> (&'static str, Option<String>) {
    match source {
        ProfileSource::AutoParsed => ("auto_parsed", None),
        ProfileSource::Preset => ("preset", None),
        ProfileSource::ManualOverride => ("manual_override", None),
        ProfileSource::Unparsed { reason } => ("unparsed", Some(reason.clone())),
    }
}

fn normalize_warnings(profile: &GameProfile, source_type: &str) -> Vec<String> {
    let mut warnings = profile.warnings.clone();
    if source_type == "unparsed"
        && let Some(reason) = source_parts(&profile.source).1
        && !warnings.iter().any(|w| w == &reason)
    {
        warnings.insert(0, reason);
    }
    warnings
}

/// 二次脱敏 config_path：隐藏本机用户目录前缀和可能残留的 userdata / Valorant 账号目录。
fn sanitize_config_path(raw: &str) -> String {
    let mut path = raw.replace('/', "\\");
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let home = home.to_string_lossy().replace('/', "\\");
        let home = home.trim_end_matches('\\');
        if !home.is_empty()
            && path.len() >= home.len()
            && path[..home.len()].eq_ignore_ascii_case(home)
        {
            path = format!("%USERPROFILE%{}", &path[home.len()..]);
        }
    }
    let mut parts: Vec<&str> = path.split('\\').collect();
    let mut i = 0;
    while i < parts.len() {
        if parts[i].eq_ignore_ascii_case("userdata") && i + 1 < parts.len() {
            if !parts[i + 1].eq_ignore_ascii_case("<redacted>") {
                parts[i + 1] = "<redacted>";
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    let mut i = 0;
    while i + 2 < parts.len() {
        if parts[i].eq_ignore_ascii_case("Saved")
            && parts[i + 1].eq_ignore_ascii_case("Config")
            && parts[i + 2].eq_ignore_ascii_case("WindowsClient")
        {
            // 已经是标准布局（无账号目录），保持原样。
            i += 3;
            continue;
        }
        if parts[i].eq_ignore_ascii_case("Saved")
            && parts[i + 1].eq_ignore_ascii_case("Config")
            && !parts[i + 2].eq_ignore_ascii_case("<redacted>")
        {
            parts[i + 2] = "<redacted>";
            i += 3;
            continue;
        }
        i += 1;
    }
    parts.join("\\")
}

fn config_path(profile: &GameProfile) -> String {
    sanitize_config_path(&profile.config_paths.first().cloned().unwrap_or_default())
}

fn snapshot_from_profile(
    id: i64,
    app_key: &str,
    instance_label: &str,
    captured_at: i64,
    profile: &GameProfile,
) -> GameProfileSnapshot {
    let (source_type, _) = source_parts(&profile.source);
    GameProfileSnapshot {
        id,
        app_key: app_key.to_string(),
        game_id: profile.game_id.clone(),
        display_name: profile.display_name.clone(),
        genre: profile.genre.clone(),
        source_type: source_type.to_string(),
        instance_label: instance_label.to_string(),
        config_hash: profile.config_hash.clone(),
        config_path: config_path(profile),
        file_mtime_ts: profile.file_mtime_ts,
        bindings: profile.bindings.clone(),
        warnings: normalize_warnings(profile, source_type),
        captured_at,
    }
}

/// 写入（或复用相同 hash 的）键位快照并设为 app 当前 active profile；返回快照与 data_version。
pub fn upsert_profile_snapshot(
    conn: &mut Connection,
    app_key: &str,
    instance_label: &str,
    profile: &GameProfile,
    captured_at: i64,
) -> Result<(GameProfileSnapshot, u64)> {
    let (source_type, _) = source_parts(&profile.source);
    let warnings = normalize_warnings(profile, source_type);
    let bindings_json = serde_json::to_string(&profile.bindings)?;
    let warnings_json = serde_json::to_string(&warnings)?;
    let path = config_path(profile);
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO game_profile_snapshot(
           app_key,game_id,display_name,genre,source_type,instance_label,config_hash,
           config_path,file_mtime_ts,bindings_json,warnings_json,captured_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
         ON CONFLICT(app_key,config_hash,source_type,instance_label) DO UPDATE SET
           game_id=excluded.game_id,
           display_name=excluded.display_name,
           genre=excluded.genre,
           config_path=excluded.config_path,
           file_mtime_ts=excluded.file_mtime_ts,
           bindings_json=excluded.bindings_json,
           warnings_json=excluded.warnings_json,
           captured_at=excluded.captured_at",
        rusqlite::params![
            app_key,
            profile.game_id,
            profile.display_name,
            profile.genre,
            source_type,
            instance_label,
            profile.config_hash,
            path,
            profile.file_mtime_ts,
            bindings_json,
            warnings_json,
            captured_at,
        ],
    )?;
    let (id, actual_captured): (i64, i64) = tx.query_row(
        "SELECT id,captured_at FROM game_profile_snapshot
         WHERE app_key=?1 AND config_hash=?2 AND source_type=?3 AND instance_label=?4",
        rusqlite::params![app_key, profile.config_hash, source_type, instance_label],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    tx.execute(
        "UPDATE app_registry SET game_id=?1, active_profile_id=?2 WHERE app_key=?3",
        rusqlite::params![profile.game_id, id, app_key],
    )?;
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    Ok((
        snapshot_from_profile(id, app_key, instance_label, actual_captured, profile),
        version,
    ))
}

pub fn load_snapshot_by_id(conn: &Connection, id: i64) -> Result<Option<GameProfileSnapshot>> {
    let row = conn
        .query_row(
            "SELECT id,app_key,game_id,display_name,genre,source_type,instance_label,
                    config_hash,config_path,file_mtime_ts,bindings_json,warnings_json,captured_at
             FROM game_profile_snapshot WHERE id=?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, i64>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        app_key,
        game_id,
        display_name,
        genre,
        source_type,
        instance_label,
        config_hash,
        config_path,
        file_mtime_ts,
        bindings_json,
        warnings_json,
        captured_at,
    )) = row
    else {
        return Ok(None);
    };
    let mut warnings: Vec<String> = serde_json::from_str(&warnings_json).unwrap_or_default();
    let bindings: Vec<ActionBinding> = match serde_json::from_str(&bindings_json) {
        Ok(v) => v,
        Err(err) => {
            warnings.insert(0, format!("键位快照损坏，已降级为空配置：{err}"));
            Vec::new()
        }
    };
    Ok(Some(GameProfileSnapshot {
        id,
        app_key,
        game_id,
        display_name,
        genre,
        source_type,
        instance_label,
        config_hash,
        config_path,
        file_mtime_ts,
        bindings,
        warnings,
        captured_at,
    }))
}

pub fn load_app_registry_info(conn: &Connection, app_key: &str) -> Result<Option<AppRegistryInfo>> {
    let info = conn
        .query_row(
            "SELECT app_key,exe_name,exe_path,game_id,active_profile_id
             FROM app_registry WHERE app_key=?1",
            [app_key],
            |r| {
                Ok(AppRegistryInfo {
                    app_key: r.get(0)?,
                    exe_name: r.get(1)?,
                    exe_path: r.get(2)?,
                    game_id: r.get(3)?,
                    active_profile_id: r.get(4)?,
                })
            },
        )
        .optional()?;
    Ok(info)
}

pub fn get_app_registry_info(db: &Db, app_key: &str) -> Result<Option<AppRegistryInfo>> {
    db.with_read_conn(|conn| load_app_registry_info(conn, app_key))
}

pub fn load_active_snapshot(db: &Db, app_key: &str) -> Result<Option<GameProfileSnapshot>> {
    db.with_read_conn(|conn| {
        let Some(info) = load_app_registry_info(conn, app_key)? else {
            return Ok(None);
        };
        let Some(id) = info.active_profile_id else {
            return Ok(None);
        };
        load_snapshot_by_id(conn, id)
    })
}

pub fn read_game_scan_dirs(conn: &Connection) -> Result<Vec<String>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key='game_scan_dirs'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default())
}

pub fn get_game_scan_dirs(db: &Db) -> Result<Vec<String>> {
    db.with_read_conn(read_game_scan_dirs)
}

pub fn normalize_scan_dirs(dirs: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for dir in dirs {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn set_game_scan_dirs(db: &Db, dirs: &[String]) -> Result<Vec<String>> {
    let normalized = normalize_scan_dirs(dirs);
    let json = serde_json::to_string(&normalized)?;
    let conn = db.open_write()?;
    set_meta(&conn, "game_scan_dirs", &json)?;
    Ok(normalized)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// 保存用户手动覆写（不写回游戏文件），并生成 manual_override 快照。
pub fn save_manual_snapshot(
    db: &Db,
    app_key: &str,
    display_name: &str,
    genre: &str,
    bindings: &[ActionBinding],
) -> Result<GameProfileSnapshot> {
    if bindings.len() > 512 {
        return Err(anyhow!("键位数量过多（最多 512 个动作）"));
    }
    let display_name = display_name.trim();
    let display_name = if display_name.is_empty() {
        app_key.to_string()
    } else {
        display_name.to_string()
    };
    let genre = match genre {
        "fps" | "moba" | "sandbox" | "casual" | "other" => genre,
        _ => "other",
    };
    let bindings_json = serde_json::to_string(bindings)?;
    let config_hash = format!("manual-{}", sha256_hex(bindings_json.as_bytes()));
    let now = now_ts();
    let mut conn = db.open_write()?;
    let tx = conn.transaction()?;
    let info = load_app_registry_info(&tx, app_key)?
        .ok_or_else(|| anyhow!("未找到应用 {app_key} 的注册信息"))?;
    let active = match info.active_profile_id {
        Some(id) => load_snapshot_by_id(&tx, id)?,
        None => None,
    };
    let game_id = if info.game_id.is_empty() {
        active
            .as_ref()
            .map(|s| s.game_id.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "manual".to_string())
    } else {
        info.game_id.clone()
    };
    let instance_label = active
        .as_ref()
        .map(|s| s.instance_label.clone())
        .unwrap_or_default();
    let config_path = active
        .as_ref()
        .map(|s| s.config_path.clone())
        .unwrap_or_default();
    tx.execute(
        "INSERT INTO game_profile_snapshot(
           app_key,game_id,display_name,genre,source_type,instance_label,config_hash,
           config_path,file_mtime_ts,bindings_json,warnings_json,captured_at)
         VALUES(?1,?2,?3,?4,'manual_override',?5,?6,?7,NULL,?8,'[]',?9)
         ON CONFLICT(app_key,config_hash,source_type,instance_label) DO UPDATE SET
           game_id=excluded.game_id,
           display_name=excluded.display_name,
           genre=excluded.genre,
           config_path=excluded.config_path,
           file_mtime_ts=NULL,
           bindings_json=excluded.bindings_json,
           warnings_json='[]',
           captured_at=excluded.captured_at",
        rusqlite::params![
            app_key,
            game_id,
            display_name,
            genre,
            instance_label,
            config_hash,
            config_path,
            bindings_json,
            now,
        ],
    )?;
    let id: i64 = tx.query_row(
        "SELECT id FROM game_profile_snapshot
         WHERE app_key=?1 AND config_hash=?2 AND source_type='manual_override' AND instance_label=?3",
        rusqlite::params![app_key, config_hash, instance_label],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE app_registry SET game_id=?1, active_profile_id=?2 WHERE app_key=?3",
        rusqlite::params![game_id, id, app_key],
    )?;
    let version = bump_data_version(&tx)?;
    tx.commit()?;
    db.store_data_version(version);
    Ok(GameProfileSnapshot {
        id,
        app_key: app_key.to_string(),
        game_id,
        display_name,
        genre: genre.to_string(),
        source_type: "manual_override".to_string(),
        instance_label,
        config_hash,
        config_path,
        file_mtime_ts: None,
        bindings: bindings.to_vec(),
        warnings: Vec::new(),
        captured_at: now,
    })
}

pub fn candidate_from_resolved(
    resolved: &handpulse_game_profile::scanner::ResolvedProfile,
) -> GameProfileCandidate {
    let (source_type, _) = source_parts(&resolved.profile.source);
    GameProfileCandidate {
        instance_label: resolved.instance_label.clone(),
        game_id: resolved.profile.game_id.clone(),
        display_name: resolved.profile.display_name.clone(),
        genre: resolved.profile.genre.clone(),
        source_type: source_type.to_string(),
        config_path: config_path(&resolved.profile),
        config_hash: resolved.profile.config_hash.clone(),
        file_mtime_ts: resolved.profile.file_mtime_ts,
        warnings: normalize_warnings(&resolved.profile, source_type),
    }
}

/// 列出当前已关联的游戏应用（用于 AppsPage 独立游戏列表）。
///
/// 已保存有效快照的游戏优先；其余安装配置按 exe_name 匹配到已发现的 app_registry 条目后补充。
pub fn list_game_items(db: &Db, dirs: &[PathBuf]) -> Result<Vec<GameListItem>> {
    const KNOWN_GAMES: &str = "'apex_legends','league_of_legends','minecraft','cs2','valorant'";
    let conn = db.open_read()?;
    let mut out: Vec<GameListItem> = Vec::new();
    {
        let sql = format!(
            "SELECT r.app_key, r.exe_name, s.display_name, s.game_id, s.genre, s.source_type, s.warnings_json
             FROM app_registry r
             JOIN game_profile_snapshot s ON s.id = r.active_profile_id
             WHERE s.game_id IN ({KNOWN_GAMES})
             ORDER BY s.display_name COLLATE NOCASE, s.instance_label"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |r| {
            let warnings_json: String = r.get(6)?;
            let warning_count = serde_json::from_str::<Vec<String>>(&warnings_json)
                .map(|v| v.len())
                .unwrap_or(0);
            Ok(GameListItem {
                app_key: r.get(0)?,
                exe_name: r.get(1)?,
                display_name: r.get(2)?,
                game_id: r.get(3)?,
                genre: r.get(4)?,
                source_type: r.get(5)?,
                warning_count,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }

    let registry: Vec<(String, String)> = {
        let mut stmt = conn.prepare("SELECT app_key, exe_name FROM app_registry")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for resolved in handpulse_game_profile::scan_installed_games(dirs) {
        let Some((app_key, exe_name)) = registry.iter().find(|(_, exe)| {
            match_game(exe).is_some_and(|m| m.game_id == resolved.profile.game_id)
        }) else {
            continue;
        };
        if out.iter().any(|item| item.app_key == *app_key) {
            continue;
        }
        let (source_type, _) = source_parts(&resolved.profile.source);
        out.push(GameListItem {
            app_key: app_key.clone(),
            exe_name: exe_name.clone(),
            display_name: resolved.profile.display_name.clone(),
            game_id: resolved.profile.game_id.clone(),
            genre: resolved.profile.genre.clone(),
            source_type: source_type.to_string(),
            warning_count: resolved.profile.warnings.len(),
        });
    }
    let mut seen_games: Vec<String> = Vec::new();
    out.retain(|item| {
        if seen_games
            .iter()
            .any(|id| id.eq_ignore_ascii_case(&item.game_id))
        {
            false
        } else {
            seen_games.push(item.game_id.clone());
            true
        }
    });
    out.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.app_key.cmp(&b.app_key))
    });
    Ok(out)
}

/// 对一个已登记应用尝试读取游戏配置；命中规则且配置 hash 变化时写新快照。
fn check_registered_app(
    conn: &mut Connection,
    app_key: &str,
    instance_label: Option<&str>,
    data_version: &AtomicU64,
) -> Result<()> {
    let Some(info) = load_app_registry_info(conn, app_key)? else {
        return Ok(());
    };
    if info.exe_name.is_empty() || info.exe_path.trim().is_empty() {
        return Ok(());
    }
    let current = match info.active_profile_id {
        Some(id) => load_snapshot_by_id(conn, id)?,
        None => None,
    };
    // 用户手动覆写拥有最高优先级：自动发现/周期复查不得把它覆盖回解析默认值。
    if current
        .as_ref()
        .is_some_and(|snapshot| snapshot.source_type == "manual_override")
    {
        return Ok(());
    }
    let effective_instance = instance_label.or_else(|| {
        current
            .as_ref()
            .map(|snapshot| snapshot.instance_label.as_str())
            .filter(|label| !label.is_empty())
    });
    let dirs = read_game_scan_dirs(conn)?
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let Some(resolved) = handpulse_game_profile::scanner::resolve_for_app_detailed(
        &info.exe_name,
        &info.exe_path,
        &dirs,
        effective_instance,
    ) else {
        return Ok(());
    };
    let (source_type, _) = source_parts(&resolved.profile.source);
    if let Some(current) = current
        && current.source_type == source_type
        && current.config_hash == resolved.profile.config_hash
        && current.instance_label == resolved.instance_label
    {
        return Ok(());
    }
    // 解析/扫描期间用户可能刚保存了 manual_override；写回前再确认一次，避免覆盖。
    if let Some(latest) = load_app_registry_info(conn, app_key)?
        .and_then(|info| info.active_profile_id)
        .and_then(|id| load_snapshot_by_id(conn, id).ok().flatten())
        && latest.source_type == "manual_override"
    {
        return Ok(());
    }
    let (_snapshot, version) = upsert_profile_snapshot(
        conn,
        app_key,
        &resolved.instance_label,
        &resolved.profile,
        now_ts(),
    )?;
    data_version.store(version, Ordering::Release);
    Ok(())
}

fn rescan_active_auto_profiles(conn: &mut Connection, data_version: &AtomicU64) -> Result<()> {
    let rows: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT s.app_key, s.instance_label
             FROM game_profile_snapshot s
             JOIN app_registry r ON r.active_profile_id = s.id
             WHERE s.source_type = 'auto_parsed'",
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (app_key, label) in rows {
        let instance = if label.is_empty() {
            None
        } else {
            Some(label.as_str())
        };
        if let Err(err) = check_registered_app(conn, &app_key, instance, data_version) {
            eprintln!("[handpulse] 游戏配置周期检查失败 app={app_key}: {err:#}");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn set_profile_worker_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
fn set_profile_worker_priority() {}

/// 低优先级后台线程：吃 `AppsDiscovered` 队列并每 60s 复查已自动解析的配置是否改键。
pub fn spawn_profile_worker(
    db_path: PathBuf,
    data_version: Arc<AtomicU64>,
    rx: Receiver<Vec<AppMeta>>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("hp-game-profile".into())
        .spawn(move || {
            set_profile_worker_priority();
            let mut conn = match Connection::open(&db_path) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("[handpulse] 游戏配置线程打开数据库失败: {err}");
                    return;
                }
            };
            let _ = conn.busy_timeout(Duration::from_secs(5));
            let mut last_rescan = Instant::now();
            loop {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(apps) => {
                        for app in apps {
                            let key = app.exe_name.to_lowercase();
                            if let Err(err) =
                                check_registered_app(&mut conn, &key, None, &data_version)
                            {
                                eprintln!("[handpulse] 游戏配置自动检测失败 app={key}: {err:#}");
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if last_rescan.elapsed() >= Duration::from_secs(60) {
                            last_rescan = Instant::now();
                            if let Err(err) = rescan_active_auto_profiles(&mut conn, &data_version)
                            {
                                eprintln!("[handpulse] 游戏配置周期复查失败: {err:#}");
                            }
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .unwrap_or_else(|err| panic!("spawn hp-game-profile failed: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::payload::{Device, KbPayload, PersistBucket, encode};
    use crate::storage::writer::apply_bucket;
    use handpulse_game_profile::{ActionBinding, ActionCategory, GameProfile, ProfileSource};
    use std::path::Path;

    fn temp_db(tag: &str) -> (Db, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "hp-game-profile-{tag}-{}-{nanos}.db",
            std::process::id()
        ));
        let db = Db::open(&path).unwrap();
        (db, path)
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    fn seed_registry(db: &Db, app_key: &str, exe_name: &str, exe_path: &str) {
        let conn = db.open_write().unwrap();
        conn.execute(
            "INSERT INTO app_registry(app_key,exe_name,exe_path,first_seen_ts,last_seen_ts)
             VALUES(?1,?2,?3,100,100)
             ON CONFLICT(app_key) DO UPDATE SET exe_name=excluded.exe_name,exe_path=excluded.exe_path",
            rusqlite::params![app_key, exe_name, exe_path],
        )
        .unwrap();
    }

    fn binding(
        action_id: &str,
        label: &str,
        category: ActionCategory,
        token: u16,
    ) -> ActionBinding {
        ActionBinding::new(action_id, label, category, vec![token])
    }

    #[test]
    fn manual_override_roundtrip_and_scan_dirs_normalization() {
        let (db, path) = temp_db("manual");
        seed_registry(&db, "ow2.exe", "ow2.exe", r"D:\Games\Overwatch\ow2.exe");
        let dirs = set_game_scan_dirs(
            &db,
            &[
                " D:\\mc ".to_string(),
                "d:\\mc".to_string(),
                String::new(),
                r"D:\other".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(dirs, vec![r"D:\mc".to_string(), r"D:\other".to_string()]);
        assert_eq!(get_game_scan_dirs(&db).unwrap(), dirs);

        let bindings = vec![
            binding("jump", "跳跃", ActionCategory::Jump, 79),
            binding("ultimate", "终极技能", ActionCategory::Ultimate, 34),
        ];
        let saved = save_manual_snapshot(&db, "ow2.exe", "守望先锋 2", "fps", &bindings).unwrap();
        assert_eq!(saved.source_type, "manual_override");
        assert_eq!(saved.display_name, "守望先锋 2");
        assert_eq!(saved.bindings, bindings);
        assert!(saved.config_hash.starts_with("manual-"));
        let active = load_active_snapshot(&db, "ow2.exe").unwrap().unwrap();
        assert_eq!(active, saved);
        cleanup(&path);
    }

    #[test]
    fn config_path_sanitizer_redacts_account_directory_segments() {
        let cs2 = sanitize_config_path(
            r"C:\Steam\userdata\76561198000000000\730\local\cfg\cs2_user_keys_0_slot0.vcfg",
        );
        assert!(cs2.contains(r"userdata\<redacted>\730"));
        assert!(!cs2.contains("76561198000000000"));
        let valorant = sanitize_config_path(
            r"C:\Users\someone\AppData\Local\VALORANT\Saved\Config\11111111-2222-3333-4444-555555555555\WindowsClient\BackupKeybinds.json",
        );
        assert!(valorant.contains(r"Config\<redacted>\WindowsClient"));
        assert!(!valorant.contains("11111111-2222"));
    }

    #[test]
    fn snapshot_upsert_dedupes_hash_and_session_tracks_active_profile() {
        let (db, path) = temp_db("upsert");
        seed_registry(&db, "game.exe", "game.exe", r"C:\Games\game.exe");
        let mut profile = GameProfile {
            game_id: "cs2".into(),
            display_name: "Test Game".into(),
            genre: "fps".into(),
            source: ProfileSource::AutoParsed,
            config_paths: vec![r"C:\Games\cfg.cfg".into()],
            config_hash: "hash-a".into(),
            file_mtime_ts: Some(1000),
            bindings: vec![binding("jump", "跳跃", ActionCategory::Jump, 79)],
            warnings: vec!["测试提示".into()],
        };
        let mut conn = db.open_write().unwrap();
        let (first, v1) =
            upsert_profile_snapshot(&mut conn, "game.exe", "", &profile, 1000).unwrap();
        let (again, v2) =
            upsert_profile_snapshot(&mut conn, "game.exe", "", &profile, 2000).unwrap();
        assert_eq!(first.id, again.id);
        assert_eq!(again.captured_at, 2000);
        assert!(v2 > v1);
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM game_profile_snapshot WHERE app_key='game.exe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        let items = list_game_items(&db, &[]).unwrap();
        let item = items
            .iter()
            .find(|item| item.app_key == "game.exe")
            .expect("saved game profile should be listed");
        assert_eq!(item.display_name, "Test Game");
        assert_eq!(item.game_id, "cs2");
        assert_eq!(item.source_type, "auto_parsed");

        let ts = 1_700_000_000i64;
        let mut kb = KbPayload {
            v: 2,
            ..Default::default()
        };
        kb.apps.insert(
            "game.exe".into(),
            handpulse_capture_core::AppUsage {
                ms: 1000,
                ..Default::default()
            },
        );
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts, 60, Device::Kb, 1, encode(&kb).unwrap()),
        )
        .unwrap();
        let session_profile: Option<i64> = conn
            .query_row(
                "SELECT profile_id FROM app_session WHERE app_key='game.exe' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(session_profile, Some(first.id));

        // 改键 → 新 hash 生成第二个快照并成为 active；后续续写会话更新 profile_id。
        profile.config_hash = "hash-b".into();
        profile.bindings = vec![binding("jump", "跳跃", ActionCategory::Jump, 35)];
        let (second, _) =
            upsert_profile_snapshot(&mut conn, "game.exe", "", &profile, 3000).unwrap();
        assert_ne!(second.id, first.id);
        let mut kb2 = kb.clone();
        kb2.apps.get_mut("game.exe").unwrap().ms = 2000;
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts + 60, 60, Device::Kb, 1, encode(&kb2).unwrap()),
        )
        .unwrap();
        let session_profile: Option<i64> = conn
            .query_row(
                "SELECT profile_id FROM app_session WHERE app_key='game.exe' ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(session_profile, Some(second.id));
        cleanup(&path);
    }

    #[test]
    fn profile_worker_auto_detects_minecraft_and_versions_on_key_change() {
        let (db, path) = temp_db("worker");
        let mc_root = std::env::temp_dir().join(format!(
            "hp-mc-profile-test-{}-{}",
            std::process::id(),
            now_ts()
        ));
        let options = mc_root.join("versions").join("PackOne").join("options.txt");
        std::fs::create_dir_all(options.parent().unwrap()).unwrap();
        std::fs::write(
            &options,
            "key_key.jump:key.keyboard.space\nkey_key.forward:key.keyboard.w\n",
        )
        .unwrap();
        seed_registry(&db, "javaw.exe", "javaw.exe", r"C:\Java\bin\javaw.exe");
        set_game_scan_dirs(&db, &[mc_root.to_string_lossy().to_string()]).unwrap();

        let (tx, rx) = crossbeam_channel::unbounded();
        let worker = spawn_profile_worker(path.clone(), db.data_version_handle(), rx);
        let meta = AppMeta {
            app_id: 1,
            exe_name: "javaw.exe".into(),
            exe_path: r"C:\Java\bin\javaw.exe".into(),
        };
        tx.send(vec![meta.clone()]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let first = loop {
            if let Some(snapshot) = load_active_snapshot(&db, "javaw.exe").unwrap()
                && snapshot.source_type == "auto_parsed"
            {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "等待 MC 自动识别超时");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(first.instance_label, "PackOne");
        assert_eq!(first.source_type, "auto_parsed");
        assert!(first.warnings.iter().all(|w| !w.contains("LastKnownUser")));

        std::fs::write(
            &options,
            "key_key.jump:key.keyboard.f\nkey_key.forward:key.keyboard.w\n",
        )
        .unwrap();
        tx.send(vec![meta]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let second = loop {
            if let Some(snapshot) = load_active_snapshot(&db, "javaw.exe").unwrap()
                && snapshot.config_hash != first.config_hash
            {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "等待改键后生成新快照超时");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(second.instance_label, "PackOne");
        assert_ne!(second.id, first.id);
        drop(tx);
        let _ = worker.join();
        let _ = std::fs::remove_dir_all(&mc_root);
        cleanup(&path);
    }
}
