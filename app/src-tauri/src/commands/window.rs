//! 窗口控制：无边框窗口的原生边缘缩放、托盘退出、打开数据目录。

use tauri::Manager;

use crate::capture::CaptureHandle;

#[tauri::command]
pub fn quit_app(app: tauri::AppHandle) {
    // 先让 aggregator 关闭当前桶、writer drain，再退出；避免退出丢最后一批数据。
    app.state::<CaptureHandle>().shutdown();
    app.exit(0);
}

#[tauri::command]
pub fn open_data_dir(state: tauri::State<'_, CaptureHandle>) -> Result<(), String> {
    let db = state
        .db
        .as_ref()
        .ok_or_else(|| "数据库不可用，无法定位数据目录".to_string())?;
    let dir = db
        .path()
        .parent()
        .ok_or_else(|| "数据库路径没有父目录".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("创建数据目录失败：{e}"))?;

    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("打开资源管理器失败：{e}"))?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map_err(|e| format!("打开文件管理器失败：{e}"))?;
    }
    Ok(())
}

#[tauri::command]
pub fn is_elevated() -> bool {
    crate::capture::windows_raw::elevation_status().1
}

/// 修复采集：按当前采集模式启动/唤醒 helper（普通模式不弹 UAC，完整模式走任务/一次 UAC）。
///
/// 0.9.29 起主程序不再需要整程序提权重启：采集权限只由 helper 的启动方式决定，
/// 这里统一交给 `CaptureHandle::ensure_capture`（保留命令名兼容旧前端）。
#[tauri::command]
pub fn relaunch_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    app.state::<CaptureHandle>().ensure_capture()
}

/// 托盘隐藏/显示。Tauri 的 window.hide() 在当前无边框窗口上不总是生效，
/// 这里直接调用 Win32 ShowWindow，保证隐藏后进程继续采集。
#[tauri::command]
pub fn stage_database_import(bytes: Vec<u8>, app: tauri::AppHandle) -> Result<(), String> {
    const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
    if bytes.len() < 16 || &bytes[..16] != SQLITE_HEADER {
        return Err("选择的文件不是 SQLite 数据库".into());
    }
    if bytes.len() > 200 * 1024 * 1024 {
        return Err("数据库文件超过 200 MB，拒绝导入".into());
    }

    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取数据目录：{e}"))?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
    let staging = dir.join("data.db.import");
    std::fs::write(&staging, &bytes).map_err(|e| format!("写入待导入数据库失败：{e}"))?;

    // 校验表结构，避免把任意 SQLite 文件当 HandPulse 数据库替换进去。
    let valid = (|| -> Result<(), String> {
        let conn = rusqlite::Connection::open(&staging).map_err(|e| e.to_string())?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('bucket','meta')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if count < 2 {
            return Err("这个数据库缺少 HandPulse 的 bucket/meta 表".into());
        }
        Ok(())
    })();
    if let Err(err) = valid {
        let _ = std::fs::remove_file(&staging);
        return Err(err);
    }
    Ok(())
}

/// 启动时应用待导入数据库；先备份当前库，失败则保留原库。
pub fn apply_staged_import(dir: &std::path::Path) {
    let staged = dir.join("data.db.import");
    if !staged.exists() {
        return;
    }
    let target = dir.join("data.db");
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let valid = (|| -> Result<(), String> {
        let conn = rusqlite::Connection::open(&staged).map_err(|e| e.to_string())?;
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('bucket','meta')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if count < 2 {
            return Err("缺少 bucket/meta 表".into());
        }
        Ok(())
    })();
    if let Err(err) = valid {
        eprintln!("[handpulse] 待导入数据库无效，已忽略: {err}");
        let _ = std::fs::remove_file(&staged);
        return;
    }

    if target.exists() {
        let backup = dir.join(format!("data.db.bak-{stamp}"));
        if let Err(err) = std::fs::copy(&target, &backup) {
            eprintln!("[handpulse] 导入前备份失败，取消导入: {err}");
            return;
        }
        let previous = dir.join(format!("data.db.pre-import-{stamp}"));
        let _ = std::fs::remove_file(dir.join("data.db-wal"));
        let _ = std::fs::remove_file(dir.join("data.db-shm"));
        if let Err(err) = std::fs::rename(&target, &previous) {
            eprintln!("[handpulse] 暂存旧数据库失败，取消导入: {err}");
            return;
        }
    }
    match std::fs::rename(&staged, &target) {
        Ok(()) => eprintln!("[handpulse] 数据库导入完成，旧库已备份"),
        Err(err) => {
            eprintln!("[handpulse] 数据库导入失败: {err}");
            let backup = dir.join(format!("data.db.bak-{stamp}"));
            if backup.exists() && !target.exists() {
                let _ = std::fs::copy(&backup, &target);
            }
        }
    }
}

