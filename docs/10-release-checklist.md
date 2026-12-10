# 发布检查清单（Phase 6 / 0.9.29）

> 配套 [docs/07 §12 验收标准](07-capture-helper-refactor-plan.md)、
> [docs/09 安全审计](09-capture-helper-security-audit.md) 与
> [docs/12 采集权限模式](12-capture-privilege-modes.md)。发布前逐项勾选。

## 1. 版本与构建

- [ ] 版本号：`node scripts/sync-version.mjs <version>`（同时更新 `package.json` /
      `Cargo.toml` / `tauri.conf.json` / `Cargo.lock` / `package-lock.json`）；
- [ ] 提交后打 tag（`v0.9.26`），CI 的 `release.yml` 用 tag 版本构建；
- [ ] 本地验证构建：
      `cd app && npm run build:release`（会先构建前端 + helper sidecar，再打 NSIS）；
- [ ] 确认产物只有 **NSIS**（MSI 暂不发布）：`bundle/nsis/HandPulse_<ver>_x64-setup.exe`；
- [ ] 记录两个 exe 的 SHA256 与体积（主程序 / helper）。

## 2. CI / 签名

- [ ] GitHub Secrets 已有 `TAURI_SIGNING_PRIVATE_KEY` 与 `..._PASSWORD`
      （缺失时 updater 产物未签名，应用内更新会拒绝安装）；
- [ ] `release.yml` 走 `--config src-tauri/tauri.release.conf.json`（含 sidecar 与 NSIS 钩子）；
- [ ] **Authenticode 未配置**：主程序/helper/安装包均未签名，SmartScreen 会提示；
      需要证书后再补 tauri-action 的签名参数。
- [ ] **杀软误报（发布阻塞项）**：Kaspersky 21.22 的 PDM 会提示采集中级钩子的 helper
      （开发期已命中 `app\target\debug\deps\handpulse_capture_helper*.exe`）。发布前必须：
      ① 主程序 / helper / NSIS 安装包签名；② 通过 Kaspersky OpenTip 等渠道提交误报；
      ③ 发布说明提示用户可能遇到行为防护提示。**不要**用"让用户加白安装目录"作为发布方案。

## 3. 手动回归（需要管理员账户 + 真实桌面）

> 风险导向的详细步骤、预期失败模式与现场收集命令见 [docs/11](11-phase6-risk-test-plan.md)。

采集与权限：

- [ ] 主程序进程不是管理员；helper 是管理员且无可见窗口；
- [ ] 登录后两个进程自动启动，不弹 UAC；
- [ ] 关闭主程序再打开：直接连上已有 helper，不弹 UAC；
- [ ] helper 未运行时：主程序提示“采集组件未启动”，点按钮经一次 UAC 恢复；
- [ ] 任务管理器结束 helper：主程序自动重连/恢复（日志可见 reconnect）；
- [ ] 管理员窗口（任务管理器）与全屏游戏内按键/点击/移动被采集。

数据：

- [ ] 键盘、鼠标（点击/移动热力图）、手柄、前台应用实时更新；
- [ ] 今日 / 24H / 7 天 / 30 天 / 本次会话统计正确；
- [ ] 连续快速输入 2~3 分钟：数字只增不减，无卡顿、无回退；
- [ ] 跨过 2~3 个桶边界（60s）后数字连续，不跳变；
- [ ] 分享卡导出正常（图片包含与页面一致的数字）；
- [ ] 暂停/恢复、重置本次会话、清空数据行为正确。

安装与更新：

- [ ] 全新安装（perMachine 到自定义目录）后任务指向该目录；
- [ ] 从 0.9.25（per-user）升级前先卸载旧版，再装新版（无残留任务/启动项）；
- [ ] 应用内更新：0.9.26 → 0.9.27 测试（需真实签名 key），更新期间两个进程都被正确停止；
- [ ] 覆盖安装不重复注册任务，旧 helper 被替换；
- [ ] 卸载：任务 `HandPulse-Capture` 与 HKCU `HandPulse` 启动项被清理；
- [ ] 旧 `HandPulse-Autostart` 任务被清理。

安全（可自动化的部分）：

- [ ] `icacls "$env:SystemRoot\System32\Tasks\HandPulse-Capture"` 显示
      用户 `(R)`、Administrators/SYSTEM `(F)`；
- [ ] 非提权 `schtasks /Delete /TN HandPulse-Capture /F` 失败（Access denied）；
- [ ] 非提权 `schtasks /Query`、`/Run` 成功；
- [ ] release helper 日志无 `client verification failed`（正常连接）；
- [ ] 用非主程序进程连管道被拒绝（可用测试工具验证）。

### 3.1 0.9.29 采集权限模式回归（详细步骤见 docs/12 §8）

