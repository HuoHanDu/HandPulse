//! 计划任务注册：`HandPulse-Capture`（`RunLevel` 恒为 `HighestAvailable`，两种形态）。
//!
//! helper 自身是 asInvoker 清单，**是否以管理员权限运行由启动方式决定**：
//! - 普通 `CreateProcess` 启动 → 普通权限采集（主程序 standard 模式）；
//! - 本模块注册的计划任务启动 → 管理员采集（主程序 full 模式；由任务计划程序静默启动）。
//!
//! 同一个任务名有两种形态（docs/12 §4）：
//! - **按需任务**：无 `LogonTrigger`，主程序启动时用 `schtasks /Run` 触发；
//! - **登录任务**：带当前用户 SID 的 `LogonTrigger`，登录 Windows 后静默启动。
//!
//! 会走到这里的只有三个 CLI 模式，且都是「注册/修改任务」这类需要管理员权限的动作，
//! 因此各自弹一次 UAC：`--register-capture-task`（按需任务）、
//! `--configure-autostart`（登录任务）、`--remove-autostart`（删除任务）。
//! 主程序全程 asInvoker，只做 `schtasks /Query`、`/Run`。

use std::path::Path;

use crate::HelperError;

/// 采集组件计划任务名。
pub const CAPTURE_TASK: &str = "HandPulse-Capture";
/// 旧版「整个 HandPulse 以管理员启动」的计划任务，注册新任务时顺手清理。
pub const LEGACY_TASK: &str = "HandPulse-Autostart";
/// 注册**按需任务**（无 LogonTrigger）并立即触发一次。
///
/// 主程序按这个字符串调用（docs/12 §4），不要改。
pub const REGISTER_ARG: &str = "--register-capture-task";
/// 注册**登录任务**（带 LogonTrigger）并立即触发一次。
pub const AUTOSTART_ARG: &str = "--configure-autostart";
/// 删除采集组件任务与旧任务。
pub const REMOVE_ARG: &str = "--remove-autostart";

