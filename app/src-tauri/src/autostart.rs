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

/// helper CLI：注册**按需**任务（不带登录触发器）并立即触发一次。
///
/// 由 helper 自己执行，因此首次会弹一次 UAC；主程序始终 asInvoker。
/// 必须与 helper 的 `--register-capture-task` 保持一致。
pub const HELPER_REGISTER_ARG: &str = "--register-capture-task";
/// helper CLI：注册**登录**任务（带 `LogonTrigger`，开机自启 + 完整采集），并触发一次。
pub const HELPER_AUTOSTART_ARG: &str = "--configure-autostart";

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

/// 查询采集组件任务是否带**启用**的登录触发器（`schtasks /Query /TN <task> /XML`）。
///
/// 普通权限即可执行，不弹 UAC。任务不存在或查询失败时返回错误。
///
/// 注意：带 `LogonTrigger` = 登录任务（开机静默拉起管理员 helper）；
/// 没有 `LogonTrigger`（或块内 `<Enabled>false</Enabled>`）= 按需任务。
#[cfg(windows)]
#[allow(dead_code)] // 由启动/自启决策接线（capture_mode，并行开发中）
pub fn capture_task_logon_enabled() -> Result<bool, String> {
    let out = run_schtasks(&["/Query", "/TN", CAPTURE_TASK, "/XML"])?;
    if !out.status.success() {
        return Err(format!("查询采集组件任务失败：{}", output_message(&out)));
    }
    Ok(logon_trigger_enabled(&decode_schtasks_output(&out.stdout)))
}

/// 解码 `schtasks.exe` 的输出。
///
/// `schtasks /Query /XML` 在管道/重定向下输出 **UTF-16LE（带 `FF FE` BOM）**，
/// 而普通控制台消息多为 UTF-8；这里认 BOM 优先解码 UTF-16，其余按 UTF-8 容错解码。
/// 纯函数，便于测试。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn decode_schtasks_output(bytes: &[u8]) -> String {
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        decode_utf16(&bytes[2..], false)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        decode_utf16(&bytes[2..], true)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    // 去掉可能残留的 BOM 字符，避免影响后续 XML 匹配。
    text.trim_start_matches('\u{feff}').to_string()
}

