//! 数据模型与 Token 常量。
//!
//! TokenId 与 `app/src-tauri/keymap/qwerty-104.json` 的 `id`（0..=103）逐项一致；
//! 鼠标 104..=110；手柄 17 键 128..=144（与前端 `gameSemantics.ts` 的顺序一致：A/B/X/Y、
//! LB/RB/LT/RT、Back/Start、L3/R3、上/下/左/右、Home）。111..=127 保留不用。

use serde::{Deserialize, Serialize};

pub type TokenId = u16;

// ---------------------------------------------------------------------------
// 键盘 0..=103（顺序 = qwerty-104.json）
// ---------------------------------------------------------------------------

pub const KEY_ESC: TokenId = 0;
pub const KEY_F1: TokenId = 1;
pub const KEY_F2: TokenId = 2;
pub const KEY_F3: TokenId = 3;
pub const KEY_F4: TokenId = 4;
pub const KEY_F5: TokenId = 5;
pub const KEY_F6: TokenId = 6;
pub const KEY_F7: TokenId = 7;
pub const KEY_F8: TokenId = 8;
pub const KEY_F9: TokenId = 9;
pub const KEY_F10: TokenId = 10;
pub const KEY_F11: TokenId = 11;
pub const KEY_F12: TokenId = 12;
pub const KEY_PRINT_SCREEN: TokenId = 13;
pub const KEY_SCROLL_LOCK: TokenId = 14;
pub const KEY_PAUSE: TokenId = 15;
pub const KEY_GRAVE: TokenId = 16;
pub const KEY_1: TokenId = 17;
pub const KEY_2: TokenId = 18;
pub const KEY_3: TokenId = 19;
pub const KEY_4: TokenId = 20;
pub const KEY_5: TokenId = 21;
pub const KEY_6: TokenId = 22;
pub const KEY_7: TokenId = 23;
pub const KEY_8: TokenId = 24;
pub const KEY_9: TokenId = 25;
pub const KEY_0: TokenId = 26;
pub const KEY_MINUS: TokenId = 27;
pub const KEY_EQUALS: TokenId = 28;
pub const KEY_BACKSPACE: TokenId = 29;
pub const KEY_INSERT: TokenId = 30;
pub const KEY_HOME: TokenId = 31;
pub const KEY_PAGE_UP: TokenId = 32;
pub const KEY_TAB: TokenId = 33;
pub const KEY_Q: TokenId = 34;
pub const KEY_W: TokenId = 35;
pub const KEY_E: TokenId = 36;
pub const KEY_R: TokenId = 37;
pub const KEY_T: TokenId = 38;
pub const KEY_Y: TokenId = 39;
pub const KEY_U: TokenId = 40;
pub const KEY_I: TokenId = 41;
pub const KEY_O: TokenId = 42;
pub const KEY_P: TokenId = 43;
pub const KEY_LEFT_BRACKET: TokenId = 44;
pub const KEY_RIGHT_BRACKET: TokenId = 45;
pub const KEY_BACKSLASH: TokenId = 46;
pub const KEY_DELETE: TokenId = 47;
pub const KEY_END: TokenId = 48;
pub const KEY_PAGE_DOWN: TokenId = 49;
pub const KEY_CAPS_LOCK: TokenId = 50;
pub const KEY_A: TokenId = 51;
pub const KEY_S: TokenId = 52;
pub const KEY_D: TokenId = 53;
pub const KEY_F: TokenId = 54;
pub const KEY_G: TokenId = 55;
pub const KEY_H: TokenId = 56;
pub const KEY_J: TokenId = 57;
pub const KEY_K: TokenId = 58;
pub const KEY_L: TokenId = 59;
pub const KEY_SEMICOLON: TokenId = 60;
pub const KEY_APOSTROPHE: TokenId = 61;
pub const KEY_ENTER: TokenId = 62;
pub const KEY_LEFT_SHIFT: TokenId = 63;
pub const KEY_Z: TokenId = 64;
pub const KEY_X: TokenId = 65;
pub const KEY_C: TokenId = 66;
pub const KEY_V: TokenId = 67;
pub const KEY_B: TokenId = 68;
pub const KEY_N: TokenId = 69;
pub const KEY_M: TokenId = 70;
pub const KEY_COMMA: TokenId = 71;
pub const KEY_PERIOD: TokenId = 72;
pub const KEY_SLASH: TokenId = 73;
pub const KEY_RIGHT_SHIFT: TokenId = 74;
pub const KEY_UP: TokenId = 75;
pub const KEY_LEFT_CTRL: TokenId = 76;
pub const KEY_LEFT_WIN: TokenId = 77;
pub const KEY_LEFT_ALT: TokenId = 78;
pub const KEY_SPACE: TokenId = 79;
pub const KEY_RIGHT_ALT: TokenId = 80;
pub const KEY_RIGHT_WIN: TokenId = 81;
pub const KEY_MENU: TokenId = 82;
pub const KEY_RIGHT_CTRL: TokenId = 83;
pub const KEY_LEFT: TokenId = 84;
pub const KEY_DOWN: TokenId = 85;
pub const KEY_RIGHT: TokenId = 86;
pub const KEY_NUM_LOCK: TokenId = 87;
pub const KEY_NUM_DIVIDE: TokenId = 88;
pub const KEY_NUM_MULTIPLY: TokenId = 89;
pub const KEY_NUM_SUBTRACT: TokenId = 90;
pub const KEY_NUM_7: TokenId = 91;
pub const KEY_NUM_8: TokenId = 92;
pub const KEY_NUM_9: TokenId = 93;
pub const KEY_NUM_ADD: TokenId = 94;
pub const KEY_NUM_4: TokenId = 95;
pub const KEY_NUM_5: TokenId = 96;
pub const KEY_NUM_6: TokenId = 97;
pub const KEY_NUM_1: TokenId = 98;
pub const KEY_NUM_2: TokenId = 99;
pub const KEY_NUM_3: TokenId = 100;
pub const KEY_NUM_ENTER: TokenId = 101;
pub const KEY_NUM_0: TokenId = 102;
pub const KEY_NUM_DECIMAL: TokenId = 103;

