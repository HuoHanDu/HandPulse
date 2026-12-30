//! 英雄联盟（League of Legends）键位解析。
//!
//! 两个本地来源，严格合并（不会只取其一）：
//! 1. `Config/PersistedSettings.json` 中 `files[name=="Input.ini"].sections` 的 `GameEvents` /
//!    `HUDEvents` / `Quickbinds` / `ShopEvents` 等节（服务端同步镜像）；
//! 2. 同一 `Config` 目录下可选的 `input.ini`（INI 文本，旧式本地输入配置）。
//!    两者按"旧文件先并入、新文件覆盖同名键"合并；时间戳相同或缺失时 `PersistedSettings.json` 优先。
//!
//! 仅读取 `Input.ini` 相关节，**不读取/不保存** `Game.cfg` 里的任何账号字段（LastKnownUser 等）。
//!
//! 施法动作族（`evtCastSpell1..4` ↔ `evtSmartCastSpell1..4`、召唤师技能 `evtCastAvatarSpell1..2`、
//! `evtCastRoleBound`、物品 `evtUseItem1..6`/`evtCastItemN` ↔ `evtSmartCastItemN`、饰品
//! `evtUseVisionItem` ↔ `evtSmartCastVisionItem`）只在结果中出现一条：
//! - 主条目（`evtCast*` / `evtUse*`）有非空绑定时使用主条目；
//! - 主条目为 `[<Unbound>]`/空时，回退到对应的旧式 Smart Cast 条目（若非空）；
//! - 两者都空 → 保留一条空绑定（显式未绑定）；
//! - `[Quickbinds]` 的 `evtCastXsmart`/`evtUseItemNsmart` 决定标签后缀（快捷施法/普通施法）与默认值判断。
//!
//! 其余 `evtSmartCast*`/`evtSelfCast*`/`evtNormalCast*`/`evtSmartPlus*` 是同一动作的修饰键变体，
//! 不作为独立动作输出，避免同一按键被重复计为多个动作。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::key_normalizer::{KeyResolution, normalize_key};
use crate::model::*;
use crate::parsers::{make_binding, push_warning};
use crate::scanner::ScanEnv;
use crate::util::{file_mtime_ts, humanize_identifier, path_string, read_text_capped, sha256_hex};

pub const GAME_ID: &str = "league_of_legends";
pub const DISPLAY_NAME: &str = "英雄联盟";
pub const GENRE: &str = "moba";
/// 本地文件为服务端同步镜像的提示（解析成功时始终附带）。
pub const SYNC_MIRROR_WARNING: &str = "本地文件为服务端同步镜像，进出对局后更新";

const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 设置容器
// ---------------------------------------------------------------------------

/// LoL `Input.ini` 相关的节 → 键 → 值。节名与键名大小写不敏感；值原样保存。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LolSettings {
    sections: BTreeMap<String, BTreeMap<String, (String, String)>>,
}

impl LolSettings {
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入/覆盖一个设置项。
    pub fn set(&mut self, section: &str, name: &str, value: impl Into<String>) {
        let section_key = section.trim().to_ascii_lowercase();
        let name_key = name.trim().to_ascii_lowercase();
        if section_key.is_empty() || name_key.is_empty() {
            return;
        }
        self.sections
            .entry(section_key)
            .or_default()
            .insert(name_key, (name.trim().to_string(), value.into()));
    }

    /// 读取一个设置项（节名/键名大小写不敏感）。
    pub fn get(&self, section: &str, name: &str) -> Option<&str> {
        self.sections
            .get(&section.to_ascii_lowercase())?
            .get(&name.to_ascii_lowercase())
            .map(|(_, value)| value.as_str())
    }

    /// 某个节里的设置项数量。
    pub fn section_len(&self, section: &str) -> usize {
        self.sections
            .get(&section.to_ascii_lowercase())
            .map(BTreeMap::len)
            .unwrap_or(0)
    }

    /// 全部设置项数量。
    pub fn total_entries(&self) -> usize {
        self.sections.values().map(BTreeMap::len).sum()
    }

    /// 是否包含任意设置项。
    pub fn has_any(&self) -> bool {
        self.total_entries() > 0
    }

    /// 用 `other` 覆盖合并（同名节同名键以 `other` 为准，大小写不敏感）。
    pub fn merge_from(&mut self, other: &LolSettings) {
        for (section, entries) in &other.sections {
            let target = self.sections.entry(section.clone()).or_default();
            for (name, (orig, value)) in entries {
                target.insert(name.clone(), (orig.clone(), value.clone()));
            }
        }
    }

    /// 遍历某一节的 (小写键名, 原始键名, 值)，按小写键名排序。
    fn entries<'a>(
        &'a self,
        section: &str,
    ) -> impl Iterator<Item = (&'a str, &'a str, &'a str)> + 'a {
        self.sections
            .get(&section.to_ascii_lowercase())
            .into_iter()
            .flat_map(|entries| entries.iter())
            .map(|(lower, (orig, value))| (lower.as_str(), orig.as_str(), value.as_str()))
    }
}

/// 解析 `PersistedSettings.json` 文本，仅提取 `files[name=="Input.ini"].sections`。
///
/// - JSON 非法 / 缺少 `files` 数组 → `Err`；
/// - JSON 合法但没有 `Input.ini` 条目 → `Ok(空设置)`（由调用方决定是否回退）。
pub fn parse_persisted_json(text: &str) -> Result<LolSettings, String> {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let root: serde_json::Value = serde_json::from_str(stripped)
        .map_err(|err| format!("PersistedSettings.json 解析失败: {err}"))?;
    let files = root
        .get("files")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "PersistedSettings.json 缺少 files 数组".to_string())?;
    let mut settings = LolSettings::default();
    for file in files {
        let name = file.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if !name.eq_ignore_ascii_case("Input.ini") {
            continue;
        }
        let Some(sections) = file.get("sections").and_then(|v| v.as_array()) else {
            continue;
        };
        for section in sections {
            let section_name = section.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if section_name.trim().is_empty() {
                continue;
            }
            let Some(items) = section.get("settings").and_then(|v| v.as_array()) else {
                continue;
            };
            for item in items {
                let Some(key) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let value = match item.get("value") {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(other) => crate::util::json_scalar_to_string(other).unwrap_or_default(),
                    None => String::new(),
                };
                settings.set(section_name, key, value);
            }
        }
    }
    Ok(settings)
}

/// 解析 `input.ini` 文本（`[Section]` + `key=value`；忽略 `;`/`#` 注释行）。
pub fn parse_input_ini(text: &str) -> LolSettings {
    let mut settings = LolSettings::default();
    let mut current: Option<String> = None;
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let section = inner.trim();
            current = if section.is_empty() {
                None
            } else {
                Some(section.to_string())
            };
            continue;
        }
        if let Some((key, value)) = line.split_once('=')
            && let Some(section) = &current
        {
            let key = key.trim();
            if !key.is_empty() {
                settings.set(section, key, value.trim().to_string());
            }
        }
    }
    settings
}

/// 文本级解析结果（persisted JSON + 可选 input.ini）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LolTextOutcome {
    pub bindings: Vec<ActionBinding>,
    pub warnings: Vec<String>,
    /// 是否至少从一份来源解析出了设置项。
    pub parsed: bool,
    /// 合并后的设置项数量。
    pub settings_entries: usize,
}

