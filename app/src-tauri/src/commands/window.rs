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

const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const MAX_IMPORT_BYTES: u64 = 500 * 1024 * 1024;

/// 以只读模式校验待导入的 SQLite 文件：
/// 1. `PRAGMA quick_check` 必须返回 `ok`；
/// 2. 必须包含 `bucket` 与 `meta` 表；
/// 3. `PRAGMA user_version` 不能高于当前支持的 `SCHEMA_VERSION`。
fn validate_import_db(path: &std::path::Path) -> Result<(), String> {
    use std::io::Read;

    let mut head = [0u8; 16];
    let mut file = std::fs::File::open(path).map_err(|e| format!("无法打开所选文件：{e}"))?;
    file.read_exact(&mut head)
        .map_err(|_| "选择的文件不是 SQLite 数据库".to_string())?;
    drop(file);
    if head != SQLITE_HEADER {
        return Err("选择的文件不是 SQLite 数据库".into());
    }

    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = rusqlite::Connection::open_with_flags(path, flags)
        .map_err(|e| format!("无法以只读方式打开数据库：{e}"))?;

    let check: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(|e| format!("校验数据库完整性失败：{e}"))?;
    if !check.eq_ignore_ascii_case("ok") {
        return Err(format!("数据库完整性校验未通过：{check}"));
    }

    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('bucket','meta')",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("校验数据库表结构失败：{e}"))?;
    if count < 2 {
        return Err("这个数据库缺少 HandPulse 的 bucket/meta 表".into());
    }

    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| format!("读取数据库版本失败：{e}"))?;
    if version > crate::storage::schema::SCHEMA_VERSION {
        return Err(format!(
            "数据库 schema 版本 {version} 高于当前程序支持的 {}，请先升级 HandPulse",
            crate::storage::schema::SCHEMA_VERSION
        ));
    }

    validate_import_traces(&conn)?;

    Ok(())
}

/// 导入校验：若存在 `trace_chunk` 表，检查列结构并逐块确认载荷可解码。
///
/// 错误信息只包含时间戳/错误原因，绝不输出坐标。
fn validate_import_traces(conn: &rusqlite::Connection) -> Result<(), String> {
    let has_trace: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='trace_chunk'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| format!("校验轨迹表失败：{e}"))?;
    if has_trace == 0 {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("PRAGMA table_info(trace_chunk)")
        .map_err(|e| format!("读取轨迹表结构失败：{e}"))?;
    let columns: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| format!("读取轨迹表结构失败：{e}"))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("读取轨迹表结构失败：{e}"))?;
    for required in ["start_ts", "end_ts", "points"] {
        if !columns.iter().any(|c| c == required) {
            return Err(format!("轨迹表缺少 {required} 列，无法导入"));
        }
    }
    let mut decoder = crate::storage::trace::TraceDecoder::new()
        .map_err(|e| format!("初始化轨迹解码器失败：{e}"))?;
    let mut stmt = conn
        .prepare("SELECT start_ts, end_ts, points FROM trace_chunk")
        .map_err(|e| format!("读取轨迹数据失败：{e}"))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| format!("读取轨迹数据失败：{e}"))?;
    while let Some(row) = rows.next().map_err(|e| format!("读取轨迹数据失败：{e}"))? {
        let start_ts: i64 = row.get(0).map_err(|e| format!("读取轨迹时间戳失败：{e}"))?;
        let end_ts: i64 = row.get(1).map_err(|e| format!("读取轨迹时间戳失败：{e}"))?;
        let blob: Vec<u8> = row.get(2).map_err(|e| format!("读取轨迹载荷失败：{e}"))?;
        if start_ts > end_ts {
            return Err(format!(
                "轨迹块时间范围无效（start_ts={start_ts} > end_ts={end_ts}）"
            ));
        }
        decoder
            .validate(&blob)
            .map_err(|e| format!("轨迹块无法解码（start_ts={start_ts}）：{e}"))?;
    }
    Ok(())
}

