//! # handpulse-game-profile
//!
//! HandPulse Phase 2：游戏键位配置解析（纯只读、离线）。
//!
//! - **只读本地配置文件**：不读写游戏进程内存、不读命令行/进程、不注入/挂钩、不写游戏文件、不联网。
//! - **不保存账号标识**：LoL 只读取 `Input.ini` 相关节（忽略 `Game.cfg` 中的 `LastKnownUser` 等）；
//!   CS2 的 `userdata/<SteamID>/...` 与 Valorant `Saved/Config/<账号目录>/...` 在返回的
//!   `config_paths` / 错误信息中脱敏为 `<redacted>`；`GameProfile` 不含任何账号字段。
//! - **降级不失败**：配置文件缺失/为空/损坏时返回内置默认预设 + 可读 `warnings`，不 panic。
//!
//! ## 主要入口
//!
//! - 扫描/匹配（使用真实环境）：[`scanner::resolve_for_app`]、[`scanner::resolve_for_app_detailed`]、
//!   [`scanner::list_profile_candidates`]、[`scanner::scan_installed_games`]。
//! - 可测试环境版本：[`scanner::resolve_for_app_in_env`] 等（接受 [`scanner::ScanEnv`]，
//!   可用 [`scanner::ScanEnv::custom`] 指向临时根目录）。
//! - 通用 WASD 预设：[`preset_profile`]、[`wasd_bindings`]。
//! - 默认值与覆盖合并：[`merge_bindings`]。
//! - 键名归一化：[`normalize_key`] 及各引擎 helper。
//! - 各游戏纯文本解析函数在 [`parsers`] 子模块中（如 `parsers::lol::parse_lol_texts`、
//!   `parsers::cs2::parse_cs2_texts`、`parsers::valorant::build_valorant_bindings`、
//!   `parsers::apex::parse_apex_texts`、`parsers::minecraft::parse_options_text`）。
//!
//! `GameProfile` 的字段与主程序/前端约定一致（serde camelCase）：
//! `game_id, display_name, genre, source, config_paths, config_hash, file_mtime_ts, bindings, warnings`。

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod key_normalizer;
pub mod model;
pub mod parsers;
pub mod scanner;
mod util;

pub use key_normalizer::{
    KeyResolution, normalize_key, normalize_lol_key, normalize_minecraft_key, normalize_source_key,
    normalize_unreal_key,
};
pub use model::{
    ActionBinding, ActionCategory, GameProfile, ProfileSource, TokenId, is_valid_token, token_label,
};
pub use parsers::merge_bindings;
pub use parsers::preset::{preset_profile, wasd_bindings};
pub use scanner::{
    GAME_MATCH_TABLE, GameMatch, ResolvedProfile, ScanEnv, list_profile_candidates,
    list_profile_candidates_in_env, match_game, resolve_for_app, resolve_for_app_detailed,
    resolve_for_app_detailed_in_env, resolve_for_app_in_env, scan_installed_games,
    scan_installed_games_in_env,
};
