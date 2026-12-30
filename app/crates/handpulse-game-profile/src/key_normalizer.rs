//! 键名归一化：把各引擎/游戏的键名映射为统一的 `TokenId`。
//!
//! 覆盖：
//! - Source / Apex（`bind_US_standard` 风格：`w`、`MWHEELUP`、`LSHIFT`、`KP_INS`、手柄 `A_BUTTON`/`UP`…）
//! - LoL（`[q]`、`[Shift]`、`[L Shift]`、`[Button 2]`、`[Up Arrow]`、`[<Unbound>]`）
//! - Minecraft（`key.keyboard.left.shift`、`key.mouse.left`、`key.keyboard.unknown`…）
//! - Unreal / Valorant（`LeftShift`、`One`、`LeftMouseButton`、`ThumbMouseButton2`、`MouseScrollUp`…）
//!
//! 约定：
//! - 明确表示"未绑定"的写法（空串、`None`、`<Unbound>`、`key.keyboard.unknown` 等）→ [`KeyResolution::Unbound`]；
//! - 无法识别 → [`KeyResolution::Unknown`]；
//! - `normalize_key` 是通用入口；`normalize_source_key` 会把 Source 手柄键（`UP`/`BACK` 等）优先当手柄键；
//!   组合键字符串（如 `[Ctrl][q]`）在通用入口中返回其中主键的 Token，修饰键解析由各解析器负责。

use crate::model::*;

/// 单个原始键名的归一化结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyResolution {
    /// 映射到某个 Token。
    Bound(TokenId),
    /// 明确未绑定（空串、`<Unbound>`、`None`、`key.keyboard.unknown` 等）。
    Unbound,
    /// 无法识别的键名。
    Unknown,
}

impl KeyResolution {
    pub fn token(self) -> Option<TokenId> {
        match self {
            Self::Bound(token) => Some(token),
            _ => None,
        }
    }

    pub fn is_unbound(self) -> bool {
        matches!(self, Self::Unbound)
    }

