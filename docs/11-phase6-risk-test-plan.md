# Phase 6 风险导向测试流程（0.9.25 加固版）

> 目标：不是“把功能点一遍”，而是**优先攻击最可能坏的地方**。
> 每条都给出：风险原因 → 操作 → 预期 → 失败长什么样 → 失败时收集什么。
> 配套：[docs/10 发布检查清单](10-release-checklist.md)、[docs/09 安全审计](09-capture-helper-security-audit.md)。

## 0. 准备（5 分钟）

```powershell
# 版本/体积
(Get-Item 'D:\apps\tools\HandPulse\handpulse.exe').VersionInfo.ProductVersion
(Get-Item 'D:\apps\tools\HandPulse\handpulse-capture-helper.exe').VersionInfo.ProductVersion
Get-FileHash 'D:\apps\tools\HandPulse\handpulse.exe','D:\apps\tools\HandPulse\handpulse-capture-helper.exe' -Algorithm SHA256

# 进程与权限（主程序应为普通权限，helper 为管理员）
Get-Process handpulse,handpulse-capture-helper -ErrorAction SilentlyContinue |
  Select-Object Name,Id,SessionId,Path

# 当前进程令牌是否提升（PowerShell 自己）
whoami /groups | Select-String "S-1-16-12288"   # 出现 High Mandatory Level = 当前是管理员

# 日志
$logs = "$env:LOCALAPPDATA\HandPulse\logs"
Get-ChildItem $logs
Get-Content "$logs\capture-client.log" -Tail 20
Get-Content "$logs\capture-helper.log" -Tail 20

# 管道名（当前会话）
(Get-Process -Id $PID).SessionId      # 记为 <sid>
```

> 全程建议开着两个 PowerShell：一个盯日志（`Get-Content ... -Wait -Tail 5`），一个做操作。

---

## 1. 最高风险：升级 / 替换 / 任务路径

**为什么最可能坏**：协议升到 v2（主程序/helper 必须同版本）、release helper 新增客户端路径校验、
任务 ACL 收紧、安装从 per-user 变 perMachine、任务里存的是**绝对路径**。

### 1.1 覆盖安装（同目录，推荐路径）

1. 退出主程序（托盘 → 退出），确认两个进程都没了：
   `Get-Process handpulse*` 为空；
2. 运行新安装包，装到**原目录**（例如 `D:\apps\tools\HandPulse`）；
3. 启动主程序。

预期：
- 不弹 UAC；
- 顶部/仪表盘实时数字开始跳（1~2 秒内）；
- `capture-client.log` 出现 `client connected`，无 `协议版本不匹配` / `client verification failed`；
- `icacls "$env:SystemRoot\System32\Tasks\HandPulse-Capture"` 显示：
  ```
  Administrators:(F)
  SYSTEM:(F)
  <你>:(R)
  ```
  （没有 `(I)` 继承标记，用户不是 F）

失败长什么样：
- **一直“采集组件未启动”**：看 client 日志是否 `协议版本不匹配`（多半只换了主程序没换 helper）或
  `helper 未运行`；看 helper 日志是否 `client verification failed`（路径不一致）。
- **任务 ACL 里用户仍是 F / 仍有继承**：说明 helper 启动时加固没执行（helper 不是管理员，或
  icacls 被安全软件拦）。
- **弹 UAC 才恢复**：说明任务没触发成功（路径/ACL/任务被禁用）。

### 1.2 只手工替换两个 exe（不跑安装包）

1. 退出两个进程；
2. 用新 `handpulse.exe` + `handpulse-capture-helper.exe` 覆盖同目录两个文件；
3. 启动主程序。

预期：同 1.1。
风险点：**只换一个** → 握手直接失败（协议 v2）。日志会明确写协议不匹配；这属于预期，不是 bug。

### 1.3 换安装目录（高风险，任务指向旧路径）

1. 已登录自启（任务存在）；
2. 卸载旧版或把新包装到**不同目录**（如 `D:\apps\HandPulse2`）；
3. 启动新目录的主程序。

预期与失败模式：
- 主程序发现任务存在 → 触发任务 → 旧目录 helper 起来 → **客户端路径校验拒绝新主程序**
  → 2 秒后主程序回退 UAC 启动新目录 helper；
- 如果旧 helper 占着单实例互斥体，新 helper 会退出（日志 `已有采集组件在运行`），
  UI 仍显示不可用。这是已知限制，处理：**设置页把「开机自启」关再开**（重新注册任务到新目录），
  或结束旧 helper。
