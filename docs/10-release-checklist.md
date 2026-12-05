# 发布检查清单（Phase 6 / 0.9.26）

> 配套 [docs/07 §12 验收标准](07-capture-helper-refactor-plan.md) 与
> [docs/09 安全审计](09-capture-helper-security-audit.md)。发布前逐项勾选。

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

## 4. 回滚

- 回滚点：`v0.9.25` tag + 其安装包；
- 若新版异常：卸载新版 → 安装 0.9.25 → 数据目录不删除可继续用；
- 协议已升到 **v2**：主程序与 helper 必须同版本，不要混用旧 helper。

## 5. 已知限制（发布说明里写明）

- MSI 不发布；安装时自动注册采集任务未做（首次开启自启一次 UAC）；
- 需要管理员账户（标准用户无法提权 helper）；
- 多用户同机只保留最后一个开启自启的任务；
- 安装包未签名。
