//! 采集层 facade：采集实现已抽到 `handpulse-capture-core`（Phase 1 只搬迁，行为不变）。
//!
//! 这里只保留主程序侧的东西：
//! - `CaptureHandle`：数据库 / writer 线程 / 采集线程 / 采集权限模式的生命周期；
//! - `WriterBucketSink` / `ChannelLiveSink`：采集核心两个出口的实现。
//!
//! 主程序只使用 helper 采集源（release / debug 一致）：主程序 asInvoker，
//! 不启动任何本地采集线程；`HANDPULSE_CAPTURE_MODE` 与 local 采集路径已在 Phase 6 删除。
//!
//! 0.9.29 起新增采集权限模式（`docs/12-capture-privilege-modes.md`）：
//! - `capture-prefs.json` 决定 `full`（管理员 helper）/ `standard`（普通 helper）；
//! - 启动/恢复动作由 `capture_mode::LaunchPolicy` 在客户端重连线程里执行；
//! - 本模块只保存偏好与状态，IPC 命令拿到即可返回，不阻塞等待 UAC。
//!
//! 线程原则（与拆分前一致）：
//! - Raw Input 线程只解析原始事件，不碰磁盘 / UI；
//! - Aggregator 单线程持有全部可变计数，桶关闭时交给 Writer；
//! - Channel 发送失败时清空订阅，采集线程继续跑；
//! - 暂停时丢弃事件并清空 pressed，恢复后不会出现“卡住的键”。

use handpulse_capture_core::AppMeta;
pub use handpulse_capture_core::CaptureStats;
pub use handpulse_capture_core::LiveFrame;
pub use handpulse_capture_core::SessionKey;
pub use handpulse_capture_core::SessionSummary;
pub use handpulse_capture_core::Shared;
#[cfg(windows)]
pub use handpulse_capture_core::windows_raw;
pub use handpulse_capture_core::{BucketSink, LiveSink, PersistBucket, TraceChunk, TraceSink};

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;
use tauri::ipc::Channel;

use crate::capture_client::{AppMetaSink, CaptureClient};
use crate::capture_mode::LaunchPolicy;
use crate::capture_prefs::{CaptureMode, CapturePrefs, CapturePrefsState, PrefsLoad};
use crate::storage::Db;
use crate::storage::writer::{WriteMsg, spawn as spawn_writer};

/// 主程序侧桶出口：内部仍然是 `WriteMsg::Bucket`，与拆分前一致。
struct WriterBucketSink {
    tx: Sender<WriteMsg>,
}

impl BucketSink for WriterBucketSink {
    fn send(&self, bucket: PersistBucket) -> bool {
        self.tx.try_send(WriteMsg::Bucket(Box::new(bucket))).is_ok()
    }
}

/// Tauri Channel 出口：`LiveFrame` → 前端订阅者。
pub struct ChannelLiveSink(Channel<LiveFrame>);

impl LiveSink for ChannelLiveSink {
    fn send(&self, frame: LiveFrame) -> bool {
        self.0.send(frame).is_ok()
    }
}

/// 轨迹块出口：交给现有 Writer 线程落库（与数据桶同一条通道，避免额外线程）。
struct WriterTraceSink {
    tx: Sender<WriteMsg>,
}

impl TraceSink for WriterTraceSink {
    fn send(&self, chunk: TraceChunk) -> bool {
        self.tx.try_send(WriteMsg::Trace(chunk)).is_ok()
    }
}

/// 前台应用元信息出口：交给 Writer 串行更新 `app_registry`。
struct WriterAppMetaSink {
    tx: Sender<WriteMsg>,
}

impl AppMetaSink for WriterAppMetaSink {
    fn send(&self, apps: Vec<AppMeta>) -> bool {
        self.tx.try_send(WriteMsg::AppsDiscovered(apps)).is_ok()
    }
}

/// 设置实时帧订阅（`subscribe_live`）。只影响主程序转发，不影响采集。
pub fn subscribe_live_sink(shared: &Shared, channel: Channel<LiveFrame>) {
    shared.set_live_sink(Some(Arc::new(ChannelLiveSink(channel))));
}

/// 取消实时帧订阅（`unsubscribe_live`）。
pub fn unsubscribe_live_sink(shared: &Shared) {
    shared.set_live_sink(None);
}

