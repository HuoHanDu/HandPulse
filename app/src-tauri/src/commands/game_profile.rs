//! Phase 2：游戏键位配置解析、快照绑定与手动覆写命令。
//!
//! 本模块运行在普通权限主进程，只通过 `handpulse-game-profile` 只读扫描本地配置；
//! 不读取进程内存/命令行，不注入，不写回任何游戏文件。

use std::path::PathBuf;
use std::sync::Arc;

use handpulse_game_profile::scanner::{
    ResolvedProfile, list_profile_candidates, resolve_for_app_detailed,
};
use handpulse_game_profile::{ActionBinding, ActionCategory, GameProfile, ProfileSource};
use tauri::State;

use crate::capture::CaptureHandle;
use crate::storage::Db;
use crate::storage::game_profile::{
    AppGameProfileView, AppRegistryInfo, GameListItem, GameProfileCandidate, GameProfileSnapshot,
    candidate_from_resolved, get_app_registry_info, get_game_scan_dirs as read_scan_dirs,
    list_game_items, load_active_snapshot, now_ts, set_game_scan_dirs as write_scan_dirs,
    sha256_hex, upsert_profile_snapshot,
};

fn get_db(state: &State<'_, CaptureHandle>) -> Result<Arc<Db>, String> {
    state
        .db
        .clone()
        .ok_or_else(|| "数据库不可用，请重启应用或检查数据目录权限".to_string())
}

async fn blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("游戏配置读取线程失败：{e}"))?
}

fn scan_paths(db: &Db) -> Result<Vec<PathBuf>, String> {
    Ok(read_scan_dirs(db)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(PathBuf::from)
        .collect())
}

fn fallback_preset(info: &AppRegistryInfo) -> GameProfile {
    let b = |action_id: &str, label: &str, category, tokens: Vec<u16>| ActionBinding {
        action_id: action_id.to_string(),
        label: label.to_string(),
        category,
        tokens,
        modifiers: Vec::new(),
        scope: None,
        is_default: true,
    };
    let bindings = vec![
        b(
            "move_forward",
            "前进",
            ActionCategory::MoveForward,
            vec![35],
        ),
        b("move_back", "后退", ActionCategory::MoveBack, vec![52]),
        b("move_left", "左移", ActionCategory::MoveLeft, vec![51]),
        b("move_right", "右移", ActionCategory::MoveRight, vec![53]),
        b("jump", "跳跃", ActionCategory::Jump, vec![79]),
        b("sprint", "疾跑", ActionCategory::Sprint, vec![63]),
        b(
            "primary_fire",
            "主要开火",
            ActionCategory::PrimaryFire,
            vec![104],
        ),
        b(
            "secondary_aim",
            "瞄准",
            ActionCategory::SecondaryAim,
            vec![105],
        ),
        b("reload", "换弹", ActionCategory::Reload, vec![37]),
        b("interact", "交互", ActionCategory::Interact, vec![36]),
        b("inventory", "背包", ActionCategory::Inventory, vec![33]),
        b("ultimate", "终极技能", ActionCategory::Ultimate, vec![34]),
    ];
    let bindings_json = serde_json::to_vec(&bindings).unwrap_or_default();
    let display_name = info
        .exe_name
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE");
    GameProfile {
        game_id: format!(
            "preset_{}",
            sha256_hex(info.exe_name.as_bytes()).replace(' ', "")
        ),
        display_name: if display_name.is_empty() {
            info.exe_name.clone()
        } else {
            display_name.to_string()
        },
        genre: "other".to_string(),
        source: ProfileSource::Preset,
        config_paths: Vec::new(),
        config_hash: format!("preset-{}", sha256_hex(&bindings_json)),
        file_mtime_ts: None,
        bindings,
        warnings: vec!["未找到内置游戏配置，已使用基础 WASD 预设；可手动编辑键位".to_string()],
    }
}

fn candidate_views(info: &AppRegistryInfo, dirs: &[PathBuf]) -> Vec<GameProfileCandidate> {
    let mut out: Vec<GameProfileCandidate> = Vec::new();
    for resolved in list_profile_candidates(&info.exe_name, &info.exe_path, dirs) {
        let candidate = candidate_from_resolved(&resolved);
        // 同名整合包可能同时存在于多个扫描根；按 mtime 已排序，保留最新一个供选择。
        if out.iter().any(|c| {
            c.instance_label
                .eq_ignore_ascii_case(&candidate.instance_label)
        }) {
            continue;
        }
        out.push(candidate);
    }
    out
}

