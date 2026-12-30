# 0.9.33 候选（轨迹性能优化）审查汇总

- 状态：**修复完成，自动化验证通过，待真机验收**（审查 2026-12-23；修复 2026-12-24；2026-12-30 整理）
- 审查范围：`origin/main`（`681b1d2`）→ 本地 `main`（`5621f05`）的 4 个提交
  - `68141ae` perf(capture,trace)：采集热路径与轨迹直推
  - `4861098` perf(storage,tauri)：轨迹差分压缩、5s 批量落盘、复用 Zstd/读连接
  - `7efe89f` perf(ui)：轨迹页 TypedArray + 双层离屏增量 Canvas、托盘隐藏休眠
  - `5621f05` fix(trace)：去圆点细分/全量重绘、WM_INPUT 预采坐标、单调时间戳、背压回放
- 规模：审查对象为 4 个提交、33 个文件，+3398 / −841；修复后版本号升至 **0.9.33**，真机验收清单见 [16-v0.9.33-acceptance.md](16-v0.9.33-acceptance.md)
- 关联文档：[13-mouse-trajectory.md](13-mouse-trajectory.md)、[08-capture-pipe-protocol.md](08-capture-pipe-protocol.md)、[09-capture-helper-security-audit.md](09-capture-helper-security-audit.md)、[12-capture-privilege-modes.md](12-capture-privilege-modes.md)
- 审查方法：性能 / 安全 / 正确性三路并行审查 + 人工走查；本地 `cargo test -p handpulse-capture-core --lib` 43 项通过；运行期 CPU 采样（见 §4）

---

## 0. 结论摘要

方向正确，采集热路径、存储批处理、前端增量渲染的优化大多真实落地；但存在若干必须先修的问题，且**当前常驻 2% CPU 已定位为一个与本次 4 个提交无关、但位于同一模块的既有缺陷**。

| 级别 | 数量 | 代表问题 |
|---|---|---|
| 高 | 2 | writer 写库失败忙等；raw-input 设备变更重注册自激循环（2% CPU 根因） |
| 中 | 6 | 协议版本未升、敏感前台 50ms 窗口、清轨迹竞态、v2 解码内存放大、实时丢点不补、空闲看门狗重订阅 |
| 中低 | 3 | 单读连接串行化、helper 背压重试、线程降优先级权衡 |
| 低 | 6 | 画布内存/残留、状态“刚刚”、current_app 漏发、文档/版本、v2 魔数碰撞、`max_points` 无上限 |

---

## 1. 性能问题

### 1.1 [高] writer 落盘失败时忙等

- 位置：`app/src-tauri/src/storage/writer.rs:130-160`
- 机制：`flush_pending_trace` 的 `Err` 分支不更新 `pending_since`。下一轮 `timeout = TRACE_BATCH_MAX_DELAY.saturating_sub(pending_since.elapsed())` 算出 0，`recv_timeout(0)` 立即 Timeout，再次 flush、再次压缩并尝试写 SQLite。磁盘满、只读或持续被锁时会空转消耗 CPU。
- 建议：失败后重置 `pending_since` 或做指数退避，并限制重试频率。

### 1.2 [中] 空闲时前端每 2 秒重建一次实时订阅

- 位置：`app/src/ipc/live.ts:64-77`；对照 `app/crates/handpulse-capture-core/src/aggregator.rs:1192-1204`
- 机制：看门狗注释仍假设“Rust 空闲时每 100ms 发空帧”，但本次改动后聚合器仅在 `has_delta` 时发帧。静止可见时 2 秒无帧，看门狗调用 `connect(false)` 重新 `subscribe_live`，空闲期间反复重建订阅。
- 建议：恢复低频心跳帧，或改成不依赖数据帧的显式健康检查。

### 1.3 [中] 轨迹页丢点后不补齐

- 位置：`app/src/pages/TrajectoryPage.tsx:483-486`、`:535-615`；`app/crates/handpulse-capture-helper/src/session.rs:432-433`；`app/crates/handpulse-capture-helper/src/sink.rs:101-135`
- 机制：
  - 加载期间 live 点直接 `return` 丢弃；回放期间不订阅；
  - helper 冷轨迹分片 1.5s/256 点才发，查询只合并 DB + `pending_trace`，页面打开/切换范围时最近 0~1.5s 的点查不到，之后也不补；
  - 实时帧背压时合并上限 512，丢最旧点；前端不再轮询兜底。
- 建议：加载/回放结束/重订阅后做一次 `sinceTs` 对账；加载窗口内先排队；保留低频补拉。

