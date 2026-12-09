# 开发版流程

小改动先直接在 dev 窗口里看，不编译安装包，也不改版本号：

```powershell
cd app
npm run tauri dev
```

1. 改代码后由 Vite / Tauri watcher 热更新；
2. 用户在当前 dev 窗口里确认效果；
3. 多轮修改都保持当前已发布版本号（例如 0.9.19）；
4. 用户确认后，再统一递增版本号、打 tag、运行 Release 工作流、发布。

开发期间不生成 `dev-builds` 安装包，也不上传服务器；避免把未确认的中间产物当成正式版本。

## 管理员权限

0.9.29 起，主程序和 helper 都是 `asInvoker`，**不会因为启动程序本身弹 UAC**：

- 普通采集：主程序直接启动普通权限 helper，不弹 UAC；
- 完整采集：由最高权限计划任务 `HandPulse-Capture` 启动管理员 helper，首次配置时弹一次 UAC；
- 开发构建（`tauri dev` / debug）同样不会因为 exe 清单要求管理员。

因此“正式版每次启动都 UAC”的旧说明已经过时。

