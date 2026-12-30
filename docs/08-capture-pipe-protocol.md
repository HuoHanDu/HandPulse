# HandPulse 采集组件命名管道协议（HPCP，当前协议 v6）

- 状态：Phase 6 已完成（2026-12-05）；Phase 2 游戏键位配置/鼠标单格分键后当前协议 **v6**（未发布），helper 与主程序已接入。当前进程模型、权限模式与打包流程以第 17 节和 `CHANGELOG.md` 为准。
- 相关：`docs/07-capture-helper-refactor-plan.md` §6（协议）、§8.4（helper）、§9 Phase 2
- 代码：`app/crates/handpulse-capture-protocol`（帧/消息）、`app/crates/handpulse-capture-ipc`（命名管道）、`app/crates/handpulse-capture-helper`（进程）
- 序列化：**postcard 1.x**（serde derive，固定大版本；协议只依赖类型布局，不依赖 JSON）

---

## 1. 进程模型

```text
HandPulse.exe（Phase 3 起接入 CaptureClient）
        │  命名管道（本机、字节流、overlapped I/O）
        ▼
handpulse-capture-helper.exe（Phase 4 起以管理员权限运行）
```

- helper 先启动时：创建管道并等 `ClientHello`，**握手完成前不启动采集**；
- 主程序先启动时：连接失败按 500ms 级重试（Phase 3 客户端实现）；
- 以上两行是 Phase 2 阶段的早期说明；后续 Phase 4/5 已加入管理员计划任务与 sidecar 打包，当前行为见第 17 节。

## 2. endpoint 与单实例

```text
\\.\pipe\handpulse-capture-v4-{sessionId}
```

- `sessionId` = 当前进程的 Windows Terminal Services 会话 id（`ProcessIdToSessionId`）；
  两端各算各的，不依赖启动顺序；多用户/多会话天然隔离。
- 管道以 `nMaxInstances = 1` 创建；同名实例已存在时 `CreateNamedPipeW` 失败，
  helper 据此直接退出（`IpcError::AlreadyRunning`）。helper 另外还持有
  `Local\HandPulse-Capture-Helper-{sessionId}` 互斥量做第二道保险。
- 协议版本变化时同步改前缀（v6 起为 `-v4-`），避免新旧进程误连。
  旧前缀的 helper 与新主程序不会连到同一条管道，主程序会重新拉起同版本 helper。

## 3. 安全属性

- `PIPE_REJECT_REMOTE_CLIENTS`：拒绝远程客户端；
- 安全描述符：`D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{当前用户 SID})`，
  即 SYSTEM、Administrators、当前用户账号可读写；
  - 不使用 SDDL 的 `OW`，因为 Phase 4 起 helper 以管理员运行，对象 owner 可能变成
    Administrators，导致普通权限主程序被 ACL 拒绝；
  - 取的是**用户账号 SID**（`TokenUser`），提升前后一致。
- 单帧上限 4 MB；长度在读取 payload 之前校验，不会按声明长度预分配内存；
- 每帧头部带协议版本，版本不符直接拒绝；
- 客户端校验（Phase 6）：release 下握手前校验客户端镜像路径等于同目录 `handpulse.exe`，
  不匹配则发 `client_rejected` 错误并断开（debug 构建跳过，供测试/echo 工具使用）；
- 计划任务 ACL（Phase 6）：任务文件 ACL = SYSTEM / Administrators 完全控制、当前用户只读；
  实测非提权 `schtasks /Query`、`/Run` 仍可用，`/Delete` 被拒绝；
- 仍未实现：Authenticode 代码签名与客户端签名校验（需要证书）。

## 4. 帧格式（小端）

| 字段 | 长度 | 说明 |
|---|---|---|
| magic | 4 B | `"HPCP"` |
| version | u16 | 帧协议版本，当前 `6`（Phase 2；Phase 1 为 `5`，0.9.33 为 `4`，0.9.30–0.9.32 为 `3`，0.9.29 为 `2`） |
| kind | u16 | 消息类型，见 §5 |
| length | u32 | payload 字节数，≤ 4 MB |
| payload | length B | postcard 序列化的消息体 |

- 管道是字节流：读取端用 `FrameDecoder` 缓冲拆帧，不假设一次读正好一帧；
- 控制消息（Ack/Ping/Pong）payload 可为空。

## 5. 消息

### 5.1 Helper → Main