### 1.4 [中低] 单只读连接 + 全局 Mutex 串行化

- 位置：`app/src-tauri/src/storage/mod.rs:82-89`
- 机制：轨迹查询在 `spawn_blocking` 中持锁解码大量 chunk 期间，`get_settings`、`get_trace_enabled`、`set_trace_enabled` 等读操作被阻塞。
- 建议：轨迹查询使用独立连接或小连接池。

### 1.5 [中低] helper 背压重试每 100ms 全量 clone + encode

- 位置：`app/crates/handpulse-capture-helper/src/session.rs:463-502`
- 机制：通道满时把整批点放回缓冲，但 `last_trace` 不更新，下个 100ms tick 再次 `Vec::from(take)` + `points.clone()` + 编码整帧；持续背压下浪费 CPU。
- 建议：失败后退避；直接构造 chunk，避免 clone。

### 1.6 [低中] 采集/写线程降为 below-normal 的权衡

- 位置：`app/crates/handpulse-capture-core/src/aggregator.rs:1428`、`gamepad.rs`、`writer.rs`
- 机制：CPU 饱和时聚合器可能被延后调度，事件队列 `LATENCY_CAP=1024` 开始丢事件；对实时性和统计完整性有影响。
- 建议：实测满负载丢事件率；必要时只降 writer，不降聚合器。

### 1.7 [低] 画布资源与回放成本

- 位置：`app/src/components/TrajectoryCanvas.tsx:318-329`、`:667-679`；`app/src/pages/TrajectoryPage.tsx:326-340`
- 机制：背景层 + 离屏层 + 可见层三块 canvas，`dpr` 最高 2，大屏/4K 内存占用可观；`pruneHeadBefore` 只移动 head 不重绘，离屏层保留旧折线直到压实；回放时 `distanceUpTo` 每进度帧 O(n)。
- 建议：按需分配/释放离屏层；裁剪时同步重绘；距离用增量或缓存。

---

## 2. 安全问题

结论：**无提权或 RCE 级高危**。未新增 IPC 命令、外部执行、网络或文件写入；管道 ACL、客户端校验、4MB 帧长上限、协议握手校验未变；`WM_INPUT` 栈缓冲长度检查完整；轨迹默认关闭、日志不含坐标、分享卡不接入轨迹均保持。

### 2.1 [中] 敏感前台判定 50ms 窗口 + 预采坐标不感知敏感状态

- 位置：`app/crates/handpulse-capture-core/src/foreground.rs:32`、`:163-170`；`windows_raw.rs:530-571`；`aggregator.rs:839`
- 机制：`is_sensitive_foreground()` 改为 50ms 缓存；窗口切换后最多 50ms 内按键可能按非敏感前台计数。`WM_INPUT` 到达时预采光标坐标只检查 `trace_enabled`，不检查敏感/暂停；聚合器在处理时才判定，若滞后到密码管理器失焦后，事件连同敏感窗口期间的坐标一起写入轨迹。
- 建议：在 Raw Input 采样时同步记录敏感/暂停标记，聚合器直接丢弃；不要把敏感判定留到处理时。

### 2.2 [中] 清空轨迹无屏障，已删数据可能复现

- 位置：`app/src-tauri/src/commands/trace.rs:64-77`；`session.rs:463-502`；`writer.rs:99-122`
- 机制：清轨迹走“临时关闭 → 清库 → 立即重开”。helper 控制循环先 Ack 再处理，聚合器下一轮才看到 `false`；本次又把“禁用期间每 500ms 清一次 `trace_buf`”改成只在切换沿清一次，残留点更容易在清库后随重开或迟到 `Trace` 帧落盘。writer 的 `flush_pending_trace` 先克隆再按 `count` 排空，与命令线程 `pending_trace.lock().clear()` 并发时可能误删新点。
- 建议：关闭时带 generation/stop-ack；禁用期间收到 Trace 直接丢弃；清库前排空并确认已停采。

### 2.3 [中] v2 解码内存放大 + 导入校验盲区

- 位置：`app/src-tauri/src/storage/trace.rs:134-148`；`app/src-tauri/src/commands/window.rs:64-109`
- 机制：只校验 `count <= remaining / 3` 就 `Vec::with_capacity(count)`；16MiB 解压上限下可声明约 559 万点，单个 `Vec<TracePoint>` 约 85–90MiB。导入校验只查 SQLite 头、`quick_check`、`bucket/meta` 表和 `user_version`，不检查 trace 表或载荷。
- 建议：给 `count` 设独立上限；解码时流式喂给 `Downsampler`；导入校验增加 trace 结构/可解码性检查；查询时坏块跳过而非整次失败。