/// 合并解析 `PersistedSettings.json`（可空）与同目录 `input.ini`（可空，覆盖前者同名键）。
///
/// 两个来源都会进入合并；`input.ini` 用于覆盖 `PersistedSettings.json` 中的同名项。
/// 解析不到任何设置项时降级为内置默认预设并给出 warning。
pub fn parse_lol_texts(persisted_json: Option<&str>, input_ini: Option<&str>) -> LolTextOutcome {
    let mut merged = LolSettings::default();
    let mut warnings = Vec::new();
    let mut parsed = false;

    if let Some(json) = persisted_json {
        match parse_persisted_json(json) {
            Ok(settings) => {
                if settings.has_any() {
                    merged.merge_from(&settings);
                    parsed = true;
                } else {
                    push_warning(
                        &mut warnings,
                        "PersistedSettings.json 中没有 Input.ini 绑定段（仅读取 Input.ini 相关节）",
                    );
                }
            }
            Err(err) => push_warning(&mut warnings, err),
        }
    }
    if let Some(ini) = input_ini {
        let settings = parse_input_ini(ini);
        if settings.has_any() {
            merged.merge_from(&settings);
            parsed = true;
        }
    }

    if !parsed {
        push_warning(
            &mut warnings,
            "未能解析英雄联盟本地键位配置（PersistedSettings.json / input.ini），已使用默认预设",
        );
        return LolTextOutcome {
            bindings: default_bindings(),
            warnings,
            parsed: false,
            settings_entries: 0,
        };
    }

    let built = build_bindings(&merged);
    for w in built.warnings {
        push_warning(&mut warnings, w);
    }
    let mut bindings = built.bindings;
    if bindings.is_empty() {
        push_warning(
            &mut warnings,
            "英雄联盟本地键位配置中没有可用绑定，已使用默认预设",
        );
        bindings = default_bindings();
    } else {
        push_warning(&mut warnings, SYNC_MIRROR_WARNING);
    }
    LolTextOutcome {
        bindings,
        warnings,
        parsed: true,
        settings_entries: merged.total_entries(),
    }
}

// ---------------------------------------------------------------------------
// 施法动作族与默认值
// ---------------------------------------------------------------------------

struct FamilyDef {
    action_id: &'static str,
    label: &'static str,
    category: ActionCategory,
    default_value: &'static str,
    default_quickbind: bool,
    /// 主条目的候选键（按优先级；通常只有一个）。
    primary_keys: &'static [&'static str],
    /// 旧式 Smart Cast 互补条目。
    legacy_smart_key: &'static str,
    quickbind_key: &'static str,
}

const FAMILIES: &[FamilyDef] = &[
    FamilyDef {
        action_id: "evtCastSpell1",
        label: "技能 1",
        category: ActionCategory::Skill1,
        default_value: "[q]",
        default_quickbind: true,
        primary_keys: &["evtCastSpell1"],
        legacy_smart_key: "evtSmartCastSpell1",
        quickbind_key: "evtCastSpell1smart",
    },
    FamilyDef {
        action_id: "evtCastSpell2",
        label: "技能 2",
        category: ActionCategory::Skill2,
        default_value: "[w]",
        default_quickbind: true,
        primary_keys: &["evtCastSpell2"],
        legacy_smart_key: "evtSmartCastSpell2",
        quickbind_key: "evtCastSpell2smart",
    },
    FamilyDef {
        action_id: "evtCastSpell3",
        label: "技能 3",
        category: ActionCategory::Skill3,
        default_value: "[e]",
        default_quickbind: true,
        primary_keys: &["evtCastSpell3"],
        legacy_smart_key: "evtSmartCastSpell3",
        quickbind_key: "evtCastSpell3smart",
    },
    FamilyDef {
        action_id: "evtCastSpell4",
        label: "技能 4",
        category: ActionCategory::Ultimate,
        default_value: "[r]",
        default_quickbind: true,
        primary_keys: &["evtCastSpell4"],
        legacy_smart_key: "evtSmartCastSpell4",
        quickbind_key: "evtCastSpell4smart",
    },
    FamilyDef {
        action_id: "evtCastAvatarSpell1",
        label: "召唤师技能 1",
        category: ActionCategory::Skill1,
        default_value: "[d]",
        default_quickbind: true,
        primary_keys: &["evtCastAvatarSpell1"],
        legacy_smart_key: "evtSmartCastAvatarSpell1",
        quickbind_key: "evtCastAvatarSpell1smart",
    },
    FamilyDef {
        action_id: "evtCastAvatarSpell2",
        label: "召唤师技能 2",
        category: ActionCategory::Skill2,
        default_value: "[f]",
        default_quickbind: true,
        primary_keys: &["evtCastAvatarSpell2"],
        legacy_smart_key: "evtSmartCastAvatarSpell2",
        quickbind_key: "evtCastAvatarSpell2smart",
    },
    FamilyDef {
        action_id: "evtCastRoleBound",
        label: "角色绑定技能",
        category: ActionCategory::Other,
        default_value: "[v]",
        default_quickbind: true,
        primary_keys: &["evtCastRoleBound"],
        legacy_smart_key: "evtSmartCastRoleBound",
        quickbind_key: "evtCastRoleBoundsmart",
    },
    FamilyDef {
        action_id: "evtUseItem1",
        label: "物品 1",
        category: ActionCategory::Item,
        default_value: "[1]",
        default_quickbind: false,
        primary_keys: &["evtUseItem1", "evtCastItem1"],
        legacy_smart_key: "evtSmartCastItem1",
        quickbind_key: "evtUseItem1smart",
    },
    FamilyDef {
        action_id: "evtUseItem2",
        label: "物品 2",
        category: ActionCategory::Item,
        default_value: "[2]",
        default_quickbind: false,
        primary_keys: &["evtUseItem2", "evtCastItem2"],
        legacy_smart_key: "evtSmartCastItem2",
        quickbind_key: "evtUseItem2smart",
    },
    FamilyDef {
        action_id: "evtUseItem3",
        label: "物品 3",
        category: ActionCategory::Item,
        default_value: "[3]",
        default_quickbind: false,
        primary_keys: &["evtUseItem3", "evtCastItem3"],
        legacy_smart_key: "evtSmartCastItem3",
        quickbind_key: "evtUseItem3smart",
    },
    FamilyDef {
        action_id: "evtUseItem4",
        label: "物品 4",
        category: ActionCategory::Item,
        default_value: "[5]",
        default_quickbind: false,
        primary_keys: &["evtUseItem4", "evtCastItem4"],
        legacy_smart_key: "evtSmartCastItem4",
        quickbind_key: "evtUseItem4smart",
    },
    FamilyDef {
        action_id: "evtUseItem5",
        label: "物品 5",
        category: ActionCategory::Item,
        default_value: "[6]",
        default_quickbind: false,
        primary_keys: &["evtUseItem5", "evtCastItem5"],
        legacy_smart_key: "evtSmartCastItem5",
        quickbind_key: "evtUseItem5smart",
    },
    FamilyDef {
        action_id: "evtUseItem6",
        label: "物品 6",
        category: ActionCategory::Item,
        default_value: "[7]",
        default_quickbind: false,
        primary_keys: &["evtUseItem6", "evtCastItem6"],
        legacy_smart_key: "evtSmartCastItem6",
        quickbind_key: "evtUseItem6smart",
    },
    FamilyDef {
        action_id: "evtUseVisionItem",
        label: "侦查守卫",
        category: ActionCategory::Item,
        default_value: "[4]",
        default_quickbind: false,
        primary_keys: &["evtUseVisionItem", "evtCastVisionItem"],
        legacy_smart_key: "evtSmartCastVisionItem",
        quickbind_key: "evtUseVisionItemsmart",
    },
];

