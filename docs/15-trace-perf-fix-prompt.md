# 0.9.33 轨迹性能优化修复提示词

> 状态：**2026-12-24 已按本提示词完成修复，2026-12-30 整理提交；真机验收待执行。**
> 以下正文保留为当时的修复任务说明。文中“版本号仍是 0.9.32”是任务开始前的历史状态；
> 完成后版本已升至 **0.9.33**，自动化验证与真机验收状态分别见
> [14-trace-perf-review.md](14-trace-perf-review.md) 与 [16-v0.9.33-acceptance.md](16-v0.9.33-acceptance.md)。

> 用途：把本文件整体作为提示词交给编码 Agent，在 `D:\Code\壳隐\HandPulse` 中修复
> [14-trace-perf-review.md](14-trace-perf-review.md) 汇总的问题。建议按 P0 → P1 → P2 顺序执行，
> 每完成一项就跑对应测试，最后统一汇报。

---

你在 `D:\Code\壳隐\HandPulse` 仓库工作（Windows，Tauri 2 + React 19 + Rust，包源/文档在 `D:\Code\BO` 之外，本项目即 HandPulse）。任务下发时的状态：本地 `main` 领先 `origin/main` 4 个提交（`68141ae`、`4861098`、`7efe89f`、`5621f05`），是 0.9.33 候选；版本号当时仍是 0.9.32。

先读这些文件，不要只看本提示词：
- `docs/14-trace-perf-review.md`（本次审查汇总，含根因与行号）
- `docs/13-mouse-trajectory.md`、`docs/08-capture-pipe-protocol.md`、`docs/09-capture-helper-security-audit.md`、`docs/12-capture-privilege-modes.md`
- `CHANGELOG.md`、`README.md`

目标：修复下面的问题，**不改变隐私承诺**（不记录输入内容、不读窗口标题、不截屏、不联网；轨迹默认关闭、仅本地存储），不引入不必要的新依赖，不破坏已有数据库中的轨迹数据。修改前先读目标文件；用定向编辑，不要整文件重写。不要 commit/push，除非我明确要求。

## P0（必须最先修）

1. **raw-input 设备变更重注册自激循环（常驻 2% CPU 根因）**
   - 位置：`app/crates/handpulse-capture-core/src/windows_raw.rs:105-119`、`:248-262`。
   - 现状：`WM_INPUT_DEVICE_CHANGE` 中同步调用 `register(hwnd)`，而 `register()` 使用 `RIDEV_INPUTSINK | RIDEV_DEVNOTIFY`；注册本身会为现有设备产生一批 `WM_INPUT_DEVICE_CHANGE`，处理器再次注册，形成无限消息循环。实测 `hp-raw-input` 线程持续 60–70% 单核。
   - 要求：不要在每次 `WM_INPUT_DEVICE_CHANGE` 中同步重注册。优先直接去掉该重注册（Raw Input 注册对后续设备持续生效）；如果确实需要热插拔后重注册，必须做去抖/冷却（如距上次注册 ≥1–2 秒，或只处理真实的 arrival/removal），且保证重注册不会再触发自身。`WM_DISPLAYCHANGE` 保留 `invalidate_display_metrics()`，必要时保留一次重注册。
   - 验收：空载时 helper 的 `hp-raw-input` 线程回到 `GetMessage` 等待，进程 CPU 从 ~60% 单核降到可忽略；设备变更不会导致消息循环无法排空。补一个能防回归的测试/诊断或至少写清验证步骤。

2. **writer 写库失败时忙等**
   - 位置：`app/src-tauri/src/storage/writer.rs:130-160`。
   - 现状：`flush_pending_trace` 的 `Err` 分支不更新 `pending_since`，下一轮 `timeout` 为 0，`recv_timeout(0)` 立即 Timeout，再次压缩并写 SQLite，形成 CPU 忙转。
   - 要求：失败后重置 `pending_since` 或做指数退避（例如 1s 起、封顶 30s），限制重试频率；保留内存上限保护，但不要每 100ms 重试。补一个模拟写失败的测试（如只读/关闭的连接）证明不会紧循环。

3. **协议版本与 LiveFrame 线格式**
   - 位置：`app/crates/handpulse-capture-core/src/snapshot.rs:48-52`、`app/crates/handpulse-capture-protocol/src/frame.rs:10`、`app/src-tauri/src/capture_client.rs:429`。
   - 现状：`LiveFrame` 新增 `trace` 字段，但 `PROTOCOL_VERSION` 仍为 3；旧 helper 与新主程序握手可通过，随后 Live 帧解码失败并断连。
   - 要求：按 `docs/08` 的规则提升 `PROTOCOL_VERSION` 并同步管道名前缀（例如 `-v2-`），确保旧/新版本组合会被明确拒绝而不是反复解码失败；同步更新协议文档和测试。或者在握手时校验 `helper_version`/`app_version` 并强制重启旧 helper，但必须保证不会陷入重连循环。