### 2.4 [低] `max_points` 无上限

- 位置：`app/src-tauri/src/storage/trace.rs:438`
- 机制：只做 `.max(1)`；传 `u32::MAX` 会禁用降采样，叠加 pending 克隆与单读锁可造成内存/CPU 压力。
- 建议：钳制到 `DEFAULT_MAX_POINTS` 或 200k。

### 2.5 [低] v2 魔数与旧 postcard 载荷可能碰撞

- 位置：`app/src-tauri/src/storage/trace.rs:169-174`
- 机制：用解压后的 `"TR\x02"` 前缀区分新旧格式。旧 postcard `Vec<TracePoint>` 首字节为点数 varint，恰好 84 点时首字节为 `0x54`，后续字节也可能凑出 `0x52 0x02`，被误判为 v2 导致解码失败（概率约 1/16384，仅影响恰好 84 点的旧块）。
- 建议：先尝试 postcard，或使用更长魔数/表级版本列。

---

## 3. 正确性、兼容性与文档

### 3.1 [中高] 协议版本未提升，LiveFrame 线格式已变

- 位置：`app/crates/handpulse-capture-core/src/snapshot.rs:48-52`、`app/crates/handpulse-capture-protocol/src/frame.rs:10`、`app/src-tauri/src/capture_client.rs:429`
- 机制：`LiveFrame` 末尾新增 `trace` 字段，但 `PROTOCOL_VERSION` 仍为 3，握手只校验协议版本。旧 helper（0.9.32，协议 3）与新主程序握手会通过，但旧 helper 的 Live 帧缺少 `trace` 字段，新主程序 `postcard::from_bytes` 失败 → `dispatch` 返回 false → 连接断开/重连。
- 建议：升级 `PROTOCOL_VERSION`（并按 docs/08 同步管道名前缀），或在握手时校验 `helper_version`/`app_version` 并强制重启旧 helper；至少补新旧版本兼容测试。

### 3.2 [低] 实时状态永远显示“刚刚”

- 位置：`app/src/pages/TrajectoryPage.tsx:759-763`；对照 `docs/13-mouse-trajectory.md:258`
- 机制：删除 `fmtAgo`/计时器后没有老化逻辑，无新点时也一直显示“刚刚”。

### 3.3 [低] `has_delta` 不含 `current_app` 变化

- 位置：`app/crates/handpulse-capture-core/src/aggregator.rs:1192-1204`
- 机制：纯切换前台且无输入时不发帧，前端 `currentApp` 保持旧值。

### 3.4 [低] 批量 chunk 的 `start_ts` 覆盖风险

- 位置：`app/src-tauri/src/storage/writer.rs:93-125`
- 机制：每批以首点时间作为 `start_ts` 并 `INSERT OR REPLACE`；相邻两批首点落在同一毫秒（单调时间戳钳制下可能发生）时，后一批会覆盖前一批。

### 3.5 [低] 文档 / 版本未同步

- 版本：`app/package.json`、`app/src-tauri/Cargo.toml`、`app/src-tauri/tauri.conf.json` 均为 0.9.32；`v0.9.32` 标签在 `7dc2f25`，其后已有 5 个提交；CHANGELOG 无这些条目。
- `docs/08`：仍写 LiveFrame 每 100ms 一帧、协议版本 3 不变；任务状态“60 秒缓存”已改为 300s。
- `docs/13`：仍写 500ms 发块、1s 增量拉取；实际为 1.5s/256 点，且 1s 轮询已删除。
- `README.md:95`：“不记录光标轨迹原文”与已实现的可选轨迹功能冲突，应注明默认关闭、仅本地。

### 3.6 [低] 测试缺口

- 已有：v2 codec 往返/边界、解压炸弹、pending 合并排序去重、批量写、空闲 flush、采样节流、整数距离。
- 缺少：writer 失败重试、helper 1.5s/256 背压回放、协议兼容、WM_INPUT 预采/时钟锚点、前端看门狗/Canvas/清库竞态、设备变更重注册循环回归测试。

---

## 4. 专项：常驻 2% CPU 的根因（已定位）

### 4.1 观测

