# HandPulse 采集进程拆分实施方案（Capture Helper）

- 状态：可实施（待新对话按阶段执行）
- 基线版本：`v0.9.25`
- 目标分支：`feature/capture-helper`
- 预计改动范围：Tauri 主程序、Rust 采集层、安装包、更新流程
- 不包含：数据集采集、UI 视觉改版、跨平台

---

## 0. 新对话启动指令

新对话请先执行：

```powershell
cd "D:\Code\壳隐\HandPulse"
git fetch --tags
git switch -c feature/capture-helper v0.9.25
```

然后严格按照本文档的 Phase 0 → Phase 6 推进。

第一条回复只做三件事：

1. 阅读本文档和现有 `capture` / `storage` / `commands` 代码；
2. 确认当前基线与 `v0.9.25` 一致；
3. 给出 Phase 1 的具体文件改动清单，不先写代码。

如果 `v0.9.25` tag 尚不存在，停止实施并询问用户；不要从 `main` 或 `0.9.24` 直接开工。

---

## 1. 目标

把当前“整个 HandPulse 以管理员权限运行”的架构拆成：

```text
普通权限主程序（UI / 数据库 / 更新 / 托盘）
        ↔ 命名管道
管理员权限采集组件（Raw Input / 钩子 / 前台识别 / 聚合）
```

核心目标：

- 登录 Windows 后自动启动，**不反复弹 UAC**；
- UI、WebView、更新器、分享卡不再拥有管理员权限；
- 高权限进程只做采集，不联网、不写数据库、不执行外部命令；
- 现有数据库、页面、24H、分享卡、更新功能保持不变；
- 安装/卸载能正确注册和清理计划任务。

## 2. 非目标

本方案不做：

- 数据集采集；
- 把采集组件做成 Windows 服务（Session 0 拿不到交互桌面输入）；
- 跨平台；
- 改变现有统计口径或数据库 schema；
- 重写前端页面；
- 在本次改造中引入远程通信或云端。

---

## 3. 当前架构（基线）

当前 `app/src-tauri` 是单个 Tauri 应用，正式版整体使用管理员清单：

```text
handpulse.exe（管理员）
├─ React UI / WebView
├─ capture
│  ├─ windows_raw
│  ├─ keyboard_hook
│  ├─ mouse_hook
│  ├─ gamepad
│  ├─ foreground
│  ├─ keymap
│  └─ aggregator
├─ storage（SQLite writer/query）
├─ commands
├─ 托盘 / 更新 / 分享卡
└─ 整机开机自启任务（当前实现）
```

关键耦合：

- `CaptureHandle` 同时持有 `Shared`、`Db`、`Writer`、采集线程和统计状态；
- `Aggregator` 直接依赖 `storage::writer::WriteMsg`，关闭桶时直接投递 SQLite 写入；
- `foreground` 是进程内全局状态；
- `get_capture_stats` / `get_session_summary` 直接读取 `state.shared`；
- `build.rs` 在 `PROFILE=release` 时给整个应用加 `requireAdministrator` 清单；
- 当前自动启动通过 `HandPulse-Autostart` 任务启动整个应用。

本次拆分需要先解耦这些关系。

---

## 4. 目标架构

```text
HandPulse.exe（asInvoker，普通权限）
├─ React / Tauri / WebView
├─ SQLite writer/query
├─ 分享卡、更新、托盘、设置
├─ CaptureClient（IPC 客户端 + 本地快照缓存）
└─ 启动/停止/重连采集组件
          ▲
          │ 命名管道，长度前缀二进制协议
          ▼
handpulse-capture.exe（requireAdministrator，隐藏）
├─ Raw Input
├─ 键盘 / 鼠标低级钩子
├─ 前台窗口 exe 识别
├─ keymap
├─ aggregator
├─ gamepad（XInput）
└─ PipeServer
```

### 4.1 进程职责

