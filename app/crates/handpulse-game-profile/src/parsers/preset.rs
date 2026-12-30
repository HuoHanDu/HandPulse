//! 通用 WASD 预设与已知游戏降级预设的构造。

use std::path::Path;

use crate::model::*;
use crate::util::sha256_hex;

/// 通用 WASD 模板：W/A/S/D 移动 + 空格跳跃 + 鼠标左键开火（最小可用集）。
pub fn wasd_bindings() -> Vec<ActionBinding> {
    vec![
        ActionBinding::new("forward", "前进", ActionCategory::MoveForward, vec![KEY_W])
            .with_default(true),
        ActionBinding::new("left", "左移", ActionCategory::MoveLeft, vec![KEY_A])
            .with_default(true),
        ActionBinding::new("back", "后退", ActionCategory::MoveBack, vec![KEY_S])
            .with_default(true),
        ActionBinding::new("right", "右移", ActionCategory::MoveRight, vec![KEY_D])
            .with_default(true),
        ActionBinding::new("jump", "跳跃", ActionCategory::Jump, vec![KEY_SPACE])
            .with_default(true),
        ActionBinding::new(
            "fire",
            "开火",
            ActionCategory::PrimaryFire,
            vec![MOUSE_LEFT],
        )
        .with_default(true),
    ]
}

/// 为任意应用创建基础 WASD 预设档案（手动添加非内置游戏时使用）。
///
/// - `game_id` 取 exe 名的稳定 slug（如 `MyGame.exe` → `mygame`；空则 `unknown_app`）；
/// - `source = Preset`，`config_paths` 为空，`config_hash` 为预设内容的稳定哈希；
/// - `file_mtime_ts = None`，`warnings` 为空；之后的手动改键由主程序以 `ManualOverride` 维护。
pub fn preset_profile(
    exe_name: &str,
    exe_path: &str,
    display_name: &str,
    genre: &str,
) -> GameProfile {
    let game_id = slug_from_exe(exe_name, exe_path);
    let bindings = wasd_bindings();
    let hash = preset_hash(&game_id, &bindings);
    GameProfile {
        game_id,
        display_name: if display_name.trim().is_empty() {
            exe_stem(exe_name, exe_path)
        } else {
            display_name.to_string()
        },
        genre: if genre.trim().is_empty() {
            "other".to_string()
        } else {
            genre.to_string()
        },
        source: ProfileSource::Preset,
        config_paths: Vec::new(),
        config_hash: hash,
        file_mtime_ts: None,
        bindings,
        warnings: Vec::new(),
    }
}

/// 已知游戏缺少本地配置时的降级预设（使用该游戏自己的默认键位基线）。
pub(crate) fn preset_with_baseline(
    game_id: &str,
    display_name: &str,
    genre: &str,
    baseline: Vec<ActionBinding>,
    warnings: Vec<String>,
) -> GameProfile {
    GameProfile {
        game_id: game_id.to_string(),
        display_name: display_name.to_string(),
        genre: genre.to_string(),
        source: ProfileSource::Preset,
        config_paths: Vec::new(),
        config_hash: preset_hash(game_id, &baseline),
        file_mtime_ts: None,
        bindings: baseline,
        warnings,
    }
}

fn exe_stem(exe_name: &str, exe_path: &str) -> String {
    let raw = if !exe_name.trim().is_empty() {
        exe_name.trim()
    } else {
        Path::new(exe_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
    };
    let stem = raw
        .trim_end_matches('.')
        .trim_end_matches(".exe")
        .trim_end_matches(".EXE");
    if stem.is_empty() {
        "unknown_app".to_string()
    } else {
        stem.to_string()
    }
}

fn slug_from_exe(exe_name: &str, exe_path: &str) -> String {
    let stem = exe_stem(exe_name, exe_path).to_lowercase();
    let mut out = String::new();
    let mut last_sep = true;
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || !ch.is_ascii() {
            out.push(ch);
            last_sep = false;
        } else if !last_sep {
            out.push('_');
            last_sep = true;
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "unknown_app".to_string()
    } else {
        out
    }
}

fn preset_hash(game_id: &str, bindings: &[ActionBinding]) -> String {
    let mut parts: Vec<Vec<u8>> =
        vec![b"handpulse-preset-v1".to_vec(), game_id.as_bytes().to_vec()];
    for b in bindings {
        parts.push(b.action_id.as_bytes().to_vec());
        parts.push(b.label.as_bytes().to_vec());
        parts.push(b.tokens.iter().flat_map(|t| t.to_le_bytes()).collect());
    }
    let refs: Vec<&[u8]> = parts.iter().map(|p| p.as_slice()).collect();
    sha256_hex(&refs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_profile_for_arbitrary_app_is_stable_wasd() {
        let p = preset_profile(
            "MyGame.exe",
            r"D:\Games\MyGame\MyGame.exe",
            "我的游戏",
            "rpg",
        );
        assert_eq!(p.game_id, "mygame");
        assert_eq!(p.display_name, "我的游戏");
        assert_eq!(p.genre, "rpg");
        assert_eq!(p.source, ProfileSource::Preset);
        assert!(p.config_paths.is_empty());
        assert_eq!(p.config_hash.len(), 64);
        assert_eq!(p.file_mtime_ts, None);
        assert!(p.warnings.is_empty());
        let forward = p
            .bindings
            .iter()
            .find(|b| b.action_id == "forward")
            .unwrap();
        assert_eq!(forward.tokens, vec![KEY_W]);
        assert_eq!(forward.category, ActionCategory::MoveForward);
        assert!(p.bindings.iter().all(|b| b.is_default));
        assert!(
            p.bindings
                .iter()
                .any(|b| b.action_id == "jump" && b.tokens == vec![KEY_SPACE])
        );

        let again = preset_profile(
            "MyGame.exe",
            r"D:\Games\MyGame\MyGame.exe",
            "我的游戏",
            "rpg",
        );
        assert_eq!(p, again);
        let other = preset_profile("Other.exe", r"D:\Games\Other\Other.exe", "其他", "rpg");
        assert_ne!(p.config_hash, other.config_hash);
    }

    #[test]
    fn preset_profile_falls_back_to_path_when_name_empty() {
        let p = preset_profile("", r"C:\Apps\Some Tool\Some Tool.exe", "", "");
        assert_eq!(p.game_id, "some_tool");
        assert_eq!(p.display_name, "Some Tool");
        assert_eq!(p.genre, "other");
        assert!(p.bindings.iter().any(|b| b.tokens == vec![KEY_W]));
    }
}
