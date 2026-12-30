//! Valorant `BackupKeybinds.json` 键位解析。
//!
//! 扫描 `%LOCALAPPDATA%/VALORANT/Saved/Config/*/WindowsClient/BackupKeybinds.json`，
//! 取 mtime 最新的文件。内置 Valorant 默认键位基线，解析结果按 `(name, bindIndex, characterName)`
//! 做稀疏覆盖；`characterMappings` / `characterName` 保留为 `scope`（空 → 全局）。
//!
//! JSON 解析是宽容的：
//! - `actionMappings` 可以是 `[{name, bindIndex, key, characterName}]` 数组、
//!   `{actionName: "Key"}` 映射、或 `{actionName: [{bindIndex, key}]}`；
//! - 可以出现在顶层或任意嵌套对象下；
//! - 另有 `characterMappings`（数组或 `{角色名: [...]}` 映射）时，其中动作的 scope 为角色名。

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::key_normalizer::{KeyResolution, normalize_unreal_key};
use crate::model::*;
use crate::parsers::{dedupe_tokens, make_binding, push_warning};
use crate::scanner::ScanEnv;
use crate::util::{
    file_mtime_ts, humanize_identifier, json_scalar_to_string, path_string, read_text_capped,
    same_token_set, sha256_hex,
};

pub const GAME_ID: &str = "valorant";
pub const DISPLAY_NAME: &str = "Valorant";
pub const GENRE: &str = "fps";

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SCAN_DEPTH: usize = 3;

// ---------------------------------------------------------------------------
// JSON 提取
// ---------------------------------------------------------------------------

/// 从 BackupKeybinds.json 提取出的单条按键映射。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValorantMapping {
    pub name: String,
    pub bind_index: u32,
    pub key: Option<String>,
    pub character: Option<String>,
}

/// 解析 BackupKeybinds.json 文本，提取所有 actionMappings（含 characterMappings 嵌套）。
pub fn parse_backup_keybinds(json: &str) -> Result<Vec<ValorantMapping>, String> {
    let body = json.strip_prefix('\u{feff}').unwrap_or(json);
    let root: Value =
        serde_json::from_str(body).map_err(|err| format!("BackupKeybinds.json 解析失败: {err}"))?;
    let mut out = Vec::new();
    collect_mappings(&root, None, &mut out);
    Ok(out)
}

fn get_ci<'a>(obj: &'a serde_json::Map<String, Value>, names: &[&str]) -> Option<&'a Value> {
    obj.iter()
        .find(|(k, _)| names.iter().any(|n| k.eq_ignore_ascii_case(n)))
        .map(|(_, v)| v)
}

fn get_ci_str(obj: &serde_json::Map<String, Value>, names: &[&str]) -> Option<String> {
    let value = get_ci(obj, names)?;
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Object(inner) => {
            // 例如 "key": {"keyName": "W"}
            for n in ["key", "keyName", "name", "value", "binding"] {
                if let Some(inner_val) = get_ci(inner, &[n])
                    && let Some(s) = json_scalar_to_string(inner_val)
                {
                    return Some(s);
                }
            }
            None
        }
        other => json_scalar_to_string(other),
    }
}

fn scope_from(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let s = get_ci(
        obj,
        &[
            "characterName",
            "character_name",
            "character",
            "agent",
            "agentName",
            "scope",
            "characterId",
        ],
    )
    .and_then(json_scalar_to_string)?;
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("null")
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn bind_index_from(obj: &serde_json::Map<String, Value>) -> u32 {
    for name in ["bindIndex", "bind_index", "bindingIndex", "index", "slot"] {
        if let Some(v) = get_ci(obj, &[name]) {
            match v {
                Value::Number(n) => {
                    if let Some(u) = n.as_u64() {
                        return u32::try_from(u).unwrap_or(u32::MAX);
                    }
                }
                Value::String(s) => {
                    if let Ok(u) = s.trim().parse::<u32>() {
                        return u;
                    }
                }
                _ => {}
            }
        }
    }
    0
}

fn collect_mappings(value: &Value, inherited_scope: Option<&str>, out: &mut Vec<ValorantMapping>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_mappings(item, inherited_scope, out);
            }
        }
        Value::Object(obj) => {
            if let Some(actions) = get_ci(obj, &["actionMappings"]) {
                collect_action_container(actions, inherited_scope, out);
            }
            if let Some(chars) = get_ci(obj, &["characterMappings"]) {
                collect_character_container(chars, out);
            }
            // 其它嵌套对象继续向下找（不重复进入已处理的 actionMappings/characterMappings）。
            for (key, child) in obj {
                let lower = key.to_ascii_lowercase();
                if lower == "actionmappings" || lower == "charactermappings" {
                    continue;
                }
                if child.is_object() || child.is_array() {
                    collect_mappings(child, inherited_scope, out);
                }
            }
        }
        _ => {}
    }
}