fn persist_resolved(
    db: &Db,
    app_key: &str,
    resolved: &ResolvedProfile,
) -> Result<GameProfileSnapshot, String> {
    let mut conn = db.open_write().map_err(|e| e.to_string())?;
    let (snapshot, version) = upsert_profile_snapshot(
        &mut conn,
        app_key,
        &resolved.instance_label,
        &resolved.profile,
        now_ts(),
    )
    .map_err(|e| e.to_string())?;
    db.store_data_version(version);
    Ok(snapshot)
}

/// 解析指定应用（可选强制实例），写入并激活新快照；未命中规则时保存预设兜底。
fn resolve_and_store(
    db: &Db,
    info: &AppRegistryInfo,
    instance_label: Option<&str>,
    require_instance: bool,
    keep_if_unresolved: Option<&GameProfileSnapshot>,
) -> Result<AppGameProfileView, String> {
    let dirs = scan_paths(db)?;
    let resolved = resolve_for_app_detailed(&info.exe_name, &info.exe_path, &dirs, instance_label);
    match resolved {
        Some(resolved) => {
            let snapshot = persist_resolved(db, &info.app_key, &resolved)?;
            let candidates = candidate_views(info, &dirs);
            Ok(AppGameProfileView {
                app_key: info.app_key.clone(),
                profile: Some(snapshot),
                candidates,
            })
        }
        None if require_instance => Err(format!(
            "未找到实例「{}」的可用键位配置",
            instance_label.unwrap_or_default()
        )),
        None if keep_if_unresolved.is_some() => {
            let candidates = candidate_views(info, &dirs);
            Ok(AppGameProfileView {
                app_key: info.app_key.clone(),
                profile: keep_if_unresolved.cloned(),
                candidates,
            })
        }
        None => {
            let preset = fallback_preset(info);
            let resolved = ResolvedProfile {
                instance_label: String::new(),
                profile: preset,
            };
            let snapshot = persist_resolved(db, &info.app_key, &resolved)?;
            let candidates = candidate_views(info, &dirs);
            Ok(AppGameProfileView {
                app_key: info.app_key.clone(),
                profile: Some(snapshot),
                candidates,
            })
        }
    }
}