| 能力 | 主程序 | 采集组件 |
|---|---|---|
| UI / 页面 | 是 | 否 |
| SQLite 写入/查询 | 是 | 否 |
| 自动更新 | 是 | 否 |
| 托盘 | 是 | 否 |
| 分享卡 / 文件保存 | 是 | 否 |
| Raw Input / 键鼠钩子 | 否 | 是 |
| 前台窗口 exe 识别 | 否 | 是 |
| 键盘/鼠标/手柄聚合 | 否 | 是 |
| 实时帧 | 转发到前端 | 生成 |
| 数据桶 | 写入数据库 | 生成并通过管道发送 |

### 4.2 决策

- **采集组件拥有聚合器**，主程序只负责写库，减少高频鼠标事件跨进程；
- **手柄也放进采集组件**，因为它参与同一套 `RawEvent` / 聚合器，统一时间线更简单；
- 主程序不保留本地 Raw Input 采集路径，避免 release 误用管理员权限；
- 采集组件不链接 Tauri、不加载 WebView、不访问网络。

---

## 5. 权限与启动模型

### 5.1 清单

- `handpulse.exe`：`asInvoker`，普通权限；
- `handpulse-capture.exe`：`requireAdministrator`，管理员权限。

主程序 `build.rs` 不再对 release 应用管理员清单；管理员清单只属于采集组件自己的构建目标。

### 5.2 启动项

```text
HKCU\Software\Microsoft\Windows\CurrentVersion\Run
  名称：HandPulse
  值："<install>\handpulse.exe" --autostart

计划任务
  名称：HandPulse-Capture
  触发器：当前用户登录
  运行级别：HighestAvailable
  动作："<install>\handpulse-capture.exe" --helper
```

主程序用 `--autostart` 启动时隐藏到托盘；手动启动显示主窗口。

### 5.3 启动顺序

```text
用户登录
├─ 主程序（普通权限）启动，隐藏
└─ Capture 任务（管理员）启动，隐藏

主程序启动后连接命名管道：
  连上 → 工作
  连不上 → 每秒重试，UI 显示“采集组件启动中”
```

允许两边任意先启动，不能依赖固定顺序。

### 5.4 手动启动主程序时

```text
主程序连接 Capture
→ 没有运行：
  1. 尝试触发已注册的 HandPulse-Capture 计划任务
  2. 任务不存在/无权限：提示用户启用采集组件
  3. 用户确认后，以 UAC 运行采集组件的配置模式，注册任务并启动
```

不要从普通权限主程序直接 `CreateProcess` 管理员采集组件；那会弹 UAC。

### 5.5 退出与异常

- 主程序“关闭到托盘”：主程序继续运行，Capture 继续运行；
- 主程序“退出”：通过 IPC 发送 `Shutdown`，Capture 关闭当前桶、退出；
- 主程序崩溃：Capture 检测管道断开，flush 后 10 秒内退出；
- Capture 崩溃：主程序显示“采集中断”，尝试通过计划任务重启；
- 主程序重连后，按 `(session_id, bucket_ts, device)` 去重，避免重复写桶。

---

## 6. 命名管道协议

### 6.1 endpoint 与安全

```text
\\.\pipe\handpulse-capture-v1-{sessionId}
```

要求：

- 只允许当前用户、Administrators、SYSTEM；
- `PIPE_REJECT_REMOTE_CLIENTS`；
- 单实例；
- 客户端连接后通过 `GetNamedPipeClientProcessId` 获取 PID；
- 校验客户端可执行文件路径是安装目录下的 `handpulse.exe`；
- 可选：校验 Authenticode 签名；
- 超时、最大帧大小、协议版本不匹配直接拒绝。

不要使用本地 HTTP；不要绑定 TCP。

### 6.2 帧格式

```text
magic:   4 bytes  "HPCP"
version: u16
kind:    u16
length:  u32
payload: bincode/postcard 序列化数据
```

实现时选择一种二进制序列化库并固定版本，不在协议中使用 JSON。

限制：

- 单帧最大 4 MB；
- 连接后 3 秒内必须完成 Hello；
- 2 秒心跳，5 秒无心跳视为断开。

### 6.3 消息

Helper → Main：

