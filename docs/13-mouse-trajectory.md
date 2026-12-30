# 鼠标移动热力图栅格化 + 轨迹记录（POC）

- 状态：**已实现（待真机手动验证 + 发布确认）**
- 分支：`feature/mouse-trajectory`
- 基线：`main` @ `723e10d`（0.9.29 已发布）
- 目标版本：`0.9.30`
- 关联：[docs/12](12-capture-privilege-modes.md)、[docs/08](08-capture-pipe-protocol.md)、[docs/09](09-capture-helper-security-audit.md)

---

## 1. 背景与目标

现状（0.9.29）：

- 移动距离：Raw Input 相对增量 `hypot(dx,dy)` 累加；
- 移动热力图：最多每 **50ms** 采一次 `GetCursorPos()`，落到 32×18 网格计数；
- 因此快速移动只有零星几个格子有数，看起来像断线。

本次两项功能：

- **A. 线段栅格化**：相邻两个采样点之间按直线补齐经过的格子（Bresenham），
  快速横扫在热力图上变成连续线；不新增隐私数据、不改数据库 schema。
- **B. 轨迹记录（POC，可选）**：用户显式开启后，按事件抽稀记录光标屏幕坐标+时间，
  通过命名管道送到主程序，写入本地 SQLite；新增「轨迹」页面支持查看与回放。
  默认关闭；只本地存储；随保留期清理；不参与分享卡。

## 2. A：线段栅格化

- 位置：`handpulse-capture-core::aggregator` 的移动热力采样分支。
- 纯函数：
  ```rust
  /// 32×18 网格上，从 a 到 b 的直线经过的格子（含两端，Bresenham）。
  pub fn grid_line(a: (u8, u8), b: (u8, u8)) -> Vec<(u8, u8)>
  ```
- 当前采样点 `cell` 与上一次 `last_move_cell` 连线 → 逐格 `+1`（主屏 `move_grid` 与
  前台窗口 `app move grid` 各自同一逻辑）；
- 首次采样只记单格；同一格重复不特殊处理（计数语义 = 路径经过次数）；
- 不回溯历史数据；点击热力图不变；
- 单测：水平/垂直/对角线/端点相同/45° 外斜率。

## 3. B：轨迹记录（协议/采集/存储）

### 3.1 数据结构（`handpulse-capture-core::trace`）

```rust
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct TracePoint {
    /// epoch 毫秒
    pub ts: i64,
    /// 虚拟桌面屏幕坐标（可能为负）
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TraceChunk {
    /// 本块第一个点的时间（落库主键/范围索引）
    pub start_ts: i64,
    pub points: Vec<TracePoint>,
}

pub trait TraceSink: Send + Sync {
    fn send(&self, chunk: TraceChunk) -> bool;
}
```

### 3.2 采集（helper 侧）

- `Shared` 新增 `trace_enabled: AtomicBool`（默认 false）、
  `trace_buf: Mutex<Vec<TracePoint>>`（上限 4096 点，超限丢弃最旧并计数）。
- `RawEvent::Move` 处理时若开启：
  - 抽稀：距上次采样 ≥ 8ms 或光标移动 ≥ 4px 才取点；
  - 取 `GetCursorPos()`（虚拟桌面坐标），写入 `trace_buf`；
  - `AbsoluteMove`/相对移动都走同一路径（绝对坐标已能取到光标位置）；
- helper 会话控制循环（约 100ms tick）把 `trace_buf` 抽空，非空则通过出站队列发送
  `HelperMessage::Trace(TraceChunk)`；未连接/未开启时丢弃（不无限缓存）。
- 通道断开时清空缓冲；关闭开关时丢弃缓冲。

### 3.3 管道协议（`handpulse-capture-protocol`）

- `PROTOCOL_VERSION` 2 → **3**（主程序与 helper 必须同版本，已有约束）。
- 追加（只追加，不改旧编号）：
  - `Kind::Trace = <next>`（helper→main，`TraceChunk`）；
  - `Kind::SetTraceEnabled = <next>`（main→helper，
    `SetTraceEnabled { request_id, enabled }`，带 Ack）。
