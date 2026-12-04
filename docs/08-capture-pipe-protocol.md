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
  ── SessionSnapshot + CaptureStats ─────►
  ── LiveFrame … ────────────────────────►
  ── CaptureStats（1s） ─────────────────►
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
```

- `--simulate`：脚本事件代替真实键鼠（端到端测试/手动演示，不写库、不联网）；
- `--echo-test`：测试客户端，连上 helper 打印帧统计（Phase 3 会被 `CaptureClient` 取代）。

退出码：`0` 正常；`1` 其他错误；`2` 已有实例在运行；`3` 等客户端 / 等 Hello 超时。

## 11. 与文档 §6 的差异（已确认的实现决策）

1. **序列化选 postcard**（§6.2 要求固定一种），不引入 bincode；
2. **Bucket 传 `PersistBucket` 字节**（含 zstd payload），主程序可以直接复用
   `WriteMsg::Bucket` 写入路径，Phase 3 零改动数据库侧；core 因此保留 `encode`；
3. **endpoint 的 `{sessionId}` = WTS 会话 id**（§6.1 未写明）；
4. **新增 `Ping`/`Pong`/`Ack`/`SetBucketSeconds` 四种消息**：前三个是 §6.3 隐含需要的
   心跳/应答，`SetBucketSeconds` 解决「helper 拿不到数据库设置」的缺口；
5. **ACL 在 Phase 2 就实施**（§6.1 要求，提前落地成本很低）；PID/路径校验仍留 Phase 6；
6. 协议 crate 独立于 helper：Phase 3 的 `CaptureClient` 复用同一份消息定义，避免两端漂移。

## 12. 测试覆盖

| 层 | 用例 |
|---|---|
| `handpulse-capture-protocol`（13） | 帧往返、magic/version/kind/长度校验、超长帧先拒绝、分片/粘包、尾随字节、全部消息往返、方向错误、Bucket payload 仍可被 storage 解码 |
| `handpulse-capture-ipc`（10） | ACL 构造与用户 SID、会话 id、真实管道往返、1 MB 大帧、连接超时、accept 超时、单实例、对端关闭、读超时 |
| `handpulse-capture-helper`（11） | sink 语义（桶失败/实时帧丢弃仍保订阅）、模拟脚本合法、握手、ResetSession 出桶 + ack、Shutdown flush 当前桶、版本不匹配、Hello 超时、无客户端退出、心跳超时、单实例拒绝 |

手动双进程验证（`--simulate` + `--echo-test`）已跑通：37 个 LiveFrame、2 个 Bucket
（Kb actions=4 / Mouse actions=3）、Pong、Shutdown ack，helper 退出码 0。

## 13. Phase 3 接入清单（备忘）

1. `src-tauri/src/capture_client/{mod,protocol,pipe,snapshot}.rs`：复用本 crate 的
   `PipeConnection`/`FrameReader`/`FrameWriter` 与消息枚举；
2. `CaptureClient`：连接、重连（500ms 退避）、缓存 Stats/Snapshot、控制命令 + ack 等待、
   LiveFrame 转发到现有 Tauri `Channel`；
3. 握手后立刻发 `SetBucketSeconds`（来自设置），并 `RequestSnapshot`；
4. 主程序 `Bucket` → 现有 `WriteMsg::Bucket`，按 `(session_id, ts, device)` 去重；
5. `get_capture_stats` / `get_session_summary` / `get_gamepad_state` 改为读 client 缓存；
6. 保留主程序本地采集路径的开关（Phase 3 用于 A/B 验证，Phase 4 删除）。