/// `app.manage(CaptureHandle::new(...))` 后由 setup 启动采集线程。
pub struct CaptureHandle {
    pub shared: Arc<Shared>,
    pub db: Option<Arc<Db>>,
    pub init_error: Option<String>,
    /// 与 `hp-writer` 共享的未落盘轨迹点缓冲；`get_trajectory` 实时合并，避免 5 秒批处理延迟。
    pub pending_trace: Arc<Mutex<crate::storage::PendingTrace>>,
    writer_tx: Mutex<Option<Sender<WriteMsg>>>,
    writer_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// helper 模式下的客户端；初始化失败时为 None。
    client: Mutex<Option<Arc<CaptureClient>>>,
    /// `%APPDATA%\com.handpulse.desktop`（capture-prefs.json 所在目录）。
    data_dir: Option<PathBuf>,
    /// capture-prefs.json 的读取结果。
    prefs: Arc<Mutex<CapturePrefsState>>,
    /// 本次进程解析后的模式（含「稍后决定」= standard，不落盘）。
    session_mode: Arc<Mutex<Option<CaptureMode>>>,
    /// 启动/恢复策略，与 CaptureClient 共享。
    policy: Mutex<Option<Arc<LaunchPolicy>>>,
    /// `shutdown()` 幂等守卫：避免 `quit_app` + `ExitRequested` 二次执行。
    shutting_down: AtomicBool,
}

impl CaptureHandle {
    pub fn new(db: Option<Arc<Db>>, init_error: Option<String>, data_dir: Option<PathBuf>) -> Self {
        let bucket_seconds = db
            .as_ref()
            .and_then(|d| d.get_settings().ok())
            .map(|s| s.bucket_seconds)
            .unwrap_or(60);
        let prefs = match data_dir.as_deref() {
            Some(dir) => CapturePrefsState::load_from_dir(dir),
            None => CapturePrefsState::from_load(PrefsLoad::Missing),
        };
        // 0.9.32：helper 改成 Per-Monitor V2 后轨迹坐标从逻辑像素改为物理像素。
        // 旧实验轨迹坐标系不一致（画出来会偏），首次升级清空一次并留下标记。
        if let Some(db) = &db
            && let Err(err) = crate::storage::trace::migrate_legacy_space(db)
        {
            eprintln!("[handpulse] 轨迹坐标空间迁移失败: {err:#}");
        }
        let handle = Self {
            shared: Shared::new(bucket_seconds),
            db,
            init_error,
            pending_trace: Arc::new(Mutex::new(crate::storage::PendingTrace::new())),
            writer_tx: Mutex::new(None),
            writer_handle: Mutex::new(None),
            client: Mutex::new(None),
            data_dir,
            prefs: Arc::new(Mutex::new(prefs)),
            session_mode: Arc::new(Mutex::new(None)),
            policy: Mutex::new(None),
            shutting_down: AtomicBool::new(false),
        };
        if let Some(err) = &handle.init_error {
            *handle.shared.storage_error.lock() = Some(err.clone());
        }
        handle
    }

