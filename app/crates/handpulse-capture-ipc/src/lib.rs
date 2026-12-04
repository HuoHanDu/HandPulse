//! Windows 本机命名管道传输层。
//!
//! - endpoint：`\\.\pipe\handpulse-capture-v1-{WTS session id}`（多用户/多会话互不干扰）；
//! - 管道 ACL：当前用户 + Administrators + SYSTEM，`PIPE_REJECT_REMOTE_CLIENTS`；
//! - 全部 I/O 使用 overlapped，读写都带超时，超时会 `CancelIoEx` 收尾；
//! - 拆帧在 `handpulse-capture-protocol::FrameDecoder`，这里只负责字节搬运。

pub mod client;
pub mod conn;
pub mod endpoint;
pub mod security;
pub mod server;

pub use client::connect;
pub use conn::{FrameReader, FrameWriter, PipeConnection};
pub use endpoint::{PIPE_PREFIX, current_session_id, default_endpoint, endpoint_for_session};
pub use server::PipeServer;

use handpulse_capture_protocol::ProtocolError;

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("Windows API 调用失败：{0}")]
    Windows(#[from] windows::core::Error),
    #[error("协议错误：{0}")]
    Protocol(#[from] ProtocolError),
    #[error("等待客户端连接超时")]
    ClientTimeout,
    #[error("读取超时")]
    ReadTimeout,
    #[error("写入超时")]
    WriteTimeout,
    #[error("对端已断开")]
    Disconnected,
    #[error("已有采集组件在运行（同名管道已存在）")]
    AlreadyRunning,
    #[error("IPC 内部错误：{0}")]
    Internal(String),
}

impl IpcError {
    pub fn is_disconnected(&self) -> bool {
        matches!(self, Self::Disconnected)
    }
}

/// 从 `windows::core::Error` 里取出 Win32 错误码（HRESULT 0x8007xxxx）。
pub(crate) fn win32_code(err: &windows::core::Error) -> Option<u32> {
    let hr = err.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        Some(hr & 0xFFFF)
    } else {
        None
    }
}
