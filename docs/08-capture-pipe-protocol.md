# HandPulse 采集组件命名管道协议（HPCP v1）

- 状态：Phase 2 已实现（helper 侧 + 传输层 + 协议 + 端到端测试）；主程序 **尚未接入**（Phase 3）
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
- 本阶段 helper 不注册管理员清单、不创建计划任务（Phase 4/5）。

## 2. endpoint 与单实例

```text
\\.\pipe\handpulse-capture-v1-{sessionId}
```

- `sessionId` = 当前进程的 Windows Terminal Services 会话 id（`ProcessIdToSessionId`）；
  两端各算各的，不依赖启动顺序；多用户/多会话天然隔离。
- 管道以 `nMaxInstances = 1` 创建；同名实例已存在时 `CreateNamedPipeW` 失败，
  helper 据此直接退出（`IpcError::AlreadyRunning`）。helper 另外还持有
  `Local\HandPulse-Capture-Helper-{sessionId}` 互斥量做第二道保险。
- 协议版本变化时把前缀改成 `-v2-`，避免新旧进程误连。

## 3. 安全属性

- `PIPE_REJECT_REMOTE_CLIENTS`：拒绝远程客户端；
- 安全描述符：`D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{当前用户 SID})`，
  即 SYSTEM、Administrators、当前用户账号可读写；
  - 不使用 SDDL 的 `OW`，因为 Phase 4 起 helper 以管理员运行，对象 owner 可能变成
    Administrators，导致普通权限主程序被 ACL 拒绝；
  - 取的是**用户账号 SID**（`TokenUser`），提升前后一致。
- 单帧上限 4 MB；长度在读取 payload 之前校验，不会按声明长度预分配内存；
- 每帧头部带协议版本，版本不符直接拒绝；
- 尚未实现（Phase 6）：客户端 PID/路径校验、Authenticode、计划任务 ACL。

## 4. 帧格式（小端）

| 字段 | 长度 | 说明 |
|---|---|---|
| magic | 4 B | `"HPCP"` |
| version | u16 | 帧协议版本，当前 `1` |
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
| 5 | `LiveFrame` | `LiveFrame` | 聚合器每 100ms 一帧 |
| 6 | `Bucket` | `PersistBucket {ts, granularity, device, actions, payload}` | 桶关闭时；`payload` 仍是主程序 storage 的 zstd(JSON) 字节 |
| 7 | `Error` | `{code, message}` | 握手失败等 |
| 8 | `Ack` | `{request_id, ok, error}` | 控制命令应答 |
| 16 | `Pong` | 空 | 心跳应答 |
| 17 | `GamepadState` | `GamepadState` | 手柄实时状态，约 10Hz（Phase 3） |
| 18 | `CurrentBucket` | `CurrentBucket` | 当前未关闭桶，约 1Hz；主程序 `today` 查询依赖它（Phase 3） |
| 19 | `SessionSummary` | `SessionSummary` | 会话摘要，约 1Hz（Phase 3） |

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

- `PROTOCOL_VERSION = 1`，同时出现在帧头和两个 Hello 里；
- `kind` 数值只会追加，不改号、不复用；
- 结构体字段只增不减（serde 带 `default` 的字段才是可选的；postcard 按序编码，
  因此**新增字段必须追加在末尾并双方同时升级**）；
- 协议不兼容时升 `PROTOCOL_VERSION` 并改管道名前缀，旧主程序会连不上而不是连错。

## 10. helper CLI 与退出码

```text
handpulse-capture-helper [--helper] [--simulate] [--pipe <name>]
                         [--client-timeout <secs>] [--hello-timeout <secs>]
handpulse-capture-helper --echo-test [--duration <secs>] [--quiet] [--pipe <name>]
handpulse-capture-helper --configure-autostart | --remove-autostart
```

- `--simulate`：脚本事件代替真实键鼠（端到端测试/手动演示，不写库、不联网）；
- `--echo-test`：测试客户端，连上 helper 打印帧统计（Phase 3 会被 `CaptureClient` 取代）；
- `--configure-autostart`：注册 `HandPulse-Capture` 计划任务并清理旧任务（一次 UAC）；
- `--remove-autostart`：删除采集组件任务与旧任务（一次 UAC）。

