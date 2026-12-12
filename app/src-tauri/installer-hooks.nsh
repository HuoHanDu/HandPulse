; HandPulse 安装 / 卸载钩子（Tauri NSIS installerHooks）。
;
; 目标：
;  1. 安装/升级前结束主程序与采集组件，避免 exe 被占用导致覆盖失败；
;  2. 采集组件 sidecar 没有版本资源，NSIS 可能跳过覆盖 → 先删再装；
;  3. 卸载时清理采集组件计划任务与 HKCU 启动项，避免残留孤儿任务。

!macro NSIS_HOOK_PREINSTALL
  ; 结束两个进程（当前用户自己的进程，无需额外权限）
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM handpulse-capture-helper.exe'
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM handpulse.exe'
  Sleep 800
  ; sidecar 无版本资源：先删掉旧文件，保证升级后是最新采集组件
  Delete "$INSTDIR\handpulse-capture-helper.exe"
  ; 旧版“整程序管理员启动”任务已被新架构取代
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "HandPulse-Autostart" /F'
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; 采集组件的登录任务不在安装时创建：保持“开机自启默认关闭”，
  ; 用户第一次在设置页开启时由 helper --configure-autostart 注册（一次 UAC）。
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM handpulse-capture-helper.exe'
  nsExec::Exec '"$SYSDIR\taskkill.exe" /F /IM handpulse.exe'
  Sleep 800
  ; 删除采集组件任务与旧任务（安装器/卸载器以管理员运行，可删除）
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "HandPulse-Capture" /F'
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "HandPulse-Autostart" /F'
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; 当前用户的登录启动项（管理员卸载时只清到执行卸载的用户）
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "HandPulse"
  ; 兜底再删一次，防止任务在卸载阶段被重新创建
  nsExec::Exec '"$SYSDIR\schtasks.exe" /Delete /TN "HandPulse-Capture" /F'
!macroend
