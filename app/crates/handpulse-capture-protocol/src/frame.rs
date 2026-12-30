//! 帧头、消息类型与流式解码。
//!
//! 解码器不假设一次读取正好是一帧：管道是字节流，`FrameDecoder` 负责缓存与拆帧，
//! 超长帧在读取 payload 之前就被拒绝（不会按声明的长度分配内存）。

pub const MAGIC: [u8; 4] = *b"HPCP";
/// 协议版本；握手时双方还要在 Hello 里再确认一次。
///
/// 0.9.30：新增 `Trace` / `SetTraceEnabled`（鼠标轨迹 POC），升到 3。
/// 0.9.33：`LiveFrame` 末尾新增 `trace` 字段（线格式变化），升到 4。
/// Phase 1：新增 `AppsDiscovered` 并扩展 `LiveAppUsage`，升到 5。
/// Phase 2：`LiveAppUsage` 新增单格鼠标分键计数，升到 6。
pub const PROTOCOL_VERSION: u16 = 6;
pub const HEADER_LEN: usize = 12;
/// 单帧 payload 上限（4 MB）。
pub const MAX_FRAME_LEN: usize = 4 * 1024 * 1024;

/// 消息类型。数值是协议的一部分，发布后只能追加，不能改号。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Kind {
    HelperHello = 1,
    ClientHello = 2,
    CaptureStats = 3,
    SessionSnapshot = 4,
    LiveFrame = 5,
    Bucket = 6,
    Error = 7,
    Ack = 8,
    SetPaused = 9,
    SetForegroundEnabled = 10,
    ResetSession = 11,
    RequestSnapshot = 12,
    SetBucketSeconds = 13,
    Shutdown = 14,
    Ping = 15,
    Pong = 16,
    // Phase 3 追加（只追加、不改号）
    GamepadState = 17,
    CurrentBucket = 18,
    SessionSummary = 19,
    ResetGamepadCounts = 20,
    // 0.9.30 鼠标轨迹 POC 追加（只追加、不改号）
    Trace = 21,
    SetTraceEnabled = 22,
    // Phase 1 前台应用路径元信息同步（只追加、不改号）
    AppsDiscovered = 23,
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Kind {
    pub fn as_u16(self) -> u16 {
        self as u16
    }

    pub fn from_u16(value: u16) -> Option<Self> {
        Some(match value {
            1 => Self::HelperHello,
            2 => Self::ClientHello,
            3 => Self::CaptureStats,
            4 => Self::SessionSnapshot,
            5 => Self::LiveFrame,
            6 => Self::Bucket,
            7 => Self::Error,
            8 => Self::Ack,
            9 => Self::SetPaused,
            10 => Self::SetForegroundEnabled,
            11 => Self::ResetSession,
            12 => Self::RequestSnapshot,
            13 => Self::SetBucketSeconds,
            14 => Self::Shutdown,
            15 => Self::Ping,
            16 => Self::Pong,
            17 => Self::GamepadState,
            18 => Self::CurrentBucket,
            19 => Self::SessionSummary,
            20 => Self::ResetGamepadCounts,
            21 => Self::Trace,
            22 => Self::SetTraceEnabled,
            23 => Self::AppsDiscovered,
            _ => return None,
        })
    }

    /// 日志用名称；不参与协议。
    pub fn name(self) -> &'static str {
        match self {
            Self::HelperHello => "HelperHello",
            Self::ClientHello => "ClientHello",
            Self::CaptureStats => "CaptureStats",
            Self::SessionSnapshot => "SessionSnapshot",
            Self::LiveFrame => "LiveFrame",
            Self::Bucket => "Bucket",
            Self::Error => "Error",
            Self::Ack => "Ack",
            Self::SetPaused => "SetPaused",
            Self::SetForegroundEnabled => "SetForegroundEnabled",
            Self::ResetSession => "ResetSession",
            Self::RequestSnapshot => "RequestSnapshot",
            Self::SetBucketSeconds => "SetBucketSeconds",
            Self::Shutdown => "Shutdown",
            Self::Ping => "Ping",
            Self::Pong => "Pong",
            Self::GamepadState => "GamepadState",
            Self::CurrentBucket => "CurrentBucket",
            Self::SessionSummary => "SessionSummary",
            Self::ResetGamepadCounts => "ResetGamepadCounts",
            Self::Trace => "Trace",
            Self::SetTraceEnabled => "SetTraceEnabled",
            Self::AppsDiscovered => "AppsDiscovered",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("帧长度 {0} 超过上限 {MAX_FRAME_LEN}")]
    TooLarge(usize),
    #[error("帧头无效：magic 不是 HPCP")]
    BadMagic,
    #[error("协议版本不匹配：本端 {local}，对端 {remote}")]
    VersionMismatch { local: u16, remote: u16 },
    #[error("未知消息类型：{0}")]
    UnknownKind(u16),
    #[error("消息类型 {0} 不是本方向的消息")]
    UnexpectedKind(Kind),
    #[error("消息体长度与帧头声明不一致：声明 {declared}，实际 {actual}")]
    LengthMismatch { declared: usize, actual: usize },
    #[error("消息序列化失败：{0}")]
    Encode(String),
    #[error("消息反序列化失败：{0}")]
    Decode(String),
    #[error("帧不完整")]
    Incomplete,
}