```text
HelperHello {
  protocol: u16,
  helper_version: String,
  helper_pid: u32,
  elevated: bool
}

CaptureStats(CaptureStats)
SessionSnapshot(SessionSnapshot)
LiveFrame(LiveFrame)
Bucket(PersistBucket)
Error { code: String, message: String }
```

Main → Helper：

```text
ClientHello {
  protocol: u16,
  app_version: String,
  client_pid: u32
}

SetPaused { paused: bool }

SetForegroundEnabled { enabled: bool }

ResetSession

RequestSnapshot

Shutdown
```

控制命令带请求 id 和 ack，避免 UI 只在本地改状态、实际采集没变。

### 6.4 背压与重连

- Helper 内部使用有界队列；
- 管道断开时最多保留当前桶和最近一个完整桶，不无限增长；
- 主程序重连后先 `RequestSnapshot`，再恢复实时流；
- 主程序使用 `(session_id, ts, device)` 去重；
- Helper 不能把“未连接”当成持续采集并无限缓存。

---

## 7. 数据与存储

### 7.1 数据流

```text
RawEvent
→ Aggregator
→ PersistBucket
   ├─ 写入 BucketSink
   └─ 生成 LiveFrame
```

`BucketSink` 接口建议：

```rust
trait BucketSink {
    fn send(&self, bucket: PersistBucket) -> bool;
}
```

- Helper 使用 `PipeBucketSink`；
- 主程序使用 `WriterBucketSink`，内部仍然是 `WriteMsg::Bucket`；
- 数据库 schema 不改变；
- Helper 不持有 `Db`、`Writer` 或任何文件路径。

### 7.2 主程序

- 保留 `storage`、`writer`、`query`；
- `CaptureHandle` 改为 `CaptureClient`：
  - 本地缓存 `CaptureStats` / `SessionSnapshot`；
  - 管道线程；
  - 重连；
  - 控制命令；
  - LiveFrame 转发到 Tauri Channel。
- 现有 `commands/capture.rs` 尽量保持函数签名，内部改为调用 `CaptureClient`；
- `get_gamepad_state` 从 helper 的 snapshot/live 数据读，不再直接 XInput。

### 7.3 实时帧

- Helper 每 100–200ms 发一次 `LiveFrame`；
- 主程序收到后转发给现有 Tauri `Channel<LiveFrame>`；
- 前端 `liveStore` / `useLiveOverlay` 不需要改协议；
- 订阅/取消订阅只影响主程序转发，不改变 helper 采集。

---

## 8. 代码改造清单

### 8.1 Cargo 结构

建议新增 workspace 成员：

```text
app/
├─ Cargo.toml                  # workspace
├─ crates/
│  ├─ handpulse-capture-core/
│  │  ├─ src/event.rs
│  │  ├─ src/payload.rs
│  │  ├─ src/keymap.rs
│  │  ├─ src/windows_raw.rs
│  │  ├─ src/keyboard_hook.rs
│  │  ├─ src/mouse_hook.rs
│  │  ├─ src/foreground.rs
│  │  ├─ src/aggregator.rs
│  │  └─ src/lib.rs
│  └─ handpulse-capture-helper/
│     ├─ src/main.rs
│     ├─ src/pipe_server.rs
│     ├─ src/protocol.rs
│     └─ build.rs              # 管理员清单
└─ src-tauri/
   ├─ src/capture_client/
   ├─ src/commands/capture.rs
   └─ ...
```

如果 workspace 迁移成本过高，可先保持 `src-tauri` 单包，把 helper 作为第二个 bin；但最终 release 必须保证 helper 不链接 Tauri。优先做 workspace。

### 8.2 新增 core

从 `app/src-tauri/src/capture` 迁移：

- `aggregator.rs`
- `foreground.rs`
- `gamepad.rs`
- `keyboard_hook.rs`
- `mouse_hook.rs`
- `keymap.rs`
- `windows_raw.rs`
- `RawEvent`、`LiveFrame`、`CaptureStats`、`SessionSnapshot` 等类型

