//! 计划任务注册：`HandPulse-Capture`（登录触发、管理员权限）。
//!
//! 只有 `--configure-autostart` / `--remove-autostart` 会走到这里；helper 带
//! `requireAdministrator` 清单，所以这两个模式会弹一次 UAC，这正是设计要的
//! “首次配置只提权一次”。主程序全程 asInvoker。

use std::path::Path;

use crate::HelperError;

/// 采集组件计划任务名。
pub const CAPTURE_TASK: &str = "HandPulse-Capture";
/// 旧版「整个 HandPulse 以管理员启动」的计划任务，注册新任务时顺手清理。
pub const LEGACY_TASK: &str = "HandPulse-Autostart";

pub fn task_xml(exe: &str, user: &str) -> String {
    let workdir = Path::new(exe)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let exe = xml_escape(exe);
    let user = xml_escape(user);
    let workdir = xml_escape(&workdir);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>HandPulse 采集组件：登录后以管理员权限启动</Description>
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
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>3</Count>
    </RestartOnFailure>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>--helper</Arguments>
      <WorkingDirectory>{workdir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        task = CAPTURE_TASK,
        user = user,
        exe = exe,
        workdir = workdir,
    )
}

pub fn create_args(xml_path: &str) -> Vec<String> {
    vec![
        "/Create".into(),
        "/TN".into(),
        CAPTURE_TASK.into(),
        "/XML".into(),
        xml_path.into(),
        "/F".into(),
    ]
}

pub fn delete_args(task: &str) -> Vec<String> {
    vec!["/Delete".into(), "/TN".into(), task.into(), "/F".into()]
}

pub fn run_args(task: &str) -> Vec<String> {
    vec!["/Run".into(), "/TN".into(), task.into()]
}