    pub fn start(&self) {
        let writer_tx = if let Some(db) = &self.db {
            let (tx, handle) = spawn_writer(
                db.path().to_path_buf(),
                self.shared.storage_error.clone(),
                db.data_version_handle(),
                self.pending_trace.clone(),
            );
            *self.writer_tx.lock() = Some(tx.clone());
            *self.writer_handle.lock() = Some(handle);
            Some(tx)
        } else {
            None
        };

        let bucket_sink: Option<Arc<dyn BucketSink>> =
            writer_tx.map(|tx| Arc::new(WriterBucketSink { tx }) as Arc<dyn BucketSink>);
        let app_sink: Option<Arc<dyn AppMetaSink>> = self
            .writer_tx
            .lock()
            .as_ref()
            .map(|tx| Arc::new(WriterAppMetaSink { tx: tx.clone() }) as Arc<dyn AppMetaSink>);
        // 轨迹出口复用 Writer 通道；未开启轨迹时 helper 不会发 Trace 帧。
        let trace_sink: Option<Arc<dyn TraceSink>> = self
            .writer_tx
            .lock()
            .clone()
            .map(|tx| Arc::new(WriterTraceSink { tx }) as Arc<dyn TraceSink>);
        let trace_enabled = self
            .db
            .as_ref()
            .is_some_and(|db| crate::storage::trace::is_enabled(db));

        let mode = self.resolved_mode();
        let helper = std::env::current_exe()
            .ok()
            .and_then(|exe| crate::autostart::helper_exe(&exe).ok());
        let policy = Arc::new(LaunchPolicy::new(helper, mode));
        let prefs = self.prefs_state();
        // 只有「用户手动启动 + 已明确选择」才允许启动期自动请求一次 UAC：
        // 登录自启（--autostart）和首次选择（尚未选择）都保持普通采集，不提权。
        let autostart_launch = std::env::args().any(|arg| arg == "--autostart");
        let allow_boot_uac = !autostart_launch && !prefs.needs_consent && !prefs.corrupt;
        policy.set_allow_uac(allow_boot_uac);
        // 应用启动即进入「正在启动」窗口：先显示「启动中」，超过阈值仍未连上才显示「未连接」。
        policy.mark_starting();
        // 用户在 UAC 弹窗里点“否”：按文档写回 standard，避免下次启动继续把他当 full 用户
        // 反复询问/提权（配置损坏或取消授权都只能让程序更少提权）。
        {
            let policy_cb = policy.clone();
            let prefs_slot = self.prefs.clone();
            let session_slot = self.session_mode.clone();
            let dir = self.data_dir.clone();
            policy.set_on_uac_cancelled(Arc::new(move || {
                if policy_cb.mode() != CaptureMode::Full {
                    return;
                }
                *session_slot.lock() = Some(CaptureMode::Standard);
                policy_cb.set_mode(CaptureMode::Standard);
                policy_cb.set_allow_uac(false);
                policy_cb.reset_throttle();
                let Some(dir) = dir.as_deref() else {
                    return;
                };
                match crate::capture_prefs::write_prefs(
                    dir,
                    &CapturePrefs::new(CaptureMode::Standard),
                ) {
                    Ok(()) => *prefs_slot.lock() = CapturePrefsState::load_from_dir(dir),
                    Err(err) => {
                        crate::diag::log(format!("uac cancelled: 写回 standard 失败：{err}"))
                    }
                }
            }));
        }
        *self.policy.lock() = Some(policy.clone());

        let hook: crate::capture_client::LaunchHook = {
            let policy = policy.clone();
            Arc::new(move |event| policy.on_event(event))
        };

        match CaptureClient::new_with_trace(
            self.shared.clone(),
            bucket_sink,
            Some(hook),
            trace_sink,
        ) {
            Ok(client) => {
                let client = Arc::new(client);
                client.set_app_sink(app_sink);
                // 轨迹开关在握手时同步给 helper；先记录本地期望状态。
                client.set_trace_enabled_state(trace_enabled);
                client.start();
                *self.client.lock() = Some(client);
                let task = crate::autostart::capture_task_exists().unwrap_or(false);
                crate::diag::log(format!(
                    "capture start mode={mode:?} task_registered={task} boot_uac={allow_boot_uac} trace={trace_enabled}"
                ));
            }
            Err(err) => {
                eprintln!("[handpulse] 采集组件客户端初始化失败: {err}");
                *self.shared.error.lock() = Some(format!("采集组件客户端初始化失败：{err}"));
                self.shared.snapshot.lock().stats.running = false;
                self.shared.snapshot.lock().stats.error = Some(err);
            }
        }
    }

    /// 配置目录（capture-prefs.json 所在目录）。
    pub fn data_dir(&self) -> Option<&std::path::Path> {
        self.data_dir.as_deref()
    }

    pub fn prefs_state(&self) -> CapturePrefsState {
        self.prefs.lock().clone()
    }

    /// 重新读取 capture-prefs.json（写入后调用）。
    pub fn reload_prefs(&self) {
        let state = match self.data_dir.as_deref() {
            Some(dir) => CapturePrefsState::load_from_dir(dir),
            None => CapturePrefsState::from_load(PrefsLoad::Missing),
        };
        *self.prefs.lock() = state;
    }

    pub fn session_mode(&self) -> Option<CaptureMode> {
        *self.session_mode.lock()
    }

    pub fn set_session_mode(&self, mode: Option<CaptureMode>) {
        *self.session_mode.lock() = mode;
    }

    /// 本次进程生效的模式：会话选择优先，否则用已保存的偏好（无配置/损坏 → standard）。
    pub fn resolved_mode(&self) -> CaptureMode {
        if let Some(mode) = *self.session_mode.lock() {
            mode
        } else {
            self.prefs.lock().effective_mode()
        }
    }

    pub fn launch_policy(&self) -> Option<Arc<LaunchPolicy>> {
        self.policy.lock().clone()
    }

    /// 是否处于「已发起启动、尚未连上」。
    pub fn starting(&self) -> bool {
        self.launch_policy()
            .is_some_and(|policy| policy.starting(self.connected()))
    }

    /// 启动策略最近一次失败原因（UAC 取消 / 任务不可用等）。
    pub fn launch_error(&self) -> Option<String> {
        self.launch_policy().and_then(|policy| policy.error())
    }

    /// helper 是否以管理员权限运行。
    pub fn helper_elevated(&self) -> Option<bool> {
        self.client
            .lock()
            .as_ref()
            .and_then(|client| client.helper_elevated())
    }

    /// 采集组件当前是否已连接。
    pub fn connected(&self) -> bool {
        self.client
            .lock()
            .as_ref()
            .is_some_and(|client| client.connected())
    }