| kind | 名称 | payload | 说明 |
|---|---|---|---|
| 1 | `HelperHello` | `{protocol, helper_version, helper_pid, elevated}` | 连上后第一帧 |
| 3 | `CaptureStats` | `CaptureStats` | 启动时 + 每秒一次 |
| 4 | `SessionSnapshot` | `SessionSnapshot` | 启动时 / 请求 / 重置后 |
| 5 | `LiveFrame` | `LiveFrame` | 有增量时 20ms 一批（活跃）；空闲每 1s 一个空心跳帧（前端不重渲染） |
| 6 | `Bucket` | `PersistBucket {ts, granularity, device, actions, payload}` | 桶关闭时；`payload` 仍是主程序 storage 的 zstd(JSON) 字节 |
| 7 | `Error` | `{code, message}` | 握手失败等 |
| 8 | `Ack` | `{request_id, ok, error}` | 控制命令应答 |
| 16 | `Pong` | 空 | 心跳应答 |
| 17 | `GamepadState` | `GamepadState` | 手柄实时状态，约 10Hz（Phase 3） |
| 18 | `CurrentBucket` | `CurrentBucket` | 当前未关闭桶，约 1Hz；主程序 `today` 查询依赖它（Phase 3） |
| 19 | `SessionSummary` | `SessionSummary` | 会话摘要，约 1Hz（Phase 3） |
| 21 | `Trace` | `TraceChunk {start_ts, points:[{ts,x,y}]}` | 鼠标轨迹冷分片：攒满 256 点或 1.5s 发一块；仅用户开启「记录鼠标轨迹」时发送（0.9.30） |
| 23 | `AppsDiscovered` | `Vec<AppMeta {app_id, exe_name, exe_path}>` | 新发现的前台应用元信息；只在统计开启且非敏感/忽略进程时产生，用于写 `app_registry`。`ClientHello` 握手完成后还会立即补发一次当前全部已登记应用的幂等快照，修复重连或管道满队后的路径丢失 |

### 5.2 Main → Helper

| kind | 名称 | payload | 说明 |
|---|---|---|---|
| 2 | `ClientHello` | `{protocol, app_version, client_pid}` | 首帧 |
| 9 | `SetPaused` | `{request_id, paused}` | 暂停/恢复 |
| 10 | `SetForegroundEnabled` | `{request_id, enabled}` | 前台应用统计开关 |
| 11 | `ResetSession` | `{request_id}` | 先关桶再会话归零 |
| 12 | `RequestSnapshot` | `{request_id}` | 要一份 Snapshot + Stats |
| 13 | `SetBucketSeconds` | `{request_id, seconds}` | 桶粒度（1..=86400）；Phase 3 握手后立刻发 |
| 14 | `Shutdown` | `{request_id}` | 关桶、flush、退出 |
| 15 | `Ping` | 空 | 心跳，建议 2s |
| 20 | `ResetGamepadCounts` | `{request_id}` | 清零手柄会话计数（Phase 3） |
| 22 | `SetTraceEnabled` | `{request_id, enabled}` | 开启/关闭鼠标轨迹记录（0.9.30）；握手后按本地设置同步 |

控制命令一律带 `request_id`，helper 处理完回 `Ack`；`RequestSnapshot` / `ResetSession`
的回复顺序是「Snapshot → Stats → Ack」，保证主程序看到的状态与 ack 一致。

## 6. 时序

```text
helper                                   main
  create pipe (1 instance, ACL)
  accept(timeout = 30s) ─────────────────► connect(retry)
  ── HelperHello ────────────────────────►
  ◄──────────────────────── ClientHello ── validate protocol
  start capture (Raw Input / hooks / pad)
  ── SessionSnapshot + CaptureStats + SessionSummary ──►
  ── LiveFrame …（100ms） ───────────────►
  ── GamepadState …（10Hz） ─────────────►
  ── Stats / Summary / Snapshot / CurrentBucket（1s） ─►
  ◄──────────────────── Ping（2s） ───────
  ── Pong ───────────────────────────────►
  ◄──────────────── SetPaused/…/Shutdown ─
  ── Ack ────────────────────────────────►
  close bucket → ── Bucket … ────────────►
  flush 队列 → 退出
```

超时（helper 侧，可在测试里覆盖）：

| 阶段 | 默认值 | 超时行为 |
|---|---|---|
| 等客户端连接 | 30s | 退出码 3（`ClientTimeout`） |
| 等 ClientHello | 3s | 发 `Error{code:"hello_timeout"}` 后退出码 3 |
| 控制帧心跳 | 5s | 视为客户端断开，flush 后退出 |
| 单次管道写 | 2s | 取消 I/O，唤醒读线程，按断开收尾 |
| 桶 flush 等待 | 800ms | 超时也继续退出（不阻塞进程） |

## 7. 错误码（`Error.code`）

| code | 含义 |
|---|---|
| `protocol_mismatch` | Hello 里的 protocol 与 helper 不一致 |
| `hello_timeout` | 3s 内没收到 ClientHello |
| `unexpected_first_frame` | 首帧不是 ClientHello / 解析失败 |
| `capture_start_failed` | 采集线程启动失败 |
| `internal` | 其他内部错误 |

## 8. 背压、丢弃与断线

- 出站队列有界（256 帧），只有 `hp-pipe-writer` 线程写管道，帧不会交错；
- **数据桶**：`try_send` 失败返回 false，由 core 计入 `Shared::dropped`（helper 退出时汇报
  `buckets_dropped`）；退出时先 `stop` 再 join，队列里的桶尽量写完；
- **实时帧**：队列满时丢弃但**保持订阅**（否则核心会清订阅、前端再也收不到实时数据）；
- 客户端断开 / 心跳超时：停订阅 → 让聚合器关闭当前桶 → 写完队列 → 退出；
- 主程序的重连、去重（`session_id, ts, device`）、`RequestSnapshot` 恢复属于 Phase 3。

## 9. 版本与兼容