    pub fn is_bound(self) -> bool {
        matches!(self, Self::Bound(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    Generic,
    Source,
    Lol,
    Minecraft,
    Unreal,
}

/// 通用键名归一化（键盘/鼠标/手柄别名都接受）。
pub fn normalize_key(raw: &str) -> KeyResolution {
    resolve(raw, Engine::Generic)
}

/// Source / Apex 键名归一化：`UP`/`DOWN`/`LEFT`/`RIGHT`/`BACK`/`HOME`/`START` 优先按手柄键解释，
/// 键盘方向键用 `UPARROW` 等名称；另支持 `KP_INS`、`KP_PGUP` 等小键盘名。
pub fn normalize_source_key(raw: &str) -> KeyResolution {
    resolve(raw, Engine::Source)
}

/// League of Legends `input.ini` 键名归一化（`[q]`、`[Shift]`、`[L Shift]`、`[Button 2]` 等）。
pub fn normalize_lol_key(raw: &str) -> KeyResolution {
    resolve(raw, Engine::Lol)
}

/// Minecraft `options.txt` 键名归一化（`key.keyboard.*` / `key.mouse.*`）。
pub fn normalize_minecraft_key(raw: &str) -> KeyResolution {
    resolve(raw, Engine::Minecraft)
}

/// Unreal / Valorant 键名归一化（`LeftShift`、`One`、`LeftMouseButton`、`MouseScrollUp` 等）。
pub fn normalize_unreal_key(raw: &str) -> KeyResolution {
    resolve(raw, Engine::Unreal)
}

fn resolve(raw: &str, engine: Engine) -> KeyResolution {
    let raw = raw.trim().trim_matches('"').trim();
    if raw.is_empty() {
        return KeyResolution::Unbound;
    }

    // 组合键 / 修饰键列表（LoL 风格）：`[Alt][Button 1]`、`[a],[x]`、`[Shift]`。
    // 仅当以 `[` 开头且至少出现一个 `]` 时才按列表解析；单独的 `[`、`]`、`[[` 是普通键名。
    if raw.starts_with('[') && raw.contains(']') {
        let segments = split_bracket_segments(raw);
        if !segments.is_empty() {
            return resolve_segments(&segments, engine);
        }
    }

    // 逗号分隔的备选键列表：取第一个可解析的键（单独的 `,` 是逗号键本身）。
    if raw != "," && raw.contains(',') {
        let mut saw_bound_or_unknown = false;
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            match resolve(part, engine) {
                KeyResolution::Unbound => {}
                other => {
                    saw_bound_or_unknown = true;
                    if other != KeyResolution::Unknown {
                        return other;
                    }
                }
            }
        }
        return if saw_bound_or_unknown {
            KeyResolution::Unknown
        } else {
            KeyResolution::Unbound
        };
    }

    resolve_single(raw, engine)
}

fn split_bracket_segments(raw: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current: Option<String> = None;
    for ch in raw.chars() {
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
    segments
}

fn resolve_segments(segments: &[String], engine: Engine) -> KeyResolution {
    let cleaned: Vec<&str> = segments.iter().map(|s| s.trim()).collect();
    if cleaned.len() == 1 {
        if cleaned[0].is_empty() {
            return KeyResolution::Unbound;
        }
        return resolve_single(cleaned[0], engine);
    }
    // 多段：过滤修饰键后取第一个可解析的主键；只有修饰键时取最后一个。
    let mut first_unknown = false;
    let mut last_modifier = None;
    for seg in &cleaned {
        if seg.is_empty() || is_unbound_marker(&seg.to_lowercase(), engine) {
            continue;
        }
        if let Some(token) = modifier_token(seg) {
            last_modifier = Some(token);
            continue;
        }
        match resolve_single(seg, engine) {
            KeyResolution::Bound(token) => return KeyResolution::Bound(token),
            KeyResolution::Unbound => {}
            KeyResolution::Unknown => first_unknown = true,
        }
    }
    match last_modifier {
        Some(token) => KeyResolution::Bound(token),
        None if first_unknown => KeyResolution::Unknown,
        None => KeyResolution::Unbound,
    }
}

/// `[Shift]`/`[Ctrl]`/`[Alt]` 等纯修饰键段的 Token。
fn modifier_token(segment: &str) -> Option<TokenId> {
    Some(match compact(segment).as_str() {
        "shift" | "lshift" | "leftshift" | "shiftleft" => KEY_LEFT_SHIFT,
        "rshift" | "rightshift" | "shiftright" => KEY_RIGHT_SHIFT,
        "ctrl" | "lctrl" | "leftctrl" | "leftcontrol" | "control" | "controlleft" => KEY_LEFT_CTRL,
        "rctrl" | "rightctrl" | "rightcontrol" | "controlright" => KEY_RIGHT_CTRL,
        "alt" | "lalt" | "leftalt" | "altleft" | "option" => KEY_LEFT_ALT,
        "ralt" | "rightalt" | "altright" | "altgr" | "optionright" => KEY_RIGHT_ALT,
        "win" | "lwin" | "leftwin" | "leftwindows" | "windows" => KEY_LEFT_WIN,
        "rwin" | "rightwin" | "rightwindows" => KEY_RIGHT_WIN,
        _ => return None,
    })
}

fn is_unbound_marker(lower: &str, engine: Engine) -> bool {
    matches!(
        lower,
        "" | "none"
            | "unbound"
            | "<unbound>"
            | "unknown"
            | "<none>"
            | "null"
            | "nil"
            | "key.keyboard.unknown"
            | "key.mouse.unknown"
            | "key.keyboard.-1"
            | "key.keyboard.none"
            | "unboundkey"
    ) || (engine == Engine::Unreal && lower == "invalid")
}

fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn resolve_single(raw: &str, engine: Engine) -> KeyResolution {
    let trimmed = raw.trim().trim_matches('"').trim();
    let lower = trimmed.to_lowercase();
    if is_unbound_marker(&lower, engine) {
        return KeyResolution::Unbound;
    }
    // Source/Apex 配置里左方括号键写作 `[[`（转义）。
    if engine == Engine::Source && trimmed == "[[" {
        return KeyResolution::Bound(KEY_LEFT_BRACKET);
    }

    // Minecraft 命名空间前缀（其它引擎的输入若带此前缀也容错处理）。
    let mut text = trimmed;
    let mut mouse_namespace = false;
    if lower.starts_with("key.keyboard.") {
        text = &trimmed["key.keyboard.".len()..];
    } else if lower.starts_with("key.mouse.") {
        text = &trimmed["key.mouse.".len()..];
        mouse_namespace = true;
    }
    let lower_owned = text.trim().to_lowercase();
    let lower = lower_owned.trim();
    if lower.is_empty() || is_unbound_marker(lower, engine) {
        return KeyResolution::Unbound;
    }

    if mouse_namespace {
        if let Some(token) = mouse_namespace_lookup(lower).or_else(|| mouse_alias(lower)) {
            return KeyResolution::Bound(token);
        }
        return KeyResolution::Unknown;
    }

    // 单字符：字母、数字、标点。
    if let Some(res) = single_char(lower) {
        return res;
    }

    let c = compact(lower);

    if engine == Engine::Source
        && let Some(token) = source_gamepad_alias(&c)
    {
        return KeyResolution::Bound(token);
    }
    if let Some(token) = gamepad_alias(&c) {
        return KeyResolution::Bound(token);
    }
    if let Some(token) = keyboard_alias(&c) {
        return KeyResolution::Bound(token);
    }
    if let Some(token) = mouse_alias(&c) {
        return KeyResolution::Bound(token);
    }
    KeyResolution::Unknown
}

fn single_char(lower: &str) -> Option<KeyResolution> {
    let mut chars = lower.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let token = match ch {
        'a'..='z' => letter_token(ch)?,
        '0'..='9' => digit_token(ch)?,
        '`' => KEY_GRAVE,
        '-' => KEY_MINUS,
        '=' => KEY_EQUALS,
        '[' => KEY_LEFT_BRACKET,
        ']' => KEY_RIGHT_BRACKET,
        '\\' => KEY_BACKSLASH,
        ';' => KEY_SEMICOLON,
        '\'' => KEY_APOSTROPHE,
        ',' => KEY_COMMA,
        '.' => KEY_PERIOD,
        '/' => KEY_SLASH,
        _ => return None,
    };
    Some(KeyResolution::Bound(token))
}

fn letter_token(ch: char) -> Option<TokenId> {
    Some(match ch {
        'a' => KEY_A,
        'b' => KEY_B,
        'c' => KEY_C,
        'd' => KEY_D,
        'e' => KEY_E,
        'f' => KEY_F,
        'g' => KEY_G,
        'h' => KEY_H,
        'i' => KEY_I,
        'j' => KEY_J,
        'k' => KEY_K,
        'l' => KEY_L,
        'm' => KEY_M,
        'n' => KEY_N,
        'o' => KEY_O,
        'p' => KEY_P,
        'q' => KEY_Q,
        'r' => KEY_R,
        's' => KEY_S,
        't' => KEY_T,
        'u' => KEY_U,
        'v' => KEY_V,
        'w' => KEY_W,
        'x' => KEY_X,
        'y' => KEY_Y,
        'z' => KEY_Z,
        _ => return None,
    })
}

fn digit_token(ch: char) -> Option<TokenId> {
    Some(match ch {
        '1' => KEY_1,
        '2' => KEY_2,
        '3' => KEY_3,
        '4' => KEY_4,
        '5' => KEY_5,
        '6' => KEY_6,
        '7' => KEY_7,
        '8' => KEY_8,
        '9' => KEY_9,
        '0' => KEY_0,
        _ => return None,
    })
}

/// Minecraft `key.mouse.*` 的短名：left/right/middle/1..5。
fn mouse_namespace_lookup(lower: &str) -> Option<TokenId> {
    let c = compact(lower);
    Some(match c.as_str() {
        "left" | "1" | "mouse1" => MOUSE_LEFT,
        "right" | "2" | "mouse2" => MOUSE_RIGHT,
        "middle" | "3" | "mouse3" => MOUSE_MIDDLE,
        "4" | "button4" | "mouse4" => MOUSE_BUTTON_4,
        "5" | "button5" | "mouse5" => MOUSE_BUTTON_5,
        _ => return None,
    })
}

fn source_gamepad_alias(c: &str) -> Option<TokenId> {
    Some(match c {
        "back" => GAMEPAD_BACK,
        "up" => GAMEPAD_DPAD_UP,
        "down" => GAMEPAD_DPAD_DOWN,
        "left" => GAMEPAD_DPAD_LEFT,
        "right" => GAMEPAD_DPAD_RIGHT,
        "home" => GAMEPAD_HOME,
        "start" => GAMEPAD_START,
        _ => return None,
    })
}

fn gamepad_alias(c: &str) -> Option<TokenId> {
    Some(match c {
        "abutton" | "gamepada" | "pada" => GAMEPAD_A,
        "bbutton" | "gamepadb" | "padb" => GAMEPAD_B,
        "xbutton" | "gamepadx" | "padx" => GAMEPAD_X,
        "ybutton" | "gamepady" | "pady" => GAMEPAD_Y,
        "lshoulder" | "leftshoulder" | "leftbumper" | "lb" => GAMEPAD_LEFT_BUMPER,
        "rshoulder" | "rightshoulder" | "rightbumper" | "rb" => GAMEPAD_RIGHT_BUMPER,
        "ltrigger" | "lefttrigger" | "lefttriggerbutton" | "lt" => GAMEPAD_LEFT_TRIGGER,
        "rtrigger" | "righttrigger" | "righttriggerbutton" | "rt" => GAMEPAD_RIGHT_TRIGGER,
        "gamepadback" | "select" => GAMEPAD_BACK,
        "gamepadstart" | "start" => GAMEPAD_START,
        "stick1" | "lstick" | "leftstick" | "l3" | "leftthumb" => GAMEPAD_LEFT_STICK,
        "stick2" | "rstick" | "rightstick" | "r3" | "rightthumb" => GAMEPAD_RIGHT_STICK,
        "guide" | "gamepadhome" => GAMEPAD_HOME,
        "dpadup" | "dpadnorth" => GAMEPAD_DPAD_UP,
        "dpaddown" | "dpadsouth" => GAMEPAD_DPAD_DOWN,
        "dpadleft" | "dpadwest" => GAMEPAD_DPAD_LEFT,
        "dpadright" | "dpadeast" => GAMEPAD_DPAD_RIGHT,
        _ => return None,
    })
}

fn mouse_alias(c: &str) -> Option<TokenId> {
    Some(match c {
        "mouse1" | "mouseleft" | "leftmouse" | "mouseleftbutton" | "leftmousebutton"
        | "leftbutton" | "button1" | "mousebutton1" | "lmb" | "mouse0" | "mousebutton0"
        | "leftclick" => MOUSE_LEFT,
        "mouse2" | "mouseright" | "rightmouse" | "mouserightbutton" | "rightmousebutton"
        | "rightbutton" | "button2" | "mousebutton2" | "rmb" | "rightclick" => MOUSE_RIGHT,
        "mouse3" | "mousemiddle" | "middlemouse" | "mousemiddlebutton" | "middlemousebutton"
        | "middlebutton" | "button3" | "mousebutton3" | "mmb" | "middleclick" => MOUSE_MIDDLE,
        "mouse4" | "mousebutton4" | "button4" | "m4" | "mousex1" | "xbutton1" | "x1"
        | "thumbmousebutton" | "thumbmousebutton1" | "mouseback" | "backmouse" | "sidebutton1"
        | "mouseb4" | "mbutton4" => MOUSE_BUTTON_4,
        "mouse5" | "mousebutton5" | "button5" | "m5" | "mousex2" | "xbutton2" | "x2"
        | "thumbmousebutton2" | "mouseforward" | "forwardmouse" | "sidebutton2" | "mouseb5"
        | "mbutton5" => MOUSE_BUTTON_5,
        "mwheelup" | "mousewheelup" | "wheelup" | "scrollup" | "mousescrollup" | "mwup" => WHEEL_UP,
        "mwheeldown" | "mousewheeldown" | "wheeldown" | "scrolldown" | "mousescrolldown"
        | "mwdown" => WHEEL_DOWN,
        _ => return None,
    })
}

fn keyboard_alias(c: &str) -> Option<TokenId> {
    Some(match c {
        "esc" | "escape" | "keyescape" => KEY_ESC,
        "f1" => KEY_F1,
        "f2" => KEY_F2,
        "f3" => KEY_F3,
        "f4" => KEY_F4,
        "f5" => KEY_F5,
        "f6" => KEY_F6,
        "f7" => KEY_F7,
        "f8" => KEY_F8,
        "f9" => KEY_F9,
        "f10" => KEY_F10,
        "f11" => KEY_F11,
        "f12" => KEY_F12,
        "prtsc" | "printscreen" | "snapshot" => KEY_PRINT_SCREEN,
        "scrlk" | "scrolllock" | "scrollock" => KEY_SCROLL_LOCK,
        "pause" | "break" => KEY_PAUSE,
        "grave" | "graveaccent" | "tilde" | "backquote" | "backtick" | "oem3" | "quoteleft" => {
            KEY_GRAVE
        }
        "one" => KEY_1,
        "two" => KEY_2,
        "three" => KEY_3,
        "four" => KEY_4,
        "five" => KEY_5,
        "six" => KEY_6,
        "seven" => KEY_7,
        "eight" => KEY_8,
        "nine" => KEY_9,
        "zero" => KEY_0,
        "minus" | "hyphen" | "dash" | "oemminus" => KEY_MINUS,
        "equal" | "equals" | "plus" => KEY_EQUALS,
        "backspace" | "back" | "bspace" | "backspacekey" => KEY_BACKSPACE,
        "ins" | "insert" => KEY_INSERT,
        "home" => KEY_HOME,
        "pgup" | "pageup" | "prior" => KEY_PAGE_UP,
        "tab" => KEY_TAB,
        "leftbracket" | "lbracket" | "bracketleft" | "openbracket" | "leftsquarebracket" => {
            KEY_LEFT_BRACKET
        }
        "rightbracket" | "rbracket" | "bracketright" | "closebracket" | "rightsquarebracket" => {
            KEY_RIGHT_BRACKET
        }
        "backslash" | "backslant" | "oem5" => KEY_BACKSLASH,
        "del" | "delete" => KEY_DELETE,
        "end" => KEY_END,
        "pgdn" | "pagedown" | "next" => KEY_PAGE_DOWN,
        "caps" | "capslock" | "capslockkey" => KEY_CAPS_LOCK,
        "semicolon" | "semi" | "oemsemicolon" => KEY_SEMICOLON,
        "apostrophe" | "quote" | "singlequote" | "oemquotes" => KEY_APOSTROPHE,
        "enter" | "return" => KEY_ENTER,
        "shift" | "lshift" | "leftshift" | "shiftleft" => KEY_LEFT_SHIFT,
        "rshift" | "rightshift" | "shiftright" => KEY_RIGHT_SHIFT,
        "comma" => KEY_COMMA,
        "period" | "dot" => KEY_PERIOD,
        "slash" | "forwardslash" => KEY_SLASH,
        "ctrl" | "lctrl" | "leftctrl" | "leftcontrol" | "control" | "controlleft" => KEY_LEFT_CTRL,
        "rctrl" | "rightctrl" | "rightcontrol" | "controlright" => KEY_RIGHT_CTRL,
        "win" | "windows" | "lwin" | "leftwin" | "leftwindows" | "windowsleft" | "super"
        | "meta" | "os" | "command" | "cmd" => KEY_LEFT_WIN,
        "rwin" | "rightwin" | "rightwindows" | "windowsright" => KEY_RIGHT_WIN,
        "alt" | "lalt" | "leftalt" | "altleft" | "option" => KEY_LEFT_ALT,
        "ralt" | "rightalt" | "altright" | "altgr" | "optionright" => KEY_RIGHT_ALT,
        "space" | "spacebar" | "spacekey" => KEY_SPACE,
        "menu" | "apps" | "application" | "contextmenu" => KEY_MENU,
        "up" | "uparrow" | "arrowup" | "cursorup" => KEY_UP,
        "down" | "downarrow" | "arrowdown" | "cursordown" => KEY_DOWN,
        "left" | "leftarrow" | "arrowleft" | "cursorleft" => KEY_LEFT,
        "right" | "rightarrow" | "arrowright" | "cursorright" => KEY_RIGHT,
        "numlock" => KEY_NUM_LOCK,
        "ndiv" | "numdivide" | "numdiv" | "keypaddivide" | "keypadslash" | "divide"
        | "kpdivide" | "kpslash" | "numpaddivide" | "numpadslash" => KEY_NUM_DIVIDE,
        "nmul" | "nummultiply" | "keypadmultiply" | "multiply" | "kpmultiply" | "kpmul"
        | "numpadmultiply" => KEY_NUM_MULTIPLY,
        "nsub" | "numsubtract" | "keypadsubtract" | "subtract" | "kpsubtract" | "kpminus"
        | "numpadsubtract" | "numpadminus" => KEY_NUM_SUBTRACT,
        "n7" | "num7" | "keypad7" | "kp7" | "numpad7" | "numpadseven" | "kphome" => KEY_NUM_7,
        "n8" | "num8" | "keypad8" | "kp8" | "numpad8" | "numpadeight" | "kpuparrow" => KEY_NUM_8,
        "n9" | "num9" | "keypad9" | "kp9" | "numpad9" | "numpadnine" | "kppgup" => KEY_NUM_9,
        "nadd" | "numadd" | "keypadadd" | "add" | "kpadd" | "kpplus" | "numpadadd"
        | "numpadplus" => KEY_NUM_ADD,
        "n4" | "num4" | "keypad4" | "kp4" | "numpad4" | "numpadfour" | "kpleftarrow" => KEY_NUM_4,
        "n5" | "num5" | "keypad5" | "kp5" | "numpad5" | "numpadfive" => KEY_NUM_5,
        "n6" | "num6" | "keypad6" | "kp6" | "numpad6" | "numpadsix" | "kprightarrow" => KEY_NUM_6,
        "n1" | "num1" | "keypad1" | "kp1" | "numpad1" | "numpadone" | "kpend" => KEY_NUM_1,
        "n2" | "num2" | "keypad2" | "kp2" | "numpad2" | "numpadtwo" | "kpdownarrow" => KEY_NUM_2,
        "n3" | "num3" | "keypad3" | "kp3" | "numpad3" | "numpadthree" | "kppgdwn" | "kppgdn"
        | "kppagedown" => KEY_NUM_3,
        "nenter" | "numenter" | "keypadenter" | "kpenter" | "numpadenter" => KEY_NUM_ENTER,
        "n0" | "num0" | "keypad0" | "kp0" | "numpad0" | "numpadzero" | "kpins" | "kpinsert" => {
            KEY_NUM_0
        }
        "ndot" | "numdecimal" | "keypaddecimal" | "decimal" | "kpdecimal" | "kpdel"
        | "kpdelete" | "kpdot" | "numpaddecimal" | "numpadperiod" | "numpaddot" => KEY_NUM_DECIMAL,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn bound(raw: &str) -> TokenId {
        match normalize_key(raw) {
            KeyResolution::Bound(token) => token,
            other => panic!("{raw:?} 应解析为 Bound，实际 {other:?}"),
        }
    }

    #[test]
    fn letters_and_digits_follow_keymap_ids() {
        for (ch, token) in [
            ('a', KEY_A),
            ('b', KEY_B),
            ('c', KEY_C),
            ('d', KEY_D),
            ('e', KEY_E),
            ('f', KEY_F),
            ('g', KEY_G),
            ('h', KEY_H),
            ('i', KEY_I),
            ('j', KEY_J),
            ('k', KEY_K),
            ('l', KEY_L),
            ('m', KEY_M),
            ('n', KEY_N),
            ('o', KEY_O),
            ('p', KEY_P),
            ('q', KEY_Q),
            ('r', KEY_R),
            ('s', KEY_S),
            ('t', KEY_T),
            ('u', KEY_U),
            ('v', KEY_V),
            ('w', KEY_W),
            ('x', KEY_X),
            ('y', KEY_Y),
            ('z', KEY_Z),
        ] {
            assert_eq!(bound(&ch.to_string()), token, "字母 {ch}");
            assert_eq!(bound(&ch.to_ascii_uppercase().to_string()), token);
        }
        for (ch, token) in [
            ('1', KEY_1),
            ('2', KEY_2),
            ('3', KEY_3),
            ('4', KEY_4),
            ('5', KEY_5),
            ('6', KEY_6),
            ('7', KEY_7),
            ('8', KEY_8),
            ('9', KEY_9),
            ('0', KEY_0),
        ] {
            assert_eq!(bound(&ch.to_string()), token);
        }
        assert_eq!(bound("One"), KEY_1);
        assert_eq!(bound("Nine"), KEY_9);
        assert_eq!(bound("Zero"), KEY_0);
    }

    #[test]
    fn whitespace_modifiers_and_common_keys() {
        for raw in [
            "SPACE",
            "SpaceBar",
            "key.keyboard.space",
            "[Space]",
            "Space",
        ] {
            assert_eq!(bound(raw), KEY_SPACE, "{raw}");
        }
        for raw in [
            "SHIFT",
            "LSHIFT",
            "LeftShift",
            "key.keyboard.left.shift",
            "[Shift]",
            "L Shift",
        ] {
            assert_eq!(bound(raw), KEY_LEFT_SHIFT, "{raw}");
        }
        for raw in [
            "CTRL",
            "LCTRL",
            "LeftControl",
            "[Ctrl]",
            "key.keyboard.left.control",
        ] {
            assert_eq!(bound(raw), KEY_LEFT_CTRL, "{raw}");
        }
        assert_eq!(bound("ALT"), KEY_LEFT_ALT);
        assert_eq!(bound("[Alt]"), KEY_LEFT_ALT);
        assert_eq!(bound("key.keyboard.left.alt"), KEY_LEFT_ALT);
        assert_eq!(bound("key.keyboard.right.alt"), KEY_RIGHT_ALT);
        assert_eq!(bound("key.keyboard.right.shift"), KEY_RIGHT_SHIFT);
        assert_eq!(bound("key.keyboard.right.control"), KEY_RIGHT_CTRL);
        assert_eq!(bound("TAB"), KEY_TAB);
        assert_eq!(bound("[Tab]"), KEY_TAB);
        for raw in ["ESCAPE", "Esc", "[Escape]", "key.keyboard.escape"] {
            assert_eq!(bound(raw), KEY_ESC, "{raw}");
        }
        assert_eq!(bound("ENTER"), KEY_ENTER);
        assert_eq!(bound("RETURN"), KEY_ENTER);
        assert_eq!(bound("BACKSPACE"), KEY_BACKSPACE);
        assert_eq!(bound("CAPSLOCK"), KEY_CAPS_LOCK);
        assert_eq!(bound("key.keyboard.caps.lock"), KEY_CAPS_LOCK);
        assert_eq!(bound("UPARROW"), KEY_UP);
        assert_eq!(bound("key.keyboard.up"), KEY_UP);
        assert_eq!(bound("key.keyboard.down"), KEY_DOWN);
        assert_eq!(bound("key.keyboard.left"), KEY_LEFT);
        assert_eq!(bound("key.keyboard.right"), KEY_RIGHT);
        assert_eq!(bound("PAGEUP"), KEY_PAGE_UP);
        assert_eq!(bound("key.keyboard.page.up"), KEY_PAGE_UP);
        assert_eq!(bound("key.keyboard.page.down"), KEY_PAGE_DOWN);
        assert_eq!(bound("key.keyboard.insert"), KEY_INSERT);
        assert_eq!(bound("key.keyboard.delete"), KEY_DELETE);
        assert_eq!(bound("key.keyboard.home"), KEY_HOME);
        assert_eq!(bound("key.keyboard.end"), KEY_END);
        assert_eq!(bound("key.keyboard.print.screen"), KEY_PRINT_SCREEN);
        assert_eq!(bound("key.keyboard.scroll.lock"), KEY_SCROLL_LOCK);
        assert_eq!(bound("key.keyboard.pause"), KEY_PAUSE);
        assert_eq!(bound("key.keyboard.num.lock"), KEY_NUM_LOCK);
        assert_eq!(bound("MENU"), KEY_MENU);
        assert_eq!(bound("LWIN"), KEY_LEFT_WIN);
        assert_eq!(bound("RWIN"), KEY_RIGHT_WIN);
    }

    #[test]
    fn f_keys_and_punctuation() {
        for i in 1..=12u16 {
            let token = match i {
                1 => KEY_F1,
                2 => KEY_F2,
                3 => KEY_F3,
                4 => KEY_F4,
                5 => KEY_F5,
                6 => KEY_F6,
                7 => KEY_F7,
                8 => KEY_F8,
                9 => KEY_F9,
                10 => KEY_F10,
                11 => KEY_F11,
                _ => KEY_F12,
            };
            assert_eq!(bound(&format!("F{i}")), token);
            assert_eq!(bound(&format!("key.keyboard.f{i}")), token);
        }
        for (raw, token) in [
            ("`", KEY_GRAVE),
            ("key.keyboard.grave.accent", KEY_GRAVE),
            ("-", KEY_MINUS),
            ("key.keyboard.minus", KEY_MINUS),
            ("=", KEY_EQUALS),
            ("key.keyboard.equal", KEY_EQUALS),
            ("[", KEY_LEFT_BRACKET),
            ("key.keyboard.left.bracket", KEY_LEFT_BRACKET),
            ("]", KEY_RIGHT_BRACKET),
            ("key.keyboard.right.bracket", KEY_RIGHT_BRACKET),
            ("\\", KEY_BACKSLASH),
            ("key.keyboard.backslash", KEY_BACKSLASH),
            (";", KEY_SEMICOLON),
            ("key.keyboard.semicolon", KEY_SEMICOLON),
            ("'", KEY_APOSTROPHE),
            ("key.keyboard.apostrophe", KEY_APOSTROPHE),
            (",", KEY_COMMA),
            ("key.keyboard.comma", KEY_COMMA),
            (".", KEY_PERIOD),
            ("key.keyboard.period", KEY_PERIOD),
            ("/", KEY_SLASH),
            ("key.keyboard.slash", KEY_SLASH),
        ] {
            assert_eq!(bound(raw), token, "{raw}");
        }
    }

    #[test]
    fn mouse_and_wheel_names() {
        for (raw, token) in [
            ("MOUSE1", MOUSE_LEFT),
            ("MOUSE2", MOUSE_RIGHT),
            ("MOUSE3", MOUSE_MIDDLE),
            ("MOUSE4", MOUSE_BUTTON_4),
            ("MOUSE5", MOUSE_BUTTON_5),
            ("LeftMouseButton", MOUSE_LEFT),
            ("RightMouseButton", MOUSE_RIGHT),
            ("MiddleMouseButton", MOUSE_MIDDLE),
            ("ThumbMouseButton", MOUSE_BUTTON_4),
            ("ThumbMouseButton2", MOUSE_BUTTON_5),
            ("MWHEELUP", WHEEL_UP),
            ("MWHEELDOWN", WHEEL_DOWN),
            ("MouseScrollUp", WHEEL_UP),
            ("MouseScrollDown", WHEEL_DOWN),
            ("key.mouse.left", MOUSE_LEFT),
            ("key.mouse.right", MOUSE_RIGHT),
            ("key.mouse.middle", MOUSE_MIDDLE),
            ("key.mouse.4", MOUSE_BUTTON_4),
            ("key.mouse.5", MOUSE_BUTTON_5),
            ("[Button 1]", MOUSE_LEFT),
            ("[Button 2]", MOUSE_RIGHT),
            ("[Button 3]", MOUSE_MIDDLE),
            ("[Button 4]", MOUSE_BUTTON_4),
            ("[Button 5]", MOUSE_BUTTON_5),
        ] {
            assert_eq!(bound(raw), token, "{raw}");
        }
    }

    #[test]
    fn keypad_aliases() {
        for (raw, token) in [
            ("KP_INS", KEY_NUM_0),
            ("KP_END", KEY_NUM_1),
            ("KP_DOWNARROW", KEY_NUM_2),
            ("KP_PGDN", KEY_NUM_3),
            ("KP_LEFTARROW", KEY_NUM_4),
            ("KP_5", KEY_NUM_5),
            ("KP_RIGHTARROW", KEY_NUM_6),
            ("KP_HOME", KEY_NUM_7),
            ("KP_UPARROW", KEY_NUM_8),
            ("KP_PGUP", KEY_NUM_9),
            ("KP_SLASH", KEY_NUM_DIVIDE),
            ("KP_MULTIPLY", KEY_NUM_MULTIPLY),
            ("KP_MINUS", KEY_NUM_SUBTRACT),
            ("KP_PLUS", KEY_NUM_ADD),
            ("KP_ENTER", KEY_NUM_ENTER),
            ("KP_DEL", KEY_NUM_DECIMAL),
            ("key.keyboard.keypad.0", KEY_NUM_0),
            ("key.keyboard.keypad.5", KEY_NUM_5),
            ("key.keyboard.keypad.add", KEY_NUM_ADD),
            ("key.keyboard.keypad.subtract", KEY_NUM_SUBTRACT),
            ("key.keyboard.keypad.multiply", KEY_NUM_MULTIPLY),
            ("key.keyboard.keypad.divide", KEY_NUM_DIVIDE),
            ("key.keyboard.keypad.enter", KEY_NUM_ENTER),
            ("key.keyboard.keypad.decimal", KEY_NUM_DECIMAL),
            ("NumPadZero", KEY_NUM_0),
            ("NumPadNine", KEY_NUM_9),
        ] {
            assert_eq!(bound(raw), token, "{raw}");
        }
    }

    #[test]
    fn unbound_markers_and_unknowns() {
        for raw in [
            "",
            "   ",
            "None",
            "[<Unbound>]",
            "<Unbound>",
            "key.keyboard.unknown",
            "key.mouse.unknown",
            "[ ]",
            "[]",
        ] {
            assert_eq!(normalize_key(raw), KeyResolution::Unbound, "{raw:?}");
        }
        assert_eq!(normalize_unreal_key("Invalid"), KeyResolution::Unbound);
        assert_eq!(normalize_key("Invalid"), KeyResolution::Unknown);
        for raw in ["NotAKey", "MOUSE99", "key.keyboard.nonexistent", "F13"] {
            assert_eq!(normalize_key(raw), KeyResolution::Unknown, "{raw:?}");
        }
    }

    #[test]
    fn source_specific_gamepad_and_letters() {
        assert_eq!(normalize_source_key("w"), KeyResolution::Bound(KEY_W));
        assert_eq!(
            normalize_source_key("["),
            KeyResolution::Bound(KEY_LEFT_BRACKET)
        );
        assert_eq!(
            normalize_source_key("MWHEELUP"),
            KeyResolution::Bound(WHEEL_UP)
        );
        // Apex/Source 配置里左方括号键写作 `[[`
        assert_eq!(
            normalize_source_key("[["),
            KeyResolution::Bound(KEY_LEFT_BRACKET)
        );
        assert_eq!(
            normalize_source_key("]"),
            KeyResolution::Bound(KEY_RIGHT_BRACKET)
        );
        // Source 里 UP/BACK 是手柄键；通用入口里 UP 是键盘方向键。
        assert_eq!(
            normalize_source_key("UP"),
            KeyResolution::Bound(GAMEPAD_DPAD_UP)
        );
        assert_eq!(normalize_key("UP"), KeyResolution::Bound(KEY_UP));
        assert_eq!(
            normalize_source_key("BACK"),
            KeyResolution::Bound(GAMEPAD_BACK)
        );
        assert_eq!(normalize_key("BACK"), KeyResolution::Bound(KEY_BACKSPACE));
        assert_eq!(
            normalize_source_key("HOME"),
            KeyResolution::Bound(GAMEPAD_HOME)
        );
        assert_eq!(
            normalize_source_key("A_BUTTON"),
            KeyResolution::Bound(GAMEPAD_A)
        );
        assert_eq!(
            normalize_source_key("L_SHOULDER"),
            KeyResolution::Bound(GAMEPAD_LEFT_BUMPER)
        );
        assert_eq!(
            normalize_source_key("R_TRIGGER"),
            KeyResolution::Bound(GAMEPAD_RIGHT_TRIGGER)
        );
        assert_eq!(
            normalize_source_key("STICK1"),
            KeyResolution::Bound(GAMEPAD_LEFT_STICK)
        );
        assert_eq!(
            normalize_source_key("STICK2"),
            KeyResolution::Bound(GAMEPAD_RIGHT_STICK)
        );
        assert_eq!(
            normalize_source_key("UPARROW"),
            KeyResolution::Bound(KEY_UP)
        );
        // 通用入口也接受手柄别名。
        assert_eq!(normalize_key("A_BUTTON"), KeyResolution::Bound(GAMEPAD_A));
        assert_eq!(
            normalize_key("ThumbMouseButton2"),
            KeyResolution::Bound(MOUSE_BUTTON_5)
        );
    }

    #[test]
    fn lol_chord_and_bracket_forms() {
        assert_eq!(normalize_lol_key("[q]"), KeyResolution::Bound(KEY_Q));
        assert_eq!(normalize_lol_key("[Ctrl][q]"), KeyResolution::Bound(KEY_Q));
        assert_eq!(
            normalize_lol_key("[Alt][Button 1]"),
            KeyResolution::Bound(MOUSE_LEFT)
        );
        assert_eq!(
            normalize_lol_key("[L Shift]"),
            KeyResolution::Bound(KEY_LEFT_SHIFT)
        );
        assert_eq!(
            normalize_lol_key("[Up Arrow]"),
            KeyResolution::Bound(KEY_UP)
        );
        assert_eq!(
            normalize_lol_key("[Down Arrow]"),
            KeyResolution::Bound(KEY_DOWN)
        );
        assert_eq!(
            normalize_lol_key("[Page Up]"),
            KeyResolution::Bound(KEY_PAGE_UP)
        );
        assert_eq!(normalize_lol_key("[<Unbound>]"), KeyResolution::Unbound);
        assert_eq!(normalize_lol_key("[ ]"), KeyResolution::Unbound);
        assert_eq!(normalize_lol_key("[a],[x]"), KeyResolution::Bound(KEY_A));
        assert_eq!(normalize_lol_key("[Ctrl][6]"), KeyResolution::Bound(KEY_6));
        assert_eq!(
            normalize_lol_key("[Shift][F1]"),
            KeyResolution::Bound(KEY_F1)
        );
        assert_eq!(normalize_lol_key("[Alt][d],"), KeyResolution::Bound(KEY_D));
    }

    #[test]
    fn minecraft_and_unreal_forms() {
        assert_eq!(
            normalize_minecraft_key("key.keyboard.left.shift"),
            KeyResolution::Bound(KEY_LEFT_SHIFT)
        );
        assert_eq!(
            normalize_minecraft_key("key.keyboard.grave.accent"),
            KeyResolution::Bound(KEY_GRAVE)
        );
        assert_eq!(
            normalize_minecraft_key("key.keyboard.keypad.enter"),
            KeyResolution::Bound(KEY_NUM_ENTER)
        );
        assert_eq!(
            normalize_minecraft_key("key.mouse.left"),
            KeyResolution::Bound(MOUSE_LEFT)
        );
        assert_eq!(
            normalize_minecraft_key("key.mouse.4"),
            KeyResolution::Bound(MOUSE_BUTTON_4)
        );
        assert_eq!(
            normalize_minecraft_key("key.keyboard.unknown"),
            KeyResolution::Unbound
        );
        // Unreal / Valorant
        assert_eq!(
            normalize_unreal_key("Space"),
            KeyResolution::Bound(KEY_SPACE)
        );
        assert_eq!(
            normalize_unreal_key("LeftShift"),
            KeyResolution::Bound(KEY_LEFT_SHIFT)
        );
        assert_eq!(normalize_unreal_key("One"), KeyResolution::Bound(KEY_1));
        assert_eq!(
            normalize_unreal_key("LeftMouseButton"),
            KeyResolution::Bound(MOUSE_LEFT)
        );
        assert_eq!(
            normalize_unreal_key("MouseScrollUp"),
            KeyResolution::Bound(WHEEL_UP)
        );
        assert_eq!(
            normalize_unreal_key("ThumbMouseButton2"),
            KeyResolution::Bound(MOUSE_BUTTON_5)
        );
        assert_eq!(
            normalize_unreal_key("Semicolon"),
            KeyResolution::Bound(KEY_SEMICOLON)
        );
        assert_eq!(
            normalize_unreal_key("Apostrophe"),
            KeyResolution::Bound(KEY_APOSTROPHE)
        );
        assert_eq!(
            normalize_unreal_key("BackSlash"),
            KeyResolution::Bound(KEY_BACKSLASH)
        );
    }
}
