//! HandPulse 采集组件（helper）。
//!
//! Phase 2 的职责：等主程序通过命名管道连上来 → 启动采集核心 → 把实时帧与数据桶
//! 发给主程序 → 处理控制命令 → 退出时 flush。**主程序此时还不会用它**（Phase 3 才接）。
//!
//! 进程约束见 `Cargo.toml` 注释与 `docs/07-capture-helper-refactor-plan.md`。

pub mod autostart;
pub mod capture;
pub mod diag;
pub mod echo_client;
pub mod outbound;
pub mod session;
pub mod sim;
pub mod sink;
pub mod verify;

use std::time::Duration;

use handpulse_capture_ipc::IpcError;
use handpulse_capture_protocol::ProtocolError;

pub use echo_client::{EchoOptions, EchoSummary, run_echo_client};
pub use session::{
    HelperOptions, HelperOutcome, ShutdownReason, default_helper_options, run_helper,
};

/// 默认值（与 docs/08-capture-pipe-protocol.md 一致）。
pub const DEFAULT_CLIENT_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_HELLO_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(2);
pub const DEFAULT_BUCKET_SECONDS: u32 = 60;
/// 出站队列长度；满时 Live 帧丢弃、数据桶计入 `Shared::dropped`。
pub const OUTBOUND_CAPACITY: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error("IPC 错误：{0}")]
    Ipc(#[from] IpcError),
    #[error("协议错误：{0}")]
    Protocol(#[from] ProtocolError),
    #[error("已有采集组件在运行")]
    AlreadyRunning,
    #[error("等待客户端连接超时")]
    ClientTimeout,
    #[error("等待 ClientHello 超时")]
    HelloTimeout,
    #[error("客户端校验失败，继续等待")]
    ClientRejected,
    #[error("首帧不是 ClientHello")]
    UnexpectedFirstFrame,
    #[error("启动采集线程失败：{0}")]
    CaptureStart(String),
    #[error("客户端已断开")]
    ClientGone,
    #[error("组件内部错误：{0}")]
    Internal(String),
}

impl HelperError {
    /// 是否属于「正常结束」（用于退出码）。
    pub fn is_expected_end(&self) -> bool {
        matches!(
            self,
            Self::AlreadyRunning | Self::ClientTimeout | Self::HelloTimeout
        )
    }
}
