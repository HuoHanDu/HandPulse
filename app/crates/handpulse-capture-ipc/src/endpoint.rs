//! endpoint 命名：同一 Windows 会话内的 helper / 主程序算出同一个管道名。

use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::GetCurrentProcessId;

use crate::IpcError;

/// 管道名前缀；协议版本变化时改这里即可避免新旧进程误连。
/// 协议 v5（Phase 1，AppsDiscovered + LiveAppUsage 扩展）起使用 `-v3-` 前缀。
pub const PIPE_PREFIX: &str = "handpulse-capture-v3";

/// 当前进程所在 Windows 会话 id（Terminal Services session）。
pub fn current_session_id() -> Result<u32, IpcError> {
    let mut session = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }?;
    Ok(session)
}

pub fn endpoint_for_session(session: u32) -> String {
    format!(r"\\.\pipe\{PIPE_PREFIX}-{session}")
}

/// 本会话的默认 endpoint。两端各算各的，不依赖启动顺序。
pub fn default_endpoint() -> Result<String, IpcError> {
    Ok(endpoint_for_session(current_session_id()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_is_session_scoped_and_absolute() {
        let name = endpoint_for_session(7);
        assert_eq!(name, r"\\.\pipe\handpulse-capture-v3-7");
        assert!(name.starts_with(r"\\.\pipe\"));
    }

    #[test]
    fn current_session_id_is_readable() {
        // Windows 上普通用户也能读取自己的会话 id（通常为 1 或更高）。
        let id = current_session_id().expect("ProcessIdToSessionId 应当成功");
        let name = default_endpoint().expect("默认 endpoint");
        assert!(name.ends_with(&format!("-{id}")));
    }
}
