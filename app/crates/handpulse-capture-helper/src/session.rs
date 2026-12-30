//! helper 生命周期：等客户端 → 握手 → 启动采集 → 控制循环 → 收尾。
//!
//! 时序与错误码见 `docs/08-capture-pipe-protocol.md`；与主程序 Phase 3 的对接点
//! 只依赖 `handpulse-capture-protocol` 的消息定义。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use handpulse_capture_core::{BucketSink, GamepadState, LiveSink, Shared, TraceChunk};
use handpulse_capture_ipc::{FrameReader, IpcError, PipeServer, default_endpoint};
use handpulse_capture_protocol::Frame;
use handpulse_capture_protocol::{
    Ack, ClientMessage, HelperError as WireError, HelperHello, HelperMessage, PROTOCOL_VERSION,
    check_protocol, error_codes,
};

use crate::capture::CaptureMode;
use crate::diag;
use crate::outbound::Outbound;
use crate::sink::{PipeBucketSink, PipeLiveSink};
use crate::{
    DEFAULT_BUCKET_SECONDS, DEFAULT_CLIENT_TIMEOUT, DEFAULT_HEARTBEAT_TIMEOUT,
    DEFAULT_HELLO_TIMEOUT, DEFAULT_WRITE_TIMEOUT, HelperError,
};

#[derive(Clone, Debug)]
pub struct HelperOptions {
    /// 默认 `\\.\pipe\handpulse-capture-v4-{WTS session}`；测试/多实例时覆盖。
    pub pipe_name: Option<String>,
    pub client_timeout: Duration,
    pub hello_timeout: Duration,
    pub heartbeat_timeout: Duration,
    pub write_timeout: Duration,
    pub bucket_seconds: u32,
    pub capture: CaptureMode,
}

impl Default for HelperOptions {
    fn default() -> Self {
        Self {
            pipe_name: None,
            client_timeout: DEFAULT_CLIENT_TIMEOUT,
            hello_timeout: DEFAULT_HELLO_TIMEOUT,
            heartbeat_timeout: DEFAULT_HEARTBEAT_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            bucket_seconds: DEFAULT_BUCKET_SECONDS,
            capture: CaptureMode::Real,
        }
    }
}