从 `storage/payload.rs` 抽出 helper 需要的：

- `KbPayload`
- `MousePayload`
- `PadPayload`
- `PersistBucket`
- `CurrentBucket`

`decode/encode` 和 zstd 仍可留在主程序 storage；helper 只构造 payload。

### 8.3 主程序

新增：

- `src/capture_client/mod.rs`
- `src/capture_client/protocol.rs`
- `src/capture_client/pipe.rs`
- `src/capture_client/snapshot.rs`

修改：

- `src/lib.rs`：不再启动本地采集线程，改为初始化 `CaptureClient`；
- `src/commands/capture.rs`：改为通过 client；
- `src/commands/window.rs`：重写 autostart 逻辑；
- `src/pages/SettingsPage.tsx`：开机自启开关状态来自 helper/任务；
- `src/ipc/client.ts`：如需要新增状态查询；
- `build.rs`：release 不再给主程序加管理员清单；
- `tauri.conf.json`：加入 `bundle.externalBin`。

### 8.4 采集组件

`handpulse-capture-helper`：

```text
main.rs
  ├─ 单实例 mutex
  ├─ 解析 --helper / --configure-autostart
  ├─ 创建管道 server
  ├─ 等待主程序 ClientHello
  ├─ 启动 capture threads
  ├─ 处理控制消息
  └─ 退出时 flush
```

禁止：

- 不链接 `tauri`、`wry`、`reqwest`；
- 不打开 SQLite；
- 不读取用户文件；
- 不调用 `Command` 执行外部程序（配置模式除外，见 autostart）。

### 8.5 autostart 迁移

当前 `HandPulse-Autostart` 是整个应用的管理员任务，必须迁移：

1. 新任务名：`HandPulse-Capture`；
2. 新主程序启动项：HKCU Run（普通权限）；
3. 首次运行/安装时清理旧任务 `HandPulse-Autostart`；
4. 卸载时删除两个启动项和任务；
5. 设置页开关同时控制 UI 启动项和 Capture 任务。

任务注册需要管理员权限：

- 方案 A：安装器创建 `HandPulse-Capture` 任务；
- 方案 B：首次开启时用 `handpulse-capture.exe --configure-autostart` 触发一次 UAC；
- 推荐 B 作为实现起点，A 作为后续安装器优化；
- 不允许主程序通过普通 IPC 命令让 helper 创建任意计划任务。

### 8.6 安装包与更新

- helper 通过 Tauri `bundle.externalBin` 作为 sidecar 安装；
- helper 文件名按 target 命名，例如 `handpulse-capture-x86_64-pc-windows-msvc.exe`；
- NSIS 安装/卸载时：
  - 停止主程序和 helper；
  - 替换两个二进制；
  - 注册/删除 Capture 任务；
  - 删除旧 `HandPulse-Autostart`；
- 更新：
  - 主程序正常下载更新；
  - 安装器提权替换文件；
  - 更新前通过 IPC 请求 helper 退出；
  - 更新后重新启动 Capture 任务；
- MSI 与 NSIS 行为保持一致；至少保证 NSIS 完整支持。

---

## 9. 实施阶段

### Phase 0：基线与安全网

- 从 `v0.9.25` 创建分支；
- 保留当前 0.9.25 安装包/标签作为回滚点；
- 运行基线测试：
  - `npm run build`
  - `cargo test`
  - `cargo clippy --all-targets -- -D warnings`
- 记录当前采集行为，尤其是管理员游戏窗口场景。

验收：分支干净，基线测试通过。

### Phase 1：抽 capture-core，不动行为

- 建 workspace 和 core crate；
- 移动采集模块与类型；
- 主程序改为依赖 core；
- 保持单进程管理员模式；
- 全部测试通过，数据与 UI 无变化。

验收：功能完全等价，0 行为变化。

### Phase 2：helper 二进制 + 管道

- 新增 helper 可执行文件；
- 实现命名管道 server/client；
- 实现 Hello、Stats、Snapshot、Live、Bucket 消息；
- 用 echo/模拟事件完成端到端测试；
- helper 先不替换主程序采集。

