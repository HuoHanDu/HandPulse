//! 管道服务端：创建单实例管道、带超时等待客户端。

use std::time::Duration;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW};
use windows::Win32::System::Pipes::{
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR};

use crate::IpcError;
use crate::conn::PipeConnection;
use crate::security;
use crate::win32_code;

/// 管道缓冲区；大帧（< 4MB）由调用方分块写，这里给常见的 64KB 即可。
const PIPE_BUFFER: u32 = 64 * 1024;
const ERROR_IO_PENDING_CODE: u32 = 997;

/// 服务端管道；`accept` 之后 handle 交给 `PipeConnection`。
#[derive(Debug)]
pub struct PipeServer {
    handle: HANDLE,
    name: String,
}

impl PipeServer {
    /// 创建唯一实例（`nMaxInstances = 1`）。
    ///
    /// 同名管道已存在时返回 [`IpcError::AlreadyRunning`]：这是 helper 的单实例保护。
    pub fn create(name: &str) -> Result<Self, IpcError> {
        let security = security::pipe_security()?;
        let wide = HSTRING::from(name);
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER,
                PIPE_BUFFER,
                0,
                Some(&security.attributes as *const _),
            )
        };
        if handle.is_invalid() {
            let code = unsafe { windows::Win32::Foundation::GetLastError() }.0;
            return Err(match code {
                x if x == ERROR_ACCESS_DENIED.0 || x == ERROR_PIPE_BUSY.0 => {
                    IpcError::AlreadyRunning
                }
                _ => IpcError::Internal(format!("CreateNamedPipeW 失败：Win32 错误 {code}")),
            });
        }
        Ok(Self {
            handle,
            name: name.to_owned(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 等待客户端连接；超时返回 [`IpcError::ClientTimeout`]。
    pub fn accept(mut self, timeout: Duration) -> Result<PipeConnection, IpcError> {
        let event = unsafe { CreateEventW(None, true, false, None) }?;
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let mut pending = false;
        match unsafe { ConnectNamedPipe(self.handle, Some(&mut overlapped as *mut _)) } {
            Ok(()) => {}
            Err(err) => match win32_code(&err) {
                Some(ERROR_IO_PENDING_CODE) => pending = true,
                // 客户端在 ConnectNamedPipe 之前就已连上。
                Some(code) if code == ERROR_PIPE_CONNECTED.0 => {}
                _ => {
                    unsafe {
                        let _ = CloseHandle(event);
                    }
                    return Err(IpcError::Windows(err));
                }
            },
        }

        if pending {
            let timeout_ms = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
            let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
            if wait == WAIT_TIMEOUT {
                unsafe {
                    let _ = CancelIoEx(self.handle, Some(&overlapped as *const _));
                }
                let mut transferred = 0u32;
                unsafe {
                    let _ = GetOverlappedResult(self.handle, &overlapped, &mut transferred, true);
                }
                unsafe {
                    let _ = CloseHandle(event);
                }
                return Err(IpcError::ClientTimeout);
            }
            if wait != WAIT_OBJECT_0 {
                unsafe {
                    let _ = CloseHandle(event);
                }
                return Err(IpcError::Internal(format!(
                    "等待连接失败：WaitForSingleObject 返回 {}",
                    wait.0
                )));
            }
            let mut transferred = 0u32;
            if let Err(err) =
                unsafe { GetOverlappedResult(self.handle, &overlapped, &mut transferred, false) }
            {
                unsafe {
                    let _ = CloseHandle(event);
                }
                return Err(IpcError::Windows(err));
            }
        }
        unsafe {
            let _ = CloseHandle(event);
        }

        let handle = std::mem::replace(&mut self.handle, INVALID_HANDLE_VALUE);
        let mut connection = PipeConnection::adopt(handle)?;
        connection.query_client_pid()?;
        Ok(connection)
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}