- `PROTOCOL_VERSION = 6`（Phase 2；Phase 1 为 `5`，0.9.33 为 `4`，0.9.30–0.9.32 为 `3`，0.9.29 及更早为 `2`），同时出现在帧头和两个 Hello 里；
- 0.9.30 追加 `Trace`(21) / `SetTraceEnabled`(22) 并升到 3；Phase 1 追加 `AppsDiscovered`(23) 并扩展 `LiveAppUsage`（滚轮上下、按住时长、手柄按键、峰值速度）升到 5；Phase 2 为 `LiveAppUsage` 追加单格鼠标分键 `click_button_grid` 升到 6：
  主程序与 helper 必须同版本；
- `kind` 数值只会追加，不改号、不复用；
- 结构体字段只增不减（serde 带 `default` 的字段才是可选的；postcard 按序编码，
  因此**新增字段必须追加在末尾并双方同时升级**）；
- 协议不兼容时升 `PROTOCOL_VERSION` 并改管道名前缀（当前 `handpulse-capture-v4-`），
  旧主程序会连不上而不是连错。
- `LiveFrame` 线格式：0.9.30 追加 `move_grid`、`pairs`、`pair_gap`、`apps`、`current_app`；
  0.9.33 追加 `trace: Vec<(i64,i32,i32)>`（仅实时轨迹点，帧内无增量时为空）；
  Phase 1 的 `LiveAppUsage` 追加 `wheel_up/wheel_down/peak_speed/hold_sum/hold_max/pad_buttons`；
  Phase 2 再追加 `click_button_grid: Vec<(u16,[u32;5])>`（每格左/右/中/侧1/侧2点击增量）。
  空闲心跳帧同样递增 `seq`，`liveStore` 对无增量帧不通知 React 订阅者。

## 10. helper CLI 与退出码

```text
handpulse-capture-helper [--helper] [--simulate] [--pipe <name>]
                         [--client-timeout <secs>] [--hello-timeout <secs>]
handpulse-capture-helper --echo-test [--duration <secs>] [--quiet] [--pipe <name>]
handpulse-capture-helper --register-capture-task | --configure-autostart | --remove-autostart
```

- `--simulate`：脚本事件代替真实键鼠（端到端测试/手动演示，不写库、不联网）；
- `--echo-test`：测试客户端，连上 helper 打印帧统计（Phase 3 会被 `CaptureClient` 取代）；
- `--register-capture-task`（0.9.29）：注册**按需任务**（无 `LogonTrigger`）并立即触发一次（一次 UAC）；
- `--configure-autostart`：注册**登录任务**（带 `LogonTrigger`）并清理旧任务（一次 UAC）；
- `--remove-autostart`：删除采集组件任务与旧任务（一次 UAC）。

退出码：`0` 正常；`1` 其他错误；`2` 已有实例在运行；`3` 等客户端 / 等 Hello 超时。

权限（0.9.29 起）：helper 清单是 **asInvoker**，是否以管理员权限运行由**启动方式**决定——
普通 `CreateProcess` 启动 = 普通权限采集（standard 模式，不弹 UAC）；计划任务
`HandPulse-Capture`（`RunLevel=HighestAvailable`）启动 = 管理员采集（full 模式，不弹 UAC）。
debug / release 行为一致。详见 [docs/12](12-capture-privilege-modes.md) §2。

## 11. Phase 3 客户端行为（主程序侧）

- 开关：只有 helper 一条路径（release / debug 一致）；`HANDPULSE_CAPTURE_MODE` 与 local
  采集路径已在 Phase 6 删除，debug 构建同样连接 helper。
- 连接：`CaptureClient` 后台线程连接，失败按 250ms → 2s 退避重连；连上后先发
  `ClientHello`、`SetBucketSeconds`（取主程序设置）、`RequestSnapshot`。
- 缓存：Stats / SessionSummary / SessionSnapshot / CurrentBucket / GamepadState 写入主程序
  `Shared`，现有命令（`get_capture_stats`、`get_session_summary`、`get_current_bucket`、
  `get_gamepad_state`）直接读缓存，前端协议零改动。
- 实时帧：`LiveFrame` 转发给现有 Tauri `Channel` 订阅者；发送失败只清订阅。
- 数据桶：按 `(ts, device)` 去重后交给现有 Writer（`WriteMsg::Bucket`），数据库 schema 不变；
  连接断开时清空去重集合（helper 不重发旧桶），队列满计入 `Shared::dropped`。
- 控制命令：`set_paused` / `set_foreground_enabled` / `reset_session` / `reset_gamepad_counts`
  / `set_bucket_seconds` 都等 Ack（2s 超时），失败时命令返回错误而不是假装成功。
- 断开：`Shared.error` 置「采集组件未连接（自动重试中）」，`Stats.running=false`，UI 会显示
  采集不可用；重连成功后自动清掉。
- 退出：先发 `Shutdown` 并等 Ack，再继续读取最多 1.5s 收 flush 出来的桶，最后停止线程。

### 已删除的 A/B 开关（Phase 6）

Phase 3 曾在 debug 构建保留 local 采集用于 A/B 对比；Phase 4 完成权限拆分、Phase 6 删除
过渡代码后，主程序不再编译任何本地采集路径，debug 与 release 都只连 helper。
需要独立验证采集正确性时，直接对比 helper 日志与数据库桶：

