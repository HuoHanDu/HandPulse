//! CaptureClient：主程序侧的采集组件客户端（Phase 3）。
//!
//! 职责：
//! - 连接 / 重连命名管道，完成 HelperHello / ClientHello 握手；
//! - 把 helper 推送的 Stats / Summary / Snapshot / CurrentBucket / GamepadState 写进本地缓存，
//!   现有命令（`get_capture_stats` 等）继续读 `Shared`，前端零改动；
//! - LiveFrame 转发给现有 Tauri Channel 订阅者；
//! - 数据桶按 `(ts, device)` 去重后交给 Writer；
//! - 控制命令（暂停 / 前台开关 / 重置 / 手柄清零 / 桶粒度）带 Ack 等待。
//!
//! Phase 3 默认仍走本地采集；只有 `HANDPULSE_CAPTURE_MODE=helper` 时才启用本模块，
//! 用于 A/B 验证两条采集路径的数据一致性。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;

use handpulse_capture_core::{AppMeta, BucketSink, Device, GamepadState, Shared, TraceSink};
use handpulse_capture_ipc::{IpcError, PipeConnection, connect, default_endpoint};
use handpulse_capture_protocol::{
    Ack, ClientHello, ClientMessage, Frame, HelperMessage, PROTOCOL_VERSION, RequestSnapshot,
    ResetGamepadCounts, ResetSession, SetBucketSeconds, SetForegroundEnabled, SetPaused,
    SetTraceEnabled, Shutdown, check_protocol,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// 读超时同时也是心跳检查粒度。
const READ_POLL: Duration = Duration::from_millis(500);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const RECONNECT_MIN: Duration = Duration::from_millis(250);
const RECONNECT_MAX: Duration = Duration::from_secs(2);
const WRITER_QUEUE: usize = 256;
/// 退出时等 helper flush 当前桶的时间。
const SHUTDOWN_FLUSH_WAIT: Duration = Duration::from_millis(1500);
/// 桶去重窗口；按 `(ts, device, session_id)`，每次新连接清空。
const DEDUPE_CAP: usize = 4096;

/// 连接状态事件：由 `capture_mode::LaunchPolicy` 消费。
///
/// 回调在客户端重连线程里执行（可能包含一次 UAC 或 `schtasks` 调用），
/// 因此**不能**阻塞 UI / IPC 命令线程；策略内部自带节流。
pub type LaunchHook = Arc<dyn Fn(crate::capture_mode::LaunchEvent) + Send + Sync>;

/// 应用元信息出口：写入 `app_registry`（主程序侧，不进入桶 payload）。
pub trait AppMetaSink: Send + Sync {
    fn send(&self, apps: Vec<AppMeta>) -> bool;
}

/// 主程序侧客户端；`CaptureHandle` 在 helper 模式下持有它。
pub struct CaptureClient {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

struct Inner {
    shared: Arc<Shared>,
    /// 数据桶出口；没有数据库时为 None，桶会被计数丢弃，但统计/实时帧仍可用。
    bucket_sink: Option<Arc<dyn BucketSink>>,
    endpoint: String,
    /// 连接失败时按采集模式恢复（启动普通 helper / 触发任务 / 一次 UAC 注册）。
    launch_hook: Option<LaunchHook>,
    /// 轨迹块出口；未启用轨迹记录时为 None。
    trace_sink: Option<Arc<dyn TraceSink>>,
    /// 前台应用元信息出口；无数据库时为空。
    app_sink: Mutex<Option<Arc<dyn AppMetaSink>>>,
    /// 是否在握手完成前校验服务端进程镜像为同目录 `handpulse-capture-helper.exe`；
    /// 生产环境恒为 true，进程内 mock 测试为 false。
    verify_server: bool,
    /// 本地期望的暂停状态；握手时同步给 helper，避免断线重连后状态漂移。
    paused: AtomicBool,
    /// 本地期望的前台应用统计开关（默认关闭）；握手时同步给 helper。
    foreground_enabled: AtomicBool,
    /// 本地希望 helper 使用的轨迹开关状态；握手时同步给 helper。
    trace_enabled: AtomicBool,
    /// 当前连接的写线程入口；断线时置空。
    outbox: Mutex<Option<Sender<Frame>>>,
    pending: Mutex<HashMap<u64, Sender<Result<(), String>>>>,
    next_id: AtomicU64,
    gamepad: Mutex<GamepadState>,
    helper_elevated: Mutex<Option<bool>>,
    connected: AtomicBool,
    stop: AtomicBool,
    /// 更新安装前挂起自动重连与拉起，防止重连把 helper 拉回来重新锁住 exe。
    suspend_reconnect: AtomicBool,
    seen: Mutex<SeenBuckets>,
    /// 主程序侧的实时帧序号：helper 重启后它自己的 seq 会从 0 重新开始，
    /// 前端按 seq 单调去重，这里统一改写为主程序单调序号，避免新帧被丢弃。
    live_seq: AtomicU64,
}

impl CaptureClient {
    /// 生产路径请用 [`Self::new_with_hook`]；这里保留无回调构造以便测试/工具复用。
    #[allow(dead_code)]
    pub fn new(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
    ) -> Result<Self, String> {
        Self::new_with_hook(shared, bucket_sink, None)
    }

    /// 带恢复回调的构造：生产路径用这个，测试/工具不传回调。
    pub fn new_with_hook(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        launch_hook: Option<LaunchHook>,
    ) -> Result<Self, String> {
        Self::new_with_trace(shared, bucket_sink, launch_hook, None)
    }

    /// 生产构造：同时带恢复回调与轨迹出口（默认开启服务端进程校验）。
    pub fn new_with_trace(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        launch_hook: Option<LaunchHook>,
        trace_sink: Option<Arc<dyn TraceSink>>,
    ) -> Result<Self, String> {
        let endpoint = default_endpoint().map_err(|e| format!("计算采集组件管道名失败：{e}"))?;
        Ok(Self::build(
            shared,
            bucket_sink,
            endpoint,
            launch_hook,
            trace_sink,
            true,
        ))
    }

    /// 测试/多实例用：指定管道名（跳过服务端进程校验以支持进程内 mock server）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_endpoint(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        endpoint: String,
    ) -> Self {
        Self::with_endpoint_and_hook(shared, bucket_sink, endpoint, None)
    }

    pub fn with_endpoint_and_hook(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        endpoint: String,
        launch_hook: Option<LaunchHook>,
    ) -> Self {
        Self::with_endpoint_hook_trace(shared, bucket_sink, endpoint, launch_hook, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_endpoint_hook_trace(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        endpoint: String,
        launch_hook: Option<LaunchHook>,
        trace_sink: Option<Arc<dyn TraceSink>>,
    ) -> Self {
        Self::build(
            shared,
            bucket_sink,
            endpoint,
            launch_hook,
            trace_sink,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        shared: Arc<Shared>,
        bucket_sink: Option<Arc<dyn BucketSink>>,
        endpoint: String,
        launch_hook: Option<LaunchHook>,
        trace_sink: Option<Arc<dyn TraceSink>>,
        verify_server: bool,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                shared,
                bucket_sink,
                endpoint,
                launch_hook,
                trace_sink,
                app_sink: Mutex::new(None),
                verify_server,
                paused: AtomicBool::new(false),
                foreground_enabled: AtomicBool::new(false),
                trace_enabled: AtomicBool::new(false),
                outbox: Mutex::new(None),
                pending: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
                gamepad: Mutex::new(GamepadState::default()),
                helper_elevated: Mutex::new(None),
                connected: AtomicBool::new(false),
                stop: AtomicBool::new(false),
                suspend_reconnect: AtomicBool::new(false),
                seen: Mutex::new(SeenBuckets::new()),
                live_seq: AtomicU64::new(0),
            }),
            thread: Mutex::new(None),
        }
    }

    pub fn start(&self) {
        let inner = self.inner.clone();
        let handle = std::thread::Builder::new()
            .name("hp-capture-client".into())
            .spawn(move || run(inner))
            .expect("spawn hp-capture-client");
        *self.thread.lock() = Some(handle);
    }

    pub fn connected(&self) -> bool {
        self.inner.connected.load(Ordering::Relaxed)
    }

    pub fn helper_elevated(&self) -> Option<bool> {
        *self.inner.helper_elevated.lock()
    }

    pub fn gamepad_state(&self) -> GamepadState {
        self.inner.gamepad.lock().clone()
    }

    pub fn set_app_sink(&self, sink: Option<Arc<dyn AppMetaSink>>) {
        *self.inner.app_sink.lock() = sink;
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        self.inner.paused.store(paused, Ordering::Relaxed);
        self.inner.shared.paused.store(paused, Ordering::Relaxed);
        if !self.connected() {
            return Ok(());
        }
        self.inner
            .request(|request_id| ClientMessage::SetPaused(SetPaused { request_id, paused }))
    }

    pub fn set_foreground_enabled(&self, enabled: bool) -> Result<(), String> {
        self.inner
            .foreground_enabled
            .store(enabled, Ordering::Relaxed);
        if !self.connected() {
            return Ok(());
        }
        self.inner.request(|request_id| {
            ClientMessage::SetForegroundEnabled(SetForegroundEnabled {
                request_id,
                enabled,
            })
        })
    }

    pub fn reset_session(&self) -> Result<(), String> {
        self.inner
            .request(|request_id| ClientMessage::ResetSession(ResetSession { request_id }))?;
        // 复位后清掉本地缓存，避免 `today` 查询把旧桶再补一次。
        *self.inner.shared.live_bucket.lock() = None;
        let mut snapshot = self.inner.shared.snapshot.lock();
        snapshot.session = Default::default();
        snapshot.summary = Default::default();
        Ok(())
    }

    pub fn reset_gamepad_counts(&self) -> Result<(), String> {
        // 立即同步清零本地缓存计数，避免前端 50ms 轮询在 helper 下次推送前读回旧值。
        self.inner.gamepad.lock().counts.fill(0);
        let result = self.inner.request(|request_id| {
            ClientMessage::ResetGamepadCounts(ResetGamepadCounts { request_id })
        });
        if result.is_ok() {
            // 再次清零以覆盖请求期间在管道上并发到达的旧 GamepadState 帧。
            self.inner.gamepad.lock().counts.fill(0);
        }
        result
    }

    pub fn set_bucket_seconds(&self, seconds: u32) -> Result<(), String> {
        self.inner
            .shared
            .bucket_seconds
            .store(seconds, Ordering::Relaxed);
        if !self.connected() {
            return Ok(());
        }
        self.inner.request(|request_id| {
            ClientMessage::SetBucketSeconds(SetBucketSeconds {
                request_id,
                seconds,
            })
        })
    }

    /// 只记录本地期望的轨迹开关（未连接时等握手同步给 helper）。
    pub fn set_trace_enabled_state(&self, enabled: bool) {
        self.inner.trace_enabled.store(enabled, Ordering::Relaxed);
    }

    /// 设置鼠标轨迹记录开关；未连接时只记录，连接后握手自动同步。
    pub fn set_trace_enabled(&self, enabled: bool) -> Result<(), String> {
        self.inner.trace_enabled.store(enabled, Ordering::Relaxed);
        if !self.connected() {
            return Ok(());
        }
        self.inner.request(|request_id| {
            ClientMessage::SetTraceEnabled(SetTraceEnabled {
                request_id,
                enabled,
            })
        })
    }

    /// 更新前暂停自动重连并让 helper 优雅退出（释放 exe 文件锁），
    /// 避免重连线程立刻把 helper 拉回来导致 NSIS 覆盖失败。
    /// 若更新取消，调用 [`Self::resume_reconnect`]（由 `ensure_capture` / 模式切换触发）恢复。
    pub fn suspend_reconnect_and_shutdown(&self) {
        self.inner.suspend_reconnect.store(true, Ordering::Relaxed);
        self.shutdown_helper();
    }

    /// 恢复被 [`Self::suspend_reconnect_and_shutdown`] 挂起的自动重连。
    pub fn resume_reconnect(&self) {
        self.inner.suspend_reconnect.store(false, Ordering::Relaxed);
    }

    /// 让 helper 优雅退出（不挂起连接线程；用于模式切换/测试）。
    pub fn shutdown_helper(&self) {
        if !self.connected() {
            return;
        }
        let _ = self
            .inner
            .request(|request_id| ClientMessage::Shutdown(Shutdown { request_id }));
        let deadline = Instant::now() + SHUTDOWN_FLUSH_WAIT;
        while self.connected() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 退出：请求 helper flush 并关闭，等它断开后停线程。
    pub fn shutdown(&self) {
        if self.connected() {
            let _ = self
                .inner
                .request(|request_id| ClientMessage::Shutdown(Shutdown { request_id }));
            let deadline = Instant::now() + SHUTDOWN_FLUSH_WAIT;
            while self.connected() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        self.inner.stop.store(true, Ordering::Relaxed);
        self.inner.set_outbox(None);
        if let Some(handle) = self.thread.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Inner {
    fn notify(&self, event: crate::capture_mode::LaunchEvent) {
        if let Some(hook) = &self.launch_hook {
            hook(event);
        }
    }

    fn set_outbox(&self, sender: Option<Sender<Frame>>) {
        *self.outbox.lock() = sender;
    }

    fn mark_connected(&self) {
        self.connected.store(true, Ordering::Relaxed);
        *self.shared.error.lock() = None;
        self.shared.snapshot.lock().stats.running = true;
    }

    fn mark_disconnected(&self) {
        self.connected.store(false, Ordering::Relaxed);
        *self.helper_elevated.lock() = None;
        self.fail_pending("采集组件已断开");
        self.set_outbox(None);
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        *self.shared.error.lock() = Some("采集组件未连接（自动重试中）".into());
        let mut snapshot = self.shared.snapshot.lock();
        snapshot.stats.running = false;
        snapshot.stats.error = Some("采集组件未连接".into());
    }

    fn fail_pending(&self, message: &str) {
        let waiters: Vec<_> = self.pending.lock().drain().map(|(_, tx)| tx).collect();
        for waiter in waiters {
            let _ = waiter.send(Err(message.to_string()));
        }
    }

    fn resolve_ack(&self, ack: Ack) {
        if let Some(waiter) = self.pending.lock().remove(&ack.request_id) {
            let result = if ack.ok {
                Ok(())
            } else {
                Err(ack
                    .error
                    .unwrap_or_else(|| "采集组件拒绝了该操作".to_string()))
            };
            let _ = waiter.send(result);
        }
    }

    fn request(&self, build: impl FnOnce(u64) -> ClientMessage) -> Result<(), String> {
        let sender = self
            .outbox
            .lock()
            .clone()
            .ok_or_else(|| "采集组件未连接".to_string())?;
        let request_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (ack_tx, ack_rx) = bounded(1);
        self.pending.lock().insert(request_id, ack_tx);
        let frame = build(request_id)
            .encode()
            .map_err(|e| format!("编码控制命令失败：{e}"))?;
        if sender.send(frame).is_err() {
            self.pending.lock().remove(&request_id);
            return Err("采集组件已断开".into());
        }
        match ack_rx.recv_timeout(CONTROL_TIMEOUT) {
            Ok(result) => result,
            Err(_) => {
                self.pending.lock().remove(&request_id);
                Err("采集组件无响应".into())
            }
        }
    }

    fn dispatch(&self, frame: Frame) -> bool {
        match HelperMessage::decode(frame) {
            Ok(HelperMessage::Stats(stats)) => {
                self.shared.snapshot.lock().stats = stats;
            }
            Ok(HelperMessage::Snapshot(session)) => {
                self.shared.snapshot.lock().session = session;
            }
            Ok(HelperMessage::Summary(summary)) => {
                self.shared.snapshot.lock().summary = summary;
            }
            Ok(HelperMessage::Live(mut frame)) => {
                // helper 每次重启 seq 都从 0 开始；改写为主程序侧单调序号，
                // 否则前端（按 seq 单调去重）会把重启后的实时帧全部当成旧帧丢弃。
                frame.seq = self.live_seq.fetch_add(1, Ordering::Relaxed);
                // 先克隆 sink 再释放锁：Channel::send 涉及 webview IPC，
                // 不能在持有 live 锁时调用（避免与 subscribe/unsubscribe 形成锁序死锁）。
                let sink = self.shared.live.lock().as_ref().cloned();
                if let Some(sink) = sink
                    && !sink.send(frame)
                {
                    // 发送失败只清订阅，但必须确认仍是同一个订阅者，避免误清刚注册的新订阅。
                    let mut slot = self.shared.live.lock();
                    if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, &sink)) {
                        *slot = None;
                    }
                }
            }
            Ok(HelperMessage::CurrentBucket(bucket)) => {
                *self.shared.live_bucket.lock() = Some(*bucket);
            }
            Ok(HelperMessage::Bucket(bucket)) => {
                // 在交给 writer 落库前先清掉 live_bucket 中同时间戳同设备的未关桶缓存，
                // 防止 writer 落库并递增 data_version 后、下一次 1Hz CurrentBucket 推送
                // 到达前的 0~1s 窗口内被前端查询双重计数（进而被 useMonotonic 锁死）。
                {
                    let mut slot = self.shared.live_bucket.lock();
                    if let Some(cur) = slot.as_mut()
                        && cur.ts == bucket.ts
                    {
                        match bucket.device {
                            Device::Kb => cur.kb = Default::default(),
                            Device::Mouse => cur.mouse = Default::default(),
                            Device::Pad => {}
                        }
                    }
                }
                // 去重键：同一连接内 `(ts, device, session_id)`；同分钟内若会话重启/复位
                // 产生新的 session_id，必须放行给 writer 合并，不能误丢弃。
                let session_id = bucket_session_id(&bucket);
                if self
                    .seen
                    .lock()
                    .insert(bucket.ts, bucket.device, session_id)
                {
                    let delivered = match &self.bucket_sink {
                        Some(sink) => sink.send(bucket),
                        None => false,
                    };
                    if !delivered {
                        self.shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            Ok(HelperMessage::Gamepad(gamepad)) => {
                *self.gamepad.lock() = gamepad;
            }
            Ok(HelperMessage::Ack(ack)) => self.resolve_ack(ack),
            Ok(HelperMessage::Error(error)) => {
                *self.shared.error.lock() =
                    Some(format!("采集组件错误（{}）：{}", error.code, error.message));
            }
            Ok(HelperMessage::Pong) | Ok(HelperMessage::Hello(_)) => {}
            Ok(HelperMessage::Trace(chunk)) => {
                // 禁用期间（清库屏障/用户关闭）迟到的 Trace 直接丢弃，避免旧点重新落库。
                // 轨迹不是关键数据：写库失败只丢弃这一块，不影响采集。
                if self.trace_enabled.load(Ordering::Relaxed)
                    && let Some(sink) = &self.trace_sink
                {
                    let _ = sink.send(chunk);
                }
            }
            Ok(HelperMessage::AppsDiscovered(apps)) => {
                let sink = self.app_sink.lock().clone();
                if let Some(sink) = sink {
                    let _ = sink.send(apps);
                }
            }
            Err(error) => {
                *self.shared.error.lock() = Some(format!("采集协议错误：{error}"));
                return false;
            }
        }
        true
    }
}

/// 把底层连接错误转成用户能理解的提示。
fn friendly_connect_error(err: &IpcError) -> String {
    let text = err.to_string();
    if text.contains("Win32 错误 5") || text.contains("ERROR_ACCESS_DENIED") {
        "访问被拒绝：采集组件可能运行在另一个 Windows 账户下（请确认用管理员账户运行 HandPulse）"
            .to_string()
    } else if text.contains("Win32 错误 2") || text.contains("ClientTimeout") {
        "采集组件未启动".to_string()
    } else {
        text
    }
}

/// 从桶 payload 提取 `session`（用于 `(ts, device, session_id)` 去重）。
fn bucket_session_id(bucket: &handpulse_capture_core::PersistBucket) -> u64 {
    use handpulse_capture_core::{KbPayload, MousePayload, PadPayload, decode};
    match bucket.device {
        Device::Kb => decode::<KbPayload>(&bucket.payload)
            .map(|p| p.session)
            .unwrap_or(0),
        Device::Mouse => decode::<MousePayload>(&bucket.payload)
            .map(|p| p.session)
            .unwrap_or(0),
        Device::Pad => decode::<PadPayload>(&bucket.payload)
            .map(|p| p.session)
            .unwrap_or(0),
    }
}

/// 纯函数：判断管道服务端进程镜像是否为预期的同目录 `handpulse-capture-helper.exe`（大小写不敏感）。
fn is_expected_helper(actual: &Path, expected: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }
    normalize(actual) == normalize(expected)
}

/// 读取指定进程的完整镜像路径。
#[cfg(windows)]
fn process_image_path(pid: u32) -> Option<PathBuf> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = vec![0u16; 32 * 1024];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        result.ok()?;
        buffer.truncate(length as usize);
        Some(PathBuf::from(String::from_utf16_lossy(&buffer)))
    }
}

#[cfg(not(windows))]
fn process_image_path(_pid: u32) -> Option<PathBuf> {
    None
}

/// 校验服务端进程身份：必须与当前主程序同目录下的 `handpulse-capture-helper.exe` 一致。
fn verify_server_pid(pid: u32) -> Result<(), String> {
    let main_exe = std::env::current_exe().map_err(|e| format!("无法定位主程序路径：{e}"))?;
    let expected = crate::autostart::helper_exe(&main_exe)?;
    let actual = process_image_path(pid)
        .ok_or_else(|| format!("无法读取采集组件进程路径（pid={pid}），已拒绝连接"))?;
    if is_expected_helper(&actual, &expected) {
        Ok(())
    } else {
        Err(format!(
            "拒绝连接未知采集组件：{}（预期 {}）",
            actual.display(),
            expected.display()
        ))
    }
}

/// 短步长可中断休眠：收到 `stop` 或 `suspend_reconnect` 变化后尽快响应，避免退出卡 2–4 秒。
fn sleep_interruptible(inner: &Inner, dur: Duration) {
    const STEP: Duration = Duration::from_millis(50);
    let deadline = Instant::now() + dur;
    while !inner.stop.load(Ordering::Relaxed) && !inner.suspend_reconnect.load(Ordering::Relaxed) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        std::thread::sleep(remaining.min(STEP));
    }
}

fn run(inner: Arc<Inner>) {
    let mut backoff = RECONNECT_MIN;
    let mut failures: u32 = 0;
    let mut last_error_log = String::new();
    let mut last_error_at = Instant::now()
        .checked_sub(Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    // 首次连接失败时间：短暂重连（helper 重启）期间不要立刻把 UI 标成“不可用”。
    let mut failed_since: Option<Instant> = None;

    while !inner.stop.load(Ordering::Relaxed) {
        if inner.suspend_reconnect.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        match connect(&inner.endpoint, CONNECT_TIMEOUT) {
            Ok(connection) => {
                backoff = RECONNECT_MIN;
                failures = 0;
                failed_since = None;
                // 连上后清掉上一轮的“未连接”提示；helper 上报的错误会重新写入。
                let _ = inner.shared.error.lock().take();
                crate::diag::log(format!(
                    "client connected endpoint={} elevated={:?}",
                    inner.endpoint,
                    *inner.helper_elevated.lock()
                ));
                session(&inner, connection);
                if inner.stop.load(Ordering::Relaxed) {
                    break;
                }
                if inner.suspend_reconnect.load(Ordering::Relaxed) {
                    continue;
                }
                // 断开后等待片刻重连（helper 可能正在重启）。
                sleep_interruptible(&inner, RECONNECT_MIN);
            }
            Err(err) => {
                failures += 1;
                if failed_since.is_none() {
                    failed_since = Some(Instant::now());
                }
                inner.mark_disconnected();
                if inner.stop.load(Ordering::Relaxed) {
                    break;
                }
                if inner.suspend_reconnect.load(Ordering::Relaxed) {
                    continue;
                }
                let text = format!("connect failed endpoint={} err={err}", inner.endpoint);
                // 首次失败立即记录，之后错误变化或每 30 秒记录一次，避免刷爆日志。
                if text != last_error_log || last_error_at.elapsed() >= Duration::from_secs(30) {
                    crate::diag::log(&text);
                    last_error_log = text;
                    last_error_at = Instant::now();
                }
                // 连续失败且持续 >3s 才把原因显示到 UI（Inspector 展示 capture.error）。
                if failures >= 3
                    && failed_since.is_some_and(|at| at.elapsed() >= Duration::from_secs(3))
                {
                    let mut slot = inner.shared.error.lock();
                    if slot.is_none() {
                        *slot = Some(format!(
                            "采集组件未连接：{}，自动重试中",
                            friendly_connect_error(&err)
                        ));
                    }
                }

                // 按当前采集模式恢复（策略内部节流）：普通模式直接起普通 helper，
                // 完整模式触发计划任务 / 必要时一次 UAC 注册按需任务。UAC 只在这里的
                // 后台线程里出现，不阻塞 UI 与 IPC 命令。
                inner.notify(crate::capture_mode::LaunchEvent::ConnectFailed);
                sleep_interruptible(&inner, backoff);
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
    inner.mark_disconnected();
}

fn session(inner: &Arc<Inner>, connection: PipeConnection) {
    crate::diag::log("client session start");
    if inner.verify_server {
        match connection
            .query_server_pid()
            .map_err(|e| format!("无法获取管道服务端 PID：{e}"))
            .and_then(verify_server_pid)
        {
            Ok(()) => {}
            Err(msg) => {
                crate::diag::log(format!("client server verify rejected: {msg}"));
                *inner.shared.error.lock() = Some(msg);
                return;
            }
        }
    }
    let (mut reader, writer) = match connection.split() {
        Ok(parts) => parts,
        Err(_) => return,
    };
    let (tx, rx) = bounded::<Frame>(WRITER_QUEUE);
    let writer_thread = std::thread::Builder::new()
        .name("hp-client-writer".into())
        .spawn(move || writer_loop(writer, rx))
        .ok();
    inner.set_outbox(Some(tx.clone()));
    inner.seen.lock().clear();

    if !handshake(inner, &mut reader, &tx) {
        crate::diag::log("client handshake failed");
        inner.set_outbox(None);
        if let Some(handle) = writer_thread {
            let _ = handle.join();
        }
        return;
    }

    let mut last_ping = Instant::now();
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            break;
        }
        // 心跳必须按时间发，**不能只在读超时时发**：快速输入时 helper 每 20ms 推一帧，
        // 读永远不会超时；若此时不发 Ping，helper 会在 heartbeat_timeout 后判定客户端
        // 失联并停采集退出，表现为“打着字突然断开/不可用/丢一段输入”。
        if last_ping.elapsed() >= HEARTBEAT_INTERVAL {
            // try_send：写线程短暂堵塞时不要卡住读循环，否则心跳会跟着停。
            if let Ok(frame) = ClientMessage::Ping.encode() {
                match tx.try_send(frame) {
                    Ok(()) => last_ping = Instant::now(),
                    Err(crossbeam_channel::TrySendError::Full(_)) => {}
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
                }
            }
        }
        match reader.read_frame(READ_POLL) {
            Ok(frame) => {
                if !inner.dispatch(frame) {
                    break;
                }
            }
            Err(IpcError::ReadTimeout) => {}
            Err(_) => break,
        }
    }

    inner.set_outbox(None);
    crate::diag::log("client session ended");
    // 必须先丢掉本地 sender，否则写线程的 recv() 永远等不到断开，join 会挂住。
    drop(tx);
    if let Some(handle) = writer_thread {
        let _ = handle.join();
    }
    // 让 connected 立刻变 false：重连循环/退出等待都依赖它。
    inner.mark_disconnected();
    // 一次真实会话结束（helper 崩溃/被杀/模式切换）：重新打开「启动中」窗口，
    // 避免 UI 先闪「采集未连接」再变成「正在启动」。主动退出（stop）或更新挂起不通知。
    if !inner.stop.load(Ordering::Relaxed) && !inner.suspend_reconnect.load(Ordering::Relaxed) {
        inner.notify(crate::capture_mode::LaunchEvent::Disconnected);
    }
}

fn handshake(
    inner: &Arc<Inner>,
    reader: &mut handpulse_capture_ipc::FrameReader,
    tx: &Sender<Frame>,
) -> bool {
    let frame = match reader.read_frame(CONNECT_TIMEOUT) {
        Ok(frame) => frame,
        Err(err) => {
            crate::diag::log(format!("handshake: read HelperHello failed: {err}"));
            return false;
        }
    };
    let hello = match HelperMessage::decode(frame) {
        Ok(HelperMessage::Hello(hello)) => hello,
        Ok(_) => {
            crate::diag::log("handshake: first frame is not HelperHello");
            return false;
        }
        Err(err) => {
            crate::diag::log(format!("handshake: decode HelperHello failed: {err}"));
            return false;
        }
    };
    if inner.verify_server
        && let Err(err) = verify_server_pid(hello.helper_pid)
    {
        crate::diag::log(format!("handshake: server verification failed: {err}"));
        *inner.shared.error.lock() = Some(err);
        return false;
    }
    if let Err(err) = check_protocol(hello.protocol) {
        crate::diag::log(format!(
            "handshake: protocol mismatch main={} helper={}: {err}",
            PROTOCOL_VERSION, hello.protocol
        ));
        *inner.shared.error.lock() = Some(format!(
            "采集组件协议版本不匹配：主程序 v{}，组件 v{}",
            PROTOCOL_VERSION, hello.protocol
        ));
        return false;
    }
    crate::diag::log(format!(
        "handshake ok helper={} elevated={} pid={}",
        hello.helper_version, hello.elevated, hello.helper_pid
    ));
    *inner.helper_elevated.lock() = Some(hello.elevated);

    let send = |message: ClientMessage| -> bool {
        match message.encode() {
            Ok(frame) => tx.send(frame).is_ok(),
            Err(_) => false,
        }
    };
    let next_id = || inner.next_id.fetch_add(1, Ordering::Relaxed);
    if !send(ClientMessage::Hello(ClientHello {
        protocol: PROTOCOL_VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        client_pid: std::process::id(),
    })) {
        return false;
    }
    // 每次连接都按主程序本地期望状态同步控制开关（helper 重启后状态会重置）。
    let _ = send(ClientMessage::SetPaused(SetPaused {
        request_id: next_id(),
        paused: inner.paused.load(Ordering::Relaxed),
    }));
    let _ = send(ClientMessage::SetForegroundEnabled(SetForegroundEnabled {
        request_id: next_id(),
        enabled: inner.foreground_enabled.load(Ordering::Relaxed),
    }));
    let seconds = inner.shared.bucket_seconds.load(Ordering::Relaxed);
    let _ = send(ClientMessage::SetBucketSeconds(SetBucketSeconds {
        request_id: next_id(),
        seconds,
    }));
    // 轨迹开关：每次连接都按主程序本地设置同步一次（helper 重启后状态会丢）。
    let _ = send(ClientMessage::SetTraceEnabled(SetTraceEnabled {
        request_id: next_id(),
        enabled: inner.trace_enabled.load(Ordering::Relaxed),
    }));
    let _ = send(ClientMessage::RequestSnapshot(RequestSnapshot {
        request_id: next_id(),
    }));

    inner.mark_connected();
    inner.notify(crate::capture_mode::LaunchEvent::Connected);
    true
}

fn writer_loop(
    mut writer: handpulse_capture_ipc::FrameWriter,
    rx: crossbeam_channel::Receiver<Frame>,
) {
    while let Ok(frame) = rx.recv() {
        if writer.write_frame(&frame, WRITE_TIMEOUT).is_err() {
            writer.cancel_pending_io();
            break;
        }
    }
}

#[derive(Default)]
struct SeenBuckets {
    order: VecDeque<(i64, Device, u64)>,
    set: HashSet<(i64, Device, u64)>,
}

impl SeenBuckets {
    fn new() -> Self {
        Self::default()
    }

    /// 返回 true 表示第一次见到该 `(ts, device, session_id)` 桶。
    fn insert(&mut self, ts: i64, device: Device, session_id: u64) -> bool {
        let key = (ts, device, session_id);
        if !self.set.insert(key) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > DEDUPE_CAP
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        true
    }

    fn clear(&mut self) {
        self.order.clear();
        self.set.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    use handpulse_capture_core::{KbPayload, LiveFrame, LiveSink, PersistBucket, Shared, decode};
    use handpulse_capture_helper::capture::CaptureMode;
    use handpulse_capture_helper::sim::{ScriptedStep, SimEvent, demo_script};
    use handpulse_capture_helper::{HelperOptions, ShutdownReason, run_helper};

    #[derive(Default)]
    struct RecordingBuckets(Mutex<Vec<PersistBucket>>);

    impl BucketSink for RecordingBuckets {
        fn send(&self, bucket: PersistBucket) -> bool {
            self.0.lock().push(bucket);
            true
        }
    }

    #[derive(Default)]
    struct RecordingLive(Mutex<Vec<LiveFrame>>);

    impl LiveSink for RecordingLive {
        fn send(&self, frame: LiveFrame) -> bool {
            self.0.lock().push(frame);
            true
        }
    }

    static NEXT_NAME: AtomicU32 = AtomicU32::new(0);

    fn unique_endpoint(tag: &str) -> String {
        let id = NEXT_NAME.fetch_add(1, Ordering::Relaxed);
        format!(
            r"\\.\pipe\handpulse-client-test-{}-{}-{}",
            std::process::id(),
            tag,
            id
        )
    }

    fn helper_options(endpoint: &str) -> HelperOptions {
        HelperOptions {
            pipe_name: Some(endpoint.to_string()),
            client_timeout: Duration::from_secs(5),
            hello_timeout: Duration::from_secs(2),
            heartbeat_timeout: Duration::from_secs(3),
            write_timeout: Duration::from_secs(2),
            bucket_seconds: 60,
            capture: CaptureMode::Simulated(demo_script()),
        }
    }

    fn wait_until(timeout: Duration, mut check: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if check() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        check()
    }

    struct Harness {
        shared: Arc<Shared>,
        buckets: Arc<RecordingBuckets>,
        live: Arc<RecordingLive>,
        client: CaptureClient,
    }

    fn harness(endpoint: &str) -> Harness {
        let shared = Shared::new(60);
        let live = Arc::new(RecordingLive::default());
        shared.set_live_sink(Some(live.clone() as Arc<dyn LiveSink>));
        let buckets = Arc::new(RecordingBuckets::default());
        let client = CaptureClient::with_endpoint(
            shared.clone(),
            Some(buckets.clone() as Arc<dyn BucketSink>),
            endpoint.to_string(),
        );
        Harness {
            shared,
            buckets,
            live,
            client,
        }
    }

    #[test]
    fn helper_mode_receives_state_live_and_buckets() {
        let endpoint = unique_endpoint("flow");
        let harness = harness(&endpoint);
        harness.client.start();

        // 客户端先起：先重试等待，helper 起来后应自动连上。
        std::thread::sleep(Duration::from_millis(300));
        assert!(!harness.client.connected(), "helper 未启动时不应显示已连接");

        let options = helper_options(&endpoint);
        let helper = std::thread::spawn(move || run_helper(&options));

        assert!(
            wait_until(Duration::from_secs(5), || harness.client.connected()),
            "客户端应当连上 helper"
        );
        assert!(
            wait_until(Duration::from_secs(3), || harness
                .shared
                .snapshot
                .lock()
                .stats
                .running),
            "应当收到 running=true 的 CaptureStats"
        );
        assert!(
            wait_until(Duration::from_secs(3), || !harness.live.0.lock().is_empty()),
            "应当收到 LiveFrame"
        );
        assert!(
            wait_until(Duration::from_secs(3), || !harness
                .shared
                .snapshot
                .lock()
                .session
                .keys
                .is_empty()),
            "应当收到带按键统计的 SessionSnapshot"
        );
        assert!(
            wait_until(Duration::from_secs(3), || harness
                .shared
                .live_bucket
                .lock()
                .is_some()),
            "应当收到 CurrentBucket（today 查询依赖它）"
        );

        // 控制命令 + ack
        harness.client.set_paused(true).expect("暂停应当有 ack");
        assert!(
            wait_until(Duration::from_secs(3), || harness
                .shared
                .snapshot
                .lock()
                .stats
                .paused),
            "helper 的 Stats 应当反映暂停"
        );
        harness.client.set_paused(false).expect("恢复应当有 ack");

        harness
            .client
            .set_bucket_seconds(10)
            .expect("桶粒度应当有 ack");
        harness
            .client
            .reset_gamepad_counts()
            .expect("手柄清零应当有 ack");

        // 重置会话：先关桶（Bucket 到达）再回 ack
        harness.client.reset_session().expect("重置应当有 ack");
        assert!(
            wait_until(Duration::from_secs(3), || !harness
                .buckets
                .0
                .lock()
                .is_empty()),
            "重置前应当 flush 出数据桶"
        );
        let buckets = harness.buckets.0.lock().clone();
        let kb = buckets
            .iter()
            .find(|bucket| bucket.device == Device::Kb)
            .expect("应当有键盘桶");
        assert!(kb.actions > 0);
        let payload: KbPayload = decode(&kb.payload).expect("桶 payload 可解码");
        assert!(payload.k.values().sum::<u32>() > 0);
        assert!(
            harness.shared.live_bucket.lock().is_none(),
            "重置后应清空当前桶缓存"
        );

        harness.client.shutdown();
        let outcome = helper
            .join()
            .expect("helper 线程")
            .expect("helper 正常退出");
        assert_eq!(outcome.reason, ShutdownReason::Requested);
        assert_eq!(outcome.buckets_dropped, 0);
    }

    /// helper 重启后它自己的 seq 会从 0 重新开始；主程序必须改写为单调序号，
    /// 否则前端（按 seq 去重）会把重启后的实时帧全部丢弃，表现为“实时监控不再更新”。
    #[test]
    fn live_seq_stays_monotonic_across_helper_restarts() {
        let shared = Shared::new(60);
        let live = Arc::new(RecordingLive::default());
        shared.set_live_sink(Some(live.clone() as Arc<dyn LiveSink>));
        let client = CaptureClient::with_endpoint(shared, None, unique_endpoint("live-seq"));
        let inner = client.inner.clone();

        // 第一次 helper：seq 0,1
        for seq in [0u64, 1] {
            let frame = HelperMessage::Live(LiveFrame {
                seq,
                ..Default::default()
            })
            .encode()
            .expect("编码 LiveFrame");
            assert!(inner.dispatch(frame));
        }
        // helper 重启：seq 又从 0 开始
        for seq in [0u64, 1, 2] {
            let frame = HelperMessage::Live(LiveFrame {
                seq,
                ..Default::default()
            })
            .encode()
            .expect("编码 LiveFrame");
            assert!(inner.dispatch(frame));
        }

        let seqs: Vec<u64> = live.0.lock().iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs, vec![0, 1, 2, 3, 4], "对前端可见的 seq 必须单调递增");
    }

    /// helper 退出（崩溃/更新/被杀）后，客户端应自动重连到新实例。
    #[test]
    fn client_reconnects_after_helper_restart() {
        let endpoint = unique_endpoint("restart");
        let harness = harness(&endpoint);
        harness.client.start();

        let options = helper_options(&endpoint);
        let helper1 = std::thread::spawn(move || run_helper(&options));
        assert!(
            wait_until(Duration::from_secs(5), || harness.client.connected()),
            "客户端应当连上第一个 helper"
        );

        // 让 helper 正常退出（模拟崩溃/更新），客户端线程应继续重试。
        harness.client.shutdown_helper();
        let _ = helper1.join();
        assert!(
            wait_until(Duration::from_secs(5), || !harness.client.connected()),
            "helper 退出后应标记为未连接"
        );

        // 新实例起来后应自动重连。
        let options2 = helper_options(&endpoint);
        let helper2 = std::thread::spawn(move || run_helper(&options2));
        assert!(
            wait_until(Duration::from_secs(8), || harness.client.connected()),
            "新 helper 启动后客户端应当自动重连"
        );
        assert!(
            wait_until(Duration::from_secs(3), || !harness.live.0.lock().is_empty()),
            "重连后应继续收到实时帧"
        );

        harness.client.shutdown();
        let _ = helper2.join();
    }

    /// 快速输入时 helper 每 20ms 推一帧，客户端读操作几乎不会超时；
    /// 如果只在“读超时”时才发心跳，helper 会在 heartbeat_timeout 后判定失联并退出。
    #[test]
    fn client_heartbeats_even_when_frames_keep_arriving() {
        let endpoint = unique_endpoint("heartbeat");
        let harness = harness(&endpoint);
        harness.client.start();

        // 连续 10 秒的事件脚本（50ms 一个），保证 helper 持续有 LiveFrame 可推。
        let mut steps = Vec::new();
        for i in 0..200u64 {
            steps.push(ScriptedStep {
                delay_ms: 50,
                event: SimEvent::Key {
                    key_id: 10,
                    down: i % 2 == 0,
                },
            });
        }
        let options = HelperOptions {
            pipe_name: Some(endpoint.clone()),
            client_timeout: Duration::from_secs(5),
            hello_timeout: Duration::from_secs(2),
            // 比客户端心跳间隔（2s）长、但比测试时长（5s）短：
            // 旧实现会在这里断开，新实现应保持连接。
            heartbeat_timeout: Duration::from_secs(3),
            write_timeout: Duration::from_secs(2),
            bucket_seconds: 60,
            capture: CaptureMode::Simulated(steps),
        };
        let helper = std::thread::spawn(move || run_helper(&options));

        assert!(
            wait_until(Duration::from_secs(5), || harness.client.connected()),
            "客户端应当连上 helper"
        );
        std::thread::sleep(Duration::from_secs(5));
        assert!(
            harness.client.connected(),
            "持续收到帧时也必须按时发心跳，否则 helper 3s 心跳超时会断开"
        );

        harness.client.shutdown();
        let _ = helper.join();
    }

    #[test]
    fn duplicated_buckets_are_dropped() {
        let mut seen = SeenBuckets::new();
        assert!(seen.insert(100, Device::Kb, 1));
        assert!(
            !seen.insert(100, Device::Kb, 1),
            "同一 (ts, device, session_id) 只写一次"
        );
        assert!(
            seen.insert(100, Device::Kb, 2),
            "同分钟但 session_id 递增的不完整桶必须放行给 writer 合并"
        );
        assert!(seen.insert(100, Device::Mouse, 1), "不同设备可以同 ts");
        assert!(seen.insert(160, Device::Kb, 1), "下一分钟是新桶");
        seen.clear();
        assert!(seen.insert(100, Device::Kb, 1), "新连接后重新计数");
    }

    #[test]
    fn expected_helper_path_check_is_case_insensitive_and_strict() {
        let expected = Path::new(r"C:\Program Files\HandPulse\handpulse-capture-helper.exe");
        assert!(is_expected_helper(
            Path::new(r"c:\program files\handpulse\HANDPULSE-CAPTURE-HELPER.EXE"),
            expected
        ));
        assert!(is_expected_helper(
            Path::new(r"\\?\C:/Program Files/HandPulse/handpulse-capture-helper.exe"),
            expected
        ));
        assert!(!is_expected_helper(
            Path::new(r"C:\Users\Evil\handpulse-capture-helper.exe"),
            expected
        ));
    }

    #[test]
    fn stale_live_sink_failure_does_not_wipe_new_subscriber() {
        struct FailingSink {
            shared: Arc<Shared>,
            replacement: Arc<dyn LiveSink>,
        }
        impl LiveSink for FailingSink {
            fn send(&self, _frame: LiveFrame) -> bool {
                // 模拟旧订阅失败的同时，主程序注册了新订阅者。
                self.shared.set_live_sink(Some(self.replacement.clone()));
                false
            }
        }

        let shared = Shared::new(60);
        let fresh = Arc::new(RecordingLive::default()) as Arc<dyn LiveSink>;
        let failing = Arc::new(FailingSink {
            shared: shared.clone(),
            replacement: fresh.clone(),
        }) as Arc<dyn LiveSink>;
        shared.set_live_sink(Some(failing));

        let client = CaptureClient::with_endpoint(shared.clone(), None, unique_endpoint("sink-eq"));
        let frame = HelperMessage::Live(LiveFrame::default()).encode().unwrap();
        assert!(client.inner.dispatch(frame));

        let current = shared.live.lock().as_ref().cloned();
        assert!(
            current.is_some_and(|c| Arc::ptr_eq(&c, &fresh)),
            "旧 sink 发送失败不能把刚注册的新订阅者清空"
        );
    }

    /// 重连线程必须把「连接失败」事件交给启动策略，否则 UI 不会进入「启动中」，
    /// helper 也不会被自动拉起（0.9.29 启动中状态依赖这个事件）。
    #[test]
    fn launch_hook_receives_connect_failure() {
        let shared = Shared::new(60);
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let client = CaptureClient::with_endpoint_and_hook(
            shared,
            None,
            unique_endpoint("hook-events"),
            Some(Arc::new(move |event| sink.lock().push(event))),
        );
        client.start();
        assert!(
            wait_until(Duration::from_secs(5), || events
                .lock()
                .contains(&crate::capture_mode::LaunchEvent::ConnectFailed)),
            "连接失败时应当通知启动策略"
        );
        client.shutdown();
    }

    /// 轨迹块必须转发给 trace sink（落库由 Writer 完成），而不是被当成未知消息丢弃。
    #[test]
    fn trace_messages_are_forwarded_to_sink() {
        use handpulse_capture_core::{TraceChunk, TracePoint};

        struct Collect(Arc<Mutex<Vec<TraceChunk>>>);
        impl TraceSink for Collect {
            fn send(&self, chunk: TraceChunk) -> bool {
                self.0.lock().push(chunk);
                true
            }
        }

        let shared = Shared::new(60);
        let got = Arc::new(Mutex::new(Vec::new()));
        let client = CaptureClient::with_endpoint_hook_trace(
            shared,
            None,
            unique_endpoint("trace-sink"),
            None,
            Some(Arc::new(Collect(got.clone()))),
        );
        let chunk = TraceChunk {
            start_ts: 1_700_000_000_000,
            points: vec![
                TracePoint {
                    ts: 1_700_000_000_000,
                    x: 10,
                    y: 20,
                },
                TracePoint {
                    ts: 1_700_000_000_016,
                    x: 14,
                    y: 18,
                },
            ],
        };
        let frame = HelperMessage::Trace(chunk.clone()).encode().unwrap();
        client.set_trace_enabled_state(true);
        assert!(client.inner.dispatch(frame), "Trace 帧应被正常处理");
        let got = got.lock();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].points.len(), 2);
        assert_eq!(got[0].start_ts, chunk.start_ts);
    }

    /// 禁用期间的迟到 Trace 必须丢弃（清库屏障/关闭开关后不能重新落库）。
    #[test]
    fn trace_messages_are_dropped_while_disabled() {
        use handpulse_capture_core::{TraceChunk, TracePoint};

        struct Collect(Arc<Mutex<Vec<TraceChunk>>>);
        impl TraceSink for Collect {
            fn send(&self, chunk: TraceChunk) -> bool {
                self.0.lock().push(chunk);
                true
            }
        }
        let shared = Shared::new(60);
        let got = Arc::new(Mutex::new(Vec::new()));
        let client = CaptureClient::with_endpoint_hook_trace(
            shared,
            None,
            unique_endpoint("trace-drop-disabled"),
            None,
            Some(Arc::new(Collect(got.clone()))),
        );
        let frame = HelperMessage::Trace(TraceChunk {
            start_ts: 1000,
            points: vec![TracePoint {
                ts: 1000,
                x: 1,
                y: 2,
            }],
        })
        .encode()
        .unwrap();
        assert!(client.inner.dispatch(frame));
        assert!(got.lock().is_empty(), "默认关闭时必须丢弃 Trace");
    }

    #[test]
    fn app_discovery_messages_are_forwarded_to_registry_sink() {
        use handpulse_capture_core::AppMeta;

        struct CollectApps(Arc<Mutex<Vec<AppMeta>>>);
        impl AppMetaSink for CollectApps {
            fn send(&self, apps: Vec<AppMeta>) -> bool {
                self.0.lock().extend(apps);
                true
            }
        }

        let shared = Shared::new(60);
        let got = Arc::new(Mutex::new(Vec::new()));
        let client =
            CaptureClient::with_endpoint(shared, None, unique_endpoint("appsdiscovered-sink"));
        client.set_app_sink(Some(Arc::new(CollectApps(got.clone()))));
        let meta = AppMeta {
            app_id: 4,
            exe_name: "code.exe".into(),
            exe_path: r"C:\Apps\Code.exe".into(),
        };
        let frame = HelperMessage::AppsDiscovered(vec![meta.clone()])
            .encode()
            .unwrap();
        assert!(
            client.inner.dispatch(frame),
            "AppsDiscovered 帧应被正常处理"
        );
        let got = got.lock();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], meta);
    }

    /// 收到闭桶消息时必须立即清空 live_bucket 对应设备的同时间戳缓存，避免落库瞬间双重计数。
    #[test]
    fn bucket_delivery_clears_matching_live_bucket_device() {
        use handpulse_capture_core::{CurrentBucket, KbPayload, MousePayload, encode};

        let shared = Shared::new(60);
        let mut kb = KbPayload::default();
        kb.k.insert(0, 15);
        let mut mouse = MousePayload::default();
        mouse.cl[0] = 7;
        *shared.live_bucket.lock() = Some(CurrentBucket {
            ts: 1_700_000_040,
            granularity: 60,
            kb: kb.clone(),
            mouse: mouse.clone(),
        });

        let client =
            CaptureClient::with_endpoint(shared.clone(), None, unique_endpoint("clear-live"));
        let kb_bucket = PersistBucket::new(1_700_000_040, 60, Device::Kb, 15, encode(&kb).unwrap());
        let frame = HelperMessage::Bucket(kb_bucket).encode().unwrap();
        assert!(client.inner.dispatch(frame));

        let cur = shared
            .live_bucket
            .lock()
            .clone()
            .expect("live_bucket 应仍存在");
        assert_eq!(cur.kb.keys(), 0, "同时间戳键盘未关桶缓存应已清零");
        assert_eq!(cur.mouse.clicks(), 7, "未闭桶的鼠标设备缓存不应被误清");
        client.shutdown();
    }
}
