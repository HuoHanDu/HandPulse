# Phase 2：游戏键位配置解析与语义视图

## 边界

- 解析引擎是独立 crate `handpulse-game-profile`，只被非提权主进程 `src-tauri` 依赖；
  `handpulse-capture-helper` 不依赖它。
- 只读本地配置文件，不读取进程内存/命令行，不注入、不 Hook、不写回游戏文件，不发起网络请求。
- 不读取/持久化账号字段：LoL 只读 `Input.ini` 相关节；CS2 的 `userdata/<账号>/` 与 Valorant 的
  `Saved/Config/<账号目录>/` 在路径和错误信息中脱敏为 `<redacted>`；落库前主进程还会把
  `%USERPROFILE%` 前缀替换为用户目录占位符并再次脱敏。

## 解析器

| game_id | 配置来源 | 说明 |
|---|---|---|
| `apex_legends` | `Saved Games\Respawn\Apex\local\settings.cfg`，可选安装目录 `cfg\autoexec.cfg` | 解析 `bind_US_standard` / `bind_held_US_standard`；空文件/缺失降级预设并 warning |
| `league_of_legends` | `Game\Config\PersistedSettings.json` + 同目录 `input.ini` | 合并 `GameEvents`/`HUDEvents`/`Quickbinds`；`evtCast*` + `evtSmartCast*` 按 Quickbinds 位与互补未绑定规则折叠；固定提示服务端同步镜像 |
| `minecraft` | 自定义扫描根 + 默认 `%APPDATA%\.minecraft`，深度 ≤4 的 `options.txt` | 解析全部原版与 Mod `key_*`，支持 GFW 修饰键后缀；多实例按 mtime 排序 |
| `cs2` | Steam 库 `game\csgo\cfg\user_keys_default.vcfg` + 最新 `slot0` | VDF 解析、稀疏覆写、`<unbound>` 解绑、多命令绑定 |
| `valorant` | 最新 `BackupKeybinds.json` | `actionMappings` 稀疏覆写，`characterName` 作为 scope |
| `preset` | 无配置/未识别游戏 | 基础 WASD 模板，可手动覆写 |

统一键码：键盘 0..=103（与 `qwerty-104.json` 一致）、鼠标 104..=108、滚轮 109..=110、
手柄 128..=144。`merge_bindings` 支持按 `action_id` 覆写与显式解绑（空 `tokens` 仍保留该动作条目）。

## 数据与联动

- SQLite schema v4：`game_profile_snapshot` 保存版本化快照（唯一键 `app_key + config_hash + source_type + instance_label`）；
  `app_registry` 增加 `game_id` / `active_profile_id`；`app_session` 增加 `profile_id`。
  v3→v4 迁移幂等，`ALTER TABLE` 前检查列是否存在。
- `meta.game_scan_dirs` 保存用户自定义扫描目录 JSON 数组。
- Writer 收到 `AppsDiscovered` 后把应用交给低优先级后台线程处理，不阻塞桶写入；
  解析结果 hash 改变时写入新快照并切换 active profile；已自动解析的配置每 60 秒复查；
  手动覆写快照不会被自动解析覆盖（需显式点「重新读取」）。
- helper 在每次 `ClientHello` 握手后补发当前全部应用元信息快照，保证重连后完整路径不丢。

## Tauri 命令

- `get_app_game_profile(appKey)`
- `refresh_app_game_profile(appKey)`
- `select_game_profile_instance(appKey, instanceLabel)`
- `save_manual_keybinds(appKey, displayName, genre, bindings)`
- `get_game_scan_dirs()`
- `set_game_scan_dirs(dirs)`

## 前端

- 设置页「游戏键位配置」可增删扫描目录（例如 `D:\mc`）。
- `AppsPage` 顶部增加游戏键位配置条：来源徽章、同步/文件时间、warnings、MC 实例切换、
  重新读取与手动编辑；手动编辑弹窗保存为 `manual_override`，不写游戏文件。
- 左侧栏新增独立「游戏」分区（`list_game_profiles`），列出已保存配置或已发现应用匹配到的
  游戏，并显示类型与来源徽章；点击直接进入该游戏详情。
- 键盘卡支持「物理键帽 / 游戏动作」切换；动作模式在键帽上叠加动作短标签，
  tooltip 包含完整动作名、原始 action_id、按压次数与该键平均按住时长。
- `GameSemanticDiagnostics` 在有效配置存在时展示：
  - 冷键：`skill1..3` / `ultimate` / `item` / `interact` / `reload` 全局绑定中次数为 0 或占比 <0.5%；
  - 疑似误触：未绑定动作且非 Win/Alt/Tab/Esc/Enter/Backspace 的高频键 Top 5；
  - 完整键位语义排名（可滚动）：包含 WASD/移动等全部已绑定动作，按键盘按压次数降序，
    显示键位、动作、分类、次数、占比、平均按住时长；鼠标/手柄动作无单键键盘次数时显示 —。
- 鼠标屏幕热力图：每个窗口客户区格子新增按鼠标键拆分的 `click_button_grid`
  （左键/右键/中键/侧键1/侧键2），悬停或点击格子时在右侧显示该格五键分项；
  旧历史只有总点击数，新分项从升级后新点击开始累计。实时帧同步携带该字段（协议 v6）。

## 验证

- `cargo test --workspace`：全工作区通过。
- `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --check`：通过。
- `npm run build`、`npm run test:frontend`：通过。
- 本机真实配置探测：Apex、LoL（Q/W/E/R 合并正确）、Minecraft 多整合包（含 Mod / 修饰键组合）、CS2 可解析；
  本机未安装 Valorant，Valorant 仅由合成 fixture 测试覆盖。
- 仍需人工在真实游戏切换、改键后验证 UI 端到端行为；不将自动测试等同于真机验收。