- 协议文档 docs/08 同步更新。

### 3.4 主程序侧

- `CaptureClient` 增加 `trace_sink: Option<Arc<dyn TraceSink>>`，`Trace` 消息 →
  `trace_sink.send(chunk)`（发送失败计数丢弃，不影响采集）；
- 握手成功后按本地设置发送 `SetTraceEnabled`；设置页切换时通过
  `client.set_trace_enabled(enabled)` 发命令并等 Ack；
- `CaptureHandle` 新增 `set_trace_enabled`，把开关持久化到 DB meta 并在连接后同步给 helper。

### 3.5 存储（SQLite）

- schema `user_version` 0/1 → **2**，新增：
  ```sql
  CREATE TABLE IF NOT EXISTS trace_chunk (
    start_ts INTEGER PRIMARY KEY,
    end_ts   INTEGER NOT NULL,
    points   BLOB NOT NULL           -- zstd(postcard(Vec<TracePoint>))
  );
  CREATE INDEX IF NOT EXISTS idx_trace_chunk_ts ON trace_chunk(start_ts);
  ```
- 写入：`WriteMsg::Trace(TraceChunk)` → 编码 → `INSERT OR REPLACE`；
- 保留期：与现有 retentionDays 一致，`purge` 时删 `end_ts < cutoff`；
- 清空全部数据：同时删 `trace_chunk`；
- 编码/解码、范围查询、降采样放在 `storage/trace.rs`；
- 单测：编解码往返、范围/顺序、降采样、retention、clear、迁移到 v2 可重入。

### 3.6 IPC 命令（主程序）

```rust
get_trace_enabled() -> bool
set_trace_enabled(enabled: bool) -> bool            // 写 meta + 同步 helper + 立即生效
get_trajectory(start_ts: i64, end_ts: i64, max_points: Option<u32>) -> TrajectoryView
clear_trajectory() -> ()
```

```ts
interface TracePoint { ts: number; x: number; y: number }
interface TrajectoryView {
  points: TracePoint[];   // 已按 ts 升序
  truncated: boolean;     // 因 max_points 降采样
  startTs: number | null;
  endTs: number | null;
}
```

- 查询上限：默认 200_000 点，超出按步长抽稀并 `truncated=true`；
- 只返回请求范围的 chunk，避免一次解码整库。

### 3.7 UI

- 设置页「采集」组新增开关「记录鼠标轨迹（实验）」：
  - 默认关闭；提示「会记录光标位置与时间，仅存本机，不参与分享卡；随保留期清理」；
  - 关闭时提示「会删除已有轨迹数据」或提供单独「清除轨迹」按钮（二选一，实现时确定；
    默认：关闭开关不清历史，旁边提供「清除轨迹数据」按钮）。
- 新增左侧导航「轨迹」页：
  - 时间范围：今日 / 7 天 / 30 天；
  - Canvas 画板：按时间着色折线、起终点标记；支持缩放（滚轮）与拖动平移；
  - 回放：按时间轴播放/暂停/进度拖动；
  - 空态：未开启 → 引导去设置；已开启但无数据 → 「移动鼠标后回来查看」；
  - 统计：点数、时段、估算距离。
- 不进入分享卡；不改变现有统计口径。

## 4. 隐私与安全

- 轨迹默认关闭，只有用户显式开启才采集；关闭后 helper 不再取点；
- 数据只写本地 SQLite，不联网、不进入分享卡/导出（POC 阶段）；
- 随 retentionDays 清理；「清空全部数据」一并删除；
- 日志不记录轨迹坐标；
- helper 仍然不直接写数据库/文件，轨迹通过既有命名管道交给主程序。

## 5. 测试计划

自动：

- core：`grid_line` 单元测试；轨迹抽稀/缓冲（可测纯函数）；
- protocol：新消息 kind 往返、版本不匹配；
- storage：schema v2 迁移（v0→v2、v1→v2、重复迁移）、轨迹 chunk 编解码/范围查询/
  降采样/保留期/清空；
