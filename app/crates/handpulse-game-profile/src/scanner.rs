//! 游戏匹配表与档案发现入口。
//!
//! 顶层函数（[`resolve_for_app`]、[`resolve_for_app_detailed`]、[`list_profile_candidates`]、
//! [`scan_installed_games`]）使用真实操作系统环境（`%USERPROFILE%` / `%APPDATA%` /
//! `%LOCALAPPDATA%` / 常见 Steam、Riot、WeGame 路径）。
//!
//! 为了可测试性，同逻辑的 `*_in_env` 版本接受显式 [`ScanEnv`]，测试可把 `user_profile` /
//! `app_data` / `local_app_data` 指向临时目录（见 [`ScanEnv::custom`]）而不触碰真实机器上的配置。
//!
//! 约束：只读、不联网、不启动进程、不读取账号标识文件（CS2/Valorant 的账号目录在
//! `config_paths` 中脱敏为 `<redacted>`）；未知/非游戏 exe 返回 `None`。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::GameProfile;
use crate::parsers::{apex, cs2, lol, minecraft, preset, valorant};

/// 一条游戏匹配声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameMatch {
    pub game_id: &'static str,
    pub display_name: &'static str,
    pub genre: &'static str,
    /// 可执行文件名（大小写不敏感，仅文件名部分）。
    pub exe_names: &'static [&'static str],
    /// 路径关键词（用于安装/配置发现时的补充判断）。
    pub path_keywords: &'static [&'static str],
    /// Steam AppID（非 Steam 游戏为 None）。
    pub steam_appid: Option<u32>,
}

/// 声明式游戏匹配表。
pub const GAME_MATCH_TABLE: &[GameMatch] = &[
    GameMatch {
        game_id: apex::GAME_ID,
        display_name: apex::DISPLAY_NAME,
        genre: apex::GENRE,
        exe_names: &["r5apex.exe", "r5apex_dx12.exe"],
        path_keywords: &["apex legends", "r5apex", "respawn"],
        steam_appid: Some(1_172_470),
    },
    GameMatch {
        game_id: lol::GAME_ID,
        display_name: lol::DISPLAY_NAME,
        genre: lol::GENRE,
        exe_names: &["league of legends.exe"],
        path_keywords: &["league of legends", "英雄联盟", "wegameapps"],
        steam_appid: None,
    },
    GameMatch {
        game_id: minecraft::GAME_ID,
        display_name: minecraft::DISPLAY_NAME,
        genre: minecraft::GENRE,
        exe_names: &["javaw.exe", "java.exe"],
        path_keywords: &[".minecraft", "minecraft", "versions", "instances"],
        steam_appid: None,
    },
    GameMatch {
        game_id: cs2::GAME_ID,
        display_name: cs2::DISPLAY_NAME,
        genre: cs2::GENRE,
        exe_names: &["cs2.exe"],
        path_keywords: &["counter-strike", "cs2", "steamapps"],
        steam_appid: Some(730),
    },
    GameMatch {
        game_id: valorant::GAME_ID,
        display_name: valorant::DISPLAY_NAME,
        genre: valorant::GENRE,
        exe_names: &["valorant-win64-shipping.exe"],
        path_keywords: &["valorant", "riot games"],
        steam_appid: None,
    },
];

/// 带实例标签的档案（MC 有多个 options.txt 实例；其余游戏 `instance_label` 为 ""）。
/// serde camelCase（`instanceLabel` / `profile`），便于主程序直接序列化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedProfile {
    pub instance_label: String,
    pub profile: GameProfile,
}

/// 可注入的扫描环境（顶层函数用 [`ScanEnv::from_os`]，测试用 [`ScanEnv::custom`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanEnv {
    pub user_profile: PathBuf,
    pub app_data: PathBuf,
    pub local_app_data: PathBuf,
    /// Steam 根目录候选（其下包含 `steamapps`）。
    pub steam_roots: Vec<PathBuf>,
    /// 额外 "Saved Games" 根目录（OneDrive 重定向等）。
    pub extra_saved_games: Vec<PathBuf>,
    /// 额外 LoL Config 目录候选（常见安装位置）。
    pub extra_lol_config_dirs: Vec<PathBuf>,
    /// 额外游戏安装目录候选（Riot / WeGame / EA 等；用于 scan_installed_games）。
    pub extra_game_dirs: Vec<PathBuf>,
}