/// 常规 GameEvents 动作（非施法族）：(event id, 中文标签, 分类, 默认原始键值)。
const LOL_GAME_ACTIONS: &[(&str, &str, ActionCategory, &str)] = &[
    ("evtUseItem7", "回城", ActionCategory::Other, "[b]"),
    (
        "evtLevelSpell1",
        "升级技能 1",
        ActionCategory::Skill1,
        "[Ctrl][q]",
    ),
    (
        "evtLevelSpell2",
        "升级技能 2",
        ActionCategory::Skill2,
        "[Ctrl][w]",
    ),
    (
        "evtLevelSpell3",
        "升级技能 3",
        ActionCategory::Skill3,
        "[Ctrl][e]",
    ),
    (
        "evtLevelSpell4",
        "升级技能 4",
        ActionCategory::Ultimate,
        "[Ctrl][r]",
    ),
    (
        "evtPlayerMoveClick",
        "移动（右键）",
        ActionCategory::MoveForward,
        "[Button 2]",
    ),
    (
        "evtPlayerAttackMove",
        "攻击移动",
        ActionCategory::PrimaryFire,
        "[a],[x]",
    ),
    (
        "evtPlayerAttackMoveClick",
        "攻击移动（点击）",
        ActionCategory::PrimaryFire,
        "[Shift][Button 2]",
    ),
    (
        "evtPlayerAttackOnlyClick",
        "仅攻击英雄",
        ActionCategory::PrimaryFire,
        "[ ]",
    ),
    (
        "evtPlayerStopPosition",
        "停止移动",
        ActionCategory::Other,
        "[s]",
    ),
    (
        "evtPlayerHoldPosition",
        "原地站立",
        ActionCategory::Other,
        "[j]",
    ),
    ("evtOpenShop", "打开商店", ActionCategory::Inventory, "[p]"),
    (
        "evtShowScoreBoard",
        "计分板",
        ActionCategory::Inventory,
        "[o]",
    ),
    (
        "evtShowCharacterMenu",
        "英雄信息",
        ActionCategory::Inventory,
        "[c]",
    ),
    (
        "evtShowHealthBars",
        "显示血条",
        ActionCategory::Other,
        "[ ]",
    ),
    (
        "evtShowSummonerNames",
        "显示召唤师名称",
        ActionCategory::Other,
        "[ ]",
    ),
    (
        "evtChatHistory",
        "聊天记录",
        ActionCategory::Comms,
        "[Ctrl][z]",
    ),
    ("evtPushToTalk", "按住说话", ActionCategory::Comms, "[ ]"),
    (
        "evtPushToTalkTeam",
        "按住说话（队伍）",
        ActionCategory::Comms,
        "[<Unbound>]",
    ),
    ("evtEmoteJoke", "讲笑话", ActionCategory::Comms, "[Ctrl][1]"),
    ("evtEmoteTaunt", "嘲讽", ActionCategory::Comms, "[Ctrl][2]"),
    ("evtEmoteDance", "跳舞", ActionCategory::Comms, "[Ctrl][3]"),
    ("evtEmoteLaugh", "大笑", ActionCategory::Comms, "[Ctrl][4]"),
    (
        "evtEmoteToggle",
        "表情开关",
        ActionCategory::Comms,
        "[Ctrl][5]",
    ),
    (
        "evtRadialEmoteInstantOpen",
        "表情轮盘",
        ActionCategory::Comms,
        "[t]",
    ),
    (
        "evtRadialEmoteOpen",
        "打开表情轮盘",
        ActionCategory::Comms,
        "[ ]",
    ),
    (
        "evtChampMasteryDisplay",
        "展示英雄成就",
        ActionCategory::Comms,
        "[Ctrl][6]",
    ),
    (
        "evtChampionOnly",
        "仅以英雄为目标",
        ActionCategory::Other,
        "[`]",
    ),
    (
        "evtCameraLockToggle",
        "切换镜头锁定",
        ActionCategory::Camera,
        "[y]",
    ),
    (
        "evtCameraSnap",
        "镜头回中",
        ActionCategory::Camera,
        "[Space]",
    ),
    (
        "evtScrollUp",
        "镜头向上滚动",
        ActionCategory::Camera,
        "[Up Arrow]",
    ),
    (
        "evtScrollDown",
        "镜头向下滚动",
        ActionCategory::Camera,
        "[Down Arrow]",
    ),
    (
        "evtScrollLeft",
        "镜头向左滚动",
        ActionCategory::Camera,
        "[Left Arrow]",
    ),
    (
        "evtScrollRight",
        "镜头向右滚动",
        ActionCategory::Camera,
        "[Right Arrow]",
    ),
    (
        "evtSelectAlly1",
        "选择队友 1",
        ActionCategory::Camera,
        "[F2]",
    ),
    (
        "evtSelectAlly2",
        "选择队友 2",
        ActionCategory::Camera,
        "[F3]",
    ),
    (
        "evtSelectAlly3",
        "选择队友 3",
        ActionCategory::Camera,
        "[F4]",
    ),
    (
        "evtSelectAlly4",
        "选择队友 4",
        ActionCategory::Camera,
        "[F5]",
    ),
    ("evtSelectSelf", "选择自己", ActionCategory::Camera, "[F1]"),
    ("evtSysMenu", "系统菜单", ActionCategory::System, "[Esc]"),
    (
        "evtToggleMouseClip",
        "锁定鼠标",
        ActionCategory::System,
        "[F9]",
    ),
    (
        "evtToggleFPSAndLatency",
        "显示帧率与延迟",
        ActionCategory::System,
        "[Ctrl][f]",
    ),
    (
        "evtTogglePlayerStats",
        "显示英雄属性",
        ActionCategory::Other,
        "[Ctrl][c]",
    ),
    (
        "evtToggleDeathRecapShowcase",
        "死亡回放",
        ActionCategory::Other,
        "[n]",
    ),
    (
        "evtToggleMinionHealthBars",
        "切换小兵血条",
        ActionCategory::Other,
        "",
    ),
    (
        "evtPlayerPing",
        "信号标记（Alt+左键）",
        ActionCategory::Comms,
        "[Alt][Button 1]",
    ),
    (
        "evtPlayerPingDanger",
        "危险信号",
        ActionCategory::Comms,
        "[Ctrl][Button 1]",
    ),
    (
        "evtPlayerPingCursor",
        "标记光标位置",
        ActionCategory::Comms,
        "[g]",
    ),
    (
        "evtOnUIMouse4Pan",
        "界面平移",
        ActionCategory::Camera,
        "[Button 3]",
    ),
    (
        "evtPetMoveClick",
        "宠物移动",
        ActionCategory::Other,
        "[Alt][Button 2],[Ctrl][Button 2]",
    ),
    (
        "evtReciprocityTrigger",
        "互动表情",
        ActionCategory::Comms,
        "[u]",
    ),
    (
        "evtReciprocityMyBadTrigger",
        "我的锅表情",
        ActionCategory::Comms,
        "[i]",
    ),
    (
        "evtShowVoicePanel",
        "显示语音面板",
        ActionCategory::Comms,
        "[ ]",
    ),
    (
        "evtDragScrollLock",
        "拖动滚动锁",
        ActionCategory::Camera,
        "[ ]",
    ),
    ("evtDrawHud", "绘制 HUD 开关", ActionCategory::Other, "[ ]"),
];