/// 校验对端 Hello 里的协议版本。
pub fn check_protocol(remote: u16) -> Result<(), ProtocolError> {
    if remote == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolError::VersionMismatch {
            local: PROTOCOL_VERSION,
            remote,
        })
    }
}

/// 一帧完整消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn new(kind: Kind, payload: Vec<u8>) -> Result<Self, ProtocolError> {
        if payload.len() > MAX_FRAME_LEN {
            return Err(ProtocolError::TooLarge(payload.len()));
        }
        Ok(Self { kind, payload })
    }

    /// 编码成可直接写管道的字节。
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_LEN + self.payload.len());
        out.extend_from_slice(&MAGIC);
        out.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        out.extend_from_slice(&self.kind.as_u16().to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// 解析 12 字节帧头，返回 `(kind, payload_len)`。
    pub fn decode_header(header: &[u8]) -> Result<(Kind, usize), ProtocolError> {
        if header.len() < HEADER_LEN {
            return Err(ProtocolError::Incomplete);
        }
        if header[0..4] != MAGIC {
            return Err(ProtocolError::BadMagic);
        }
        let version = u16::from_le_bytes([header[4], header[5]]);
        check_protocol(version)?;
        let kind_raw = u16::from_le_bytes([header[6], header[7]]);
        let kind = Kind::from_u16(kind_raw).ok_or(ProtocolError::UnknownKind(kind_raw))?;
        let len = u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if len > MAX_FRAME_LEN {
            return Err(ProtocolError::TooLarge(len));
        }
        Ok((kind, len))
    }

    /// 从一段完整帧字节解析（测试与内存场景用；管道读取走 `FrameDecoder`）。
    pub fn from_wire(bytes: &[u8]) -> Result<Self, ProtocolError> {
        let (kind, len) = Self::decode_header(bytes)?;
        let total = HEADER_LEN + len;
        if bytes.len() < total {
            return Err(ProtocolError::Incomplete);
        }
        if bytes.len() > total {
            return Err(ProtocolError::LengthMismatch {
                declared: total,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            kind,
            payload: bytes[HEADER_LEN..].to_vec(),
        })
    }
}

/// 字节流拆帧器：可以接收任意切分的读取片段。
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// 当前缓存中尚未成帧的字节数（调试用）。
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// 取下一帧；数据不足返回 `Ok(None)`。
    pub fn next_frame(&mut self) -> Result<Option<Frame>, ProtocolError> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let (kind, len) = Frame::decode_header(&self.buf[..HEADER_LEN])?;
        let total = HEADER_LEN + len;
        if self.buf.len() < total {
            return Ok(None);
        }
        let payload = self.buf[HEADER_LEN..total].to_vec();
        self.buf.drain(..total);
        Ok(Some(Frame { kind, payload }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(kind: Kind, payload: &[u8]) -> Frame {
        Frame::new(kind, payload.to_vec()).unwrap()
    }

    #[test]
    fn header_roundtrip() {
        let f = frame(Kind::LiveFrame, b"hello");
        let bytes = f.encode();
        assert_eq!(&bytes[0..4], b"HPCP");
        assert_eq!(Frame::from_wire(&bytes).unwrap(), f);
    }

    #[test]
    fn rejects_bad_magic() {
        let mut bytes = frame(Kind::Ping, b"").encode();
        bytes[0] = b'X';
        assert!(matches!(
            Frame::from_wire(&bytes),
            Err(ProtocolError::BadMagic)
        ));
    }

    #[test]
    fn rejects_version_mismatch() {
        let mut bytes = frame(Kind::Ping, b"").encode();
        bytes[4..6].copy_from_slice(&(PROTOCOL_VERSION + 1).to_le_bytes());
        assert!(matches!(
            Frame::from_wire(&bytes),
            Err(ProtocolError::VersionMismatch { .. })
        ));
    }

    #[test]
    fn rejects_previous_protocol_version_explicitly() {
        // 旧 helper 必须被明确拒绝，而不是握手通过后在 LiveFrame 解码失败。
        assert_eq!(PROTOCOL_VERSION, 6);
        assert!(matches!(
            check_protocol(5),
            Err(ProtocolError::VersionMismatch {
                local: 6,
                remote: 5
            })
        ));
    }

    #[test]
    fn rejects_unknown_kind() {
        let mut bytes = frame(Kind::Ping, b"").encode();
        bytes[6..8].copy_from_slice(&999u16.to_le_bytes());
        assert!(matches!(
            Frame::from_wire(&bytes),
            Err(ProtocolError::UnknownKind(999))
        ));
    }

    #[test]
    fn rejects_oversize_before_allocating() {
        let mut bytes = frame(Kind::Ping, b"").encode();
        bytes[8..12].copy_from_slice(&((MAX_FRAME_LEN as u32) + 1).to_le_bytes());
        assert!(matches!(
            Frame::from_wire(&bytes),
            Err(ProtocolError::TooLarge(_))
        ));
        let mut decoder = FrameDecoder::new();
        decoder.push(&bytes);
        assert!(matches!(
            decoder.next_frame(),
            Err(ProtocolError::TooLarge(_))
        ));
    }

    #[test]
    fn decoder_handles_split_and_batched_reads() {
        let a = frame(Kind::Ping, b"");
        let b = frame(Kind::LiveFrame, &[1, 2, 3, 4, 5]);
        let mut stream = a.encode();
        stream.extend_from_slice(&b.encode());

        // 逐字节喂入
        let mut decoder = FrameDecoder::new();
        let mut got = Vec::new();
        for byte in &stream {
            decoder.push(&[*byte]);
            while let Some(f) = decoder.next_frame().unwrap() {
                got.push(f);
            }
        }
        assert_eq!(got, vec![a, b]);

        // 一次喂入
        let mut decoder = FrameDecoder::new();
        decoder.push(&stream);
        assert_eq!(
            decoder.next_frame().unwrap().unwrap(),
            frame(Kind::Ping, b"")
        );
        assert_eq!(decoder.next_frame().unwrap().unwrap().kind, Kind::LiveFrame);
        assert!(decoder.next_frame().unwrap().is_none());
    }

    #[test]
    fn decoder_waits_for_full_payload() {
        let f = frame(Kind::Bucket, &[9u8; 100]);
        let bytes = f.encode();
        let mut decoder = FrameDecoder::new();
        decoder.push(&bytes[..bytes.len() - 1]);
        assert!(decoder.next_frame().unwrap().is_none());
        decoder.push(&bytes[bytes.len() - 1..]);
        assert_eq!(decoder.next_frame().unwrap().unwrap(), f);
    }

    #[test]
    fn from_wire_rejects_trailing_bytes() {
        let mut bytes = frame(Kind::Ping, b"ab").encode();
        bytes.push(0);
        assert!(matches!(
            Frame::from_wire(&bytes),
            Err(ProtocolError::LengthMismatch { .. })
        ));
    }
}