/// 打开原生文件选择器，直接从磁盘校验并暂存待导入数据库（不经 JSON IPC 传字节）。
///
/// 返回 `Ok(false)` 表示用户取消，`Ok(true)` 表示已暂存成功，重启后生效。
#[tauri::command]
pub async fn pick_and_stage_database_import(app: tauri::AppHandle) -> Result<bool, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("无法获取数据目录：{e}"))?;
    tauri::async_runtime::spawn_blocking(move || {
        let picked = rfd::FileDialog::new()
            .add_filter("HandPulse 数据库", &["db", "sqlite", "sqlite3"])
            .pick_file();
        let Some(src) = picked else {
            return Ok(false);
        };
        let meta = std::fs::metadata(&src).map_err(|e| format!("无法读取所选文件信息：{e}"))?;
        if !meta.is_file() {
            return Err("选择的路径不是普通文件".into());
        }
        if meta.len() > MAX_IMPORT_BYTES {
            return Err("数据库文件超过 500 MB，拒绝导入".into());
        }
        validate_import_db(&src)?;

        std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
        let tmp = dir.join("data.db.import.tmp");
        let staging = dir.join("data.db.import");
        if let Err(err) = std::fs::copy(&src, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("复制待导入数据库失败：{err}"));
        }
        if let Err(err) = std::fs::rename(&tmp, &staging) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("暂存待导入数据库失败：{err}"));
        }
        Ok(true)
    })
    .await
    .map_err(|e| format!("导入选择线程失败：{e}"))?
}

/// 兼容旧前端的字节数组导入入口；同样执行只读完整性与 schema 版本校验。
#[tauri::command]
pub fn stage_database_import(bytes: Vec<u8>, app: tauri::AppHandle) -> Result<(), String> {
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

    // 校验表结构、完整性与版本，避免把任意/损坏/未来版本 SQLite 文件替换进去。
    if let Err(err) = validate_import_db(&staging) {
        let _ = std::fs::remove_file(&staging);
        return Err(err);
    }
    Ok(())
}

/// 启动时应用待导入数据库；先截断 WAL 并备份当前库，失败则保留原库。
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

    if let Err(err) = validate_import_db(&staged) {
        eprintln!("[handpulse] 待导入数据库无效，已忽略: {err}");
        let _ = std::fs::remove_file(&staged);
        return;
    }

    let mut previous: Option<std::path::PathBuf> = None;
    if target.exists() {
        // 先把现有库的 WAL 合并回主文件再备份，避免备份缺少最近写入的数据。
        if let Ok(conn) = rusqlite::Connection::open(&target) {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
        }
        let backup = dir.join(format!("data.db.bak-{stamp}"));
        if let Err(err) = std::fs::copy(&target, &backup) {
            eprintln!("[handpulse] 导入前备份失败，取消导入: {err}");
            return;
        }
        let prev = dir.join(format!("data.db.pre-import-{stamp}"));
        let _ = std::fs::remove_file(dir.join("data.db-wal"));
        let _ = std::fs::remove_file(dir.join("data.db-shm"));
        if let Err(err) = std::fs::rename(&target, &prev) {
            eprintln!("[handpulse] 暂存旧数据库失败，取消导入: {err}");
            return;
        }
        previous = Some(prev);
    }
    match std::fs::rename(&staged, &target) {
        Ok(()) => {
            if let Some(prev) = previous {
                let _ = std::fs::remove_file(&prev);
            }
            eprintln!("[handpulse] 数据库导入完成，旧库已备份");
        }
        Err(err) => {
            eprintln!("[handpulse] 数据库导入失败: {err}");
            if let Some(prev) = previous
                && prev.exists()
                && !target.exists()
            {
                let _ = std::fs::rename(&prev, &target);
            } else {
                let backup = dir.join(format!("data.db.bak-{stamp}"));
                if backup.exists() && !target.exists() {
                    let _ = std::fs::copy(&backup, &target);
                }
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
            let res = crate::autostart::ensure_task_logon(&helper, true);
            crate::capture_mode::invalidate_task_cache();
            res?;
        }
        // 主程序登录启动项（普通权限）
        crate::autostart::set_hkcu_run(&exe)?;
        crate::capture_mode::invalidate_task_cache();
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
            let res = crate::autostart::ensure_task_logon(&helper, false)
                .map_err(|e| format!("已关闭主程序自启，但采集组件登录任务未能改回按需：{e}"));
            crate::capture_mode::invalidate_task_cache();
            res?;
        } else {
            crate::capture_mode::invalidate_task_cache();
        }
        Ok(false)
    }
}

#[cfg(not(windows))]
fn set_autostart_blocking(_app: tauri::AppHandle, _enabled: bool) -> Result<bool, String> {
    Err("仅 Windows 支持开机自启".into())
}
