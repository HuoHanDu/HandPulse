//! 采集层 facade：采集实现已抽到 `handpulse-capture-core`（Phase 1 只搬迁，行为不变）。
//!
//! 这里只保留主程序侧的东西：
//! - `CaptureHandle`：数据库 / writer 线程 / 采集线程的生命周期；
//! - `WriterBucketSink` / `ChannelLiveSink`：采集核心两个出口的实现。
//!
//! Phase 3：`CaptureHandle` 支持两种采集源（`HANDPULSE_CAPTURE_MODE`）：
//! - `local`（默认）：本进程采集，行为与 0.9.25 完全一致；
//! - `helper`：通过 `CaptureClient` 连接独立的采集组件，数据桶仍交给同一个 Writer。
//!
//! 两种模式对上层命令暴露同一个接口，便于 A/B 对比数据一致性。Phase 4 会删除 local 路径。
//!
//! 线程原则（与拆分前一致）：
//! - Raw Input 线程只解析原始事件，不碰磁盘 / UI；
//! - Aggregator 单线程持有全部可变计数，桶关闭时交给 Writer；
//! - Channel 发送失败时清空订阅，采集线程继续跑；
//! - 暂停时丢弃事件并清空 pressed，恢复后不会出现“卡住的键”。

pub use handpulse_capture_core::CaptureStats;
pub use handpulse_capture_core::LiveFrame;
pub use handpulse_capture_core::SessionKey;
pub use handpulse_capture_core::SessionSummary;
pub use handpulse_capture_core::Shared;
#[cfg(windows)]
pub use handpulse_capture_core::foreground;
#[cfg(windows)]
pub use handpulse_capture_core::gamepad;
#[cfg(windows)]
pub use handpulse_capture_core::keyboard_hook;
#[cfg(windows)]
pub use handpulse_capture_core::mouse_hook;
#[cfg(windows)]
pub use handpulse_capture_core::windows_raw;
pub use handpulse_capture_core::{BucketSink, LiveSink, PersistBucket};

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, bounded};
use parking_lot::Mutex;
use tauri::ipc::Channel;

use crate::capture_client::CaptureClient;
use crate::storage::Db;
use crate::storage::writer::{WriteMsg, spawn as spawn_writer};

/// 采集来源；Phase 3 用环境变量切换，默认本地（不改变现有行为）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureSource {
    Local,
    Helper,
}

impl CaptureSource {
    pub fn from_env() -> Self {
        match std::env::var("HANDPULSE_CAPTURE_MODE").as_deref() {
            Ok("helper") => Self::Helper,
            _ => Self::Local,
        }
    }

    pub fn is_helper(self) -> bool {
        matches!(self, Self::Helper)
    }
}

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
    writer_tx: Mutex<Option<Sender<WriteMsg>>>,
    writer_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// helper 模式下的客户端；local 模式为 None。
    client: Mutex<Option<CaptureClient>>,
}

impl CaptureHandle {
    pub fn new(db: Option<Arc<Db>>, init_error: Option<String>) -> Self {
        let bucket_seconds = db
            .as_ref()
            .and_then(|d| d.get_settings().ok())
            .map(|s| s.bucket_seconds)
            .unwrap_or(60);
        let handle = Self {
            shared: Shared::new(bucket_seconds),
            db,
            init_error,
            writer_tx: Mutex::new(None),
            writer_handle: Mutex::new(None),
            client: Mutex::new(None),
        };
        if let Some(err) = &handle.init_error {
            *handle.shared.storage_error.lock() = Some(err.clone());
        }
        handle
    }