```powershell
# helper 日志（连接、采集、落桶）
Get-Content "$env:LOCALAPPDATA\HandPulse\logs\capture-helper.log" -Tail 50
# 数据库里的桶行数与总计数
sqlite3 "$env:LOCALAPPDATA\HandPulse\handpulse.db" ^
  "SELECT device, COUNT(*), SUM(actions) FROM bucket GROUP BY device;"
```


## 12. 与文档 §6 的差异（已确认的实现决策）

1. **序列化选 postcard**（§6.2 要求固定一种），不引入 bincode；
2. **Bucket 传 `PersistBucket` 字节**（含 zstd payload），主程序可以直接复用
   `WriteMsg::Bucket` 写入路径，Phase 3 零改动数据库侧；core 因此保留 `encode`；
3. **endpoint 的 `{sessionId}` = WTS 会话 id**（§6.1 未写明）；
4. **新增 `Ping`/`Pong`/`Ack`/`SetBucketSeconds` 四种消息**：前三个是 §6.3 隐含需要的
   心跳/应答，`SetBucketSeconds` 解决「helper 拿不到数据库设置」的缺口；
5. **ACL 在 Phase 2 就实施**（§6.1 要求，提前落地成本很低）；客户端路径校验与任务 ACL 在 Phase 6 实施；
6. 协议 crate 独立于 helper：Phase 3 的 `CaptureClient` 复用同一份消息定义，避免两端漂移。

## 13. 测试覆盖

| 层 | 用例 |
|---|---|
| `handpulse-capture-protocol`（13） | 帧往返、magic/version/kind/长度校验、超长帧先拒绝、分片/粘包、尾随字节、全部消息往返、方向错误、Bucket payload 仍可被 storage 解码 |
| `handpulse-capture-ipc`（10） | ACL 构造与用户 SID、会话 id、真实管道往返、1 MB 大帧、连接超时、accept 超时、单实例、对端关闭、读超时 |
| `handpulse-capture-helper`（12） | sink 语义（桶失败/实时帧丢弃仍保订阅）、模拟脚本合法、握手、ResetSession 出桶 + ack、Shutdown flush 当前桶、版本不匹配、Hello 超时、无客户端退出、心跳超时、断线重连、单实例拒绝 |
| 主程序 `CaptureClient`（2） | 进程内 simulated helper ↔ 客户端全链路：连接/重连等待、Stats/Snapshot/Summary/CurrentBucket 缓存、LiveFrame 转发、暂停/桶粒度/手柄清零/重置 ack、Bucket 去重后交给 Writer；去重键单测 |

手动双进程验证（`--simulate` + `--echo-test`）已跑通：37 个 LiveFrame、2 个 Bucket
（Kb actions=4 / Mouse actions=3）、Pong、Shutdown ack，helper 退出码 0。

## 14. Phase 3 完成情况与后续

已完成（`src-tauri/src/capture_client.rs` + `capture/mod.rs` 双模式）：

1. 复用 protocol / ipc crate，不重复实现管道与消息；
2. 连接、重连、握手、缓存、Ack、LiveFrame 转发、Bucket 去重 → Writer；
3. 握手后 `SetBucketSeconds` + `RequestSnapshot`；设置页改桶粒度会同步给 helper；
4. `get_capture_stats` / `get_session_summary` / `get_gamepad_state` / `get_current_bucket`
   读 client 缓存；`reset_session` / `clear_all_data` 在 helper 模式下走 command + ack；
5. 本地采集路径保留（默认），Phase 4 删除并降权。

Phase 4 待办：helper 加 `requireAdministrator` 清单、主程序 `asInvoker`、计划任务启动、
删除本地采集路径、真实窗口/全屏游戏采集验证。

## 15. Phase 4：权限拆分与启动方式

### 15.1 权限

| 进程 | 清单 | 启动方式 | 说明 |
|---|---|---|---|
| `handpulse.exe` | asInvoker（无管理员清单） | HKCU Run、手动双击 | UI / 数据库 / 更新，不再提权 |
| `handpulse-capture-helper.exe` | **asInvoker**（0.9.29 起，debug/release 一致） | 计划任务（full）/ 普通 CreateProcess（standard） | 只做采集与管道，不联网、不写库 |

helper 是否管理员由启动方式决定：计划任务 `RunLevel=HighestAvailable` → 管理员采集；
主程序普通 `CreateProcess` → 普通权限采集。helper 的 `build.rs` 只保留
`/MANIFEST:EMBED`（link.exe 默认清单即 `asInvoker`），不再嵌 `requireAdministrator`。
采集模式与偏好见 [docs/12](12-capture-privilege-modes.md)。

### 15.2 启动项

```text
HKCU\Software\Microsoft\Windows\CurrentVersion\Run
  名称：HandPulse
  值：  "<install>\handpulse.exe" --autostart        （普通权限）

计划任务：HandPulse-Capture（同一任务两种形态，RunLevel 恒 HighestAvailable）
  按需任务：无触发器        —— 完整采集但未开自启，主程序启动时 /Run 触发
  登录任务：当前用户登录触发 —— 完整采集 + 开机自启，登录后静默启动管理员 helper
  动作：  "<install>\handpulse-capture-helper.exe" --helper
  其他：  多实例 IgnoreNew、无执行时限（PT0S）、失败 1 分钟后重试 3 次
```

