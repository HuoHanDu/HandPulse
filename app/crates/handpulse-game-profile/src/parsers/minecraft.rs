//! Minecraft `options.txt` 键位解析。
//!
//! 扫描自定义目录（以及默认 `%APPDATA%/.minecraft`，两者都扫）下最多 4 层目录中的
//! `options.txt`，覆盖 `.minecraft/versions/<整合包>/options.txt` 与
//! `instances/<实例>/.minecraft/options.txt` 布局。只读取 `key_<action>:<glfw_key>` 行；
//! 其它设置行全部忽略，也绝不读取 `launcher_accounts.json` 等账号文件。

use std::fs;
use std::path::{Path, PathBuf};

use crate::key_normalizer::{KeyResolution, normalize_minecraft_key};
use crate::model::*;
use crate::parsers::{make_binding, push_warning};
use crate::scanner::{ResolvedProfile, ScanEnv};
use crate::util::{
    file_mtime_ts, humanize_identifier, path_eq, path_string, read_text_capped, sha256_hex,
};

pub const GAME_ID: &str = "minecraft";
pub const DISPLAY_NAME: &str = "Minecraft";
pub const GENRE: &str = "sandbox";
/// 扫描 `options.txt` 的最大目录深度（相对每个扫描根）。
pub const MAX_SCAN_DEPTH: usize = 4;

const MAX_CONFIG_BYTES: u64 = 8 * 1024 * 1024;

/// `options.txt` 文本解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MinecraftParseResult {
    pub bindings: Vec<ActionBinding>,
    /// 以 `key_` 开头的行数（含未知键/未绑定）。
    pub parsed_key_lines: usize,
    /// 无法识别的键名（去重）。
    pub unknown_keys: Vec<String>,
    pub warnings: Vec<String>,
}

/// 解析 `options.txt` 文本：每行 `key_<action>:<glfw_key>`。
///
/// - 未知键 → 跳过该绑定并记录 warning；
/// - 显式未绑定（`key.keyboard.unknown` 等）→ 保留动作，`tokens` 为空；
/// - 原版常见动作用内置中文标签/分类，模组自定义 `key_*` 动作全部保留并按关键词分类或归 Other。
pub fn parse_options_text(text: &str) -> MinecraftParseResult {
    let mut result = MinecraftParseResult::default();
    let mut bindings: Vec<ActionBinding> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();

    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    for raw_line in body.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key_part, value_part)) = line.split_once(':') else {
            continue;
        };
        let Some(action_raw) = key_part.strip_prefix("key_") else {
            continue;
        };
        let action_raw = action_raw.trim();
        if action_raw.is_empty() {
            continue;
        }
        // 值形如 `key.keyboard.tab:SHIFT` 或 `key.keyboard.x:CONTROL:ALT`：`:` 之后是修饰键后缀
        // （Minecraft 1.21+ 的 options.txt 写法，可能有多个）。
        let raw_value = value_part.trim();
        let mut value_parts = raw_value.split(':');
        let raw_key = value_parts.next().unwrap_or("").trim();
        let mut modifiers: Vec<TokenId> = Vec::new();
        for modifier in value_parts.map(str::trim).filter(|m| !m.is_empty()) {
            match mc_modifier_token(modifier) {
                Some(token) => {
                    if !modifiers.contains(&token) {
                        modifiers.push(token);
                    }
                }
                None => {
                    if !modifier.eq_ignore_ascii_case("none") {
                        push_warning(
                            &mut result.warnings,
                            format!("无法识别的 Minecraft 修饰键: {modifier}（已忽略）"),
                        );
                    }
                }
            }
        }
        result.parsed_key_lines += 1;

        let tokens = match normalize_minecraft_key(raw_key) {
            KeyResolution::Bound(token) => vec![token],
            KeyResolution::Unbound => Vec::new(),
            KeyResolution::Unknown => {
                if !unknown.iter().any(|u| u.eq_ignore_ascii_case(raw_key)) {
                    unknown.push(raw_key.to_string());
                }
                continue;
            }
        };
        let (label, category) = mc_action_meta(action_raw);
        let is_default = match mc_default_token(action_raw) {
            Some(default_token) => tokens == vec![default_token] && modifiers.is_empty(),
            None => false,
        };
        let binding = make_binding(
            action_raw, label, category, tokens, modifiers, None, is_default,
        );
        match bindings
            .iter_mut()
            .find(|b| b.action_id.eq_ignore_ascii_case(action_raw))
        {
            Some(existing) => *existing = binding,
            None => bindings.push(binding),
        }
    }

    for key in unknown.iter().take(8) {
        push_warning(
            &mut result.warnings,
            format!("无法识别的 Minecraft 按键: {key}（已跳过对应绑定）"),
        );
    }
    result.unknown_keys = unknown;
    result.bindings = bindings;
    result
}