impl ScanEnv {
    /// 读取当前真实环境（环境变量 + 常见安装路径候选）。
    pub fn from_os() -> Self {
        let env_path = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
        };
        let user_profile = env_path("USERPROFILE")
            .or_else(|| env_path("HOME"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\Default"));
        let app_data =
            env_path("APPDATA").unwrap_or_else(|| user_profile.join("AppData").join("Roaming"));
        let local_app_data =
            env_path("LOCALAPPDATA").unwrap_or_else(|| user_profile.join("AppData").join("Local"));

        let mut extra_saved_games = vec![user_profile.join("Saved Games")];
        if let Some(onedrive) = env_path("OneDrive") {
            let p = onedrive.join("Saved Games");
            if !extra_saved_games.contains(&p) {
                extra_saved_games.push(p);
            }
        }
        let p = user_profile.join("OneDrive").join("Saved Games");
        if !extra_saved_games.contains(&p) {
            extra_saved_games.push(p);
        }

        let mut steam_roots: Vec<PathBuf> = Vec::new();
        for pf in [
            env_path("ProgramFiles(x86)"),
            env_path("ProgramFiles"),
            env_path("ProgramW6432"),
        ]
        .into_iter()
        .flatten()
        {
            let p = pf.join("Steam");
            if !steam_roots.contains(&p) {
                steam_roots.push(p);
            }
        }
        let p = local_app_data.join("Steam");
        if !steam_roots.contains(&p) {
            steam_roots.push(p);
        }
        for drive in ['C', 'D', 'E', 'F', 'G', 'H'] {
            for base in [
                format!("{drive}:\\Steam"),
                format!("{drive}:\\SteamLibrary"),
                format!("{drive}:\\Program Files (x86)\\Steam"),
                format!("{drive}:\\Program Files\\Steam"),
            ] {
                let p = PathBuf::from(base);
                if !steam_roots.contains(&p) {
                    steam_roots.push(p);
                }
            }
        }

        let mut extra_lol_config_dirs: Vec<PathBuf> = Vec::new();
        for drive in ['C', 'D', 'E', 'F'] {
            for base in [
                format!("{drive}:\\Riot Games\\League of Legends\\Game\\Config"),
                format!("{drive}:\\Riot Games\\League of Legends\\Config"),
                format!("{drive}:\\Program Files\\Riot Games\\League of Legends\\Game\\Config"),
                format!("{drive}:\\WeGameApps\\英雄联盟\\Game\\Config"),
                format!("{drive}:\\WeGameApps\\League of Legends\\Game\\Config"),
            ] {
                extra_lol_config_dirs.push(PathBuf::from(base));
            }
        }

        let mut extra_game_dirs: Vec<PathBuf> = Vec::new();
        for drive in ['C', 'D', 'E', 'F'] {
            for base in [
                format!("{drive}:\\Riot Games\\League of Legends"),
                format!("{drive}:\\Riot Games\\Valorant"),
                format!("{drive}:\\WeGameApps\\英雄联盟"),
                format!("{drive}:\\Program Files\\Riot Games\\League of Legends"),
                format!("{drive}:\\Program Files\\Riot Games\\Valorant"),
                format!("{drive}:\\Program Files\\EA Games\\Apex Legends"),
                format!("{drive}:\\Program Files (x86)\\EA Games\\Apex Legends"),
            ] {
                extra_game_dirs.push(PathBuf::from(base));
            }
        }

        Self {
            user_profile,
            app_data,
            local_app_data,
            steam_roots,
            extra_saved_games,
            extra_lol_config_dirs,
            extra_game_dirs,
        }
    }

    /// 测试/嵌入用：显式指定三个根目录（其余候选为空）。可继续用 `with_*` 补充。
    pub fn custom(
        user_profile: impl Into<PathBuf>,
        app_data: impl Into<PathBuf>,
        local_app_data: impl Into<PathBuf>,
    ) -> Self {
        Self {
            user_profile: user_profile.into(),
            app_data: app_data.into(),
            local_app_data: local_app_data.into(),
            steam_roots: Vec::new(),
            extra_saved_games: Vec::new(),
            extra_lol_config_dirs: Vec::new(),
            extra_game_dirs: Vec::new(),
        }
    }

    pub fn with_steam_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.steam_roots = roots;
        self
    }

    pub fn with_extra_saved_games(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_saved_games = dirs;
        self
    }