    /// 让当前 helper 优雅退出，并等它释放管道/单实例互斥量。
    ///
    /// 模式切换时使用：必须先确认旧 helper 退出，否则新 helper 会因为
    /// 单实例互斥量/管道被占用而立刻退出，出现“切了模式却没采集”。
    pub fn stop_helper(&self) {
        let client = self.client.lock().clone();
        let Some(client) = client else {
            return;
        };
        client.shutdown_helper();
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.connected() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // 管道断开到进程真正退出还有一点时间；给单实例互斥量留出释放窗口。
        std::thread::sleep(Duration::from_millis(300));
    }

    /// 恢复被 `prepare_update` 挂起的自动重连。
    pub fn resume_reconnect(&self) {
        if let Some(client) = self.client.lock().as_ref() {
            client.resume_reconnect();
        }
    }

    /// 启动/修复采集组件：按当前模式唤醒（用户主动操作，允许一次 UAC）。
    pub fn ensure_capture(&self) -> Result<(), String> {
        crate::capture_mode::ensure_capture(self)
    }

    /// 把鼠标轨迹开关同步给采集组件（设置页切换时调用；未连接时等下次握手）。
    pub fn sync_trace_enabled(&self, enabled: bool) -> Result<(), String> {
        if let Some(client) = self.client.lock().clone() {
            return client.set_trace_enabled(enabled);
        }
        Ok(())
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        // 本地原子量与客户端期望状态始终先更新，即使当前断开也能在下次握手同步给 helper。
        self.shared.paused.store(paused, Ordering::Relaxed);
        if let Some(client) = self.client.lock().as_ref() {
            return client.set_paused(paused);
        }
        Err("采集组件未连接".into())
    }

    pub fn set_foreground_enabled(&self, enabled: bool) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.set_foreground_enabled(enabled);
        }
        let _ = enabled;
        Err("采集组件未连接".into())
    }

    pub fn reset_session(&self) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.reset_session();
        }
        Err("采集组件未连接".into())
    }

    pub fn reset_gamepad_counts(&self) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.reset_gamepad_counts();
        }
        Err("采集组件未连接".into())
    }

    pub fn gamepad_state(&self) -> handpulse_capture_core::GamepadState {
        if let Some(client) = self.client.lock().as_ref() {
            return client.gamepad_state();
        }
        handpulse_capture_core::GamepadState::default()
    }

    /// 桶粒度变更：更新本地缓存，并同步给 helper。
    pub fn set_bucket_seconds(&self, seconds: u32) -> Result<(), String> {
        self.shared.bucket_seconds.store(seconds, Ordering::Relaxed);
        if let Some(client) = self.client.lock().as_ref() {
            return client.set_bucket_seconds(seconds);
        }
        Ok(())
    }

    /// 更新安装前调用：先暂停自动重连再让采集组件退出，避免重连把 helper 拉回来锁住 exe。
    pub fn prepare_update(&self) {
        if let Some(client) = self.client.lock().as_ref() {
            client.suspend_reconnect_and_shutdown();
        }
    }

    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Some(client) = self.client.lock().take() {
            client.shutdown();
        }
        self.shared.shutdown_request.store(true, Ordering::Relaxed);
        let tx = self.writer_tx.lock().take();
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = bounded(1);
            if tx.send(WriteMsg::Shutdown(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(2));
            }
        }
        if let Some(handle) = self.writer_handle.lock().take() {
            let _ = handle.join();
        }
    }

    pub fn clear_storage(&self) -> Result<(), String> {
        let tx = self
            .writer_tx
            .lock()
            .clone()
            .ok_or_else(|| "数据库不可用".to_string())?;
        let (ack_tx, ack_rx) = bounded(1);
        tx.send(WriteMsg::Clear(ack_tx))
            .map_err(|e| format!("清空任务发送失败：{e}"))?;
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("清空数据库超时：{e}"))?
    }

    pub fn clear_trajectory(&self) -> Result<(), String> {
        let tx = self
            .writer_tx
            .lock()
            .clone()
            .ok_or_else(|| "数据库不可用".to_string())?;
        let (ack_tx, ack_rx) = bounded(1);
        tx.send(WriteMsg::ClearTrace(ack_tx))
            .map_err(|e| format!("清空轨迹任务发送失败：{e}"))?;
        ack_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| format!("清空轨迹超时：{e}"))?
    }

    pub fn request_purge(&self) {
        if let Some(tx) = self.writer_tx.lock().clone() {
            let _ = tx.try_send(WriteMsg::Purge);
        }
    }
}

impl Default for CaptureHandle {
    fn default() -> Self {
        Self::new(None, Some("数据库未初始化".into()), None)
    }
}
