//! 采集核心的两个出口：数据桶（不可丢）与实时帧（可丢）。
//!
//! 语义保持与 Phase 1 主程序里的适配器一致：
//! - 数据桶：非阻塞投递，失败返回 false，由 core 计入 `Shared::dropped`；
//! - 实时帧：队列满时丢帧但**保持订阅**（返回 true），避免核心把订阅清掉后
//!   前端再也收不到实时数据；丢帧数只做诊断。

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use crossbeam_channel::{Sender, TrySendError};
use handpulse_capture_core::{BucketSink, LiveAppUsage, LiveFrame, LiveSink, PersistBucket};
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

/// 实时帧 → 管道。
///
/// 队列满时**不丢帧**：把增量合并到下一帧再发（LiveFrame 的字段都是可累加的）。
/// 原因：实时增量丢一帧，前端就永久少算一截；合并只是多一点延迟，不丢计数。
pub struct PipeLiveSink {
    tx: Sender<Frame>,
    /// 因队列满而攒下、待与下一帧合并的增量。
    pending: Mutex<Option<LiveFrame>>,
    /// 累计合并次数（诊断用）。
    coalesced: AtomicU64,
    /// 管道已断开导致无法送达的次数（诊断用）。
    dropped: AtomicU64,
}

impl PipeLiveSink {
    pub fn new(tx: Sender<Frame>) -> Self {
        Self {
            tx,
            pending: Mutex::new(None),
            coalesced: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn coalesced(&self) -> u64 {
        self.coalesced.load(Ordering::Relaxed)
    }
}

impl LiveSink for PipeLiveSink {
    fn send(&self, frame: LiveFrame) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let merged = match pending.take() {
            Some(prev) => merge_live(prev, frame),
            None => frame,
        };
        let msg = HelperMessage::Live(merged);
        match msg.encode() {
            Ok(encoded) => match self.tx.try_send(encoded) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    // 队列满：攒到下一帧一起发，绝不丢增量（且热路径零 clone）。
                    self.coalesced.fetch_add(1, Ordering::Relaxed);
                    if let HelperMessage::Live(merged) = msg {
                        *pending = Some(merged);
                    }
                    true
                }
                Err(TrySendError::Disconnected(_)) => {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    true
                }
            },
            // 编码失败是内部错误：返回 false 让 core 清订阅，避免反复失败。
            Err(_) => false,
        }
    }
}

/// 合并实时帧时 `grid` / `move_grid` 的最大条目数，防止持续背压导致帧超过 MAX_FRAME_LEN（4MB）。
const MAX_COALESCED_GRID_LEN: usize = 2048;
/// 合并实时帧时 `trace` 的最大点数上限，保留最新点避免背压撑爆帧。
const MAX_COALESCED_TRACE_LEN: usize = 512;

/// 合并两帧实时增量；所有字段都是“本帧新增”，因此加法即可。
fn merge_live(mut prev: LiveFrame, next: LiveFrame) -> LiveFrame {
    prev.keys = merge_counts(prev.keys, &next.keys);
    for i in 0..5 {
        prev.clicks[i] = prev.clicks[i].saturating_add(next.clicks[i]);
    }
    prev.wheel[0] = prev.wheel[0].saturating_add(next.wheel[0]);
    prev.wheel[1] = prev.wheel[1].saturating_add(next.wheel[1]);
    prev.dx = prev.dx.saturating_add(next.dx);
    prev.dy = prev.dy.saturating_add(next.dy);
    extend_capped(&mut prev.grid, next.grid, MAX_COALESCED_GRID_LEN);
    extend_capped(&mut prev.move_grid, next.move_grid, MAX_COALESCED_GRID_LEN);
    prev.pairs = merge_counts(prev.pairs, &next.pairs);
    prev.pair_gap = merge_counts(prev.pair_gap, &next.pair_gap);
    prev.apps = merge_apps(prev.apps, next.apps);
    prev.current_app = next.current_app.or(prev.current_app);
    extend_trace_capped(&mut prev.trace, next.trace, MAX_COALESCED_TRACE_LEN);
    prev.ts = next.ts.max(prev.ts);
    prev.seq = next.seq;
    prev
}

