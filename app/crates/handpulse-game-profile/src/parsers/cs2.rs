//! Counter-Strike 2 键位解析（Valve KeyValues / VDF）。
//!
//! 基线：`<CS2 安装目录>/game/csgo/cfg/user_keys_default.vcfg`；
//! 用户覆盖：各 Steam 账号目录下最新的
//! `userdata/<id>/730/local/cfg/cs2_user_keys_0_slot0.vcfg`（按文件 mtime 选最新，**不保存、不记录**
//! SteamID；`config_paths` 只包含原始文件路径）。
//!
//! 兼容两种 vcfg 形状：
//! - 扁平：`"bindings" { "MOUSE1" "+attack" ... }`（2023 早期 CS2）；
//! - 嵌套：`"bindings" { "mouse" { "button0" { "command" "+attack" "binding" "MOUSE1" } } }`。
//!
//! 合并语义（键级稀疏覆盖）：
//! - slot 文件里出现的每个键先从基线中移除；
//! - 命令为 `<unbound>` → 该键变成未绑定；原先独占它的动作保留为空绑定；
//! - 命令支持 `;` 分隔的多条（如 `+jump; +duck`）→ 该键同时加入每个动作；
//! - 基线里没被 slot 提到的键/动作保持不变。

use std::path::{Path, PathBuf};

use crate::key_normalizer::{KeyResolution, normalize_source_key};
use crate::model::*;
use crate::parsers::{make_binding, push_warning};
use crate::scanner::ScanEnv;
use crate::util::{
    file_mtime_ts, humanize_identifier, path_string, read_text_capped, same_token_set, sha256_hex,
};

pub const GAME_ID: &str = "cs2";
pub const DISPLAY_NAME: &str = "Counter-Strike 2";
pub const GENRE: &str = "fps";
pub const STEAM_APPID: u32 = 730;
pub const DEFAULT_BASELINE_FILE: &str = "user_keys_default.vcfg";
pub const SLOT0_FILE: &str = "cs2_user_keys_0_slot0.vcfg";

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Valve KeyValues (VDF) 解析
// ---------------------------------------------------------------------------

/// VDF 节点：字符串或有序对象（保留顺序与重复键）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Str(String),
    Object(Vec<(String, VdfValue)>),
}

impl VdfValue {
    /// 若为字符串返回其内容。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            Self::Object(_) => None,
        }
    }

    /// 若为对象返回其条目。
    pub fn as_object(&self) -> Option<&[(String, VdfValue)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            Self::Str(_) => None,
        }
    }

    /// 在对象中按名字（大小写不敏感）取第一个匹配的条目值。
    pub fn get(&self, key: &str) -> Option<&VdfValue> {
        let Self::Object(entries) = self else {
            return None;
        };
        entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }
}

impl std::fmt::Display for VdfValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Str(s) => f.write_str(s),
            Self::Object(entries) => write!(f, "{{ {} entries }}", entries.len()),
        }
    }
}

/// VDF 解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VdfError {
    pub message: String,
}

impl VdfError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for VdfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VdfError {}

enum VdfToken {
    Str(String),
    Open,
    Close,
}

fn tokenize_vdf(text: &str) -> Result<Vec<VdfToken>, VdfError> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '{' {
            tokens.push(VdfToken::Open);
            i += 1;
            continue;
        }
        if c == '}' {
            tokens.push(VdfToken::Close);
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    let next = chars[i + 1];
                    match next {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        'r' => s.push('\r'),
                        other => s.push(other),
                    }
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    closed = true;
                    break;
                }
                s.push(ch);
                i += 1;
            }
            if !closed {
                return Err(VdfError::new("VDF 字符串引号未闭合"));
            }
            tokens.push(VdfToken::Str(s));
            continue;
        }
        // 未加引号的 token（容错：部分手写 VDF 省略引号）。
        let mut s = String::new();
        while i < chars.len() {
            let ch = chars[i];
            if ch.is_whitespace() || ch == '{' || ch == '}' {
                break;
            }
            if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                break;
            }
            s.push(ch);
            i += 1;
        }
        if !s.is_empty() {
            tokens.push(VdfToken::Str(s));
        }
    }
    Ok(tokens)
}

struct VdfParser {
    tokens: Vec<VdfToken>,
    pos: usize,
}

impl VdfParser {
    fn parse_object(&mut self, in_block: bool) -> Result<Vec<(String, VdfValue)>, VdfError> {
        let mut entries: Vec<(String, VdfValue)> = Vec::new();
        while self.pos < self.tokens.len() {
            match &self.tokens[self.pos] {
                VdfToken::Close => {
                    if in_block {
                        self.pos += 1;
                        return Ok(entries);
                    }
                    return Err(VdfError::new("VDF 出现多余的 '}'"));
                }
                VdfToken::Open => return Err(VdfError::new("VDF 块缺少键名")),
                VdfToken::Str(key) => {
                    let key = key.clone();
                    self.pos += 1;
                    match self.tokens.get(self.pos) {
                        Some(VdfToken::Open) => {
                            self.pos += 1;
                            let object = self.parse_object(true)?;
                            entries.push((key, VdfValue::Object(object)));
                        }
                        Some(VdfToken::Str(value)) => {
                            let value = value.clone();
                            self.pos += 1;
                            entries.push((key, VdfValue::Str(value)));
                        }
                        Some(VdfToken::Close) => {
                            return Err(VdfError::new(format!("VDF 键 \"{key}\" 缺少值")));
                        }
                        None => {
                            return Err(VdfError::new(format!("VDF 键 \"{key}\" 缺少值")));
                        }
                    }
                }
            }
        }
        if in_block {
            Err(VdfError::new("VDF 块缺少 '}'"))
        } else {
            Ok(entries)
        }
    }
}