#[cfg_attr(not(windows), allow(dead_code))]
fn decode_utf16(bytes: &[u8], big_endian: bool) -> String {
    let units = (0..bytes.len() / 2).map(|index| {
        let pair = &bytes[index * 2..index * 2 + 2];
        if big_endian {
            u16::from_be_bytes([pair[0], pair[1]])
        } else {
            u16::from_le_bytes([pair[0], pair[1]])
        }
    });
    let mut text = String::with_capacity(bytes.len() / 2);
    for unit in char::decode_utf16(units) {
        text.push(unit.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    text
}

/// 从任务 XML 判断是否存在启用的登录触发器。
///
/// - 没有 `<LogonTrigger>` → `false`（按需任务）；
/// - 块内 `<Enabled>` 为 `false` → `false`；
/// - 其他情况 → `true`。XML 不完整（缺少闭合标签）按 `false` 处理：
///   宁可多一次重新注册，也不要误判成「已启用」而漏掉关闭自启。
#[cfg_attr(not(windows), allow(dead_code))]
fn logon_trigger_enabled(xml: &str) -> bool {
    const OPEN: &str = "<LogonTrigger";
    const CLOSE: &str = "</LogonTrigger>";
    let Some(open_at) = xml.find(OPEN) else {
        return false;
    };
    let rest = &xml[open_at + OPEN.len()..];
    let Some(gt) = rest.find('>') else {
        return false;
    };
    // `<LogonTrigger/>` 自闭合：没有 Enabled 子元素，视为启用（默认 true）。
    if rest[..gt].trim_end().ends_with('/') {
        return true;
    }
    let block = &rest[gt + 1..];
    let Some(end_at) = block.find(CLOSE) else {
        return false;
    };
    let block = &block[..end_at];
    match block.find("<Enabled>") {
        Some(start) => {
            let value = &block[start + "<Enabled>".len()..];
            match value.find("</Enabled>") {
                Some(end) => !value[..end].trim().eq_ignore_ascii_case("false"),
                None => true,
            }
        }
        None => true,
    }
}

/// 以普通权限启动 helper（`--helper`），不等待退出、不弹 UAC。
#[cfg(windows)]
pub fn launch_helper_normal(exe: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new(exe)
        .arg("--helper")
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map(|_child| ())
        .map_err(|err| format!("启动采集组件失败：{err}"))
}

/// 通过 helper 注册/更新采集任务（会弹一次 UAC）。
///
/// `with_logon = true` → 登录任务（开机自启），`false` → 按需任务。
pub fn register_task_via_helper(exe: &Path, with_logon: bool) -> Result<(), String> {
    run_elevated_and_wait(
        exe,
        if with_logon {
            HELPER_AUTOSTART_ARG
        } else {
            HELPER_REGISTER_ARG
        },
    )
}

/// 让任务的登录触发器与 `enabled` 对齐（仅在需要变更时弹一次 UAC）。
///
/// - 任务不存在 → 注册（`enabled` 决定按需/登录形态）；
/// - 任务存在但 logon 状态不一致 → 重新注册；
/// - 状态一致 → 不做任何事（不弹 UAC）。
pub fn ensure_task_logon(exe: &Path, enabled: bool) -> Result<(), String> {
    if !capture_task_exists()? {
        return register_task_via_helper(exe, enabled);
    }
    if capture_task_logon_enabled()? == enabled {
        return Ok(());
    }
    register_task_via_helper(exe, enabled)
}

/// 以管理员身份运行 helper 并等待退出（注册/删除计划任务用，会弹一次 UAC）。
#[cfg(windows)]
pub fn run_elevated_and_wait(exe: &Path, args: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR};

    const ELEVATED_WAIT_MS: u32 = 60_000;

    let operation = HSTRING::from("runas");
    let file = HSTRING::from(exe.to_string_lossy().as_ref());
    let parameters = HSTRING::from(args);
    // 显式指定工作目录为 helper 所在目录，避免继承主程序任意 CWD。
    let directory = exe
        .parent()
        .map(|p| HSTRING::from(p.to_string_lossy().as_ref()));
    let lp_directory = directory
        .as_ref()
        .map(|d| PCWSTR(d.as_ptr()))
        .unwrap_or(PCWSTR::null());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(operation.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        lpDirectory: lp_directory,
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut info) } {
        return Err(if win32_code(&err) == Some(1223) {
            "已取消管理员授权，采集任务没有变更".to_string()
        } else {
            format!("请求管理员权限失败：{err}")
        });
    }
    if info.hProcess.is_invalid() {
        return Ok(());
    }
    let wait = unsafe { WaitForSingleObject(info.hProcess, ELEVATED_WAIT_MS) };
    if wait == WAIT_TIMEOUT {
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
        return Err("等待采集组件配置超时（60 秒），请检查系统权限或重试".to_string());
    }
    if wait != WAIT_OBJECT_0 {
        unsafe {
            let _ = CloseHandle(info.hProcess);
        }
        return Err(format!("等待采集组件配置异常（等待状态 {}）", wait.0));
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

#[cfg(windows)]
fn system_tool_path(exe: &str) -> PathBuf {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if len > 0 && len < buf.len() {
        let dir = String::from_utf16_lossy(&buf[..len]);
        return PathBuf::from(dir).join(exe);
    }
    if len >= buf.len() {
        let mut big = vec![0u16; len + 1];
        let len2 = unsafe { GetSystemDirectoryW(Some(&mut big)) } as usize;
        if len2 > 0 && len2 < big.len() {
            let dir = String::from_utf16_lossy(&big[..len2]);
            return PathBuf::from(dir).join(exe);
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        return PathBuf::from(root).join("System32").join(exe);
    }
    PathBuf::from(exe)
}

#[cfg(windows)]
fn run_schtasks(args: &[&str]) -> Result<std::process::Output, String> {
    let schtasks = system_tool_path("schtasks.exe");
    hidden_command(&schtasks)
        .args(args)
        .output()
        .map_err(|e| format!("无法调用 Windows 任务计划程序：{e}"))
}

#[cfg(windows)]
fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// 按系统 OEM 代码页解码控制台输出（`schtasks.exe` 中文错误信息为 CP_OEMCP）；失败回退 UTF-8。
#[cfg(windows)]
fn decode_console(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    if bytes.is_empty() {
        return String::new();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_schtasks_output(bytes);
    }
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let len = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if len <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buffer = vec![0u16; len as usize];
        let written = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut buffer));
        if written <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&buffer[..written as usize])
    }
}

