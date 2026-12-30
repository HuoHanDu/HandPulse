//! 管道消息体与两个方向的类型化信封。
//!
//! 消息体统一用 postcard 序列化；`HelperMessage` / `ClientMessage` 负责把类型映射到
//! 帧头里的 `Kind`，两端都只通过这两个枚举收发，避免出现「kind 与 payload 对不上」。

use handpulse_capture_core::{
    AppMeta, CaptureStats, CurrentBucket, GamepadState, LiveFrame, PersistBucket, SessionSnapshot,
    SessionSummary, TraceChunk,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::frame::{Frame, Kind, ProtocolError};

/// helper 发给主程序的错误码（`HelperError::code`）。
pub mod error_codes {
    /// 协议版本不匹配（Hello 里的 protocol 与 helper 不同）。
    pub const PROTOCOL_MISMATCH: &str = "protocol_mismatch";
    /// 3 秒内没有收到 ClientHello。
    pub const HELLO_TIMEOUT: &str = "hello_timeout";
    /// 首帧不是 ClientHello。
    pub const UNEXPECTED_FIRST_FRAME: &str = "unexpected_first_frame";
    /// 采集线程启动失败。
    pub const CAPTURE_START_FAILED: &str = "capture_start_failed";
    /// 客户端进程校验失败（不是安装目录下的 handpulse.exe）。
    pub const CLIENT_REJECTED: &str = "client_rejected";
    /// 其他内部错误。
    pub const INTERNAL: &str = "internal";
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperHello {
    pub protocol: u16,
    pub helper_version: String,
    pub helper_pid: u32,
    pub elevated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientHello {
    pub protocol: u16,
    pub app_version: String,
    pub client_pid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelperError {
    pub code: String,
    pub message: String,
}

/// 控制命令的应答；`request_id` 由主程序生成并原样带回。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ack {
    pub request_id: u64,
    pub ok: bool,
    pub error: Option<String>,
}

impl Ack {
    pub fn ok(request_id: u64) -> Self {
        Self {
            request_id,
            ok: true,
            error: None,
        }
    }

    pub fn failed(request_id: u64, error: impl Into<String>) -> Self {
        Self {
            request_id,
            ok: false,
            error: Some(error.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetPaused {
    pub request_id: u64,
    pub paused: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetForegroundEnabled {
    pub request_id: u64,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBucketSeconds {
    pub request_id: u64,
    pub seconds: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetSession {
    pub request_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestSnapshot {
    pub request_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shutdown {
    pub request_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetGamepadCounts {
    pub request_id: u64,
}

/// 0.9.30：开启/关闭鼠标轨迹记录（main → helper，带 Ack）。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTraceEnabled {
    pub request_id: u64,
    pub enabled: bool,
}

/// Helper → Main。
#[derive(Clone, Debug)]
pub enum HelperMessage {
    Hello(HelperHello),
    Stats(CaptureStats),
    Snapshot(SessionSnapshot),
    Live(LiveFrame),
    Bucket(PersistBucket),
    Error(HelperError),
    Ack(Ack),
    Pong,
    /// Phase 3：手柄实时状态（约 10Hz）。
    Gamepad(GamepadState),
    /// Phase 3：当前未关闭桶（约 1Hz），供主程序补 `today` 查询；装箱避免枚举过大。
    CurrentBucket(Box<CurrentBucket>),
    /// Phase 3：会话摘要（约 1Hz）。
    Summary(SessionSummary),
    /// 0.9.30：鼠标轨迹块（只在用户开启轨迹记录时发送）。
    Trace(TraceChunk),
    /// Phase 1：新发现的前台应用元信息（首次发现时发送，路径只落 app_registry）。
    AppsDiscovered(Vec<AppMeta>),
}

impl HelperMessage {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Hello(_) => Kind::HelperHello,
            Self::Stats(_) => Kind::CaptureStats,
            Self::Snapshot(_) => Kind::SessionSnapshot,
            Self::Live(_) => Kind::LiveFrame,
            Self::Bucket(_) => Kind::Bucket,
            Self::Error(_) => Kind::Error,
            Self::Ack(_) => Kind::Ack,
            Self::Pong => Kind::Pong,
            Self::Gamepad(_) => Kind::GamepadState,
            Self::CurrentBucket(_) => Kind::CurrentBucket,
            Self::Summary(_) => Kind::SessionSummary,
            Self::Trace(_) => Kind::Trace,
            Self::AppsDiscovered(_) => Kind::AppsDiscovered,
        }
    }

    pub fn encode(&self) -> Result<Frame, ProtocolError> {
        match self {
            Self::Hello(m) => encode_payload(Kind::HelperHello, m),
            Self::Stats(m) => encode_payload(Kind::CaptureStats, m),
            Self::Snapshot(m) => encode_payload(Kind::SessionSnapshot, m),
            Self::Live(m) => encode_payload(Kind::LiveFrame, m),
            Self::Bucket(m) => encode_payload(Kind::Bucket, m),
            Self::Error(m) => encode_payload(Kind::Error, m),
            Self::Ack(m) => encode_payload(Kind::Ack, m),
            Self::Pong => Frame::new(Kind::Pong, Vec::new()),
            Self::Gamepad(m) => encode_payload(Kind::GamepadState, m),
            Self::CurrentBucket(m) => encode_payload(Kind::CurrentBucket, m),
            Self::Summary(m) => encode_payload(Kind::SessionSummary, m),
            Self::Trace(m) => encode_payload(Kind::Trace, m),
            Self::AppsDiscovered(m) => encode_payload(Kind::AppsDiscovered, m),
        }
    }

    pub fn decode(frame: Frame) -> Result<Self, ProtocolError> {
        match frame.kind {
            Kind::HelperHello => Ok(Self::Hello(decode_payload(&frame)?)),
            Kind::CaptureStats => Ok(Self::Stats(decode_payload(&frame)?)),
            Kind::SessionSnapshot => Ok(Self::Snapshot(decode_payload(&frame)?)),
            Kind::LiveFrame => Ok(Self::Live(decode_payload(&frame)?)),
            Kind::Bucket => Ok(Self::Bucket(decode_payload(&frame)?)),
            Kind::Error => Ok(Self::Error(decode_payload(&frame)?)),
            Kind::Ack => Ok(Self::Ack(decode_payload(&frame)?)),
            Kind::Pong => {
                if frame.payload.is_empty() {
                    Ok(Self::Pong)
                } else {
                    Err(ProtocolError::LengthMismatch {
                        declared: 0,
                        actual: frame.payload.len(),
                    })
                }
            }
            Kind::GamepadState => Ok(Self::Gamepad(decode_payload(&frame)?)),
            Kind::CurrentBucket => Ok(Self::CurrentBucket(decode_payload(&frame)?)),
            Kind::SessionSummary => Ok(Self::Summary(decode_payload(&frame)?)),
            Kind::Trace => Ok(Self::Trace(decode_payload(&frame)?)),
            Kind::AppsDiscovered => Ok(Self::AppsDiscovered(decode_payload(&frame)?)),
            other => Err(ProtocolError::UnexpectedKind(other)),
        }
    }
}

/// Main → Helper。
#[derive(Clone, Debug)]
pub enum ClientMessage {
    Hello(ClientHello),
    SetPaused(SetPaused),
    SetForegroundEnabled(SetForegroundEnabled),
    SetBucketSeconds(SetBucketSeconds),
    ResetSession(ResetSession),
    RequestSnapshot(RequestSnapshot),
    Shutdown(Shutdown),
    Ping,
    /// Phase 3：清零手柄会话计数。
    ResetGamepadCounts(ResetGamepadCounts),
    /// 0.9.30：开启/关闭鼠标轨迹记录。
    SetTraceEnabled(SetTraceEnabled),
}

impl ClientMessage {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Hello(_) => Kind::ClientHello,
            Self::SetPaused(_) => Kind::SetPaused,
            Self::SetForegroundEnabled(_) => Kind::SetForegroundEnabled,
            Self::SetBucketSeconds(_) => Kind::SetBucketSeconds,
            Self::ResetSession(_) => Kind::ResetSession,
            Self::RequestSnapshot(_) => Kind::RequestSnapshot,
            Self::Shutdown(_) => Kind::Shutdown,
            Self::Ping => Kind::Ping,
            Self::ResetGamepadCounts(_) => Kind::ResetGamepadCounts,
            Self::SetTraceEnabled(_) => Kind::SetTraceEnabled,
        }
    }

    pub fn encode(&self) -> Result<Frame, ProtocolError> {
        match self {
            Self::Hello(m) => encode_payload(Kind::ClientHello, m),
            Self::SetPaused(m) => encode_payload(Kind::SetPaused, m),
            Self::SetForegroundEnabled(m) => encode_payload(Kind::SetForegroundEnabled, m),
            Self::SetBucketSeconds(m) => encode_payload(Kind::SetBucketSeconds, m),
            Self::ResetSession(m) => encode_payload(Kind::ResetSession, m),
            Self::RequestSnapshot(m) => encode_payload(Kind::RequestSnapshot, m),
            Self::Shutdown(m) => encode_payload(Kind::Shutdown, m),
            Self::Ping => Frame::new(Kind::Ping, Vec::new()),
            Self::ResetGamepadCounts(m) => encode_payload(Kind::ResetGamepadCounts, m),
            Self::SetTraceEnabled(m) => encode_payload(Kind::SetTraceEnabled, m),
        }
    }

    pub fn decode(frame: Frame) -> Result<Self, ProtocolError> {
        match frame.kind {
            Kind::ClientHello => Ok(Self::Hello(decode_payload(&frame)?)),
            Kind::SetPaused => Ok(Self::SetPaused(decode_payload(&frame)?)),
            Kind::SetForegroundEnabled => Ok(Self::SetForegroundEnabled(decode_payload(&frame)?)),
            Kind::SetBucketSeconds => Ok(Self::SetBucketSeconds(decode_payload(&frame)?)),
            Kind::ResetSession => Ok(Self::ResetSession(decode_payload(&frame)?)),
            Kind::RequestSnapshot => Ok(Self::RequestSnapshot(decode_payload(&frame)?)),
            Kind::Shutdown => Ok(Self::Shutdown(decode_payload(&frame)?)),
            Kind::Ping => {
                if frame.payload.is_empty() {
                    Ok(Self::Ping)
                } else {
                    Err(ProtocolError::LengthMismatch {
                        declared: 0,
                        actual: frame.payload.len(),
                    })
                }
            }
            Kind::ResetGamepadCounts => Ok(Self::ResetGamepadCounts(decode_payload(&frame)?)),
            Kind::SetTraceEnabled => Ok(Self::SetTraceEnabled(decode_payload(&frame)?)),
            other => Err(ProtocolError::UnexpectedKind(other)),
        }
    }
}

fn encode_payload<T: Serialize>(kind: Kind, message: &T) -> Result<Frame, ProtocolError> {
    let payload =
        postcard::to_allocvec(message).map_err(|e| ProtocolError::Encode(e.to_string()))?;
    Frame::new(kind, payload)
}

fn decode_payload<T: DeserializeOwned>(frame: &Frame) -> Result<T, ProtocolError> {
    postcard::from_bytes(&frame.payload).map_err(|e| ProtocolError::Decode(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use handpulse_capture_core::{
        CaptureStats, CurrentBucket, Device, GamepadState, KbPayload, LiveAppUsage, LiveFrame,
        MousePayload, PersistBucket, SessionKey, SessionSnapshot, SessionSummary, TopKey,
        TracePoint, encode,
    };

    fn stats() -> CaptureStats {
        CaptureStats {
            running: true,
            paused: false,
            events: 42,
            key_events: 20,
            mouse_events: 22,
            dropped: 1,
            unmapped: 2,
            absolute_skipped: 3,
            latency_p50_ms: 4,
            latency_p95_ms: 5,
            latency_p99_ms: 6,
            uptime_ms: 7,
            last_event_ms: 8,
            foreground_elevated: true,
            app_elevated: true,
            uipi_suspected: false,
            error: None,
            storage_error: None,
        }
    }

    fn live() -> LiveFrame {
        LiveFrame {
            seq: 9,
            ts: 1234,
            keys: vec![(1, 2), (3, 4)],
            clicks: [1, 2, 3, 4, 5],
            wheel: [1, -1],
            dx: 10,
            dy: -20,
            grid: vec![(1, 2)],
            move_grid: vec![(3, 4)],
            pairs: vec![(0x0001_0002, 3)],
            pair_gap: vec![((0x0001_0002u64) << 3 | 1, 2)],
            apps: vec![(
                "notepad.exe".into(),
                LiveAppUsage {
                    ms: 100,
                    keys: 3,
                    clicks: 1,
                    wheel: 0,
                    wheel_up: 0,
                    wheel_down: 0,
                    px: 12.5,
                    peak_speed: 640.0,
                    buttons: [1, 0, 0, 0, 0],
                    hold_sum: vec![(5, 260)],
                    hold_max: vec![(5, 140)],
                    key_counts: vec![(5, 2)],
                    pad_buttons: vec![(1, 1)],
                    pair: vec![(7, 1)],
                    pair_gap: vec![(9, 1)],
                    click_grid: vec![(3, 1)],
                    click_button_grid: vec![(3, [1, 0, 0, 0, 0])],
                    move_grid: vec![(4, 1)],
                },
            )],
            current_app: Some("notepad.exe".into()),
            trace: vec![(1_700_000_000_000, 120, 340)],
        }
    }

    fn snapshot() -> SessionSnapshot {
        SessionSnapshot {
            keys: vec![SessionKey {
                key_id: 1,
                count: 2,
                hold_sum: 3,
                hold_max: 4,
                first_min: 5,
                last_min: 6,
            }],
            clicks: [1, 0, 0, 0, 0],
            wheel: [2, 1],
            move_px: 3.5,
            peak_speed: 4.5,
            chords: 5,
            grid: vec![(1, 2, 3)],
            move_grid: vec![(4, 5, 6)],
        }
    }

    fn bucket() -> PersistBucket {
        let mut kb = KbPayload::default();
        kb.k.insert(7, 3);
        let blob = encode(&kb).unwrap();
        PersistBucket::new(1_700_000_000, 60, Device::Kb, 3, blob)
    }

    fn gamepad() -> GamepadState {
        GamepadState {
            connected: true,
            index: 0,
            buttons: vec![
                false, true, false, true, false, false, false, false, false, false, false, false,
                false, false, false, false, false,
            ],
            axes: vec![0.0, -0.25, 0.5, 1.0],
            triggers: vec![0.0, 0.4],
            counts: vec![0, 3, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        }
    }

    fn current_bucket() -> CurrentBucket {
        let mut kb = KbPayload::default();
        kb.k.insert(17, 2);
        let mut mouse = MousePayload::default();
        mouse.cl[0] = 3;
        CurrentBucket {
            ts: 1_700_000_040,
            granularity: 60,
            kb,
            mouse,
        }
    }

    fn summary() -> SessionSummary {
        SessionSummary {
            keys: 10,
            clicks: 2,
            wheel: [1, 0],
            move_px: 12.5,
            chords: 1,
            top_keys: vec![TopKey {
                label: "W".into(),
                count: 4,
            }],
            hold_avg_a_ms: 55,
            hold_max_a_ms: 120,
        }
    }

    fn trace_chunk() -> TraceChunk {
        TraceChunk {
            start_ts: 1_700_000_000_000,
            points: vec![
                TracePoint {
                    ts: 1_700_000_000_000,
                    x: 100,
                    y: 200,
                },
                TracePoint {
                    ts: 1_700_000_000_016,
                    x: 104,
                    y: 198,
                },
            ],
        }
    }

    fn assert_roundtrip(msg: HelperMessage) {
        let frame = msg.encode().unwrap();
        let decoded = HelperMessage::decode(Frame::from_wire(&frame.encode()).unwrap()).unwrap();
        let again = decoded.encode().unwrap();
        assert_eq!(frame, again, "kind={:?}", msg.kind());
    }

    fn assert_client_roundtrip(msg: ClientMessage) {
        let frame = msg.encode().unwrap();
        let decoded = ClientMessage::decode(Frame::from_wire(&frame.encode()).unwrap()).unwrap();
        let again = decoded.encode().unwrap();
        assert_eq!(frame, again, "kind={:?}", msg.kind());
    }

    #[test]
    fn helper_messages_roundtrip() {
        assert_roundtrip(HelperMessage::Hello(HelperHello {
            protocol: 1,
            helper_version: "0.9.25".into(),
            helper_pid: 4321,
            elevated: true,
        }));
        assert_roundtrip(HelperMessage::Stats(stats()));
        assert_roundtrip(HelperMessage::Snapshot(snapshot()));
        assert_roundtrip(HelperMessage::Live(live()));
        assert_roundtrip(HelperMessage::Bucket(bucket()));
        assert_roundtrip(HelperMessage::Error(HelperError {
            code: error_codes::PROTOCOL_MISMATCH.into(),
            message: "版本不匹配".into(),
        }));
        assert_roundtrip(HelperMessage::Ack(Ack::ok(7)));
        assert_roundtrip(HelperMessage::Ack(Ack::failed(8, "失败")));
        assert_roundtrip(HelperMessage::Pong);
        assert_roundtrip(HelperMessage::Gamepad(gamepad()));
        assert_roundtrip(HelperMessage::CurrentBucket(Box::new(current_bucket())));
        assert_roundtrip(HelperMessage::Summary(summary()));
        assert_roundtrip(HelperMessage::Trace(trace_chunk()));
        assert_roundtrip(HelperMessage::AppsDiscovered(vec![AppMeta {
            app_id: 3,
            exe_name: "notepad.exe".into(),
            exe_path: r"C:\Windows\System32\notepad.exe".into(),
        }]));
    }

    #[test]
    fn client_messages_roundtrip() {
        assert_client_roundtrip(ClientMessage::Hello(ClientHello {
            protocol: 1,
            app_version: "0.9.25".into(),
            client_pid: 123,
        }));
        assert_client_roundtrip(ClientMessage::SetPaused(SetPaused {
            request_id: 1,
            paused: true,
        }));
        assert_client_roundtrip(ClientMessage::SetForegroundEnabled(SetForegroundEnabled {
            request_id: 2,
            enabled: true,
        }));
        assert_client_roundtrip(ClientMessage::SetBucketSeconds(SetBucketSeconds {
            request_id: 3,
            seconds: 300,
        }));
        assert_client_roundtrip(ClientMessage::ResetSession(ResetSession { request_id: 4 }));
        assert_client_roundtrip(ClientMessage::RequestSnapshot(RequestSnapshot {
            request_id: 5,
        }));
        assert_client_roundtrip(ClientMessage::Shutdown(Shutdown { request_id: 6 }));
        assert_client_roundtrip(ClientMessage::Ping);
        assert_client_roundtrip(ClientMessage::ResetGamepadCounts(ResetGamepadCounts {
            request_id: 9,
        }));
        assert_client_roundtrip(ClientMessage::SetTraceEnabled(SetTraceEnabled {
            request_id: 10,
            enabled: true,
        }));
    }

    #[test]
    fn bucket_payload_survives_transport() {
        let original = bucket();
        let frame = HelperMessage::Bucket(original.clone()).encode().unwrap();
        let HelperMessage::Bucket(decoded) =
            HelperMessage::decode(Frame::from_wire(&frame.encode()).unwrap()).unwrap()
        else {
            panic!("应当解出 Bucket");
        };
        assert_eq!(decoded.ts, original.ts);
        assert_eq!(decoded.granularity, 60);
        assert_eq!(decoded.device, Device::Kb);
        assert_eq!(decoded.actions, 3);
        assert_eq!(decoded.payload, original.payload);
        // 桶内 payload 仍是主程序 storage 能直接 decode 的 zstd(JSON)
        let kb: KbPayload = handpulse_capture_core::payload::decode(&decoded.payload).unwrap();
        assert_eq!(kb.k.get(&7).copied(), Some(3));
    }

    #[test]
    fn rejects_wrong_direction_kind() {
        let frame = HelperMessage::Pong.encode().unwrap();
        assert!(matches!(
            ClientMessage::decode(frame),
            Err(ProtocolError::UnexpectedKind(Kind::Pong))
        ));
        let frame = ClientMessage::Ping.encode().unwrap();
        assert!(matches!(
            HelperMessage::decode(frame),
            Err(ProtocolError::UnexpectedKind(Kind::Ping))
        ));
    }

    #[test]
    fn rejects_empty_payload_for_control_with_body() {
        let frame = Frame::new(Kind::SetPaused, Vec::new()).unwrap();
        assert!(matches!(
            ClientMessage::decode(frame),
            Err(ProtocolError::Decode(_))
        ));
    }
}
