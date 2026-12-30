# 采集组件（helper）安全审计与加固记录

> 对应 [docs/07 §11 安全要求](07-capture-helper-refactor-plan.md) 与 Phase 6。
> 最后更新：2026-12-09（0.9.29 采集权限模式，分支 `feature/capture-privilege-mode`）。

## 1. 结论

- helper 仍是**采集进程**：full 模式下由计划任务以 `HighestAvailable` 启动，是管理员进程
  （Raw Input / 低级钩子要突破 UIPI），不能宣称“零风险”；standard 模式下由主程序普通
  `CreateProcess` 启动，是普通权限进程，只能采集同/低完整性窗口。
- 0.9.29 起 helper 清单改为 **asInvoker**：管理员权限只来自启动方式（计划任务），
  不再写死在 exe 清单里；UAC 只出现在「首次选择完整采集 / 注册或修改最高权限任务 /
  用户主动提升」三类显式动作。
- 已落实：管道 ACL、客户端路径校验、计划任务 ACL、无网络/无数据库依赖、固定 IPC 命令集、
  日志不含输入内容、安装目录 perMachine、卸载清理任务、旧任务清理、配置损坏时不提权。
- 未落实：Authenticode 代码签名（需要证书）、客户端签名校验、标准用户支持。

## 2. 攻击面与现状

| 攻击面 | 现状 | 说明 |
|---|---|---|
| 管道 ACL | ✅ | `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user SID})` + `PIPE_REJECT_REMOTE_CLIENTS`；不使用 `OW`（幂等 owner 问题） |
| 同用户进程连管道 | ✅ | release helper 握手前校验客户端镜像路径必须等于同目录 `handpulse.exe`；debug 构建跳过（测试/工具需要） |
| 客户端路径伪造 | ⚠️ 部分 | 路径比较 + `PROCESS_QUERY_LIMITED_INFORMATION` 读取；未做 Authenticode，无法防同目录替换（安装目录 perMachine，普通用户不可写） |
| 计划任务被普通进程篡改 | ✅ | 任务文件 ACL：SYSTEM / Administrators 完全控制，当前用户只读（实测 `schtasks /Query`、`/Run` 仍可用，`/Delete` 被拒绝） |
| 任务指向任意程序 | ✅ | 任务由 helper 自己注册，`<Command>` 固定为 helper 自身路径，`--helper` 固定参数 |
| 任意命令执行 | ✅ | IPC 只有固定枚举消息，没有“执行程序/传路径”命令 |
| IPC 触发提权/建任务 | ✅ | 0.9.29 新增的 `--register-capture-task` / `--configure-autostart` / `--remove-autostart` 只是 helper 的**命令行**模式，IPC 命令集未新增任何提权/建任务入口 |
| 静默提权 | ✅ | 启动期只有「用户已显式选择 full + 手动启动 + 任务缺失」才允许一次 UAC；登录自启、配置缺失/损坏、standard 模式都不会提权（`capture_mode::LaunchPolicy` 去抖 + `uac_attempted`） |
| 配置被篡改 | ✅ | `capture-prefs.json` 损坏/字段非法/超大/schema 变化一律回落到 standard，不默认 full |
| helper 联网 | ✅ | 依赖树中无 HTTP/TLS 运行时（见 §3）；不加载 WebView |
| helper 写数据库/用户文件 | ✅ | 不依赖 SQLite；只写自身诊断日志（`%LOCALAPPDATA%\HandPulse\logs`） |
| 日志泄露输入内容 | ✅ | 日志只有启动参数、endpoint、PID/SID、连接/退出原因；不记录按键、窗口标题、路径列表 |
| 高权限注入面 | ⚠️ | helper 依赖 `windows` crate 调用 Win32；代码面已收敛到采集与 IPC，无动态加载/反射 |

## 3. 依赖审计（`cargo tree -p handpulse-capture-helper --depth 1`）

```text
handpulse-capture-helper
├── chrono            # 日志时间戳
├── crossbeam-channel # 线程间事件/出站队列
├── handpulse-capture-core
├── handpulse-capture-ipc
├── handpulse-capture-protocol
├── thiserror
└── windows            # Win32 API
```

检查项：`reqwest` / `tokio` / `hyper` / `rusqlite` / `sqlx` / `tauri` / `wry` / `ureq` /
`rustls` 在整棵依赖树中数量为 **0**。

## 4. helper 执行的外部命令白名单

helper 会以 `CREATE_NO_WINDOW` 调用以下系统命令（固定参数，不接受 IPC 输入）：

| 命令 | 用途 | 触发时机 |
|---|---|---|
| `schtasks.exe` | 注册/查询/运行/删除 `HandPulse-Capture` 任务；清理旧任务 | `--register-capture-task` / `--configure-autostart` / `--remove-autostart` / 启动时清理 |
| `whoami.exe` | 读取当前用户名/SID（写任务 XML、收紧 ACL、日志） | 配置任务 / 启动日志 |
| `icacls.exe` | 收紧任务文件 ACL | 配置任务 / 每次 helper 启动（幂等） |

主程序侧还会调用 `schtasks.exe`（Query/Run）与 `explorer.exe`（打开数据目录）。

## 5. 验证命令