/// 解析 Minecraft `options.txt` 的修饰键后缀（`SHIFT` / `CONTROL` / `ALT`，可多个）
/// 为左侧修饰键 Token。`NONE` 由调用方忽略；不认识的名字返回 None。
pub fn mc_modifier_token(name: &str) -> Option<TokenId> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "SHIFT" | "LEFT_SHIFT" | "LEFTSHIFT" => KEY_LEFT_SHIFT,
        "CONTROL" | "CTRL" | "LEFT_CONTROL" | "LEFTCONTROL" => KEY_LEFT_CTRL,
        "ALT" | "LEFT_ALT" | "LEFTALT" => KEY_LEFT_ALT,
        _ => return None,
    })
}

/// Minecraft 内置默认绑定（原版常见动作，`is_default = true`）。
pub fn default_bindings() -> Vec<ActionBinding> {
    MC_ACTIONS
        .iter()
        .map(|(action, label, category, key)| {
            let tokens: Vec<TokenId> = normalize_minecraft_key(key).token().into_iter().collect();
            make_binding(*action, *label, *category, tokens, Vec::new(), None, true)
        })
        .collect()
}

/// 实例标签：优先 `versions/<name>` 或 `instances/<name>` 中的 `<name>`；
/// 否则取 options.txt 父目录名（`.minecraft`/`minecraft` 记为 `default`）。
pub fn instance_label(options_path: &Path) -> String {
    let comps: Vec<String> = options_path
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    for (i, comp) in comps.iter().enumerate() {
        if (comp.eq_ignore_ascii_case("versions") || comp.eq_ignore_ascii_case("instances"))
            && i + 1 < comps.len()
        {
            let label = comps[i + 1].trim();
            if !label.is_empty() {
                return label.to_string();
            }
        }
    }
    let parent = comps.iter().rev().nth(1).map(|s| s.as_str()).unwrap_or("");
    if parent.is_empty()
        || parent.eq_ignore_ascii_case(".minecraft")
        || parent.eq_ignore_ascii_case("minecraft")
    {
        "default".to_string()
    } else {
        parent.to_string()
    }
}

/// 扫描所有 `options.txt` 实例，按 mtime 从新到旧排序（同 mtime 按标签、路径排序）。
///
/// 扫描根 = `custom_dirs` + `env.app_data/.minecraft`（若存在），每个根最多下探 [`MAX_SCAN_DEPTH`] 层。
pub fn scan_candidates(env: &ScanEnv, custom_dirs: &[PathBuf]) -> Vec<ResolvedProfile> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in custom_dirs {
        if dir.is_dir() && !roots.iter().any(|r| path_eq(r, dir)) {
            roots.push(dir.clone());
        }
    }
    let default_root = env.app_data.join(".minecraft");
    if default_root.is_dir() && !roots.iter().any(|r| path_eq(r, &default_root)) {
        roots.push(default_root);
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for root in &roots {
        collect_options_files(root, 0, &mut files);
    }
    files.sort();
    files.dedup();

    let mut found: Vec<(ResolvedProfile, i64)> = Vec::new();
    for file in files {
        if let Some(profile) = profile_for_options_file(&file) {
            let ts = profile.file_mtime_ts.unwrap_or(i64::MIN);
            found.push((
                ResolvedProfile {
                    instance_label: instance_label(&file),
                    profile,
                },
                ts,
            ));
        }
    }
    found.sort_by(|(a, a_ts), (b, b_ts)| {
        b_ts.cmp(a_ts)
            .then_with(|| a.instance_label.cmp(&b.instance_label))
            .then_with(|| a.profile.config_paths.cmp(&b.profile.config_paths))
    });
    found.into_iter().map(|(resolved, _)| resolved).collect()
}