- 注册/修改任务都由 helper 自己执行（因此各弹**一次** UAC）：
  `--register-capture-task`（按需任务）、`--configure-autostart`（登录任务）、
  `--remove-autostart`（删除任务）；主程序 asInvoker 只做 `schtasks /Query`、`/Run`；
- 完整采集 + 不开自启：只注册按需任务，主程序启动/重连时 `/Run` 触发，不弹 UAC；
- 完整采集 + 开自启：任务改为带 `LogonTrigger`，登录后静默启动管理员 helper；
- 普通采集：主程序直接普通权限启动 helper，不注册最高权限任务、不弹 UAC；
- 关闭自启：删 HKCU Run；若任务带 `LogonTrigger`，helper 一次 UAC 改回按需任务；
- 注册时删除旧任务 `HandPulse-Autostart`（旧版“整程序管理员启动”）；helper 每次以管理员
  启动时也会顺手清理一次。

### 15.3 退出与异常（Phase 4 行为）

- 主程序关闭到托盘：两个进程都继续；
- 主程序退出：IPC `Shutdown` → helper 关桶、flush、退出；
- 主程序崩溃：helper 检测断开，flush 后退出；
- helper 崩溃/未启动：主程序 UI 显示“采集组件未连接（自动重试中）”，并按 10s 间隔触发计划任务；
- 两边启动顺序任意：helper 先起则等 ClientHello（30s 超时退出），主程序先起则重试连接。

### 15.4 手动验证清单（Phase 4）

1. `cargo build --release -p handpulse -p handpulse-capture-helper`，两个 exe 放同一目录；
2. 任务管理器确认 `handpulse.exe` 是普通权限、`handpulse-capture-helper.exe` 是管理员；
3. 设置页开启「开机自启」→ 一次 UAC → `schtasks /Query /TN HandPulse-Capture` 存在，
   HKCU Run 存在；注销重登：两个进程自启且不弹 UAC；
4. 管理员窗口（如管理员 PowerShell）里输入，计数正常（UIPI 不再拦截）；
5. 全屏游戏（LoL）里键鼠计数正常；
6. 关掉 helper（任务管理器结束进程），主程序应显示未连接并在 10s 内尝试拉起；
7. 主程序「退出」后 helper 在 1~2s 内退出；再次启动主程序能重新连上；
8. 关闭自启：任务与 HKCU Run 都被删除；旧 `HandPulse-Autostart` 不存在。

## 16. Phase 5：打包、安装与更新

### 16.1 sidecar 打包

- 采集组件通过 Tauri `bundle.externalBin` 作为 sidecar 随安装包分发；
- 构建脚本 `scripts/build-helper-sidecar.mjs`（`npm run build:helper`）负责：
  1. `cargo build --release -p handpulse-capture-helper`；
  2. 复制为 `src-tauri/binaries/handpulse-capture-helper-<target-triple>.exe`；
- 安装后 sidecar 落在安装目录，文件名去掉 triple（`handpulse-capture-helper.exe`），
  正好是主程序 `autostart::helper_exe()` 期望的兄弟路径；
- 注意：`externalBin` 会在 `tauri build` 时校验文件存在。为了避免 `cargo test` / `cargo check`
  也要求 sidecar，**打包配置拆到 `src-tauri/tauri.release.conf.json`**（base 配置不带
  externalBin）；发布构建必须用 `npm run build:release`（等价于
  `tauri build --config src-tauri/tauri.release.conf.json`）。

### 16.2 安装器（NSIS，Phase 5 只发 NSIS）

- `installMode: "perMachine"`：安装/升级需要管理员权限，落到 Program Files；
  这也满足“安装目录不能被普通用户替换”的安全要求；
- `bundle.windows.nsis.installerHooks = "installer-hooks.nsh"`：
  - PREINSTALL：`taskkill` 主程序与 helper（避免文件占用）、删除旧 helper.exe
    （sidecar 无版本资源，NSIS 可能跳过覆盖）、清理旧任务 `HandPulse-Autostart`；
  - PREUNINSTALL：结束两个进程，删除 `HandPulse-Capture` 与旧任务；
  - POSTUNINSTALL：删除 HKCU Run 的 `HandPulse` 值，并兜底再删一次任务；
- 安装时**不创建**采集任务：保持“开机自启默认关闭”，第一次在设置页开启时由
  `helper --configure-autostart` 注册（一次 UAC）。这与文档 §8.5 的方案 B 一致；
- MSI：暂不发布。Tauri WiX 没有等价的安装钩子配置，卸载清理任务需要自定义
  CustomAction，留到后续补齐。

### 16.3 升级

- 升级 = 安装新版本：PREINSTALL 结束两个进程、删旧 sidecar、清理旧任务（保留
  `HandPulse-Capture` 任务与 HKCU Run，用户的自启选择不会丢）；
- 0.9.25 及更早是 currentUser 安装，与本版本的 perMachine 安装目录不同；
  从旧版本升级建议先卸载旧版再安装（避免出现两份安装记录）。

### 16.4 应用内更新

1. 前端 `UpdateCenter` 在 `downloadAndInstall` 前调用后端 `prepare_update`；
2. `prepare_update` → `CaptureClient::shutdown_helper()` 让采集组件 flush 并退出，
   释放 `handpulse-capture-helper.exe` 文件锁；
