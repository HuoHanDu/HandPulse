//! 采集线程与命令侧共享的控制面 / 只读快照。
//!
//! 线程原则：
//! - Raw Input 线程只解析原始事件，不碰磁盘 / UI；
//! - Aggregator 单线程持有全部可变计数，桶关闭时交给 `BucketSink`；
//! - 实时帧出口失败时只清空订阅，采集线程继续跑；
//! - 暂停时丢弃事件并清空 pressed，恢复后不会出现“卡住的键”。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::time::Instant;

use parking_lot::Mutex;

use crate::payload::CurrentBucket;
use crate::sink::LiveSink;
use crate::snapshot::Snapshot;

/// 采集线程与命令共享的控制面。
pub struct Shared {
    pub paused: AtomicBool,
    pub reset_request: AtomicBool,
    pub reset_ack: AtomicBool,
    pub dropped: AtomicU64,
    pub error: Mutex<Option<String>>,
    pub storage_error: Arc<Mutex<Option<String>>>,
    pub snapshot: Mutex<Snapshot>,
    /// 实时帧订阅；由主程序（Phase 1）或 CaptureClient（Phase 2+）设置。
    pub live: Mutex<Option<Arc<dyn LiveSink>>>,
    pub live_bucket: Mutex<Option<CurrentBucket>>,
    pub bucket_seconds: AtomicU32,
    pub shutdown_request: AtomicBool,
    pub shutdown_ack: AtomicBool,
    pub started: Instant,
}

impl Shared {
    pub fn new(bucket_seconds: u32) -> Arc<Self> {
        Arc::new(Self {
            paused: AtomicBool::new(false),
            reset_request: AtomicBool::new(false),
            reset_ack: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            error: Mutex::new(None),
            storage_error: Arc::new(Mutex::new(None)),
            snapshot: Mutex::new(Snapshot::default()),
            live: Mutex::new(None),
            live_bucket: Mutex::new(None),
            bucket_seconds: AtomicU32::new(bucket_seconds),
            shutdown_request: AtomicBool::new(false),
            shutdown_ack: AtomicBool::new(false),
            started: Instant::now(),
        })
    }

    /// 设置实时帧订阅。传 None 取消订阅（订阅只影响转发，不影响采集）。
    pub fn set_live_sink(&self, sink: Option<Arc<dyn LiveSink>>) {
        *self.live.lock() = sink;
    }
}