/// 键盘 Token 的最大编号（共 104 个：0..=103）。
pub const KEYBOARD_TOKEN_MAX: TokenId = 103;

// ---------------------------------------------------------------------------
// 鼠标 104..=110
// ---------------------------------------------------------------------------

pub const MOUSE_LEFT: TokenId = 104;
pub const MOUSE_RIGHT: TokenId = 105;
pub const MOUSE_MIDDLE: TokenId = 106;
pub const MOUSE_BUTTON_4: TokenId = 107;
pub const MOUSE_BUTTON_5: TokenId = 108;
pub const WHEEL_UP: TokenId = 109;
pub const WHEEL_DOWN: TokenId = 110;

// ---------------------------------------------------------------------------
// 手柄 128..=144（17 键）
// ---------------------------------------------------------------------------

pub const GAMEPAD_A: TokenId = 128;
pub const GAMEPAD_B: TokenId = 129;
pub const GAMEPAD_X: TokenId = 130;
pub const GAMEPAD_Y: TokenId = 131;
pub const GAMEPAD_LEFT_BUMPER: TokenId = 132;
pub const GAMEPAD_RIGHT_BUMPER: TokenId = 133;
pub const GAMEPAD_LEFT_TRIGGER: TokenId = 134;
pub const GAMEPAD_RIGHT_TRIGGER: TokenId = 135;
pub const GAMEPAD_BACK: TokenId = 136;
pub const GAMEPAD_START: TokenId = 137;
pub const GAMEPAD_LEFT_STICK: TokenId = 138;
pub const GAMEPAD_RIGHT_STICK: TokenId = 139;
pub const GAMEPAD_DPAD_UP: TokenId = 140;
pub const GAMEPAD_DPAD_DOWN: TokenId = 141;
pub const GAMEPAD_DPAD_LEFT: TokenId = 142;
pub const GAMEPAD_DPAD_RIGHT: TokenId = 143;
pub const GAMEPAD_HOME: TokenId = 144;

/// 是否为合法的工作 Token（0..=110 或 128..=144）。
pub fn is_valid_token(token: TokenId) -> bool {
    token <= WHEEL_DOWN || (GAMEPAD_A..=GAMEPAD_HOME).contains(&token)
}