fn extend_capped(target: &mut Vec<(u8, u8)>, extra: Vec<(u8, u8)>, cap: usize) {
    if target.len() >= cap {
        return;
    }
    let remaining = cap - target.len();
    target.extend(extra.into_iter().take(remaining));
}

fn extend_trace_capped(target: &mut Vec<(i64, i32, i32)>, extra: Vec<(i64, i32, i32)>, cap: usize) {
    if extra.is_empty() {
        return;
    }
    if extra.len() >= cap {
        target.clear();
        let skip = extra.len() - cap;
        target.extend(extra.into_iter().skip(skip));
        return;
    }
    let total = target.len() + extra.len();
    if total > cap {
        target.drain(..total - cap);
    }
    target.extend(extra);
}

fn merge_counts<K: Eq + Hash + Copy>(base: Vec<(K, u32)>, extra: &[(K, u32)]) -> Vec<(K, u32)> {
    if extra.is_empty() {
        return base;
    }
    let mut map: HashMap<K, u32> = base.into_iter().collect();
    for (key, value) in extra {
        let slot = map.entry(*key).or_insert(0);
        *slot = slot.saturating_add(*value);
    }
    map.into_iter().collect()
}

fn merge_counts_u64(base: Vec<(u16, u64)>, extra: &[(u16, u64)]) -> Vec<(u16, u64)> {
    if extra.is_empty() {
        return base;
    }
    let mut map: HashMap<u16, u64> = base.into_iter().collect();
    for (key, value) in extra {
        let slot = map.entry(*key).or_insert(0);
        *slot = slot.saturating_add(*value);
    }
    map.into_iter().collect()
}

fn merge_max_counts_u64(base: Vec<(u16, u64)>, extra: &[(u16, u64)]) -> Vec<(u16, u64)> {
    if extra.is_empty() {
        return base;
    }
    let mut map: HashMap<u16, u64> = base.into_iter().collect();
    for (key, value) in extra {
        let slot = map.entry(*key).or_insert(0);
        *slot = (*slot).max(*value);
    }
    map.into_iter().collect()
}

fn merge_button_grids(
    base: Vec<(u16, [u32; 5])>,
    extra: &[(u16, [u32; 5])],
) -> Vec<(u16, [u32; 5])> {
    if extra.is_empty() {
        return base;
    }
    let mut map: HashMap<u16, [u32; 5]> = base.into_iter().collect();
    for (cell, counts) in extra {
        let entry = map.entry(*cell).or_default();
        for (i, count) in counts.iter().enumerate() {
            entry[i] = entry[i].saturating_add(*count);
        }
    }
    map.into_iter().collect()
}

