//! 主程序 ↔ 采集核心之间的下行/上行出口。
//!
//! Phase 1 里两个 trait 的实现都在主程序内（`WriterBucketSink` / `ChannelLiveSink`），
//! 核心只负责生产；Phase 2 起 helper 侧会换成 `PipeBucketSink`，主程序侧换成
//! `CaptureClient`，聚合器与采集线程无需再改。

use crate::payload::PersistBucket;
use crate::snapshot::LiveFrame;

/// 桶出口：非阻塞投递一个已关闭的数据桶。
pub trait BucketSink: Send + Sync {
    /// 返回 false 表示队列已满或下游已断开；调用方计入 `Shared::dropped`。
    fn send(&self, bucket: PersistBucket) -> bool;
}

/// 实时帧出口：非阻塞转发一帧。
pub trait LiveSink: Send + Sync {
    /// 返回 false 表示订阅已失效；调用方清除订阅，采集继续。
    fn send(&self, frame: LiveFrame) -> bool;
}