```powershell
# 1) 管道客户端校验（release helper 日志应出现 client verification 相关记录）
Get-Content "$env:LOCALAPPDATA\HandPulse\logs\capture-helper.log" -Tail 30

# 2) 任务 ACL（应为：Administrators:(F) / SYSTEM:(F) / 当前用户:(R)）
icacls "$env:SystemRoot\System32\Tasks\HandPulse-Capture"

# 3) 任务不可被普通权限删除（预期 Access is denied）
schtasks /Delete /TN HandPulse-Capture /F

# 4) 普通权限仍可查询/触发（预期成功）
schtasks /Query /TN HandPulse-Capture
schtasks /Run /TN HandPulse-Capture

# 5) 依赖审计
cd app
cargo tree -p handpulse-capture-helper | Select-String "reqwest|tokio|hyper|rusqlite|sqlx|tauri|wry"
```

## 8. 0.9.30 鼠标轨迹（可选功能）的安全边界

- **默认关闭**：只有用户在设置页显式开启「记录鼠标轨迹」后，helper 才按 8ms/4px
  抽稀采样光标屏幕坐标；关闭后不再取点并清空缓冲；
- **数据内容**：`(ts, x, y)`（时间 + 虚拟桌面光标坐标），属新的敏感数据类别；
  不记录窗口标题、输入内容、按键序列；
- **helper 仍不写文件/数据库**：轨迹块通过既有命名管道（`Trace` 消息）交给主程序，
  由主程序写入本地 SQLite（`trace_chunk` 表，zstd + delta-varint v2；历史 postcard 仍可读）；
- **本地与生命周期**：不联网、不进入分享卡/导出；随 `retentionDays` 清理；
  「清空全部数据」一并删除；log 不记录坐标；
- **协议**：0.9.30 升 `PROTOCOL_VERSION=3`（新增 `Trace` / `SetTraceEnabled`）；
  0.9.33 因 `LiveFrame` 追加 `trace` 字段升到 `4`；Phase 1 新增 `AppsDiscovered` 与
  `LiveAppUsage` 字段升到 `5` 并改管道前缀为 `handpulse-capture-v3-`；Phase 2 追加
  `LiveAppUsage.click_button_grid` 升到 `6` 并改管道前缀为 `handpulse-capture-v4-`，
  主程序与 helper 必须同版本；
- **限制**：全屏独占游戏锁光标时只能记录相对设备轨迹（POC 不落盘）；多显示器/DPI
  变化后回放按当前布局绘制，历史轨迹可能偏移。

## 9. 剩余风险

1. **未签名**：exe 和安装包没有 Authenticode，SmartScreen 会提示；同目录替换理论上可行
   （但安装目录 perMachine，普通用户不可写）。
2. **同用户提权进程**：同一用户的管理员进程可以连接管道并冒充主程序路径（路径校验只能
   防普通进程）。要彻底解决需要客户端签名校验（依赖证书）。
3. **标准用户**：无法把 helper 提升到管理员，产品上要求使用管理员账户（见 docs/08 §17.6）。
4. **多用户同机**：任务名固定，最后开启自启的用户生效。
5. **杀软误报（0.9.29 实测）**：Kaspersky 21.22 的 PDM/行为防护会提示
   `app\target\debug\deps\handpulse_capture_helper*.exe`（`cargo test` 生成的测试 harness）。
   该文件不进入发布包，属于开发机误报；开发机可对 `app\target` 做**窄排除**（绝不排除安装目录）。
   发布侧仍是阻塞项：主程序 / helper / NSIS 安装包需要 Authenticode 签名，并向 Kaspersky
   OpenTip 等渠道提交误报样本；发布说明需提示可能被行为防护误报。
6. **轨迹数据敏感（0.9.30）**：位置+时间可推断操作区域，必须保持默认关闭、本地存储、
   清晰文案与单独清除入口；分享卡与导出不得包含轨迹。

## 7. 0.9.29 双权限模式的安全结论

| 项 | 结论 |
|---|---|
| helper 清单 | asInvoker（debug/release 一致）。管理员权限只来自计划任务 `HighestAvailable` |
| 普通采集（standard） | 主程序 `CreateProcess` 启动，helper 为普通权限；无法读取管理员窗口输入（UIPI），UI 明确提示 |
| 完整采集（full） | 只通过计划任务启动；主程序只用 `schtasks /Run`，不直接 `runas` 启动 helper |
| UAC 边界 | ① 首次选择完整采集；② 注册/修改最高权限任务（按需↔登录形态）；③ 用户主动「提升采集权限」/「启动采集组件」。登录自启、配置缺失/损坏、standard 模式均不提权 |
| 自动 UAC 去抖 | `LaunchPolicy::uac_attempted`：自动最多请求一次；取消后必须用户主动点按钮才重试，避免循环弹窗 |
| 配置篡改 | 非法/超大/schema 变化的 `capture-prefs.json` → standard，不默认 full |
| 任务残留 | 从 full 切到 standard 不会强制删除/改造任务（改任务需 UAC）；若登录任务仍在，登录后拉起的
管理员 helper 按规范被复用（UI 显示完整采集）。可在设置关闭「开机自启」时由 helper 一次 UAC
把任务改回按需形态 |
| IPC | 未新增任何提权/建任务/执行程序命令；三个任务 CLI 只可从命令行触发 |

验证命令：

```powershell
# 1) release helper 清单应为 asInvoker
$exe = "app\target\release\handpulse-capture-helper.exe"
[Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe)) -match 'requireAdministrator'  # 期望 False
[Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe)) -match 'asInvoker'             # 期望 True

# 2) 任务形态（存在时）
schtasks /Query /TN "HandPulse-Capture" /XML | Select-String "LogonTrigger|HighestAvailable"

# 3) 采集偏好（内容应为 full/standard + consentSchema:1）
Get-Content "$env:APPDATA\com.handpulse.desktop\capture-prefs.json"

# 4) 普通模式下前台管理员窗口应触发 UI 提示（uipiSuspected=true）
```
