//! Apex Legends 键位解析。
//!
//! 读取 `%USERPROFILE%/Saved Games/Respawn/Apex/local/settings.cfg`，可选叠加
//! `<game_dir>/cfg/autoexec.cfg`（`bind_US_standard` / `bind_held_US_standard` / `unbind` / `unbindall`）。
//! 键位行形如 `bind_US_standard "w" "+forward" 0`（末尾 `1` 表示用户自定义、非默认）。
//! 文件缺失或没有任何 bind 行时降级为内置默认预设并给出 warning，不报错。

use std::path::{Path, PathBuf};

use crate::key_normalizer::{KeyResolution, normalize_source_key};
use crate::model::*;
use crate::parsers::{dedupe_tokens, make_binding, push_warning};
use crate::scanner::ScanEnv;
use crate::util::{file_mtime_ts, humanize_identifier, path_string, read_text_capped, sha256_hex};

pub const GAME_ID: &str = "apex_legends";
pub const DISPLAY_NAME: &str = "Apex Legends";
pub const GENRE: &str = "fps";
pub const AUTOEXEC_WARNING: &str = "检测到 autoexec.cfg 外部覆盖";

const MAX_CONFIG_BYTES: u64 = 8 * 1024 * 1024;

/// 默认的 `settings.cfg` 路径（不检查存在性）。
pub fn default_settings_path(home_dir: &Path) -> PathBuf {
    home_dir
        .join("Saved Games")
        .join("Respawn")
        .join("Apex")
        .join("local")
        .join("settings.cfg")
}

/// 所有可能的 settings.cfg 位置（主位置 + OneDrive 等重定向的 Saved Games）。
pub fn settings_paths(env: &ScanEnv) -> Vec<PathBuf> {
    let mut out = vec![default_settings_path(&env.user_profile)];
    for saved_games in &env.extra_saved_games {
        let p = saved_games
            .join("Respawn")
            .join("Apex")
            .join("local")
            .join("settings.cfg");
        if !out.iter().any(|x| x == &p) {
            out.push(p);
        }
    }
    out
}

/// Apex 解析结果（文本级函数返回值）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApexParseResult {
    pub bindings: Vec<ActionBinding>,
    /// 识别到的 bind 行数（含覆盖层；不含注释/其它设置行）。
    pub parsed_bind_lines: usize,
    /// 无法识别的按键名（去重，保持出现顺序）。
    pub unknown_keys: Vec<String>,
    /// 解析过程中产生的可读 warning。
    pub warnings: Vec<String>,
}

/// 解析 `settings.cfg` 文本（不叠加默认值、不处理 autoexec）。
pub fn parse_settings_cfg(text: &str) -> ApexParseResult {
    let mut builder = ApexBuilder::new();
    let mut stats = ApexStats::default();
    builder.apply_text(text, false, &mut stats);
    ApexParseResult {
        bindings: builder.finish(),
        parsed_bind_lines: stats.bind_lines,
        unknown_keys: stats.unknown_keys,
        warnings: Vec::new(),
    }
}

/// 解析 `autoexec.cfg` 文本并叠加到一个已有的绑定列表上（每条 bind 都视为非默认）。
///
/// 用于测试/自定义场景；返回叠加后的结果（`parsed_bind_lines` 只统计 autoexec 层）。
pub fn apply_autoexec_to_bindings(
    bindings: &[ActionBinding],
    autoexec_text: &str,
) -> ApexParseResult {
    let mut builder = ApexBuilder::from_bindings(bindings.to_vec());
    let mut stats = ApexStats::default();
    builder.apply_text(autoexec_text, true, &mut stats);
    ApexParseResult {
        bindings: builder.finish(),
        parsed_bind_lines: stats.bind_lines,
        unknown_keys: stats.unknown_keys,
        warnings: Vec::new(),
    }
}

