//! 采集核心的两个出口：数据桶（不可丢）与实时帧（可丢）。
//!
//! 语义保持与 Phase 1 主程序里的适配器一致：
//! - 数据桶：非阻塞投递，失败返回 false，由 core 计入 `Shared::dropped`；
//! - 实时帧：队列满时丢帧但**保持订阅**（返回 true），避免核心把订阅清掉后
//!   前端再也收不到实时数据；丢帧数只做诊断。

use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::Sender;
use handpulse_capture_core::{BucketSink, LiveFrame, LiveSink, PersistBucket};
use handpulse_capture_protocol::{Frame, HelperMessage};

/// 数据桶 → 管道。返回 false 表示队列满/已断开，由 core 计入 dropped。
pub struct PipeBucketSink {
    tx: Sender<Frame>,
}

impl PipeBucketSink {
    pub fn new(tx: Sender<Frame>) -> Self {
        Self { tx }
    }
}

impl BucketSink for PipeBucketSink {
    fn send(&self, bucket: PersistBucket) -> bool {
        match HelperMessage::Bucket(bucket).encode() {
            Ok(frame) => self.tx.try_send(frame).is_ok(),
            Err(_) => false,
        }
    }
}

/// 实时帧 → 管道。队列满时丢帧但保持订阅。
pub struct PipeLiveSink {
    tx: Sender<Frame>,
    dropped: AtomicU64,
}

impl PipeLiveSink {
    pub fn new(tx: Sender<Frame>) -> Self {
        Self {
            tx,
            dropped: AtomicU64::new(0),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl LiveSink for PipeLiveSink {
    fn send(&self, frame: LiveFrame) -> bool {
        if let Ok(encoded) = HelperMessage::Live(frame).encode()
            && self.tx.try_send(encoded).is_err()
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use handpulse_capture_core::payload::{Device, KbPayload, PersistBucket};

    #[test]
    fn bucket_sink_reports_channel_state() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let sink = PipeBucketSink::new(tx);
        let bucket = PersistBucket::new(100, 60, Device::Kb, 1, Vec::new());
        assert!(sink.send(bucket.clone()));
        // 队列满：第二次投递失败（core 会计数）
        assert!(!sink.send(bucket));
        assert_eq!(rx.len(), 1);
        drop(rx);
        let (tx, rx) = crossbeam_channel::bounded(1);
        drop(rx);
        let sink = PipeBucketSink::new(tx);
        assert!(!sink.send(PersistBucket::new(1, 60, Device::Kb, 0, Vec::new())));
    }

    #[test]
    fn live_sink_drops_but_keeps_subscription() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let sink = PipeLiveSink::new(tx);
        let frame = LiveFrame {
            seq: 1,
            ts: 2,
            keys: Vec::new(),
            clicks: [0; 5],
            wheel: [0; 2],
            dx: 0,
            dy: 0,
            grid: Vec::new(),
            pairs: Vec::new(),
            pair_gap: Vec::new(),
            apps: Vec::new(),
            current_app: None,
        };
        assert!(sink.send(frame.clone()));
        assert!(sink.send(frame)); // 队列满：丢弃但返回 true
        assert_eq!(sink.dropped(), 1);
        assert_eq!(rx.len(), 1);
        let _ = KbPayload::default();
    }
}