- client：Trace 消息转发到 sink、SetTraceEnabled ack；
- helper e2e：开启轨迹后模拟移动 → 收到 Trace chunk（`--simulate` 脚本无真实光标，
  用可控 `TraceChunk` 直接验证协议/落库链路，真机手测见下）。

手动：

- 开启开关 → 移动鼠标 → 轨迹页出现曲线；回放正常；
- 关闭开关 → 不再产生新数据（旧数据保留）；
- 清空全部数据 → 轨迹同时清空；
- 保留期缩短后历史轨迹被清理；
- 普通/完整采集模式切换后轨迹继续记录。

## 6. 风险与限制

- **全屏独占游戏**锁/隐藏光标：`GetCursorPos` 不跟随游戏内视角，轨迹只反映桌面光标；
- 多显示器 / DPI 缩放：存虚拟桌面物理坐标；回放按当前屏幕布局绘制，显示器布局变化后历史轨迹
  可能偏移（POC 不记录布局快照）；
- 高刷新率鼠标：8ms/4px 抽稀后约 100–200 点/秒，8 小时仍可达数 MB；POC 用 zstd +
  200k 点查询上限控制内存，后续再评估分段/简化；
- 隐私：轨迹是位置+时间数据，产品文案、默认关闭、清理入口必须完整；
- 协议升 v3：主程序与 helper 必须同版本（0.9.30 起）。

## 7. 代码落点（并行分工）

| 范围 | 文件 | 负责 |
|---|---|---|
| A 栅格化 + 轨迹采集/协议/客户端 | `crates/handpulse-capture-core/src/{aggregator.rs,trace.rs,state.rs,lib.rs}`、`crates/handpulse-capture-protocol/src/{frame.rs,messages.rs}`、`crates/handpulse-capture-helper/src/session.rs`、`src-tauri/src/{capture_client.rs,capture/mod.rs,lib.rs}` | Lead |
| 存储 + 查询 + IPC 命令 | `src-tauri/src/storage/{schema.rs,writer.rs,trace.rs}`、`src-tauri/src/commands/{trace.rs,mod.rs}` | trace-storage |
| 前端页面/设置/IPC | `app/src/**` | trace-ui |

## 8. 实施记录（0.9.30）

### 8.1 代码落点

| 层 | 文件 | 内容 |
|---|---|---|
| core | `crates/handpulse-capture-core/src/{trace.rs,aggregator.rs,state.rs,windows_raw.rs,lib.rs}` | `TracePoint/TraceChunk/TraceSink`、`trace_should_sample`、`grid_line`；`Shared` 轨迹开关/缓冲；50ms 采样点之间线段补格；`cursor_pos()` |
| protocol | `crates/handpulse-capture-protocol/src/{frame.rs,messages.rs,lib.rs}` | `PROTOCOL_VERSION=6`（0.9.30 为 3；0.9.33 为 4；Phase 1 为 5；Phase 2 起为 6）；`Kind::Trace(21)` / `Kind::SetTraceEnabled(22)`；`HelperMessage::Trace`、`ClientMessage::SetTraceEnabled` |
| helper | `crates/handpulse-capture-helper/src/{session.rs,outbound.rs,echo_client.rs,main.rs}` | 控制循环处理开关并 Ack；StateTicker 冷分片（0.9.30 为每 500ms，0.9.33 起为 1.5s/256 点，背压回放）；退出前 flush；echo 统计轨迹点 |
| client | `src-tauri/src/capture_client.rs` | 轨迹 sink 转发、握手同步开关、`set_trace_enabled` 控制命令 |
| capture | `src-tauri/src/capture/mod.rs` | `WriterTraceSink`、启动时读持久化开关、`sync_trace_enabled` |
| storage | `src-tauri/src/storage/{schema.rs,trace.rs,writer.rs,mod.rs}` | schema v2（`trace_chunk`）；postcard+zstd 编解码；范围查询/流式降采样；保留期与清空；开关 meta |
| commands | `src-tauri/src/commands/trace.rs` + `lib.rs` | 4 个 IPC 命令注册 |
| frontend | `app/src/{ipc,app,shell,pages,components,styles}` | 轨迹页/画布/回放、设置开关与清除、路由/导航/范围 |