/// Token 的可读标签（键盘沿用 qwerty-104 的 label，与前端一致；越界返回 None）。
pub fn token_label(token: TokenId) -> Option<&'static str> {
    Some(match token {
        0 => "Esc",
        1 => "F1",
        2 => "F2",
        3 => "F3",
        4 => "F4",
        5 => "F5",
        6 => "F6",
        7 => "F7",
        8 => "F8",
        9 => "F9",
        10 => "F10",
        11 => "F11",
        12 => "F12",
        13 => "PrtSc",
        14 => "ScrLk",
        15 => "Pause",
        16 => "`",
        17 => "1",
        18 => "2",
        19 => "3",
        20 => "4",
        21 => "5",
        22 => "6",
        23 => "7",
        24 => "8",
        25 => "9",
        26 => "0",
        27 => "-",
        28 => "=",
        29 => "Backspace",
        30 => "Ins",
        31 => "Home",
        32 => "PgUp",
        33 => "Tab",
        34 => "Q",
        35 => "W",
        36 => "E",
        37 => "R",
        38 => "T",
        39 => "Y",
        40 => "U",
        41 => "I",
        42 => "O",
        43 => "P",
        44 => "[",
        45 => "]",
        46 => "\\",
        47 => "Del",
        48 => "End",
        49 => "PgDn",
        50 => "Caps",
        51 => "A",
        52 => "S",
        53 => "D",
        54 => "F",
        55 => "G",
        56 => "H",
        57 => "J",
        58 => "K",
        59 => "L",
        60 => ";",
        61 => "'",
        62 => "Enter",
        63 => "LShift",
        64 => "Z",
        65 => "X",
        66 => "C",
        67 => "V",
        68 => "B",
        69 => "N",
        70 => "M",
        71 => ",",
        72 => ".",
        73 => "/",
        74 => "RShift",
        75 => "↑",
        76 => "LCtrl",
        77 => "LWin",
        78 => "LAlt",
        79 => "Space",
        80 => "RAlt",
        81 => "RWin",
        82 => "Menu",
        83 => "RCtrl",
        84 => "←",
        85 => "↓",
        86 => "→",
        87 => "NumLock",
        88 => "NDiv",
        89 => "NMul",
        90 => "NSub",
        91 => "N7",
        92 => "N8",
        93 => "N9",
        94 => "NAdd",
        95 => "N4",
        96 => "N5",
        97 => "N6",
        98 => "N1",
        99 => "N2",
        100 => "N3",
        101 => "NEnter",
        102 => "N0",
        103 => "NDot",
        104 => "鼠标左键",
        105 => "鼠标右键",
        106 => "鼠标中键",
        107 => "鼠标侧键1",
        108 => "鼠标侧键2",
        109 => "滚轮上",
        110 => "滚轮下",
        128 => "手柄 A",
        129 => "手柄 B",
        130 => "手柄 X",
        131 => "手柄 Y",
        132 => "手柄 LB",
        133 => "手柄 RB",
        134 => "手柄 LT",
        135 => "手柄 RT",
        136 => "手柄 Back",
        137 => "手柄 Start",
        138 => "手柄 L3",
        139 => "手柄 R3",
        140 => "手柄 上",
        141 => "手柄 下",
        142 => "手柄 左",
        143 => "手柄 右",
        144 => "手柄 Home",
        _ => return None,
    })
}

/// 动作语义分类；serde 序列化为 snake_case（与前端 `ActionCategory` 对齐）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionCategory {
    MoveForward,
    MoveBack,
    MoveLeft,
    MoveRight,
    Jump,
    Crouch,
    Sprint,
    PrimaryFire,
    SecondaryAim,
    Reload,
    WeaponSwitch,
    Skill1,
    Skill2,
    Skill3,
    Ultimate,
    Item,
    Interact,
    Inventory,
    Comms,
    Camera,
    System,
    Other,
}

/// 一条动作绑定；serde camelCase（与前端 `ActionBinding` 对齐）。
///
/// - `tokens`：触发该动作的物理键 Token（不含修饰键，多键位/多快捷键时按出现顺序去重）。
/// - `modifiers`：修饰键 Token（Shift/Ctrl/Alt 等）。
/// - `scope`：作用域（Valorant 特工名；其余游戏为 None）。
/// - `is_default`：当前绑定是否与游戏默认值一致（预设/模板恒为 true）。
///
/// 约定：`tokens.is_empty()` 表示**显式未绑定**（例如 LoL `[<Unbound>]`、CS2 `<unbound>` 清空后的动作），
/// 该条目仍保留在列表中，不直接丢弃。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionBinding {
    pub action_id: String,
    pub label: String,
    pub category: ActionCategory,
    pub tokens: Vec<TokenId>,
    pub modifiers: Vec<TokenId>,
    pub scope: Option<String>,
    pub is_default: bool,
}

