//! 采集层 facade：采集实现已抽到 `handpulse-capture-core`（Phase 1 只搬迁，行为不变）。
//!
//! 这里只保留主程序侧的东西：
//! - `CaptureHandle`：数据库 / writer 线程 / 采集线程的生命周期；
//! - `WriterBucketSink` / `ChannelLiveSink`：采集核心两个出口的实现。
//!
//! Phase 2 起 `CaptureHandle` 会被 `CaptureClient` 取代，`BucketSink` 换成管道实现。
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
        };
        if let Some(err) = &handle.init_error {
            *handle.shared.storage_error.lock() = Some(err.clone());
        }
        handle
    }

    pub fn start(&self) {
        let sink: Option<Arc<dyn BucketSink>> = if let Some(db) = &self.db {
            let (tx, handle) =
                spawn_writer(db.path().to_path_buf(), self.shared.storage_error.clone());
            *self.writer_tx.lock() = Some(tx.clone());
            *self.writer_handle.lock() = Some(handle);
            Some(Arc::new(WriterBucketSink { tx }))
        } else {
            None
        };
        handpulse_capture_core::start(self.shared.clone(), sink);
    }

    /// 退出前：让 aggregator 关闭当前桶，再让 writer drain 并退出。
    pub fn shutdown(&self) {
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
