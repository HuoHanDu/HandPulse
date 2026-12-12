//! 管道客户端：带重试地连接 helper。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE,
    OPEN_EXISTING, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows::core::{HSTRING, PCWSTR};

use crate::IpcError;
use crate::conn::PipeConnection;
use crate::win32_code;

/// 连接本机管道；helper 尚未启动时每 25ms 重试，直到 `timeout`。
pub fn connect(name: &str, timeout: Duration) -> Result<PipeConnection, IpcError> {
    let deadline = Instant::now() + timeout;
    let wide = HSTRING::from(name);
    loop {
        match unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
                None,
            )
        } {
            Ok(handle) => return PipeConnection::adopt(handle),
            Err(err) => match win32_code(&err) {
                Some(code) if code == ERROR_FILE_NOT_FOUND.0 || code == ERROR_PIPE_BUSY.0 => {
                    if Instant::now() >= deadline {
                        return Err(IpcError::ClientTimeout);
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Some(code) => {
                    return Err(IpcError::Internal(format!(
                        "CreateFileW 失败：Win32 错误 {code}"
                    )));
                }
                None => return Err(IpcError::Windows(err)),
            },
        }
    }
}