pub fn default_helper_options() -> HelperOptions {
    HelperOptions::default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownReason {
    /// 主程序发了 Shutdown 并收到 ack。
    Requested,
    /// 管道被对端关闭。
    ClientDisconnected,
    /// 5 秒没有收到任何客户端消息（含心跳）。
    HeartbeatTimeout,
}

#[derive(Clone, Debug)]
pub struct HelperOutcome {
    pub reason: ShutdownReason,
    pub client_pid: u32,
    pub frames_sent: u64,
    /// 队列满/断开导致丢弃的数据桶数（core 的 `Shared::dropped`）。
    pub buckets_dropped: u64,
    /// 出站队列满时丢弃的实时帧数（实时数据可丢，只做诊断）。
    pub live_frames_dropped: u64,
}

pub fn run_helper(options: &HelperOptions) -> Result<HelperOutcome, HelperError> {
    ensure_dpi_awareness();
    let endpoint = match &options.pipe_name {
        Some(name) => name.clone(),
        None => default_endpoint()?,
    };
    diag::log(format!("pipe endpoint={endpoint}"));
    let server = match PipeServer::create(&endpoint) {
        Ok(server) => {
            diag::log("pipe created, waiting for client");
            server
        }
        Err(err) => {
            diag::log(format!("pipe create failed: {err}"));
            return Err(map_server_error(err));
        }
    };
    let connection = match server.accept(options.client_timeout) {
        Ok(connection) => connection,
        Err(IpcError::ClientTimeout) => {
            diag::log(format!(
                "accept timeout after {}s (main program never connected)",
                options.client_timeout.as_secs()
            ));
            return Err(HelperError::ClientTimeout);
        }
        Err(err) => {
            diag::log(format!("accept failed: {err}"));
            return Err(HelperError::Ipc(err));
        }
    };
    let client_pid = connection.client_pid();
    diag::log(format!("client connected pid={client_pid}"));
    // 握手前确认连接方是安装目录下的主程序（release 构建强制；debug 跳过）。
    // 拒绝时只回错误并关闭连接，返回 ClientRejected 让上层重新等待，
    // 不能退出 helper（否则同用户任意进程连一下管道就能打断采集，构成 DoS）。
    if let Err(reason) = crate::verify::verify_client(client_pid) {
        diag::log(format!("client verification failed: {reason}"));
        if let Ok((reader, writer)) = connection.split() {
            drop(reader);
            let outbound = Outbound::spawn(writer, options.write_timeout);
            reject(&outbound, error_codes::CLIENT_REJECTED, &reason);
            outbound.shutdown();
        }
        return Err(HelperError::ClientRejected);
    }
    let (mut reader, writer) = connection.split()?;
    let outbound = Outbound::spawn(writer, options.write_timeout);

    // 1) 先打招呼，主程序据此判断 helper 版本/协议/是否提权。
    outbound.send(HelperMessage::Hello(HelperHello {
        protocol: PROTOCOL_VERSION,
        helper_version: env!("CARGO_PKG_VERSION").to_string(),
        helper_pid: std::process::id(),
        elevated: is_elevated(),
    }))?;

    // 2) 等 ClientHello（3 秒），并校验协议版本。
    let hello_frame = match reader.read_frame(options.hello_timeout) {
        Ok(frame) => frame,
        Err(IpcError::ReadTimeout) => {
            reject(
                &outbound,
                error_codes::HELLO_TIMEOUT,
                "3 秒内没有收到 ClientHello",
            );
            outbound.shutdown();
            return Err(HelperError::HelloTimeout);
        }
        Err(err) => {
            outbound.shutdown();
            return Err(HelperError::Ipc(err));
        }
    };
    let client = match ClientMessage::decode(hello_frame) {
        Ok(ClientMessage::Hello(hello)) => hello,
        Ok(_) => {
            reject(
                &outbound,
                error_codes::UNEXPECTED_FIRST_FRAME,
                "首帧必须是 ClientHello",
            );
            outbound.shutdown();
            return Err(HelperError::UnexpectedFirstFrame);
        }
        Err(err) => {
            reject(
                &outbound,
                error_codes::UNEXPECTED_FIRST_FRAME,
                &format!("首帧解析失败：{err}"),
            );
            outbound.shutdown();
            return Err(HelperError::Protocol(err));
        }
    };
    if let Err(err) = check_protocol(client.protocol) {
        diag::log(format!("client protocol mismatch: {err}"));
        reject(&outbound, error_codes::PROTOCOL_MISMATCH, &err.to_string());
        outbound.shutdown();
        return Err(HelperError::Protocol(err));
    }
    diag::log(format!(
        "client hello ok pid={} app_version={} protocol={}",
        client_pid, client.app_version, client.protocol
    ));
    // 重连或管道曾满队时补发完整注册表快照；幂等，不影响正在进行的发现队列。
    #[cfg(windows)]
    let known_apps = handpulse_capture_core::foreground::snapshot_discovered_apps();
    #[cfg(not(windows))]
    let known_apps: Vec<handpulse_capture_core::AppMeta> = Vec::new();
    outbound.send(HelperMessage::AppsDiscovered(known_apps))?;

    // 3) 协议对齐后才启动采集：helper 先启动、主程序后连上时不会白采。
    let shared = Shared::new(options.bucket_seconds);
    let live_sink = Arc::new(PipeLiveSink::new(outbound.sender()));
    shared.set_live_sink(Some(live_sink.clone() as Arc<dyn LiveSink>));
    let bucket_sink: Arc<dyn BucketSink> = Arc::new(PipeBucketSink::new(outbound.sender()));
    let capture = match crate::capture::start(shared.clone(), Some(bucket_sink), &options.capture) {
        Ok(guard) => guard,
        Err(err) => {
            reject(
                &outbound,
                error_codes::CAPTURE_START_FAILED,
                &err.to_string(),
            );
            outbound.shutdown();
            return Err(err);
        }
    };

    // 4) 等 aggregator 完成第一次 flush（约 100ms）再推状态，避免首包 running=false。
    let ready_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < ready_deadline {
        if shared.snapshot.lock().stats.running || shared.error.lock().is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // 客户端可能刚握手就断开；初始状态发不出去不算错误，控制循环会立即发现断开。
    let _ = send_state(&outbound, &shared);
    let ticker = StateTicker::spawn(outbound.sender(), shared.clone())?;

    // 5) 控制循环；无论成功失败都要走统一收尾。
    let control = control_loop(&mut reader, &outbound, &shared, options);

    // 6) 收尾：停订阅 → 让 aggregator flush 当前桶 → 写线程排空 → 退出。
    shared.set_live_sink(None);
    shared.shutdown_request.store(true, Ordering::Relaxed);
    wait_for_flag(&shared.shutdown_ack, Duration::from_millis(800));
    ticker.stop();
    capture.stop();
    // 退出前把缓冲里的最后一批轨迹点送出去（失败就丢弃，不阻塞退出）。
    flush_trace(&outbound, &shared);
    let frames_sent = outbound.shutdown();
    let buckets_dropped = shared.dropped.load(Ordering::Relaxed);
    let live_frames_dropped = live_sink.dropped();

    match control {
        Ok(reason) => Ok(HelperOutcome {
            reason,
            client_pid,
            frames_sent,
            buckets_dropped,
            live_frames_dropped,
        }),
        // 控制帧写不出去 = 对端已断开，按正常断开收尾。
        Err(HelperError::ClientGone) => Ok(HelperOutcome {
            reason: ShutdownReason::ClientDisconnected,
            client_pid,
            frames_sent,
            buckets_dropped,
            live_frames_dropped,
        }),
        Err(err) => Err(err),
    }
}

fn control_loop(
    reader: &mut FrameReader,
    outbound: &Outbound,
    shared: &Arc<Shared>,
    options: &HelperOptions,
) -> Result<ShutdownReason, HelperError> {
    loop {
        let frame = match reader.read_frame(options.heartbeat_timeout) {
            Ok(frame) => frame,
            Err(IpcError::ReadTimeout) => return Ok(ShutdownReason::HeartbeatTimeout),
            Err(IpcError::Disconnected) => return Ok(ShutdownReason::ClientDisconnected),
            Err(other) => return Err(HelperError::Ipc(other)),
        };
        let message = ClientMessage::decode(frame)?;
        match message {
            ClientMessage::Ping => outbound.send(HelperMessage::Pong)?,
            // 重复 Hello：已经握过手，忽略即可。
            ClientMessage::Hello(_) => {}
            ClientMessage::SetPaused(message) => {
                shared.paused.store(message.paused, Ordering::Relaxed);
                send_state(outbound, shared)?;
                outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
            }
            ClientMessage::SetForegroundEnabled(message) => {
                #[cfg(windows)]
                handpulse_capture_core::foreground::set_enabled(message.enabled);
                outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
            }
            ClientMessage::ResetGamepadCounts(message) => {
                #[cfg(windows)]
                handpulse_capture_core::gamepad::reset_counts();
                outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
            }
            ClientMessage::SetTraceEnabled(message) => {
                if message.enabled {
                    shared.trace_enabled.store(true, Ordering::SeqCst);
                    diag::log("trace enabled=true");
                    outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
                } else {
                    shared.trace_enabled.store(false, Ordering::SeqCst);
                    // 屏障代数：聚合器与状态线程都观察到关闭并清空缓冲后才回 Ack，
                    // 避免主程序清库时 helper 仍在发送旧点。
                    let stop_gen = shared.trace_stop_gen.fetch_add(1, Ordering::SeqCst) + 1;
                    let stopped =
                        wait_for_trace_stop(shared, stop_gen, Duration::from_millis(1500));
                    if stopped {
                        diag::log("trace enabled=false (stopped)");
                        outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
                    } else {
                        diag::log("trace enabled=false stop timeout");
                        outbound.send(HelperMessage::Ack(Ack::failed(
                            message.request_id,
                            "停止轨迹采集超时",
                        )))?;
                    }
                }
            }
            ClientMessage::SetBucketSeconds(message) => {
                if message.seconds == 0 || message.seconds > 86_400 {
                    outbound.send(HelperMessage::Ack(Ack::failed(
                        message.request_id,
                        "bucket_seconds 必须落在 1..=86400",
                    )))?;
                } else {
                    shared
                        .bucket_seconds
                        .store(message.seconds, Ordering::Relaxed);
                    send_state(outbound, shared)?;
                    outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
                }
            }
            ClientMessage::ResetSession(message) => {
                shared.reset_ack.store(false, Ordering::Relaxed);
                shared.reset_request.store(true, Ordering::Relaxed);
                let done = wait_for_flag(&shared.reset_ack, Duration::from_millis(1500));
                send_state(outbound, shared)?;
                if done {
                    outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
                } else {
                    outbound.send(HelperMessage::Ack(Ack::failed(
                        message.request_id,
                        "重置会话超时",
                    )))?;
                }
            }
            ClientMessage::RequestSnapshot(message) => {
                send_state(outbound, shared)?;
                outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
            }
            ClientMessage::Shutdown(message) => {
                outbound.send(HelperMessage::Ack(Ack::ok(message.request_id)))?;
                return Ok(ShutdownReason::Requested);
            }
        }
    }
}

fn send_state(outbound: &Outbound, shared: &Shared) -> Result<(), HelperError> {
    let (session, stats, summary) = {
        let snapshot = shared.snapshot.lock();
        (
            snapshot.session.clone(),
            snapshot.stats.clone(),
            snapshot.summary.clone(),
        )
    };
    outbound.send(HelperMessage::Snapshot(session))?;
    outbound.send(HelperMessage::Stats(stats))?;
    outbound.send(HelperMessage::Summary(summary))?;
    Ok(())
}

/// 把 Shared 缓冲里的轨迹点打包成一块发出去（失败不报错）。
fn flush_trace(outbound: &Outbound, shared: &Shared) {
    if !shared.trace_enabled.load(Ordering::Relaxed) {
        shared.trace_buf.lock().clear();
        return;
    }
    let points = {
        let mut buf = shared.trace_buf.lock();
        if buf.is_empty() {
            return;
        }
        Vec::from(std::mem::take(&mut *buf))
    };
    if let Some(chunk) = TraceChunk::from_points(points) {
        let _ = outbound.try_send(HelperMessage::Trace(chunk));
    }
}

fn reject(outbound: &Outbound, code: &str, message: &str) {
    let _ = outbound.send(HelperMessage::Error(WireError {
        code: code.to_string(),
        message: message.to_string(),
    }));
}

fn map_server_error(err: IpcError) -> HelperError {
    match err {
        IpcError::AlreadyRunning => HelperError::AlreadyRunning,
        other => HelperError::Ipc(other),
    }
}

fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        handpulse_capture_core::windows_raw::elevation_status().1
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn wait_for_flag(flag: &AtomicBool, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if flag.load(Ordering::Relaxed) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    flag.load(Ordering::Relaxed)
}

/// 等聚合器与状态线程都确认观察到了 `trace_stop_gen >= stop_gen`（已停止采样并清空缓冲）。
fn wait_for_trace_stop(shared: &Shared, stop_gen: u64, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if shared.trace_stop_ack.load(Ordering::Acquire) >= stop_gen {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    shared.trace_stop_ack.load(Ordering::Acquire) >= stop_gen
}

/// 主程序是 Per-Monitor V2；helper 若保持 DPI-unaware，`GetCursorPos` / `GetSystemMetrics`
/// 会返回缩放后的逻辑坐标，轨迹点与主程序查到的显示器边界（物理像素）就对不上。
/// helper 没有窗口，这里只需要在启动最早处声明一次，失败（已被清单设置过）忽略即可。
#[cfg(windows)]
fn ensure_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    let ok = unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok()
    };
    diag::log(format!("dpi awareness per-monitor-v2 set: {ok}"));
}

#[cfg(not(windows))]
fn ensure_dpi_awareness() {}

#[cfg(windows)]
fn set_below_normal_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// 冷轨迹落盘分片间隔：live UI 已通过 `LiveFrame.trace` 在 <20ms 内拿到点，
/// 冷 `TraceChunk` 管道分片拉长至 1.5s 或攒满 256 点再发，兼顾低开销与 e2e 2s 心跳窗口。
const TRACE_FLUSH_INTERVAL: Duration = Duration::from_millis(1500);
const TRACE_FLUSH_BATCH_LEN: usize = 256;
/// 管道背压时轨迹分片重试退避（250ms 起，2× 增长，封顶 2s）。
const TRACE_RETRY_MIN: Duration = Duration::from_millis(250);
const TRACE_RETRY_MAX: Duration = Duration::from_secs(2);

/// 状态推送线程：手柄状态变更触发（已连接时 1Hz 保活，未连接 0 帧/秒）；
/// Stats / SessionSummary / SessionSnapshot / CurrentBucket 1Hz。
///
/// 主程序的 `get_capture_stats` / `get_session_summary` / `get_current_bucket` 都读这份缓存，
/// 不需要为每个命令向 helper 发请求。
struct StateTicker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl StateTicker {
    fn spawn(tx: Sender<Frame>, shared: Arc<Shared>) -> Result<Self, HelperError> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = std::thread::Builder::new()
            .name("hp-helper-state".into())
            .spawn(move || {
                #[cfg(windows)]
                set_below_normal_priority();

                let mut last_state = Instant::now();
                let mut last_trace = Instant::now();
                let mut trace_retry_at: Option<Instant> = None;
                let mut trace_retry_delay = TRACE_RETRY_MIN;
                let mut last_pad: Option<GamepadState> = None;
                let mut last_pad_sent = Instant::now();
                while !thread_stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));

                    // 前台应用元信息：只上报新发现项；主程序负责写 app_registry。
                    #[cfg(windows)]
                    let discovered = handpulse_capture_core::foreground::drain_discovered_apps();
                    #[cfg(not(windows))]
                    let discovered: Vec<handpulse_capture_core::AppMeta> = Vec::new();
                    if !discovered.is_empty()
                        && let Ok(frame) = HelperMessage::AppsDiscovered(discovered).encode()
                    {
                        let _ = tx.try_send(frame);
                    }

                    // 冷鼠标轨迹分片：攒满 256 点或满 1.5s 打包发送；关闭时清空并确认停止屏障。
                    if shared.trace_enabled.load(Ordering::Relaxed) {
                        let now = Instant::now();
                        let gate_open = trace_retry_at.is_none_or(|retry_at| now >= retry_at);
                        if gate_open {
                            let time_due = last_trace.elapsed() >= TRACE_FLUSH_INTERVAL;
                            let points = {
                                let mut buf = shared.trace_buf.lock();
                                if buf.is_empty() {
                                    None
                                } else if time_due || buf.len() >= TRACE_FLUSH_BATCH_LEN {
                                    Some(Vec::from(std::mem::take(&mut *buf)))
                                } else {
                                    None
                                }
                            };
                            if let Some(points) = points
                                && let Some(chunk) = TraceChunk::from_points(points)
                            {
                                let msg = HelperMessage::Trace(chunk);
                                if let Ok(frame) = msg.encode() {
                                    match tx.try_send(frame) {
                                        Ok(()) => {
                                            last_trace = now;
                                            trace_retry_at = None;
                                            trace_retry_delay = TRACE_RETRY_MIN;
                                        }
                                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                                            // 管道短暂背压：不 clone 点集，把未发送的点放回缓冲头部；
                                            // 退避 250ms→2s，避免每个 100ms tick 重复编码整帧。
                                            if let HelperMessage::Trace(chunk) = msg {
                                                let mut buf = shared.trace_buf.lock();
                                                let keep = handpulse_capture_core::TRACE_BUFFER_CAP
                                                    .saturating_sub(buf.len());
                                                let start = chunk.points.len().saturating_sub(keep);
                                                for pt in
                                                    chunk.points[start..].iter().rev().copied()
                                                {
                                                    buf.push_front(pt);
                                                }
                                            }
                                            trace_retry_at = Some(now + trace_retry_delay);
                                            trace_retry_delay =
                                                (trace_retry_delay * 2).min(TRACE_RETRY_MAX);
                                        }
                                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {}
                                    }
                                }
                            }
                        }
                    } else {
                        trace_retry_at = None;
                        trace_retry_delay = TRACE_RETRY_MIN;
                        shared.trace_buf.lock().clear();
                        // 确认停止屏障：聚合器可能还在处理上一批点，等它清空本地批并确认。
                        let stop_gen = shared.trace_stop_gen.load(Ordering::Acquire);
                        if shared.trace_stop_ack.load(Ordering::Acquire) < stop_gen {
                            shared.trace_stop_ack.fetch_max(stop_gen, Ordering::Release);
                        }
                    }

                    // 复用 gamepad 后台线程发布的最新状态（零 XInputGetState 重复调用）；
                    // 仅在状态变化、首拍或已连接时的 1Hz 保活才发帧，无手柄连接时 0 空闲帧/秒。
                    #[cfg(windows)]
                    let pad = handpulse_capture_core::gamepad::latest_state();
                    #[cfg(not(windows))]
                    let pad = GamepadState::default();
                    let pad_changed = last_pad.as_ref() != Some(&pad);
                    let pad_keepalive =
                        pad.connected && last_pad_sent.elapsed() >= Duration::from_secs(1);
                    if pad_changed || pad_keepalive {
                        if let Ok(frame) = HelperMessage::Gamepad(pad.clone()).encode() {
                            let _ = tx.try_send(frame);
                        }
                        last_pad = Some(pad);
                        last_pad_sent = Instant::now();
                    }

                    if last_state.elapsed() < Duration::from_secs(1) {
                        continue;
                    }
                    last_state = Instant::now();
                    let (stats, summary, session) = {
                        let snapshot = shared.snapshot.lock();
                        (
                            snapshot.stats.clone(),
                            snapshot.summary.clone(),
                            snapshot.session.clone(),
                        )
                    };
                    for message in [
                        HelperMessage::Stats(stats),
                        HelperMessage::Summary(summary),
                        HelperMessage::Snapshot(session),
                    ] {
                        if let Ok(frame) = message.encode() {
                            // 队列满就跳过这一拍，状态不是关键数据。
                            let _ = tx.try_send(frame);
                        }
                    }
                    if let Some(bucket) = shared.live_bucket.lock().clone()
                        && let Ok(frame) = HelperMessage::CurrentBucket(Box::new(bucket)).encode()
                    {
                        let _ = tx.try_send(frame);
                    }
                }
            })
            .map_err(|e| HelperError::Internal(format!("状态线程启动失败：{e}")))?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use handpulse_capture_core::TracePoint;

    /// 管道背压时冷轨迹分片必须回放回缓冲，不丢点、不 clone、不每 100ms 重试。
    #[test]
    fn state_ticker_reinserts_trace_on_backpressure_without_loss() {
        let shared = Shared::new(60);
        shared.trace_enabled.store(true, Ordering::Relaxed);
        {
            let mut buf = shared.trace_buf.lock();
            for i in 0..300i64 {
                buf.push_back(TracePoint {
                    ts: 1000 + i,
                    x: i as i32,
                    y: -(i as i32),
                });
            }
        }
        let (tx, _rx) = crossbeam_channel::bounded(1);
        // 先占满出站队列：ticker 的 Trace 帧 try_send 会得到 Full。
        tx.try_send(HelperMessage::Stats(Default::default()).encode().unwrap())
            .unwrap();
        let ticker = StateTicker::spawn(tx, shared.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(2300));
        ticker.stop();

        let buf = shared.trace_buf.lock();
        assert_eq!(buf.len(), 300, "背压回放不能丢点也不能重复");
        let ts: Vec<i64> = buf.iter().map(|p| p.ts).collect();
        assert_eq!(ts, (1000..1300).collect::<Vec<_>>(), "回放必须保持原顺序");
    }

    #[test]
    fn trace_stop_waits_for_ack_generation() {
        let shared = Shared::new(60);
        let stop_gen = shared.trace_stop_gen.fetch_add(1, Ordering::SeqCst) + 1;
        assert!(!wait_for_trace_stop(
            &shared,
            stop_gen,
            Duration::from_millis(20)
        ));
        shared.trace_stop_ack.fetch_max(stop_gen, Ordering::Release);
        assert!(wait_for_trace_stop(
            &shared,
            stop_gen,
            Duration::from_millis(20)
        ));
    }
}