4. **敏感前台/暂停状态随事件传递**
   - 位置：`app/crates/handpulse-capture-core/src/foreground.rs:32`、`:163-170`、`windows_raw.rs:530-571`、`aggregator.rs:839`。
   - 现状：`is_sensitive_foreground()` 有 50ms 缓存；`WM_INPUT` 预采光标坐标只检查 `trace_enabled`，不检查敏感/暂停；聚合器在处理时才判定，滞后时可能把敏感窗口期间的事件与坐标写入统计/轨迹。
   - 要求：在 Raw Input 采样时同步判断敏感/暂停并随事件传递（或直接丢弃），聚合器不得事后改判；保留无锁快路径的性能优势。验收：切到密码管理器后 50ms 内的按键/坐标不得进入统计或轨迹；补相应测试或可验证的诊断。

5. **清空轨迹的屏障**
   - 位置：`app/src-tauri/src/commands/trace.rs:64-77`、`session.rs:463-502`、`writer.rs:99-122`。
   - 现状：清轨迹走“临时关闭→清库→立即重开”；helper 先 Ack 再处理，聚合器下一轮才看到 `false`；禁用期间只在切换沿清一次缓冲；writer 的 snapshot/drain 与命令线程清 `pending_trace` 存在竞态。
   - 要求：关闭时带 generation/stop-ack；禁用期间收到的 Trace 直接丢弃；清库前排空并确认 helper 已停采；清完再重开。`flush_pending_trace` 的 drain 必须只移除快照对应的前缀，不能误删快照之后新到的点。验收：清空后等待若干秒不再出现旧轨迹；补测试或可复现验证。

## P1（修完 P0 后）

6. **实时看门狗与“空闲不发帧”对齐**：`app/src/ipc/live.ts:64-77`。当前 Rust 空闲不发空帧，看门狗每 2 秒重订阅。恢复低频心跳帧或改成不依赖数据帧的健康检查；验收：页面静止 30 秒不出现重复 `subscribe_live`。

7. **轨迹页丢点补齐**：`TrajectoryPage.tsx:483-486`、`:535-615`。加载/回放/重订阅/背压后做一次 `sinceTs` 对账；加载期间 live 点排队而不是丢弃；保留低频补拉兜底。验收：打开页面、播放回放、隐藏再恢复后，画面与库中轨迹无缺口。

8. **v2 解码与导入校验**：`storage/trace.rs:134-148`、`:438`、`commands/window.rs:64-109`。给 `count` 设独立上限或按 `16B * count` 做预算；尽量流式解码喂给 `Downsampler`；`max_points` 钳制到 `DEFAULT_MAX_POINTS`；导入校验增加 trace 结构/可解码性检查，查询坏块跳过而不是整次失败。保持对旧 postcard BLOB 的兼容；考虑消除 `"TR\x02"` 魔数与旧 postcard 的碰撞风险。

9. **读连接池化**：`storage/mod.rs:82-89`。轨迹长查询不要阻塞 `get_settings`/`get_trace_enabled`/`set_trace_enabled`；用小连接池或给轨迹查询单独连接。

## P2（收尾）

10. **文档/版本**：把 `app/package.json`、`app/src-tauri/Cargo.toml`、`app/src-tauri/tauri.conf.json` 升到 0.9.33；补 CHANGELOG；同步 `docs/08`（LiveFrame 心跳、协议版本、任务缓存 300s）、`docs/13`（1.5s/256 点、移除 1s 轮询、状态“刚刚/N 秒前”）、`README.md:95`（可选轨迹、默认关闭、仅本地）。
11. **正确性小项**：`TrajectoryPage.tsx:759-763` 恢复状态老化显示；`aggregator.rs:1192-1204` 把 `current_app` 变化纳入 delta；`writer.rs:93-125` 避免相邻批次 `start_ts` 相同导致 REPLACE 覆盖（例如按批次首点时间去重/偏移，或改用不会被覆盖的键）。
12. **性能细节**：`session.rs:463-502` 背压重试退避并避免 `points.clone()`；评估 below-normal 线程优先级在满载下的丢事件率；`TrajectoryCanvas.tsx` 三 canvas 的内存与裁剪后残留旧线；`distanceUpTo` 的回放 O(n)。
13. **测试**：补 writer 失败重试、helper 背压回放、协议新旧版本、WM_INPUT 预采/时钟锚点、raw-input 设备变更不形成循环、前端看门狗/Canvas/清库竞态（前端若无基建可先加最小测试或诊断断言）。

## 约束与验收

- 隐私语义不得回退：轨迹默认关闭、仅本地、不进分享卡、日志不写坐标、敏感前台不采集。
- 现有数据库（含旧 postcard 轨迹 BLOB）必须可读；schema 变更需迁移并测试。
- 不引入新的网络访问、外部进程执行或文件写入；不改变管道 ACL/客户端校验。
- 每项改动补/更新测试；最终运行并报告：
  - `cargo test --workspace`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cd app && npm run build`（若前端有改动）
- 完成后给出：修改文件清单、每项问题的修复说明、测试命令与真实输出、仍未解决/需要人工验证的点（尤其是真机升级场景与空载 CPU 采样）。
