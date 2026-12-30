//! `--echo-test`：一个最小客户端，用于手动/脚本验证管道端到端。
//!
//! 它不参与生产：Phase 3 主程序会用 `CaptureClient` 取代它。日志只打印帧类型与
//! 计数，不打印任何输入内容。

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use handpulse_capture_ipc::{IpcError, connect, default_endpoint};
use handpulse_capture_protocol::{
    ClientHello, ClientMessage, HelperMessage, PROTOCOL_VERSION, Shutdown, check_protocol,
};

use crate::{DEFAULT_HEARTBEAT_INTERVAL, HelperError};

#[derive(Clone, Debug)]
pub struct EchoOptions {
    pub pipe_name: Option<String>,
    pub connect_timeout: Duration,
    /// 连接后观察多久再发 Shutdown。
    pub duration: Duration,
    pub heartbeat_interval: Duration,
    pub quiet: bool,
}

impl Default for EchoOptions {
    fn default() -> Self {
        Self {
            pipe_name: None,
            connect_timeout: Duration::from_secs(5),
            duration: Duration::from_secs(5),
            heartbeat_interval: DEFAULT_HEARTBEAT_INTERVAL,
            quiet: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct EchoSummary {
    pub helper_version: String,
    pub helper_elevated: bool,
    pub frames: BTreeMap<String, u64>,
    pub buckets: Vec<BucketSummary>,
    pub acks: u64,
    /// LiveFrame 累加的移动距离（px），用于确认 Raw Input 的移动采集是否工作。
    pub move_px: f64,
    /// 带移动增量的 LiveFrame 数。
    pub move_frames: u64,
    /// 移动热力采样数（每 50ms 一次）。
    pub move_samples: u64,
    /// 收到的轨迹点数（开启轨迹记录时才有）。
    pub trace_points: u64,
}

#[derive(Clone, Debug)]
pub struct BucketSummary {
    pub device: String,
    pub actions: u64,
    pub ts: i64,
}

impl EchoSummary {
    fn count(&mut self, kind: handpulse_capture_protocol::Kind) {
        *self.frames.entry(kind.name().to_string()).or_insert(0) += 1;
    }
}

pub fn run_echo_client(options: &EchoOptions) -> Result<EchoSummary, HelperError> {
    let endpoint = match &options.pipe_name {
        Some(name) => name.clone(),
        None => default_endpoint()?,
    };
    let connection = connect(&endpoint, options.connect_timeout)?;
    let (mut reader, mut writer) = connection.split()?;

    // HelperHello
    let hello_frame = reader.read_frame(options.connect_timeout)?;
    let HelperMessage::Hello(hello) = HelperMessage::decode(hello_frame)? else {
        return Err(HelperError::Internal("首帧不是 HelperHello".into()));
    };
    check_protocol(hello.protocol)?;
    log(
        options,
        &format!(
            "已连接 helper v{}（pid={}，elevated={}）",
            hello.helper_version, hello.helper_pid, hello.elevated
        ),
    );

    // ClientHello
    writer.write_frame(
        &ClientMessage::Hello(ClientHello {
            protocol: PROTOCOL_VERSION,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            client_pid: std::process::id(),
        })
        .encode()?,
        options.connect_timeout,
    )?;

    let mut summary = EchoSummary {
        helper_version: hello.helper_version.clone(),
        helper_elevated: hello.elevated,
        ..Default::default()
    };
    let started = Instant::now();
    let mut last_ping = Instant::now();
    while started.elapsed() < options.duration {
        if last_ping.elapsed() >= options.heartbeat_interval {
            writer.write_frame(&ClientMessage::Ping.encode()?, options.connect_timeout)?;
            last_ping = Instant::now();
        }
        match reader.read_frame(Duration::from_millis(200)) {
            Ok(frame) => {
                if !observe(&mut summary, frame, options)? {
                    return Ok(summary);
                }
            }
            Err(IpcError::ReadTimeout) => continue,
            Err(err) => return Err(HelperError::Ipc(err)),
        }
    }

    // 主动关闭：先要 ack，再尽量把 flush 出来的桶收完。
    writer.write_frame(
        &ClientMessage::Shutdown(Shutdown { request_id: 1 }).encode()?,
        options.connect_timeout,
    )?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut ack_at: Option<Instant> = None;
    while Instant::now() < deadline {
        // ack 之后 helper 还要 flush 当前桶，再收 600ms 把 Bucket 也统计进来。
        if let Some(at) = ack_at
            && at.elapsed() > Duration::from_millis(600)
        {
            break;
        }
        match reader.read_frame(Duration::from_millis(200)) {
            Ok(frame) => {
                let is_ack = frame.kind == handpulse_capture_protocol::Kind::Ack;
                observe(&mut summary, frame, options)?;
                if is_ack {
                    ack_at = Some(Instant::now());
                }
            }
            Err(IpcError::ReadTimeout) => continue,
            Err(IpcError::Disconnected) => break,
            Err(err) => return Err(HelperError::Ipc(err)),
        }
    }
    if ack_at.is_some() {
        log(options, "收到 Shutdown ack，客户端退出");
    }
    Ok(summary)
}

/// 记录一帧；返回 false 表示收到 helper 的错误（调用方应退出）。
fn observe(
    summary: &mut EchoSummary,
    frame: handpulse_capture_protocol::Frame,
    options: &EchoOptions,
) -> Result<bool, HelperError> {
    let kind = frame.kind;
    let bytes = frame.payload.len();
    match HelperMessage::decode(frame)? {
        HelperMessage::Live(live) => {
            summary.count(kind);
            let moved = live.dx != 0 || live.dy != 0;
            if moved {
                summary.move_frames += 1;
                summary.move_px += ((live.dx as f64).powi(2) + (live.dy as f64).powi(2)).sqrt();
            }
            summary.move_samples += live.move_grid.len() as u64;
            log(
                options,
                &format!(
                    "LiveFrame seq={} keys={} clicks={} apps={} dx={} dy={} moveGrid={} ({}B)",
                    live.seq,
                    live.keys.len(),
                    live.clicks.iter().sum::<u32>(),
                    live.apps.len(),
                    live.dx,
                    live.dy,
                    live.move_grid.len(),
                    bytes
                ),
            );
        }
        HelperMessage::Bucket(bucket) => {
            summary.count(kind);
            summary.buckets.push(BucketSummary {
                device: format!("{:?}", bucket.device),
                actions: bucket.actions,
                ts: bucket.ts,
            });
            log(
                options,
                &format!(
                    "Bucket device={:?} actions={} ts={} ({}B)",
                    bucket.device, bucket.actions, bucket.ts, bytes
                ),
            );
        }
        HelperMessage::Error(error) => {
            summary.count(kind);
            log(
                options,
                &format!("helper 错误：{} {}", error.code, error.message),
            );
            return Ok(false);
        }
        HelperMessage::Ack(ack) => {
            summary.count(kind);
            summary.acks += 1;
            log(
                options,
                &format!("Ack request_id={} ok={}", ack.request_id, ack.ok),
            );
        }
        HelperMessage::Stats(stats) => {
            summary.count(kind);
            log(
                options,
                &format!(
                    "CaptureStats running={} paused={} events={} dropped={}",
                    stats.running, stats.paused, stats.events, stats.dropped
                ),
            );
        }
        HelperMessage::Snapshot(snapshot) => {
            summary.count(kind);
            log(
                options,
                &format!(
                    "SessionSnapshot keys={} clicks={}",
                    snapshot.keys.len(),
                    snapshot.clicks.iter().sum::<u64>()
                ),
            );
        }
        HelperMessage::Gamepad(pad) => {
            summary.count(kind);
            log(
                options,
                &format!(
                    "GamepadState connected={} index={} counts={}",
                    pad.connected,
                    pad.index,
                    pad.counts.len()
                ),
            );
        }
        HelperMessage::CurrentBucket(bucket) => {
            summary.count(kind);
            log(
                options,
                &format!(
                    "CurrentBucket ts={} kb_keys={} mouse_clicks={}",
                    bucket.ts,
                    bucket.kb.k.len(),
                    bucket.mouse.cl.iter().sum::<u64>()
                ),
            );
        }
        HelperMessage::Summary(summary_msg) => {
            summary.count(kind);
            log(
                options,
                &format!(
                    "SessionSummary keys={} clicks={} chords={}",
                    summary_msg.keys, summary_msg.clicks, summary_msg.chords
                ),
            );
        }
        HelperMessage::Trace(chunk) => {
            summary.count(kind);
            summary.trace_points += chunk.points.len() as u64;
            log(
                options,
                &format!(
                    "TraceChunk points={} start_ts={} ({}B)",
                    chunk.points.len(),
                    chunk.start_ts,
                    bytes
                ),
            );
        }
        HelperMessage::AppsDiscovered(apps) => {
            summary.count(kind);
            log(
                options,
                &format!("AppsDiscovered count={} ({}B)", apps.len(), bytes),
            );
        }
        HelperMessage::Hello(_) | HelperMessage::Pong => {
            summary.count(kind);
        }
    }
    Ok(true)
}

fn log(options: &EchoOptions, message: &str) {
    if !options.quiet {
        crate::say!("[echo] {message}");
    }
}
