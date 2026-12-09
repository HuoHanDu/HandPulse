# 采集权限模式（普通 / 完整）与首次采集选择

- 状态：0.9.29 实现完成，等待真机 UAC 回归后发布
- 基线：`v0.9.28`
- 分支：`feature/capture-privilege-mode`
- 目标版本：`0.9.29`
- 关联：[docs/07 拆分方案](07-capture-helper-refactor-plan.md)、[docs/08 管道协议](08-capture-pipe-protocol.md)、[docs/09 安全审计](09-capture-helper-security-audit.md)

---

## 1. 目标

把「采集组件是否以管理员权限运行」从「安装/开机自启的固定行为」改为**用户可选的采集模式**，
并与「开机自启」彻底解耦：

| 概念 | 含义 | 存储位置 |
|---|---|---|
| `captureMode` | 采集组件权限模式：`full`（管理员）/ `standard`（普通） | `%APPDATA%\com.handpulse.desktop\capture-prefs.json` |
| `autostart` | 登录 Windows 后是否自动启动 | `HKCU\...\Run` 的 `HandPulse` 值 + 计划任务的 `LogonTrigger` |

硬性规则：

- 两者互不隐式修改：打开/关闭开机自启不改变 `captureMode`，切换采集模式不改变 `autostart`；
- 普通小版本升级不重复询问；只有「没有配置 / 配置损坏 / `consentSchema` 变化」才重新询问；
- 配置损坏时**默认普通采集，不偷偷提权**；
- 交互式 UAC 只允许出现在：首次选择完整采集、注册/修改最高权限任务、用户主动点「提升采集权限」。

## 2. 权限模型

```text
HandPulse.exe（asInvoker，始终普通权限）
  ├─ UI / SQLite / 更新 / 托盘 / 分享卡
  ├─ CaptureClient（命名管道客户端）
  └─ 采集启动决策：
       standard → 直接 CreateProcess 启动 helper（普通权限，无 UAC）
       full     → 通过计划任务 HandPulse-Capture（HighestAvailable）启动 helper，无 UAC

handpulse-capture-helper.exe（asInvoker 清单）
  ├─ 普通启动          → 普通权限采集（只能读取同/低完整性进程的输入）
  ├─ 计划任务启动      → 管理员采集（可采集管理员窗口、全屏游戏）
  ├─ Raw Input / 钩子 / 前台识别 / aggregator / gamepad / 管道 server
  └─ Hello 继续上报 elevated 布尔值（协议版本不变）
```

- helper 的 manifest 从 `requireAdministrator` 改为 `asInvoker`；是否提权由**启动方式**决定；
- 计划任务 `HandPulse-Capture` 的 `RunLevel` 仍为 `HighestAvailable`；
- 协议版本保持 `v2`，`HelperHello.elevated` 字段语义不变（由进程令牌实时计算）。

## 3. 配置文件

### 3.1 位置与格式

`%APPDATA%\com.handpulse.desktop\capture-prefs.json`（与 `data.db` 同目录，
Tauri `app_data_dir()`；权限继承用户配置目录，仅当前用户可写）。

```json
{
  "captureMode": "full",
  "consentSchema": 1
}
```

### 3.2 读取与校验（加固）

| 情况 | 处理 |
|---|---|
| 文件不存在 | `needsConsent = true`，本次按 `standard` 启动（无 UAC），弹一次选择窗口 |
| JSON 解析失败 / 字段类型错误 / 未知 `captureMode` | 视为损坏：`corrupt = true`，`needsConsent = true`，本次按 `standard` 启动，**不得提权** |
| `consentSchema != 1` | `needsConsent = true`（协议/文案变更后重新征询）；本次先按普通采集启动，确认后再切换（不默认提权） |
| 文件大于 64 KiB | 视为损坏（拒绝读取，防止异常输入） |
| 未知字段 | 忽略（向前兼容） |

### 3.3 写入

- 先写同目录临时文件 `capture-prefs.json.tmp`，`sync_all` 后 `rename` 覆盖（原子替换，
  不允许出现半截 JSON）；
- 只写 `captureMode` / `consentSchema` 两个字段，UTF-8 无 BOM，末尾换行；
- 选择「稍后决定」时**不写文件**，只在本次进程内记为 `standard`；下次启动仍会询问。

## 4. 计划任务生命周期（按需任务 vs 登录任务）

同一个任务名 `HandPulse-Capture`，两种形态，`RunLevel` 恒为 `HighestAvailable`：

| 形态 | LogonTrigger | 用途 |
|---|---|---|
| 按需任务 | 无 | 完整采集但未开自启：主程序启动时 `/Run` 触发，不弹 UAC |
| 登录任务 | 有（当前用户 SID） | 完整采集 + 开机自启：登录后静默启动管理员 helper |