    pub fn with_extra_lol_config_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_lol_config_dirs = dirs;
        self
    }

    pub fn with_extra_game_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_game_dirs = dirs;
        self
    }
}

impl Default for ScanEnv {
    fn default() -> Self {
        Self::from_os()
    }
}

/// 按可执行文件名查匹配表（大小写不敏感；传入完整路径时取文件名部分）。
pub fn match_game(exe_name: &str) -> Option<&'static GameMatch> {
    let trimmed = exe_name.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let file_name = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    GAME_MATCH_TABLE.iter().find(|game| {
        game.exe_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&file_name))
    })
}

/// 解析当前前台应用的键位档案（未知/非游戏 exe 返回 None）。
pub fn resolve_for_app(
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Option<GameProfile> {
    resolve_for_app_detailed(exe_name, exe_path, custom_dirs, None).map(|resolved| resolved.profile)
}

/// 解析当前前台应用的键位档案，并带上实例标签（MC 可选 `instance_label` 指定实例）。
pub fn resolve_for_app_detailed(
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
    instance_label: Option<&str>,
) -> Option<ResolvedProfile> {
    let env = ScanEnv::from_os();
    resolve_for_app_detailed_in_env(&env, exe_name, exe_path, custom_dirs, instance_label)
}

/// 列出某应用可供选择的档案实例（MC 返回所有 options.txt 实例，按 mtime 从新到旧）。
pub fn list_profile_candidates(
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Vec<ResolvedProfile> {
    let env = ScanEnv::from_os();
    list_profile_candidates_in_env(&env, exe_name, exe_path, custom_dirs)
}

/// 扫描已安装游戏并返回所有可解析档案（未知/未安装/无配置的游戏不会出现）。
pub fn scan_installed_games(custom_dirs: &[PathBuf]) -> Vec<ResolvedProfile> {
    let env = ScanEnv::from_os();
    scan_installed_games_in_env(&env, custom_dirs)
}

// ---------------------------------------------------------------------------
// 可测试的显式环境版本
// ---------------------------------------------------------------------------

/// [`resolve_for_app`] 的显式环境版本。
pub fn resolve_for_app_in_env(
    env: &ScanEnv,
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Option<GameProfile> {
    resolve_for_app_detailed_in_env(env, exe_name, exe_path, custom_dirs, None).map(|r| r.profile)
}

/// [`resolve_for_app_detailed`] 的显式环境版本。
///
/// MC：`instance_label` 命中时选对应实例，未命中或为 None 时选 mtime 最新的实例；
/// 仅当 `custom_dirs` 非空或存在 options.txt 时才匹配 `javaw.exe`/`java.exe`，
/// 自定义目录已配置但无 options.txt 时返回带 warning 的 MC 预设。
pub fn resolve_for_app_detailed_in_env(
    env: &ScanEnv,
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
    instance_label: Option<&str>,
) -> Option<ResolvedProfile> {
    let game = match_game(exe_name).or_else(|| {
        let from_path = Path::new(exe_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        match_game(from_path)
    })?;

    let wrap = |profile: GameProfile| {
        Some(ResolvedProfile {
            instance_label: String::new(),
            profile,
        })
    };

    match game.game_id {
        "minecraft" => {
            let candidates = minecraft::scan_candidates(env, custom_dirs);
            if candidates.is_empty() {
                if custom_dirs.is_empty() {
                    return None;
                }
                return wrap(minecraft_preset_profile());
            }
            let requested = instance_label.map(str::trim).filter(|s| !s.is_empty());
            requested
                .and_then(|label| {
                    candidates
                        .iter()
                        .find(|c| c.instance_label.eq_ignore_ascii_case(label))
                })
                .cloned()
                .or_else(|| candidates.first().cloned())
        }
        "apex_legends" => apex::discover(env, exe_path).and_then(wrap),
        "league_of_legends" => lol::discover(env, exe_path, custom_dirs).and_then(wrap),
        "cs2" => cs2::discover(env, exe_path, custom_dirs).and_then(wrap),
        "valorant" => valorant::discover(env, exe_path, custom_dirs).and_then(wrap),
        _ => None,
    }
}

/// [`list_profile_candidates`] 的显式环境版本。
pub fn list_profile_candidates_in_env(
    env: &ScanEnv,
    exe_name: &str,
    exe_path: &str,
    custom_dirs: &[PathBuf],
) -> Vec<ResolvedProfile> {
    let matched = match_game(exe_name).or_else(|| {
        let from_path = Path::new(exe_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        match_game(from_path)
    });
    let Some(game) = matched else {
        return Vec::new();
    };
    if game.game_id == "minecraft" {
        let mut candidates = minecraft::scan_candidates(env, custom_dirs);
        if candidates.is_empty() && !custom_dirs.is_empty() {
            candidates.push(ResolvedProfile {
                instance_label: String::new(),
                profile: minecraft_preset_profile(),
            });
        }
        return candidates;
    }
    resolve_for_app_detailed_in_env(env, exe_name, exe_path, custom_dirs, None)
        .into_iter()
        .collect()
}

/// [`scan_installed_games`] 的显式环境版本。
pub fn scan_installed_games_in_env(env: &ScanEnv, custom_dirs: &[PathBuf]) -> Vec<ResolvedProfile> {
    let mut out: Vec<ResolvedProfile> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let push =
        |resolved: ResolvedProfile, out: &mut Vec<ResolvedProfile>, seen: &mut Vec<String>| {
            let key = format!(
                "{}|{}|{}",
                resolved.profile.game_id,
                resolved.instance_label,
                resolved.profile.config_paths.join("|")
            );
            if !seen.contains(&key) {
                seen.push(key);
                out.push(resolved);
            }
        };

    // Minecraft：直接列出所有 options.txt 实例（没有则视为未安装）。
    for candidate in minecraft::scan_candidates(env, custom_dirs) {
        push(candidate, &mut out, &mut seen);
    }

    for game in GAME_MATCH_TABLE {
        if game.game_id == "minecraft" {
            continue;
        }
        let exes = find_game_exes(env, custom_dirs, game);
        let mut handled = false;
        for exe in exes.iter().take(4) {
            let exe_string = exe.to_string_lossy().into_owned();
            if let Some(resolved) = resolve_for_app_detailed_in_env(
                env,
                game.exe_names.first().copied().unwrap_or(""),
                &exe_string,
                custom_dirs,
                None,
            ) {
                // 只收录真正发现了配置文件的（避免把仅有预设的未知安装写入）。
                if !resolved.profile.config_paths.is_empty() {
                    push(resolved, &mut out, &mut seen);
                    handled = true;
                }
            }
        }
        if !handled {
            // 没找到 exe 时，尝试仅凭配置目录发现（例如只存在 userdata 里的 CS2 键位）。
            if let Some(resolved) = resolve_for_app_detailed_in_env(
                env,
                game.exe_names.first().copied().unwrap_or(""),
                "",
                custom_dirs,
                None,
            ) && !resolved.profile.config_paths.is_empty()
            {
                push(resolved, &mut out, &mut seen);
            }
        }
    }

    out.sort_by(|a, b| {
        a.profile
            .game_id
            .cmp(&b.profile.game_id)
            .then_with(|| a.instance_label.cmp(&b.instance_label))
            .then_with(|| a.profile.config_paths.cmp(&b.profile.config_paths))
    });
    out
}

fn minecraft_preset_profile() -> GameProfile {
    preset::preset_with_baseline(
        minecraft::GAME_ID,
        minecraft::DISPLAY_NAME,
        minecraft::GENRE,
        minecraft::default_bindings(),
        vec!["已配置 Minecraft 扫描目录，但未找到任何 options.txt，已使用默认预设".to_string()],
    )
}

fn find_game_exes(env: &ScanEnv, custom_dirs: &[PathBuf], game: &GameMatch) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    let push = |p: PathBuf, found: &mut Vec<PathBuf>| {
        if p.is_file() {
            let key = p.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
            if !found
                .iter()
                .any(|x| x.to_string_lossy().replace('/', "\\").to_ascii_lowercase() == key)
            {
                found.push(p);
            }
        }
    };

    let check_layout = |dir: &Path, found: &mut Vec<PathBuf>| {
        for exe_name in game.exe_names {
            for candidate in [
                dir.join(exe_name),
                dir.join("Game").join(exe_name),
                dir.join("game").join("bin").join("win64").join(exe_name),
                dir.join("bin").join("win64").join(exe_name),
                dir.join("live").join(exe_name),
            ] {
                push(candidate, found);
            }
        }
    };

    // 常见安装目录 + 自定义目录的固定布局
    for dir in custom_dirs.iter().chain(env.extra_game_dirs.iter()) {
        check_layout(dir, &mut found);
    }

    // Steam 库
    let libraries = cs2::steam_library_roots(env, "", custom_dirs);
    for library in &libraries {
        let common = library.join("steamapps").join("common");
        for game_dir in [
            "Apex Legends",
            "Counter-Strike Global Offensive",
            "Counter-Strike 2",
        ] {
            check_layout(&common.join(game_dir), &mut found);
        }
        // 通过 appmanifest 定位 Apex / CS2 安装目录
        for appid in [1_172_470u32, 730u32] {
            let acf = library
                .join("steamapps")
                .join(format!("appmanifest_{appid}.acf"));
            if let Ok(text) = std::fs::read_to_string(&acf)
                && let Some(dir) = acf_installdir(&text)
            {
                check_layout(&common.join(dir), &mut found);
            }
        }
    }

    // 自定义目录下浅层查找（最多 2 层子目录），覆盖用户把根目录指向 "D:\Games" 的情况。
    for dir in custom_dirs {
        collect_known_exes(dir, 0, 2, game, &mut found, &push);
    }

    found
}

fn acf_installdir(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let idx = lower.find("\"installdir\"")?;
    let rest = &text[idx + "\"installdir\"".len()..];
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn collect_known_exes(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    game: &GameMatch,
    out: &mut Vec<PathBuf>,
    push: &dyn Fn(PathBuf, &mut Vec<PathBuf>),
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(256) {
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
                .map(|n| n.to_string_lossy())
                .map(|n| game.exe_names.iter().any(|e| e.eq_ignore_ascii_case(&n)))
                .unwrap_or(false)
            {
                push(path, out);
            }
        } else if ft.is_dir() && depth < max_depth {
            collect_known_exes(&path, depth + 1, max_depth, game, out, push);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KEY_E, KEY_J, KEY_Q, KEY_R, KEY_W, ProfileSource};
    use std::fs;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn temp_env(tag: &str) -> (PathBuf, ScanEnv) {
        let base = std::env::temp_dir().join(format!("hp_scan_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let env = ScanEnv::custom(base.join("user"), base.join("appdata"), base.join("local"));
        (base, env)
    }

    #[test]
    fn match_table_covers_required_executables() {
        let table: Vec<(&str, &str, &str)> = GAME_MATCH_TABLE
            .iter()
            .map(|g| (g.game_id, g.display_name, g.genre))
            .collect();
        assert_eq!(
            table,
            vec![
                ("apex_legends", "Apex Legends", "fps"),
                ("league_of_legends", "英雄联盟", "moba"),
                ("minecraft", "Minecraft", "sandbox"),
                ("cs2", "Counter-Strike 2", "fps"),
                ("valorant", "Valorant", "fps"),
            ]
        );
        for (exe, game_id) in [
            ("r5apex.exe", "apex_legends"),
            ("r5apex_dx12.exe", "apex_legends"),
            ("R5APEX.EXE", "apex_legends"),
            ("League of Legends.exe", "league_of_legends"),
            ("javaw.exe", "minecraft"),
            ("java.exe", "minecraft"),
            ("cs2.exe", "cs2"),
            ("VALORANT-Win64-Shipping.exe", "valorant"),
        ] {
            assert_eq!(match_game(exe).map(|g| g.game_id), Some(game_id), "{exe}");
        }
        assert_eq!(
            match_game("C:\\Games\\Apex Legends\\r5apex.exe")
                .unwrap()
                .game_id,
            "apex_legends"
        );
        assert_eq!(match_game("notepad.exe"), None);
        assert_eq!(match_game("explorer.exe"), None);
        assert_eq!(match_game(""), None);
        let cs2_row = GAME_MATCH_TABLE
            .iter()
            .find(|g| g.game_id == "cs2")
            .unwrap();
        assert_eq!(cs2_row.steam_appid, Some(730));
        assert!(cs2_row.path_keywords.contains(&"steamapps"));
        let apex_row = GAME_MATCH_TABLE
            .iter()
            .find(|g| g.game_id == "apex_legends")
            .unwrap();
        assert_eq!(apex_row.steam_appid, Some(1_172_470));
    }

    #[test]
    fn unknown_and_non_game_exes_return_none() {
        let (base, env) = temp_env("unknown");
        assert!(
            resolve_for_app_in_env(&env, "notepad.exe", r"C:\Windows\notepad.exe", &[]).is_none()
        );
        assert!(
            resolve_for_app_in_env(&env, "explorer.exe", r"C:\Windows\explorer.exe", &[]).is_none()
        );
        // javaw/java 没有 options.txt 且未配置 custom_dirs → None
        assert!(resolve_for_app_in_env(&env, "javaw.exe", r"C:\Java\bin\javaw.exe", &[]).is_none());
        assert!(list_profile_candidates_in_env(&env, "notepad.exe", "", &[]).is_empty());
        // 配置了 custom_dirs 时 javaw.exe 至少返回 MC 预设（带 warning），不返回 None
        let dirs = vec![base.join("custom_mc_empty")];
        fs::create_dir_all(&dirs[0]).unwrap();
        let preset_profile = resolve_for_app_in_env(&env, "javaw.exe", "", &dirs).unwrap();
        assert_eq!(preset_profile.game_id, "minecraft");
        assert_eq!(preset_profile.source, ProfileSource::Preset);
        assert!(
            preset_profile
                .warnings
                .iter()
                .any(|w| w.contains("options.txt"))
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn apex_resolve_uses_injected_user_profile_and_exe_dir_autoexec() {
        let (base, env) = temp_env("apex");
        let settings = env
            .user_profile
            .join("Saved Games")
            .join("Respawn")
            .join("Apex")
            .join("local")
            .join("settings.cfg");
        write(
            &settings,
            "bind_US_standard \"w\" \"+forward\" 0\nbind_US_standard \"MOUSE1\" \"+attack\" 0\n",
        );
        let game_dir = base.join("Apex Legends");
        write(&game_dir.join("r5apex.exe"), "synthetic");
        let autoexec = game_dir.join("cfg").join("autoexec.cfg");
        write(&autoexec, "bind_US_standard \"j\" \"+jump\" 0\n");

        let resolved = resolve_for_app_detailed_in_env(
            &env,
            "r5apex.exe",
            &game_dir.join("r5apex.exe").to_string_lossy(),
            &[],
            None,
        )
        .unwrap();
        assert_eq!(resolved.instance_label, "");
        let profile = resolved.profile;
        assert_eq!(profile.game_id, "apex_legends");
        assert_eq!(profile.display_name, "Apex Legends");
        assert_eq!(profile.genre, "fps");
        assert_eq!(profile.source, ProfileSource::AutoParsed);
        assert_eq!(profile.config_paths.len(), 2);
        assert!(
            profile
                .config_paths
                .iter()
                .any(|p| p.ends_with("settings.cfg"))
        );
        assert!(
            profile
                .config_paths
                .iter()
                .any(|p| p.ends_with("autoexec.cfg"))
        );
        assert_eq!(profile.config_hash.len(), 64);
        assert!(profile.file_mtime_ts.is_some());
        assert!(
            profile
                .warnings
                .iter()
                .any(|w| w == "检测到 autoexec.cfg 外部覆盖")
        );
        let find = |id: &str| profile.bindings.iter().find(|b| b.action_id == id).unwrap();
        assert_eq!(find("+forward").tokens, vec![KEY_W]);
        assert_eq!(find("+jump").tokens, vec![KEY_J]);
        assert!(!find("+jump").is_default, "autoexec 绑定来自覆盖层");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn lol_resolve_walks_up_from_exe_and_merges_both_source_files() {
        let (base, env) = temp_env("lol");
        let game_dir = base
            .join("Riot Games")
            .join("League of Legends")
            .join("Game");
        let exe = game_dir.join("League of Legends.exe");
        write(&exe, "synthetic");
        let config_dir = game_dir.join("Config");
        write(
            &config_dir.join("PersistedSettings.json"),
            r#"{
  "files": [
    {"name": "Input.ini", "sections": [
      {"name": "GameEvents", "settings": [
        {"name": "evtCastSpell1", "value": "[q]"},
        {"name": "evtCastSpell2", "value": "[w]"}
      ]},
      {"name": "Quickbinds", "settings": [
        {"name": "evtCastSpell1smart", "value": "1"},
        {"name": "evtCastSpell2smart", "value": "1"}
      ]}
    ]}
  ]
}"#,
        );
        write(
            &config_dir.join("input.ini"),
            "[GameEvents]\nevtCastSpell3=[e]\nevtCastSpell4=[r]\n[Quickbinds]\nevtCastSpell3smart=1\nevtCastSpell4smart=1\n",
        );

        let profile =
            resolve_for_app_in_env(&env, "League of Legends.exe", &exe.to_string_lossy(), &[])
                .unwrap();
        assert_eq!(profile.game_id, "league_of_legends");
        assert_eq!(profile.display_name, "英雄联盟");
        assert_eq!(profile.genre, "moba");
        assert_eq!(profile.source, ProfileSource::AutoParsed);
        assert_eq!(profile.config_paths.len(), 2);
        assert!(
            profile
                .warnings
                .iter()
                .any(|w| w == "本地文件为服务端同步镜像，进出对局后更新")
        );
        let find = |id: &str| profile.bindings.iter().find(|b| b.action_id == id).unwrap();
        // 仅 JSON 有的技能 1/2 与仅 input.ini 有的技能 3/4 都在（严格合并两个来源）
        assert_eq!(find("evtCastSpell1").tokens, vec![KEY_Q]);
        assert_eq!(find("evtCastSpell2").tokens, vec![KEY_W]);
        assert_eq!(find("evtCastSpell3").tokens, vec![KEY_E]);
        assert_eq!(find("evtCastSpell4").tokens, vec![KEY_R]);
        assert_eq!(
            find("evtCastSpell4").category,
            crate::model::ActionCategory::Ultimate
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn scan_installed_games_lists_only_games_with_real_configs() {
        let (base, env) = temp_env("scan");
        // Minecraft options.txt（app_data/.minecraft/versions/<pack>/options.txt）
        let mc_dir = env.app_data.join(".minecraft");
        write(
            &mc_dir.join("versions").join("PackA").join("options.txt"),
            "key_key.forward:key.keyboard.w\nkey_key.jump:key.keyboard.space\n",
        );
        // Apex settings.cfg
        write(
            &env.user_profile
                .join("Saved Games")
                .join("Respawn")
                .join("Apex")
                .join("local")
                .join("settings.cfg"),
            "bind_US_standard \"w\" \"+forward\" 0\n",
        );
        // Valorant backup keybinds
        write(
            &env.local_app_data
                .join("VALORANT")
                .join("Saved")
                .join("Config")
                .join("synthetic-account-folder")
                .join("WindowsClient")
                .join("BackupKeybinds.json"),
            r#"{"actionMappings":[{"name":"Jump","bindIndex":0,"key":"Space"}]}"#,
        );

        let results = scan_installed_games_in_env(&env, &[]);
        let ids: Vec<&str> = results.iter().map(|r| r.profile.game_id.as_str()).collect();
        assert!(ids.contains(&"minecraft"), "{ids:?}");
        assert!(ids.contains(&"apex_legends"), "{ids:?}");
        assert!(ids.contains(&"valorant"), "{ids:?}");
        assert!(!ids.contains(&"cs2"));
        assert!(!ids.contains(&"league_of_legends"));
        assert_eq!(ids.len(), 3, "不应包含预设占位：{ids:?}");
        for resolved in &results {
            assert!(!resolved.profile.config_paths.is_empty());
            if resolved.profile.game_id == "minecraft" {
                assert_eq!(resolved.instance_label, "PackA");
            } else {
                assert_eq!(resolved.instance_label, "");
            }
            assert_ne!(resolved.profile.source, ProfileSource::Preset);
        }
        // 序列化后不包含 Valorant 的合成账号目录名
        let json = serde_json::to_string(&results).unwrap();
        assert!(!json.contains("synthetic-account-folder"));
        assert!(json.contains("<redacted>"));

        // MC 多实例排序（mtime 从新到旧）
        let mc_second = mc_dir.join("versions").join("PackB").join("options.txt");
        write(&mc_second, "key_key.forward:key.keyboard.up\n");
        let file = fs::OpenOptions::new().write(true).open(&mc_second).unwrap();
        file.set_times(fs::FileTimes::new().set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_900_000_000),
        ))
        .unwrap();
        let candidates = list_profile_candidates_in_env(&env, "javaw.exe", "", &[]);
        assert_eq!(&candidates[0].instance_label, "PackB");
        assert!(candidates.iter().any(|c| c.instance_label == "PackA"));
        let _ = fs::remove_dir_all(&base);
    }
}