3. Tauri updater 运行 NSIS 安装包（perMachine → 更新时弹一次 UAC），
   安装钩子再兜底结束进程并替换文件；
4. 更新失败（签名/网络）：主程序仍在运行，`CaptureClient` 每 10s 重试并触发计划任务，
   采集自动恢复。

### 16.5 安装/升级/卸载手动验收

1. `npm run build:release`，产物 `app/target/release/bundle/nsis/HandPulse_*_x64-setup.exe`；
2. 全新安装：UAC 一次 → 安装目录下同时有 `handpulse.exe` 与
   `handpulse-capture-helper.exe`；
3. 启动主程序（普通权限）→ 设置页开启自启（一次 UAC）→ 注销重登，两个进程自启；
4. 覆盖安装同版本/新版本：安装前两个进程被结束，安装后 helper 是最新文件
   （对比大小/哈希），自启设置保持不变；
5. 应用内更新：检查更新 → 更新过程弹一次 UAC → 更新后采集自动恢复；
6. 卸载：`HandPulse-Capture`、`HandPulse-Autostart`、HKCU Run `HandPulse`
   都应被清理；Program Files 目录删除。

## 17. Phase 5.1：启动体验修复与诊断日志

Phase 5 验收时发现的三个问题，已修复：

### 17.1 首次运行没有采集

旧行为：只有计划任务存在时主程序才会拉起 helper；全新安装（自启默认关闭）启动后
没有任何采集，用户必须先去设置页开自启。

新行为：
- 主程序启动时，若**已注册** `HandPulse-Capture` 任务 → 自动触发任务（不弹 UAC）；
- 若**没有任务** → 不自动提权，右侧 Inspector 显示「采集组件未运行」，提供
  「启动采集组件」按钮（`ensure_capture`）；
- 「启动采集组件 / 修复采集权限」**不会**再顺手注册开机自启；它只做两件事：
  已连接 → 直接返回；有任务 → `schtasks /Run`；没任务 → `ShellExecuteEx runas --helper`
  （一次 UAC，仅本次会话有效）。要长期免 UAC 请在设置页开启「开机自启」。

### 17.2 计划任务启动 helper 会弹 cmd 窗口

helper 改为 **Windows GUI 子系统**（`#![cfg_attr(windows, windows_subsystem = "windows")]`）：
计划任务、`runas`、开机自启都不会再出现控制台窗口。
从命令行运行时 `diag::attach_console()` 会附加父控制台，`--help` / `--echo-test` 仍有输出
（注意 GUI 程序不会阻塞命令行，Windows 终端里建议用 `cmd /c start /wait` 拿输出）。

### 17.3 断线循环没有错误信息

- 连接失败连续 5 次后，把真实原因写进 `capture.error`，Inspector 直接显示
  「采集组件未连接（…），自动重试中」；
- 计划任务触发改为 300 秒缓存任务存在性 + 10 秒触发间隔，任务不存在时不再每轮
  `schtasks /Run`；
  （缓存 TTL 常量见 `capture_mode`；任务状态变化/切换采集模式时会主动失效缓存。）
- 主程序与 helper 都写文件日志（见下）。

### 17.4 日志位置

| 进程 | 文件 |
|---|---|
| 主程序（连接/握手/任务触发） | `%LOCALAPPDATA%\HandPulse\logs\capture-client.log` |
| 采集组件（启动/管道/握手/退出码） | `%LOCALAPPDATA%\HandPulse\logs\capture-helper.log` |

日志按 2MB / 4MB 轮转为 `.log.1`。helper 日志包含启动参数、用户 SID（`whoami /user`）、
管道名、等待客户端超时、握手成功/失败、退出原因；主程序日志包含 endpoint、每次连接失败的
Win32 错误、握手结果、任务触发结果。

### 17.5 典型故障对照

| 主程序日志 | helper 日志 | 结论 |
|---|---|---|
| `connect failed ... err=CreateFileW 失败：Win32 错误 5` | 无（或 `pipe created` 后 30s 超时） | 管道 ACL/权限问题；看两边 `whoami` 的 SID 是否一致 |
| `connect failed ... 错误 2`（找不到） | 无新行 | helper 根本没启动；看任务 Last Result / 路径是否存在 |
| 握手 `protocol mismatch` | `client protocol mismatch` | 主程序与 helper 版本不一致（重装/混用旧 task） |
| `connect failed ... 错误 231`（管道忙） | `pipe create failed` | 已有 helper 实例在跑；查 `Get-Process handpulse-capture-helper` |

### 17.6 账户要求（重要）

采集组件要突破 UIPI，必须以管理员权限运行。因此：

- **必须使用管理员账户**（Administrators 组成员）安装和使用 HandPulse；
  UAC 弹窗应是「是/否」，不是「输入管理员密码」；
- 标准用户账户下：`runas` 会用另一个管理员账户启动 helper，helper 的管道 ACL 只允许
  该管理员账户，主程序（标准用户）连接会得到 **Win32 错误 5**；同时计划任务也无法在
  标准用户会话里以管理员运行。UI 会显示「访问被拒绝：采集组件可能运行在其他 Windows
  账户下」；