- helper 新增 CLI：`--register-capture-task`（注册**按需任务**并立即触发一次）；
  `--configure-autostart`（注册**登录任务**并触发）；`--remove-autostart`（删除任务）。
  三个模式都由 helper 自己执行，因此需要一次 UAC；主程序始终 asInvoker；
- 主程序侧只做 `schtasks /Query | /Run`（普通权限可用的最小操作）；
- 任务文件 ACL 与安全加固保持不变（SYSTEM/Administrators 完全控制、当前用户只读）。

### 4.1 自启开关语义

- `autostart = HKCU Run 项是否存在`（主程序登录启动）；
- 开启自启：
  - 写 HKCU Run；
  - 若当前模式是 `full`：任务不存在或没有 `LogonTrigger` → 一次 UAC 重新注册为登录任务；
  - 若当前模式是 `standard`：不注册任何最高权限任务；
- 关闭自启：
  - 删 HKCU Run；
  - 若任务带 `LogonTrigger` → 一次 UAC 重新注册为按需任务（保留按需能力，去掉登录触发）；
- `get_autostart_status` 只反映 HKCU Run，不再要求任务存在。

## 5. 启动流程（主程序）

```text
启动
 ├─ 读 capture-prefs.json
 ├─ 无配置 / 损坏 → 立即用普通权限启动 helper（保证有数据），前端弹选择窗口
 ├─ standard     → 普通权限启动 helper（不注册任务、不弹 UAC）
 ├─ full + 任务存在 → schtasks /Run → 连接（不弹 UAC）
 ├─ full + 任务不存在 → 一次 UAC：helper --register-capture-task → 再 /Run → 连接
 └─ 已连接（含管理员 helper 已在运行）→ 直接复用
```

- 选择「完整采集」时若用户取消 UAC：写回 `standard`，提示「已取消管理员授权，保持普通采集」；
- 启动时如果 `captureMode = standard` 但已有登录任务拉起的管理员 helper，直接复用，UI 显示「完整采集」；
  用户**显式**切换回普通采集时，会停掉管理员 helper 并降级为普通权限；
- 「正在启动」= 已发起任务/进程启动且尚未连接，超时（约 8 秒）后回到「采集未连接」。

### 5.1 模式切换

```text
standard → full：
  请求普通 helper Shutdown → 等管道关闭（不允许同时两个 helper）→ 任务/UAC 启动管理员 helper → 重连
full → standard：
  请求管理员 helper Shutdown → 等管道关闭 → 普通权限启动 helper → 重连
  任务残留不影响普通模式（不会主动触发）；下次登录若被旧 LogonTrigger 拉起，
  主程序按「已运行的管理员 helper」复用
```

- 单实例：helper 启动时持有 `Local\HandPulse-Capture-Helper-<session>` 命名互斥量，
  两种权限的 helper 共用，保证任何时刻最多一个采集进程；
- 管道名、ACL、客户端路径校验、重连/去重逻辑不变。

## 6. 状态模型与 UI

`get_capture_mode_status` 返回（camelCase）：

```ts
interface CaptureModeStatus {
  captureMode: 'full' | 'standard'; // 当前生效偏好（含本次“稍后决定”）
  effectiveMode: 'full' | 'standard';      // 实际：管理员 helper 已连接 = full
  helperConnected: boolean;
  helperElevated: boolean | null;
  taskRegistered: boolean;
  taskLogonEnabled: boolean;
  autostartEnabled: boolean;
  starting: boolean;
  needsConsent: boolean;
  corrupt: boolean;
  foregroundElevated: boolean;
  uipiSuspected: boolean;
  error: string | null;
}
```

顶部状态文案优先级：

1. 已暂停
2. 正在启动
3. 采集异常（有 error 且未连接）
4. 采集未连接
5. 完整采集（管理员）
6. 普通采集

「正在启动」的进入/退出规则（0.9.29 实测反馈后修正）：

- **进入**：应用启动、切换采集模式、用户点「启动/修复采集组件」时立即进入；
  helper 掉线/被切换（一次真实会话结束）也会重新进入；
- **保持**：启动动作执行期间（包括等待 UAC 弹窗的那几十秒）一直保持「正在启动」，
  不会因为超过阈值提前变成「未连接」；
- **退出**：连接成功 → 立即显示「完整采集 / 普通采集」；启动动作失败或成功后
  超过启动阈值（8 秒）仍未连上 → 落回「采集未连接 / 采集异常」；
- 提示条同样区分三态：`采集组件启动中`（无可操作按钮）→ 阈值后 `采集组件未连接`
  （带「启动采集组件」按钮）。