退出码：`0` 正常；`1` 其他错误；`2` 已有实例在运行；`3` 等客户端 / 等 Hello 超时。

权限：**release 的 helper 带 `requireAdministrator` 清单**（直接双击也会提权）；debug 构建
不带清单（否则 `cargo test` 的 bin 测试进程会因 os error 740 起不来），开发时的提权由
主程序的 `runas` / 计划任务完成。

## 11. Phase 3 客户端行为（主程序侧）

- 开关：**release 只有 helper 一条路径**；debug 默认 `local`，`HANDPULSE_CAPTURE_MODE=helper`
  可切到 helper，用于 A/B 对比（release 里 local 代码不参与编译）。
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

### A/B 数据一致性验证步骤

```powershell
cd app
cargo build -p handpulse-capture-helper

# 终端 A：本地模式跑一段时间（默认），记录今日/24H 数字或导出 DB
npm run tauri dev

# 终端 B：helper 模式
$env:HANDPULSE_CAPTURE_MODE = "helper"
.	arget\debug\handpulse-capture-helper.exe --helper
npm run tauri dev   # 另一个终端，环境变量同样设置

# 同一段时间内交替两轮，比较：键盘/鼠标/手柄计数、今天的桶行数、24H 曲线、分享卡导出
```

注意：helper 目前是普通权限（Phase 4 才加管理员清单）；对管理员窗口/全屏游戏的采集要在
Phase 4 验证。

## 12. 与文档 §6 的差异（已确认的实现决策）

1. **序列化选 postcard**（§6.2 要求固定一种），不引入 bincode；
2. **Bucket 传 `PersistBucket` 字节**（含 zstd payload），主程序可以直接复用
   `WriteMsg::Bucket` 写入路径，Phase 3 零改动数据库侧；core 因此保留 `encode`；
3. **endpoint 的 `{sessionId}` = WTS 会话 id**（§6.1 未写明）；
4. **新增 `Ping`/`Pong`/`Ack`/`SetBucketSeconds` 四种消息**：前三个是 §6.3 隐含需要的
   心跳/应答，`SetBucketSeconds` 解决「helper 拿不到数据库设置」的缺口；
5. **ACL 在 Phase 2 就实施**（§6.1 要求，提前落地成本很低）；PID/路径校验仍留 Phase 6；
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
| `handpulse-capture-helper.exe` | release：`requireAdministrator`；debug：无清单 | 计划任务 / `runas` | 只做采集与管道，不联网、不写库 |

主程序 `build.rs` 不再给 release 加管理员清单；helper `build.rs` 用
`/MANIFEST:EMBED` + `/MANIFESTUAC:level='requireAdministrator'` 嵌入（只对 release）。

> 为什么不用 `/MANIFESTINPUT`：link.exe 自动生成的片段里已有
> `requestedExecutionLevel level="asInvoker"`，两份清单合并会报
> `c1010001: Values of attribute "level" not equal`。

### 15.2 启动项

```text
HKCU\Software\Microsoft\Windows\CurrentVersion\Run
  名称：HandPulse
  值：  "<install>\handpulse.exe" --autostart        （普通权限）

计划任务：HandPulse-Capture
  触发器：当前用户登录
  运行级别：HighestAvailable（管理员）
  动作：  "<install>\handpulse-capture-helper.exe" --helper
  其他：  多实例 IgnoreNew、无执行时限（PT0S）、失败 1 分钟后重试 3 次
```

- 首次开启（设置页开关或手动）会调用 `handpulse-capture-helper.exe --configure-autostart`，
  弹**一次** UAC 注册任务；之后登录自启不再弹 UAC；
- 注册时删除旧任务 `HandPulse-Autostart`（旧版“整程序管理员启动”）；helper 每次以管理员
  启动时也会顺手清理一次；
- 主程序启动时执行 `schtasks /Run /TN HandPulse-Capture` 唤醒采集组件；`CaptureClient`
  连接失败时每 10s 重试触发一次（helper 崩溃/任务未启动的恢复路径）；
- 关闭自启：删 HKCU Run + 调 helper `--remove-autostart`（一次 UAC）删任务。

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

Phase 5 待办：sidecar 打包（`bundle.externalBin`）、安装器注册/清理任务与启动项、
首启 UAC 引导、MSI/NSIS 一致性、更新流程。