验收：管道稳定，断线重连、版本不匹配、超长帧都有测试。

### Phase 3：主程序接 CaptureClient

- 新增 `CaptureClient`；
- `commands/capture.rs` 改为 client；
- 主程序 writer 接 `Bucket`；
- LiveFrame 转发到现有前端；
- 手柄数据从 helper 读取；
- 保持主程序临时管理员，先验证数据一致性。

验收：键盘/鼠标/手柄/前台应用/24H/分享卡全部正常。

### Phase 4：权限拆分

- 主程序 release 改 `asInvoker`；
- helper 加 `requireAdministrator`；
- Tauri 主程序不再启动本地采集线程；
- 通过计划任务启动 helper；
- 验证管理员窗口 / 全屏游戏输入采集；
- 移除旧 `HandPulse-Autostart` 逻辑。

验收：主程序进程不是管理员；helper 是管理员；采集正常；普通启动无 UAC。

### Phase 5：自启、安装、更新

- HKCU Run 启动主程序；
- `HandPulse-Capture` 计划任务启动 helper；
- 设置页开关；
- 首次配置 UAC / 安装器注册；
- 卸载清理；
- sidecar 打包；
- 更新流程。

验收：登录后两个进程都启动；不弹 UAC；关闭再打开、退出、更新、卸载都正常。

### Phase 6：安全加固与发布

- 管道 ACL；
- 客户端路径/签名校验；
- 任务 ACL；
- helper 无网络/无文件依赖审计；
- 崩溃/重连/去重测试；
- 完整回归；
- 发布。

验收：见第 12 节。

---

## 10. 测试计划

### 单元测试

- 协议序列化/反序列化；
- 帧长度限制；
- 版本不匹配；
- 桶去重键；
- `BucketSink` 的失败/断开处理；
- autostart 配置命令参数。

### 集成测试

- helper 启动 → 客户端连接 → 收到 Hello；
- 断开 → 重连；
- 控制命令 ack；
- Snapshot 请求；
- 管道 ACL 拒绝其他用户；
- 错误/超长帧拒绝。

### 手动回归

1. 普通启动主程序：不弹 UAC，UI 正常；
2. 登录自启：主程序托盘、helper 隐藏，均不弹 UAC；
3. 管理员窗口内输入；
4. 全屏游戏（LoL）输入；
5. 前台应用统计开关；
6. 24H / 今日 / 7 天 / 30 天；
7. 分享卡保存；
8. 暂停/恢复/重置；
9. 主程序重启、helper 重启；
10. 更新安装；
11. 卸载；
12. 任务管理器确认主程序不是管理员、helper 是管理员。

### 安全测试

- 标准用户尝试连接管道；
- 其他用户尝试连接；
- 伪造客户端路径；
- 超长/畸形帧；
- 未授权修改任务；
- 替换 helper 路径（安装目录 ACL）。

---

## 11. 安全要求

必须满足：

- helper 不联网；
- helper 不写数据库、不打开用户文件；
- helper 不加载 Tauri/WebView；
- helper IPC 只接受固定枚举命令；
- helper 不接受任意路径、命令行或“执行程序”命令；
- 管道拒绝远程客户端；
- 管道 ACL 限制当前用户 + 管理员 + SYSTEM；
- 客户端 PID/路径校验；
- 计划任务固定指向安装目录 helper；
- 安装目录不可被普通用户替换；
- helper 与主程序都签名；
- 卸载删除任务；
- 旧 `HandPulse-Autostart` 清理；
- 日志不记录输入内容、窗口标题或敏感路径。

注意：helper 仍然是高权限进程，不能宣称“零风险”；本方案的目标是缩小高权限代码面和移除静默提权整个 UI 的风险。

---

## 12. 验收标准

全部满足才算完成：