/// 从文本构建 Apex 档案绑定：settings 缺失/无 bind 行时降级到默认预设，再按顺序叠加 autoexec。
///
/// `settings_text = None` 表示文件缺失；`autoexec_text = Some("")` 表示存在但为空。
/// 返回结果中的 `warnings` 已包含降级/覆盖提示；`unknown_keys` 为各层无法识别的键名合集。
pub fn parse_apex_texts(
    settings_text: Option<&str>,
    autoexec_text: Option<&str>,
) -> ApexParseResult {
    let mut warnings: Vec<String> = Vec::new();
    let mut total_lines = 0usize;
    let mut unknown_keys: Vec<String> = Vec::new();
    let mut builder = ApexBuilder::new();

    match settings_text {
        Some(text) => {
            let mut stats = ApexStats::default();
            builder.apply_text(text, false, &mut stats);
            total_lines += stats.bind_lines;
            extend_unique(&mut unknown_keys, stats.unknown_keys);
            if stats.bind_lines == 0 {
                push_warning(
                    &mut warnings,
                    "Apex 配置文件中未解析到 bind 行，已使用默认预设",
                );
            }
        }
        None => {
            push_warning(
                &mut warnings,
                "未找到 Apex 本地键位配置（settings.cfg），已使用默认预设",
            );
        }
    }
    if total_lines == 0 {
        builder = ApexBuilder::from_bindings(default_bindings());
    }

    if let Some(text) = autoexec_text {
        let mut stats = ApexStats::default();
        builder.apply_text(text, true, &mut stats);
        if stats.bind_lines > 0 {
            total_lines += stats.bind_lines;
            push_warning(&mut warnings, AUTOEXEC_WARNING);
        }
        extend_unique(&mut unknown_keys, stats.unknown_keys);
    }

    for key in unknown_keys.iter().take(5) {
        push_warning(&mut warnings, format!("无法识别的 Apex 按键: {key}"));
    }

    ApexParseResult {
        bindings: builder.finish(),
        parsed_bind_lines: total_lines,
        unknown_keys,
        warnings,
    }
}

/// Apex 内置默认绑定（WASD 移动、鼠标开火/瞄准、换弹、交互、技能、武器槽、治疗物品、地图等）。
pub fn default_bindings() -> Vec<ActionBinding> {
    APEX_BASELINE
        .iter()
        .map(|(action, label, category, key)| {
            let tokens = normalize_source_key(key).token().into_iter().collect();
            make_binding(*action, *label, *category, tokens, Vec::new(), None, true)
        })
        .collect()
}

/// 发现并解析 Apex 档案（文件缺失时返回带 warning 的 Apex 预设）。
pub(crate) fn discover(env: &ScanEnv, exe_path: &str) -> Option<GameProfile> {
    let settings_path = settings_paths(env).into_iter().find(|p| p.is_file());
    let autoexec_path = autoexec_candidate(exe_path);

    let mut config_paths: Vec<String> = Vec::new();
    let mut hash_parts: Vec<Vec<u8>> = Vec::new();
    let mut mtime: Option<i64> = None;
    let mut warnings: Vec<String> = Vec::new();
    let mut settings_text: Option<String> = None;
    let mut settings_read_error: Option<String> = None;
    let mut settings_parsed_lines = 0usize;

    if let Some(path) = &settings_path {
        config_paths.push(path_string(path));
        match read_text_capped(path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                if let Ok(meta) = std::fs::metadata(path) {
                    mtime = max_ts(mtime, file_mtime_ts(&meta));
                }
                let stats = parse_settings_cfg(&text);
                settings_parsed_lines = stats.parsed_bind_lines;
                hash_parts.push(text.as_bytes().to_vec());
                settings_text = Some(text);
            }
            Err(err) => {
                settings_read_error = Some(err.clone());
                push_warning(&mut warnings, format!("读取 Apex settings.cfg 失败: {err}"));
            }
        }
    }

    let mut autoexec_text: Option<String> = None;
    let mut autoexec_lines = 0usize;
    if let Some(path) = &autoexec_path {
        config_paths.push(path_string(path));
        match read_text_capped(path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                if let Ok(meta) = std::fs::metadata(path) {
                    mtime = max_ts(mtime, file_mtime_ts(&meta));
                }
                autoexec_lines = count_bind_lines(&text);
                hash_parts.push(text.as_bytes().to_vec());
                autoexec_text = Some(text);
            }
            Err(err) => push_warning(&mut warnings, format!("读取 Apex autoexec.cfg 失败: {err}")),
        }
    }

    let mut parsed = parse_apex_texts(settings_text.as_deref(), autoexec_text.as_deref());
    for w in warnings {
        push_warning(&mut parsed.warnings, w);
    }

    let source = if settings_text.is_some() && settings_parsed_lines == 0 {
        // 文件存在但没有任何 bind 行：按约定降级为预设（带 warning）。
        ProfileSource::Preset
    } else if settings_text.is_none() && settings_read_error.is_some() {
        ProfileSource::Unparsed {
            reason: settings_read_error.unwrap_or_default(),
        }
    } else if settings_parsed_lines > 0 || autoexec_lines > 0 {
        ProfileSource::AutoParsed
    } else {
        ProfileSource::Preset
    };

    let hash_refs: Vec<&[u8]> = hash_parts.iter().map(|v| v.as_slice()).collect();
    Some(GameProfile {
        game_id: GAME_ID.to_string(),
        display_name: DISPLAY_NAME.to_string(),
        genre: GENRE.to_string(),
        source,
        config_paths,
        config_hash: sha256_hex(&hash_refs),
        file_mtime_ts: mtime,
        bindings: parsed.bindings,
        warnings: parsed.warnings,
    })
}

