//! 主程序侧的自启与采集组件任务管理（Phase 4）。
//!
//! 架构：
//! - 登录启动主程序：`HKCU\...\Run` 的 `HandPulse` = `"<exe>" --autostart`（普通权限，不弹 UAC）；
//! - 登录启动采集组件：计划任务 `HandPulse-Capture`（HighestAvailable），由 helper 的
//!   `--configure-autostart` 注册（首次会弹一次 UAC）；
//! - 旧版 `HandPulse-Autostart`（以管理员启动整个 HandPulse）在注册新任务时清理。
//!
//! 主程序本身始终 asInvoker：这里只做注册表读写、任务查询/触发，以及调用 helper 配置。

use std::path::{Path, PathBuf};

/// 采集组件计划任务名；必须与 `handpulse-capture-helper::autostart::CAPTURE_TASK` 一致。
pub const CAPTURE_TASK: &str = "HandPulse-Capture";
/// 采集组件可执行文件名（与主程序同目录）。
pub const HELPER_EXE: &str = "handpulse-capture-helper.exe";

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const RUN_VALUE: &str = "HandPulse";

/// HKCU Run 里应写入的命令行。
pub fn autostart_command(exe: &Path) -> String {
    format!("\"{}\" --autostart", exe.display())
}

/// 采集组件路径：与主程序同目录。
pub fn helper_exe(main_exe: &Path) -> Result<PathBuf, String> {
    let dir = main_exe
        .parent()
        .ok_or_else(|| "无法定位 HandPulse 程序目录".to_string())?;
    let helper = dir.join(HELPER_EXE);
    if !helper.is_file() {
        return Err(format!(
            "找不到采集组件 {}：请确认安装目录完整",
            helper.display()
        ));
    }
    Ok(helper)
}

#[cfg(windows)]
fn check_win32(code: windows::Win32::Foundation::WIN32_ERROR, action: &str) -> Result<(), String> {
    if code == windows::Win32::Foundation::ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{action}（Win32 错误 {}）", code.0))
    }
}

/// 写入（或覆盖）HKCU Run 启动项。
#[cfg(windows)]
pub fn set_hkcu_run(exe: &Path) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    let key = HSTRING::from(RUN_KEY);
    let value = HSTRING::from(RUN_VALUE);
    let command = autostart_command(exe);
    let mut bytes: Vec<u8> = command
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    bytes.extend_from_slice(&[0, 0]); // REG_SZ 需要 NUL 结尾

    let mut hkey = HKEY::default();
    unsafe {
        check_win32(
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut hkey,
            ),
            "打开自启注册表失败",
        )
    }?;
    let result =
        unsafe { RegSetValueExW(hkey, PCWSTR(value.as_ptr()), None, REG_SZ, Some(&bytes)) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    check_win32(result, "写入自启注册表失败")
}

/// 删除 HKCU Run 启动项（不存在不算错误）。
#[cfg(windows)]
pub fn remove_hkcu_run() -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    let key = HSTRING::from(RUN_KEY);
    let value = HSTRING::from(RUN_VALUE);
    let mut hkey = HKEY::default();
    unsafe {
        check_win32(
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                None,
                KEY_SET_VALUE,
                &mut hkey,
            ),
            "打开自启注册表失败",
        )
    }?;
    let result = unsafe { RegDeleteValueW(hkey, PCWSTR(value.as_ptr())) };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if result == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check_win32(result, "删除自启注册表失败")
}

/// HKCU Run 是否存在 `HandPulse` 启动项。
#[cfg(windows)]
pub fn hkcu_run_present() -> Result<bool, String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{HSTRING, PCWSTR};

    let key = HSTRING::from(RUN_KEY);
    let value = HSTRING::from(RUN_VALUE);
    let mut hkey = HKEY::default();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            None,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if opened == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    check_win32(opened, "打开自启注册表失败")?;
    let mut len = 0u32;
    let result = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value.as_ptr()),
            None,
            None,
            None,
            Some(&mut len as *mut u32),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if result == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    check_win32(result, "读取自启注册表失败")?;
    Ok(len > 0)
}

/// 计划任务是否存在。
#[cfg(windows)]
pub fn capture_task_exists() -> Result<bool, String> {
    let out = run_schtasks(&["/Query", "/TN", CAPTURE_TASK])?;
    Ok(out.status.success())
}