- 时间：2026-12-23 11:20–11:30；机器 28 个逻辑核。
- 进程：`handpulse-capture-helper.exe`（pid 13948，9:28:30 启动，管理员计划任务）累计 CPU 4677s → 5047s；10 秒采样增量 5.81s ≈ **58% 单核**（28 核下 Task Manager 约 2%）。
- 线程：`hp-raw-input`（TID 34304）占绝大部分 CPU；`hp-aggregator`、`hp-pipe-writer`、`hp-gamepad`、`hp-helper-state` 均在 Wait。
- 排除输入洪峰：光标静止 20 秒（80 次采样 0 次变化）；独立 Raw Input 计数器 5 秒内 **0 个 WM_INPUT**；前台窗口 5 秒内 0 次变化；`meta.trace_enabled=0`，轨迹优化路径未启用。

### 4.2 复现

用独立 C# 窗口做对照实验：

1. 以 `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY` 注册鼠标/键盘，**只注册一次**：5 秒内收到 **16 个 `WM_INPUT_DEVICE_CHANGE`（0xFE）**，随后安静。
2. 在 `WM_INPUT_DEVICE_CHANGE` 处理中再次调用 `RegisterRawInputDevices`：消息循环无法排空（测试超过 60 秒未结束，被迫终止）。
3. 去掉 `RIDEV_DEVNOTIFY` 后同样安静。

### 4.3 根因

`app/crates/handpulse-capture-core/src/windows_raw.rs:105-119` 的窗口过程：

```rust
WM_DISPLAYCHANGE | WM_INPUT_DEVICE_CHANGE => {
    ...
    register(hwnd)   // 每次设备变更都重新注册
}
```

而 `register()`（同文件 `:248-262`）使用 `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY` 注册。注册动作本身会为现有设备产生一批 `WM_INPUT_DEVICE_CHANGE` 通知；处理器又再次注册 → 形成**自激消息循环**。这解释了：无输入、无前台切换、无轨迹记录时，`hp-raw-input` 仍持续运行。

该逻辑由 `2430be8`（2026-12-12，v0.9.32）引入，**不是本次 4 个未推送提交引入**；但它就在本次性能优化涉及的同一模块内，应一并修复。

### 4.4 修复方向

- 不要在 `WM_INPUT_DEVICE_CHANGE` 中同步无限重注册。`RIDEV_INPUTSINK` 注册本身对后续设备持续生效，通常无需重注册；
- 若必须保留“设备热插拔后重注册”，做去抖/冷却（例如仅当距上次注册 ≥ 1–2 秒，或只对真实 arrival/removal 触发），并避免重注册再触发自身；
- `WM_DISPLAYCHANGE` 保留 `invalidate_display_metrics()` 与（必要时）一次重注册；
- 增加回归测试/诊断：设备变更后 raw-input 线程应回到 `GetMessage` 阻塞，而不是持续 Running。

---

## 5. 建议修复顺序

1. **P0**：§1.1 writer 忙等；§4 raw-input 自激循环；§3.1 协议版本/版本校验；§2.1 敏感状态随事件传递；§2.2 清轨迹屏障。
2. **P1**：§1.2 看门狗；§1.3 轨迹对账；§2.3 解码点数上限与导入校验；§2.4 `max_points` 钳制；§1.4 读连接池化。
3. **P2**：§1.5/§1.6/§1.7 性能细节；§3.2–§3.4 正确性；§3.5 文档/版本；§3.6 补测试。

---

## 6. 验证记录

### 6.1 审查阶段（2026-12-23）

- `cargo test -p handpulse-capture-core --lib`：**43 passed, 0 failed**。
- `cargo test -p handpulse-capture-core --lib trace::tests`：5 passed。
- 当时未运行：`src-tauri` 存储/命令测试、helper 集成测试、前端（当时无测试基建）。
- 当时待办：补跑全工作区测试与 clippy，并做“旧 helper + 新主程序”升级验证与 30 分钟空载 CPU 采样。

### 6.2 修复后（2026-12-30 整理提交前复跑）

- `cargo test --workspace`：**213 passed, 0 failed**（含 `src-tauri` 107、capture-core 47、helper 单测 19、helper 主程序 6、e2e 10、ipc 4 + pipe 集成 6、protocol 14）。
- `cargo clippy --workspace --all-targets -- -D warnings`：通过。
- `npm run test:frontend`：**6 passed, 0 failed**（轨迹缓冲追加、去重合并、裁剪、点数上限、清空）。
- `npm run build`：通过（`tsc && vite build`）。
- `git diff --check`：通过。
- **真机验收尚未执行**：30 分钟空载 CPU 采样、0.9.32 → 0.9.33 覆盖安装升级与同版本 helper 校验、轨迹页实际操作仍待人工完成，步骤见 [16-v0.9.33-acceptance.md](16-v0.9.33-acceptance.md)。自动化测试和前端构建通过不等于真机验收通过。
