//! HandPulse 采集组件命名管道协议（`HPCP` v3）。
//!
//! 本 crate 只包含纯数据的帧格式与消息编解码，不做任何 I/O；管道传输在
//! `handpulse-capture-ipc`，helper 与主程序共用这里的定义。
//!
//! 帧格式（小端）：
//!
//! ```text
//! magic:   4 bytes  "HPCP"
//! version: u16      协议版本（当前 3）
//! kind:    u16      消息类型
//! length:  u32      payload 字节数（上限 4 MB）
//! payload: postcard 序列化的消息体
//! ```
//!
//! 详细消息表与时序见 `docs/08-capture-pipe-protocol.md`。

pub mod frame;
pub mod messages;

pub use frame::{
    Frame, FrameDecoder, HEADER_LEN, Kind, MAGIC, MAX_FRAME_LEN, PROTOCOL_VERSION, ProtocolError,
    check_protocol,
};
pub use messages::{
    Ack, ClientHello, ClientMessage, HelperError, HelperHello, HelperMessage, RequestSnapshot,
    ResetGamepadCounts, ResetSession, SetBucketSeconds, SetForegroundEnabled, SetPaused,
    SetTraceEnabled, Shutdown, error_codes,
};