impl ActionBinding {
    /// 新建绑定（`modifiers` 为空、`scope` 为 None、`is_default = false`）。
    pub fn new(
        action_id: impl Into<String>,
        label: impl Into<String>,
        category: ActionCategory,
        tokens: Vec<TokenId>,
    ) -> Self {
        Self {
            action_id: action_id.into(),
            label: label.into(),
            category,
            tokens,
            modifiers: Vec::new(),
            scope: None,
            is_default: false,
        }
    }

    pub fn with_modifiers(mut self, modifiers: Vec<TokenId>) -> Self {
        self.modifiers = modifiers;
        self
    }

    pub fn with_scope(mut self, scope: Option<String>) -> Self {
        self.scope = scope;
        self
    }

    pub fn with_default(mut self, is_default: bool) -> Self {
        self.is_default = is_default;
        self
    }
}

/// 配置来源；serde 内部标签 `type` + snake_case。
///
/// JSON 形如 `{"type":"auto_parsed"}`、`{"type":"unparsed","reason":"..."}`。
/// `kind()` 返回与前端 `ProfileSourceType` 一致的字符串（`auto_parsed` / `preset` /
/// `manual_override` / `unparsed`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProfileSource {
    /// 从本地游戏配置文件解析得到。
    AutoParsed,
    /// 内置默认预设（未找到/无法解析本地配置时的降级结果，或手动选择的预设）。
    Preset,
    /// 用户手动覆写（由主程序维护，本 crate 不产生）。
    ManualOverride,
    /// 无法解析；`reason` 为可读原因，`bindings` 通常为降级后的默认预设。
    Unparsed { reason: String },
}