/// HUDEvents 动作：(event id, 中文标签, 分类, 默认原始键值)。
const LOL_HUD_ACTIONS: &[(&str, &str, ActionCategory, &str)] = &[
    (
        "evtHoldShowScoreBoard",
        "按住显示计分板",
        ActionCategory::Inventory,
        "[Tab]",
    ),
    (
        "evtToggleDeathRecapShowcase",
        "死亡回放",
        ActionCategory::Other,
        "[n]",
    ),
    (
        "evtToggleFPSAndLatency",
        "显示帧率与延迟",
        ActionCategory::System,
        "[Ctrl][f]",
    ),
    (
        "evtToggleMouseClip",
        "锁定鼠标",
        ActionCategory::System,
        "[F9]",
    ),
    (
        "evtTogglePlayerStats",
        "显示英雄属性",
        ActionCategory::Other,
        "[Ctrl][c]",
    ),
];

/// ShopEvents 动作：(event id, 中文标签, 分类, 默认原始键值)。
const LOL_SHOP_ACTIONS: &[(&str, &str, ActionCategory, &str)] = &[
    (
        "evtShopFocusSearch",
        "商店搜索",
        ActionCategory::Inventory,
        "[Ctrl][l],[Ctrl][Return]",
    ),
    (
        "evtShopSwitchTabs",
        "切换商店标签",
        ActionCategory::Inventory,
        "[Ctrl][Tab]",
    ),
];

fn baseline_settings() -> LolSettings {
    let mut settings = LolSettings::default();
    for def in FAMILIES {
        settings.set("GameEvents", def.primary_keys[0], def.default_value);
        settings.set(
            "Quickbinds",
            def.quickbind_key,
            if def.default_quickbind { "1" } else { "0" },
        );
    }
    for (id, _, _, raw) in LOL_GAME_ACTIONS {
        settings.set("GameEvents", id, *raw);
    }
    for (id, _, _, raw) in LOL_HUD_ACTIONS {
        settings.set("HUDEvents", id, *raw);
    }
    for (id, _, _, raw) in LOL_SHOP_ACTIONS {
        settings.set("ShopEvents", id, *raw);
    }
    settings
}

/// 英雄联盟内置默认键位（Q/W/E/R 技能、D/F 召唤师技能、物品/饰品、移动/攻击/镜头/商店等）。
pub fn default_bindings() -> Vec<ActionBinding> {
    build_bindings(&baseline_settings())
        .bindings
        .into_iter()
        .map(|mut b| {
            // 预设本身就是默认值（含默认即未绑定的动作，如 evtPushToTalk）。
            b.is_default = true;
            b
        })
        .collect()
}

/// 绑定构建结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LolBindings {
    pub bindings: Vec<ActionBinding>,
    pub warnings: Vec<String>,
}

/// 从合并后的设置构建绑定列表。
pub fn build_bindings(settings: &LolSettings) -> LolBindings {
    let baseline = baseline_settings();
    let mut out = LolBindings::default();
    let mut emitted: Vec<String> = Vec::new();

    // 1) 施法/物品族（每族一条绑定）。
    for def in FAMILIES {
        let present = def
            .primary_keys
            .iter()
            .any(|key| settings.get("GameEvents", key).is_some())
            || settings.get("GameEvents", def.legacy_smart_key).is_some()
            || settings.get("Quickbinds", def.quickbind_key).is_some();
        if !present {
            continue;
        }
        let effective = resolve_family(settings, def);
        for seg in &effective.unknown_keys {
            push_warning(
                &mut out.warnings,
                format!("无法识别的英雄联盟按键: {seg}（{}）", def.label),
            );
        }
        let default_res = resolve_family(&baseline, def);
        let is_default =
            effective.tokens == default_res.tokens && effective.modifiers == default_res.modifiers;
        let label = family_label(def, effective.quickbind);
        out.bindings.push(make_binding(
            def.action_id,
            label,
            def.category,
            effective.tokens,
            effective.modifiers,
            None,
            is_default,
        ));
        for key in def.primary_keys {
            let lower = key.to_ascii_lowercase();
            if !emitted.iter().any(|e| e == &lower) {
                emitted.push(lower);
            }
        }
        for key in [def.legacy_smart_key, def.action_id] {
            let lower = key.to_ascii_lowercase();
            if !emitted.iter().any(|e| e == &lower) {
                emitted.push(lower);
            }
        }
    }

    // 2) 常规 GameEvents（按事件名排序；已知动作用中文标签，未知但已绑定的也保留）。
    collect_section(
        settings,
        "GameEvents",
        LOL_GAME_ACTIONS,
        &mut emitted,
        &mut out,
    );
    // 3) HUDEvents。
    collect_section(
        settings,
        "HUDEvents",
        LOL_HUD_ACTIONS,
        &mut emitted,
        &mut out,
    );
    // 4) ShopEvents。
    collect_section(
        settings,
        "ShopEvents",
        LOL_SHOP_ACTIONS,
        &mut emitted,
        &mut out,
    );

    out
}

fn collect_section(
    settings: &LolSettings,
    section: &str,
    meta_table: &[(&str, &str, ActionCategory, &str)],
    emitted: &mut Vec<String>,
    out: &mut LolBindings,
) {
    for (lower, orig, raw) in settings.entries(section) {
        if emitted.iter().any(|e| e == lower) {
            continue;
        }
        if is_excluded_alternate(lower) {
            emitted.push(lower.to_string());
            continue;
        }
        let meta = meta_table
            .iter()
            .find(|(id, _, _, _)| id.eq_ignore_ascii_case(lower));
        let chords = parse_chords(raw);
        for seg in &chords.unknown {
            push_warning(
                &mut out.warnings,
                format!("无法识别的英雄联盟按键: {seg}（{orig}）"),
            );
        }
        emitted.push(lower.to_string());
        if chords.tokens.is_empty() {
            // 显式未绑定：仅对已知动作保留空绑定条目。
            if let Some((id, label, category, _)) = meta {
                out.bindings.push(make_binding(
                    *id,
                    *label,
                    *category,
                    vec![],
                    vec![],
                    None,
                    false,
                ));
            }
            continue;
        }
        match meta {
            Some((id, label, category, default_raw)) => {
                let default_chords = parse_chords(default_raw);
                let is_default = chords.tokens == default_chords.tokens
                    && chords.modifiers == default_chords.modifiers;
                out.bindings.push(make_binding(
                    *id,
                    *label,
                    *category,
                    chords.tokens,
                    chords.modifiers,
                    None,
                    is_default,
                ));
            }
            None => {
                let (label, category) = generic_event_meta(orig);
                out.bindings.push(make_binding(
                    orig,
                    label,
                    category,
                    chords.tokens,
                    chords.modifiers,
                    None,
                    false,
                ));
            }
        }
    }
}