提示条：

- 未连接 → 「采集组件未连接」+「启动采集组件」（`ensure_capture`）+「开机自启设置」；
- 普通采集且前台是管理员窗口（`uipiSuspected`）→
  「当前为普通采集，管理员窗口无法接收输入」+「提升采集权限」（`elevate_capture`：
  有任务则触发任务，没有任务则一次 UAC 注册按需任务并启动）。

设置页「采集」组固定包含（不允许只藏在右侧检查器）：

1. 采集模式切换（普通 / 完整）；
2. 开机自启开关；
3. 启动/修复采集组件按钮。

首次选择窗口文案：

```text
[完整采集] 允许采集组件以管理员权限运行；可以采集管理员窗口和全屏游戏；需要一次 UAC 确认。
[普通采集] 不弹 UAC；只能采集普通窗口；管理员窗口中的输入无法记录。
[稍后决定] 本次使用普通采集，不保存为永久选择。
```

## 7. 安全约束（保持/新增）

- helper 不联网、不写数据库、不执行任意外部命令；新增的 `schtasks` 调用仍是固定参数、
  固定任务名、固定 helper 路径，且只能由 helper 自身命令行触发，**不能通过 IPC 触发**；
- 管道 ACL、客户端路径校验、任务 ACL 全部保留；协议命令集不新增提权/建任务类命令；
- UAC 仅用于：首次选择完整采集、注册/修改最高权限任务、用户主动点提升；
- 配置文件损坏/被篡改只能让程序**更少**提权，不能导致静默提权；
- 不读取输入内容、不读取窗口标题；不改变数据库 schema。

## 8. 测试计划

自动化（`cargo test --workspace`）：

- `capture_prefs`：缺失 / 合法 / 损坏 JSON / 类型错误 / 未知模式 / schema 变化 / 超大文件 /
  原子写入 / 往返；
- 任务 XML：按需任务无 `LogonTrigger`、登录任务有 `LogonTrigger`、恒有 `HighestAvailable`；
- 启动决策：纯函数表驱动（连接状态 × elevated × 任务存在 × logon × 模式 → 动作）；
- 自启开关与任务 logon 状态解析（`schtasks /Query /XML`，UTF-16 解码）；
- 既有 helper e2e / 管道 / 重连 / 心跳测试保持通过。

手动（需要真实桌面 + UAC，见 §9）：

1. 全新安装首次启动 → 弹选择窗口；
2. 选普通采集 → 不弹 UAC，普通窗口有数据；
3. 选完整采集 → 一次 UAC，管理员窗口（任务管理器）有数据；
4. 关闭再启动 → 不再弹；「稍后决定」→ 下次启动再弹；
5. 完整采集 + 不开自启 → 手动启动主程序不弹 UAC（走按需任务）；
6. 完整采集 + 自启 → 登录静默启动管理员 helper；
7. 普通 helper ↔ 管理员 helper 切换（不同时存在两个 helper）；
8. 结束 helper → 主程序按模式恢复/重连；
9. 配置损坏（写入非法 JSON）→ 不弹 UAC，按普通采集启动并重新询问；
10. 0.9.28 数据、24H、分享卡、开机自启回归。

## 9. 迁移与回滚

- 从 0.9.28 升级：没有 `capture-prefs.json` → 首次启动询问一次（符合规范）；
- 0.9.28 已注册的 `HandPulse-Capture` 任务带 `LogonTrigger`：选择普通采集时不会主动删除，
  下次登录若被拉起会按「管理员 helper 已运行」复用；可在设置里关闭开机自启，
  由 helper 一次 UAC 改回按需任务；
- 回滚点：`v0.9.28` tag；数据库 schema 未变，回滚可直接沿用数据目录。

## 10. 0.9.29 实施与验证记录

### 10.1 代码落点

| 位置 | 内容 |
|---|---|
| `crates/handpulse-capture-helper/build.rs` | 去掉 `requireAdministrator`，保留 `/MANIFEST:EMBED`（默认清单 = asInvoker） |
| `crates/handpulse-capture-helper/src/autostart.rs` | `task_xml(exe,user,with_logon)`；按需任务无 `LogonTrigger`；`register_task(with_logon)`；三个 CLI 参数常量 |
| `crates/handpulse-capture-helper/src/main.rs` | 新增 `--register-capture-task` 模式与 `--help` |
| `src-tauri/src/capture_prefs.rs` | `capture-prefs.json` 严格校验 + 原子写（17 个单测） |
| `src-tauri/src/capture_mode.rs` | `LaunchPolicy`（启动/恢复/UAC 去抖）、状态聚合、模式切换、纯函数决策与单测 |
| `src-tauri/src/capture/mod.rs` | `CaptureHandle` 持有偏好/会话模式/策略；`stop_helper`、UAC 取消写回 standard |
| `src-tauri/src/capture_client.rs` | 连接失败回调 `LaunchHook`，恢复动作交给策略（UAC 不阻塞 IPC） |
| `src-tauri/src/autostart.rs` | 任务 logon 状态查询（UTF-16LE XML）、普通启动 helper、UAC 注册/改形态、`ensure_task_logon` |
| `src-tauri/src/commands/capture_mode.rs` + `lib.rs` | 5 个 IPC 命令 + `data_dir` 传入 |
| `src-tauri/src/commands/window.rs` | 自启开关与采集模式解耦；修复入口不再整程序提权重启 |
| `app/src/**` | 首次选择弹窗、状态文案、普通采集 UIPI 提示与提升入口、设置页联动 |