fn autoexec_candidate(exe_path: &str) -> Option<PathBuf> {
    let exe = exe_path.trim();
    if exe.is_empty() {
        return None;
    }
    let parent = Path::new(exe).parent()?;
    let candidate = parent.join("cfg").join("autoexec.cfg");
    candidate.is_file().then_some(candidate)
}

fn max_ts(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn extend_unique(target: &mut Vec<String>, source: Vec<String>) {
    for item in source {
        if !target.iter().any(|x| x.eq_ignore_ascii_case(&item)) {
            target.push(item);
        }
    }
}

fn count_bind_lines(text: &str) -> usize {
    let mut count = 0;
    for raw in text.lines() {
        let tokens = tokenize_source_line(raw);
        if tokens.len() >= 3 && is_bind_command(&tokens[0]) {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// 内部状态机
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layer {
    Tap,
    Held,
}

#[derive(Debug, Default)]
struct ApexStats {
    bind_lines: usize,
    unknown_keys: Vec<String>,
}

#[derive(Debug, Clone)]
struct BindState {
    action_id: String,
    label: String,
    category: ActionCategory,
    tap: Vec<TokenId>,
    held: Vec<TokenId>,
    is_default: bool,
}

struct ApexBuilder {
    binds: Vec<BindState>,
}

impl ApexBuilder {
    fn new() -> Self {
        Self { binds: Vec::new() }
    }

    fn from_bindings(bindings: Vec<ActionBinding>) -> Self {
        let binds = bindings
            .into_iter()
            .map(|b| BindState {
                action_id: b.action_id,
                label: b.label,
                category: b.category,
                tap: b.tokens,
                held: Vec::new(),
                is_default: b.is_default,
            })
            .collect();
        Self { binds }
    }

    fn ensure(&mut self, action: &str, custom: bool) -> usize {
        if let Some(pos) = self.binds.iter().position(|b| b.action_id == action) {
            if custom {
                self.binds[pos].is_default = false;
            }
            return pos;
        }
        let (label, category) = apex_action_meta(action);
        self.binds.push(BindState {
            action_id: action.to_string(),
            label,
            category,
            tap: Vec::new(),
            held: Vec::new(),
            is_default: !custom,
        });
        self.binds.len() - 1
    }

    fn clear_all(&mut self) {
        for b in &mut self.binds {
            if !b.tap.is_empty() || !b.held.is_empty() {
                b.tap.clear();
                b.held.clear();
                b.is_default = false;
            }
        }
    }

    fn unbind_token(&mut self, token: TokenId) {
        for b in &mut self.binds {
            let had = b.tap.contains(&token) || b.held.contains(&token);
            if had {
                b.tap.retain(|t| *t != token);
                b.held.retain(|t| *t != token);
                b.is_default = false;
            }
        }
    }

    fn bind(
        &mut self,
        key_raw: &str,
        action_raw: &str,
        layer: Layer,
        custom: bool,
        stats: &mut ApexStats,
    ) {
        let token = match normalize_source_key(key_raw) {
            KeyResolution::Bound(token) => token,
            KeyResolution::Unbound => return,
            KeyResolution::Unknown => {
                if !stats
                    .unknown_keys
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(key_raw))
                {
                    stats.unknown_keys.push(key_raw.to_string());
                }
                return;
            }
        };
        // 一条 bind 行里用 `;` 分隔的多条命令共享同一个按键（如 `+use; +use_long`）：
        // 先收集所有目标动作，再从"非目标"动作中移除该键，最后把键加到每个目标动作。
        let mut targets: Vec<usize> = Vec::new();
        for sub in action_raw.split(';') {
            let command = sub.trim();
            if command.is_empty() {
                continue;
            }
            if command.eq_ignore_ascii_case("unbindall") {
                self.clear_all();
                continue;
            }
            let idx = self.ensure(command, custom);
            if !targets.contains(&idx) {
                targets.push(idx);
            }
        }
        if targets.is_empty() {
            return;
        }
        // 同一层的同一个键只能触发本行指定的动作：先从其它动作移除，再加到目标动作。
        for (i, other) in self.binds.iter_mut().enumerate() {
            if targets.contains(&i) {
                continue;
            }
            let list = match layer {
                Layer::Tap => &mut other.tap,
                Layer::Held => &mut other.held,
            };
            if list.contains(&token) {
                list.retain(|t| *t != token);
                other.is_default = false;
            }
        }
        for idx in targets {
            let target = &mut self.binds[idx];
            let list = match layer {
                Layer::Tap => &mut target.tap,
                Layer::Held => &mut target.held,
            };
            if !list.contains(&token) {
                list.push(token);
            }
        }
    }

    fn apply_text(&mut self, text: &str, overlay: bool, stats: &mut ApexStats) {
        for raw in text.lines() {
            let tokens = tokenize_source_line(raw);
            if tokens.is_empty() {
                continue;
            }
            let command = tokens[0].to_ascii_lowercase();
            if command == "unbindall" {
                self.clear_all();
                continue;
            }
            if command == "unbind" {
                if let Some(key) = tokens.get(1)
                    && let KeyResolution::Bound(token) = normalize_source_key(key)
                {
                    self.unbind_token(token);
                }
                continue;
            }
            let layer = if command == "bind_us_standard" || command == "bind" {
                Layer::Tap
            } else if command == "bind_held_us_standard" || command == "bind_held" {
                Layer::Held
            } else {
                continue;
            };
            let (Some(key), Some(action)) = (tokens.get(1), tokens.get(2)) else {
                continue;
            };
            stats.bind_lines += 1;
            let flag_custom = tokens
                .get(3)
                .map(|f| f != "0" && !f.eq_ignore_ascii_case("false"))
                .unwrap_or(false);
            self.bind(key, action, layer, overlay || flag_custom, stats);
        }
    }

    fn finish(self) -> Vec<ActionBinding> {
        self.binds
            .into_iter()
            .map(|b| {
                let mut tokens = b.tap;
                for token in b.held {
                    if !tokens.contains(&token) {
                        tokens.push(token);
                    }
                }
                let tokens = dedupe_tokens(&tokens);
                make_binding(
                    b.action_id,
                    b.label,
                    b.category,
                    tokens,
                    Vec::new(),
                    None,
                    b.is_default,
                )
            })
            .collect()
    }
}

fn is_bind_command(command: &str) -> bool {
    matches!(
        command.to_ascii_lowercase().as_str(),
        "bind_us_standard" | "bind_held_us_standard" | "bind" | "bind_held"
    )
}

/// 把一行 Source 配置切成 token（去引号、支持 `//` 注释、`\"` 转义）。
fn tokenize_source_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            break;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < chars.len() {
                let ch = chars[i];
                if ch == '\\' && i + 1 < chars.len() {
                    s.push(chars[i + 1]);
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
            if closed {
                out.push(s);
            }
            continue;
        }
        let mut s = String::new();
        while i < chars.len() && !chars[i].is_whitespace() {
            if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                break;
            }
            s.push(chars[i]);
            i += 1;
        }
        if !s.is_empty() {
            out.push(s);
        }
    }
    out
}

/// Apex 命令 → (中文标签, 分类)。未知命令保留原始命令做 action_id，标签做可读化处理。
pub(crate) fn apex_action_meta(action: &str) -> (String, ActionCategory) {
    let trimmed = action.trim();
    let lower = trimmed.to_ascii_lowercase();

    if let Some(rest) = lower.strip_prefix("use_consumable ") {
        let label = match rest.trim() {
            "health_small" => "小型治疗物品",
            "health_large" => "大型治疗物品",
            "shield_small" => "小型护盾电池",
            "shield_large" => "大型护盾电池",
            "phoenix_kit" => "凤凰治疗包",
            "ultimate_accelerant" => "终极加速剂",
            other => {
                return (
                    format!("消耗品 {}", humanize_identifier(other)),
                    ActionCategory::Item,
                );
            }
        };
        return (label.to_string(), ActionCategory::Item);
    }
    if lower.starts_with("ping_specific_type") {
        return ("标记敌人".to_string(), ActionCategory::Comms);
    }
    if let Some(rest) = lower.strip_prefix("+ability_held ") {
        return (
            format!("手柄技能 {}（按住）", rest.trim()),
            ActionCategory::Other,
        );
    }
    if let Some(rest) = lower.strip_prefix("+ability ") {
        let n: u32 = rest.trim().parse().unwrap_or(0);
        let (label, category) = match n {
            0 => ("手柄技能 1", ActionCategory::Skill1),
            1 => ("手柄技能 2", ActionCategory::Skill2),
            2 => ("手柄技能 3", ActionCategory::Skill3),
            3 => ("手柄终极技能", ActionCategory::Ultimate),
            _ => return (format!("手柄技能 {}", rest.trim()), ActionCategory::Other),
        };
        return (label.to_string(), category);
    }
    if lower.starts_with("in_spec_") {
        return ("观战控制".to_string(), ActionCategory::Camera);
    }
    if lower.starts_with("spectate") || lower.starts_with("spec_") {
        return ("观战控制".to_string(), ActionCategory::Camera);
    }
    if let Some(rest) = lower.strip_prefix("+scriptcommand") {
        if rest.trim() == "4" {
            return ("物品轮盘".to_string(), ActionCategory::Item);
        }
        return (format!("额外动作 {}", rest.trim()), ActionCategory::Other);
    }

    let (label, category) = match lower.as_str() {
        "+forward" => ("前进", ActionCategory::MoveForward),
        "+backward" => ("后退", ActionCategory::MoveBack),
        "+moveleft" => ("左移", ActionCategory::MoveLeft),
        "+moveright" => ("右移", ActionCategory::MoveRight),
        "+jump" => ("跳跃", ActionCategory::Jump),
        "+duck" | "+toggle_duck" => ("蹲下", ActionCategory::Crouch),
        "+speed" => ("疾跑", ActionCategory::Sprint),
        "+attack" => ("开火", ActionCategory::PrimaryFire),
        "+zoom" => ("瞄准", ActionCategory::SecondaryAim),
        "+reload" => ("换弹", ActionCategory::Reload),
        "+use" => ("交互", ActionCategory::Interact),
        "+use_long" => ("长按交互", ActionCategory::Interact),
        "+use_alt" => ("备用交互", ActionCategory::Interact),
        "+offhand1" => ("战术技能", ActionCategory::Skill1),
        "+offhand2" => ("辅助技能 2", ActionCategory::Skill2),
        "+offhand3" => ("辅助技能 3", ActionCategory::Skill3),
        "+offhand4" => ("终极技能", ActionCategory::Ultimate),
        "+melee" => ("近战攻击", ActionCategory::Other),
        "+ping" => ("标记", ActionCategory::Comms),
        "+pushtotalk" => ("语音", ActionCategory::Comms),
        "+strafe" => ("侧身", ActionCategory::Other),
        "weapon_inspect" => ("检视武器", ActionCategory::Other),
        "toggle_inventory" => ("背包", ActionCategory::Inventory),
        "toggle_map" => ("地图", ActionCategory::Inventory),
        "weaponselectprimary0" => ("武器 1", ActionCategory::WeaponSwitch),
        "weaponselectprimary1" => ("武器 2", ActionCategory::WeaponSwitch),
        "weaponselectprimary2" => ("武器 3", ActionCategory::WeaponSwitch),
        "weaponselectordnance" => ("投掷物", ActionCategory::Item),
        "chat_wheel" => ("聊天轮盘", ActionCategory::Comms),
        "toggleconsole" => ("控制台", ActionCategory::System),
        "ingamemenu_activate" => ("游戏菜单", ActionCategory::System),
        _ => ("", ActionCategory::Other),
    };
    if category != ActionCategory::Other || !label.is_empty() {
        return (label.to_string(), category);
    }
    (humanize_identifier(trimmed), ActionCategory::Other)
}

#[allow(clippy::type_complexity)]
const APEX_BASELINE: &[(&str, &str, ActionCategory, &str)] = &[
    ("+forward", "前进", ActionCategory::MoveForward, "W"),
    ("+backward", "后退", ActionCategory::MoveBack, "S"),
    ("+moveleft", "左移", ActionCategory::MoveLeft, "A"),
    ("+moveright", "右移", ActionCategory::MoveRight, "D"),
    ("+jump", "跳跃", ActionCategory::Jump, "SPACE"),
    ("+duck", "蹲下", ActionCategory::Crouch, "LCTRL"),
    ("+toggle_duck", "切换蹲伏", ActionCategory::Crouch, "C"),
    ("+speed", "疾跑", ActionCategory::Sprint, "LSHIFT"),
    ("+attack", "开火", ActionCategory::PrimaryFire, "MOUSE1"),
    ("+zoom", "瞄准", ActionCategory::SecondaryAim, "MOUSE2"),
    ("+reload", "换弹", ActionCategory::Reload, "R"),
    ("+use", "交互", ActionCategory::Interact, "E"),
    ("+use_long", "长按交互", ActionCategory::Interact, "E"),
    ("+offhand1", "战术技能", ActionCategory::Skill1, "Q"),
    ("+offhand4", "终极技能", ActionCategory::Ultimate, "Z"),
    (
        "weaponSelectPrimary0",
        "武器 1",
        ActionCategory::WeaponSwitch,
        "1",
    ),
    (
        "weaponSelectPrimary1",
        "武器 2",
        ActionCategory::WeaponSwitch,
        "2",
    ),
    (
        "weaponSelectPrimary2",
        "武器 3",
        ActionCategory::WeaponSwitch,
        "3",
    ),
    ("weaponSelectOrdnance", "投掷物", ActionCategory::Item, "G"),
    ("+scriptCommand4", "物品轮盘", ActionCategory::Item, "4"),
    (
        "use_consumable HEALTH_SMALL",
        "小型治疗物品",
        ActionCategory::Item,
        "5",
    ),
    (
        "use_consumable HEALTH_LARGE",
        "大型治疗物品",
        ActionCategory::Item,
        "6",
    ),
    (
        "use_consumable SHIELD_SMALL",
        "小型护盾电池",
        ActionCategory::Item,
        "7",
    ),
    (
        "use_consumable SHIELD_LARGE",
        "大型护盾电池",
        ActionCategory::Item,
        "8",
    ),
    (
        "use_consumable PHOENIX_KIT",
        "凤凰治疗包",
        ActionCategory::Item,
        "9",
    ),
    ("toggle_inventory", "背包", ActionCategory::Inventory, "TAB"),
    ("toggle_map", "地图", ActionCategory::Inventory, "M"),
    (
        "ping_specific_type ENEMY",
        "标记敌人",
        ActionCategory::Comms,
        "F",
    ),
    ("+ping", "标记", ActionCategory::Comms, "MOUSE3"),
    ("+pushtotalk", "语音", ActionCategory::Comms, "T"),
    ("+melee", "近战攻击", ActionCategory::Other, "V"),
    ("weapon_inspect", "检视武器", ActionCategory::Other, "N"),
    ("chat_wheel", "聊天轮盘", ActionCategory::Comms, "F1"),
    ("toggleconsole", "控制台", ActionCategory::System, "`"),
    (
        "ingamemenu_activate",
        "游戏菜单",
        ActionCategory::System,
        "ESCAPE",
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    const SYNTHETIC_SETTINGS: &str = r#"
// synthetic Apex fixture (not real account data)
cc_linger_time "1.0"
bind_US_standard "1" "weaponSelectPrimary0" 0
bind_US_standard "2" "weaponSelectPrimary1" 0
bind_US_standard "3" "weaponSelectPrimary2" 0
bind_US_standard "4" "+scriptCommand4" 0
bind_held_US_standard "4" "+scriptCommand2" 0
bind_US_standard "5" "use_consumable HEALTH_SMALL" 0
bind_US_standard "q" "+offhand1" 0
bind_US_standard "z" "+offhand4" 0
bind_US_standard "e" "+use; +use_long" 0
bind_US_standard "a" "+moveleft" 0
bind_US_standard "d" "+moveright" 0
bind_US_standard "w" "+forward" 0
bind_US_standard "s" "+backward" 0
bind_US_standard "SPACE" "+jump" 0
bind_US_standard "LCTRL" "+duck" 0
bind_US_standard "LSHIFT" "+speed" 0
bind_US_standard "R" "+reload" 0
bind_US_standard "MOUSE1" "+attack" 0
bind_US_standard "MOUSE2" "+zoom" 0
bind_US_standard "MWHEELDOWN" "+jump" 1
bind_US_standard "MWHEELUP" "+forward" 1
bind_US_standard "TAB" "toggle_inventory" 0
bind_US_standard "F" "ping_specific_type ENEMY" 0
bind_US_standard "MOUSE3" "+ping" 0
bind_US_standard "A_BUTTON" "+ability 0" 0
bind_US_standard "UP" "+ability 10" 0
"#;

    #[test]
    fn real_shaped_bind_lines_are_parsed() {
        let result = parse_settings_cfg(SYNTHETIC_SETTINGS);
        assert_eq!(result.parsed_bind_lines, 26);
        let find = |id: &str| {
            result
                .bindings
                .iter()
                .find(|b| b.action_id == id)
                .unwrap_or_else(|| panic!("缺少动作 {id}"))
        };
        assert_eq!(find("+forward").tokens, vec![KEY_W, WHEEL_UP]);
        assert!(
            !find("+forward").is_default,
            "自定义行 flag=1 应标记为非默认"
        );
        assert_eq!(find("+forward").label, "前进");
        assert_eq!(find("+forward").category, ActionCategory::MoveForward);
        // 多命令用分号分隔：两条动作都绑定 E
        assert_eq!(find("+use").tokens, vec![KEY_E]);
        assert_eq!(find("+use_long").tokens, vec![KEY_E]);
        assert_eq!(find("+use_long").label, "长按交互");
        assert!(find("+use").is_default);
        // 鼠标、滚轮、键盘
        assert_eq!(find("+attack").tokens, vec![MOUSE_LEFT]);
        assert_eq!(find("+attack").category, ActionCategory::PrimaryFire);
        assert_eq!(find("+zoom").tokens, vec![MOUSE_RIGHT]);
        assert_eq!(find("+jump").tokens, vec![KEY_SPACE, WHEEL_DOWN]);
        assert_eq!(find("+offhand1").tokens, vec![KEY_Q]);
        assert_eq!(find("+offhand1").category, ActionCategory::Skill1);
        assert_eq!(find("+offhand4").tokens, vec![KEY_Z]);
        assert_eq!(find("+offhand4").category, ActionCategory::Ultimate);
        assert_eq!(find("use_consumable HEALTH_SMALL").tokens, vec![KEY_5]);
        assert_eq!(find("use_consumable HEALTH_SMALL").label, "小型治疗物品");
        // bind_held 与 bind_US_standard 同键不同动作
        assert_eq!(find("+scriptCommand4").tokens, vec![KEY_4]);
        assert_eq!(find("+scriptCommand2").tokens, vec![KEY_4]);
        // 手柄绑定使用 128+ Token
        assert_eq!(find("+ability 0").tokens, vec![GAMEPAD_A]);
        assert_eq!(find("+ability 10").tokens, vec![GAMEPAD_DPAD_UP]);
    }

    #[test]
    fn comments_and_semicolon_commands_do_not_confuse_tokenizer() {
        let text = "// bind_US_standard \"x\" \"+attack\" 0\nbind_US_standard \"e\" \"+use; +use_long\" 0 // trailing";
        let result = parse_settings_cfg(text);
        assert_eq!(result.parsed_bind_lines, 1);
        assert_eq!(result.bindings.len(), 2);
        assert!(result.bindings.iter().all(|b| b.tokens == vec![KEY_E]));
    }

    #[test]
    fn autoexec_overlay_applies_in_order_and_warns() {
        let autoexec = r#"
bind_US_standard "w" "+forward" 0
bind_US_standard "x" "+moveleft" 0
bind_US_standard "w" "+backward" 1
"#;
        let result = parse_apex_texts(Some(SYNTHETIC_SETTINGS), Some(autoexec));
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w == "检测到 autoexec.cfg 外部覆盖")
        );
        let find = |id: &str| result.bindings.iter().find(|b| b.action_id == id).unwrap();
        // autoexec 重新绑定：w 从 +forward 移到 +backward（+backward 原 S 仍在），
        // x 加入 +moveleft（原 A 仍在）；被移走的键不再出现在旧动作上。
        assert!(!find("+forward").tokens.contains(&KEY_W));
        assert!(find("+forward").tokens.contains(&WHEEL_UP));
        assert_eq!(find("+backward").tokens, vec![KEY_S, KEY_W]);
        assert_eq!(find("+moveleft").tokens, vec![KEY_A, KEY_X]);
        assert!(!find("+moveleft").is_default);
        assert!(!find("+forward").is_default);
        // 被 autoexec 覆盖到的动作一律非默认
        assert!(!find("+backward").is_default);
    }

    #[test]
    fn autoexec_unbindall_and_unbind_clear_bindings_but_keep_entries() {
        let autoexec = "unbindall\nbind_US_standard \"u\" \"+use\" 0\n";
        let result = parse_apex_texts(Some(SYNTHETIC_SETTINGS), Some(autoexec));
        let use_binding = result
            .bindings
            .iter()
            .find(|b| b.action_id == "+use")
            .unwrap();
        assert_eq!(use_binding.tokens, vec![KEY_U]);
        assert_eq!(
            result
                .bindings
                .iter()
                .filter(|b| !b.tokens.is_empty())
                .count(),
            1,
            "unbindall 之后只应剩 +use 一个有效绑定"
        );
        // 显式未绑定的条目仍在（不被丢弃）
        assert!(
            result
                .bindings
                .iter()
                .any(|b| b.action_id == "+forward" && b.tokens.is_empty())
        );

        let autoexec2 = "unbind \"w\"\n";
        let result2 = parse_apex_texts(Some(SYNTHETIC_SETTINGS), Some(autoexec2));
        let forward = result2
            .bindings
            .iter()
            .find(|b| b.action_id == "+forward")
            .unwrap();
        assert!(!forward.tokens.contains(&KEY_W));
        assert!(forward.tokens.contains(&WHEEL_UP));
        assert!(result2.warnings.iter().all(|w| !w.contains("autoexec")));
    }

    #[test]
    fn empty_file_and_missing_file_fall_back_to_preset_with_warning() {
        let empty = parse_apex_texts(Some(""), None);
        assert!(empty.bindings.len() >= 20);
        assert!(
            empty
                .warnings
                .iter()
                .any(|w| w.contains("未解析到 bind 行") && w.contains("默认预设"))
        );
        assert!(
            empty
                .bindings
                .iter()
                .any(|b| b.action_id == "+forward" && b.tokens == vec![KEY_W])
        );
        assert!(
            empty
                .bindings
                .iter()
                .any(|b| b.action_id == "weaponSelectPrimary0"
                    && b.category == ActionCategory::WeaponSwitch)
        );

        let missing = parse_apex_texts(None, None);
        assert!(
            missing
                .warnings
                .iter()
                .any(|w| w.contains("未找到 Apex 本地键位配置") && w.contains("默认预设"))
        );
        assert_eq!(missing.bindings, default_bindings());
        assert!(missing.bindings.iter().all(|b| b.is_default));
    }

    #[test]
    fn unknown_keys_are_reported_not_panicking() {
        let result = parse_settings_cfg(
            "bind_US_standard \"NOT_A_KEY\" \"+forward\" 0\nbind_US_standard \"w\" \"+forward\" 0\n",
        );
        assert_eq!(result.parsed_bind_lines, 2);
        assert_eq!(result.unknown_keys, vec!["NOT_A_KEY".to_string()]);
        let with_auto = parse_apex_texts(
            Some(SYNTHETIC_SETTINGS),
            Some("bind_US_standard \"WHAT\" \"+jump\" 0\n"),
        );
        assert!(
            with_auto
                .warnings
                .iter()
                .any(|w| w.contains("无法识别的 Apex 按键"))
        );
    }
}