fn is_excluded_alternate(lower_event: &str) -> bool {
    lower_event.starts_with("evtsmartcast")
        || lower_event.starts_with("evtselfcast")
        || lower_event.starts_with("evtnormalcast")
        || lower_event.starts_with("evtsmartplus")
}

fn family_label(def: &FamilyDef, quickbind: bool) -> String {
    format!(
        "{}（{}）",
        def.label,
        if quickbind {
            "快捷施法"
        } else {
            "普通施法"
        }
    )
}

struct FamilyResolution {
    tokens: Vec<TokenId>,
    modifiers: Vec<TokenId>,
    quickbind: bool,
    unknown_keys: Vec<String>,
}

fn resolve_family(settings: &LolSettings, def: &FamilyDef) -> FamilyResolution {
    let quickbind = settings
        .get("Quickbinds", def.quickbind_key)
        .map(|v| v.trim() == "1")
        .unwrap_or(def.default_quickbind);
    let mut unknown_keys: Vec<String> = Vec::new();
    let mut chosen: Option<Chords> = None;

    // 主条目优先：同一族有多个候选主条目时取第一个有绑定的。
    for key in def.primary_keys {
        let Some(raw) = settings.get("GameEvents", key) else {
            continue;
        };
        let mut chords = parse_chords(raw);
        extend_unique(&mut unknown_keys, std::mem::take(&mut chords.unknown));
        if !chords.tokens.is_empty() {
            chosen = Some(chords);
            break;
        }
    }
    // 互补条目回退：主条目未绑定时使用非空的旧式 Smart Cast 条目。
    if chosen.is_none()
        && let Some(raw) = settings.get("GameEvents", def.legacy_smart_key)
    {
        let mut chords = parse_chords(raw);
        extend_unique(&mut unknown_keys, std::mem::take(&mut chords.unknown));
        if !chords.tokens.is_empty() {
            chosen = Some(chords);
        }
    }

    match chosen {
        Some(chords) => FamilyResolution {
            tokens: chords.tokens,
            modifiers: chords.modifiers,
            quickbind,
            unknown_keys,
        },
        None => FamilyResolution {
            tokens: Vec::new(),
            modifiers: Vec::new(),
            quickbind,
            unknown_keys,
        },
    }
}

fn extend_unique(target: &mut Vec<String>, source: Vec<String>) {
    for item in source {
        if !target.iter().any(|x| x.eq_ignore_ascii_case(&item)) {
            target.push(item);
        }
    }
}

fn generic_event_meta(orig: &str) -> (String, ActionCategory) {
    let lower = orig.to_ascii_lowercase();
    let category = if lower.contains("ping")
        || lower.contains("chat")
        || lower.contains("emote")
        || lower.contains("voice")
    {
        ActionCategory::Comms
    } else if lower.contains("camera") || lower.contains("scroll") || lower.contains("select") {
        ActionCategory::Camera
    } else if lower.contains("shop") || lower.contains("inventory") || lower.contains("score") {
        ActionCategory::Inventory
    } else if lower.contains("item") {
        ActionCategory::Item
    } else if lower.contains("move") || lower.contains("forward") {
        ActionCategory::MoveForward
    } else if lower.contains("attack") || lower.contains("cast") {
        ActionCategory::PrimaryFire
    } else if lower.contains("spell") {
        ActionCategory::Skill1
    } else {
        ActionCategory::Other
    };
    let stripped = orig
        .strip_prefix("evt")
        .or_else(|| orig.strip_prefix("Evt"))
        .or_else(|| orig.strip_prefix("EVT"))
        .unwrap_or(orig);
    let label = humanize_identifier(stripped);
    (
        if label.is_empty() {
            orig.to_string()
        } else {
            label
        },
        category,
    )
}

// ---------------------------------------------------------------------------
// 键值（chord）解析：`[q]`、`[Shift][q]`、`[a],[x]`、`[Button 2]`、`[<Unbound>]`、`[ ]`
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Chords {
    tokens: Vec<TokenId>,
    modifiers: Vec<TokenId>,
    unknown: Vec<String>,
}

fn parse_chords(raw: &str) -> Chords {
    let mut out = Chords::default();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (keys, mods, unknown) = parse_chord(part);
        for token in keys {
            if !out.tokens.contains(&token) {
                out.tokens.push(token);
            }
        }
        for token in mods {
            if !out.modifiers.contains(&token) {
                out.modifiers.push(token);
            }
        }
        out.unknown.extend(unknown);
    }
    out
}

fn parse_chord(part: &str) -> (Vec<TokenId>, Vec<TokenId>, Vec<String>) {
    let mut segments: Vec<String> = Vec::new();
    let mut current: Option<String> = None;
    for ch in part.chars() {
        match ch {
            '[' => {
                if let Some(done) = current.take() {
                    segments.push(done);
                }
                current = Some(String::new());
            }
            ']' => {
                if let Some(done) = current.take() {
                    segments.push(done);
                }
            }
            other => {
                if let Some(buf) = current.as_mut() {
                    buf.push(other);
                }
            }
        }
    }
    if let Some(done) = current {
        segments.push(done);
    }
    if segments.is_empty() {
        // 容错：没有方括号的原始键名/空值。
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        segments.push(trimmed.to_string());
    }

    let mut keys: Vec<TokenId> = Vec::new();
    let mut mods: Vec<TokenId> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for segment in &segments {
        let seg = segment.trim();
        if seg.is_empty()
            || seg.eq_ignore_ascii_case("<unbound>")
            || seg.eq_ignore_ascii_case("unbound")
        {
            continue;
        }
        if let Some(token) = lol_modifier(seg) {
            if !mods.contains(&token) {
                mods.push(token);
            }
            continue;
        }
        match normalize_key(seg) {
            KeyResolution::Bound(token) => {
                if !keys.contains(&token) {
                    keys.push(token);
                }
            }
            KeyResolution::Unbound => {}
            KeyResolution::Unknown => {
                if !unknown.iter().any(|u| u.eq_ignore_ascii_case(seg)) {
                    unknown.push(seg.to_string());
                }
            }
        }
    }
    // 只有修饰键段时（如 `[Shift]`），把最后一个修饰键当作主键。
    if keys.is_empty() && !mods.is_empty() {
        let key = mods.pop().unwrap_or(KEY_LEFT_SHIFT);
        keys.push(key);
    }
    (keys, mods, unknown)
}