/// 触发计划任务，让采集组件立即启动（不弹 UAC；任务不存在时返回错误）。
#[cfg(windows)]
pub fn run_capture_task() -> Result<(), String> {
    let out = run_schtasks(&["/Run", "/TN", CAPTURE_TASK])?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("启动采集组件任务失败：{}", output_message(&out)))
    }
}

/// 以管理员身份运行 helper 并等待退出（注册/删除计划任务用，会弹一次 UAC）。
#[cfg(windows)]
pub fn run_elevated_and_wait(exe: &Path, args: &str) -> Result<(), String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR};

    let operation = HSTRING::from("runas");
    let file = HSTRING::from(exe.to_string_lossy().as_ref());
    let parameters = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(operation.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(if win32_code(&err) == Some(1223) {
            "已取消管理员授权，开机自启没有变更".to_string()
        } else {
            format!("请求管理员权限失败：{err}")
        });
    }
    if info.hProcess.is_invalid() {
        return Ok(());
    }
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
    }
    let mut code = 0u32;
    let result = unsafe { GetExitCodeProcess(info.hProcess, &mut code) };
    unsafe {
        let _ = CloseHandle(info.hProcess);
    }
    result.map_err(|e| format!("等待采集组件配置失败：{e}"))?;
    if code != 0 {
        return Err(format!("采集组件配置失败（退出码 {code}）"));
    }
    Ok(())
}

/// 用 UAC 启动一次 helper（不注册登录任务、不等待退出）。
#[cfg(windows)]
pub fn launch_helper_elevated(exe: &Path) -> Result<(), String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR};

    let operation = HSTRING::from("runas");
    let file = HSTRING::from(exe.to_string_lossy().as_ref());
    let parameters = HSTRING::from("--helper");
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(operation.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(if win32_code(&err) == Some(1223) {
            "已取消管理员授权，采集组件未启动".to_string()
        } else {
            format!("启动采集组件失败：{err}")
        });
    }
    if !info.hProcess.is_invalid() {
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn launch_helper_elevated(_exe: &Path) -> Result<(), String> {
    Err("仅 Windows 支持启动采集组件".into())
}

#[cfg(windows)]
fn run_schtasks(args: &[&str]) -> Result<std::process::Output, String> {
    hidden_command("schtasks.exe")
        .args(args)
        .output()
        .map_err(|e| format!("无法调用 Windows 任务计划程序：{e}"))
}

#[cfg(windows)]
fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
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
fn win32_code(err: &windows::core::Error) -> Option<u32> {
    let hr = err.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        Some(hr & 0xFFFF)
    } else {
        None
    }
}

#[cfg(not(windows))]
pub fn set_hkcu_run(_exe: &Path) -> Result<(), String> {
    Err("仅 Windows 支持开机自启".into())
}

#[cfg(not(windows))]
pub fn remove_hkcu_run() -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn hkcu_run_present() -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn capture_task_exists() -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn run_capture_task() -> Result<(), String> {
    Err("仅 Windows 支持采集组件计划任务".into())
}

#[cfg(not(windows))]
pub fn run_elevated_and_wait(_exe: &Path, _args: &str) -> Result<(), String> {
    Err("仅 Windows 支持开机自启".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_quotes_path() {
        let cmd = autostart_command(Path::new(r"C:\Program Files\HandPulse\handpulse.exe"));
        assert_eq!(
            cmd,
            r#""C:\Program Files\HandPulse\handpulse.exe" --autostart"#
        );
        assert!(cmd.ends_with(" --autostart"));
    }

    #[test]
    fn helper_exe_is_sibling_of_main() {
        let dir = std::env::temp_dir().join(format!("hp-helper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let helper = dir.join(HELPER_EXE);
        std::fs::write(&helper, b"").unwrap();
        let main = dir.join("handpulse.exe");
        assert_eq!(helper_exe(&main).unwrap(), helper);
        std::fs::remove_file(&helper).unwrap();
        // 不存在时要给出可读错误
        assert!(helper_exe(&main).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_name_matches_helper_crate() {
        // 主程序与 helper 必须用同一个任务名，否则触发/删除会错位。
        assert_eq!(
            CAPTURE_TASK,
            handpulse_capture_helper::autostart::CAPTURE_TASK
        );
    }
}