fn collect_options_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // 不跟随符号链接/联接点，避免目录环。
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_file() {
            if path
                .file_name()
                .map(|n| n.eq_ignore_ascii_case("options.txt"))
                .unwrap_or(false)
            {
                out.push(path);
            }
        } else if file_type.is_dir() && depth < MAX_SCAN_DEPTH {
            collect_options_files(&path, depth + 1, out);
        }
    }
}

fn profile_for_options_file(path: &Path) -> Option<GameProfile> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = file_mtime_ts(&meta);
    let config_paths = vec![path_string(path)];
    match read_text_capped(path, MAX_CONFIG_BYTES) {
        Ok(text) => {
            let parsed = parse_options_text(&text);
            let mut warnings = parsed.warnings;
            if parsed.bindings.is_empty() {
                let reason = "options.txt 中没有可解析的 key_ 绑定行".to_string();
                push_warning(
                    &mut warnings,
                    "Minecraft options.txt 中没有可解析的 key_ 绑定行，已使用默认预设",
                );
                Some(GameProfile {
                    game_id: GAME_ID.to_string(),
                    display_name: DISPLAY_NAME.to_string(),
                    genre: GENRE.to_string(),
                    source: ProfileSource::Unparsed { reason },
                    config_paths,
                    config_hash: sha256_hex(&[text.as_bytes()]),
                    file_mtime_ts: mtime,
                    bindings: default_bindings(),
                    warnings,
                })
            } else {
                Some(GameProfile {
                    game_id: GAME_ID.to_string(),
                    display_name: DISPLAY_NAME.to_string(),
                    genre: GENRE.to_string(),
                    source: ProfileSource::AutoParsed,
                    config_paths,
                    config_hash: sha256_hex(&[text.as_bytes()]),
                    file_mtime_ts: mtime,
                    bindings: parsed.bindings,
                    warnings,
                })
            }
        }
        Err(err) => {
            let reason = format!("读取 Minecraft options.txt 失败: {err}");
            Some(GameProfile {
                game_id: GAME_ID.to_string(),
                display_name: DISPLAY_NAME.to_string(),
                genre: GENRE.to_string(),
                source: ProfileSource::Unparsed {
                    reason: reason.clone(),
                },
                config_paths,
                config_hash: sha256_hex(&[]),
                file_mtime_ts: mtime,
                bindings: default_bindings(),
                warnings: vec![reason],
            })
        }
    }
}

