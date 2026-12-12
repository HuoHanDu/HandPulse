//! 客户端校验：只接受安装目录下的 `handpulse.exe`（release 构建生效）。
//!
//! 背景：管道 ACL 已经限制「当前用户 + Administrators + SYSTEM」，但同一用户下的
//! 任意进程都能连上管道。helper 是高权限进程，必须在握手前确认连接方确实是
//! HandPulse 主程序，而不是同用户的其他进程。
//!
//! 校验方式：用 `GetNamedPipeClientProcessId` 拿到客户端 PID →
//! `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` → `QueryFullProcessImageNameW`
//! 读取镜像路径 → 与 helper 同目录的 `handpulse.exe` 比较（大小写不敏感）。
//!
//! - debug 构建跳过：单元/端到端测试与 `--echo-test` 工具需要连接；
//! - release 构建强制校验；安装包始终把两个 exe 放在同一目录。
//! - Authenticode 签名校验留待有证书后再加（需要额外依赖与证书链处理）。

use std::path::{Path, PathBuf};

/// 纯函数：判断客户端镜像是否可信（大小写不敏感；release 只允许主程序，debug/test 额外允许 helper 供测试工具使用）。
pub fn is_expected_client(actual: &Path, main_exe: &Path, helper_exe: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }
    let actual = normalize(actual);
    if actual == normalize(main_exe) {
        return true;
    }
    #[cfg(any(debug_assertions, test))]
    if actual == normalize(helper_exe) {
        return true;
    }
    #[cfg(not(any(debug_assertions, test)))]
    let _ = helper_exe;
    false
}

/// 读取指定进程的镜像路径。
#[cfg(windows)]
pub fn process_image_path(pid: u32) -> Option<PathBuf> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; 32 * 1024];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        buffer.truncate(length as usize);
        Some(PathBuf::from(String::from_utf16_lossy(&buffer)))
    }
}

#[cfg(not(windows))]
pub fn process_image_path(_pid: u32) -> Option<PathBuf> {
    None
}

/// 校验客户端；release 下失败返回原因，debug 下始终通过。
pub fn verify_client(pid: u32) -> Result<(), String> {
    if cfg!(debug_assertions) {
        return Ok(());
    }
    let helper = std::env::current_exe().map_err(|e| format!("无法定位采集组件路径：{e}"))?;
    let main = helper.with_file_name("handpulse.exe");
    let actual = process_image_path(pid)
        .ok_or_else(|| format!("无法读取客户端进程路径（pid={pid}），已拒绝连接"))?;
    if is_expected_client(&actual, &main, &helper) {
        Ok(())
    } else {
        Err(format!(
            "拒绝未知客户端：{}（只允许 {}）",
            crate::diag::redact_path(&actual),
            crate::diag::redact_path(&main)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_main_and_helper_paths_case_insensitively() {
        let main = Path::new(r"C:\Program Files\HandPulse\handpulse.exe");
        let helper = Path::new(r"C:\Program Files\HandPulse\handpulse-capture-helper.exe");
        assert!(is_expected_client(
            Path::new(r"c:\program files\handpulse\HANDPULSE.EXE"),
            main,
            helper
        ));
        assert!(is_expected_client(helper, main, helper));
        // 正斜杠/长路径前缀
        assert!(is_expected_client(
            Path::new(r"\\?\C:/Program Files/HandPulse/handpulse.exe"),
            main,
            helper
        ));
    }

    #[test]
    fn rejects_other_processes() {
        let main = Path::new(r"C:\Program Files\HandPulse\handpulse.exe");
        let helper = Path::new(r"C:\Program Files\HandPulse\handpulse-capture-helper.exe");
        assert!(!is_expected_client(
            Path::new(r"C:\Windows\System32\cmd.exe"),
            main,
            helper
        ));
        // 同目录但不同文件名
        assert!(!is_expected_client(
            Path::new(r"C:\Program Files\HandPulse\other.exe"),
            main,
            helper
        ));
        // 前缀相同但目录不同
        assert!(!is_expected_client(
            Path::new(r"C:\Program Files\HandPulseEvil\handpulse.exe"),
            main,
            helper
        ));
    }
}