impl ProfileSource {
    /// 前端 `ProfileSourceType` 字符串。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AutoParsed => "auto_parsed",
            Self::Preset => "preset",
            Self::ManualOverride => "manual_override",
            Self::Unparsed { .. } => "unparsed",
        }
    }

    pub fn is_auto_parsed(&self) -> bool {
        matches!(self, Self::AutoParsed)
    }

    pub fn is_preset(&self) -> bool {
        matches!(self, Self::Preset)
    }

    /// `Unparsed` 的原因；其余变体返回 None。
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Unparsed { reason } => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// 游戏键位档案；字段与主程序/前端约定一一对应，不增减必需字段。
/// serde camelCase。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GameProfile {
    pub game_id: String,
    pub display_name: String,
    pub genre: String,
    pub source: ProfileSource,
    pub config_paths: Vec<String>,
    pub config_hash: String,
    pub file_mtime_ts: Option<i64>,
    pub bindings: Vec<ActionBinding>,
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binding_and_profile_serde_shapes_match_frontend_contract() {
        let binding = ActionBinding::new(
            "evtCastSpell1",
            "技能 1（快捷施法）",
            ActionCategory::Skill1,
            vec![KEY_Q],
        )
        .with_default(false);
        let value = serde_json::to_value(&binding).unwrap();
        assert_eq!(value["actionId"], "evtCastSpell1");
        assert_eq!(value["isDefault"], false);
        assert_eq!(value["category"], "skill1");
        assert_eq!(value["tokens"], serde_json::json!([34]));
        assert!(value.get("action_id").is_none());
        let back: ActionBinding = serde_json::from_value(value).unwrap();
        assert_eq!(back, binding);

        // 变体命名（snake_case）
        assert_eq!(
            serde_json::to_string(&ActionCategory::PrimaryFire).unwrap(),
            "\"primary_fire\""
        );
        assert_eq!(
            serde_json::to_string(&ActionCategory::MoveForward).unwrap(),
            "\"move_forward\""
        );
        assert_eq!(
            serde_json::to_string(&ActionCategory::SecondaryAim).unwrap(),
            "\"secondary_aim\""
        );
        assert_eq!(
            serde_json::to_string(&ActionCategory::WeaponSwitch).unwrap(),
            "\"weapon_switch\""
        );

        let profile = GameProfile {
            game_id: "cs2".to_string(),
            display_name: "Counter-Strike 2".to_string(),
            genre: "fps".to_string(),
            source: ProfileSource::AutoParsed,
            config_paths: vec![r"C:\Steam\userdata\<redacted>\730\local\cfg\x.vcfg".to_string()],
            config_hash: "0".repeat(64),
            file_mtime_ts: Some(1_700_000_000),
            bindings: vec![binding],
            warnings: vec!["提示".to_string()],
        };
        let pv = serde_json::to_value(&profile).unwrap();
        for key in [
            "gameId",
            "displayName",
            "genre",
            "source",
            "configPaths",
            "configHash",
            "fileMtimeTs",
            "bindings",
            "warnings",
        ] {
            assert!(pv.get(key).is_some(), "缺少字段 {key}");
        }
        assert_eq!(
            pv.as_object().unwrap().len(),
            9,
            "GameProfile 字段数量固定为 9"
        );
        assert_eq!(pv["source"]["type"], "auto_parsed");
        let back: GameProfile = serde_json::from_value(pv).unwrap();
        assert_eq!(back, profile);
    }

    #[test]
    fn profile_source_serde_and_helpers() {
        assert_eq!(
            serde_json::to_string(&ProfileSource::Preset).unwrap(),
            r#"{"type":"preset"}"#
        );
        assert_eq!(
            serde_json::to_string(&ProfileSource::ManualOverride).unwrap(),
            r#"{"type":"manual_override"}"#
        );
        let unparsed = ProfileSource::Unparsed {
            reason: "坏了".to_string(),
        };
        assert_eq!(
            serde_json::to_string(&unparsed).unwrap(),
            r#"{"type":"unparsed","reason":"坏了"}"#
        );
        let back: ProfileSource =
            serde_json::from_str(r#"{"type":"unparsed","reason":"坏了"}"#).unwrap();
        assert_eq!(back, unparsed);
        assert_eq!(ProfileSource::AutoParsed.kind(), "auto_parsed");
        assert_eq!(ProfileSource::Preset.kind(), "preset");
        assert_eq!(ProfileSource::ManualOverride.kind(), "manual_override");
        assert_eq!(unparsed.kind(), "unparsed");
        assert_eq!(unparsed.reason(), Some("坏了"));
        assert_eq!(ProfileSource::Preset.reason(), None);
        assert!(ProfileSource::AutoParsed.is_auto_parsed());
        assert!(ProfileSource::Preset.is_preset());
    }

    #[test]
    fn token_ids_and_labels_cover_expected_ranges() {
        assert_eq!(KEY_ESC, 0);
        assert_eq!(KEY_F12, 12);
        assert_eq!(KEY_GRAVE, 16);
        assert_eq!(KEY_W, 35);
        assert_eq!(KEY_Q, 34);
        assert_eq!(KEY_A, 51);
        assert_eq!(KEY_SPACE, 79);
        assert_eq!(KEY_NUM_DECIMAL, 103);
        assert_eq!(MOUSE_LEFT, 104);
        assert_eq!(MOUSE_RIGHT, 105);
        assert_eq!(MOUSE_MIDDLE, 106);
        assert_eq!(MOUSE_BUTTON_4, 107);
        assert_eq!(MOUSE_BUTTON_5, 108);
        assert_eq!(WHEEL_UP, 109);
        assert_eq!(WHEEL_DOWN, 110);
        assert_eq!(GAMEPAD_A, 128);
        assert_eq!(GAMEPAD_HOME, 144);
        for token in 0..=110u16 {
            assert!(is_valid_token(token), "{token}");
        }
        for token in 111..=127u16 {
            assert!(!is_valid_token(token), "{token}");
        }
        for token in 128..=144u16 {
            assert!(is_valid_token(token), "{token}");
        }
        assert!(!is_valid_token(145));
        assert_eq!(token_label(KEY_SPACE), Some("Space"));
        assert_eq!(token_label(MOUSE_LEFT), Some("鼠标左键"));
        assert_eq!(token_label(GAMEPAD_HOME), Some("手柄 Home"));
        assert_eq!(token_label(145), None);
        // 键盘 0..=103 标签齐全且不重复
        let labels: std::collections::HashSet<&str> =
            (0..=103u16).filter_map(token_label).collect();
        assert_eq!(labels.len(), 104);
        // 与 qwerty-104.json 的关键锚点一致
        assert_eq!(token_label(0), Some("Esc"));
        assert_eq!(token_label(33), Some("Tab"));
        assert_eq!(token_label(51), Some("A"));
        assert_eq!(token_label(62), Some("Enter"));
        assert_eq!(token_label(63), Some("LShift"));
        assert_eq!(token_label(74), Some("RShift"));
        assert_eq!(token_label(75), Some("↑"));
        assert_eq!(token_label(76), Some("LCtrl"));
        assert_eq!(token_label(86), Some("→"));
        assert_eq!(token_label(101), Some("NEnter"));
        assert_eq!(token_label(103), Some("NDot"));
    }
}