fn merge_apps(
    base: Vec<(String, LiveAppUsage)>,
    extra: Vec<(String, LiveAppUsage)>,
) -> Vec<(String, LiveAppUsage)> {
    if extra.is_empty() {
        return base;
    }
    let mut map: HashMap<String, LiveAppUsage> = base.into_iter().collect();
    for (app, delta) in extra {
        match map.get_mut(&app) {
            Some(entry) => {
                entry.ms = entry.ms.saturating_add(delta.ms);
                entry.keys = entry.keys.saturating_add(delta.keys);
                entry.clicks = entry.clicks.saturating_add(delta.clicks);
                entry.wheel = entry.wheel.saturating_add(delta.wheel);
                entry.wheel_up = entry.wheel_up.saturating_add(delta.wheel_up);
                entry.wheel_down = entry.wheel_down.saturating_add(delta.wheel_down);
                entry.px += delta.px;
                entry.peak_speed = entry.peak_speed.max(delta.peak_speed);
                for i in 0..5 {
                    entry.buttons[i] = entry.buttons[i].saturating_add(delta.buttons[i]);
                }
                entry.hold_sum =
                    merge_counts_u64(std::mem::take(&mut entry.hold_sum), &delta.hold_sum);
                entry.hold_max =
                    merge_max_counts_u64(std::mem::take(&mut entry.hold_max), &delta.hold_max);
                entry.key_counts =
                    merge_counts(std::mem::take(&mut entry.key_counts), &delta.key_counts);
                entry.pad_buttons =
                    merge_counts(std::mem::take(&mut entry.pad_buttons), &delta.pad_buttons);
                entry.pair = merge_counts(std::mem::take(&mut entry.pair), &delta.pair);
                entry.pair_gap = merge_counts(std::mem::take(&mut entry.pair_gap), &delta.pair_gap);
                entry.click_grid =
                    merge_counts(std::mem::take(&mut entry.click_grid), &delta.click_grid);
                entry.click_button_grid = merge_button_grids(
                    std::mem::take(&mut entry.click_button_grid),
                    &delta.click_button_grid,
                );
                entry.move_grid =
                    merge_counts(std::mem::take(&mut entry.move_grid), &delta.move_grid);
            }
            None => {
                map.insert(app, delta);
            }
        }
    }
    map.into_iter().collect()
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

    fn live_frame(seq: u64, key: u16, clicks: u32, dx: i32) -> LiveFrame {
        LiveFrame {
            seq,
            ts: seq,
            keys: vec![(key, 1)],
            clicks: [clicks, 0, 0, 0, 0],
            wheel: [0, 0],
            dx,
            dy: 0,
            grid: Vec::new(),
            move_grid: Vec::new(),
            pairs: Vec::new(),
            pair_gap: Vec::new(),
            apps: Vec::new(),
            current_app: None,
            trace: Vec::new(),
        }
    }

    /// 队列满时不能丢帧：增量必须合并到下一帧，前端才不会永久少算。
    #[test]
    fn live_sink_coalesces_instead_of_dropping() {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let sink = PipeLiveSink::new(tx);

        assert!(sink.send(live_frame(1, 10, 1, 5)));
        // 队列满：这两帧应被攒下并合并
        assert!(sink.send(live_frame(2, 11, 1, 3)));
        assert!(sink.send(live_frame(3, 10, 2, 7)));
        assert_eq!(sink.coalesced(), 2, "两次队列满都应计入合并");
        assert_eq!(sink.dropped(), 0, "实时帧不应被丢弃");

        // 取出第一帧
        let first = rx.recv().expect("第一帧已入队");
        let decoded = HelperMessage::decode(first).expect("Frame 可解码");
        let HelperMessage::Live(first) = decoded else {
            panic!("应为 Live 帧");
        };
        assert_eq!(first.keys, vec![(10, 1)]);

        // 下一帧应携带被合并的增量：键 11 x1、键 10 x2、点击 3、dx 10
        assert!(sink.send(live_frame(4, 12, 0, 1)));
        let second = rx.recv().expect("合并后的帧已入队");
        let decoded = HelperMessage::decode(second).expect("Frame 可解码");
        let HelperMessage::Live(second) = decoded else {
            panic!("应为 Live 帧");
        };
        let mut keys: Vec<(u16, u32)> = second.keys;
        keys.sort_unstable();
        assert_eq!(keys, vec![(10, 1), (11, 1), (12, 1)]);
        assert_eq!(second.clicks, [3, 0, 0, 0, 0]);
        assert_eq!(second.dx, 11);
        let _ = KbPayload::default();
    }

    #[test]
    fn merge_live_caps_grid_and_move_grid_len() {
        let mut a = live_frame(1, 10, 0, 0);
        a.grid = vec![(1, 2); MAX_COALESCED_GRID_LEN - 10];
        a.move_grid = vec![(3, 4); MAX_COALESCED_GRID_LEN];
        let mut b = live_frame(2, 10, 0, 0);
        b.grid = vec![(5, 6); 500];
        b.move_grid = vec![(7, 8); 500];
        let merged = merge_live(a, b);
        assert_eq!(merged.grid.len(), MAX_COALESCED_GRID_LEN);
        assert_eq!(merged.move_grid.len(), MAX_COALESCED_GRID_LEN);
    }

    #[test]
    fn merge_live_coalesces_and_caps_trace() {
        let mut a = live_frame(1, 10, 0, 0);
        a.trace = (0..400).map(|i| (1000 + i, i as i32, 0)).collect();
        let mut b = live_frame(2, 10, 0, 0);
        b.trace = (400..700).map(|i| (1000 + i, i as i32, 1)).collect();
        let merged = merge_live(a, b);
        assert_eq!(merged.trace.len(), MAX_COALESCED_TRACE_LEN);
        assert_eq!(merged.trace.first(), Some(&(1000 + 188, 188, 0)));
        assert_eq!(merged.trace.last(), Some(&(1000 + 699, 699, 1)));
    }
}