- 自查：`whoami /groups | findstr "S-1-5-32-544"` 应显示 Administrators（启用状态），
  `whoami /user` 的 SID 应与 helper 日志里的 SID 一致。

### 17.7 实时帧 seq 与 helper 重启（重要）

- helper 每次启动时采集核心的 `seq` 从 0 重新计数；
- 主程序在转发 `LiveFrame` 前把 `seq` 改写为**主程序侧单调递增序号**
  （`CaptureClient::inner.live_seq`），再通过 Tauri Channel 推给前端；
- 原因：前端 `liveStore` 用 `seq` 做单调去重（防止乱序/重复帧）。若直接转发 helper 的
  seq，helper 重启（崩溃恢复、更新、重装、注销重登）后新帧 seq 会小于前端水位，
  被全部当成旧帧丢弃 —— 表现为「实时按键/鼠标不动，但今日统计和历史数据仍在涨」；
- 回归测试：`capture_client::tests::live_seq_stays_monotonic_across_helper_restarts`。

实时链路（分离后未变）：

```text
helper Raw Input/钩子 → Aggregator（有增量 20ms 一批；空闲每 1s 心跳帧）
  → LiveFrame(seq/keys/clicks/move/apps) → 命名管道 HPCP
  → 主程序 CaptureClient dispatch（改写 seq）
  → Tauri Channel<LiveFrame> → 前端 liveStore（rAF 合批）→ 键盘/鼠标/时间轴
```

正常延迟：有输入时 helper 侧约 20ms 一批 + 管道与前端 rAF，约 20~50ms；
空闲时每 1s 一个空心跳帧（只用于前端看门狗健康确认，不触发重渲染）。

### 17.8 实时增量的两个细节：不丢帧、不回退

1. **背压时合并而不是丢帧**（helper `PipeLiveSink`）
   - `LiveFrame` 的字段都是「本帧新增」，可以直接相加；
   - 出站队列满时不再丢弃，而是把增量合并到下一帧再发（`coalesced` 计数用于诊断）；
   - 之前的行为是队列满即丢：主程序/磁盘卡顿超过队列容量后会永久少算一截实时数据。

2. **前端 overlay 基线取「查询发起时」的 seq**（`usePageData` → `rememberDataSeq`）
   - 历史数据返回后再建立实时增量基线，会把「查询耗时窗口」内的增量漏掉；
   - 表现为：数字先回退（刷新回旧值），随后再被补回来；
   - 现在查询发起前记录 `liveStore.getSeq()`，结果对象携带该 seq，`useLiveOverlay`
     用它作为基线，历史结果与实时增量无缝衔接。

3. **空闲心跳不触发重渲染**：`liveStore` 在没有任何增量（keys/clicks/move/apps 都没变）
   时不通知订阅者，减少空闲时的 React 合成开销。

仍然存在、但**不是丢数据**的现象：

- 整机/前端主线程卡顿时，Channel 里的帧会排队，恢复后一次性合批显示（看起来“卡一下补上”）；
- 这是浏览器渲染节流的物理现象，计数本身会全部到达（除非管道断开）；
- 判断是否真的丢：看 Inspector 的「丢弃」/日志里的 `dropped`，或切换范围重新查询 DB 对比。

### 17.9 高频输入下的渲染保护（快速按键卡顿）

采集侧在“有事件积压”时按 `ACTIVE_FLUSH_MS = 20ms`（约 50 帧/秒）发 `LiveFrame`，
以压低事件→帧延迟。分离后前端要消费这些帧，快速输入时如果每个页面都按 50fps
重渲染，会明显吃满主线程，表现为越打越卡、甚至看起来“完全不刷新”。

保护措施：

1. **主程序转发不再持锁调用 Channel**：先克隆 sink 再释放 `shared.live` 锁，
   避免 `Channel::send` 与 `subscribe/unsubscribe` 形成锁序死锁；
2. **前端合批 33ms（约 30fps）**：`liveStore` 用 `setTimeout(33)` 合并增量后通知订阅者，
   计数显示不需要 50fps；
3. **隐藏页面不触发渲染**：`useLiveOverlay(token, enabled)` 在页面不可见时仍累计增量
   （防止切回时少算），但不 `setState`，避免 7 个页面同时重渲染；
4. **键盘画布拆分 DOM 更新**：几何（布局/尺寸）与热力等级分开，热力只在等级变化时
   写 CSS 变量，快速输入时不再每帧重写 104 个键的样式；
5. **空闲心跳不重渲染**（§17.8）。

Inspector 新增「实时帧/秒」：正常打字约 20~50；如果数字正常但页面计数不动，
说明是前端渲染/订阅问题；如果它变成 0，说明主程序没再收到帧（查日志）。

仍属正常现象：整机卡顿时帧会排队，恢复后一次性批量显示；计数不会因为 UI 合批而丢失。

### 17.10 快速输入时周期性断开（心跳 bug）

现象：快速狂按键盘时帧率上不去（≈15 帧/秒）、界面频繁显示“不可用”、卡住，
且断开期间的输入**完全没被采集**（之后不会补）。