- 收集：`capture-helper.log`（旧/新目录的日志都看）、`schtasks /Query /TN HandPulse-Capture /XML`。

### 1.4 从 0.9.25（per-user）升级

1. 先在「应用和功能」卸载旧版（旧版是 per-user 安装）；
2. 确认旧目录/任务/启动项没有残留：
   ```powershell
   schtasks /Query /TN HandPulse-Capture
   Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' |
     Select-Object HandPulse
   ```
3. 再装新版。预期：全新任务、无重复启动项。

---

## 2. 高风险：客户端路径校验（可能误拒正常主程序）

**为什么可能坏**：这是新逻辑，按“进程镜像路径必须等于同目录 handpulse.exe”判断；便携版改名、
短路径、不同目录都可能被拒。

### 2.1 正常连接（必须通过）

1. 正常启动主程序；
2. `capture-helper.log` 应有 `client connected pid=...`，**没有** `client verification failed`。

### 2.2 陌生进程连管道（必须被拒，且 helper 不能退出）

```powershell
$sid = (Get-Process -Id $PID).SessionId
$pipe = New-Object System.IO.Pipes.NamedPipeClientStream('.', "handpulse-capture-v1-$sid", [System.IO.Pipes.PipeDirection]::InOut)
$pipe.Connect(1000)
Start-Sleep -Milliseconds 500
$pipe.Dispose()
Start-Sleep -Milliseconds 500
```

预期：
- `capture-helper.log` 出现 `client verification failed`（客户端是 powershell.exe）；
- **helper 进程仍然存活**：`Get-Process handpulse-capture-helper` 不为空；
- 主程序采集不受影响（数字继续跳）。

失败长什么样：
- helper 进程消失 → 说明“拒绝后继续等待”失效（这是本次修的安全问题，必须报）；
- 日志里出现 `client verification failed: 无法读取客户端进程路径` → 权限/时序问题，也要报。

### 2.3 便携版/改名（已知限制验证）

把 `handpulse.exe` 改名后启动 → 预期被拒（路径不等于 `handpulse.exe`），日志可见。
这不是 bug，是设计：安装目录固定名。

---

## 3. 高风险：任务 ACL 误伤（Run/Query/卸载）

**为什么可能坏**：ACL 是手工 SDDL；不同系统/组策略下可能连“运行任务”都拒绝，导致自启失效。

### 3.1 ACL 形态

```powershell
$f = "$env:SystemRoot\System32\Tasks\HandPulse-Capture"
icacls $f
```

预期：`Administrators:(F)`、`SYSTEM:(F)`、`<你>:(R)`；不应有 `(I)` 继承项，用户不应是 F。

### 3.2 普通权限（不提权）下三个动作

在**普通 PowerShell**（不是管理员）执行：

```powershell
schtasks /Query  /TN HandPulse-Capture     # 预期：成功，显示 Ready/Running
schtasks /Run    /TN HandPulse-Capture     # 预期：成功（采集组件被拉起/已在运行）
schtasks /Delete /TN HandPulse-Capture /F  # 预期：ERROR: Access is denied
```

失败长什么样：
- `/Query` 或 `/Run` 被拒 → 自启链路会坏，必须回退 ACL 方案；
- `/Delete` 成功 → ACL 没生效（安全项失败）。

### 3.3 通过应用内开关验证（必须仍可用）

1. 设置页关闭「开机自启」→ 任务应被删除（helper 以管理员执行删除）；
2. 再打开 → 任务重建，ACL 重新收紧；
3. 关闭主程序再启动 → 不应弹 UAC（任务可 Run）。

---

## 4. 高风险：心跳 / 断连 / 重启回归

**为什么可能坏**：这次改了心跳和重连逻辑，旧 bug（快速输入被误判断线、seq 冻结）容易复发。

### 4.1 快速输入 2~3 分钟

1. 键盘页打开，连续快速打字/按 WASD 2~3 分钟；
2. 观察顶部「实时帧/秒」与计数。

预期：
- 帧率有输入时 20~50，空闲 10 左右；
- 不出现“采集组件不可用”；
- 计数只增不减，无“卡住不刷新”。

### 4.2 结束 helper（模拟崩溃）

```powershell
Stop-Process -Name handpulse-capture-helper -Force
```

预期：
- 1~3 秒内主程序恢复（任务触发或重连）；
- `capture-client.log` 有 reconnect / `client connected` 记录；
- 数字从恢复点继续，**不倒退、不长时间冻结**。