#[tauri::command]
pub fn set_main_hidden(hidden: bool, window: tauri::Window) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            GA_ROOT, GetAncestor, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow,
        };
        let hwnd = window.hwnd().map_err(|e| e.to_string())?;
        // WebView 的 hwnd 可能是子窗口；取根窗口才能隐藏整个应用。
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        let target = if root.0.is_null() { hwnd } else { root };
        unsafe {
            let _ = ShowWindow(target, if hidden { SW_HIDE } else { SW_SHOW });
            if !hidden {
                let _ = SetForegroundWindow(target);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (hidden, window);
    }
    Ok(())
}

#[tauri::command]
pub fn start_resize(direction: String, window: tauri::Window) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
        use windows::Win32::UI::WindowsAndMessaging::{
            HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
            SendMessageW, WM_NCLBUTTONDOWN,
        };
        let hit = match direction.as_str() {
            "East" => HTRIGHT,
            "West" => HTLEFT,
            "North" => HTTOP,
            "South" => HTBOTTOM,
            "NorthEast" => HTTOPRIGHT,
            "NorthWest" => HTTOPLEFT,
            "SouthEast" => HTBOTTOMRIGHT,
            "SouthWest" => HTBOTTOMLEFT,
            _ => return Err(format!("未知缩放方向: {direction}")),
        };
        let hwnd = window.hwnd().map_err(|e| e.to_string())?;
        unsafe {
            let _ = ReleaseCapture();
            SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                Some(WPARAM(hit as usize)),
                Some(LPARAM(0)),
            );
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (direction, window);
    }
    Ok(())
}
#[tauri::command]
pub async fn save_share_png(file_name: String, bytes: Vec<u8>) -> Result<Option<String>, String> {
    if bytes.is_empty() {
        return Err("分享卡图片数据为空".to_string());
    }
    let result: Result<Option<String>, String> = tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("PNG 图片", &["png"])
            .set_file_name(&file_name)
            .save_file();
        let Some(path) = picked else {
            return Ok(None);
        };
        std::fs::write(&path, bytes).map_err(|e| format!("写入分享卡失败：{e}"))?;
        Ok(Some(path.to_string_lossy().to_string()))
    })
    .await
    .map_err(|e| format!("保存窗口线程失败：{e}"))?;
    result
}
#[tauri::command]
pub fn get_autostart_status() -> Result<bool, String> {
    #[cfg(windows)]
    {
        // 开关状态 = 主程序登录启动项（HKCU Run）。采集组件的登录任务只是实现细节：
        // 完整采集时由 set_autostart 负责把任务在「按需 / 登录」两种形态间切换。
        crate::autostart::hkcu_run_present()
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

/// 开机自启：只控制「登录时是否自动启动」，**不改变** captureMode。
///
/// - 开启：写 HKCU Run；完整采集模式下还需要任务带 LogonTrigger（没有就一次 UAC 重新注册）；
/// - 关闭：删 HKCU Run；若任务带 LogonTrigger，则一次 UAC 改回按需任务（保留按需能力）；
/// - 普通采集模式不注册任何最高权限任务，也不弹 UAC。
#[tauri::command]
pub async fn set_autostart(enabled: bool, app: tauri::AppHandle) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || set_autostart_blocking(app, enabled))
        .await
        .map_err(|e| format!("开机自启设置失败：{e}"))?
}

#[cfg(windows)]
fn set_autostart_blocking(app: tauri::AppHandle, enabled: bool) -> Result<bool, String> {
    use crate::capture_prefs::CaptureMode;

    let exe = std::env::current_exe().map_err(|e| format!("无法定位 HandPulse 程序路径：{e}"))?;
    let mode = app.state::<CaptureHandle>().resolved_mode();
    if enabled {
        // 完整采集：先确保登录任务成功（可能弹 UAC），再写 HKCU Run。
        // 反过来的话，用户取消 UAC 时 HKCU Run 已经写入，开关会显示失败但下次仍自启。
        if mode == CaptureMode::Full {
            let helper = crate::autostart::helper_exe(&exe)?;
            crate::autostart::ensure_task_logon(&helper, true)?;
            crate::capture_mode::invalidate_task_cache();
        }
        // 主程序登录启动项（普通权限）
        crate::autostart::set_hkcu_run(&exe)?;
        if mode == CaptureMode::Full {
            // 立即拉一次采集组件；失败不影响开关，客户端会自动重试。
            let _ = crate::autostart::run_capture_task();
        }
        Ok(crate::autostart::hkcu_run_present()?)
    } else {
        // 先删主程序启动项，再处理任务形态。
        crate::autostart::remove_hkcu_run()?;
        let task_registered = crate::autostart::capture_task_exists().unwrap_or(false);
        if task_registered && crate::autostart::capture_task_logon_enabled().unwrap_or(false) {
            // 保留按需任务（完整采集仍可用），只去掉登录触发。
            let helper = crate::autostart::helper_exe(&exe)?;
            crate::autostart::ensure_task_logon(&helper, false)
                .map_err(|e| format!("已关闭主程序自启，但采集组件登录任务未能改回按需：{e}"))?;
            crate::capture_mode::invalidate_task_cache();
        }
        Ok(false)
    }
}

#[cfg(not(windows))]
fn set_autostart_blocking(_app: tauri::AppHandle, _enabled: bool) -> Result<bool, String> {
    Err("仅 Windows 支持开机自启".into())
}

