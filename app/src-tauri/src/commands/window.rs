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

/// 用 UAC 重新启动自己。返回 Err 通常表示用户取消了 UAC。
#[tauri::command]
pub fn relaunch_as_admin(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::HSTRING;

        let exe = std::env::current_exe().map_err(|e| format!("无法定位程序路径：{e}"))?;
        // 新进程启动前先放掉单实例互斥量，否则提权后的新进程会立即退出。
        crate::single_instance::release();
        let operation = HSTRING::from("runas");
        let file = HSTRING::from(exe.to_string_lossy().as_ref());
        let result = unsafe { ShellExecuteW(None, &operation, &file, None, None, SW_SHOWNORMAL) };
        // ShellExecuteW 返回值 <= 32 表示失败；UAC 取消通常是 5 (ERROR_ACCESS_DENIED)。
        if result.0 as isize <= 32 {
            // UAC 被取消时恢复旧实例的锁，应用继续运行。
            let _ = crate::single_instance::acquire();
            return Err(format!(
                "请求管理员权限失败（错误码 {}）",
                result.0 as isize
            ));
        }
        app.state::<CaptureHandle>().shutdown();
        app.exit(0);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Err("仅 Windows 支持以管理员身份重启".into())
    }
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
const AUTOSTART_TASK: &str = "HandPulse-Autostart";

#[cfg(windows)]
fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

#[cfg(windows)]
fn run_schtasks(args: &[&str]) -> Result<std::process::Output, String> {
    hidden_command("schtasks.exe")
        .args(args)
        .output()
        .map_err(|e| format!("无法调用 Windows 任务计划程序：{e}"))
}

#[cfg(windows)]
fn output_message(out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let text = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let text = text.trim();
    if text.is_empty() {
        format!("命令退出码 {}", out.status.code().unwrap_or(-1))
    } else {
        text.lines().take(4).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(windows)]
fn autostart_task_exists() -> Result<bool, String> {
    let out = run_schtasks(&["/Query", "/TN", AUTOSTART_TASK])?;
    Ok(out.status.success())
}

#[cfg(windows)]
fn current_user_name() -> Result<String, String> {
    let out = hidden_command("whoami.exe")
        .output()
        .map_err(|e| format!("无法获取当前用户名：{e}"))?;
    if !out.status.success() {
        return Err(format!("无法获取当前用户名：{}", output_message(&out)));
    }
    let user = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if user.is_empty() {
        return Err("无法获取当前用户名".into());
    }
    Ok(user)
}

#[cfg(windows)]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(windows)]
fn autostart_task_xml(exe: &str, user: &str) -> String {
    let workdir_raw = std::path::Path::new(exe)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let exe = xml_escape(exe);
    let user = xml_escape(user);
    let workdir = xml_escape(&workdir_raw);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>HandPulse 登录 Windows 后自动启动</Description>
    <URI>\{task}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>--autostart</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        task = AUTOSTART_TASK,
        user = user,
        exe = exe,
        workdir = workdir,
    )
}

#[cfg(windows)]
fn write_utf16_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(path, bytes)
}

#[tauri::command]
pub fn get_autostart_status() -> Result<bool, String> {
    #[cfg(windows)]
    {
        autostart_task_exists()
    }
    #[cfg(not(windows))]
    {
        Ok(false)
    }
}

#[tauri::command]
pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    #[cfg(not(windows))]
    {
        let _ = enabled;
        return Err("仅 Windows 支持开机自启".into());
    }

    #[cfg(windows)]
    {
        if !is_elevated() {
            return Err("修改开机自启需要管理员权限。请以管理员身份运行 HandPulse 后再试。".into());
        }
        if !enabled {
            if !autostart_task_exists()? {
                return Ok(false);
            }
            let out = run_schtasks(&["/Delete", "/TN", AUTOSTART_TASK, "/F"])?;
            if !out.status.success() {
                return Err(format!("关闭开机自启失败：{}", output_message(&out)));
            }
            return Ok(false);
        }

        let exe =
            std::env::current_exe().map_err(|e| format!("无法定位 HandPulse 程序路径：{e}"))?;
        if !exe.is_file() {
            return Err("HandPulse 程序路径不存在".into());
        }
        let user = current_user_name()?;
        let exe_text = exe.to_string_lossy().to_string();
        let xml = autostart_task_xml(&exe_text, &user);
        let xml_path =
            std::env::temp_dir().join(format!("handpulse-autostart-{}.xml", std::process::id()));
        write_utf16_file(&xml_path, &xml).map_err(|e| format!("写入任务配置失败：{e}"))?;
        let xml_arg = xml_path.to_string_lossy().to_string();
        let out = run_schtasks(&["/Create", "/TN", AUTOSTART_TASK, "/XML", &xml_arg, "/F"]);
        let _ = std::fs::remove_file(&xml_path);
        let out = out?;
        if !out.status.success() {
            return Err(format!("开启开机自启失败：{}", output_message(&out)));
        }
        Ok(true)
    }
}
#[cfg(all(test, windows))]
mod autostart_tests {
    use super::*;

    #[test]
    fn task_xml_escapes_path_and_contains_launch_args() {
        let xml = autostart_task_xml(r"C:\Program Files\A&B\handpulse.exe", r"DOMAIN\user");
        assert!(xml.contains(r"C:\Program Files\A&amp;B\handpulse.exe"));
        assert!(xml.contains("<Arguments>--autostart</Arguments>"));
        assert!(xml.contains(r"<WorkingDirectory>C:\Program Files\A&amp;B</WorkingDirectory>"));
        assert!(xml.contains(r"<UserId>DOMAIN\user</UserId>"));
    }

    #[test]
    fn xml_escape_covers_attribute_chars() {
        assert_eq!(
            xml_escape(r#"a&b<c>d"e'f"#),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
    }
}