/// 生成 `HandPulse-Capture` 任务定义（UTF-16 写入磁盘后交给 `schtasks /Create`）。
///
/// - `with_logon = true`：登录任务，保留 `LogonTrigger`；
/// - `with_logon = false`：按需任务，`<Triggers />` 为空（**不能**残留 `LogonTrigger`，
///   否则关闭开机自启后任务仍会在登录时把管理员 helper 拉起来）；
/// - `RunLevel` 恒为 `HighestAvailable`：任务启动的 helper 才是管理员采集；
/// - `Command` 固定为 helper 自身路径、`Arguments` 固定为 `--helper`（安全审计要求）。
pub fn task_xml(exe: &str, user: &str, with_logon: bool) -> String {
    let workdir = Path::new(exe)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let exe = xml_escape(exe);
    let user = xml_escape(user);
    let workdir = xml_escape(&workdir);
    let (triggers, description) = if with_logon {
        (
            format!(
                r#"<Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>"#
            ),
            "HandPulse 采集组件：登录后以管理员权限启动",
        )
    } else {
        // 按需任务：没有登录触发器，只由主程序 `schtasks /Run` 触发。
        (
            "<Triggers />".to_string(),
            "HandPulse 采集组件：按需以管理员权限启动",
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{description}</Description>
    <URI>\{task}</URI>
  </RegistrationInfo>
  {triggers}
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
        description = description,
        triggers = triggers,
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
///
/// - `with_logon = false`：按需任务（`--register-capture-task`，完整采集但不开自启）；
/// - `with_logon = true`：登录任务（`--configure-autostart`，完整采集 + 开机自启）。
///
/// 两种形态走完全相同的流程（写 UTF-16 XML → `schtasks /Create /F` → 清理 LEGACY_TASK →
/// 收紧任务 ACL → `/Run` 触发一次），因此这里合并为一个函数，避免两条路径的行为漂移。
#[cfg(windows)]
pub fn register_task(with_logon: bool) -> Result<(), HelperError> {
    let exe = std::env::current_exe()
        .map_err(|e| HelperError::Internal(format!("无法定位采集组件路径：{e}")))?;
    // UserId 直接用 Win32 进程令牌查询到的用户 SID（纯 ASCII，避免中文用户名/编码与外部命令依赖）。
    let user = current_user_sid()
        .ok_or_else(|| HelperError::Internal("无法通过系统令牌获取当前用户 SID".into()))?;
    let xml = task_xml(&exe.to_string_lossy(), &user, with_logon);
    // 日志沿用各自的 CLI 名字，方便按模式排查（登录任务仍是 "configure-autostart"）。
    let mode = if with_logon {
        "configure-autostart"
    } else {
        "register-capture-task"
    };
    crate::diag::log(format!(
        "{mode} with_logon={with_logon} exe={}",
        crate::diag::redact_path(&exe)
    ));
    let tmp_dir = admin_tmp_dir()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let xml_path = tmp_dir.join(format!(
        "handpulse-capture-task-{}-{nanos}.xml",
        std::process::id()
    ));
    write_utf16_file_new(&xml_path, &xml)
        .map_err(|e| HelperError::Internal(format!("写入任务配置失败：{e}")))?;
    let args = create_args(&xml_path.to_string_lossy());
    let out = run_schtasks(&args);
    let _ = std::fs::remove_file(&xml_path);
    let out = out.map_err(|e| HelperError::Internal(format!("无法调用任务计划程序：{e}")))?;
    if !out.status.success() {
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
pub fn register_task(_with_logon: bool) -> Result<(), HelperError> {
    Err(HelperError::Internal("仅 Windows 支持计划任务".into()))
}

#[cfg(not(windows))]
pub fn remove() -> Result<(), HelperError> {
    Err(HelperError::Internal("仅 Windows 支持计划任务".into()))
}

#[cfg(windows)]
fn system32_exe(name: &str) -> std::path::PathBuf {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if len > 0 && len < buf.len() {
        let dir = String::from_utf16_lossy(&buf[..len]);
        std::path::PathBuf::from(dir).join(name)
    } else if let Some(root) = std::env::var_os("SystemRoot") {
        std::path::PathBuf::from(root).join("System32").join(name)
    } else {
        std::path::PathBuf::from(r"C:\Windows\System32").join(name)
    }
}

/// 管理员专用临时目录：`%ProgramData%\HandPulse\tmp`，收紧 ACL 为仅 SYSTEM / Administrators。
#[cfg(windows)]
fn admin_tmp_dir() -> Result<std::path::PathBuf, HelperError> {
    let base = std::env::var_os("ProgramData")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\ProgramData"));
    let dir = base.join("HandPulse").join("tmp");
    std::fs::create_dir_all(&dir)
        .map_err(|e| HelperError::Internal(format!("创建临时目录失败：{e}")))?;
    let args: Vec<std::ffi::OsString> = vec![
        dir.clone().into_os_string(),
        "/inheritance:r".into(),
        "/grant:r".into(),
        "*S-1-5-18:(OI)(CI)(F)".into(),
        "*S-1-5-32-544:(OI)(CI)(F)".into(),
    ];
    let _ = hidden_command(&system32_exe("icacls.exe"))
        .args(&args)
        .output();
    Ok(dir)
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
    let task_file = system32_exe("Tasks").join(CAPTURE_TASK);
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
    match hidden_command(&system32_exe("icacls.exe"))
        .args(&args)
        .output()
    {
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
    handpulse_capture_ipc::security::current_user_sid().ok()
}

/// 把控制台程序的输出按系统 OEM 代码页解码（schtasks / icacls 都是 OEM 输出）。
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
fn hidden_command(program: &Path) -> std::process::Command {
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
    hidden_command(&system32_exe("schtasks.exe"))
        .args(args)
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
fn write_utf16_file_new(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;

    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELPER_EXE: &str = r"C:\Program Files\HandPulse & Co\handpulse-capture-helper.exe";

    #[test]
    fn task_xml_contains_helper_command_and_admin() {
        let xml = task_xml(HELPER_EXE, r"DOMAIN\user", true);
        assert!(xml.contains(&format!("<URI>\\{CAPTURE_TASK}</URI>")));
        assert!(xml.contains(
            r"<Command>C:\Program Files\HandPulse &amp; Co\handpulse-capture-helper.exe</Command>"
        ));
        assert!(xml.contains("<Arguments>--helper</Arguments>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RestartOnFailure>"));
        assert!(xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains(r"<UserId>DOMAIN\user</UserId>"));
        assert!(
            xml.contains(
                r"<WorkingDirectory>C:\Program Files\HandPulse &amp; Co</WorkingDirectory>"
            )
        );
    }

    #[test]
    fn logon_task_xml_has_logon_trigger() {
        let xml = task_xml(HELPER_EXE, r"S-1-5-21-1-2-3-1001", true);
        assert!(
            xml.contains("<LogonTrigger>"),
            "登录任务必须有 LogonTrigger：\n{xml}"
        );
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
    }

    #[test]
    fn on_demand_task_xml_has_no_logon_trigger() {
        // 按需任务：关闭开机自启后任务仍在，但**不能**被登录拉起。
        let xml = task_xml(HELPER_EXE, r"S-1-5-21-1-2-3-1001", false);
        assert!(
            !xml.contains("LogonTrigger"),
            "按需任务不能残留 LogonTrigger：\n{xml}"
        );
        assert!(xml.contains("<Triggers />"), "按需任务应是空 Triggers");
        // 其余行为保持：管理员权限、helper 路径、固定 --helper。
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains(
            r"<Command>C:\Program Files\HandPulse &amp; Co\handpulse-capture-helper.exe</Command>"
        ));
        assert!(xml.contains("<Arguments>--helper</Arguments>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<RestartOnFailure>"));
        assert!(xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(xml.contains(&format!("<URI>\\{CAPTURE_TASK}</URI>")));
    }

    #[test]
    fn task_xml_two_forms_only_differ_in_trigger_and_description() {
        // 两种形态共用同一套 Principals/Settings/Actions，避免行为漂移。
        fn from_principals(xml: &str) -> &str {
            let index = xml
                .find("<Principals>")
                .expect("任务 XML 应当有 Principals");
            &xml[index..]
        }
        let logon = task_xml(HELPER_EXE, "S-1-5-21-1-2-3-1001", true);
        let on_demand = task_xml(HELPER_EXE, "S-1-5-21-1-2-3-1001", false);
        assert_eq!(from_principals(&logon), from_principals(&on_demand));
    }

    #[test]
    fn cli_args_match_docs_contract() {
        // 主程序按这些字符串调用 helper（docs/12 §4），改动会破坏契约。
        assert_eq!(REGISTER_ARG, "--register-capture-task");
        assert_eq!(AUTOSTART_ARG, "--configure-autostart");
        assert_eq!(REMOVE_ARG, "--remove-autostart");
        assert_eq!(CAPTURE_TASK, "HandPulse-Capture");
        assert_eq!(LEGACY_TASK, "HandPulse-Autostart");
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
        let xml = task_xml(
            r"C:\Tools\HandPulse\handpulse-capture-helper.exe",
            sid,
            true,
        );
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