#[cfg(windows)]
fn output_message(out: &std::process::Output) -> String {
    let stderr = decode_console(&out.stderr);
    let stdout = decode_console(&out.stdout);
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
pub fn capture_task_logon_enabled() -> Result<bool, String> {
    Ok(false)
}

#[cfg(not(windows))]
pub fn launch_helper_normal(_exe: &Path) -> Result<(), String> {
    Err("仅 Windows 支持启动采集组件".into())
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

    #[test]
    fn helper_cli_args_are_stable() {
        // 这些参数由 helper 命令行解析，改了必须两边一起改。
        assert_eq!(HELPER_REGISTER_ARG, "--register-capture-task");
        assert_eq!(HELPER_AUTOSTART_ARG, "--configure-autostart");
    }

    #[test]
    fn helper_cli_args_match_helper_crate() {
        // 主程序侧注册/更新任务时拼的参数必须与 helper 解析的常量一致。
        use handpulse_capture_helper::autostart as helper;
        assert_eq!(HELPER_REGISTER_ARG, helper::REGISTER_ARG);
        assert_eq!(HELPER_AUTOSTART_ARG, helper::AUTOSTART_ARG);
    }

    fn utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn decode_schtasks_output_handles_utf16le_bom() {
        // schtasks /Query /XML 在管道里的真实形态。
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n<Task><Enabled>true</Enabled></Task>\r\n";
        assert_eq!(decode_schtasks_output(&utf16le_with_bom(xml)), xml);
        // 中文描述不能被破坏
        let chinese = "<Description>HandPulse 采集组件（管理员）</Description>";
        assert_eq!(decode_schtasks_output(&utf16le_with_bom(chinese)), chinese);
    }

    #[test]
    fn decode_schtasks_output_handles_utf16be_bom() {
        let mut bytes = vec![0xFE, 0xFF];
        for unit in "<Task/>".encode_utf16() {
            bytes.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_schtasks_output(&bytes), "<Task/>");
    }

    #[test]
    fn decode_schtasks_output_handles_utf8() {
        assert_eq!(decode_schtasks_output(b""), "");
        assert_eq!(decode_schtasks_output(b"<Task/>"), "<Task/>");
        assert_eq!(decode_schtasks_output("采集组件".as_bytes()), "采集组件");
        // 带 UTF-8 BOM 时不保留 BOM 字符
        assert_eq!(
            decode_schtasks_output("\u{feff}<Task/>".as_bytes()),
            "<Task/>"
        );
    }

    #[test]
    fn decode_schtasks_output_is_lossy_on_bad_bytes() {
        // 奇数长度 UTF-16：尾部丢弃，不 panic
        assert_eq!(decode_schtasks_output(&[0xFF, 0xFE, 0x41]), "");
        // 非法 UTF-8：替换字符兜底，不 panic
        assert!(!decode_schtasks_output(&[0x80, 0x81]).is_empty());
    }

    #[test]
    fn logon_trigger_detected_in_task_xml() {
        let xml = r#"<Task><Triggers><LogonTrigger><Enabled>true</Enabled><UserId>S-1-5-21-1</UserId></LogonTrigger></Triggers></Task>"#;
        assert!(logon_trigger_enabled(xml));
    }

    #[test]
    fn missing_logon_trigger_means_on_demand_task() {
        assert!(!logon_trigger_enabled("<Task><Triggers /></Task>"));
        // 只有启动触发器不等于登录任务
        let boot = r#"<Task><Triggers><BootTrigger><Enabled>true</Enabled></BootTrigger></Triggers></Task>"#;
        assert!(!logon_trigger_enabled(boot));
    }

    #[test]
    fn disabled_logon_trigger_is_not_counted() {
        for enabled in ["false", "FALSE", " False "] {
            let xml =
                format!("<Task><LogonTrigger><Enabled>{enabled}</Enabled></LogonTrigger></Task>");
            assert!(!logon_trigger_enabled(&xml), "Enabled={enabled:?}");
        }
    }

    #[test]
    fn logon_trigger_without_enabled_defaults_to_enabled() {
        assert!(logon_trigger_enabled(
            "<Task><LogonTrigger><UserId>S-1-5</UserId></LogonTrigger></Task>"
        ));
        // 自闭合按默认 true 处理
        assert!(logon_trigger_enabled(
            "<Task><Triggers><LogonTrigger/></Triggers></Task>"
        ));
    }

    #[test]
    fn settings_enabled_flag_does_not_affect_logon_trigger() {
        let xml = r#"<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers><Settings><Enabled>false</Enabled></Settings></Task>"#;
        assert!(logon_trigger_enabled(xml));
    }

    #[test]
    fn malformed_task_xml_is_not_treated_as_logon() {
        assert!(!logon_trigger_enabled(""));
        // 缺闭合标签：按未启用处理，宁可多一次重新注册，也不要误判为已启用。
        assert!(!logon_trigger_enabled(
            "<Task><LogonTrigger><Enabled>true</Enabled>"
        ));
    }

    #[test]
    fn utf16_xml_with_disabled_logon_trigger_is_decoded_and_parsed() {
        let xml = "<Task><Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers></Task>";
        assert!(!logon_trigger_enabled(&decode_schtasks_output(
            &utf16le_with_bom(xml)
        )));
    }
}
