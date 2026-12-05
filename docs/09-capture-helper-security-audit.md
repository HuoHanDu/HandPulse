# 采集组件（helper）安全审计与加固记录

> 对应 [docs/07 §11 安全要求](07-capture-helper-refactor-plan.md) 与 Phase 6。
> 最后更新：2026-12-05（分支 `feature/capture-helper`）。

## 1. 结论

- helper 仍是**高权限进程**（Raw Input / 低级钩子要突破 UIPI），不能宣称“零风险”；
  本方案的目标是缩小高权限代码面、去掉“整个 UI 静默提权”的风险。
- 已落实：管道 ACL、客户端路径校验、计划任务 ACL、无网络/无数据库依赖、固定 IPC 命令集、
  日志不含输入内容、安装目录 perMachine、卸载清理任务、旧任务清理。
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
| `schtasks.exe` | 注册/查询/运行/删除 `HandPulse-Capture` 任务；清理旧任务 | `--configure-autostart` / `--remove-autostart` / 启动时清理 |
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

## 6. 剩余风险

1. **未签名**：exe 和安装包没有 Authenticode，SmartScreen 会提示；同目录替换理论上可行
   （但安装目录 perMachine，普通用户不可写）。
2. **同用户提权进程**：同一用户的管理员进程可以连接管道并冒充主程序路径（路径校验只能
   防普通进程）。要彻底解决需要客户端签名校验（依赖证书）。
3. **标准用户**：无法把 helper 提升到管理员，产品上要求使用管理员账户（见 docs/08 §17.6）。
4. **多用户同机**：任务名固定，最后开启自启的用户生效。
