//! 采集线程与命令侧共享的控制面 / 只读快照。
//!
//! 线程原则：
//! - Raw Input 线程只解析原始事件，不碰磁盘 / UI；
//! - Aggregator 单线程持有全部可变计数，桶关闭时交给 `BucketSink`；
//! - 实时帧出口失败时只清空订阅，采集线程继续跑；
//! - 暂停时丢弃事件并清空 pressed，恢复后不会出现“卡住的键”。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use parking_lot::Mutex;

use crate::payload::CurrentBucket;
use crate::sink::LiveSink;
use crate::snapshot::Snapshot;
use crate::trace::TracePoint;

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
    /// 快速原子标志：是否存在活跃的实时帧订阅（避免 flush 热路径无谓构造 LiveFrame / trace 拷贝）。
    pub has_live_sink: AtomicBool,
    pub live_bucket: Mutex<Option<CurrentBucket>>,
    pub bucket_seconds: AtomicU32,
    pub shutdown_request: AtomicBool,
    pub shutdown_ack: AtomicBool,
    /// 是否记录鼠标轨迹（用户显式开启；默认关闭）。
    pub trace_enabled: AtomicBool,
    /// 停止轨迹的屏障代数：控制线程关闭时递增，等采集线程确认已停止采样。
    pub trace_stop_gen: AtomicU64,
    /// 已确认停止到的代数（聚合器与状态线程各自 `fetch_max` 后写入）。
    pub trace_stop_ack: AtomicU64,
    /// 待发送的轨迹点；由 helper 会话循环抽空。
    pub trace_buf: Mutex<VecDeque<TracePoint>>,
    /// 缓冲满/未连接时丢弃的轨迹点数。
    pub trace_dropped: AtomicU64,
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
            has_live_sink: AtomicBool::new(false),
            live_bucket: Mutex::new(None),
            bucket_seconds: AtomicU32::new(bucket_seconds),
            shutdown_request: AtomicBool::new(false),
            shutdown_ack: AtomicBool::new(false),
            trace_enabled: AtomicBool::new(false),
            trace_stop_gen: AtomicU64::new(0),
            trace_stop_ack: AtomicU64::new(0),
            trace_buf: Mutex::new(VecDeque::new()),
            trace_dropped: AtomicU64::new(0),
            started: Instant::now(),
        })
    }

    /// 设置实时帧订阅。传 None 取消订阅（订阅只影响转发，不影响采集）。
    pub fn set_live_sink(&self, sink: Option<Arc<dyn LiveSink>>) {
        let present = sink.is_some();
        *self.live.lock() = sink;
        self.has_live_sink.store(present, Ordering::Release);
    }

    /// 在输入事件到达瞬间判定是否应屏蔽（暂停或敏感前台）。
    ///
    /// 热路径：暂停位是无锁原子读，敏感前台走 50ms 原子缓存（窗口切换钩子即时作废）。
    /// 采样线程必须把结果随事件传给聚合器，避免低优聚合器延迟处理时误判。
    #[inline]
    pub fn input_blocked(&self) -> bool {
        if self.paused.load(Ordering::Relaxed) {
            return true;
        }
        #[cfg(windows)]
        {
            crate::foreground::is_sensitive_foreground()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}