### 8.2 实现决定

- 查询区间为**闭区间** `[startTs, endTs]`（与 docs 本文件一致；相邻范围边界点可能重复取一次，画线无影响）；
- 保留期清理覆盖全部三个入口（启动、hourly、显式 Purge），即 `purge_all = purge_tx + trace::purge_before`；
- `postcard` 显式声明 `features = ["use-std"]`，不依赖 protocol 的 feature unification；
- `trace_enabled` 写入不 bump `data_version`（避免默认关闭时全页重取）；轨迹页进入/范围变化时自行拉取；
- `get_trajectory` 为 async + `spawn_blocking`，避免 30 天范围阻塞主线程；
- 关闭开关**不删除**历史轨迹（设置页单独「清除轨迹数据」），符合隐私预期；
- 轨迹帧走非关键通道：队列满丢弃，不影响采集；helper 退出前 flush 最后一块。

### 8.3 自动测试

`cargo test --workspace`：**172 passed / 0 failed**

- core 36：`grid_line` 4 项、`trace_should_sample`/`TraceChunk` 5 项、开启/默认关闭时 aggregator 采样入缓冲 2 项，其余原有；
- protocol 13：新增 `Trace` / `SetTraceEnabled` 往返；
- helper 15 + e2e 7（新增开启轨迹后收到 Trace 帧）+ ipc 6 + 其它；
- src-tauri 83：schema v1→v2 迁移/补表、trace 编解码/范围/跨 chunk/降采样/retention/clear/开关、`sinceTs` 增量查询、`get_monitor_layout` 布局自检、
  writer 清空含轨迹、client Trace 转发到 sink；
- `cargo clippy --workspace --all-targets -- -D warnings` 通过；`cargo fmt --all` 干净；
- `npm run build`（tsc + vite）通过。

### 8.4 手动验证（待做）

1. 设置页开启「记录鼠标轨迹（实验）」→ 移动鼠标 → 打开「轨迹」页看折线与回放；
2. 快速横扫一段距离 → 移动热力图应为连续线（线段栅格化）；
3. 关闭开关 → 不再新增点；「清除轨迹数据」→ 只清轨迹、其它统计不变；
4. 0.9.29 库升级后旧数据/分享卡正常，schema 显示 v2；
5. 普通 / 完整采集两种模式下各验证一次。




## 9. 0.9.31 修复（用户实测反馈）

问题：

1. 轨迹画布可拖拽缩放，但看不到屏幕大小/边界，容易拖丢；
2. 页面不实时、卡顿：右侧「实时帧/秒」会掉到 9，轨迹不会自动刷新。

修复：

- **屏幕边界**：新增 `get_monitor_layout`（`EnumDisplayMonitors` + 虚拟桌面指标，返回虚拟桌面与每台显示器矩形）。
  画布绘制虚拟桌面外框、每块显示器矩形（主屏高亮）、尺寸标注，屏幕外区域压暗；
  fit 使用「屏幕范围 ∪ 轨迹包围盒」，新增「适配内容 / 适配屏幕」；拖拽/缩放 clamp，屏幕范围至少保留
  12%（最多 80px）可见。
- **准实时刷新**：页面可见、轨迹开启、未回放时每 **1s** 增量拉取（`sinceTs` = 最后一点 ts），append 后
  不重置缩放；空增量只更新时间，不覆盖 span；`visibilitychange` 隐藏暂停、恢复立即补拉；
  状态显示「实时 · 刚刚/N 秒前」，回放时显示「回放中 · 暂停实时刷新」。