失败长什么样：
- 需要手动点按钮才恢复 → 记录 client 日志（task trigger failed?）；
- 数字冻结或倒退 → 记录 client/helper 日志与发生时间。

### 4.3 切换前台/全屏游戏/管理员窗口

1. 打开全屏游戏（或管理员权限的记事本/任务管理器）；
2. 在里面按键/点击/移动鼠标；
3. 切回主程序看数字。

预期：都有采集（helper 管理员的意义所在）。若只有普通窗口有、管理员窗口没有 → 检查 helper 是否真的提升
（`Get-Process` 看是否在管理员组；`helper_elevated` 日志/UI）。

---

## 5. 数据一致性（曾经的回退/跳变问题）

### 5.1 单键只增

1. 键盘页选 W，记住当前次数；
2. 连按 W 100 下。

预期：**严格递增，不出现 +40 再掉回**；顶部“按键/动作”同步只增。

### 5.2 跨桶边界（60 秒）

持续打字 3 分钟，跨越 2~3 个 60s 桶边界。预期：数字连续，允许极小平台期，但不回退。

### 5.3 鼠标移动图层（新功能）

1. 鼠标页切到「移动」图层；
2. 快速移动鼠标。

预期：热力格**实时跟随**（与点击图层一样），不再每 60 秒才跳一次。
失败长什么样：只有松手/切页才更新 → 检查 release helper 与主程序是否都是新版本（协议 v2 的
`moveGrid` 字段）。

### 5.4 范围切换与清空

- 今日 ↔ 24H ↔ 7 天 ↔ 30 天：数字应切换为对应范围（允许变化），切回后从当前值继续；
- 重置本次会话：本次会话计数归零，今日不受影响；
- 清空数据：需确认输入，清空后各页归零，新输入重新累计；
- 分享卡：导出的图片数字与页面一致。

---

## 6. 中风险：debug 工作流（开发者自测）

Phase 6 删除了 local 采集与 `HANDPULSE_CAPTURE_MODE`。debug 构建也走 helper：

```powershell
# 以管理员身份启动 debug helper（无清单，需要手动提权）
Start-Process -Verb RunAs .\target\debug\handpulse-capture-helper.exe
# 再启动主程序
npm run tauri dev
```

预期：连上、实时有数。失败：`采集组件未初始化`/一直重连 → 看 debug helper 是否在跑、管道名是否同会话。

注意：debug helper 跳过客户端路径校验（测试需要）；**release helper 强制校验**。

---

## 7. 日志与现场收集（出问题时复制这些）

```powershell
$logs = "$env:LOCALAPPDATA\HandPulse\logs"
Get-Content "$logs\capture-client.log" -Tail 200
Get-Content "$logs\capture-helper.log" -Tail 200
icacls "$env:SystemRoot\System32\Tasks\HandPulse-Capture"
schtasks /Query /TN HandPulse-Capture /XML
Get-Process handpulse,handpulse-capture-helper | Select-Object Name,Id,Path
(Get-Item 'D:\apps\tools\HandPulse\*.exe').VersionInfo.ProductVersion
```

主程序里也有「诊断脚本」入口（`scripts/diagnose-capture.ps1`），可一键收集。

---

## 8. 建议执行顺序（按风险从高到低）

| 顺序 | 项 | 预计 | 不通过的影响 |
|---|---|---|---|
| 1 | 1.1 覆盖安装 + 1.2 手工替换 | 10 min | 装完不可用，最高 |
| 2 | 2.2 陌生进程连管道 | 3 min | 安全项失效/采集被打断 |
| 3 | 3.2 普通权限 Query/Run/Delete | 3 min | 自启链路坏 |
| 4 | 4.2 kill helper 恢复 | 5 min | 崩溃后不恢复 |
| 5 | 5.1 / 5.2 数字只增 | 10 min | 用户可感知的数据错误 |
| 6 | 5.3 移动热力图 | 3 min | 新功能不生效 |
| 7 | 4.3 全屏/管理员窗口 | 10 min | 高权限采集回归 |
| 8 | 5.4 范围/清空/分享卡 | 10 min | 统计正确性 |
| 9 | 1.3 换目录 / 1.4 per-user 升级 | 15 min | 只影响升级用户 |
| 10 | 更新流程（需签名） | 15 min | 只影响正式发布 |

**通过标准**：1~8 全过即可发布 0.9.26；9/10 可以发布后补验（但要在发布说明里写清楚）。