根因：客户端原先**只在读超时**时才发 `Ping`；而快速输入时 helper 每 20ms 推一帧，
`read_frame(500ms)` 几乎不会超时 → 客户端连续几秒不发任何消息 → helper 的
`control_loop` 在 `heartbeat_timeout`（5s）后判定客户端失联，停止采集并退出 →
主程序重连 → 循环。轻量输入时有空闲间隙，所以以前不容易触发。

修复：
- 客户端每 `HEARTBEAT_INTERVAL`（2s）**无条件**发 Ping（`try_send`，写线程堵塞时不卡读循环）；
- helper 心跳超时 5s → 10s（真正断开仍由管道 EOF 立即感知）；
- 辅助：连接失败提示改为“失败 ≥3 次且持续 >3s”才显示，避免重连时 UI 闪烁；
  helper 退出后的任务重触发间隔 10s → 5s，缩短恢复时间；
- 回归测试 `client_heartbeats_even_when_frames_keep_arriving`：helper 心跳超时 3s、
  连续帧 5s，断言连接保持。

### 17.11 回退与跳动（UI 合并层）

- `patterns` 面板原先每 15s 自动刷新，每次刷新都会重建 overlay 基线；查询落在
  「桶已闭合、但还没写入 DB」的窗口时，基线会短暂缺少一个桶 → 数字回退。
  现在移除周期性刷新（范围切换/数据版本变化时才重新查询），增量由 overlay 一直累计。
- 累计类数字（顶部动作/按键/点击、键盘页总数、鼠标页汇总）加 `useMonotonic`：
  同一范围、同一数据版本下只增不减；切换范围或清空数据时正常重置。
  这样查询边界、桶落库瞬间的短暂低值不会造成视觉回退。
- 首次加载时若当前 overlay 已覆盖到查询起点之后，保留增量而不是清空，
  避免「查询发起→数据返回」这段已经显示的增量被丢掉。

注意：帧率显示的 20 左右是正常值——有输入时 20ms 一帧（≈50fps），空闲时
1s 一个心跳帧（1fps）；切屏/看视频等无输入阶段帧率降到 1 属于预期，不代表采集异常。

### 17.12 “每按几下就回退”的真正原因（每秒强制刷新）

`App` 里原本有一个每秒轮询 `get_data_version` 的逻辑，并且**每轮都 `gen + 1`**
强制递增本地 `dataVersion`：

```ts
gen = Math.max(gen, version) + 1;     // 旧实现：每秒都变化
dispatch({ type: 'setDataVersion', value: gen });
```

后果：
1. 所有 `usePageData` 的 key 每秒变化 → 所有页面每秒重新查询；
2. 查询结果到达后 `useLiveOverlay` 在 **effect** 里清空 overlay → 先渲染一帧
   “新 base + 旧 overlay”（数字瞬间跳增几十），再回落；
3. 每秒一次，所以表现为“平均每按几下就回退一下”。

修复：
- 只有数据库版本**真正变化**（落桶/清空/设置变更）才 `dispatch(setDataVersion)`；
- `useLiveOverlay` 的“新数据到达则重置 overlay”改到 **render 阶段**执行，
  新 base 与空 overlay 同一帧生效，不再出现跳增帧；
- 基线用水位取“数据到达时”（用查询发起时的 seq 会把后端读快照前的增量重复计入）；
- 累计数字用 `useMonotonic` 兜底，同一范围内只增不减。

帧率参考：有输入 20~50、空闲心跳 1；切屏时没有输入掉到 1 属正常。

### 17.13 移动热力图实时化（LiveFrame v2）

问题：鼠标页的「点击」图层一直实时（`LiveFrame.grid` = 点击网格增量），但「移动」
图层读的是 `data.moveGrid`（数据库里的 `move_grid`），只有桶落库/切换范围时才刷新，
所以看起来是每 60 秒跳一次；移动距离汇总则是实时的（`overlay.movePx`）。

修复（协议 v2）：
- `LiveFrame` 新增 `move_grid: Vec<(u8,u8)>`：本帧新增的移动热力采样（50ms 采样一次，
  可能重复表示多次）；
- helper 背压合并时同步合并该字段；
- 前端 `liveStore` 累计 `moveGrid` 增量，`useLiveOverlay` 暴露 `moveGrid` Map，
  鼠标页移动图层 = 基础查询 `moveGrid` + 实时增量，从此和点击图层一样实时；
- `PROTOCOL_VERSION` 1 → 2：主程序与 helper 必须同版本（安装包会同时替换，混用会在
  握手阶段报「协议版本不匹配」而不是出现脏数据）。

### 17.14 中文计算机名/用户名导致开机自启失败

现象：`开启开机自启失败：… (10,31):UserId:`，界面提示带乱码。

原因：helper 原来的 `<UserId>` 直接写 `whoami` 的文本；`whoami` 走管道时按系统 OEM
代码页（中文系统是 GBK）输出，helper 用 UTF-8 解码得到替换字符，写进任务 XML 的
`UserID` 后任务计划程序拒绝解析。

修复：
- `UserId` 优先使用 **SID**（`S-1-5-21-...`，纯 ASCII），Task Scheduler XML 支持 SID；
  回退时才用用户名；
- `whoami` / `schtasks` 的控制台输出按 `CP_OEMCP` 解码，错误信息不再乱码；
- 注册失败时把实际 XML 写进 `capture-helper.log`。