fn looks_like_mapping(obj: &serde_json::Map<String, Value>) -> bool {
    let has_name = get_ci(
        obj,
        &["name", "action", "actionName", "actionId", "command"],
    )
    .is_some();
    let has_key = get_ci(
        obj,
        &[
            "key",
            "keyName",
            "bindIndex",
            "bind_index",
            "binding",
            "input",
            "characterName",
        ],
    )
    .is_some();
    has_name && has_key
}

fn collect_action_container(
    value: &Value,
    inherited_scope: Option<&str>,
    out: &mut Vec<ValorantMapping>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::Object(obj) => {
                        if looks_like_mapping(obj) {
                            if let Some(mapping) = mapping_from_object(obj, None, inherited_scope) {
                                out.push(mapping);
                            }
                        } else if get_ci(obj, &["actionMappings", "characterMappings"]).is_some() {
                            collect_mappings(item, inherited_scope, out);
                        }
                    }
                    Value::Array(_) => collect_action_container(item, inherited_scope, out),
                    _ => {}
                }
            }
        }
        Value::Object(obj) => {
            if looks_like_mapping(obj) {
                if let Some(mapping) = mapping_from_object(obj, None, inherited_scope) {
                    out.push(mapping);
                }
                return;
            }
            for (name, child) in obj {
                match child {
                    Value::String(s) => out.push(ValorantMapping {
                        name: name.clone(),
                        bind_index: 0,
                        key: Some(s.clone()),
                        character: inherited_scope.map(str::to_string),
                    }),
                    Value::Object(inner) => {
                        if let Some(mapping) =
                            mapping_from_object(inner, Some(name), inherited_scope)
                        {
                            out.push(mapping);
                        }
                    }
                    Value::Array(items) => {
                        for item in items {
                            match item {
                                Value::Object(inner) => {
                                    if let Some(mapping) =
                                        mapping_from_object(inner, Some(name), inherited_scope)
                                    {
                                        out.push(mapping);
                                    }
                                }
                                Value::String(s) => out.push(ValorantMapping {
                                    name: name.clone(),
                                    bind_index: 0,
                                    key: Some(s.clone()),
                                    character: inherited_scope.map(str::to_string),
                                }),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn collect_character_container(value: &Value, out: &mut Vec<ValorantMapping>) {
    match value {
        Value::Array(items) => {
            for item in items {
                let Value::Object(obj) = item else {
                    continue;
                };
                let scope = get_ci(
                    obj,
                    &["characterName", "character", "agentName", "name", "id"],
                )
                .and_then(json_scalar_to_string)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
                if let Some(actions) = get_ci(obj, &["actionMappings", "bindings", "actions"]) {
                    collect_action_container(actions, scope.as_deref(), out);
                }
            }
        }
        Value::Object(obj) => {
            for (character, child) in obj {
                match child {
                    Value::Array(_) | Value::Object(_) => {
                        // `{ "Jett": { "actionMappings": [...] } }` 或 `{ "Jett": [...] }`
                        if let Value::Object(inner) = child
                            && let Some(actions) =
                                get_ci(inner, &["actionMappings", "bindings", "actions"])
                        {
                            collect_action_container(actions, Some(character.as_str()), out);
                            continue;
                        }
                        collect_action_container(child, Some(character.as_str()), out);
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn mapping_from_object(
    obj: &serde_json::Map<String, Value>,
    default_name: Option<&str>,
    inherited_scope: Option<&str>,
) -> Option<ValorantMapping> {
    let name = get_ci(
        obj,
        &["name", "action", "actionName", "actionId", "command"],
    )
    .and_then(json_scalar_to_string)
    .or_else(|| default_name.map(str::to_string))?;
    let name = name.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let key = get_ci_str(
        obj,
        &[
            "key",
            "keyName",
            "key_name",
            "binding",
            "bindingKey",
            "input",
            "inputKey",
            "primaryKey",
            "defaultKey",
            "button",
        ],
    );
    let character = scope_from(obj).or_else(|| inherited_scope.map(str::to_string));
    Some(ValorantMapping {
        name,
        bind_index: bind_index_from(obj),
        key,
        character,
    })
}

// ---------------------------------------------------------------------------
// 绑定构建
// ---------------------------------------------------------------------------

/// Valorant 键位解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ValorantParseOutcome {
    pub bindings: Vec<ActionBinding>,
    /// 识别到的 actionMappings 条目数。
    pub entries: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct VRecord {
    display_name: String,
    norm_name: String,
    bind_index: u32,
    scope: Option<String>,
    scope_key: String,
    label: String,
    category: ActionCategory,
    tokens: Vec<TokenId>,
    modifiers: Vec<TokenId>,
    baseline_tokens: Option<Vec<TokenId>>,
    baseline_modifiers: Option<Vec<TokenId>>,
}

fn norm_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn scope_key(scope: Option<&str>) -> String {
    scope.unwrap_or("").trim().to_ascii_lowercase()
}

fn parse_valorant_key(raw: Option<&str>) -> (Vec<TokenId>, Vec<TokenId>, Option<String>) {
    let Some(raw) = raw else {
        return (Vec::new(), Vec::new(), None);
    };
    let trimmed = raw.trim().trim_matches('"').trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || matches!(
            lower.as_str(),
            "none" | "unbound" | "<unbound>" | "invalid" | "null"
        )
    {
        return (Vec::new(), Vec::new(), None);
    }

    let parts: Vec<&str> = trimmed
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let parts = if parts.is_empty() {
        vec![trimmed]
    } else {
        parts
    };
    let mut tokens: Vec<TokenId> = Vec::new();
    let mut modifiers: Vec<TokenId> = Vec::new();
    let mut unknown: Option<String> = None;
    for (i, part) in parts.iter().enumerate() {
        match normalize_unreal_key(part) {
            KeyResolution::Bound(token) => {
                if i + 1 < parts.len() && is_modifier_token(token) {
                    if !modifiers.contains(&token) {
                        modifiers.push(token);
                    }
                } else if !tokens.contains(&token) {
                    tokens.push(token);
                }
            }
            KeyResolution::Unbound => {}
            KeyResolution::Unknown => {
                if unknown.is_none() {
                    unknown = Some((*part).to_string());
                }
            }
        }
    }
    (tokens, modifiers, unknown)
}

fn is_modifier_token(token: TokenId) -> bool {
    matches!(
        token,
        KEY_LEFT_SHIFT
            | KEY_RIGHT_SHIFT
            | KEY_LEFT_CTRL
            | KEY_RIGHT_CTRL
            | KEY_LEFT_ALT
            | KEY_RIGHT_ALT
            | KEY_LEFT_WIN
            | KEY_RIGHT_WIN
    )
}

fn baseline_records() -> Vec<VRecord> {
    VALORANT_DEFAULTS
        .iter()
        .map(|(name, label, category, key)| {
            let (tokens, modifiers, _) = parse_valorant_key(Some(key));
            VRecord {
                display_name: (*name).to_string(),
                norm_name: norm_name(name),
                bind_index: 0,
                scope: None,
                scope_key: String::new(),
                label: (*label).to_string(),
                category: *category,
                baseline_tokens: Some(tokens.clone()),
                baseline_modifiers: Some(modifiers.clone()),
                tokens,
                modifiers,
            }
        })
        .collect()
}

fn finish_records(records: &[VRecord]) -> Vec<ActionBinding> {
    records
        .iter()
        .map(|r| {
            let action_id = if r.bind_index == 0 {
                r.display_name.clone()
            } else {
                format!("{}#{}", r.display_name, r.bind_index)
            };
            let is_default = match (&r.baseline_tokens, &r.baseline_modifiers) {
                (Some(bt), Some(bm)) => {
                    same_token_set(bt, &r.tokens) && same_token_set(bm, &r.modifiers)
                }
                _ => false,
            };
            make_binding(
                action_id,
                r.label.clone(),
                r.category,
                r.tokens.clone(),
                r.modifiers.clone(),
                r.scope.clone(),
                is_default,
            )
        })
        .collect()
}

/// Valorant 内置默认键位。
pub fn valorant_default_bindings() -> Vec<ActionBinding> {
    finish_records(&baseline_records())
}

/// 解析 BackupKeybinds.json 文本并与内置默认基线合并。
///
/// - 稀疏覆盖：文件里没出现的 `(name, bindIndex)` 保留默认值；
/// - 同名同 bindIndex 的条目覆盖默认；不同角色（`scope`）的条目作为独立记录保留；
/// - `bindIndex != 0` 的 action_id 形如 `Name#1`；
/// - 文件没有 `actionMappings` 时返回默认基线 + warning（`entries == 0`）。
pub fn build_valorant_bindings(json: &str) -> Result<ValorantParseOutcome, String> {
    let mappings = parse_backup_keybinds(json)?;
    let mut records = baseline_records();
    let mut warnings: Vec<String> = Vec::new();
    let entries = mappings.len();
    if mappings.is_empty() {
        push_warning(
            &mut warnings,
            "BackupKeybinds.json 中没有 actionMappings 记录，已使用默认预设",
        );
        return Ok(ValorantParseOutcome {
            bindings: finish_records(&records),
            entries: 0,
            warnings,
        });
    }

    for mapping in &mappings {
        let scope = mapping
            .character
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let skey = scope_key(scope.as_deref());
        let nkey = norm_name(&mapping.name);
        if nkey.is_empty() {
            push_warning(
                &mut warnings,
                "BackupKeybinds.json 中存在缺少动作名的映射（已跳过）",
            );
            continue;
        }
        let (tokens, modifiers, unknown) = parse_valorant_key(mapping.key.as_deref());
        if let Some(unknown_key) = unknown {
            push_warning(
                &mut warnings,
                format!(
                    "无法识别的 Valorant 按键: {unknown_key}（动作 {}，已跳过）",
                    mapping.name
                ),
            );
            continue;
        }
        let (tokens, modifiers) = (dedupe_tokens(&tokens), dedupe_tokens(&modifiers));

        if let Some(existing) = records.iter_mut().find(|r| {
            r.norm_name == nkey && r.bind_index == mapping.bind_index && r.scope_key == skey
        }) {
            existing.tokens = tokens;
            existing.modifiers = modifiers;
        } else {
            let (label, category) = valorant_action_meta(&mapping.name);
            records.push(VRecord {
                display_name: mapping.name.trim().to_string(),
                norm_name: nkey,
                bind_index: mapping.bind_index,
                scope: scope.clone(),
                scope_key: skey,
                label,
                category,
                tokens,
                modifiers,
                baseline_tokens: None,
                baseline_modifiers: None,
            });
        }
    }
    let bindings = finish_records(&records);
    Ok(ValorantParseOutcome {
        bindings,
        entries,
        warnings,
    })
}

/// Valorant 动作名 → (中文标签, 分类)。
pub fn valorant_action_meta(name: &str) -> (String, ActionCategory) {
    let key = norm_name(name);
    let (label, category) = match key.as_str() {
        "moveforward" => ("前进", ActionCategory::MoveForward),
        "movebackward" | "moveback" => ("后退", ActionCategory::MoveBack),
        "moveleft" => ("左移", ActionCategory::MoveLeft),
        "moveright" => ("右移", ActionCategory::MoveRight),
        "jump" => ("跳跃", ActionCategory::Jump),
        "crouch" | "duck" => ("蹲下", ActionCategory::Crouch),
        "walk" | "sprint" => ("慢走", ActionCategory::Sprint),
        "primaryfire" | "fire" => ("开火", ActionCategory::PrimaryFire),
        "altfire" | "secondaryfire" | "aim" => ("瞄准", ActionCategory::SecondaryAim),
        "reload" => ("换弹", ActionCategory::Reload),
        "use" | "interact" => ("交互", ActionCategory::Interact),
        "ability1" | "skill1" => ("技能 1", ActionCategory::Skill1),
        "ability2" | "skill2" => ("技能 2", ActionCategory::Skill2),
        "ability3" | "skill3" => ("技能 3", ActionCategory::Skill3),
        "ultimate" => ("终极技能", ActionCategory::Ultimate),
        "equipprimary" => ("主武器", ActionCategory::WeaponSwitch),
        "equipsecondary" => ("副武器", ActionCategory::WeaponSwitch),
        "equipmelee" => ("近战武器", ActionCategory::WeaponSwitch),
        "equipspike" | "spike" => ("装备爆能器", ActionCategory::Item),
        "dropitem" | "drop" => ("丢弃物品", ActionCategory::Item),
        "inspect" => ("检视武器", ActionCategory::Other),
        "showinventory" | "inventory" | "buymenu" => ("商店 / 背包", ActionCategory::Inventory),
        "map" | "showmap" => ("地图", ActionCategory::Inventory),
        "showscoreboard" | "scoreboard" => ("计分板", ActionCategory::Inventory),
        "pushtotalk" | "voicetalk" => ("语音", ActionCategory::Comms),
        "teampushtotalk" | "teamvoice" => ("队伍语音", ActionCategory::Comms),
        "ping" => ("标记", ActionCategory::Comms),
        "nextweapon" => ("下一把武器", ActionCategory::WeaponSwitch),
        "prevweapon" => ("上一把武器", ActionCategory::WeaponSwitch),
        "spray" => ("喷漆", ActionCategory::Comms),
        "emotemenu" | "emote" => ("表情", ActionCategory::Comms),
        _ => ("", ActionCategory::Other),
    };
    if !label.is_empty() {
        return (label.to_string(), category);
    }
    let label = humanize_identifier(name);
    let lower = name.to_ascii_lowercase();
    let category = if lower.contains("move") || lower.contains("forward") {
        ActionCategory::MoveForward
    } else if lower.contains("jump") {
        ActionCategory::Jump
    } else if lower.contains("crouch") {
        ActionCategory::Crouch
    } else if lower.contains("fire") || lower.contains("attack") {
        ActionCategory::PrimaryFire
    } else if lower.contains("reload") {
        ActionCategory::Reload
    } else if lower.contains("ability") || lower.contains("skill") {
        ActionCategory::Skill1
    } else if lower.contains("ultimate") {
        ActionCategory::Ultimate
    } else if lower.contains("equip") || lower.contains("weapon") {
        ActionCategory::WeaponSwitch
    } else if lower.contains("chat") || lower.contains("voice") || lower.contains("ping") {
        ActionCategory::Comms
    } else if lower.contains("map") || lower.contains("buy") {
        ActionCategory::Inventory
    } else {
        ActionCategory::Other
    };
    (
        if label.is_empty() {
            name.to_string()
        } else {
            label
        },
        category,
    )
}

/// 内置 Valorant 默认键位：(动作名, 中文标签, 分类, 默认键名)。
#[allow(clippy::type_complexity)]
const VALORANT_DEFAULTS: &[(&str, &str, ActionCategory, &str)] = &[
    ("MoveForward", "前进", ActionCategory::MoveForward, "W"),
    ("MoveBackward", "后退", ActionCategory::MoveBack, "S"),
    ("MoveLeft", "左移", ActionCategory::MoveLeft, "A"),
    ("MoveRight", "右移", ActionCategory::MoveRight, "D"),
    ("Jump", "跳跃", ActionCategory::Jump, "Space"),
    ("Crouch", "蹲下", ActionCategory::Crouch, "LeftControl"),
    ("Walk", "慢走", ActionCategory::Sprint, "LeftShift"),
    (
        "PrimaryFire",
        "开火",
        ActionCategory::PrimaryFire,
        "LeftMouseButton",
    ),
    (
        "AltFire",
        "瞄准",
        ActionCategory::SecondaryAim,
        "RightMouseButton",
    ),
    ("Reload", "换弹", ActionCategory::Reload, "R"),
    ("Use", "交互", ActionCategory::Interact, "F"),
    ("Ability1", "技能 1", ActionCategory::Skill1, "C"),
    ("Ability2", "技能 2", ActionCategory::Skill2, "Q"),
    ("Ability3", "技能 3", ActionCategory::Skill3, "E"),
    ("Ultimate", "终极技能", ActionCategory::Ultimate, "X"),
    (
        "EquipPrimary",
        "主武器",
        ActionCategory::WeaponSwitch,
        "One",
    ),
    (
        "EquipSecondary",
        "副武器",
        ActionCategory::WeaponSwitch,
        "Two",
    ),
    (
        "EquipMelee",
        "近战武器",
        ActionCategory::WeaponSwitch,
        "Three",
    ),
    ("EquipSpike", "装备爆能器", ActionCategory::Item, "Four"),
    ("DropItem", "丢弃物品", ActionCategory::Item, "G"),
    ("Inspect", "检视武器", ActionCategory::Other, "Y"),
    (
        "ShowInventory",
        "商店 / 背包",
        ActionCategory::Inventory,
        "B",
    ),
    ("Map", "地图", ActionCategory::Inventory, "M"),
    ("ShowScoreboard", "计分板", ActionCategory::Inventory, "Tab"),
    ("PushToTalk", "语音", ActionCategory::Comms, "V"),
    ("TeamPushToTalk", "队伍语音", ActionCategory::Comms, "U"),
    ("Ping", "标记", ActionCategory::Comms, "MiddleMouseButton"),
    (
        "NextWeapon",
        "下一把武器",
        ActionCategory::WeaponSwitch,
        "MouseScrollDown",
    ),
    (
        "PrevWeapon",
        "上一把武器",
        ActionCategory::WeaponSwitch,
        "MouseScrollUp",
    ),
    ("Spray", "喷漆", ActionCategory::Comms, "T"),
];

// ---------------------------------------------------------------------------
// 发现
// ---------------------------------------------------------------------------

fn collect_backup_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if path
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("BackupKeybinds.json"))
                .unwrap_or(false)
            {
                out.push(path);
            }
        } else if ft.is_dir() && depth < MAX_SCAN_DEPTH {
            collect_backup_files(&path, depth + 1, out);
        }
    }
}

/// 脱敏配置路径：`...\Saved\Config\<账号目录>\WindowsClient\BackupKeybinds.json` 中的账号目录
/// 替换为 `<redacted>`。该目录名由 Riot 客户端按账号生成，可能是账号相关的 UUID，不写入档案。
/// 自定义根目录下没有 `Config`/`WindowsClient` 层级时原样返回。
pub fn sanitized_config_path(path: &Path) -> String {
    use std::path::Component;
    let comps: Vec<Component<'_>> = path.components().collect();
    let normal = |i: usize| -> Option<String> {
        match comps.get(i) {
            Some(Component::Normal(s)) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        }
    };
    let mut redact: Vec<usize> = Vec::new();
    let mut saw_windows_client = false;
    for i in 0..comps.len() {
        if let Some(name) = normal(i)
            && name.eq_ignore_ascii_case("WindowsClient")
        {
            saw_windows_client = true;
            if i > 0
                && let Some(prev) = normal(i - 1)
                && !prev.eq_ignore_ascii_case("Config")
                && !prev.eq_ignore_ascii_case("Saved")
            {
                redact.push(i - 1);
            }
        }
    }
    if !saw_windows_client {
        for i in 0..comps.len() {
            if normal(i)
                .map(|n| n.eq_ignore_ascii_case("Config"))
                .unwrap_or(false)
                && let Some(next) = normal(i + 1)
                && !next.eq_ignore_ascii_case("WindowsClient")
            {
                redact.push(i + 1);
            }
        }
    }
    let mut out = PathBuf::new();
    for (i, comp) in comps.iter().enumerate() {
        if redact.contains(&i) {
            out.push("<redacted>");
        } else {
            out.push(comp.as_os_str());
        }
    }
    path_string(&out)
}

fn newest_file(files: &[PathBuf]) -> Option<PathBuf> {
    let mut scored: Vec<(i64, String, PathBuf)> = files
        .iter()
        .map(|p| {
            let ts = std::fs::metadata(p)
                .ok()
                .and_then(|m| file_mtime_ts(&m))
                .unwrap_or(i64::MIN);
            (ts, path_string(p).to_ascii_lowercase(), p.clone())
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    scored.into_iter().next().map(|(_, _, p)| p)
}

/// 在给定配置根目录（通常是 `...\VALORANT\Saved\Config`）中查找最新的 BackupKeybinds.json。
pub fn find_newest_backup_keybinds(config_root: &Path) -> Option<PathBuf> {
    let mut files = Vec::new();
    collect_backup_files(config_root, 0, &mut files);
    newest_file(&files)
}

/// 发现并解析 Valorant 键位档案。
pub(crate) fn discover(
    env: &ScanEnv,
    _exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Option<GameProfile> {
    let mut roots: Vec<PathBuf> = vec![
        env.local_app_data
            .join("VALORANT")
            .join("Saved")
            .join("Config"),
    ];
    for dir in custom_dirs {
        roots.push(dir.clone());
        roots.push(dir.join("VALORANT").join("Saved").join("Config"));
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for root in &roots {
        collect_backup_files(root, 0, &mut files);
    }
    files.sort();
    files.dedup();

    let Some(path) = newest_file(&files) else {
        return Some(crate::parsers::preset::preset_with_baseline(
            GAME_ID,
            DISPLAY_NAME,
            GENRE,
            valorant_default_bindings(),
            vec!["未找到 Valorant 本地键位配置（BackupKeybinds.json），已使用默认预设".to_string()],
        ));
    };

    let config_paths = vec![sanitized_config_path(&path)];
    let mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|m| file_mtime_ts(&m));
    match read_text_capped(&path, MAX_CONFIG_BYTES) {
        Ok(text) => {
            let config_hash = sha256_hex(&[text.as_bytes()]);
            match build_valorant_bindings(&text) {
                Ok(mut outcome) if outcome.entries > 0 => {
                    let mut warnings = Vec::new();
                    for w in outcome.warnings.drain(..) {
                        push_warning(&mut warnings, w);
                    }
                    Some(GameProfile {
                        game_id: GAME_ID.to_string(),
                        display_name: DISPLAY_NAME.to_string(),
                        genre: GENRE.to_string(),
                        source: ProfileSource::AutoParsed,
                        config_paths,
                        config_hash,
                        file_mtime_ts: mtime,
                        bindings: outcome.bindings,
                        warnings,
                    })
                }
                Ok(outcome) => {
                    let mut warnings = outcome.warnings;
                    push_warning(
                        &mut warnings,
                        "Valorant BackupKeybinds.json 中没有可用的 actionMappings，已使用默认预设",
                    );
                    Some(GameProfile {
                        game_id: GAME_ID.to_string(),
                        display_name: DISPLAY_NAME.to_string(),
                        genre: GENRE.to_string(),
                        source: ProfileSource::Unparsed {
                            reason: "BackupKeybinds.json 中没有 actionMappings 记录".to_string(),
                        },
                        config_paths,
                        config_hash,
                        file_mtime_ts: mtime,
                        bindings: valorant_default_bindings(),
                        warnings,
                    })
                }
                Err(err) => {
                    push_warning(&mut warnings_for_error(&err), err.clone());
                    Some(GameProfile {
                        game_id: GAME_ID.to_string(),
                        display_name: DISPLAY_NAME.to_string(),
                        genre: GENRE.to_string(),
                        source: ProfileSource::Unparsed {
                            reason: err.clone(),
                        },
                        config_paths,
                        config_hash,
                        file_mtime_ts: mtime,
                        bindings: valorant_default_bindings(),
                        warnings: vec![format!("Valorant 键位配置解析失败: {err}")],
                    })
                }
            }
        }
        Err(err) => {
            let safe_err = err.replace(&path_string(&path), &sanitized_config_path(&path));
            Some(GameProfile {
                game_id: GAME_ID.to_string(),
                display_name: DISPLAY_NAME.to_string(),
                genre: GENRE.to_string(),
                source: ProfileSource::Unparsed {
                    reason: format!("读取 Valorant BackupKeybinds.json 失败: {safe_err}"),
                },
                config_paths,
                config_hash: sha256_hex(&[]),
                file_mtime_ts: mtime,
                bindings: valorant_default_bindings(),
                warnings: vec![format!(
                    "读取 Valorant BackupKeybinds.json 失败: {safe_err}"
                )],
            })
        }
    }
}

fn warnings_for_error(err: &str) -> Vec<String> {
    vec![format!("Valorant 键位配置解析失败: {err}")]
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYBINDS: &str = r#"{
  "version": 1,
  "actionMappings": [
    {"name": "MoveForward", "bindIndex": 0, "key": "W"},
    {"name": "Jump", "bindIndex": 0, "key": "Mouse5"},
    {"name": "PrimaryFire", "bindIndex": 0, "key": "LeftMouseButton"},
    {"name": "Reload", "bindIndex": 0, "key": "R"},
    {"name": "Reload", "bindIndex": 1, "key": "Mouse4"},
    {"name": "Ability1", "bindIndex": 0, "key": "C", "characterName": "Jett"},
    {"name": "Ability1", "bindIndex": 0, "key": "Mouse4", "characterName": ""},
    {"name": "MoveBackward", "bindIndex": 0, "key": ""}
  ]
}"#;

    fn find<'a>(bindings: &'a [ActionBinding], id: &str, scope: Option<&str>) -> &'a ActionBinding {
        bindings
            .iter()
            .find(|b| b.action_id == id && b.scope.as_deref() == scope)
            .unwrap_or_else(|| panic!("缺少 {id} scope={scope:?}"))
    }

    #[test]
    fn sparse_override_and_scoped_character_binding() {
        let outcome = build_valorant_bindings(KEYBINDS).unwrap();
        assert_eq!(outcome.entries, 8);
        let bindings = &outcome.bindings;

        // 稀疏覆盖：未出现的动作保留默认值
        assert_eq!(find(bindings, "MoveLeft", None).tokens, vec![KEY_A]);
        assert_eq!(find(bindings, "MoveForward", None).tokens, vec![KEY_W]);
        assert_eq!(find(bindings, "MoveForward", None).label, "前进");
        assert_eq!(
            find(bindings, "MoveForward", None).category,
            ActionCategory::MoveForward
        );
        assert!(find(bindings, "MoveForward", None).is_default);
        // 覆盖：Jump 从 Space 改为 Mouse5(侧键2) → 非默认；PrimaryFire 保持默认
        let jump = find(bindings, "Jump", None);
        assert_eq!(jump.tokens, vec![MOUSE_BUTTON_5]);
        assert!(!jump.is_default);
        assert_eq!(jump.label, "跳跃");
        assert!(find(bindings, "PrimaryFire", None).is_default);
        assert!(find(bindings, "Reload", None).is_default);
        // bindIndex=1：独立条目，action_id 带 #1 后缀
        let reload2 = find(bindings, "Reload#1", None);
        assert_eq!(reload2.tokens, vec![MOUSE_BUTTON_4]);
        assert_eq!(reload2.label, "换弹");
        assert!(!reload2.is_default);

        // 全局 Ability1 被覆盖为 Mouse4；Jett 专属 Ability1 保留 C，scope 为 "Jett"
        let global_ability = find(bindings, "Ability1", None);
        assert_eq!(global_ability.tokens, vec![MOUSE_BUTTON_4]);
        assert_eq!(global_ability.label, "技能 1");
        assert_eq!(global_ability.category, ActionCategory::Skill1);
        assert!(!global_ability.is_default);
        let jett = find(bindings, "Ability1", Some("Jett"));
        assert_eq!(jett.tokens, vec![KEY_C]);
        assert!(!jett.is_default);
        // 空字符串 characterName 视作全局
        assert!(!bindings.iter().any(|b| b.scope.as_deref() == Some("")));

        // 显式空 key → 未绑定，覆盖默认的 MoveBackward=S
        let back = find(bindings, "MoveBackward", None);
        assert!(back.tokens.is_empty());
        assert!(!back.is_default);

        // 其它默认值仍在
        assert_eq!(find(bindings, "Ultimate", None).tokens, vec![KEY_X]);
        assert_eq!(find(bindings, "EquipPrimary", None).tokens, vec![KEY_1]);
        assert_eq!(find(bindings, "EquipPrimary", None).label, "主武器");
        assert_eq!(find(bindings, "PrimaryFire", None).tokens, vec![MOUSE_LEFT]);
        // 无未知键告警
        assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    }

    #[test]
    fn tolerant_nested_and_map_shaped_json_is_supported() {
        let json = r#"{
  "data": {
    "actionMappings": {
      "MoveForward": "Up",
      "Jump": [{"key": "Space"}, {"bindIndex": 1, "key": "LeftShift"}]
    },
    "characterMappings": [
      {"characterName": "Jett", "actionMappings": [{"name": "Ability2", "bindIndex": 0, "key": "Q"}]},
      {"characterName": "Raze", "actionMappings": {"Ability2": "E"}}
    ]
  },
  "characterMappings": {
    "Sova": {"actionMappings": [{"name": "Ability3", "key": "E"}]}
  }
}"#;
        let mappings = parse_backup_keybinds(json).unwrap();
        assert!(
            mappings
                .iter()
                .any(|m| m.name == "MoveForward" && m.key.as_deref() == Some("Up"))
        );
        assert!(mappings.iter().any(|m| m.name == "Jump"
            && m.bind_index == 1
            && m.key.as_deref() == Some("LeftShift")));
        assert!(mappings.iter().any(|m| m.name == "Ability2"
            && m.character.as_deref() == Some("Jett")
            && m.key.as_deref() == Some("Q")));
        assert!(mappings.iter().any(|m| m.name == "Ability2"
            && m.character.as_deref() == Some("Raze")
            && m.key.as_deref() == Some("E")));
        assert!(
            mappings
                .iter()
                .any(|m| m.name == "Ability3" && m.character.as_deref() == Some("Sova"))
        );

        let outcome = build_valorant_bindings(json).unwrap();
        let forward = find(&outcome.bindings, "MoveForward", None);
        assert_eq!(forward.tokens, vec![KEY_UP]);
        assert!(!forward.is_default);
        let jett = find(&outcome.bindings, "Ability2", Some("Jett"));
        assert_eq!(jett.tokens, vec![KEY_Q]);
        assert_eq!(jett.label, "技能 2");
        let raze = find(&outcome.bindings, "Ability2", Some("Raze"));
        assert_eq!(raze.tokens, vec![KEY_E]);
        // 全局 Ability2 默认值 Q 仍在（外层 characterMappings 不影响全局）
        assert_eq!(
            find(&outcome.bindings, "Ability2", None).tokens,
            vec![KEY_Q]
        );
        // Jump#1 来自映射数组的第二个元素
        assert_eq!(
            find(&outcome.bindings, "Jump#1", None).tokens,
            vec![KEY_LEFT_SHIFT]
        );

        // 转义 / 组合键 / 未知键
        let combo = r#"{"actionMappings":[{"name":"Test","key":"LeftShift+W"},{"name":"Bad","key":"NotARealKey"}]}"#;
        let outcome = build_valorant_bindings(combo).unwrap();
        let test = find(&outcome.bindings, "Test", None);
        assert_eq!(test.tokens, vec![KEY_W]);
        assert_eq!(test.modifiers, vec![KEY_LEFT_SHIFT]);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w.contains("无法识别的 Valorant 按键") && w.contains("NotARealKey"))
        );
    }

    #[test]
    fn defaults_invalid_json_and_empty_mappings_degrade_gracefully() {
        let defaults = valorant_default_bindings();
        assert_eq!(find(&defaults, "MoveForward", None).tokens, vec![KEY_W]);
        assert_eq!(find(&defaults, "Ability1", None).tokens, vec![KEY_C]);
        assert_eq!(find(&defaults, "Ultimate", None).tokens, vec![KEY_X]);
        assert_eq!(find(&defaults, "EquipMelee", None).tokens, vec![KEY_3]);
        assert_eq!(find(&defaults, "PrevWeapon", None).tokens, vec![WHEEL_UP]);
        assert!(defaults.iter().all(|b| b.is_default && b.scope.is_none()));

        assert!(build_valorant_bindings("{ not json").is_err());
        let empty = build_valorant_bindings("{}").unwrap();
        assert_eq!(empty.entries, 0);
        assert!(
            empty
                .warnings
                .iter()
                .any(|w| w.contains("没有 actionMappings"))
        );
        assert_eq!(empty.bindings.len(), defaults.len());
        assert_eq!(find(&empty.bindings, "Jump", None).tokens, vec![KEY_SPACE]);
    }

    #[test]
    fn discover_picks_newest_backup_keybinds_under_local_app_data() {
        let base = std::env::temp_dir().join(format!("hp_val_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let cfg_root = base.join("VALORANT").join("Saved").join("Config");
        let older = cfg_root
            .join("aaaa")
            .join("WindowsClient")
            .join("BackupKeybinds.json");
        let newer = cfg_root
            .join("bbbb")
            .join("WindowsClient")
            .join("BackupKeybinds.json");
        for p in [&older, &newer] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        }
        std::fs::write(
            &older,
            r#"{"actionMappings":[{"name":"Jump","bindIndex":0,"key":"J"}]}"#,
        )
        .unwrap();
        std::fs::write(&newer, KEYBINDS).unwrap();
        let set_time = |p: &Path, secs: u64| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
            )
            .unwrap();
        };
        set_time(&older, 1_700_000_100);
        set_time(&newer, 1_700_000_200);

        let env = ScanEnv::custom(base.join("user"), base.join("appdata"), base.clone());
        assert_eq!(
            find_newest_backup_keybinds(&cfg_root).as_deref(),
            Some(newer.as_path())
        );
        let profile = discover(&env, "", &[]).unwrap();
        assert_eq!(profile.game_id, "valorant");
        assert_eq!(profile.display_name, "Valorant");
        assert_eq!(profile.genre, "fps");
        assert_eq!(profile.source, ProfileSource::AutoParsed);
        // 账号目录（合成名 bbbb）必须脱敏，不能出现在 config_paths / 序列化输出中
        assert_eq!(profile.config_paths, vec![sanitized_config_path(&newer)]);
        assert!(profile.config_paths[0].contains("<redacted>"));
        assert!(!profile.config_paths[0].contains("bbbb"));
        assert!(!profile.config_paths[0].contains("aaaa"));
        let profile_json = serde_json::to_string(&profile).unwrap();
        assert!(!profile_json.contains("bbbb"));
        assert!(!profile_json.contains("aaaa"));
        assert_eq!(profile.file_mtime_ts, Some(1_700_000_200));
        assert_eq!(profile.config_hash.len(), 64);
        assert_eq!(
            find(&profile.bindings, "Jump", None).tokens,
            vec![MOUSE_BUTTON_5]
        );
        assert!(profile.warnings.is_empty(), "{:?}", profile.warnings);

        // 没有配置 → 预设 + warning
        let empty_env = ScanEnv::custom(base.join("u2"), base.join("a2"), base.join("l2_empty"));
        let fallback = discover(&empty_env, "", &[]).unwrap();
        assert_eq!(fallback.source, ProfileSource::Preset);
        assert!(fallback.config_paths.is_empty());
        assert!(
            fallback
                .warnings
                .iter()
                .any(|w| w.contains("已使用默认预设"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