### 10.2 自动化验证（2026-12-09，开发机）

| 检查 | 结果 |
|---|---|
| `cargo test --workspace` | **145 passed / 0 failed**（主程序 68、core 25、helper 15+6+8、ipc 4+6、protocol 13） |
| `cargo clippy --workspace --all-targets -- -D warnings` | clean，0 warning |
| `cargo fmt --all -- --check` | clean |
| `cd app && npm run build` | tsc 0 error，vite ✓ built |
| release helper 嵌入清单 | `requireAdministrator` 0 命中；`asInvoker` 1 命中 |
| 普通启动（当前非管理员令牌） | `--echo-test`：`helper v0.9.29 elevated=false`，156 帧 / 2 数据桶 / 1 ack，helper 退出码 0 |

### 10.3 待真机手动回归（需要管理员账户 + UAC，开发机未自动执行）

按 §8 手动清单 1–10 逐项执行；重点是：

- 首次启动弹窗；选普通/完整后的 UAC 行为与管理员窗口数据；
- 完整采集不开自启 → 手动启动不弹 UAC（按需任务）；完整采集 + 自启 → 登录静默启动；
- 普通 ↔ 完整切换时只有一个 helper；
- 空 `<Triggers />` 按需任务能被 `schtasks /Create` 接受（XML 本身已用解析器验证 well-formed）；
- 0.9.28 数据、24H、分享卡、开机自启回归。

### 10.4 已知风险

1. **未签名 + 行为防护误报**：Kaspersky 21.22 PDM 已提示开发产物
   `app\target\debug\deps\handpulse_capture_helper*.exe`（测试 harness，不进发布包）。
   发布前必须签名主程序/helper/安装包并提交误报，发布说明提示用户；不要用“加白安装目录”当方案。
2. **按需任务 XML 的 schtasks 接受度**：`<Triggers />` 空触发器已通过 XML 解析器与单元测试，
   但仍需一次真机 UAC 注册确认。
3. **full → standard**：用户显式切换时停掉管理员 helper 并启动普通 helper；启动时若管理员 helper
   已由登录任务拉起，则直接复用并显示「完整采集」，下次启动主程序才真正回到普通采集。
4. **标准用户**：无法提权 helper，只能使用普通采集（与 0.9.28 文档一致）。

### 10.5 追加修复：绝对坐标鼠标的移动统计

现象（真机回归发现）：0.9.29 装好后「鼠标使用」的移动距离/热力图恒为 0，但点击正常。
数据库分钟级证据：`clicks>0`、`grid cells>0`（光标位置可读），`move_px=0`、`mgrid=0`；
同一时段用 `SendInput` 注入的**相对**移动却被正常记录（3498px）——说明 Raw Input 正常，
是该设备的移动事件带 `MOUSE_MOVE_ABSOLUTE`（触摸板 / 远程桌面 / 数位板 / 虚拟桌面），
旧代码把它整包当作 `AbsoluteMove` 丢弃（0.9.28 及更早同样存在，不是 0.9.29 引入）。

修复：

- 绝对坐标（0..65535）按主屏/虚拟桌面范围映射成屏幕像素，与上一次绝对位置相减还原成
  `Move` 增量；移动距离与 50ms 移动热力采样恢复正常；
- 相对鼠标事件出现时清空绝对原点，避免「切回触摸板」把相对移动再算一遍；
- 单次位移超过 8192px 视为设备/显示器切换跳变，只更新原点、不计入移动；
- `AbsoluteMove` 仅保留给无法换算（屏幕范围非法）的兜底，`absolute_skipped` 正常运行时应为 0；
- 单元测试覆盖主屏/虚拟桌面映射、首次采样、增量与无效位移。

真机复测方法：用触摸板移动鼠标 → 鼠标页「移动」距离/热力图应增长；右侧检查器
「绝对坐标跳过」应不再增长。