fn lol_modifier(segment: &str) -> Option<TokenId> {
    let c: String = segment
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect();
    Some(match c.as_str() {
        "shift" | "lshift" | "leftshift" => KEY_LEFT_SHIFT,
        "rshift" | "rightshift" => KEY_RIGHT_SHIFT,
        "ctrl" | "lctrl" | "leftctrl" | "leftcontrol" | "control" => KEY_LEFT_CTRL,
        "rctrl" | "rightctrl" | "rightcontrol" => KEY_RIGHT_CTRL,
        "alt" | "lalt" | "leftalt" => KEY_LEFT_ALT,
        "ralt" | "rightalt" => KEY_RIGHT_ALT,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// 发现与档案组装
// ---------------------------------------------------------------------------

fn config_dir_has_any(dir: &Path) -> bool {
    dir.join("PersistedSettings.json").is_file() || dir.join("input.ini").is_file()
}

/// 查找 LoL 的 `Config` 目录：先从 exe 路径向上找 `Config` / `Game/Config`，再查自定义目录、
/// 环境附加目录（来自 `ScanEnv`，测试里可注入）。
pub fn locate_config_dir(
    exe_path: &str,
    custom_dirs: &[PathBuf],
    env: &ScanEnv,
) -> Option<PathBuf> {
    let exe = exe_path.trim();
    if !exe.is_empty()
        && let Some(parent) = Path::new(exe).parent()
    {
        for anc in parent.ancestors().take(6) {
            for candidate in [anc.join("Config"), anc.join("Game").join("Config")] {
                if config_dir_has_any(&candidate) {
                    return Some(candidate);
                }
            }
            if anc
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("Config"))
                .unwrap_or(false)
                && config_dir_has_any(anc)
            {
                return Some(anc.to_path_buf());
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in custom_dirs {
        roots.push(dir.clone());
        if let Ok(children) = std::fs::read_dir(dir) {
            for child in children.flatten().take(64) {
                roots.push(child.path());
            }
        }
    }
    roots.extend(env.extra_lol_config_dirs.iter().cloned());
    for root in roots {
        for candidate in [
            root.clone(),
            root.join("Config"),
            root.join("Game").join("Config"),
            root.join("League of Legends").join("Game").join("Config"),
        ] {
            if config_dir_has_any(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// 发现并解析 LoL 键位档案。
pub(crate) fn discover(
    env: &ScanEnv,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Option<GameProfile> {
    let Some(config_dir) = locate_config_dir(exe_path, custom_dirs, env) else {
        return Some(crate::parsers::preset::preset_with_baseline(
            GAME_ID,
            DISPLAY_NAME,
            GENRE,
            default_bindings(),
            vec![
                "未找到英雄联盟本地键位配置（PersistedSettings.json），已使用默认预设".to_string(),
            ],
        ));
    };

    let persisted_path = config_dir.join("PersistedSettings.json");
    let ini_path = config_dir.join("input.ini");
    let mut config_paths: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut hash_parts: Vec<Vec<u8>> = Vec::new();
    let mut mtime: Option<i64> = None;

    let mut persisted: Option<(LolSettings, i64)> = None;
    let mut ini: Option<(LolSettings, i64)> = None;

    if persisted_path.is_file() {
        config_paths.push(path_string(&persisted_path));
        match read_text_capped(&persisted_path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                let ts = std::fs::metadata(&persisted_path)
                    .ok()
                    .and_then(|m| file_mtime_ts(&m))
                    .unwrap_or(0);
                mtime = max_ts(
                    mtime,
                    std::fs::metadata(&persisted_path)
                        .ok()
                        .and_then(|m| file_mtime_ts(&m)),
                );
                hash_parts.push(text.as_bytes().to_vec());
                match parse_persisted_json(&text) {
                    Ok(settings) if settings.has_any() => persisted = Some((settings, ts)),
                    Ok(_) => push_warning(
                        &mut warnings,
                        "PersistedSettings.json 中没有 Input.ini 绑定段（仅读取 Input.ini 相关节）",
                    ),
                    Err(err) => push_warning(&mut warnings, err),
                }
            }
            Err(err) => push_warning(
                &mut warnings,
                format!("读取 PersistedSettings.json 失败: {err}"),
            ),
        }
    }
    if ini_path.is_file() {
        config_paths.push(path_string(&ini_path));
        match read_text_capped(&ini_path, MAX_CONFIG_BYTES) {
            Ok(text) => {
                let ts = std::fs::metadata(&ini_path)
                    .ok()
                    .and_then(|m| file_mtime_ts(&m))
                    .unwrap_or(0);
                mtime = max_ts(
                    mtime,
                    std::fs::metadata(&ini_path)
                        .ok()
                        .and_then(|m| file_mtime_ts(&m)),
                );
                hash_parts.push(text.as_bytes().to_vec());
                let settings = parse_input_ini(&text);
                if settings.has_any() {
                    ini = Some((settings, ts));
                }
            }
            Err(err) => push_warning(&mut warnings, format!("读取 input.ini 失败: {err}")),
        }
    }

    let mut merged = LolSettings::default();
    let mut any = false;
    match (&persisted, &ini) {
        (Some((p, p_ts)), Some((i, i_ts))) => {
            // 旧文件先并入，新文件覆盖；同时间戳时 PersistedSettings.json 优先。
            if i_ts > p_ts {
                merged.merge_from(p);
                merged.merge_from(i);
            } else {
                merged.merge_from(i);
                merged.merge_from(p);
            }
            any = true;
        }
        (Some((p, _)), None) => {
            merged.merge_from(p);
            any = true;
        }
        (None, Some((i, _))) => {
            merged.merge_from(i);
            any = true;
        }
        (None, None) => {}
    }

    let hash_refs: Vec<&[u8]> = hash_parts.iter().map(|v| v.as_slice()).collect();
    let config_hash = sha256_hex(&hash_refs);

    if !any {
        let reason = if config_dir_has_any(&config_dir) {
            "英雄联盟本地键位配置无法解析（PersistedSettings.json / input.ini）".to_string()
        } else {
            "未找到英雄联盟本地键位配置（PersistedSettings.json / input.ini）".to_string()
        };
        push_warning(
            &mut warnings,
            "未能解析英雄联盟本地键位配置，已使用默认预设",
        );
        return Some(GameProfile {
            game_id: GAME_ID.to_string(),
            display_name: DISPLAY_NAME.to_string(),
            genre: GENRE.to_string(),
            source: ProfileSource::Unparsed { reason },
            config_paths,
            config_hash,
            file_mtime_ts: mtime,
            bindings: default_bindings(),
            warnings,
        });
    }

    let built = build_bindings(&merged);
    for w in built.warnings {
        push_warning(&mut warnings, w);
    }
    let mut bindings = built.bindings;
    if bindings.is_empty() {
        push_warning(
            &mut warnings,
            "英雄联盟本地键位配置中没有可用绑定，已使用默认预设",
        );
        bindings = default_bindings();
    } else {
        push_warning(&mut warnings, SYNC_MIRROR_WARNING);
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

    fn evt(settings: &LolSettings, section: &str, name: &str) -> String {
        settings.get(section, name).unwrap_or("").to_string()
    }

    // ---- 合成 fixture：覆盖 4 技能 + 2 召唤师 + 角色绑定 + 6 物品 + 饰品 = 14 个动作族 / 28 个成对条目 ----
    const PAIR_KEYS: &[(&str, &str, &str, &str)] = &[
        // (family 主条目, legacy 条目, 键, 快捷施法标记)
        ("evtCastSpell1", "evtSmartCastSpell1", "q", "1"),
        ("evtCastSpell2", "evtSmartCastSpell2", "w", "1"),
        ("evtCastSpell3", "evtSmartCastSpell3", "e", "1"),
        ("evtCastSpell4", "evtSmartCastSpell4", "r", "1"),
        ("evtCastAvatarSpell1", "evtSmartCastAvatarSpell1", "d", "1"),
        ("evtCastAvatarSpell2", "evtSmartCastAvatarSpell2", "f", "1"),
        ("evtCastRoleBound", "evtSmartCastRoleBound", "v", "1"),
        ("evtUseItem1", "evtSmartCastItem1", "1", "0"),
        ("evtUseItem2", "evtSmartCastItem2", "2", "0"),
        ("evtUseItem3", "evtSmartCastItem3", "3", "0"),
        ("evtUseItem4", "evtSmartCastItem4", "5", "0"),
        ("evtUseItem5", "evtSmartCastItem5", "6", "0"),
        ("evtUseItem6", "evtSmartCastItem6", "7", "0"),
        ("evtUseVisionItem", "evtSmartCastVisionItem", "4", "0"),
    ];

    fn paired_fixture() -> String {
        let mut game_events = String::new();
        let mut quickbinds = String::new();
        for (primary, smart, key, flag) in PAIR_KEYS {
            // 合成数据：主条目绑定裸键，旧式 Smart Cast 条目绑定 Shift+键。
            if *primary == "evtUseItem1" {
                // 故意把主条目置空，验证回退到互补的非空 Smart Cast 条目。
                game_events.push_str(&format!("{primary}=[<Unbound>]\n"));
            } else {
                game_events.push_str(&format!("{primary}=[{key}]\n"));
            }
            game_events.push_str(&format!("{smart}=[Shift][{key}]\n"));
            quickbinds.push_str(&format!("{primary}smart={flag}\n"));
        }
        // 综合输入：主条目统一用 [key]，只有物品 1 走互补回退；另外让技能 3 的主条目为 [e]。
        let macro_json = format!(
            r#"{{
  "description": "synthetic fixture",
  "files": [
    {{
      "name": "Game.cfg",
      "sections": [{{"name": "General", "settings": [{{"name": "LastKnownUser", "value": "SYNTHETIC_NOT_REAL"}}]}}]
    }},
    {{
      "name": "Input.ini",
      "sections": [
        {{"name": "GameEvents", "settings": [{}]}},
        {{"name": "Quickbinds", "settings": [{}]}}
      ]
    }}
  ]
}}"#,
            game_events
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| {
                    let (k, v) = l.split_once('=').unwrap();
                    format!(r#"{{"name": "{}", "value": "{}"}}"#, k, v)
                })
                .collect::<Vec<_>>()
                .join(","),
            quickbinds
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| {
                    let (k, v) = l.split_once('=').unwrap();
                    format!(r#"{{"name": "{}", "value": "{}"}}"#, k, v)
                })
                .collect::<Vec<_>>()
                .join(","),
        );
        macro_json
    }

    #[test]
    fn paired_cast_entries_are_folded_using_quickbinds_and_complementary_fallback() {
        let json = paired_fixture();
        let outcome = parse_lol_texts(Some(&json), None);
        assert!(outcome.parsed);
        assert!(
            outcome
                .warnings
                .iter()
                .any(|w| w == "本地文件为服务端同步镜像，进出对局后更新")
        );
        // 14 个动作族，每个只产生一条绑定（没有重复的 evtSmartCast* 条目）。
        assert_eq!(
            outcome.bindings.len(),
            14,
            "{:?}",
            outcome
                .bindings
                .iter()
                .map(|b| &b.action_id)
                .collect::<Vec<_>>()
        );
        assert!(
            outcome
                .bindings
                .iter()
                .all(|b| !b.action_id.to_ascii_lowercase().starts_with("evtsmartcast"))
        );

        let find = |id: &str| outcome.bindings.iter().find(|b| b.action_id == id).unwrap();
        // 快捷施法：主条目 [q] 生效，Shift+Q 不会成为独立动作，也不会成为修饰键。
        assert_eq!(find("evtCastSpell1").tokens, vec![KEY_Q]);
        assert!(find("evtCastSpell1").modifiers.is_empty());
        assert_eq!(find("evtCastSpell1").label, "技能 1（快捷施法）");
        assert!(find("evtCastSpell1").is_default);
        assert_eq!(find("evtCastSpell2").tokens, vec![KEY_W]);
        assert_eq!(find("evtCastSpell3").tokens, vec![KEY_E]);
        assert_eq!(find("evtCastSpell4").tokens, vec![KEY_R]);
        assert_eq!(find("evtCastSpell4").category, ActionCategory::Ultimate);
        assert_eq!(find("evtCastAvatarSpell1").tokens, vec![KEY_D]);
        assert_eq!(find("evtCastAvatarSpell2").tokens, vec![KEY_F]);
        assert_eq!(find("evtCastRoleBound").tokens, vec![KEY_V]);

        // 物品：主条目为空 → 回退到互补的 evtSmartCastItem1=[Shift][1]，保留修饰键并标记非默认。
        let item1 = find("evtUseItem1");
        assert_eq!(item1.tokens, vec![KEY_1]);
        assert_eq!(item1.modifiers, vec![KEY_LEFT_SHIFT]);
        assert_eq!(item1.label, "物品 1（普通施法）");
        assert!(!item1.is_default);
        // 其它物品：主条目 [N] 生效，普通施法。
        assert_eq!(find("evtUseItem2").tokens, vec![KEY_2]);
        assert!(find("evtUseItem2").modifiers.is_empty());
        assert_eq!(find("evtUseItem4").tokens, vec![KEY_5]);
        assert_eq!(find("evtUseItem6").tokens, vec![KEY_7]);
        assert_eq!(find("evtUseVisionItem").tokens, vec![KEY_4]);
        assert_eq!(find("evtUseVisionItem").category, ActionCategory::Item);
        assert_eq!(find("evtUseItem2").label, "物品 2（普通施法）");
        assert!(find("evtUseItem2").is_default);
        // 合成 fixture 里 Game.cfg 的账号字段绝不会进入绑定结果。
        assert!(
            outcome
                .bindings
                .iter()
                .all(|b| !b.action_id.contains("LastKnownUser") && !b.label.contains("SYNTHETIC"))
        );
    }

    #[test]
    fn both_sources_are_merged_and_newer_wins_in_discovery_logic() {
        // PersistedSettings.json 与 input.ini 各有一半内容，必须合并而不是二选一。
        let json = r#"{
  "files": [
    {"name": "Input.ini", "sections": [
      {"name": "GameEvents", "settings": [
        {"name": "evtCastSpell1", "value": "[q]"},
        {"name": "evtCastSpell2", "value": "[w]"},
        {"name": "evtChatHistory", "value": "[Ctrl][z]"}
      ]},
      {"name": "Quickbinds", "settings": [
        {"name": "evtCastSpell1smart", "value": "1"},
        {"name": "evtCastSpell2smart", "value": "1"}
      ]}
    ]}
  ]
}"#;
        let ini = "[GameEvents]\nevtCastSpell2=[<Unbound>]\nevtCastSpell3=[e]\nevtChatHistory=[Ctrl][x]\n[Quickbinds]\nevtCastSpell3smart=1\n";
        let outcome = parse_lol_texts(Some(json), Some(ini));
        assert!(outcome.parsed);
        let find = |id: &str| outcome.bindings.iter().find(|b| b.action_id == id).cloned();
        // 只存在于 JSON 的技能 1 保留
        assert_eq!(find("evtCastSpell1").unwrap().tokens, vec![KEY_Q]);
        // input.ini 覆盖同名项：技能 2 被置为未绑定，技能 3 来自 input.ini
        let spell2 = find("evtCastSpell2").unwrap();
        assert!(spell2.tokens.is_empty());
        assert!(!spell2.is_default);
        assert_eq!(find("evtCastSpell3").unwrap().tokens, vec![KEY_E]);
        // 同名普通事件由 input.ini 覆盖
        assert_eq!(find("evtChatHistory").unwrap().tokens, vec![KEY_X]);
        assert_eq!(
            find("evtChatHistory").unwrap().modifiers,
            vec![KEY_LEFT_CTRL]
        );
    }

    #[test]
    fn only_persisted_json_or_only_input_ini_works() {
        let json = r#"{"files":[{"name":"Input.ini","sections":[{"name":"GameEvents","settings":[{"name":"evtCastSpell1","value":"[q]"}]},{"name":"Quickbinds","settings":[{"name":"evtCastSpell1smart","value":"1"}]}]}]}"#;
        let a = parse_lol_texts(Some(json), None);
        assert!(a.parsed);
        assert_eq!(a.bindings.len(), 1);
        assert_eq!(a.bindings[0].action_id, "evtCastSpell1");
        assert_eq!(a.bindings[0].tokens, vec![KEY_Q]);

        let ini = "[GameEvents]\nevtCastSpell1=[q]\n[Quickbinds]\nevtCastSpell1smart=1\n";
        let b = parse_lol_texts(None, Some(ini));
        assert!(b.parsed);
        assert_eq!(b.bindings.len(), 1);
        assert_eq!(b.bindings[0].tokens, vec![KEY_Q]);
    }

    #[test]
    fn invalid_or_empty_inputs_fall_back_to_preset_without_panicking() {
        let bad = parse_lol_texts(Some("{ not json"), None);
        assert!(!bad.parsed);
        assert!(bad.warnings.iter().any(|w| w.contains("已使用默认预设")));
        assert_eq!(bad.bindings, default_bindings());

        let empty = parse_lol_texts(Some(""), Some(""));
        assert!(!empty.parsed);
        assert!(empty.warnings.iter().any(|w| w.contains("已使用默认预设")));
        assert!(empty.bindings.iter().any(|b| b.tokens == vec![KEY_Q]));

        // JSON 合法但没有 Input.ini 段
        let no_input = parse_lol_texts(Some(r#"{"files":[]}"#), None);
        assert!(!no_input.parsed);
        assert!(no_input.warnings.iter().any(|w| w.contains("Input.ini")));
    }

    #[test]
    fn input_ini_multiple_chords_unbound_and_parse_rules() {
        let ini = "\u{feff}[GameEvents]\r\n; comment\r\nevtPlayerAttackMove=[a],[x]\r\nevtPushToTalkTeam=[<Unbound>]\r\nevtUseItem7=[b]\r\nevtCustomThing=[Alt][Button 1],\r\n[Other]\r\nfoo=bar\r\n";
        let settings = parse_input_ini(ini);
        assert_eq!(settings.get("gameevents", "EVTUSEITEM7"), Some("[b]"));
        assert_eq!(settings.get("Other", "foo"), Some("bar"));
        assert_eq!(evt(&settings, "GameEvents", "evtUseItem7"), "[b]");
        let built = build_bindings(&settings);
        let find = |id: &str| built.bindings.iter().find(|b| b.action_id == id).cloned();
        let attack_move = find("evtPlayerAttackMove").unwrap();
        assert_eq!(attack_move.tokens, vec![KEY_A, KEY_X]);
        assert!(attack_move.modifiers.is_empty());
        assert_eq!(attack_move.category, ActionCategory::PrimaryFire);
        // 显式未绑定：保留空绑定条目
        let ptt = find("evtPushToTalkTeam").unwrap();
        assert!(ptt.tokens.is_empty());
        assert!(!ptt.is_default);
        assert_eq!(find("evtUseItem7").unwrap().tokens, vec![KEY_B]);
        // 未知但已绑定的事件保留，修饰键分离
        let custom = find("evtCustomThing").unwrap();
        assert_eq!(custom.tokens, vec![MOUSE_LEFT]);
        assert_eq!(custom.modifiers, vec![KEY_LEFT_ALT]);
        assert_eq!(custom.category, ActionCategory::Other);
    }

    #[test]
    fn default_bindings_match_expected_lol_defaults() {
        let bindings = default_bindings();
        let find = |id: &str| {
            bindings
                .iter()
                .find(|b| b.action_id == id)
                .unwrap_or_else(|| panic!("缺少 {id}"))
        };
        for (id, token) in [
            ("evtCastSpell1", KEY_Q),
            ("evtCastSpell2", KEY_W),
            ("evtCastSpell3", KEY_E),
            ("evtCastSpell4", KEY_R),
        ] {
            let b = find(id);
            assert_eq!(b.tokens, vec![token]);
            assert!(b.label.contains("快捷施法"));
            assert!(b.is_default);
        }
        assert_eq!(find("evtCastSpell4").category, ActionCategory::Ultimate);
        assert_eq!(find("evtCastAvatarSpell1").tokens, vec![KEY_D]);
        assert_eq!(find("evtCastAvatarSpell2").tokens, vec![KEY_F]);
        assert_eq!(find("evtUseItem1").tokens, vec![KEY_1]);
        assert_eq!(find("evtUseItem4").tokens, vec![KEY_5]);
        assert_eq!(find("evtUseVisionItem").tokens, vec![KEY_4]);
        assert_eq!(find("evtUseItem7").tokens, vec![KEY_B]);
        assert_eq!(find("evtPlayerMoveClick").tokens, vec![MOUSE_RIGHT]);
        assert_eq!(
            find("evtPlayerMoveClick").category,
            ActionCategory::MoveForward
        );
        assert_eq!(find("evtLevelSpell1").tokens, vec![KEY_Q]);
        assert_eq!(find("evtLevelSpell1").modifiers, vec![KEY_LEFT_CTRL]);
        assert!(find("evtHoldShowScoreBoard").tokens == vec![KEY_TAB]);
        assert_eq!(find("evtOpenShop").tokens, vec![KEY_P]);
        assert_eq!(find("evtCameraLockToggle").tokens, vec![KEY_Y]);
        assert!(bindings.iter().all(|b| b.is_default));
        assert!(
            bindings
                .iter()
                .any(|b| b.action_id == "evtPushToTalk" && b.tokens.is_empty())
        );
        // 不包含任何修饰键变体动作
        assert!(
            bindings
                .iter()
                .all(|b| !b.action_id.to_ascii_lowercase().starts_with("evtsmartcast"))
        );
        assert!(
            bindings
                .iter()
                .all(|b| !b.action_id.to_ascii_lowercase().starts_with("evtselfcast"))
        );
        assert!(bindings.iter().all(|b| {
            !b.action_id
                .to_ascii_lowercase()
                .starts_with("evtnormalcast")
        }));
    }

    #[test]
    fn unknown_key_names_are_reported() {
        let built = build_bindings(&parse_input_ini(
            "[GameEvents]\nevtCastSpell1=[NotAKey]\nevtCastSpell2=[w]\n",
        ));
        assert!(
            built
                .warnings
                .iter()
                .any(|w| w.contains("无法识别的英雄联盟按键") && w.contains("NotAKey"))
        );
        // 技能 1 保留为空绑定（主条目与互补条目都为空）
        let s1 = built
            .bindings
            .iter()
            .find(|b| b.action_id == "evtCastSpell1")
            .unwrap();
        assert!(s1.tokens.is_empty());
    }
}