- [ ] 全新安装首次启动：弹出采集模式选择窗口；未选择时已有普通采集数据（不弹 UAC）；
- [ ] 选「普通采集」：不弹 UAC；普通窗口有数据；任务管理器（管理员窗口）内输入无数据，
      且出现「当前为普通采集，管理员窗口无法接收输入」提示与「提升采集权限」按钮；
- [ ] 选「完整采集」：一次 UAC；`capture-prefs.json` = `{"captureMode":"full","consentSchema":1}`；
      管理员窗口内输入有数据；顶部显示「完整采集」；
- [ ] 关闭再启动：不再弹窗；选「稍后决定」后重启：再次弹窗且本次为普通采集；
- [ ] 完整采集 + 关闭自启：手动启动主程序不弹 UAC（通过按需任务启动管理员 helper）；
- [ ] 完整采集 + 开启自启：登录后主程序与管理员 helper 静默启动，均不弹 UAC；
- [ ] 普通 → 完整切换：旧普通 helper 先退出再启动管理员 helper，任务管理器里只有 1 个 helper；
- [ ] 完整 → 普通（设置页）：用户显式切换时停掉管理员 helper，启动普通 helper；启动时若管理员 helper 已由登录任务拉起则复用并显示「完整采集」；
- [ ] 结束 helper 进程：主程序按当前模式恢复（普通模式直接重启 helper；完整模式触发任务）；
- [ ] 配置损坏：写入非法 JSON 后启动 → 不弹 UAC、按普通采集运行并重新询问；
- [ ] 设置页「采集」组可见：采集模式切换、开机自启开关、启动/修复采集组件按钮；
- [ ] 0.9.28 数据回归：今日 / 24H / 7 天 / 30 天、分享卡、暂停/恢复、清空数据均正常；
- [ ] `Get-Content "$env:APPDATA\com.handpulse.desktop\capture-prefs.json"` 内容合法；
- [ ] 任务 XML：按需形态无 `LogonTrigger`、登录形态有；两者 `RunLevel=HighestAvailable`。

### 3.2 0.9.30 鼠标轨迹回归

- [ ] 全新安装默认不记录轨迹：设置页开关关闭，`meta.trace_enabled` 不存在或为 `0`；
- [ ] 开启「记录鼠标轨迹（实验）」→ 移动鼠标 5 秒 → 「轨迹」页出现折线，点数>0；
- [ ] 关闭开关 → 不再产生新数据；已有轨迹仍可查看；
- [ ] 「清除轨迹数据」确认后清空，其它统计不变；
- [ ] 「清空全部数据」同时清空轨迹；
- [ ] 保留期改为 1 天后重启 → 旧轨迹被清理（`trace_chunk` 为空）；
- [ ] 从 0.9.29 库升级：schema 从 v1 迁到 v2，旧统计/分享卡/各范围数据不丢；
- [ ] 移动热力图快速横扫时是连续线（线段栅格化），不再只有几个孤立的点；
- [ ] 普通/完整采集模式切换后轨迹仍能记录（完整模式管理员窗口内移动也有轨迹）；
- [ ] 多显示器：轨迹页不崩、坐标按包围盒适配（跨屏可能会有偏移，属 POC 已知限制）；
- [ ] 分享卡不包含轨迹；日志无坐标；
- [ ] 轨迹画布显示屏幕边界（主屏高亮/尺寸标注），拖拽缩放不会把内容拖丢；
- [ ] 页面打开时每 1 秒自动追加新点（状态「实时 · 刚刚」），缩放不被打断；回放时暂停刷新；
- [ ] 连续移动 1 分钟：右侧「实时帧/秒」保持 9~10，无明显卡顿；
- [ ] 高 DPI（125%/150%）或多屏下：轨迹与屏幕边界对齐（0.9.32 修复；升级会清空一次旧轨迹）；
- [ ] 卸载/回滚：0.9.30 → 0.9.29 时数据目录保留，旧版忽略 `trace_chunk` 表。

## 4. 回滚

- 回滚点：`v0.9.29` tag + 其安装包（0.9.30 上一版）；
- 若新版异常：卸载新版 → 安装 0.9.29 → 数据目录可继续用（schema v2 对 0.9.29 只增表，旧版忽略 `trace_chunk`）；
- 协议升到 **v3**（0.9.30 起）：主程序与 helper 必须同版本，不要混用旧 helper；
- 轨迹功能可单独关闭，关闭后不影响任何其它统计。

## 5. 已知限制（发布说明里写明）

- MSI 不发布；安装时不注册采集任务（完整采集首次选择/首次注册任务各需一次 UAC）；
- 需要管理员账户（标准用户无法提权 helper，只能用普通采集）；
- 从 full 切到 standard 不会强行删除/改造已注册的管理员任务（改任务需要 UAC）；
  若任务带登录触发器，登录后拉起的管理员 helper 会被复用（UI 显示完整采集）；
- 多用户同机只保留最后一个开启自启的任务；
- 安装包未签名。