pub fn query_args(task: &str) -> Vec<String> {
    vec!["/Query".into(), "/TN".into(), task.into()]
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 注册/更新采集组件任务、清理旧任务并立即启动一次。
#[cfg(windows)]
pub fn configure() -> Result<(), HelperError> {
    let exe = std::env::current_exe()
        .map_err(|e| HelperError::Internal(format!("无法定位采集组件路径：{e}")))?;
    // UserId 优先用 SID：中文计算机名/用户名在 GBK 控制台输出里会被 UTF-8 解码破坏，
    // 直接写用户名会得到非法 XML 值（schtasks 报 (10,31):UserId:）。
    // Task Scheduler 的 XML 支持 SID，且 SID 是纯 ASCII，最稳。
    let user = current_user_sid()
        .map(Ok)
        .unwrap_or_else(current_user_name)?;
    let xml = task_xml(&exe.to_string_lossy(), &user);
    crate::diag::log(format!(
        "configure-autostart exe={} user={user}",
        exe.display()
    ));
    let xml_path =
        std::env::temp_dir().join(format!("handpulse-capture-task-{}.xml", std::process::id()));
    write_utf16_file(&xml_path, &xml)
        .map_err(|e| HelperError::Internal(format!("写入任务配置失败：{e}")))?;
    let args = create_args(&xml_path.to_string_lossy());
    let out = run_schtasks(&args);
    let _ = std::fs::remove_file(&xml_path);
    let out = out.map_err(|e| HelperError::Internal(format!("无法调用任务计划程序：{e}")))?;
    if !out.status.success() {
        crate::diag::log(format!("task xml that failed:\n{xml}"));
        return Err(HelperError::Internal(format!(
            "注册计划任务失败：{}",
            output_message(&out)
        )));
    }
    // 旧任务会以管理员权限启动整个 HandPulse，已被新架构取代，顺手清掉。
    let _ = run_schtasks(&delete_args(LEGACY_TASK));
    // 收紧任务文件 ACL：SYSTEM/Administrators 完全控制，当前用户只读
    // （只读已够 Query/Run，但不允许普通权限进程修改/删除任务）。
    harden_task_acl();
    // 立即启动一次；任务已在运行时 schtasks 的返回值不保证成功，忽略即可。
    let _ = run_schtasks(&run_args(CAPTURE_TASK));
    Ok(())
}

/// 删除采集组件任务与旧任务（关闭开机自启时用）。
#[cfg(windows)]
pub fn remove() -> Result<(), HelperError> {
    if task_exists(CAPTURE_TASK)? {
        let out = run_schtasks(&delete_args(CAPTURE_TASK))
            .map_err(|e| HelperError::Internal(format!("无法调用任务计划程序：{e}")))?;
        if !out.status.success() {
            return Err(HelperError::Internal(format!(
                "删除计划任务失败：{}",
                output_message(&out)
            )));
        }
    }
    let _ = run_schtasks(&delete_args(LEGACY_TASK));
    Ok(())
}

/// helper 启动时清理旧任务（已在管理员权限下运行，无需额外 UAC）。
#[cfg(windows)]
pub fn cleanup_legacy_task() {
    let _ = run_schtasks(&delete_args(LEGACY_TASK));
}

#[cfg(not(windows))]
pub fn cleanup_legacy_task() {}

#[cfg(not(windows))]
pub fn configure() -> Result<(), HelperError> {
    Err(HelperError::Internal("仅 Windows 支持计划任务".into()))
}

#[cfg(not(windows))]
pub fn remove() -> Result<(), HelperError> {
    Err(HelperError::Internal("仅 Windows 支持计划任务".into()))
}

/// 收紧计划任务文件 ACL。
///
/// `%SystemRoot%\System32\Tasks\<task>` 是任务定义文件：
/// - SYSTEM / Administrators 完全控制（卸载、更新、重新注册需要）；
/// - 当前用户只读（`schtasks /Query`、`/Run` 实测可用，但不能改/删任务）。
///
/// 失败只记录日志，不影响任务本身（任务仍然可用）。
#[cfg(windows)]
pub fn harden_task_acl() {
    let Some(root) = std::env::var_os("SystemRoot") else {
        return;
    };
    let task_file = std::path::PathBuf::from(root)
        .join("System32")
        .join("Tasks")
        .join(CAPTURE_TASK);
    if !task_file.is_file() {
        return;
    }
    let Some(sid) = current_user_sid() else {
        crate::diag::log("harden_task_acl: 无法获取当前用户 SID");
        return;
    };
    let mut args: Vec<std::ffi::OsString> = vec![
        task_file.into_os_string(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        "*S-1-5-18:(F)".into(),
        "*S-1-5-32-544:(F)".into(),
    ];
    args.push(format!("*{sid}:(R)").into());
    match hidden_command("icacls.exe").args(&args).output() {
        Ok(output) if output.status.success() => {
            crate::diag::log("task acl hardened");
        }
        Ok(output) => crate::diag::log(format!("task acl failed: {}", output_message(&output))),
        Err(err) => crate::diag::log(format!("harden_task_acl: 调用 icacls 失败：{err}")),
    }
}

#[cfg(not(windows))]
pub fn harden_task_acl() {}

#[cfg(windows)]
fn current_user_sid() -> Option<String> {
    let output = hidden_command("whoami.exe")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = decode_console(&output.stdout);
    // 输出形如："domain\\user","S-1-5-21-...-1001"
    let sid = text.split(',').nth(1)?.trim().trim_matches('"').to_string();
    sid.starts_with("S-1-").then_some(sid)
}

/// 把控制台程序的输出按系统 OEM 代码页解码（whoami / schtasks 都是 OEM 输出）。
#[cfg(windows)]
fn decode_console(bytes: &[u8]) -> String {
    use windows::Win32::Globalization::{
        CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar,
    };
    if bytes.is_empty() {
        return String::new();
    }
    unsafe {
        let flags = MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0);
        let len = MultiByteToWideChar(CP_OEMCP, flags, bytes, None);
        if len <= 0 {
            return String::from_utf8_lossy(bytes).to_string();
        }
        let mut buffer = vec![0u16; len as usize];
        let written = MultiByteToWideChar(CP_OEMCP, flags, bytes, Some(&mut buffer));
        let written = written.max(0) as usize;
        String::from_utf16_lossy(&buffer[..written])
    }
}

#[cfg(not(windows))]
fn decode_console(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

#[cfg(windows)]
fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

#[cfg(windows)]
fn task_exists(task: &str) -> Result<bool, HelperError> {
    let out = run_schtasks(&query_args(task))
        .map_err(|e| HelperError::Internal(format!("无法调用任务计划程序：{e}")))?;
    Ok(out.status.success())
}

#[cfg(windows)]
fn run_schtasks(args: &[String]) -> std::io::Result<std::process::Output> {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("schtasks.exe")
        .args(args)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output()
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
fn current_user_name() -> Result<String, HelperError> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("whoami.exe")
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|e| HelperError::Internal(format!("无法获取当前用户名：{e}")))?;
    if !out.status.success() {
        return Err(HelperError::Internal(format!(
            "无法获取当前用户名：{}",
            output_message(&out)
        )));
    }
    let user = decode_console(&out.stdout).trim().to_string();
    if user.is_empty() {
        return Err(HelperError::Internal("当前用户名为空".into()));
    }
    Ok(user)
}

#[cfg(windows)]
fn write_utf16_file(path: &Path, text: &str) -> std::io::Result<()> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_xml_contains_helper_command_and_admin() {
        let xml = task_xml(
            r"C:\Program Files\HandPulse & Co\handpulse-capture-helper.exe",
            r"DOMAIN\user",
        );
        assert!(xml.contains(&format!("<URI>\\{CAPTURE_TASK}</URI>")));
        assert!(xml.contains(
            r"<Command>C:\Program Files\HandPulse &amp; Co\handpulse-capture-helper.exe</Command>"
        ));
        assert!(xml.contains("<Arguments>--helper</Arguments>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RestartOnFailure>"));
        assert!(xml.contains(r"<UserId>DOMAIN\user</UserId>"));
        assert!(
            xml.contains(
                r"<WorkingDirectory>C:\Program Files\HandPulse &amp; Co</WorkingDirectory>"
            )
        );
    }

    #[test]
    fn schtasks_args_reference_expected_tasks() {
        assert_eq!(
            create_args(r"C:\Temp\hp.xml"),
            vec![
                "/Create".to_string(),
                "/TN".to_string(),
                "HandPulse-Capture".to_string(),
                "/XML".to_string(),
                r"C:\Temp\hp.xml".to_string(),
                "/F".to_string(),
            ]
        );
        assert_eq!(
            delete_args(LEGACY_TASK),
            [
                "/Delete".to_string(),
                "/TN".to_string(),
                "HandPulse-Autostart".to_string(),
                "/F".to_string()
            ]
        );
        assert_eq!(
            run_args(CAPTURE_TASK),
            [
                "/Run".to_string(),
                "/TN".to_string(),
                "HandPulse-Capture".to_string()
            ]
        );
        assert_eq!(
            query_args(CAPTURE_TASK),
            [
                "/Query".to_string(),
                "/TN".to_string(),
                "HandPulse-Capture".to_string()
            ]
        );
    }

    #[test]
    fn task_xml_accepts_sid_user_id() {
        // 中文计算机名场景：UserId 用 SID（纯 ASCII），避免 GBK/UTF-8 解码问题。
        let sid = "S-1-5-21-1443674884-1244615347-3849628151-1001";
        let xml = task_xml(r"C:\Tools\HandPulse\handpulse-capture-helper.exe", sid);
        assert!(xml.contains(&format!("<UserId>{sid}</UserId>")));
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
    }

    #[test]
    fn decode_console_handles_ascii() {
        assert_eq!(decode_console(b"www\\14115\r\n").trim(), "www\\14115");
        assert_eq!(decode_console(b""), "");
    }

    #[test]
    fn xml_escape_covers_attribute_chars() {
        assert_eq!(
            xml_escape(r#"a&b<c>d"e'f"#),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
    }
}