- **卡顿**：
  - 初始查询上限 60k 点；绘制超过 20k 段按 stride 抽稀；点数 ≤1500 才画点；相同视图/进度跳过重绘；
  - 回放 progress 提交限制 ~30fps（33ms）；
  - 采集端 `GetCursorPos` 前先过 8ms 时间闸门（1kHz 鼠标下从每事件一次降到 ~125 次/秒）；
  - 增量查询只解码 `end_ts > sinceTs` 的 chunk。
- 自动测试：新增 `sinceTs` 增量查询、显示器布局自检；workspace 172 passed。

已知限制不变：全屏独占游戏锁光标、多屏/DPI 变化后历史回放可能偏移；轨迹页的「实时」是 1s 级准实时。

## 10. 0.9.32 修复：轨迹坐标与显示器边界对齐

- **根因**：主程序是 Per-Monitor V2 DPI 感知，而 helper 是 DPI-unaware。
  `GetCursorPos` / `GetSystemMetrics` 在 DPI-unaware 进程里返回被 Windows 缩放过的**逻辑坐标**，
  `get_monitor_layout`（主程序）返回**物理像素**；两者在高 DPI/多屏下按系统缩放比例错位。
- **修复**：helper 启动最早处调用
  `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`，
  之后轨迹点、绝对坐标换算、移动热力网格全部统一为物理像素。
- **旧数据**：0.9.31 及以前的实验轨迹是逻辑坐标，无法可靠还原（多屏缩放不一致）。
  首次启动 0.9.32 会清空一次 `trace_chunk` 并写入 `meta.trace_space=physical`；
  按键/点击/距离等其它统计不受影响。之后记录的轨迹与显示器边界一致。
- **回归**：新增 e2e 测试，启动真实 helper 进程并断言其 DPI awareness = 2（Per-Monitor）；
  新增 storage 单测覆盖一次性清空与标记。
- **帧率说明**：有输入时 LiveFrame 为 20ms/帧（最高约 50Hz）；0.9.33 起空闲改为 1s 一个心跳帧。
  9–10 属正常窗口计数抖动，不代表采集卡顿；检查器已加说明。轨迹记录只在开启时每 8ms/4px 取一个点、
  0.9.33 起冷分片每 1.5s/256 点发一块，和帧率下降无直接关系。

## 11. 0.9.33 修复：性能优化回归与轨迹一致性

- **协议升到 v4（管道前缀 `handpulse-capture-v2-`）**：`LiveFrame` 末尾新增实时轨迹字段 `trace`，
  旧 helper 与新主程序不会再握手后反复解码失败；升级需安装同版本包。
- **冷轨迹分片**：helper 状态线程攒满 **256 点或 1.5s** 发一个 `TraceChunk`（切换关闭时先清空缓冲并
  等待聚合器/状态线程确认停止屏障再 Ack）；实时点通过 `LiveFrame.trace` 直推，端到端 < 20ms。
- **已移除 1s 轮询**：轨迹页仅在激活/切换范围/清空时做一次历史加载；实时态走 `liveStore` 直推。
  加载、回放结束、重新订阅、隐藏恢复可见后各做一次 `sinceTs` 对账，并保留 **每 5s 低频补拉**
  兜底（覆盖实时帧背压丢点、管道抖动）；加载/回放/对账期间的实时点先排队后合入，不再直接丢弃。
- **清空轨迹屏障**：清库前先关闭 helper 采集并等待停采 Ack，禁用期间到达的 Trace 帧在主程序直接丢弃；
  未落盘缓冲按 generation 只删除快照前缀，清库后不会复现旧点。
- **状态显示**：实时状态恢复老化显示「刚刚 / N 秒前」（每秒刷新）；回放/同步中/已关闭保持原状态文案。
- **回放与画布**：回放距离改为前缀和 O(1) 查询；缓冲区头部被裁剪时离屏层全量重绘清除旧折线；
  窗口隐藏时释放离屏/背景 canvas 位图，恢复可见时重建重绘。
- **隐私判定**：隐私屏蔽在 Raw Input/钩子事件到达瞬间判定并随事件传递；敏感窗口/暂停期间的
  按键与坐标（含 WM_INPUT 预采）不会进入统计或轨迹。