#[tauri::command]
pub async fn get_app_game_profile(
    app_key: String,
    state: State<'_, CaptureHandle>,
) -> Result<AppGameProfileView, String> {
    let db = get_db(&state)?;
    blocking(move || {
        let info = get_app_registry_info(&db, &app_key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到应用「{app_key}」的注册信息"))?;
        if let Some(active) = load_active_snapshot(&db, &app_key).map_err(|e| e.to_string())? {
            // 之前只拿到预设/未解析（例如还没配置扫描目录）时，下次打开尝试自动升级；
            // 只有真正读到 AutoParsed 才写库，避免未知应用在预设上反复刷新 data_version。
            if matches!(active.source_type.as_str(), "preset" | "unparsed") {
                let instance =
                    (!active.instance_label.is_empty()).then_some(active.instance_label.as_str());
                let dirs = scan_paths(&db)?;
                if let Some(resolved) =
                    resolve_for_app_detailed(&info.exe_name, &info.exe_path, &dirs, instance)
                    && matches!(resolved.profile.source, ProfileSource::AutoParsed)
                {
                    let snapshot = persist_resolved(&db, &info.app_key, &resolved)?;
                    return Ok(AppGameProfileView {
                        app_key: app_key.clone(),
                        profile: Some(snapshot),
                        candidates: candidate_views(&info, &dirs),
                    });
                }
                return Ok(AppGameProfileView {
                    app_key: app_key.clone(),
                    profile: Some(active),
                    candidates: candidate_views(&info, &dirs),
                });
            }
            let dirs = scan_paths(&db)?;
            return Ok(AppGameProfileView {
                app_key: app_key.clone(),
                profile: Some(active),
                candidates: candidate_views(&info, &dirs),
            });
        }
        resolve_and_store(&db, &info, None, false, None)
    })
    .await
}

#[tauri::command]
pub async fn refresh_app_game_profile(
    app_key: String,
    state: State<'_, CaptureHandle>,
) -> Result<AppGameProfileView, String> {
    let db = get_db(&state)?;
    blocking(move || {
        let info = get_app_registry_info(&db, &app_key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到应用「{app_key}」的注册信息"))?;
        let existing = load_active_snapshot(&db, &app_key).map_err(|e| e.to_string())?;
        // Minecraft 重读时沿用当前选中的整合包；其他应用无视该标签。
        let instance = existing
            .as_ref()
            .map(|s| s.instance_label.as_str())
            .filter(|s| !s.is_empty());
        let keep = existing
            .as_ref()
            .filter(|s| s.source_type == "manual_override")
            .cloned();
        resolve_and_store(&db, &info, instance, false, keep.as_ref())
    })
    .await
}

#[tauri::command]
pub async fn select_game_profile_instance(
    app_key: String,
    instance_label: String,
    state: State<'_, CaptureHandle>,
) -> Result<AppGameProfileView, String> {
    let db = get_db(&state)?;
    blocking(move || {
        let info = get_app_registry_info(&db, &app_key)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到应用「{app_key}」的注册信息"))?;
        resolve_and_store(&db, &info, Some(&instance_label), true, None)
    })
    .await
}

fn valid_token(token: u16) -> bool {
    token <= 110 || (128..=144).contains(&token)
}

fn validate_bindings(bindings: Vec<ActionBinding>) -> Result<Vec<ActionBinding>, String> {
    if bindings.len() > 512 {
        return Err("键位数量过多（最多 512 个动作）".to_string());
    }
    let mut out = Vec::with_capacity(bindings.len());
    for mut b in bindings {
        b.action_id = b.action_id.trim().to_string();
        if b.action_id.is_empty() || b.action_id.len() > 160 {
            return Err("动作标识不能为空且不能超过 160 字符".to_string());
        }
        b.label = b.label.trim().to_string();
        if b.label.is_empty() {
            b.label = b.action_id.clone();
        }
        if b.label.len() > 120 {
            return Err("动作标签不能超过 120 字符".to_string());
        }
        if let Some(scope) = b.scope.take() {
            let scope = scope.trim().to_string();
            b.scope = (!scope.is_empty()).then_some(scope);
        }
        if b.tokens.len() > 8 || b.tokens.iter().any(|t| !valid_token(*t)) {
            return Err("动作绑定了非法或过多的按键 Token".to_string());
        }
        if b.modifiers.len() > 4 || b.modifiers.iter().any(|t| !valid_token(*t)) {
            return Err("组合修饰键非法或过多".to_string());
        }
        b.is_default = false;
        out.push(b);
    }
    Ok(out)
}

#[tauri::command]
pub async fn save_manual_keybinds(
    app_key: String,
    display_name: String,
    genre: String,
    bindings: Vec<ActionBinding>,
    state: State<'_, CaptureHandle>,
) -> Result<GameProfileSnapshot, String> {
    let db = get_db(&state)?;
    let bindings = validate_bindings(bindings)?;
    blocking(move || {
        crate::storage::game_profile::save_manual_snapshot(
            &db,
            &app_key,
            &display_name,
            &genre,
            &bindings,
        )
        .map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub fn get_game_scan_dirs(state: State<'_, CaptureHandle>) -> Result<Vec<String>, String> {
    let db = get_db(&state)?;
    read_scan_dirs(&db).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_game_scan_dirs(
    dirs: Vec<String>,
    state: State<'_, CaptureHandle>,
) -> Result<Vec<String>, String> {
    let db = get_db(&state)?;
    write_scan_dirs(&db, &dirs).map_err(|e| e.to_string())
}

/// 当前已发现/已保存配置的游戏列表（AppsPage 侧栏「游戏」分区）。
#[tauri::command]
pub async fn list_game_profiles(
    state: State<'_, CaptureHandle>,
) -> Result<Vec<GameListItem>, String> {
    let db = get_db(&state)?;
    blocking(move || {
        let dirs = scan_paths(&db)?;
        list_game_items(&db, &dirs).map_err(|e| e.to_string())
    })
    .await
}