/// 原版动作 → (中文标签, 分类, 默认键名)。
#[allow(clippy::type_complexity)]
const MC_ACTIONS: &[(&str, &str, ActionCategory, &str)] = &[
    (
        "key.attack",
        "攻击",
        ActionCategory::PrimaryFire,
        "key.mouse.left",
    ),
    (
        "key.use",
        "使用 / 放置",
        ActionCategory::Interact,
        "key.mouse.right",
    ),
    (
        "key.pickItem",
        "选取方块",
        ActionCategory::Other,
        "key.mouse.middle",
    ),
    (
        "key.forward",
        "前进",
        ActionCategory::MoveForward,
        "key.keyboard.w",
    ),
    (
        "key.back",
        "后退",
        ActionCategory::MoveBack,
        "key.keyboard.s",
    ),
    (
        "key.left",
        "左移",
        ActionCategory::MoveLeft,
        "key.keyboard.a",
    ),
    (
        "key.right",
        "右移",
        ActionCategory::MoveRight,
        "key.keyboard.d",
    ),
    (
        "key.jump",
        "跳跃",
        ActionCategory::Jump,
        "key.keyboard.space",
    ),
    (
        "key.sneak",
        "潜行",
        ActionCategory::Crouch,
        "key.keyboard.left.shift",
    ),
    (
        "key.sprint",
        "疾跑",
        ActionCategory::Sprint,
        "key.keyboard.left.control",
    ),
    (
        "key.inventory",
        "背包",
        ActionCategory::Inventory,
        "key.keyboard.e",
    ),
    (
        "key.drop",
        "丢弃物品",
        ActionCategory::Item,
        "key.keyboard.q",
    ),
    (
        "key.swapOffhand",
        "切换副手",
        ActionCategory::Item,
        "key.keyboard.f",
    ),
    (
        "key.hotbar.1",
        "快捷栏 1",
        ActionCategory::Item,
        "key.keyboard.1",
    ),
    (
        "key.hotbar.2",
        "快捷栏 2",
        ActionCategory::Item,
        "key.keyboard.2",
    ),
    (
        "key.hotbar.3",
        "快捷栏 3",
        ActionCategory::Item,
        "key.keyboard.3",
    ),
    (
        "key.hotbar.4",
        "快捷栏 4",
        ActionCategory::Item,
        "key.keyboard.4",
    ),
    (
        "key.hotbar.5",
        "快捷栏 5",
        ActionCategory::Item,
        "key.keyboard.5",
    ),
    (
        "key.hotbar.6",
        "快捷栏 6",
        ActionCategory::Item,
        "key.keyboard.6",
    ),
    (
        "key.hotbar.7",
        "快捷栏 7",
        ActionCategory::Item,
        "key.keyboard.7",
    ),
    (
        "key.hotbar.8",
        "快捷栏 8",
        ActionCategory::Item,
        "key.keyboard.8",
    ),
    (
        "key.hotbar.9",
        "快捷栏 9",
        ActionCategory::Item,
        "key.keyboard.9",
    ),
    ("key.chat", "聊天", ActionCategory::Comms, "key.keyboard.t"),
    (
        "key.command",
        "命令",
        ActionCategory::Comms,
        "key.keyboard.slash",
    ),
    (
        "key.socialInteractions",
        "社交互动",
        ActionCategory::Comms,
        "key.keyboard.p",
    ),
    (
        "key.socialInteractionsPlayerList",
        "玩家列表",
        ActionCategory::Comms,
        "key.keyboard.tab",
    ),
    (
        "key.togglePerspective",
        "切换视角",
        ActionCategory::Camera,
        "key.keyboard.f5",
    ),
    (
        "key.fullscreen",
        "全屏",
        ActionCategory::System,
        "key.keyboard.f11",
    ),
    (
        "key.screenshot",
        "截图",
        ActionCategory::System,
        "key.keyboard.f2",
    ),
    (
        "key.advancements",
        "进度",
        ActionCategory::Inventory,
        "key.keyboard.l",
    ),
    (
        "key.saveHotbarActivator",
        "保存快捷栏组合",
        ActionCategory::Other,
        "",
    ),
    (
        "key.loadHotbarActivator",
        "加载快捷栏组合",
        ActionCategory::Other,
        "",
    ),
    (
        "key.spectatorOutlines",
        "旁观者轮廓",
        ActionCategory::Other,
        "",
    ),
];

fn mc_lookup(
    action_raw: &str,
) -> Option<&'static (&'static str, &'static str, ActionCategory, &'static str)> {
    MC_ACTIONS
        .iter()
        .find(|(action, _, _, _)| action.eq_ignore_ascii_case(action_raw))
}

fn mc_default_token(action_raw: &str) -> Option<TokenId> {
    let (_, _, _, default_key) = mc_lookup(action_raw)?;
    if default_key.is_empty() {
        return None;
    }
    normalize_minecraft_key(default_key).token()
}