/// 解析 VDF 文本为根对象（宽松：支持嵌套块、引号/转义、未加引号和 `//` 注释）。
pub fn parse_vdf(text: &str) -> Result<VdfValue, VdfError> {
    let tokens = tokenize_vdf(text)?;
    let mut parser = VdfParser { tokens, pos: 0 };
    let entries = parser.parse_object(false)?;
    Ok(VdfValue::Object(entries))
}

fn obj_get_str<'a>(entries: &'a [(String, VdfValue)], names: &[&str]) -> Option<&'a str> {
    for (key, value) in entries {
        if names.iter().any(|n| key.eq_ignore_ascii_case(n))
            && let Some(s) = value.as_str()
        {
            return Some(s);
        }
    }
    None
}

fn find_named<'a>(value: &'a VdfValue, name: &str) -> Option<&'a VdfValue> {
    let VdfValue::Object(entries) = value else {
        return None;
    };
    for (key, child) in entries {
        if key.eq_ignore_ascii_case(name) {
            return Some(child);
        }
    }
    for (_, child) in entries {
        if let Some(found) = find_named(child, name) {
            return Some(found);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// vcfg → 绑定条目
// ---------------------------------------------------------------------------

/// 从 vcfg 提取出的一条键位条目（尚未与基线合并）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cs2BindEntry {
    /// 原始按键名（`MOUSE1`、`W`、`SPACE`、`MWHEELUP`…）。
    pub key: String,
    /// 原始命令文本（可能是 `<unbound>` 或 `a; b`）。
    pub raw_command: String,
    /// 拆分后的命令列表（`;` 分隔）；`<unbound>` 时为空。
    pub commands: Vec<String>,
    /// 是否为 `<unbound>`（或空命令）。
    pub unbound: bool,
    pub description: Option<String>,
    pub default_command: Option<String>,
}

/// 从已解析的 VDF 配置提取全部键位条目（扁平与嵌套格式皆可）。
pub fn cs2_bind_entries(config: &VdfValue) -> Vec<Cs2BindEntry> {
    let mut out = Vec::new();
    if let Some(bindings) = find_named(config, "bindings")
        && let VdfValue::Object(entries) = bindings
    {
        collect_bindings(entries, &mut out);
        return out;
    }
    // 容错：没有 bindings 包装层时直接扫描根对象。
    if let VdfValue::Object(entries) = config {
        collect_bindings(entries, &mut out);
    }
    out
}

fn collect_bindings(entries: &[(String, VdfValue)], out: &mut Vec<Cs2BindEntry>) {
    for (name, value) in entries {
        match value {
            VdfValue::Str(command) => out.push(make_entry(name, command, None, None)),
            VdfValue::Object(obj) => {
                if let Some(command) = obj_get_str(obj, &["command", "cmd", "bindcommand", "value"])
                {
                    let key = match obj_get_str(
                        obj,
                        &[
                            "binding",
                            "bind",
                            "key",
                            "keyname",
                            "key_name",
                            "keyboardkey",
                            "button",
                        ],
                    ) {
                        Some(k) if !k.trim().is_empty() => k.to_string(),
                        _ => {
                            if looks_generated_key_name(name) {
                                continue;
                            }
                            name.clone()
                        }
                    };
                    let description =
                        obj_get_str(obj, &["description", "desc"]).map(str::to_string);
                    let default_command =
                        obj_get_str(obj, &["default", "defaultcommand"]).map(str::to_string);
                    out.push(make_entry(&key, command, description, default_command));
                } else {
                    // 分组层（mouse/keyboard/...）
                    collect_bindings(obj, out);
                }
            }
        }
    }
}

fn looks_generated_key_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    for prefix in ["key", "button", "slot", "bind", "mouse"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let rest = rest.trim_start_matches('_');
            if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn make_entry(
    key: &str,
    raw_command: &str,
    description: Option<String>,
    default_command: Option<String>,
) -> Cs2BindEntry {
    let raw = raw_command.trim().to_string();
    let lower = raw.to_ascii_lowercase();
    let unbound = raw.is_empty() || lower == "<unbound>" || lower == "unbound" || lower == "none";
    let commands: Vec<String> = if unbound {
        Vec::new()
    } else {
        raw.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    Cs2BindEntry {
        key: key.trim().trim_matches('"').to_string(),
        raw_command: raw,
        commands,
        unbound,
        description,
        default_command: default_command.map(|s| s.trim().to_string()),
    }
}

/// 解析 vcfg 文本并提取条目。
pub fn parse_cs2_bind_entries(text: &str) -> Result<Vec<Cs2BindEntry>, VdfError> {
    let config = parse_vdf(text)?;
    Ok(cs2_bind_entries(&config))
}

// ---------------------------------------------------------------------------
// 文本级构建 / 合并
// ---------------------------------------------------------------------------

/// CS2 文本解析/合并结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cs2ParseOutcome {
    pub bindings: Vec<ActionBinding>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct Acc {
    action_id: String,
    label: String,
    category: ActionCategory,
    tokens: Vec<TokenId>,
}

struct AccSet {
    items: Vec<Acc>,
}

impl AccSet {
    fn from_bindings(bindings: &[ActionBinding]) -> Self {
        let items = bindings
            .iter()
            .map(|b| Acc {
                action_id: b.action_id.clone(),
                label: b.label.clone(),
                category: b.category,
                tokens: b.tokens.clone(),
            })
            .collect();
        Self { items }
    }

    fn find_or_push(&mut self, command: &str) -> usize {
        if let Some(idx) = self.items.iter().position(|a| a.action_id == command) {
            return idx;
        }
        let (label, category) = cs2_action_meta(command);
        self.items.push(Acc {
            action_id: command.to_string(),
            label,
            category,
            tokens: Vec::new(),
        });
        self.items.len() - 1
    }

    fn apply_entry(&mut self, entry: &Cs2BindEntry, warnings: &mut Vec<String>) -> bool {
        let key_raw = entry.key.trim();
        if key_raw.is_empty() {
            return false;
        }
        let token = match cs2_key_token(key_raw) {
            KeyResolution::Bound(token) => Some(token),
            KeyResolution::Unbound => None,
            KeyResolution::Unknown => {
                if !entry.unbound {
                    push_warning(
                        warnings,
                        format!("无法识别的 CS2 按键: {key_raw}（已跳过）"),
                    );
                }
                return false;
            }
        };
        // 该键先脱离所有现有动作（同一物理键只触发新命令）。
        if let Some(token) = token {
            for item in &mut self.items {
                if item.tokens.contains(&token) {
                    item.tokens.retain(|t| *t != token);
                }
            }
        }
        if entry.unbound {
            return true;
        }
        for raw_command in &entry.commands {
            let command = canonical_command(raw_command);
            if command.is_empty() {
                continue;
            }
            let idx = self.find_or_push(&command);
            if let Some(token) = token {
                let tokens = &mut self.items[idx].tokens;
                if !tokens.contains(&token) {
                    tokens.push(token);
                }
            }
        }
        true
    }

    /// `baseline = None` 时表示正在构建基线本身（非空即默认）。
    fn finish(&self, baseline: Option<&[ActionBinding]>) -> Vec<ActionBinding> {
        self.items
            .iter()
            .map(|item| {
                let is_default = match baseline {
                    Some(base) => base
                        .iter()
                        .find(|b| b.action_id == item.action_id)
                        .map(|b| same_token_set(&b.tokens, &item.tokens))
                        .unwrap_or(false),
                    None => !item.tokens.is_empty(),
                };
                make_binding(
                    item.action_id.clone(),
                    item.label.clone(),
                    item.category,
                    item.tokens.clone(),
                    Vec::new(),
                    None,
                    is_default,
                )
            })
            .collect()
    }
}

/// CS2 内置默认键位（基线文件缺失时使用）。
pub fn cs2_default_bindings() -> Vec<ActionBinding> {
    let mut acc = AccSet { items: Vec::new() };
    let mut warnings = Vec::new();
    for (command, key) in CS2_BUILTIN_DEFAULTS {
        let entry = make_entry(key, command, None, None);
        acc.apply_entry(&entry, &mut warnings);
    }
    acc.finish(None)
}

/// 解析基线与 slot0 文本并合并（纯文本入口，便于单测）。
///
/// - `baseline_vcfg = None` → 使用内置默认键位；
/// - `slot_vcfg = None` → 只返回基线；
/// - 返回 `Err` 仅当提供的 VDF 文本本身无法解析。
pub fn parse_cs2_texts(
    baseline_vcfg: Option<&str>,
    slot_vcfg: Option<&str>,
) -> Result<Cs2ParseOutcome, VdfError> {
    let mut warnings = Vec::new();
    let baseline_bindings: Vec<ActionBinding> = match baseline_vcfg {
        Some(text) => {
            let root = parse_vdf(text)?;
            let entries = cs2_bind_entries(&root);
            let mut baseline_acc = AccSet { items: Vec::new() };
            for entry in &entries {
                baseline_acc.apply_entry(entry, &mut warnings);
            }
            baseline_acc.finish(None)
        }
        None => cs2_default_bindings(),
    };
    let mut acc = AccSet::from_bindings(&baseline_bindings);
    if let Some(text) = slot_vcfg {
        let root = parse_vdf(text)?;
        let entries = cs2_bind_entries(&root);
        if entries.is_empty() {
            push_warning(&mut warnings, "CS2 键位文件为空或没有 bindings 段");
        }
        for entry in &entries {
            acc.apply_entry(entry, &mut warnings);
        }
    }
    let bindings = acc.finish(Some(&baseline_bindings));
    Ok(Cs2ParseOutcome { bindings, warnings })
}

fn canonical_command(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('-') {
        let mut chars = rest.chars();
        if let Some(first) = chars.next()
            && first.is_ascii_alphabetic()
        {
            // `-jump` 是 `+jump` 的松开半程，归并到同一动作。
            return format!("+{rest}");
        }
    }
    trimmed.to_string()
}

fn cs2_key_token(raw: &str) -> KeyResolution {
    match normalize_source_key(raw) {
        KeyResolution::Unknown => {
            let t = raw.trim().trim_matches('"');
            let lower = t.to_ascii_lowercase();
            for prefix in ["key_", "key.", "keyboard_", "keyboard.", "mouse_", "mouse."] {
                if let Some(rest) = lower.strip_prefix(prefix)
                    && !rest.is_empty()
                {
                    return normalize_source_key(rest);
                }
            }
            KeyResolution::Unknown
        }
        other => other,
    }
}

/// CS2 命令 → (中文标签, 分类)。
pub fn cs2_action_meta(command: &str) -> (String, ActionCategory) {
    let lower = command.trim().to_ascii_lowercase();
    let (label, category) = match lower.as_str() {
        "+forward" => ("前进", ActionCategory::MoveForward),
        "+back" => ("后退", ActionCategory::MoveBack),
        "+moveleft" => ("左移", ActionCategory::MoveLeft),
        "+moveright" => ("右移", ActionCategory::MoveRight),
        "+jump" => ("跳跃", ActionCategory::Jump),
        "+duck" => ("蹲下", ActionCategory::Crouch),
        "+sprint" => ("疾跑", ActionCategory::Sprint),
        "+walk" => ("慢走", ActionCategory::Sprint),
        "+attack" => ("开火", ActionCategory::PrimaryFire),
        "+attack2" => ("次要攻击", ActionCategory::SecondaryAim),
        "+reload" => ("换弹", ActionCategory::Reload),
        "+use" => ("交互", ActionCategory::Interact),
        "+voicerecord" => ("语音", ActionCategory::Comms),
        "+lookatweapon" => ("检视武器", ActionCategory::Other),
        "+showscores" => ("计分板", ActionCategory::Inventory),
        "+spray_menu" => ("喷漆菜单", ActionCategory::Comms),
        "player_ping" => ("标记", ActionCategory::Comms),
        "toggleconsole" => ("控制台", ActionCategory::System),
        "buy" | "buymenu" => ("购买菜单", ActionCategory::Inventory),
        "drop" => ("丢弃武器", ActionCategory::Item),
        "radio" | "radio1" | "radio2" | "radio3" => ("无线电", ActionCategory::Comms),
        "lastinv" => ("上一把武器", ActionCategory::WeaponSwitch),
        "invnext" | "invprev" => ("切换武器", ActionCategory::WeaponSwitch),
        "slot1" => ("主武器", ActionCategory::WeaponSwitch),
        "slot2" => ("副武器", ActionCategory::WeaponSwitch),
        "slot3" => ("近战武器", ActionCategory::WeaponSwitch),
        "slot4" => ("投掷物", ActionCategory::Item),
        "slot5" => ("C4 / 炸弹", ActionCategory::Item),
        "slot6" => ("武器槽 6", ActionCategory::WeaponSwitch),
        "slot7" => ("武器槽 7", ActionCategory::WeaponSwitch),
        "slot8" => ("武器槽 8", ActionCategory::WeaponSwitch),
        "slot9" => ("武器槽 9", ActionCategory::WeaponSwitch),
        "slot10" => ("武器槽 10", ActionCategory::WeaponSwitch),
        "slot11" => ("工具", ActionCategory::Item),
        "slot12" => ("装备槽 12", ActionCategory::Item),
        _ => ("", ActionCategory::Other),
    };
    if !label.is_empty() {
        return (label.to_string(), category);
    }
    if let Some(rest) = lower.strip_prefix("use ") {
        return (format!("使用 {}", rest.trim()), ActionCategory::Other);
    }
    if let Some(rest) = lower.strip_prefix("slot")
        && rest.chars().all(|c| c.is_ascii_digit())
        && !rest.is_empty()
    {
        return (format!("武器槽 {rest}"), ActionCategory::WeaponSwitch);
    }
    let category = if lower.starts_with("toggle")
        || lower.starts_with("cl_")
        || lower.starts_with("r_")
        || lower.starts_with("exec")
        || lower.starts_with("bind")
        || lower.starts_with("say")
        || lower.starts_with("echo")
    {
        ActionCategory::System
    } else {
        ActionCategory::Other
    };
    (humanize_identifier(command), category)
}

/// 内置 CS2 默认键位：(命令, 按键)。
const CS2_BUILTIN_DEFAULTS: &[(&str, &str)] = &[
    ("+forward", "W"),
    ("+back", "S"),
    ("+moveleft", "A"),
    ("+moveright", "D"),
    ("+jump", "SPACE"),
    ("+duck", "LCTRL"),
    ("+walk", "LSHIFT"),
    ("+attack", "MOUSE1"),
    ("+attack2", "MOUSE2"),
    ("+reload", "R"),
    ("+use", "E"),
    ("+voicerecord", "V"),
    ("+lookatweapon", "F"),
    ("+showscores", "TAB"),
    ("+spray_menu", "T"),
    ("slot1", "1"),
    ("slot2", "2"),
    ("slot3", "3"),
    ("slot4", "4"),
    ("slot5", "5"),
    ("drop", "G"),
    ("buy", "B"),
    ("toggleconsole", "`"),
    ("player_ping", "MOUSE3"),
];

// ---------------------------------------------------------------------------
// Steam 目录与发现
// ---------------------------------------------------------------------------

fn parse_library_folders(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = read_text_capped(path, 2 * 1024 * 1024) else {
        return Vec::new();
    };
    let Ok(root) = parse_vdf(&text) else {
        return Vec::new();
    };
    let Some(VdfValue::Object(entries)) = root.get("libraryfolders") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, value) in entries {
        match value {
            VdfValue::Str(s) if !key.is_empty() && key.chars().all(|c| c.is_ascii_digit()) => {
                out.push(PathBuf::from(s));
            }
            VdfValue::Object(obj) => {
                if let Some(p) = obj_get_str(obj, &["path"]) {
                    out.push(PathBuf::from(p));
                }
            }
            _ => {}
        }
    }
    out
}

/// 计算 Steam 库根目录（每个根都直接包含 `steamapps`）。
///
/// 来源：`env.steam_roots`、exe 路径祖先、`custom_dirs`，并展开各根的 `libraryfolders.vdf`。
pub(crate) fn steam_library_roots(
    env: &ScanEnv,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = env.steam_roots.clone();

    let exe = exe_path.trim();
    if !exe.is_empty()
        && let Some(parent) = Path::new(exe).parent()
    {
        for anc in parent.ancestors().take(10) {
            let name = anc
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            if name == "steamapps" {
                if let Some(root) = anc.parent() {
                    roots.push(root.to_path_buf());
                }
            } else if anc.join("steamapps").is_dir()
                || anc.join("Steam.exe").is_file()
                || anc.join("steam.exe").is_file()
            {
                roots.push(anc.to_path_buf());
            }
        }
    }
    for dir in custom_dirs {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name == "steamapps" {
            if let Some(root) = dir.parent() {
                roots.push(root.to_path_buf());
            }
        } else if dir.join("steamapps").is_dir()
            || dir.join("Steam.exe").is_file()
            || dir.join("steam.exe").is_file()
        {
            roots.push(dir.clone());
        }
    }

    let mut libraries: Vec<PathBuf> = Vec::new();
    let push_unique = |libs: &mut Vec<PathBuf>, p: PathBuf| {
        if p.is_dir() && !libs.iter().any(|x| path_key(x) == path_key(&p)) {
            libs.push(p);
        }
    };
    let mut pending: Vec<PathBuf> = Vec::new();
    for root in &roots {
        if !root.is_dir() {
            continue;
        }
        push_unique(&mut libraries, root.clone());
        pending.extend(parse_library_folders(
            &root.join("steamapps").join("libraryfolders.vdf"),
        ));
    }
    // 展开后的库目录本身也当作库（其下直接是 steamapps）。
    for lib in pending {
        push_unique(&mut libraries, lib);
    }
    libraries
}

fn path_key(path: &Path) -> String {
    path_string(path).replace('/', "\\").to_ascii_lowercase()
}

/// 把路径中的 `userdata/<Steam 账号目录>/...` 账号目录替换为 `<redacted>`。
///
/// 只用于写入 `GameProfile.config_paths` / 错误信息；文件读取仍使用真实路径。
/// 这样档案与日志中不会出现 SteamID 或任何账号目录名。
pub fn sanitized_config_path(path: &Path) -> String {
    use std::path::Component;
    let mut out = PathBuf::new();
    let mut redact_next = false;
    for comp in path.components() {
        match comp {
            Component::Normal(part) => {
                if redact_next {
                    out.push("<redacted>");
                    redact_next = false;
                } else {
                    out.push(part);
                    if part.to_string_lossy().eq_ignore_ascii_case("userdata") {
                        redact_next = true;
                    }
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    path_string(&out)
}

fn find_install_dir_from_manifest(library: &Path) -> Option<PathBuf> {
    let acf = library.join("steamapps").join("appmanifest_730.acf");
    let text = read_text_capped(&acf, 2 * 1024 * 1024).ok()?;
    let root = parse_vdf(&text).ok()?;
    let state = root.get("AppState")?;
    let installdir = state.get("installdir")?.as_str()?.trim();
    if installdir.is_empty() {
        None
    } else {
        Some(library.join("steamapps").join("common").join(installdir))
    }
}

fn cs2_cfg_dirs(env: &ScanEnv, exe_path: &str, custom_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |d: PathBuf| {
        if d.is_dir() && !dirs.iter().any(|x| path_key(x) == path_key(&d)) {
            dirs.push(d);
        }
    };

    let exe = exe_path.trim();
    if !exe.is_empty()
        && let Some(parent) = Path::new(exe).parent()
    {
        for anc in parent.ancestors().take(10) {
            push(anc.join("game").join("csgo").join("cfg"));
            push(anc.join("csgo").join("cfg"));
            push(anc.join("cfg"));
            if anc
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("cfg"))
                .unwrap_or(false)
            {
                push(anc.to_path_buf());
            }
        }
    }

    let libraries = steam_library_roots(env, exe_path, custom_dirs);
    for library in &libraries {
        for game_dir in [
            library
                .join("steamapps")
                .join("common")
                .join("Counter-Strike Global Offensive"),
            library
                .join("steamapps")
                .join("common")
                .join("Counter-Strike 2"),
        ] {
            push(game_dir.join("game").join("csgo").join("cfg"));
        }
        if let Some(install) = find_install_dir_from_manifest(library) {
            push(install.join("game").join("csgo").join("cfg"));
        }
    }

    for dir in custom_dirs.iter().chain(env.extra_game_dirs.iter()) {
        push(dir.join("game").join("csgo").join("cfg"));
        push(dir.join("csgo").join("cfg"));
        push(dir.join("cfg"));
    }
    dirs
}

fn find_slot_files(env: &ScanEnv, exe_path: &str, custom_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let libraries = steam_library_roots(env, exe_path, custom_dirs);
    let mut roots: Vec<PathBuf> = Vec::new();
    for lib in libraries {
        if !roots.iter().any(|r| path_key(r) == path_key(&lib)) {
            roots.push(lib);
        }
    }
    for dir in custom_dirs {
        if !roots.iter().any(|r| path_key(r) == path_key(dir)) {
            roots.push(dir.clone());
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for root in roots {
        // `<steam>/userdata/<id>/730/local/cfg/...` 或直接给定的 userdata 目录
        let userdata_dirs = [root.join("userdata"), root.clone()];
        for userdata in userdata_dirs {
            let Ok(entries) = std::fs::read_dir(&userdata) else {
                continue;
            };
            for entry in entries.flatten() {
                let account_dir = entry.path();
                if !account_dir.is_dir() {
                    continue;
                }
                let slot = account_dir
                    .join("730")
                    .join("local")
                    .join("cfg")
                    .join(SLOT0_FILE);
                if slot.is_file() && !files.iter().any(|f| path_key(f) == path_key(&slot)) {
                    files.push(slot);
                }
            }
        }
    }
    files
}

fn newest_file(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut scored: Vec<(i64, String, PathBuf)> = paths
        .iter()
        .map(|p| {
            let ts = std::fs::metadata(p)
                .ok()
                .and_then(|m| file_mtime_ts(&m))
                .unwrap_or(i64::MIN);
            (ts, path_key(p), p.clone())
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    scored.into_iter().next().map(|(_, _, p)| p)
}

/// 发现并解析 CS2 键位档案。
pub(crate) fn discover(
    env: &ScanEnv,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Option<GameProfile> {
    let cfg_dirs = cs2_cfg_dirs(env, exe_path, custom_dirs);
    let baseline_path = cfg_dirs
        .iter()
        .map(|d| d.join(DEFAULT_BASELINE_FILE))
        .find(|p| p.is_file());
    let slot_path = newest_file(&find_slot_files(env, exe_path, custom_dirs));

    let mut warnings: Vec<String> = Vec::new();
    let mut config_paths: Vec<String> = Vec::new();
    let mut hash_parts: Vec<Vec<u8>> = Vec::new();
    let mut mtime: Option<i64> = None;

    let mut baseline_text: Option<String> = None;
    let mut baseline_read_failed = false;
    if let Some(path) = &baseline_path {
        config_paths.push(sanitized_config_path(path));
        if let Ok(meta) = std::fs::metadata(path) {
            mtime = max_ts(mtime, file_mtime_ts(&meta));
        }
        match read_text_capped(path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                hash_parts.push(text.as_bytes().to_vec());
                baseline_text = Some(text);
            }
            Err(err) => {
                baseline_read_failed = true;
                let safe_err = err.replace(&path_string(path), &sanitized_config_path(path));
                push_warning(
                    &mut warnings,
                    format!("读取 CS2 默认键位文件失败: {safe_err}"),
                );
            }
        }
    }
    let mut slot_text: Option<String> = None;
    let mut slot_read_failed = false;
    if let Some(path) = &slot_path {
        config_paths.push(sanitized_config_path(path));
        if let Ok(meta) = std::fs::metadata(path) {
            mtime = max_ts(mtime, file_mtime_ts(&meta));
        }
        match read_text_capped(path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                hash_parts.push(text.as_bytes().to_vec());
                slot_text = Some(text);
            }
            Err(err) => {
                slot_read_failed = true;
                let safe_err = err.replace(&path_string(path), &sanitized_config_path(path));
                push_warning(
                    &mut warnings,
                    format!("读取 CS2 用户键位文件失败: {safe_err}"),
                );
            }
        }
    }

    let hash_refs: Vec<&[u8]> = hash_parts.iter().map(|v| v.as_slice()).collect();
    let config_hash = sha256_hex(&hash_refs);

    if baseline_text.is_none() && slot_text.is_none() {
        let reason = if baseline_read_failed || slot_read_failed {
            "CS2 本地键位配置读取失败".to_string()
        } else {
            "未找到 CS2 本地键位配置（user_keys_default.vcfg / cs2_user_keys_0_slot0.vcfg）"
                .to_string()
        };
        push_warning(
            &mut warnings,
            "未找到可用的 CS2 键位配置，已使用内置默认预设",
        );
        let source = if baseline_read_failed || slot_read_failed {
            ProfileSource::Unparsed { reason }
        } else {
            ProfileSource::Preset
        };
        return Some(GameProfile {
            game_id: GAME_ID.to_string(),
            display_name: DISPLAY_NAME.to_string(),
            genre: GENRE.to_string(),
            source,
            config_paths,
            config_hash,
            file_mtime_ts: mtime,
            bindings: cs2_default_bindings(),
            warnings,
        });
    }

    if baseline_text.is_none() {
        if baseline_path.is_some() {
            // 读取失败已记录 warning
        } else {
            push_warning(
                &mut warnings,
                "未找到 CS2 默认键位基线（user_keys_default.vcfg），已使用内置默认值",
            );
        }
    }
    if slot_text.is_none() {
        push_warning(
            &mut warnings,
            "未找到 CS2 用户键位覆盖（cs2_user_keys_0_slot0.vcfg），使用默认键位基线",
        );
    }

    match parse_cs2_texts(baseline_text.as_deref(), slot_text.as_deref()) {
        Ok(outcome) => {
            for w in outcome.warnings {
                push_warning(&mut warnings, w);
            }
            let mut bindings = outcome.bindings;
            if bindings.is_empty() {
                push_warning(
                    &mut warnings,
                    "CS2 键位配置中没有可用绑定，已使用内置默认预设",
                );
                bindings = cs2_default_bindings();
            }
            Some(GameProfile {
                game_id: GAME_ID.to_string(),
                display_name: DISPLAY_NAME.to_string(),
                genre: GENRE.to_string(),
                source: ProfileSource::AutoParsed,
                config_paths,
                config_hash,
                file_mtime_ts: mtime,
                bindings,
                warnings,
            })
        }
        Err(err) => {
            push_warning(&mut warnings, format!("CS2 键位配置解析失败: {err}"));
            Some(GameProfile {
                game_id: GAME_ID.to_string(),
                display_name: DISPLAY_NAME.to_string(),
                genre: GENRE.to_string(),
                source: ProfileSource::Unparsed {
                    reason: format!("CS2 键位配置解析失败: {err}"),
                },
                config_paths,
                config_hash,
                file_mtime_ts: mtime,
                bindings: cs2_default_bindings(),
                warnings,
            })
        }
    }
}

fn max_ts(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASELINE_FLAT: &str = r#"
// synthetic CS2 baseline fixture
"config"
{
	"bindings"
	{
		"W"		"+forward"
		"S"		"+back"
		"A"		"+moveleft"
		"D"		"+moveright"
		"SPACE"		"+jump"
		"MOUSE1"	"+attack"
		"MOUSE2"	"+attack2"
		"R"		"+reload"
		"E"		"+use"
		"MWHEELUP"	"+jump"
		"1"		"slot1"
		"2"		"slot2"
	}
}
"#;

    const SLOT_FLAT: &str = r#"
"config"
{
	"bindings"
	{
		"M"		"toggle cl_righthand true false"
		"MOUSE4"	"+use"
		"MWHEELUP"	"<unbound>"
		"R"		"<unbound>"
		"5"		"+jump; +duck"
	}
}
"#;

    const SLOT_NESTED: &str = r#"
"config"
{
	"version"		"1"
	"bindings"
	{
		"mouse"
		{
			"button0"
			{
				"command"		"+attack"
				"binding"		"MOUSE1"
				"description"		"Fire"
			}
		}
		"keyboard"
		{
			"key0"
			{
				"command"		"+jump; +duck"
				"binding"		"MWHEELDOWN"
				"default"		"+jump"
			}
			"key1"
			{
				"command"		"<unbound>"
				"binding"		"MWHEELUP"
			}
			"key2"
			{
				"command"		"+reload"
				"binding"		"R"
				"description"		"Reload"
			}
		}
	}
}
"#;

    fn find<'a>(bindings: &'a [ActionBinding], id: &str) -> &'a ActionBinding {
        bindings
            .iter()
            .find(|b| b.action_id == id)
            .unwrap_or_else(|| panic!("缺少动作 {id}"))
    }

    #[test]
    fn vdf_parser_handles_nested_quotes_comments_and_unquoted_tokens() {
        let text = "\u{feff}// header comment\n\"config\"\n{\n  \"version\" \"1\"\n  bindings {\n    \"key\" \"say \\\"hi\\\" // not a comment\"\n    nested { \"a\" \"b\" }\n  }\n}\n";
        let root = parse_vdf(text).unwrap();
        assert_eq!(
            root.get("config").unwrap().get("version").unwrap().as_str(),
            Some("1")
        );
        let bindings = root.get("config").unwrap().get("bindings").unwrap();
        assert_eq!(
            bindings.get("key").unwrap().as_str(),
            Some("say \"hi\" // not a comment")
        );
        assert_eq!(
            bindings.get("nested").unwrap().get("a").unwrap().as_str(),
            Some("b")
        );
        // 错误输入要报错而不是 panic
        assert!(parse_vdf("\"a\" { \"b\" \"c\"").is_err());
        assert!(parse_vdf("\"a\" }").is_err());
        assert!(parse_vdf("\"a\" \"unterminated").is_err());
    }

    #[test]
    fn baseline_plus_sparse_flat_slot0_merges_unbound_and_multi_commands() {
        let outcome = parse_cs2_texts(Some(BASELINE_FLAT), Some(SLOT_FLAT)).unwrap();
        let b = &outcome.bindings;
        // 稀疏覆盖：slot 没提到的键保留基线
        assert_eq!(find(b, "+forward").tokens, vec![KEY_W]);
        assert_eq!(find(b, "+back").tokens, vec![KEY_S]);
        assert!(find(b, "+forward").is_default);
        assert_eq!(find(b, "+attack").tokens, vec![MOUSE_LEFT]);
        assert_eq!(find(b, "+attack2").tokens, vec![MOUSE_RIGHT]);
        assert_eq!(find(b, "slot1").tokens, vec![KEY_1]);
        assert_eq!(find(b, "slot1").category, ActionCategory::WeaponSwitch);
        assert_eq!(find(b, "slot1").label, "主武器");

        // MWHEELUP 绑定被 <unbound> 清除：+jump 只剩 SPACE；不会回退默认
        let jump = find(b, "+jump");
        assert_eq!(jump.tokens, vec![KEY_SPACE, KEY_5]);
        assert!(!jump.is_default);
        assert_eq!(jump.category, ActionCategory::Jump);
        assert_eq!(jump.label, "跳跃");
        // 多命令：5 同时绑定 +jump 与新增动作 +duck
        let duck = find(b, "+duck");
        assert_eq!(duck.tokens, vec![KEY_5]);
        assert_eq!(duck.category, ActionCategory::Crouch);
        assert!(!duck.is_default);
        // R 被解除 +reload → 保留空绑定（显式未绑定），非默认
        let reload = find(b, "+reload");
        assert!(reload.tokens.is_empty());
        assert!(!reload.is_default);
        assert_eq!(reload.label, "换弹");
        // MOUSE4 从 +jump? 不，MOUSE4 原来没有绑定；现在是 +use 的新键
        let use_b = find(b, "+use");
        assert_eq!(use_b.tokens, vec![KEY_E, MOUSE_BUTTON_4]);
        assert!(!use_b.is_default);
        // 自定义 toggle 命令保留并给出可读标签
        let toggle = find(b, "toggle cl_righthand true false");
        assert_eq!(toggle.tokens, vec![KEY_M]);
        assert_eq!(toggle.category, ActionCategory::System);
        assert!(toggle.label.contains("righthand"));
        assert!(!outcome.warnings.iter().any(|w| w.contains("无法识别")));
    }

    #[test]
    fn nested_slot0_format_is_parsed_and_merged() {
        let entries = parse_cs2_bind_entries(SLOT_NESTED).unwrap();
        assert_eq!(entries.len(), 4, "{entries:?}");
        assert_eq!(entries[0].key, "MOUSE1");
        assert_eq!(entries[0].commands, vec!["+attack".to_string()]);
        assert_eq!(entries[0].description.as_deref(), Some("Fire"));
        assert_eq!(entries[1].key, "MWHEELDOWN");
        assert_eq!(
            entries[1].commands,
            vec!["+jump".to_string(), "+duck".to_string()]
        );
        assert_eq!(entries[1].default_command.as_deref(), Some("+jump"));
        assert!(entries[2].unbound);
        assert_eq!(entries[2].key, "MWHEELUP");
        assert_eq!(entries[3].key, "R");

        let outcome = parse_cs2_texts(Some(BASELINE_FLAT), Some(SLOT_NESTED)).unwrap();
        let b = &outcome.bindings;
        let jump = find(b, "+jump");
        // baseline 的 +jump 原有 SPACE+MWHEELUP，slot 解除 MWHEELUP 并新增 MWHEELDOWN
        assert_eq!(jump.tokens, vec![KEY_SPACE, WHEEL_DOWN]);
        assert!(!jump.tokens.contains(&WHEEL_UP));
        assert_eq!(find(b, "+duck").tokens, vec![WHEEL_DOWN]);
        assert!(find(b, "+reload").tokens == vec![KEY_R]);
        assert!(find(b, "+reload").is_default);
        assert_eq!(find(b, "+attack").tokens, vec![MOUSE_LEFT]);
    }

    #[test]
    fn builtin_defaults_used_when_baseline_absent_and_slot_is_optional() {
        let defaults = cs2_default_bindings();
        assert!(
            defaults
                .iter()
                .any(|b| b.action_id == "+forward" && b.tokens == vec![KEY_W])
        );
        assert!(
            defaults
                .iter()
                .any(|b| b.action_id == "+jump" && b.tokens == vec![KEY_SPACE])
        );
        assert!(
            defaults
                .iter()
                .all(|b| b.is_default && !b.tokens.is_empty())
        );

        let only_defaults = parse_cs2_texts(None, None).unwrap();
        assert_eq!(only_defaults.bindings, defaults);

        let slot = "\"config\" { \"bindings\" { \"SPACE\" \"<unbound>\" \"Q\" \"+jump\" } }";
        let merged = parse_cs2_texts(None, Some(slot)).unwrap();
        let jump = find(&merged.bindings, "+jump");
        assert_eq!(jump.tokens, vec![KEY_Q]);
        assert!(!jump.tokens.contains(&KEY_SPACE));
        assert!(!jump.is_default);
    }

    #[test]
    fn malformed_vcfg_returns_error_and_empty_slot_file_warns() {
        assert!(parse_cs2_texts(Some("\"config\" {"), None).is_err());
        let empty =
            parse_cs2_texts(Some(BASELINE_FLAT), Some("\"config\" { \"bindings\" { } }")).unwrap();
        // 12 个键 → 11 个动作（+jump 同时绑定 SPACE 与 MWHEELUP）
        assert_eq!(empty.bindings.len(), 11);
        assert!(
            empty
                .warnings
                .iter()
                .any(|w| w.contains("没有 bindings 段"))
        );
    }

    #[test]
    fn discover_merges_steam_library_baseline_and_newest_slot0_without_exposing_account_id() {
        let base = std::env::temp_dir().join(format!("hp_cs2_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        // Steam 根 + 额外库（libraryfolders.vdf 指向它）
        let steam = base.join("Steam");
        let lib2 = base.join("SteamLibrary");
        let cs_dir = lib2
            .join("steamapps")
            .join("common")
            .join("Counter-Strike Global Offensive");
        let cfg_dir = cs_dir.join("game").join("csgo").join("cfg");
        let exe = cs_dir
            .join("game")
            .join("bin")
            .join("win64")
            .join("cs2.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(cfg_dir.join("user_keys_default.vcfg"), BASELINE_FLAT).unwrap();
        std::fs::create_dir_all(steam.join("steamapps")).unwrap();
        std::fs::write(
            steam.join("steamapps").join("libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
                lib2.to_string_lossy().replace('\\', "\\\\")
            ),
        )
        .unwrap();
        // 两个合成账号目录：旧 slot 有新键但 mtime 更旧；新 slot 应被选中。
        let old_slot = steam
            .join("userdata")
            .join("10000000000000001")
            .join("730")
            .join("local")
            .join("cfg")
            .join(SLOT0_FILE);
        let new_slot = steam
            .join("userdata")
            .join("10000000000000002")
            .join("730")
            .join("local")
            .join("cfg")
            .join(SLOT0_FILE);
        for p in [&old_slot, &new_slot] {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        }
        std::fs::write(
            &old_slot,
            "\"config\" { \"bindings\" { \"Z\" \"+jump\" \"MWHEELUP\" \"<unbound>\" } }",
        )
        .unwrap();
        std::fs::write(&new_slot, SLOT_NESTED).unwrap();
        let set_time = |p: &Path, secs: u64| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
            )
            .unwrap();
        };
        set_time(&old_slot, 1_700_000_100);
        set_time(&new_slot, 1_700_000_200);

        let env = ScanEnv::custom(base.join("user"), base.join("appdata"), base.join("local"))
            .with_steam_roots(vec![steam.clone()]);
        let profile = discover(&env, &exe.to_string_lossy(), &[]).expect("CS2 应被发现");
        assert_eq!(profile.game_id, "cs2");
        assert_eq!(profile.display_name, "Counter-Strike 2");
        assert_eq!(profile.genre, "fps");
        assert_eq!(profile.source, ProfileSource::AutoParsed);
        assert_eq!(profile.config_paths.len(), 2);
        assert!(
            profile
                .config_paths
                .iter()
                .any(|p| p.ends_with("user_keys_default.vcfg"))
        );
        assert!(profile.config_paths.iter().any(|p| p.ends_with(SLOT0_FILE)
            && p.contains("userdata")
            && p.contains("<redacted>")
            && p.contains("730")));
        // 账号目录已脱敏：不出现任何合成 SteamID（两个账号的目录名都不能泄漏）
        assert!(
            profile
                .config_paths
                .iter()
                .all(|p| !p.contains("1000000000000000"))
        );
        let raw_paths = serde_json::to_string(&profile.config_paths).unwrap();
        assert!(raw_paths.contains("<redacted>"));
        assert!(!raw_paths.contains("userdata\\\\10000000000000002"));
        assert!(!raw_paths.contains("userdata\\\\10000000000000001"));
        // 脱敏函数本身也覆盖 userdata 在路径开头或含正斜杠的情况
        assert_eq!(
            sanitized_config_path(Path::new(r"C:\Steam\userdata\123456\730\local\cfg\x.vcfg")),
            r"C:\Steam\userdata\<redacted>\730\local\cfg\x.vcfg"
        );
        assert!(
            sanitized_config_path(Path::new("D:/Steam/userdata/abc/730/local/cfg/x.vcfg"))
                .contains("<redacted>")
        );
        // 选中的是新 slot：MWHEELDOWN 生效、MWHEELUP 解除
        let jump = find(&profile.bindings, "+jump");
        assert!(jump.tokens.contains(&KEY_SPACE));
        assert!(jump.tokens.contains(&WHEEL_DOWN));
        assert!(!jump.tokens.contains(&WHEEL_UP));
        // GameProfile 没有账号字段；绑定里也不含任何账号标识
        let profile_json = serde_json::to_string(&profile).unwrap();
        assert!(profile_json.contains("\"gameId\":\"cs2\""));
        assert!(!profile_json.contains("steamId"));
        assert!(!profile_json.contains("accountId"));
        assert!(profile.warnings.is_empty(), "{:?}", profile.warnings);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn discover_without_any_config_falls_back_to_preset() {
        let base = std::env::temp_dir().join(format!("hp_cs2_empty_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let env = ScanEnv::custom(base.join("user"), base.join("appdata"), base.join("local"));
        let exe = base.join("game").join("bin").join("win64").join("cs2.exe");
        let profile = discover(&env, &exe.to_string_lossy(), &[]).expect("cs2.exe 仍返回预设档案");
        assert_eq!(profile.source, ProfileSource::Preset);
        assert!(profile.config_paths.is_empty());
        assert!(
            profile
                .bindings
                .iter()
                .any(|b| b.action_id == "+attack" && b.tokens == vec![MOUSE_LEFT])
        );
        assert!(profile.warnings.iter().any(|w| w.contains("内置默认预设")));
    }
}