- [ ] `handpulse.exe` 在 release 下不是管理员进程；
- [ ] `handpulse-capture.exe` 是管理员进程且无可见窗口；
- [ ] 登录自启不弹 UAC；
- [ ] 手动启动主程序时，若 helper 已在运行则不弹 UAC；
- [ ] helper 未运行时，主程序能提示并恢复，不崩溃；
- [ ] 键盘、鼠标、手柄、前台应用统计正常；
- [ ] 管理员窗口/全屏游戏采集正常；
- [ ] 24H、今日、7 天、30 天统计正确；
- [ ] 数据不重复、不丢失；
- [ ] 分享卡导出正常；
- [ ] 更新和卸载正常；
- [ ] 旧 `HandPulse-Autostart` 被清理；
- [ ] 管道 ACL 和客户端校验通过安全测试；
- [ ] 文档记录最终协议和任务配置。

---

## 13. 风险与回滚

| 风险 | 处理 |
|---|---|
| helper 崩溃导致当前分钟丢失 | 最多保留当前桶和上一完整桶；恢复后主程序去重 |
| 主程序先启动、helper 后启动 | 重试 + “采集组件启动中”状态 |
| helper 先启动、主程序后启动 | helper 等待 Hello，不开始采集 |
| 管道被其他同用户进程连接 | PID/路径校验、固定命令、ACL |
| 任务注册权限不足 | 首次配置 UAC 或安装器注册 |
| 更新替换 helper 失败 | 安装器先停进程；失败回滚旧版本 |
| 主程序降权后无法自更新 | 更新时由安装器提权，仅更新时 UAC |
| 迁移期间双采集 | 只允许一个 capture 路径；旧任务/旧线程禁用 |

回滚：

- 保留 `v0.9.25` tag；
- 若 helper 方案不可用，回退到 `v0.9.25` 管理员单进程版本；
- 不把中间版本发布为稳定版。

---

## 14. 开放决策

实施前需要确认：

1. 管道序列化库选 `bincode 2` 还是 `postcard`（固定一个，写进 protocol 文档）；
2. autostart 采用安装器注册还是首次开启时一次 UAC（推荐先实现后者，安装器优化后续做）；
3. helper 是否保留 `--configure-autostart` 模式（推荐保留，仅用于一次 UAC 配置，不作为 IPC 命令）；
4. MSI 是否与 NSIS 同步支持自启（至少 NSIS 完整支持，MSI 可以后续补齐）；
5. 更新时是否要求退出主程序，还是只停 helper（推荐停两个进程后安装）。

---

## 15. 给实施对话的简短指令

```text
请从 v0.9.25 创建 feature/capture-helper 分支，严格按照
docs/07-capture-helper-refactor-plan.md 实施。

先只做 Phase 1：抽取 handpulse-capture-core，不改变行为，
不改权限、不改安装器。完成后给出改动清单、测试结果和
Phase 2 的具体计划，等我确认后再继续。
```

---

## 16. Phase 6 执行状态（2026-12-05 更新）

- [x] 管道 ACL（Phase 2 已实施并复查）
- [x] 客户端路径校验：release 下握手前校验连接方进程镜像 == 同目录 `handpulse.exe`，
      不匹配以 `client_rejected` 拒绝（debug 跳过，供测试/echo 工具使用）
- [x] 计划任务 ACL：SYSTEM / Administrators 完全控制，当前用户只读；实测 `/Query`、`/Run`
      非提权可用、`/Delete` 被拒绝；每次 helper 启动幂等加固
- [x] 删除 debug local 采集路径与 `HANDPULSE_CAPTURE_MODE`（debug 与 release 统一走 helper）
- [x] 故障恢复测试：`client_reconnects_after_helper_restart`（helper 退出后自动重连新实例）
- [x] helper 安全审计记录：见 [docs/09](09-capture-helper-security-audit.md)（无网络/无 DB 依赖、
      外部命令白名单、日志不含输入内容、剩余风险）
- [x] 发布检查清单：见 [docs/10](10-release-checklist.md)
- [ ] Authenticode 代码签名与客户端签名校验（需要证书，待提供）
- [ ] 完整手动回归（按 docs/10 §3，在真机执行）
- [ ] 正式发布 0.9.26（tag + CI，需签名 key）