/// 动作名 → (标签, 分类)。原版用内置中文；未知的模组动作 humanize 后按关键词分类。
pub fn mc_action_meta(action_raw: &str) -> (String, ActionCategory) {
    if let Some((_, label, category, _)) = mc_lookup(action_raw) {
        return ((*label).to_string(), *category);
    }
    let lower = action_raw.trim().to_ascii_lowercase();
    let name = lower.strip_prefix("key.").unwrap_or(&lower);
    // 模组/扩展可能也注册 hotbar 类似键（key.hotbar.10 等）
    if let Some(rest) = name.strip_prefix("hotbar.")
        && let Ok(n) = rest.parse::<u8>()
        && n >= 1
    {
        return (format!("快捷栏 {n}"), ActionCategory::Item);
    }
    let label = humanize_identifier(name);
    let category = classify_by_keywords(name);
    (
        if label.is_empty() {
            action_raw.to_string()
        } else {
            label
        },
        category,
    )
}

fn classify_by_keywords(name: &str) -> ActionCategory {
    let has = |needle: &str| name.contains(needle);
    if has("ultimate") {
        ActionCategory::Ultimate
    } else if has("skill") || has("ability") || has("spell") {
        ActionCategory::Skill1
    } else if has("reload") {
        ActionCategory::Reload
    } else if has("attack") || has("fire") || has("shoot") {
        ActionCategory::PrimaryFire
    } else if has("jump") {
        ActionCategory::Jump
    } else if has("sneak") || has("crouch") {
        ActionCategory::Crouch
    } else if has("sprint") {
        ActionCategory::Sprint
    } else if has("forward") {
        ActionCategory::MoveForward
    } else if has("back") {
        ActionCategory::MoveBack
    } else if has("left") {
        ActionCategory::MoveLeft
    } else if has("right") {
        ActionCategory::MoveRight
    } else if has("inventory") || has("backpack") {
        ActionCategory::Inventory
    } else if has("chat") || has("voice") || has("microphone") {
        ActionCategory::Comms
    } else if has("camera") || has("perspective") || has("zoom") {
        ActionCategory::Camera
    } else if has("interact") {
        ActionCategory::Interact
    } else if has("item") || has("use") || has("consume") {
        ActionCategory::Item
    } else if has("menu") || has("config") || has("setting") || has("gui") {
        ActionCategory::System
    } else {
        ActionCategory::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn write_options(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn set_mtime(path: &Path, secs_since_epoch: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(secs_since_epoch);
        file.set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    const OPTIONS: &str = "\
version:3465
fov:0.0
lang:zh_cn
resourcePacks:[]
key_key.attack:key.mouse.left
key_key.use:key.mouse.right
key_key.forward:key.keyboard.w
key_key.back:key.keyboard.s
key_key.left:key.keyboard.a
key_key.right:key.keyboard.d
key_key.jump:key.keyboard.space
key_key.sneak:key.keyboard.left.shift
key_key.sprint:key.keyboard.left.control
key_key.inventory:key.keyboard.e
key_key.drop:key.keyboard.unknown
key_key.hotbar.1:key.keyboard.1
key_key.mymod.rocket:key.keyboard.r
key_key.mymod_boost:key.mouse.4
key_key.zoom_camera:key.keyboard.z
";

    #[test]
    fn vanilla_and_mod_keys_parse_with_labels_and_categories() {
        let parsed = parse_options_text(OPTIONS);
        assert_eq!(parsed.parsed_key_lines, 15);
        assert!(parsed.unknown_keys.is_empty());
        let find = |id: &str| {
            parsed
                .bindings
                .iter()
                .find(|b| b.action_id == id)
                .unwrap_or_else(|| panic!("缺少 {id}"))
        };

        assert_eq!(find("key.attack").tokens, vec![MOUSE_LEFT]);
        assert_eq!(find("key.attack").label, "攻击");
        assert_eq!(find("key.attack").category, ActionCategory::PrimaryFire);
        assert!(find("key.attack").is_default);
        assert_eq!(find("key.use").tokens, vec![MOUSE_RIGHT]);
        assert_eq!(find("key.forward").tokens, vec![KEY_W]);
        assert_eq!(find("key.forward").label, "前进");
        assert_eq!(find("key.forward").category, ActionCategory::MoveForward);
        assert_eq!(find("key.sneak").tokens, vec![KEY_LEFT_SHIFT]);
        assert_eq!(find("key.sprint").tokens, vec![KEY_LEFT_CTRL]);
        assert_eq!(find("key.hotbar.1").tokens, vec![KEY_1]);
        assert_eq!(find("key.hotbar.1").label, "快捷栏 1");
        // 显式未绑定：保留动作、tokens 为空、非默认
        let drop = find("key.drop");
        assert!(drop.tokens.is_empty());
        assert!(!drop.is_default);
        assert_eq!(drop.label, "丢弃物品");

        // 模组自定义动作全部保留
        let rocket = find("key.mymod.rocket");
        assert_eq!(rocket.tokens, vec![KEY_R]);
        assert_eq!(rocket.label, "mymod rocket");
        assert_eq!(rocket.category, ActionCategory::Other);
        assert!(!rocket.is_default);
        let boost = find("key.mymod_boost");
        assert_eq!(boost.tokens, vec![MOUSE_BUTTON_4]);
        assert_eq!(boost.label, "mymod boost");
        let zoom = find("key.zoom_camera");
        assert_eq!(zoom.tokens, vec![KEY_Z]);
        assert_eq!(zoom.label, "zoom camera");
        assert_eq!(zoom.category, ActionCategory::Camera);
        // 非 key_ 行不会成为绑定
        assert!(
            parsed
                .bindings
                .iter()
                .all(|b| b.action_id.starts_with("key."))
        );
        assert_eq!(parsed.bindings.len(), 15);
    }

    #[test]
    fn unknown_keys_are_skipped_with_warning_and_empty_text_falls_back() {
        let parsed = parse_options_text(
            "key_key.jump:key.keyboard.not_a_real_key\nkey_key.forward:key.keyboard.w\n",
        );
        assert_eq!(parsed.parsed_key_lines, 2);
        assert_eq!(
            parsed.unknown_keys,
            vec!["key.keyboard.not_a_real_key".to_string()]
        );
        assert!(parsed.bindings.iter().any(|b| b.action_id == "key.forward"));
        assert!(parsed.bindings.iter().all(|b| b.action_id != "key.jump"));
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.contains("无法识别的 Minecraft 按键"))
        );

        let empty = parse_options_text("fov:0.0\n");
        assert_eq!(empty.parsed_key_lines, 0);
        assert!(empty.bindings.is_empty());

        let defaults = default_bindings();
        assert!(defaults.len() >= 25);
        assert!(
            defaults
                .iter()
                .any(|b| b.action_id == "key.forward" && b.tokens == vec![KEY_W])
        );
        assert!(defaults.iter().all(|b| b.is_default));
    }

    #[test]
    fn instance_label_handles_versions_instances_and_default() {
        assert_eq!(
            instance_label(Path::new(r"D:\mc\.minecraft\versions\BO\options.txt")),
            "BO"
        );
        assert_eq!(
            instance_label(Path::new(r"D:\mc\instances\MyPack\.minecraft\options.txt")),
            "MyPack"
        );
        assert_eq!(
            instance_label(Path::new(
                r"C:\Users\someone\AppData\Roaming\.minecraft\options.txt"
            )),
            "default"
        );
        assert_eq!(
            instance_label(Path::new(r"D:\custom\my-instance\options.txt")),
            "my-instance"
        );
    }

    #[test]
    fn scan_candidates_sorts_by_mtime_desc_across_layouts() {
        let base = std::env::temp_dir().join(format!("hp_mc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("mcroot");
        let old = root.join("versions").join("PackOld").join("options.txt");
        let new = root.join("versions").join("PackNew").join("options.txt");
        let inst = root
            .join("instances")
            .join("InstA")
            .join(".minecraft")
            .join("options.txt");
        write_options(&old, "key_key.forward:key.keyboard.w\n");
        write_options(
            &new,
            "key_key.forward:key.keyboard.w\nkey_key.jump:key.keyboard.j\n",
        );
        write_options(&inst, "key_key.forward:key.keyboard.up\n");
        set_mtime(&old, 1_700_000_000);
        set_mtime(&new, 1_700_000_300);
        set_mtime(&inst, 1_700_000_100);

        let env = ScanEnv::custom(
            base.join("user"),
            base.join("appdata_empty"),
            base.join("local"),
        );
        let candidates = scan_candidates(&env, std::slice::from_ref(&root));
        assert_eq!(candidates.len(), 3);
        assert_eq!(
            candidates
                .iter()
                .map(|c| c.instance_label.as_str())
                .collect::<Vec<_>>(),
            vec!["PackNew", "InstA", "PackOld"]
        );
        assert!(candidates.iter().all(|c| c.profile.game_id == "minecraft"));
        assert!(candidates.iter().all(|c| c.profile.genre == "sandbox"));
        assert!(
            candidates
                .iter()
                .all(|c| c.profile.display_name == "Minecraft")
        );
        assert_eq!(candidates[0].profile.file_mtime_ts, Some(1_700_000_300));
        assert_eq!(candidates[0].profile.source, ProfileSource::AutoParsed);
        assert_eq!(candidates[0].profile.config_paths, vec![path_string(&new)]);
        assert_eq!(candidates[0].profile.config_hash.len(), 64);
        assert!(candidates[0].profile.warnings.is_empty());
        let find_new = |id: &str| {
            candidates[0]
                .profile
                .bindings
                .iter()
                .find(|b| b.action_id == id)
                .cloned()
        };
        assert_eq!(find_new("key.jump").unwrap().tokens, vec![KEY_J]);
        assert_eq!(find_new("key.forward").unwrap().tokens, vec![KEY_W]);
        // 第二个候选是 instances 布局
        assert_eq!(candidates[1].profile.config_paths, vec![path_string(&inst)]);
        assert_eq!(
            candidates[1]
                .profile
                .bindings
                .iter()
                .find(|b| b.action_id == "key.forward")
                .unwrap()
                .tokens,
            vec![KEY_UP]
        );

        // resolve 默认选最新；指定 instance_label 时选对应项
        let resolved = crate::scanner::resolve_for_app_detailed_in_env(
            &env,
            "javaw.exe",
            r"D:\mc\javaw.exe",
            std::slice::from_ref(&root),
            None,
        )
        .unwrap();
        assert_eq!(resolved.instance_label, "PackNew");
        let resolved_pick = crate::scanner::resolve_for_app_detailed_in_env(
            &env,
            "javaw.exe",
            r"D:\mc\javaw.exe",
            std::slice::from_ref(&root),
            Some("PackOld"),
        )
        .unwrap();
        assert_eq!(resolved_pick.instance_label, "PackOld");
        assert_eq!(resolved_pick.profile.file_mtime_ts, Some(1_700_000_000));

        // 没有 options.txt 时 java/javaw 与未知 exe 都返回 None
        let empty_env = ScanEnv::custom(
            base.join("user2"),
            base.join("empty_appdata"),
            base.join("local2"),
        );
        assert!(crate::scanner::resolve_for_app_in_env(&empty_env, "javaw.exe", "", &[]).is_none());
        assert!(
            crate::scanner::resolve_for_app_in_env(&empty_env, "notepad.exe", "", &[]).is_none()
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn modifier_suffixes_are_parsed_into_modifiers_not_unknown_keys() {
        // 合成 fixture：Minecraft 1.21+ 的 `主键:SHIFT` / `:CONTROL` / `:ALT` 后缀。
        let text = "\
key_key.forward:key.keyboard.w
key_key.tab_mod:key.keyboard.tab:SHIFT
key_key.ctrl_mod:key.keyboard.x:CONTROL
key_key.alt_mod:key.keyboard.f:ALT
key_key.combo_mod:key.keyboard.z:SHIFT:CONTROL
key_key.ignored_mod:key.keyboard.q:NONE
key_key.bad_mod:key.keyboard.r:HYPER
key_key.unbound_mod:key.keyboard.unknown:SHIFT
";
        let parsed = parse_options_text(text);
        assert_eq!(parsed.parsed_key_lines, 8);
        // 后缀行不再被当成未知按键
        assert!(parsed.unknown_keys.is_empty(), "{:?}", parsed.unknown_keys);
        let find = |id: &str| {
            parsed
                .bindings
                .iter()
                .find(|b| b.action_id == id)
                .unwrap_or_else(|| panic!("缺少 {id}"))
        };
        // 无后缀的普通行仍正常解析且为默认
        let forward = find("key.forward");
        assert_eq!(forward.tokens, vec![KEY_W]);
        assert!(forward.modifiers.is_empty());
        assert!(forward.is_default);

        // :SHIFT → 左 Shift 修饰键，主键仍是 Tab
        let shift = find("key.tab_mod");
        assert_eq!(shift.tokens, vec![KEY_TAB]);
        assert_eq!(shift.modifiers, vec![KEY_LEFT_SHIFT]);
        assert!(!shift.is_default);
        assert_eq!(shift.label, "tab mod");
        // :CONTROL → 左 Ctrl
        let ctrl = find("key.ctrl_mod");
        assert_eq!(ctrl.tokens, vec![KEY_X]);
        assert_eq!(ctrl.modifiers, vec![KEY_LEFT_CTRL]);
        assert!(!ctrl.is_default);
        // :ALT → 左 Alt
        let alt = find("key.alt_mod");
        assert_eq!(alt.tokens, vec![KEY_F]);
        assert_eq!(alt.modifiers, vec![KEY_LEFT_ALT]);
        // 多个后缀：按出现顺序去重保留
        let combo = find("key.combo_mod");
        assert_eq!(combo.tokens, vec![KEY_Z]);
        assert_eq!(combo.modifiers, vec![KEY_LEFT_SHIFT, KEY_LEFT_CTRL]);
        // NONE 忽略
        let none_mod = find("key.ignored_mod");
        assert_eq!(none_mod.tokens, vec![KEY_Q]);
        assert!(none_mod.modifiers.is_empty());
        // 不认识的修饰键：忽略并给出 warning，主键仍保留
        let bad = find("key.bad_mod");
        assert_eq!(bad.tokens, vec![KEY_R]);
        assert!(bad.modifiers.is_empty());
        assert!(
            parsed
                .warnings
                .iter()
                .any(|w| w.contains("无法识别的 Minecraft 修饰键") && w.contains("HYPER"))
        );
        // 未绑定键 + 修饰键 → 显式未绑定，不保留修饰键
        let unbound = find("key.unbound_mod");
        assert!(unbound.tokens.is_empty());
        assert!(unbound.modifiers.is_empty());
        assert!(!unbound.is_default);
        // 修饰键（默认没有）不应被误标为默认
        assert!(
            parsed
                .bindings
                .iter()
                .filter(|b| !b.modifiers.is_empty())
                .all(|b| !b.is_default)
        );
        // 辅助函数
        assert_eq!(mc_modifier_token("shift"), Some(KEY_LEFT_SHIFT));
        assert_eq!(mc_modifier_token("Control"), Some(KEY_LEFT_CTRL));
        assert_eq!(mc_modifier_token("ALT"), Some(KEY_LEFT_ALT));
        assert_eq!(mc_modifier_token("HYPER"), None);
    }

    #[test]
    fn options_with_no_key_lines_yields_unparsed_fallback_profile() {
        let base = std::env::temp_dir().join(format!("hp_mc_empty_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("root");
        let path = root.join("versions").join("Pack").join("options.txt");
        write_options(&path, "fov:0.0\nlang:zh_cn\n");
        let env = ScanEnv::custom(
            base.join("user"),
            base.join("appdata_none"),
            base.join("local"),
        );
        let candidates = scan_candidates(&env, std::slice::from_ref(&root));
        assert_eq!(candidates.len(), 1);
        let profile = &candidates[0].profile;
        assert!(matches!(profile.source, ProfileSource::Unparsed { .. }));
        assert!(
            profile
                .warnings
                .iter()
                .any(|w| w.contains("已使用默认预设"))
        );
        assert!(
            profile
                .bindings
                .iter()
                .any(|b| b.action_id == "key.forward" && b.tokens == vec![KEY_W])
        );
        let _ = fs::remove_dir_all(&base);
    }
}