    pub fn start(&self) {
        let writer_tx = if let Some(db) = &self.db {
            let (tx, handle) =
                spawn_writer(db.path().to_path_buf(), self.shared.storage_error.clone());
            *self.writer_tx.lock() = Some(tx.clone());
            *self.writer_handle.lock() = Some(handle);
            Some(tx)
        } else {
            None
        };

        if CaptureSource::from_env().is_helper() {
            let bucket_sink: Option<Arc<dyn BucketSink>> =
                writer_tx.map(|tx| Arc::new(WriterBucketSink { tx }) as Arc<dyn BucketSink>);
            match CaptureClient::new(self.shared.clone(), bucket_sink) {
                Ok(client) => {
                    client.start();
                    *self.client.lock() = Some(client);
                    eprintln!("[handpulse] 采集模式：helper（等待采集组件连接）");
                }
                Err(err) => {
                    eprintln!("[handpulse] 采集组件客户端初始化失败: {err}");
                    *self.shared.error.lock() = Some(format!("采集组件客户端初始化失败：{err}"));
                    self.shared.snapshot.lock().stats.running = false;
                    self.shared.snapshot.lock().stats.error = Some(err);
                }
            }
            return;
        }

        let sink: Option<Arc<dyn BucketSink>> =
            writer_tx.map(|tx| Arc::new(WriterBucketSink { tx }) as Arc<dyn BucketSink>);
        eprintln!("[handpulse] 采集模式：local");
        handpulse_capture_core::start(self.shared.clone(), sink);
    }

    /// 当前是否 helper 采集模式（Phase 3 的 A/B 开关）。
    pub fn is_helper_mode(&self) -> bool {
        self.client.lock().is_some()
    }

    /// helper 是否以管理员权限运行；local 模式返回 None。
    pub fn helper_elevated(&self) -> Option<bool> {
        self.client
            .lock()
            .as_ref()
            .and_then(|client| client.helper_elevated())
    }

    pub fn set_paused(&self, paused: bool) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            client.set_paused(paused)?;
            // 本地原子量只用于 local 模式；这里同步是为了 UI 立刻看到开关状态。
            self.shared.paused.store(paused, Ordering::Relaxed);
            return Ok(());
        }
        self.shared.paused.store(paused, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_foreground_enabled(&self, enabled: bool) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.set_foreground_enabled(enabled);
        }
        #[cfg(windows)]
        foreground::set_enabled(enabled);
        Ok(())
    }

    pub fn reset_session(&self) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.reset_session();
        }
        self.shared.reset_request.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub fn reset_gamepad_counts(&self) -> Result<(), String> {
        if let Some(client) = self.client.lock().as_ref() {
            return client.reset_gamepad_counts();
        }
        #[cfg(windows)]
        gamepad::reset_counts();
        Ok(())
    }

    pub fn gamepad_state(&self) -> handpulse_capture_core::GamepadState {
        if let Some(client) = self.client.lock().as_ref() {
            return client.gamepad_state();
        }
        #[cfg(windows)]
        {
            gamepad::poll()
        }
        #[cfg(not(windows))]
        {
            handpulse_capture_core::GamepadState::default()
        }
    }

    /// 桶粒度变更：更新本地缓存，并同步给 helper。
    pub fn set_bucket_seconds(&self, seconds: u32) -> Result<(), String> {
        self.shared.bucket_seconds.store(seconds, Ordering::Relaxed);
        if let Some(client) = self.client.lock().as_ref() {
            return client.set_bucket_seconds(seconds);
        }
        Ok(())
    }

    /// 退出前：让 aggregator 关闭当前桶，再让 writer drain 并退出。
    pub fn shutdown(&self) {
        if let Some(client) = self.client.lock().take() {
            client.shutdown();
        }
        self.shared.shutdown_request.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            if self.shared.shutdown_ack.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let tx = self.writer_tx.lock().take();
        if let Some(tx) = tx {
            let (ack_tx, ack_rx) = bounded(1);
            if tx.send(WriteMsg::Shutdown(ack_tx)).is_ok() {
                let _ = ack_rx.recv_timeout(Duration::from_secs(1));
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

    pub fn request_purge(&self) {
        if let Some(tx) = self.writer_tx.lock().clone() {
            let _ = tx.try_send(WriteMsg::Purge);
        }
    }
}

impl Default for CaptureHandle {
    fn default() -> Self {
        Self::new(None, Some("数据库未初始化".into()))
    }
}
