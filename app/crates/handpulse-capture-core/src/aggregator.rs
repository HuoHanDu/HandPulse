//! Aggregator：单线程状态机，持有全部可变计数。
//!
//! 每 100ms 把增量封成 `LiveFrame`（没有事件也发空帧心跳），同时维护：
//! - 会话累计（CaptureStats / SessionSummary / SessionSnapshot）；
//! - 当前未关闭桶（本地时区对齐），关闭时交给 `BucketSink` 落盘/发送。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use chrono::{Local, Timelike};
use crossbeam_channel::{Receiver, RecvTimeoutError};

#[cfg(windows)]
use super::foreground;
use super::keymap::Keymap;
use super::sink::BucketSink;
use super::snapshot::{
    CaptureStats, LiveAppUsage, LiveFrame, SessionKey, SessionSnapshot, SessionSummary, Snapshot,
    TopKey,
};
use super::state::Shared;
use super::trace::{TRACE_BUFFER_CAP, TRACE_MIN_INTERVAL_MS, TracePoint, trace_dist_ge_min};
use super::{CapturedEvent, MouseBtn, RawEvent, now_ms};
use crate::payload::{
    AppUsage, CurrentBucket, Device, KbPayload, MousePayload, PadPayload, PersistBucket, encode,
    px_to_cm,
};

pub const KEY_COUNT: usize = 104;
pub const GRID_W: usize = 32;
pub const GRID_H: usize = 18;
const FLUSH_MS: u64 = 100;
/// 有事件或轨迹点积压时 16ms 提前发帧，保证实时鼠标轨迹/输入端到端延迟 < 20ms。
const ACTIVE_FLUSH_MS: u64 = 16;
/// 空闲时低频心跳帧间隔：让前端看门狗确认订阅仍活着，同时 liveStore 不会触发重渲染。
const LIVE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
const TRACE_MIN_INTERVAL: Duration = Duration::from_millis(TRACE_MIN_INTERVAL_MS as u64);
/// `shared.snapshot` 与 `shared.live_bucket` 的常态发布间隔（1 Hz），消除 50 Hz 全量克隆开销。
const SNAPSHOT_PUBLISH_INTERVAL: Duration = Duration::from_secs(1);
/// 单调时钟到 epoch 毫秒锚点的刷新间隔（1 Hz），避免每事件调用 `SystemTime::now()`。
const ANCHOR_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
const LATENCY_CAP: usize = 1024;
const SECOND_CAP: usize = 60;
const MAX_EVENT_ATS: usize = 512;
const STREAK_GAP_MS: u64 = 5000;
const MOUSE_TOKEN_BASE: u16 = 104;
const PAIR_WINDOW_MS: u64 = 350;
const RECENT_CAP: usize = 8;
/// 单次按键按住时长上限（60s），同时用于定期清理丢失抬起事件的卡键。
const MAX_HOLD_MS: u64 = 60_000;
const STUCK_KEY_TTL: Duration = Duration::from_secs(60);
/// `first_min` 未设置哨兵（避免 `00:00` 即 0 分钟被误判为未设置）。
const UNSET_MIN: u32 = u32::MAX;
/// 前台应用活跃时长门限：最近 30 秒内有输入才计入前台时长，避免 AFK 虚增。
const APP_ACTIVE_IDLE_MS: u64 = 30_000;
const MOVE_SAMPLE_INTERVAL: Duration = Duration::from_millis(50);
const MOVE_LINE_IDLE_RESET: Duration = Duration::from_millis(500);

struct RecentInput {
    token: u16,
    at: Instant,
    app_id: u32,
}

#[derive(Clone, Default)]
pub struct SecondSample {
    pub ts: u64,
    pub keys: u32,
    pub clicks: u32,
    pub wheel: u32,
    pub move_px: f64,
}

#[derive(Clone, Default)]
pub struct Bucket {
    pub keys: u64,
    pub clicks: u64,
    pub wheel: u64,
    pub move_px: f64,
}

#[cfg(windows)]
fn foreground_current() -> Option<String> {
    foreground::current_app()
}

#[cfg(windows)]
fn foreground_app_id() -> u32 {
    foreground::current_app_id()
}

#[cfg(windows)]
fn foreground_app_name_for_id(app_id: u32) -> Option<String> {
    (app_id != 0)
        .then(|| foreground::resolve_app_meta(app_id))
        .flatten()
        .map(|meta| meta.exe_name)
}

#[cfg(windows)]
fn foreground_client_grid() -> Option<(u8, u8)> {
    if !foreground::enabled() {
        return None;
    }
    foreground::cursor_grid_in_client().map(|(x, y)| (x as u8, y as u8))
}

#[cfg(not(windows))]
fn foreground_current() -> Option<String> {
    None
}

#[cfg(not(windows))]
fn foreground_app_id() -> u32 {
    0
}

#[cfg(not(windows))]
fn foreground_app_name_for_id(_app_id: u32) -> Option<String> {
    None
}

#[cfg(not(windows))]
fn foreground_client_grid() -> Option<(u8, u8)> {
    None
}

#[derive(Default)]
struct FrameAcc {
    keys: HashMap<u16, u32>,
    clicks: [u32; 5],
    wheel: [i32; 2],
    dx: i32,
    dy: i32,
    grid: Vec<(u8, u8)>,
    move_grid: Vec<(u8, u8)>,
    pairs: HashMap<u32, u32>,
    pair_gap: HashMap<u64, u32>,
    apps: HashMap<String, AppUsage>,
    move_px: f64,
    event_ats: Vec<Instant>,
}

impl FrameAcc {
    fn reset(&mut self) {
        self.keys.clear();
        self.clicks = [0; 5];
        self.wheel = [0; 2];
        self.dx = 0;
        self.dy = 0;
        self.grid.clear();
        self.move_grid.clear();
        self.pairs.clear();
        self.pair_gap.clear();
        self.apps.clear();
        self.move_px = 0.0;
        self.event_ats.clear();
    }
}

struct BucketAcc {
    ts: i64,
    granularity: u32,
    counts: HashMap<u16, u32>,
    hold_sum: HashMap<u16, u64>,
    hold_max: HashMap<u16, u64>,
    first: HashMap<u16, i64>,
    last: HashMap<u16, i64>,
    clicks: [u64; 5],
    wheel: [u64; 2],
    move_px: f64,
    grid: [u32; GRID_W * GRID_H],
    move_grid: [u32; GRID_W * GRID_H],
    gap: [u32; 5],
    chord: u64,
    peak_speed: f64,
    fast: u64,
    pad: [u32; 17],
    pair: HashMap<u32, u32>,
    pair_gap: HashMap<u64, u32>,
    apps: HashMap<String, AppUsage>,
}

impl Default for BucketAcc {
    fn default() -> Self {
        Self {
            ts: 0,
            granularity: 60,
            counts: HashMap::new(),
            hold_sum: HashMap::new(),
            hold_max: HashMap::new(),
            first: HashMap::new(),
            last: HashMap::new(),
            clicks: [0; 5],
            wheel: [0; 2],
            move_px: 0.0,
            grid: [0; GRID_W * GRID_H],
            move_grid: [0; GRID_W * GRID_H],
            gap: [0; 5],
            chord: 0,
            peak_speed: 0.0,
            fast: 0,
            pad: [0; 17],
            pair: HashMap::new(),
            pair_gap: HashMap::new(),
            apps: HashMap::new(),
        }
    }
}

impl BucketAcc {
    fn new(granularity: u32) -> Self {
        Self {
            ts: align_ts(granularity),
            granularity,
            ..Self::default()
        }
    }
    fn reset(&mut self, granularity: u32) {
        *self = Self::new(granularity);
    }

    fn has_kb(&self) -> bool {
        !self.counts.is_empty() || !self.pair.is_empty() || !self.apps.is_empty()
    }

    fn has_mouse(&self) -> bool {
        self.clicks.iter().any(|v| *v > 0)
            || self.wheel.iter().any(|v| *v > 0)
            || self.move_px > 0.0
    }

    fn has_pad(&self) -> bool {
        self.pad.iter().any(|v| *v > 0)
    }

    fn pad_payload(&self, session: u64) -> PadPayload {
        PadPayload {
            v: 1,
            session,
            buttons: self
                .pad
                .iter()
                .enumerate()
                .filter(|(_, count)| **count > 0)
                .map(|(i, count)| (i as u8, *count))
                .collect(),
        }
    }

    fn kb_payload(&self, streak_ms: u64) -> KbPayload {
        KbPayload {
            v: 2,
            session: 0,
            k: self.counts.iter().map(|(k, v)| (*k, *v)).collect(),
            hold_sum: self.hold_sum.iter().map(|(k, v)| (*k, *v)).collect(),
            hold_max: self.hold_max.iter().map(|(k, v)| (*k, *v)).collect(),
            chord: self.chord,
            gap: self.gap,
            streak_ms,
            first: self.first.iter().map(|(k, v)| (*k, *v)).collect(),
            last: self.last.iter().map(|(k, v)| (*k, *v)).collect(),
            pair: self.pair.iter().map(|(k, v)| (*k, *v)).collect(),
            pair_gap: self.pair_gap.iter().map(|(k, v)| (*k, *v)).collect(),
            apps: self
                .apps
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }

    fn mouse_payload(&self) -> MousePayload {
        let mut grid = BTreeMap::new();
        let mut mgrid = BTreeMap::new();
        for (i, count) in self.grid.iter().enumerate() {
            if *count == 0 {
                continue;
            }
            let x = (i % GRID_W) as u8;
            let y = (i / GRID_W) as u8;
            grid.insert(format!("{x},{y}"), *count);
        }
        for (i, count) in self.move_grid.iter().enumerate() {
            if *count == 0 {
                continue;
            }
            let x = (i % GRID_W) as u8;
            let y = (i / GRID_W) as u8;
            mgrid.insert(format!("{x},{y}"), *count);
        }
        MousePayload {
            v: 1,
            session: 0,
            cl: self.clicks,
            wh: self.wheel,
            px: self.move_px,
            cm: px_to_cm(self.move_px),
            vmax: self.peak_speed,
            fast: self.fast,
            grid,
            mgrid,
        }
    }

    fn current(&self) -> CurrentBucket {
        CurrentBucket {
            ts: self.ts,
            granularity: self.granularity,
            kb: self.kb_payload(0),
            mouse: self.mouse_payload(),
        }
    }
}

pub struct Aggregator {
    keymap: Arc<Keymap>,
    sink: Option<Arc<dyn BucketSink>>,
    granularity: u32,
    /// key_id -> (按下时 Instant, 按下瞬间的 app_id)；抬起时按该 app_id 回写按住时长。
    pressed: HashMap<u16, (Instant, u32)>,
    pub counts: [u64; KEY_COUNT],
    pub hold_sum: [u64; KEY_COUNT],
    pub hold_max: [u64; KEY_COUNT],
    pub hold_n: [u64; KEY_COUNT],
    first_min: [u32; KEY_COUNT],
    last_min: [u32; KEY_COUNT],
    pub clicks: [u64; 5],
    pub wheel: [u64; 2],
    pub wheel_accum: i32,
    pub move_px: f64,
    pub peak_speed: f64,
    pub grid: [u32; GRID_W * GRID_H],
    pub move_grid: [u32; GRID_W * GRID_H],
    pub chords: u64,
    pub events: u64,
    pub key_events: u64,
    pub mouse_events: u64,
    pub unmapped: u64,
    pub absolute_skipped: u64,
    pub latencies: VecDeque<u32>,
    pub last_event_ms: u64,
    pub seconds: VecDeque<SecondSample>,
    pub buckets: VecDeque<Bucket>,
    second_acc: SecondSample,
    second_start: Instant,
    session_start: Instant,
    last_flush: Instant,
    frame: FrameAcc,
    bucket: BucketAcc,
    last_key_at: Option<Instant>,
    last_input_at: Option<Instant>,
    last_move_sample: Option<Instant>,
    /// 上一次进入热力图的格子（0.9.30 起用于线段栅格化）。
    last_move_cell: Option<(u8, u8)>,
    /// 上一次进入前台应用网格的格子与所属应用。
    last_app_move_cell: Option<(u8, u8)>,
    last_app_move_app: Option<String>,
    /// 轨迹记录开关与采样状态（由 `run` 从 Shared 同步）。
    trace_enabled: bool,
    trace_shared: Option<Arc<Shared>>,
    trace_last_at: Option<Instant>,
    trace_last_ts: i64,
    trace_last_pos: Option<(i32, i32)>,
    /// 线程本地轨迹批缓冲：采样零锁追加，每 16ms flush 一次性移入 `Shared::trace_buf` 与 `LiveFrame.trace`。
    trace_batch: Vec<TracePoint>,
    /// 单调时钟 → Unix epoch 毫秒锚点，每秒刷新一次，避免热路径调用 `SystemTime::now()`。
    mono_anchor: Instant,
    epoch_anchor_ms: i64,
    last_anchor_refresh: Instant,
    /// 上次发布 `shared.snapshot` / `shared.live_bucket` 的时间与脏标志。
    last_snapshot_publish: Instant,
    snapshot_dirty: bool,
    /// 上次发送 LiveFrame（含空闲心跳）的时间。
    last_live_send: Instant,
    /// 上次发帧时的前台应用，用于把 `current_app` 变化纳入 delta。
    last_sent_app: Option<String>,
    speed_window_start: Instant,
    speed_window_px: f64,
    /// 当前 100ms 窗口内各 app_id 的移动像素；窗口关闭时分别结算峰值速度。
    speed_window_by_app: HashMap<u32, f64>,
    streak_start: Option<Instant>,
    longest_streak_ms: u64,
    seq: u64,
    session_id: u64,
    paused: bool,
    recent: VecDeque<RecentInput>,
}

/// 光标归一化到 32×18 主屏网格；越界 clamp。抽成纯函数便于单测。
pub fn grid_coords(x: i32, y: i32, width: i32, height: i32) -> (u8, u8) {
    let w = width.max(1) as f64;
    let h = height.max(1) as f64;
    let gx = ((x as f64 / w) * GRID_W as f64)
        .floor()
        .clamp(0.0, (GRID_W - 1) as f64) as u8;
    let gy = ((y as f64 / h) * GRID_H as f64)
        .floor()
        .clamp(0.0, (GRID_H - 1) as f64) as u8;
    (gx, gy)
}

/// 无堆分配 Bresenham 直线遍历；`skip_first = true` 时跳过起点 `a`。
pub fn for_each_grid_line(a: (u8, u8), b: (u8, u8), skip_first: bool, mut f: impl FnMut(u8, u8)) {
    let (mut x0, mut y0) = (a.0 as i32, a.1 as i32);
    let (x1, y1) = (b.0 as i32, b.1 as i32);
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut first = true;
    loop {
        if !(skip_first && first) {
            f(x0 as u8, y0 as u8);
        }
        first = false;
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

/// 32×18 网格上从 `a` 到 `b` 的直线经过的格子（含两端，Bresenham）。
///
/// 0.9.30 起移动热力图用它把相邻两个 50ms 采样点连成线：快速移动不再只有
/// 零星几个格子有数，而是整条路径都计入（语义：路径经过该格子的次数）。
pub fn grid_line(a: (u8, u8), b: (u8, u8)) -> Vec<(u8, u8)> {
    let dx = (b.0 as i32 - a.0 as i32).abs();
    let dy = (b.1 as i32 - a.1 as i32).abs();
    let mut out = Vec::with_capacity((dx.max(dy) + 1) as usize);
    for_each_grid_line(a, b, false, |x, y| out.push((x, y)));
    out
}

fn align_ts(granularity: u32) -> i64 {
    let now = Local::now().timestamp();
    now - now.rem_euclid(granularity.max(1) as i64)
}

fn now_secs() -> i64 {
    Local::now().timestamp()
}

fn new_session_id() -> u64 {
    // 进程内唯一且非 0；重启后 id 不同，允许同一分钟的不完整桶合并。
    let id = now_ms() ^ ((std::process::id() as u64) << 32);
    if id == 0 { 1 } else { id }
}

fn advance_session_id(current: u64) -> u64 {
    let next = current.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

fn minute_of_day_now() -> u32 {
    let now = Local::now();
    now.hour() * 60 + now.minute()
}

fn gap_bin(ms: u64) -> usize {
    match ms {
        0..=49 => 0,
        50..=99 => 1,
        100..=199 => 2,
        200..=499 => 3,
        _ => 4,
    }
}

fn pair_gap_bin(ms: u64) -> usize {
    match ms {
        0..=39 => 0,
        40..=79 => 1,
        80..=119 => 2,
        120..=199 => 3,
        200..=349 => 4,
        350..=499 => 5,
        _ => 6,
    }
}

impl Aggregator {
    pub fn new(keymap: Arc<Keymap>, sink: Option<Arc<dyn BucketSink>>, granularity: u32) -> Self {
        let now = Instant::now();
        let epoch_now = now_ms() as i64;
        Self {
            keymap,
            sink,
            granularity,
            pressed: HashMap::new(),
            counts: [0; KEY_COUNT],
            hold_sum: [0; KEY_COUNT],
            hold_max: [0; KEY_COUNT],
            hold_n: [0; KEY_COUNT],
            first_min: [UNSET_MIN; KEY_COUNT],
            last_min: [0; KEY_COUNT],
            clicks: [0; 5],
            wheel: [0; 2],
            wheel_accum: 0,
            move_px: 0.0,
            peak_speed: 0.0,
            grid: [0; GRID_W * GRID_H],
            move_grid: [0; GRID_W * GRID_H],
            chords: 0,
            events: 0,
            key_events: 0,
            mouse_events: 0,
            unmapped: 0,
            absolute_skipped: 0,
            latencies: VecDeque::with_capacity(LATENCY_CAP),
            last_event_ms: 0,
            seconds: VecDeque::with_capacity(SECOND_CAP),
            buckets: VecDeque::new(),
            second_acc: SecondSample::default(),
            second_start: now,
            session_start: now,
            last_flush: now,
            frame: FrameAcc::default(),
            bucket: BucketAcc::new(granularity),
            last_key_at: None,
            last_input_at: None,
            last_move_sample: None,
            last_move_cell: None,
            last_app_move_cell: None,
            last_app_move_app: None,
            trace_enabled: false,
            trace_shared: None,
            trace_last_at: None,
            trace_last_ts: 0,
            trace_last_pos: None,
            trace_batch: Vec::with_capacity(16),
            mono_anchor: now,
            epoch_anchor_ms: epoch_now,
            last_anchor_refresh: now,
            last_snapshot_publish: now,
            snapshot_dirty: true,
            last_live_send: now,
            last_sent_app: None,
            speed_window_start: now,
            speed_window_px: 0.0,
            speed_window_by_app: HashMap::new(),
            streak_start: None,
            longest_streak_ms: 0,
            seq: 0,
            session_id: new_session_id(),
            paused: false,
            recent: VecDeque::with_capacity(RECENT_CAP),
        }
    }

    #[inline]
    fn ts_ms_at(&self, at: Instant) -> i64 {
        if at >= self.mono_anchor {
            self.epoch_anchor_ms
                .saturating_add(at.duration_since(self.mono_anchor).as_millis() as i64)
        } else {
            self.epoch_anchor_ms
                .saturating_sub(self.mono_anchor.duration_since(at).as_millis() as i64)
        }
    }

    fn refresh_clock_anchor(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_anchor_refresh) >= ANCHOR_REFRESH_INTERVAL {
            self.mono_anchor = now;
            self.epoch_anchor_ms = now_ms() as i64;
            self.last_anchor_refresh = now;
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.snapshot_dirty = true;
        }
        if paused && !self.paused {
            self.pressed.clear();
            self.recent.clear();
            self.speed_window_px = 0.0;
            self.speed_window_by_app.clear();
            self.speed_window_start = Instant::now();
            // 暂停会跨过一段未知轨迹：恢复后不要用旧格子连线，并清空待发轨迹。
            self.last_move_cell = None;
            self.last_app_move_cell = None;
            self.last_app_move_app = None;
            self.trace_last_at = None;
            self.trace_last_pos = None;
            self.trace_batch.clear();
            if let Some(shared) = &self.trace_shared {
                shared.trace_buf.lock().clear();
            }
        }
        self.paused = paused;
    }

    pub fn has_pending_events(&self) -> bool {
        !self.frame.event_ats.is_empty() || !self.trace_batch.is_empty()
    }

    pub fn reset_session(&mut self) {
        let now = Instant::now();
        self.pressed.clear();
        self.counts = [0; KEY_COUNT];
        self.hold_sum = [0; KEY_COUNT];
        self.hold_max = [0; KEY_COUNT];
        self.hold_n = [0; KEY_COUNT];
        self.first_min = [UNSET_MIN; KEY_COUNT];
        self.last_min = [0; KEY_COUNT];
        self.clicks = [0; 5];
        self.wheel = [0; 2];
        self.wheel_accum = 0;
        self.move_px = 0.0;
        self.peak_speed = 0.0;
        self.grid = [0; GRID_W * GRID_H];
        self.move_grid = [0; GRID_W * GRID_H];
        self.chords = 0;
        self.events = 0;
        self.key_events = 0;
        self.mouse_events = 0;
        self.unmapped = 0;
        self.absolute_skipped = 0;
        self.latencies.clear();
        self.last_event_ms = 0;
        self.frame.reset();
        self.seconds.clear();
        self.buckets.clear();
        self.second_start = now;
        self.session_start = now;
        self.last_key_at = None;
        self.last_input_at = None;
        self.recent.clear();
        self.last_move_sample = None;
        self.last_move_cell = None;
        self.last_app_move_cell = None;
        self.last_app_move_app = None;
        self.trace_last_at = None;
        self.trace_last_pos = None;
        self.trace_batch.clear();
        self.mono_anchor = now;
        self.epoch_anchor_ms = now_ms() as i64;
        self.last_anchor_refresh = now;
        self.snapshot_dirty = true;
        if let Some(shared) = &self.trace_shared {
            shared.trace_buf.lock().clear();
        }
        #[cfg(windows)]
        super::gamepad::reset_counts();
        self.speed_window_px = 0.0;
        self.speed_window_by_app.clear();
        self.speed_window_start = now;
        self.streak_start = None;
        self.longest_streak_ms = 0;
        self.bucket.reset(self.granularity);
    }

    fn record_pair(&mut self, token: u16, at: Instant, app_id: u32) {
        // 切到另一个应用时丢弃上一应用的相邻输入，避免跨窗瞬间拼出伪组合。
        if self.recent.back().is_some_and(|prev| prev.app_id != app_id) {
            self.recent.clear();
        }
        let app = foreground_app_name_for_id(app_id);
        for prev in self.recent.iter().rev().take(3) {
            if prev.app_id != app_id || prev.token == token {
                continue;
            }
            let gap = at.saturating_duration_since(prev.at).as_millis() as u64;
            if gap > PAIR_WINDOW_MS {
                continue;
            }
            let (a, b) = if prev.token < token {
                (prev.token, token)
            } else {
                (token, prev.token)
            };
            let pair = ((a as u32) << 16) | b as u32;
            *self.bucket.pair.entry(pair).or_insert(0) += 1;
            *self.frame.pairs.entry(pair).or_insert(0) += 1;
            let key = ((pair as u64) << 3) | pair_gap_bin(gap) as u64;
            *self.bucket.pair_gap.entry(key).or_insert(0) += 1;
            *self.frame.pair_gap.entry(key).or_insert(0) += 1;
            if let Some(app) = &app {
                let directed = ((prev.token as u32) << 16) | token as u32;
                let usage = self.bucket.apps.entry(app.clone()).or_default();
                *usage.pair.entry(pair).or_insert(0) += 1;
                *usage.pair_gap.entry(key).or_insert(0) += 1;
                *usage.directed_pair.entry(directed).or_insert(0) += 1;
                let live = self.frame.apps.entry(app.clone()).or_default();
                *live.pair.entry(pair).or_insert(0) += 1;
                *live.pair_gap.entry(key).or_insert(0) += 1;
            }
        }
        self.recent.push_back(RecentInput { token, at, app_id });
        if self.recent.len() > RECENT_CAP {
            self.recent.pop_front();
        }
    }

    fn record_app_key(&mut self, key_id: u16, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            usage.keys += 1;
            *usage.key_counts.entry(key_id).or_default() += 1;
            let live = self.frame.apps.entry(app).or_default();
            live.keys += 1;
            *live.key_counts.entry(key_id).or_default() += 1;
        }
    }

    fn record_app_click(&mut self, button: usize, grid: Option<(u8, u8)>, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            usage.clicks += 1;
            usage.buttons[button] += 1;
            if let Some((gx, gy)) = grid {
                let cell = gy as u16 * 32 + gx as u16;
                *usage.click_grid.entry(cell).or_default() += 1;
                let counts = usage.click_button_grid.entry(cell).or_default();
                counts[button] = counts[button].saturating_add(1);
            }
            let live = self.frame.apps.entry(app).or_default();
            live.clicks += 1;
            live.buttons[button] += 1;
            if let Some((gx, gy)) = grid {
                let cell = gy as u16 * 32 + gx as u16;
                *live.click_grid.entry(cell).or_default() += 1;
                let counts = live.click_button_grid.entry(cell).or_default();
                counts[button] = counts[button].saturating_add(1);
            }
        }
    }

    fn record_app_wheel(&mut self, up: bool, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            usage.wheel += 1;
            let live = self.frame.apps.entry(app).or_default();
            live.wheel += 1;
            if up {
                usage.wheel_up += 1;
                live.wheel_up += 1;
            } else {
                usage.wheel_down += 1;
                live.wheel_down += 1;
            }
        }
    }

    fn record_app_move(&mut self, dist: f64, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            usage.px += dist;
            self.frame.apps.entry(app).or_default().px += dist;
        }
    }

    fn record_app_peak(&mut self, speed: f64, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            usage.peak_speed = usage.peak_speed.max(speed);
            let live = self.frame.apps.entry(app).or_default();
            live.peak_speed = live.peak_speed.max(speed);
        }
    }

    fn record_app_hold(&mut self, key_id: u16, hold: u64, app_id: u32) {
        if let Some(app) = foreground_app_name_for_id(app_id) {
            let usage = self.bucket.apps.entry(app.clone()).or_default();
            let sum = usage.hold_sum.entry(key_id).or_default();
            *sum = sum.saturating_add(hold);
            let max = usage.hold_max.entry(key_id).or_default();
            *max = (*max).max(hold);

            let live = self.frame.apps.entry(app).or_default();
            let sum = live.hold_sum.entry(key_id).or_default();
            *sum = sum.saturating_add(hold);
            let max = live.hold_max.entry(key_id).or_default();
            *max = (*max).max(hold);
        }
    }

    /// 轨迹记录：开启时按 8ms / 4px 抽稀取光标位置，写入线程本地批缓冲。
    ///
    /// 快路径（关闭或 < 8ms）只需 2 次条件判断直接返回（~1ns），不调用
    /// `SystemTime::now()`、`GetCursorPos()`、`Arc::clone` 或 `Mutex::lock()`；
    /// 命中的点在每 16ms `flush()` 时一次加锁移入 `Shared::trace_buf` 并附带进 `LiveFrame.trace`。
    #[inline]
    fn record_trace_point(&mut self, at: Instant, cursor: Option<(i32, i32)>) {
        if !self.trace_enabled {
            return;
        }
        if let Some(last_at) = self.trace_last_at
            && at.saturating_duration_since(last_at) < TRACE_MIN_INTERVAL
        {
            return;
        }
        // 优先使用 Raw Input 线程在 WM_INPUT 到达瞬间采集的坐标，避免低优 Aggregator 线程
        // 在系统/GPU 卡顿后补消费队列时用过期的 GetCursorPos 丢失卡顿期间的真实路径。
        let Some((x, y)) = cursor.or_else(mouse_cursor_pos) else {
            return;
        };
        if let Some(last_pos) = self.trace_last_pos
            && !trace_dist_ge_min(last_pos, (x, y))
        {
            return;
        }
        // 严格保证轨迹时间戳单调非降，防止 1s 时钟锚点重同步造成 1~15ms 回跳被前端丢弃。
        let now_ts = self.ts_ms_at(at).max(self.trace_last_ts);
        self.trace_last_at = Some(at);
        self.trace_last_ts = now_ts;
        self.trace_last_pos = Some((x, y));
        self.trace_batch.push(TracePoint { ts: now_ts, x, y });
    }

    /// 一次性把线程本地 `trace_batch` 移入 `shared.trace_buf`，并在需要时收集为实时帧轨迹。
    fn flush_trace_batch(&mut self, shared: &Shared, collect_live: bool) -> Vec<(i64, i32, i32)> {
        if self.trace_batch.is_empty() {
            return Vec::new();
        }
        let mut live_trace = if collect_live {
            Vec::with_capacity(self.trace_batch.len())
        } else {
            Vec::new()
        };
        let mut buf = shared.trace_buf.lock();
        let total = buf.len() + self.trace_batch.len();
        if total > TRACE_BUFFER_CAP {
            let overflow = (total - TRACE_BUFFER_CAP).min(buf.len());
            buf.drain(..overflow);
            shared
                .trace_dropped
                .fetch_add(overflow as u64, Ordering::Relaxed);
        }
        for pt in self.trace_batch.drain(..) {
            if collect_live {
                live_trace.push((pt.ts, pt.x, pt.y));
            }
            if buf.len() >= TRACE_BUFFER_CAP {
                buf.pop_front();
                shared.trace_dropped.fetch_add(1, Ordering::Relaxed);
            }
            buf.push_back(pt);
        }
        live_trace
    }

    fn record_app_duration(&mut self, now: Instant) {
        #[cfg(windows)]
        if foreground::enabled() {
            let idle_limit = Duration::from_millis(APP_ACTIVE_IDLE_MS);
            let active = self
                .last_input_at
                .is_some_and(|last| now.saturating_duration_since(last) <= idle_limit)
                || self
                    .last_move_sample
                    .is_some_and(|last| now.saturating_duration_since(last) <= idle_limit);
            if !active {
                return;
            }
            let elapsed = now.saturating_duration_since(self.last_flush).as_millis() as u64;
            if elapsed > 0
                && let Some(app) = foreground_app_name_for_id(foreground_app_id())
            {
                let usage = self.bucket.apps.entry(app.clone()).or_default();
                usage.ms += elapsed;
                self.frame.apps.entry(app).or_default().ms += elapsed;
            }
        }
    }

    fn touch_input(&mut self, at: Instant) {
        if let Some(prev) = self.last_input_at {
            let gap = at.saturating_duration_since(prev);
            if gap <= Duration::from_millis(STREAK_GAP_MS) {
                if let Some(start) = self.streak_start {
                    let streak = at.saturating_duration_since(start).as_millis() as u64;
                    self.longest_streak_ms = self.longest_streak_ms.max(streak);
                }
            } else {
                self.streak_start = Some(at);
            }
        } else {
            self.streak_start = Some(at);
        }
        self.last_input_at = Some(at);
    }

    /// 直接注入事件（测试/模拟路径）：按当前暂停状态标记后交给 [`Self::handle_captured`]。
    pub fn handle(&mut self, ev: RawEvent) {
        self.handle_captured(CapturedEvent::new(ev, self.paused));
    }

    /// 处理带采集瞬间隐私标记的事件。
    ///
    /// 是否属于敏感前台/暂停只能由采集线程在事件到达时判定（随事件传入），
    /// 这里不能再次查询当前前台：低优线程延迟处理时窗口可能已经切走，
    /// 事后判定会把敏感窗口期间的事件误算进统计/轨迹。
    pub fn handle_captured(&mut self, captured: CapturedEvent) {
        let CapturedEvent {
            event: ev,
            blocked,
            app_id,
        } = captured;
        if blocked {
            if let RawEvent::Key {
                key_id: Some(id),
                down: false,
                ..
            } = ev
            {
                self.pressed.remove(&id);
            }
            self.recent.clear();
            self.last_move_cell = None;
            self.last_app_move_cell = None;
            self.last_app_move_app = None;
            return;
        }
        let at = match ev {
            RawEvent::Key { at, .. }
            | RawEvent::Button { at, .. }
            | RawEvent::Wheel { at, .. }
            | RawEvent::Move { at, .. }
            | RawEvent::AbsoluteMove { at }
            | RawEvent::PadButton { at, .. } => at,
        };
        self.last_event_ms = self.ts_ms_at(at).max(0) as u64;
        if self.frame.event_ats.len() < MAX_EVENT_ATS {
            self.frame.event_ats.push(at);
        }
        self.events += 1;
        match ev {
            RawEvent::Key {
                key_id,
                down,
                at,
                unmapped,
            } => {
                let Some(id) = key_id else {
                    let _ = unmapped;
                    if down {
                        self.unmapped += 1;
                    }
                    return;
                };
                let id = id as usize;
                if id >= KEY_COUNT {
                    if down {
                        self.unmapped += 1;
                    }
                    return;
                }
                if down {
                    if self.pressed.contains_key(&(id as u16)) {
                        return;
                    }
                    self.key_events += 1;
                    let chorded = !self.pressed.is_empty();
                    if chorded {
                        self.chords += 1;
                    }
                    self.counts[id] += 1;
                    let minute = minute_of_day_now();
                    if self.first_min[id] == UNSET_MIN {
                        self.first_min[id] = minute;
                    }
                    self.last_min[id] = minute;
                    self.pressed.insert(id as u16, (at, app_id));
                    *self.frame.keys.entry(id as u16).or_insert(0) += 1;

                    let bucket = &mut self.bucket;
                    *bucket.counts.entry(id as u16).or_insert(0) += 1;
                    if chorded {
                        bucket.chord += 1;
                    }
                    // 对齐到分钟边界，避免落盘时间戳暴露秒级按键节奏。
                    let ts = (now_secs() / 60) * 60;
                    bucket.first.entry(id as u16).or_insert(ts);
                    bucket.last.insert(id as u16, ts);
                    if let Some(prev) = self.last_key_at {
                        let gap = at.saturating_duration_since(prev).as_millis() as u64;
                        bucket.gap[gap_bin(gap)] += 1;
                    }
                    self.last_key_at = Some(at);
                    self.record_pair(id as u16, at, app_id);
                    self.record_app_key(id as u16, app_id);
                    self.touch_input(at);
                } else if let Some((start, press_app_id)) = self.pressed.remove(&(id as u16)) {
                    let hold =
                        (at.saturating_duration_since(start).as_millis() as u64).min(MAX_HOLD_MS);
                    self.hold_sum[id] += hold;
                    self.hold_n[id] += 1;
                    if hold > self.hold_max[id] {
                        self.hold_max[id] = hold;
                    }
                    let bucket = &mut self.bucket;
                    *bucket.hold_sum.entry(id as u16).or_insert(0) += hold;
                    let e = bucket.hold_max.entry(id as u16).or_insert(0);
                    *e = (*e).max(hold);
                    self.record_app_hold(id as u16, hold, press_app_id);
                }
            }
            RawEvent::Button { btn, down, at } => {
                self.mouse_events += 1;
                if !down {
                    return;
                }
                let idx = match btn {
                    MouseBtn::Left => 0,
                    MouseBtn::Right => 1,
                    MouseBtn::Middle => 2,
                    MouseBtn::Side1 => 3,
                    MouseBtn::Side2 => 4,
                };
                self.clicks[idx] += 1;
                self.frame.clicks[idx] += 1;
                self.bucket.clicks[idx] += 1;
                if let Some((gx, gy)) = cursor_grid() {
                    let cell = gy as usize * GRID_W + gx as usize;
                    self.grid[cell] += 1;
                    self.bucket.grid[cell] += 1;
                    self.frame.grid.push((gx, gy));
                }
                let app_grid = foreground_client_grid();
                self.record_pair(MOUSE_TOKEN_BASE + idx as u16, at, app_id);
                self.record_app_click(idx, app_grid, app_id);
                self.touch_input(at);
            }
            RawEvent::Wheel { delta, at } => {
                self.mouse_events += 1;
                self.wheel_accum += delta as i32;
                while self.wheel_accum >= 120 {
                    self.wheel_accum -= 120;
                    self.wheel[0] += 1;
                    self.bucket.wheel[0] += 1;
                    self.frame.wheel[0] += 1;
                    self.record_app_wheel(true, app_id);
                }
                while self.wheel_accum <= -120 {
                    self.wheel_accum += 120;
                    self.wheel[1] += 1;
                    self.bucket.wheel[1] += 1;
                    self.frame.wheel[1] += 1;
                    self.record_app_wheel(false, app_id);
                }
                self.touch_input(at);
            }
            RawEvent::Move { dx, dy, at, cursor } => {
                self.mouse_events += 1;
                self.frame.dx += dx;
                self.frame.dy += dy;
                let dist = ((dx as f64).powi(2) + (dy as f64).powi(2)).sqrt();
                self.move_px += dist;
                self.bucket.move_px += dist;
                self.frame.move_px += dist;
                self.record_app_move(dist, app_id);
                if app_id != 0 {
                    *self.speed_window_by_app.entry(app_id).or_default() += dist;
                }
                // 移动热力采样：50ms 一次，避免高频鼠标事件里频繁 GetCursorPos。
                // 0.9.30 起相邻采样点之间补线（线段栅格化），快速移动不再断点；
                // 空闲超过 500ms 重置起点，且跳过已计过的起点格 prev 避免重复计数。
                if self
                    .last_move_sample
                    .is_none_or(|last| at.saturating_duration_since(last) >= MOVE_SAMPLE_INTERVAL)
                    && let Some((gx, gy)) = cursor_grid()
                {
                    if self.last_move_sample.is_some_and(|last| {
                        at.saturating_duration_since(last) > MOVE_LINE_IDLE_RESET
                    }) {
                        self.last_move_cell = None;
                        self.last_app_move_cell = None;
                        self.last_app_move_app = None;
                    }
                    let current = (gx, gy);
                    match self.last_move_cell {
                        Some(prev) if prev != current => {
                            for_each_grid_line(prev, current, true, |cx, cy| {
                                let cell = cy as usize * GRID_W + cx as usize;
                                self.move_grid[cell] += 1;
                                self.bucket.move_grid[cell] += 1;
                                self.frame.move_grid.push((cx, cy));
                            });
                        }
                        _ => {
                            let cell = current.1 as usize * GRID_W + current.0 as usize;
                            self.move_grid[cell] += 1;
                            self.bucket.move_grid[cell] += 1;
                            self.frame.move_grid.push(current);
                        }
                    }
                    self.last_move_cell = Some(current);
                    self.last_move_sample = Some(at);

                    // 前台应用网格同样补线（仅在前台统计开启时由 foreground_client_grid 返回 Some），
                    // 在同一个应用内连线，且一次哈希查找复用所有路径格子（零 Vec 分配、零重复查前台）。
                    if app_id != 0
                        && let Some((agx, agy)) = foreground_client_grid()
                    {
                        let app = foreground_app_name_for_id(app_id);
                        let same_app = app.is_some() && app == self.last_app_move_app;
                        if let Some(ref app_name) = app {
                            let bucket_grid = &mut self
                                .bucket
                                .apps
                                .entry(app_name.clone())
                                .or_default()
                                .move_grid;
                            let frame_grid = &mut self
                                .frame
                                .apps
                                .entry(app_name.clone())
                                .or_default()
                                .move_grid;
                            match (same_app, self.last_app_move_cell) {
                                (true, Some(prev)) if prev != (agx, agy) => {
                                    for_each_grid_line(prev, (agx, agy), true, |cx, cy| {
                                        let cell = cy as u16 * 32 + cx as u16;
                                        *bucket_grid.entry(cell).or_default() += 1;
                                        *frame_grid.entry(cell).or_default() += 1;
                                    });
                                }
                                _ => {
                                    let cell = agy as u16 * 32 + agx as u16;
                                    *bucket_grid.entry(cell).or_default() += 1;
                                    *frame_grid.entry(cell).or_default() += 1;
                                }
                            }
                        }
                        self.last_app_move_cell = Some((agx, agy));
                        self.last_app_move_app = app;
                    }
                }

                // 轨迹记录（用户显式开启时）：2 指令时间闸门 + 优先用 WM_INPUT 瞬间坐标 + 纯整数距离抽稀。
                self.record_trace_point(at, cursor);
            }
            RawEvent::AbsoluteMove { .. } => {
                self.mouse_events += 1;
                self.absolute_skipped += 1;
            }
            RawEvent::PadButton { index, at } => {
                if let Some(slot) = self.bucket.pad.get_mut(index as usize) {
                    *slot = slot.saturating_add(1);
                    if let Some(app) = foreground_app_name_for_id(app_id) {
                        let usage = self.bucket.apps.entry(app.clone()).or_default();
                        *usage.pad_buttons.entry(index).or_default() += 1;
                        let live = self.frame.apps.entry(app).or_default();
                        *live.pad_buttons.entry(index).or_default() += 1;
                    }
                    self.touch_input(at);
                }
            }
        }
    }

    /// 关闭当前桶：两个设备分别封包；空桶不写。
    pub fn close_bucket(&mut self, shared: &Shared) {
        let streak = self.longest_streak_ms;
        if self.bucket.has_kb() {
            let mut p = self.bucket.kb_payload(streak);
            p.session = self.session_id;
            let actions = p.actions();
            if let Ok(blob) = encode(&p) {
                let ts = self.bucket.ts;
                let gran = self.bucket.granularity;
                if let Some(sink) = &self.sink {
                    let b = PersistBucket::new(ts, gran, Device::Kb, actions, blob);
                    if !sink.send(b) {
                        shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        if self.bucket.has_mouse() {
            let mut p = self.bucket.mouse_payload();
            p.session = self.session_id;
            let actions = p.actions();
            if let Ok(blob) = encode(&p) {
                let ts = self.bucket.ts;
                let gran = self.bucket.granularity;
                if let Some(sink) = &self.sink {
                    let b = PersistBucket::new(ts, gran, Device::Mouse, actions, blob);
                    if !sink.send(b) {
                        shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        if self.bucket.has_pad() {
            let p = self.bucket.pad_payload(self.session_id);
            let actions = p.actions();
            if let Ok(blob) = encode(&p) {
                let ts = self.bucket.ts;
                let gran = self.bucket.granularity;
                if let Some(sink) = &self.sink {
                    let b = PersistBucket::new(ts, gran, Device::Pad, actions, blob);
                    if !sink.send(b) {
                        shared.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        self.bucket.reset(self.granularity);
        // 每次关闭桶后推进 session_id，确保同一分钟因暂停/复位/改粒度产生的
        // 下一个不完整桶拥有不同 session_id，落库时按增量合并而不是被当作重放丢弃。
        self.session_id = advance_session_id(self.session_id);
        self.recent.clear();
        *shared.live_bucket.lock() = Some(self.bucket.current());
        self.snapshot_dirty = true;
    }

    /// 把当前增量封帧、按需更新快照并通过 LiveSink 发给主程序；发送失败只清订阅。
    pub fn flush(&mut self, shared: &Shared) {
        let now = Instant::now();
        self.refresh_clock_anchor(now);
        let paused = shared.paused.load(Ordering::Relaxed);
        if paused != self.paused {
            self.set_paused(paused);
        }
        if paused {
            if self.bucket.has_kb() || self.bucket.has_mouse() || self.bucket.has_pad() {
                self.close_bucket(shared);
            }
            self.frame.reset();
            self.trace_batch.clear();
            self.last_flush = now;
            self.bucket.ts = align_ts(self.granularity);
            if self.snapshot_dirty
                || now.saturating_duration_since(self.last_snapshot_publish)
                    >= SNAPSHOT_PUBLISH_INTERVAL
            {
                *shared.live_bucket.lock() = Some(self.bucket.current());
                *shared.snapshot.lock() = self.snapshot(shared);
                self.last_snapshot_publish = now;
                self.snapshot_dirty = false;
            }
            return;
        }

        // 清理超过 60s 未抬起的残留按键（例如 UAC/窗口切换丢失 key-up），防止永久卡键。
        if !self.pressed.is_empty() {
            self.pressed
                .retain(|_, (start, _)| now.saturating_duration_since(*start) <= STUCK_KEY_TTL);
        }

        self.record_app_duration(now);

        // 峰值速度按 100ms 窗口计算，避免两次相邻 flush 间隔过小导致 px/s 虚高
        self.speed_window_px += self.frame.move_px;
        let win = now.saturating_duration_since(self.speed_window_start);
        if win >= Duration::from_millis(100) {
            let win_secs = win.as_secs_f64();
            let speed = self.speed_window_px / win_secs;
            self.peak_speed = self.peak_speed.max(speed);
            self.bucket.peak_speed = self.bucket.peak_speed.max(speed);
            if speed >= 2000.0 {
                self.bucket.fast += 1;
            }
            let app_px: Vec<(u32, f64)> = self.speed_window_by_app.drain().collect();
            for (id, px) in app_px {
                self.record_app_peak(px / win_secs, id);
            }
            self.speed_window_px = 0.0;
            self.speed_window_start = now;
        }

        for at in self.frame.event_ats.drain(..) {
            let ms = now
                .saturating_duration_since(at)
                .as_millis()
                .min(u32::MAX as u128) as u32;
            if self.latencies.len() >= LATENCY_CAP {
                self.latencies.pop_front();
            }
            self.latencies.push_back(ms);
        }

        let has_live_sink = shared.has_live_sink.load(Ordering::Acquire);
        let trace_flushed = !self.trace_batch.is_empty();
        let live_trace = self.flush_trace_batch(shared, has_live_sink);
        // 每轮只查一次前台 exe；纯切换前台（无输入）也要作为 delta 发出去，
        // 否则前端 currentApp 会一直停留在旧应用。
        let current_app = if has_live_sink {
            foreground_current()
        } else {
            None
        };
        let app_changed = has_live_sink && current_app != self.last_sent_app;

        let has_delta = !self.frame.keys.is_empty()
            || self.frame.clicks != [0; 5]
            || self.frame.wheel != [0; 2]
            || self.frame.dx != 0
            || self.frame.dy != 0
            || !self.frame.grid.is_empty()
            || !self.frame.move_grid.is_empty()
            || !self.frame.pairs.is_empty()
            || !self.frame.pair_gap.is_empty()
            || !self.frame.apps.is_empty()
            || trace_flushed
            || app_changed;

        let flush_ts = self.ts_ms_at(now).max(0) as u64;
        if has_delta {
            self.second_acc.ts = flush_ts;
            self.second_acc.keys += self.frame.keys.values().copied().sum::<u32>();
            self.second_acc.clicks += self.frame.clicks.iter().sum::<u32>();
            self.second_acc.wheel += (self.frame.wheel[0] + self.frame.wheel[1]).max(0) as u32;
            self.second_acc.move_px += self.frame.move_px;
        }
        if now.saturating_duration_since(self.second_start) >= Duration::from_secs(1) {
            let sample = std::mem::take(&mut self.second_acc);
            if self.seconds.len() >= SECOND_CAP {
                self.seconds.pop_front();
            }
            self.seconds.push_back(sample);
            self.second_start = now;
        }

        // 桶边界（含时钟回拨保护：now_s < bucket.ts 时也干净滚桶）
        let wanted = shared.bucket_seconds.load(Ordering::Relaxed);
        let now_s = self.ts_ms_at(now) / 1000;
        if wanted != self.granularity {
            self.close_bucket(shared);
            self.granularity = wanted;
            self.bucket.reset(wanted);
        } else if now_s >= self.bucket.ts + self.granularity as i64 || now_s < self.bucket.ts {
            self.close_bucket(shared);
        }

        // 1 Hz 发布 snapshot 与 live_bucket（首次、关桶、暂停切换、重置时立即发布），
        // 避免每 16ms/100ms 重复深拷贝 104 键 + 576 网格 + 全部应用统计。
        if self.snapshot_dirty
            || now.saturating_duration_since(self.last_snapshot_publish)
                >= SNAPSHOT_PUBLISH_INTERVAL
        {
            *shared.live_bucket.lock() = Some(self.bucket.current());
            *shared.snapshot.lock() = self.snapshot(shared);
            self.last_snapshot_publish = now;
            self.snapshot_dirty = false;
        }

        // 有增量时立即发帧；空闲时每 1s 发一个空心跳帧，让前端看门狗确认订阅仍活着
        // （liveStore 对无增量心跳不触发任何 React 重渲染）。
        let heartbeat_due = has_live_sink
            && now.saturating_duration_since(self.last_live_send) >= LIVE_HEARTBEAT_INTERVAL;
        if has_delta || heartbeat_due {
            self.seq += 1;
            if has_live_sink {
                let frame = LiveFrame {
                    seq: self.seq,
                    ts: flush_ts,
                    keys: self.frame.keys.drain().collect(),
                    clicks: self.frame.clicks,
                    wheel: self.frame.wheel,
                    dx: self.frame.dx,
                    dy: self.frame.dy,
                    grid: std::mem::take(&mut self.frame.grid),
                    move_grid: std::mem::take(&mut self.frame.move_grid),
                    pairs: self.frame.pairs.drain().collect(),
                    pair_gap: self.frame.pair_gap.drain().collect(),
                    apps: self
                        .frame
                        .apps
                        .drain()
                        .map(|(name, u)| {
                            (
                                name,
                                LiveAppUsage {
                                    ms: u.ms,
                                    keys: u.keys,
                                    clicks: u.clicks,
                                    wheel: u.wheel,
                                    wheel_up: u.wheel_up,
                                    wheel_down: u.wheel_down,
                                    px: u.px,
                                    peak_speed: u.peak_speed,
                                    buttons: [
                                        u.buttons[0] as u32,
                                        u.buttons[1] as u32,
                                        u.buttons[2] as u32,
                                        u.buttons[3] as u32,
                                        u.buttons[4] as u32,
                                    ],
                                    hold_sum: u.hold_sum.into_iter().collect(),
                                    hold_max: u.hold_max.into_iter().collect(),
                                    key_counts: u.key_counts.into_iter().collect(),
                                    pad_buttons: u.pad_buttons.into_iter().collect(),
                                    pair: u.pair.into_iter().collect(),
                                    pair_gap: u.pair_gap.into_iter().collect(),
                                    click_grid: u.click_grid.into_iter().collect(),
                                    click_button_grid: u.click_button_grid.into_iter().collect(),
                                    move_grid: u.move_grid.into_iter().collect(),
                                },
                            )
                        })
                        .collect(),
                    current_app: current_app.clone(),
                    trace: live_trace,
                };
                // 只锁一次并复用 guard；发送失败时在同一 guard 里清空订阅，避免 parking_lot 自锁
                let mut slot = shared.live.lock();
                let sent = slot.as_ref().is_none_or(|sink| sink.send(frame));
                if sent {
                    self.last_live_send = now;
                    self.last_sent_app = current_app;
                } else {
                    *slot = None;
                    shared.has_live_sink.store(false, Ordering::Release);
                }
            }
        }

        self.frame.reset();
        self.last_flush = now;
    }

    pub fn snapshot(&self, shared: &Shared) -> Snapshot {
        let lat = self.latency_percentiles();
        let error = shared.error.lock().clone();
        let stats = CaptureStats {
            running: error.is_none(),
            paused: shared.paused.load(Ordering::Relaxed),
            events: self.events,
            key_events: self.key_events,
            mouse_events: self.mouse_events,
            dropped: shared.dropped.load(Ordering::Relaxed),
            unmapped: self.unmapped,
            absolute_skipped: self.absolute_skipped,
            latency_p50_ms: lat.0,
            latency_p95_ms: lat.1,
            latency_p99_ms: lat.2,
            uptime_ms: shared.started.elapsed().as_millis() as u64,
            last_event_ms: self.last_event_ms,
            foreground_elevated: false,
            app_elevated: false,
            uipi_suspected: false,
            error,
            storage_error: shared.storage_error.lock().clone(),
        };

        let mut top: Vec<TopKey> = self
            .keymap
            .defs
            .iter()
            .filter_map(|d| {
                let c = self.counts.get(d.id as usize).copied().unwrap_or(0);
                (c > 0).then(|| TopKey {
                    label: d.label.clone(),
                    count: c,
                })
            })
            .collect();
        top.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
        top.truncate(10);

        let a_id = self
            .keymap
            .defs
            .iter()
            .find(|d| d.label == "A")
            .map(|d| d.id as usize);
        let (hold_avg_a, hold_max_a) = match a_id {
            Some(id) if self.hold_n[id] > 0 => {
                (self.hold_sum[id] / self.hold_n[id], self.hold_max[id])
            }
            _ => (0, 0),
        };

        let summary = SessionSummary {
            keys: self.counts.iter().sum(),
            clicks: self.clicks.iter().sum(),
            wheel: self.wheel,
            move_px: self.move_px,
            chords: self.chords,
            top_keys: top,
            hold_avg_a_ms: hold_avg_a,
            hold_max_a_ms: hold_max_a,
        };

        let mut keys = Vec::new();
        for id in 0..KEY_COUNT {
            if self.counts[id] > 0 {
                keys.push(SessionKey {
                    key_id: id as u16,
                    count: self.counts[id],
                    hold_sum: self.hold_sum[id],
                    hold_max: self.hold_max[id],
                    first_min: self.first_min[id],
                    last_min: self.last_min[id],
                });
            }
        }
        let grid = self
            .grid
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0)
            .map(|(i, v)| ((i % GRID_W) as u8, (i / GRID_W) as u8, *v))
            .collect();
        let move_grid = self
            .move_grid
            .iter()
            .enumerate()
            .filter(|(_, v)| **v > 0)
            .map(|(i, v)| ((i % GRID_W) as u8, (i / GRID_W) as u8, *v))
            .collect();
        let session = SessionSnapshot {
            keys,
            clicks: self.clicks,
            wheel: self.wheel,
            move_px: self.move_px,
            peak_speed: self.peak_speed,
            chords: self.chords,
            grid,
            move_grid,
        };

        Snapshot {
            stats,
            summary,
            session,
        }
    }

    fn latency_percentiles(&self) -> (u64, u64, u64) {
        if self.latencies.is_empty() {
            return (0, 0, 0);
        }
        let mut v: Vec<u32> = self.latencies.iter().copied().collect();
        v.sort_unstable();
        let pick = |p: f64| -> u64 {
            let idx = ((v.len() as f64 - 1.0) * p).round() as usize;
            v[idx.min(v.len() - 1)] as u64
        };
        (pick(0.50), pick(0.95), pick(0.99))
    }
}

pub fn run(
    shared: Arc<Shared>,
    keymap: Arc<Keymap>,
    rx: Receiver<CapturedEvent>,
    sink: Option<Arc<dyn BucketSink>>,
) {
    let granularity = shared.bucket_seconds.load(Ordering::Relaxed);
    let mut agg = Aggregator::new(keymap, sink, granularity);
    agg.trace_shared = Some(shared.clone());
    loop {
        if shared.shutdown_request.load(Ordering::Relaxed) {
            let _ = agg.flush_trace_batch(&shared, false);
            agg.close_bucket(&shared);
            *shared.snapshot.lock() = agg.snapshot(&shared);
            shared.shutdown_ack.store(true, Ordering::Relaxed);
            break;
        }
        agg.set_paused(shared.paused.load(Ordering::Relaxed));
        // 轨迹开关：关闭时丢弃缓冲与抽稀状态，重新开启会从下一个点开始。
        let trace_enabled = shared.trace_enabled.load(Ordering::Relaxed);
        if trace_enabled != agg.trace_enabled {
            agg.trace_enabled = trace_enabled;
            if !trace_enabled {
                agg.trace_last_at = None;
                agg.trace_last_pos = None;
                agg.trace_batch.clear();
                shared.trace_buf.lock().clear();
            }
        }
        // 停止屏障：即使上一轮已经看到 disabled，也要确认新的 stop generation
        // （控制线程可能在我们检查之后再次发出关闭请求）。
        if !trace_enabled {
            let stop_gen = shared.trace_stop_gen.load(Ordering::Acquire);
            if shared.trace_stop_ack.load(Ordering::Acquire) < stop_gen {
                agg.trace_last_at = None;
                agg.trace_last_pos = None;
                agg.trace_batch.clear();
                shared.trace_buf.lock().clear();
                shared.trace_stop_ack.fetch_max(stop_gen, Ordering::Release);
            }
        }
        if shared.reset_request.swap(false, Ordering::Relaxed) {
            // 先把当前桶落盘，再重置会话，避免未满桶数据丢失
            agg.close_bucket(&shared);
            agg.reset_session();
            *shared.snapshot.lock() = agg.snapshot(&shared);
            agg.last_snapshot_publish = Instant::now();
            agg.snapshot_dirty = false;
            shared.reset_ack.store(true, Ordering::Relaxed);
        }

        let elapsed = agg.last_flush.elapsed();
        let target = if agg.has_pending_events() {
            ACTIVE_FLUSH_MS
        } else {
            FLUSH_MS
        };
        if elapsed >= Duration::from_millis(target) {
            agg.flush(&shared);
            continue;
        }

        let wait = Duration::from_millis(target) - elapsed;
        match rx.recv_timeout(wait) {
            Ok(ev) => {
                agg.handle_captured(ev);
                while let Ok(ev) = rx.try_recv() {
                    agg.handle_captured(ev);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let target = if agg.has_pending_events() {
            ACTIVE_FLUSH_MS
        } else {
            FLUSH_MS
        };
        if agg.last_flush.elapsed() >= Duration::from_millis(target) {
            agg.flush(&shared);
        }
    }
}

#[cfg(windows)]
fn cursor_grid() -> Option<(u8, u8)> {
    super::windows_raw::cursor_grid()
}

#[cfg(windows)]
fn mouse_cursor_pos() -> Option<(i32, i32)> {
    super::windows_raw::cursor_pos()
}

#[cfg(not(windows))]
fn mouse_cursor_pos() -> Option<(i32, i32)> {
    None
}

#[cfg(not(windows))]
fn cursor_grid() -> Option<(u8, u8)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap;
    use crate::payload::decode;
    use crate::sink::BucketSink;
    use parking_lot::Mutex;

    fn new_agg() -> (Aggregator, Arc<Keymap>) {
        let km = Arc::new(keymap::load());
        (Aggregator::new(km.clone(), None, 60), km)
    }

    /// 测试用桶出口：收集 close_bucket 投递的 PersistBucket。
    #[derive(Default)]
    struct CollectSink(Mutex<Vec<PersistBucket>>);

    impl CollectSink {
        fn buckets(&self) -> Vec<PersistBucket> {
            self.0.lock().clone()
        }
    }

    impl BucketSink for CollectSink {
        fn send(&self, bucket: PersistBucket) -> bool {
            self.0.lock().push(bucket);
            true
        }
    }

    fn key_id(km: &Keymap, scan: u16, extended: bool) -> u16 {
        km.id_for(scan, extended).expect("mapped key")
    }

    #[test]
    fn thousand_key_pairs_count_exactly() {
        let (mut agg, km) = new_agg();
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        for i in 0..1000 {
            let at = t0 + Duration::from_millis(i * 2);
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: true,
                at,
                unmapped: None,
            });
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: false,
                at: at + Duration::from_millis(50),
                unmapped: None,
            });
        }
        assert_eq!(agg.counts[id as usize], 1000);
        assert_eq!(agg.hold_n[id as usize], 1000);
        assert_eq!(agg.hold_sum[id as usize], 1000 * 50);
        assert_eq!(agg.events, 2000);
        assert_eq!(agg.key_events, 1000);
        assert_eq!(agg.chords, 0);
    }

    #[test]
    fn auto_repeat_counts_once() {
        let (mut agg, km) = new_agg();
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        for i in 0..30 {
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: true,
                at: t0 + Duration::from_millis(i * 33),
                unmapped: None,
            });
        }
        assert_eq!(agg.counts[id as usize], 1);
        assert_eq!(agg.key_events, 1);
        assert_eq!(agg.chords, 0);
    }

    #[test]
    fn ten_downs_one_up_counts_once() {
        let (mut agg, km) = new_agg();
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        for i in 0..10 {
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: true,
                at: t0 + Duration::from_millis(i * 30),
                unmapped: None,
            });
        }
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: false,
            at: t0 + Duration::from_millis(400),
            unmapped: None,
        });
        assert_eq!(agg.counts[id as usize], 1);
        assert_eq!(agg.key_events, 1);
        assert_eq!(agg.hold_n[id as usize], 1);
        assert_eq!(agg.events, 11);
    }

    #[test]
    fn long_press_hold_ms() {
        let (mut agg, km) = new_agg();
        let id = key_id(&km, 0x1e, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: false,
            at: t0 + Duration::from_secs(5),
            unmapped: None,
        });
        assert_eq!(agg.counts[id as usize], 1);
        assert!((4990..=5010).contains(&agg.hold_max[id as usize]));
        assert_eq!(agg.bucket.gap, [0; 5]);
    }

    #[test]
    fn chord_increments() {
        let (mut agg, km) = new_agg();
        let w = key_id(&km, 0x11, false);
        let a = key_id(&km, 0x1e, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(w),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Key {
            key_id: Some(a),
            down: true,
            at: t0,
            unmapped: None,
        });
        assert_eq!(agg.chords, 1);
        assert_eq!(agg.bucket.chord, 1);
    }

    #[test]
    fn wheel_120_30_accumulator() {
        let (mut agg, _) = new_agg();
        let t0 = Instant::now();
        agg.handle(RawEvent::Wheel { delta: 120, at: t0 });
        agg.handle(RawEvent::Wheel { delta: 30, at: t0 });
        agg.handle(RawEvent::Wheel {
            delta: -120,
            at: t0,
        });
        assert_eq!(agg.wheel, [1, 0]);
        assert_eq!(agg.wheel_accum, -90);
        agg.handle(RawEvent::Wheel { delta: -30, at: t0 });
        assert_eq!(agg.wheel, [1, 1]);
        agg.handle(RawEvent::Wheel { delta: 90, at: t0 });
        agg.handle(RawEvent::Wheel { delta: 30, at: t0 });
        assert_eq!(agg.wheel, [2, 1]);
        assert_eq!(agg.bucket.wheel, [2, 1]);
    }

    #[test]
    fn pause_discards_and_clears_pressed() {
        let (mut agg, km) = new_agg();
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        assert_eq!(agg.pressed.len(), 1);
        agg.set_paused(true);
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Wheel { delta: 120, at: t0 });
        assert_eq!(agg.counts[id as usize], 1);
        assert_eq!(agg.wheel, [0, 0]);
        assert!(agg.pressed.is_empty());
        agg.set_paused(false);
        assert!(agg.pressed.is_empty());
    }

    #[test]
    fn reset_session_clears_counts_but_keeps_running() {
        let (mut agg, km) = new_agg();
        let shared = Shared::new(60);
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: false,
            at: t0 + Duration::from_millis(20),
            unmapped: None,
        });
        agg.handle(RawEvent::Button {
            btn: MouseBtn::Left,
            down: true,
            at: t0,
        });
        agg.handle(RawEvent::Wheel { delta: 120, at: t0 });
        agg.handle(RawEvent::AbsoluteMove { at: t0 });
        agg.flush(&shared);
        assert!(shared.snapshot.lock().stats.events > 0);

        agg.reset_session();
        shared.dropped.store(0, Ordering::Relaxed);
        agg.flush(&shared);
        let snap = shared.snapshot.lock().clone();
        assert_eq!(agg.counts[id as usize], 0);
        assert_eq!(agg.clicks, [0; 5]);
        assert_eq!(agg.wheel, [0, 0]);
        assert!(agg.pressed.is_empty());
        assert_eq!(snap.stats.events, 0);
        assert_eq!(snap.stats.key_events, 0);
        assert_eq!(snap.stats.mouse_events, 0);
        assert_eq!(snap.summary.keys, 0);
        assert!(snap.stats.running);
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        assert_eq!(agg.counts[id as usize], 1);
    }

    #[test]
    fn absolute_mouse_move_is_skipped() {
        let (mut agg, _) = new_agg();
        let t0 = Instant::now();
        let before = agg.move_px;
        agg.handle(RawEvent::AbsoluteMove { at: t0 });
        assert_eq!(agg.absolute_skipped, 1);
        assert_eq!(agg.mouse_events, 1);
        assert_eq!(agg.move_px, before);
        assert_eq!(agg.events, 1);
    }

    #[test]
    fn grid_clamps_out_of_bounds() {
        assert_eq!(grid_coords(0, 0, 1920, 1080), (0, 0));
        assert_eq!(grid_coords(1920, 1080, 1920, 1080), (31, 17));
        assert_eq!(grid_coords(-100, -100, 1920, 1080), (0, 0));
        assert_eq!(grid_coords(5000, 5000, 1920, 1080), (31, 17));
        assert_eq!(grid_coords(960, 540, 1920, 1080), (16, 9));
    }

    #[test]
    fn unmapped_does_not_panic() {
        let (mut agg, _) = new_agg();
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: None,
            down: true,
            at: t0,
            unmapped: Some(0x99),
        });
        agg.handle(RawEvent::Key {
            key_id: Some(9999),
            down: true,
            at: t0,
            unmapped: None,
        });
        assert_eq!(agg.unmapped, 2);
        assert_eq!(agg.counts.iter().sum::<u64>(), 0);
    }

    #[test]
    fn flush_emits_heartbeat_and_latency() {
        let (mut agg, km) = new_agg();
        let shared = Shared::new(60);
        let t0 = Instant::now();
        let id = key_id(&km, 0x11, false);
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        std::thread::sleep(Duration::from_millis(5));
        agg.flush(&shared);
        let snap = shared.snapshot.lock().clone();
        assert_eq!(snap.stats.events, 1);
        assert_eq!(snap.stats.key_events, 1);
        assert!(snap.stats.running);
        assert_eq!(snap.summary.keys, 1);
        let seq_before = agg.seq;
        // 空闲时 flush 不再发送空 LiveFrame，seq 保持不变。
        agg.flush(&shared);
        assert_eq!(agg.seq, seq_before);
        // 新增量到来后 flush 才推进 seq。
        agg.handle(RawEvent::Move {
            dx: 5,
            dy: 0,
            at: Instant::now(),
            cursor: None,
        });
        agg.flush(&shared);
        assert_eq!(agg.seq, seq_before + 1);
        assert_eq!(agg.snapshot(&Shared::new(60)).session.keys.len(), 1);
    }

    #[test]
    fn bucket_close_produces_payloads() {
        let (mut agg, km) = new_agg();
        let shared = Shared::new(60);
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: false,
            at: t0 + Duration::from_millis(80),
            unmapped: None,
        });
        agg.handle(RawEvent::Button {
            btn: MouseBtn::Right,
            down: true,
            at: t0 + Duration::from_millis(100),
        });
        agg.handle(RawEvent::Wheel {
            delta: 120,
            at: t0 + Duration::from_millis(150),
        });
        let sink = Arc::new(CollectSink::default());
        agg.sink = Some(sink.clone());
        agg.close_bucket(&shared);
        let got = sink.buckets();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].device, Device::Kb);
        assert_eq!(got[0].actions, 1);
        let kb: KbPayload = decode(&got[0].payload).unwrap();
        assert_eq!(kb.k.get(&id).copied(), Some(1));
        assert_eq!(kb.gap, [0; 5]);
        let mouse: MousePayload = decode(&got[1].payload).unwrap();
        assert_eq!(mouse.cl[1], 1);
        assert_eq!(mouse.wh[0], 1);
    }

    #[test]
    fn streak_survives_bucket_close() {
        let (mut agg, km) = new_agg();
        let shared = Shared::new(60);
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: t0,
            unmapped: None,
        });
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: false,
            at: t0 + Duration::from_millis(50),
            unmapped: None,
        });
        agg.close_bucket(&shared); // 桶关闭不应重置 streak 起点
        for i in 1..=150 {
            let at = t0 + Duration::from_secs(i * 4);
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: true,
                at,
                unmapped: None,
            });
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down: false,
                at: at + Duration::from_millis(50),
                unmapped: None,
            });
        }
        // 最后一次事件距离第一次约 600s，连续（间隔 4s ≤ 5s）
        assert!(
            agg.longest_streak_ms >= 599_000,
            "streak={}",
            agg.longest_streak_ms
        );
    }

    #[test]
    fn error_marks_capture_unavailable() {
        let (agg, _) = new_agg();
        let shared = Shared::new(60);
        *shared.error.lock() = Some("Raw Input 不可用".into());
        let snap = agg.snapshot(&shared);
        assert!(!snap.stats.running);
        assert_eq!(snap.stats.error.as_deref(), Some("Raw Input 不可用"));
    }

    #[test]
    fn pair_counts_are_unordered_and_binned() {
        let (mut agg, km) = new_agg();
        let a = key_id(&km, 0x1e, false);
        let d = key_id(&km, 0x20, false);
        let t = Instant::now();

        // A down/up, D down/up, A down/up: A-D and D-A must merge into {A,D}.
        for (id, offset, down) in [
            (a, 0, true),
            (a, 30, false),
            (d, 70, true),
            (d, 100, false),
            (a, 150, true),
            (a, 180, false),
        ] {
            agg.handle(RawEvent::Key {
                key_id: Some(id),
                down,
                at: t + Duration::from_millis(offset),
                unmapped: None,
            });
        }

        let (lo, hi) = if a < d { (a, d) } else { (d, a) };
        let pair = ((lo as u32) << 16) | hi as u32;
        // D 与 A、A 与 D 各一次；第二次 A 与前一个 D 配对，但与自己不配对。
        assert_eq!(agg.bucket.pair.get(&pair).copied(), Some(2));
        let fast: u32 = agg
            .bucket
            .pair_gap
            .iter()
            .filter(|(k, _)| ((*k >> 3) as u32) == pair)
            .map(|(_, v)| *v)
            .sum();
        assert_eq!(fast, 2);
        // 70ms 落在 40–79ms 桶，80ms 落在 80–119ms 桶。
        assert_eq!(
            agg.bucket.pair_gap.get(&(((pair as u64) << 3) | 1)),
            Some(&1)
        );
        assert_eq!(
            agg.bucket.pair_gap.get(&(((pair as u64) << 3) | 2)),
            Some(&1)
        );
    }

    #[test]
    fn grid_line_includes_both_ends() {
        let line = grid_line((2, 3), (7, 3));
        assert_eq!(line.first(), Some(&(2, 3)));
        assert_eq!(line.last(), Some(&(7, 3)));
        assert_eq!(line.len(), 6, "水平线应覆盖 2..=7 共 6 格");
    }

    #[test]
    fn grid_line_handles_diagonal_and_reverse() {
        let line = grid_line((0, 0), (5, 5));
        assert_eq!(line.len(), 6, "45° 对角线逐格");
        assert!(line.contains(&(3, 3)));
        let reverse = grid_line((5, 5), (0, 0));
        assert_eq!(reverse.first(), Some(&(5, 5)));
        assert_eq!(reverse.last(), Some(&(0, 0)));
    }

    #[test]
    fn grid_line_single_point() {
        assert_eq!(grid_line((4, 4), (4, 4)), vec![(4, 4)]);
    }

    #[test]
    fn grid_line_spans_screen_width() {
        // 快速横扫：起点和终点之间必须补齐中间格子（0.9.30 热力图断点修复）。
        let line = grid_line((0, 9), (31, 9));
        assert_eq!(line.len(), 32);
    }

    /// 测试用实时帧出口：收集 flush 发出的 LiveFrame。
    #[derive(Default)]
    struct CollectLiveSink(Mutex<Vec<LiveFrame>>);

    impl crate::sink::LiveSink for CollectLiveSink {
        fn send(&self, frame: LiveFrame) -> bool {
            self.0.lock().push(frame);
            true
        }
    }

    #[test]
    fn for_each_grid_line_matches_grid_line_and_skips_first() {
        let full = grid_line((1, 2), (9, 6));
        let mut collected = Vec::new();
        for_each_grid_line((1, 2), (9, 6), false, |x, y| collected.push((x, y)));
        assert_eq!(collected, full);

        let mut skipped = Vec::new();
        for_each_grid_line((1, 2), (9, 6), true, |x, y| skipped.push((x, y)));
        assert_eq!(skipped, full[1..]);
    }

    #[test]
    fn idle_flush_skips_empty_live_frame_and_throttles_snapshot() {
        let (mut agg, km) = new_agg();
        let shared = Shared::new(60);
        let live_sink = Arc::new(CollectLiveSink::default());
        shared.set_live_sink(Some(live_sink.clone()));

        // 首次空闲 flush：会发布初始 snapshot（running=true），但不发空 LiveFrame。
        agg.flush(&shared);
        assert!(shared.snapshot.lock().stats.running);
        assert!(live_sink.0.lock().is_empty(), "空闲不应发送空 LiveFrame");

        // 1 秒内收到新事件并 flush：立刻发 LiveFrame，但 snapshot 仍节流在 1 Hz。
        let id = key_id(&km, 0x11, false);
        agg.handle(RawEvent::Key {
            key_id: Some(id),
            down: true,
            at: Instant::now(),
            unmapped: None,
        });
        agg.flush(&shared);
        assert_eq!(live_sink.0.lock().len(), 1, "有增量必须立刻发 LiveFrame");
        assert_eq!(
            shared.snapshot.lock().stats.events,
            0,
            "1s 内非脏态不重复全量克隆 snapshot"
        );
    }

    /// 开启轨迹后，移动事件先写入线程本地批缓冲（零锁），flush 时一次移入 Shared 缓冲并随 LiveFrame.trace 推送。
    #[cfg(windows)]
    #[test]
    fn trace_sampling_buffers_points_when_enabled() {
        if crate::windows_raw::cursor_pos().is_none() {
            return; // 无交互桌面环境（部分 CI）跳过，不把环境问题当失败
        }
        let shared = Shared::new(60);
        shared.trace_enabled.store(true, Ordering::Relaxed);
        let live_sink = Arc::new(CollectLiveSink::default());
        shared.set_live_sink(Some(live_sink.clone()));
        let (mut agg, _km) = new_agg();
        agg.trace_shared = Some(shared.clone());
        agg.trace_enabled = true;
        let t0 = Instant::now();
        agg.handle(RawEvent::Move {
            dx: 12,
            dy: 8,
            at: t0,
            cursor: Some((100, 100)),
        });
        // 8ms 内的后续移动在 2 指令快路径直接返回，不会再采点。
        agg.handle(RawEvent::Move {
            dx: 20,
            dy: 20,
            at: t0 + Duration::from_millis(2),
            cursor: Some((120, 120)),
        });
        // 超过 8ms 且带 WM_INPUT 预采坐标：即使滞后处理也保留真实中间坐标，且时间戳单调不回退。
        agg.handle(RawEvent::Move {
            dx: 15,
            dy: 10,
            at: t0 + Duration::from_millis(12),
            cursor: Some((135, 130)),
        });
        assert_eq!(
            agg.trace_batch.len(),
            2,
            "满 8ms 的预采点应保留，8ms 内节流"
        );
        assert_eq!((agg.trace_batch[0].x, agg.trace_batch[0].y), (100, 100));
        assert_eq!((agg.trace_batch[1].x, agg.trace_batch[1].y), (135, 130));
        assert!(agg.trace_batch[1].ts >= agg.trace_batch[0].ts);
        assert!(
            shared.trace_buf.lock().is_empty(),
            "采样热路径不应直接锁 Shared::trace_buf"
        );
        agg.flush(&shared);
        let buf = shared.trace_buf.lock();
        assert_eq!(buf.len(), 2, "flush 后应移入 Shared::trace_buf");
        assert!(buf[0].ts > 0);
        let frames = live_sink.0.lock();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].trace.len(), 2, "LiveFrame.trace 应携带实时轨迹点");
        assert_eq!(frames[0].trace[0], (buf[0].ts, buf[0].x, buf[0].y));
        assert_eq!(frames[0].trace[1], (buf[1].ts, buf[1].x, buf[1].y));
    }

    /// 默认关闭时不能采点（隐私默认值）。
    #[cfg(windows)]
    #[test]
    fn trace_sampling_is_off_by_default() {
        let shared = Shared::new(60);
        let (mut agg, _km) = new_agg();
        agg.trace_shared = Some(shared.clone());
        agg.trace_enabled = false;
        agg.handle(RawEvent::Move {
            dx: 12,
            dy: 8,
            at: Instant::now(),
            cursor: Some((100, 100)),
        });
        agg.flush(&shared);
        assert!(agg.trace_batch.is_empty());
        assert!(shared.trace_buf.lock().is_empty());
    }

    #[test]
    fn idle_heartbeat_sent_at_low_frequency_without_stats_churn() {
        let (mut agg, _km) = new_agg();
        let shared = Shared::new(60);
        let live_sink = Arc::new(CollectLiveSink::default());
        shared.set_live_sink(Some(live_sink.clone()));

        agg.flush(&shared);
        assert!(live_sink.0.lock().is_empty());
        std::thread::sleep(Duration::from_millis(1050));
        agg.flush(&shared);
        let frames = live_sink.0.lock();
        assert_eq!(frames.len(), 1, "空闲满 1s 应发一个心跳帧");
        assert!(frames[0].keys.is_empty());
        assert!(frames[0].clicks == [0; 5]);
        drop(frames);
        agg.flush(&shared);
        assert_eq!(live_sink.0.lock().len(), 1, "心跳间隔内不重复发帧");
    }

    #[test]
    fn clock_anchor_maps_monotonic_instants_and_keeps_continuity_on_refresh() {
        let (mut agg, _km) = new_agg();
        let base = agg.mono_anchor;
        agg.epoch_anchor_ms = 1_000_000;
        assert_eq!(agg.ts_ms_at(base + Duration::from_millis(123)), 1_000_123);
        assert_eq!(agg.ts_ms_at(base - Duration::from_millis(50)), 999_950);
        // 刷新锚点后，同一单调时刻映射到的 epoch 毫秒保持连续。
        agg.mono_anchor = base + Duration::from_millis(500);
        agg.epoch_anchor_ms = 1_000_500;
        assert_eq!(agg.ts_ms_at(base + Duration::from_millis(550)), 1_000_550);
        assert_eq!(agg.ts_ms_at(base + Duration::from_millis(123)), 1_000_123);
    }

    /// 采集瞬间标记为 blocked（暂停/敏感前台）的事件必须直接丢弃；聚合器不再事后查前台。
    #[test]
    fn blocked_capture_events_are_dropped_authoritatively() {
        let shared = Shared::new(60);
        let (mut agg, km) = new_agg();
        agg.trace_shared = Some(shared.clone());
        agg.trace_enabled = true;
        let id = key_id(&km, 0x11, false);
        let t0 = Instant::now();
        agg.handle_captured(CapturedEvent::new(
            RawEvent::Key {
                key_id: Some(id),
                down: true,
                at: t0,
                unmapped: None,
            },
            true,
        ));
        agg.handle_captured(CapturedEvent::new(
            RawEvent::Move {
                dx: 100,
                dy: 100,
                at: t0,
                cursor: Some((500, 400)),
            },
            true,
        ));
        assert_eq!(agg.events, 0);
        assert_eq!(agg.key_events, 0);
        assert!(agg.pressed.is_empty());
        assert!(agg.trace_batch.is_empty(), "敏感/暂停期间不能采轨迹点");
        assert!(shared.trace_buf.lock().is_empty());

        // 采集瞬间未屏蔽的事件，即使稍后处理也必须按原标记计入（不事后改判）。
        agg.handle_captured(CapturedEvent::new(
            RawEvent::Move {
                dx: 10,
                dy: 5,
                at: t0 + Duration::from_millis(10),
                cursor: Some((510, 405)),
            },
            false,
        ));
        assert_eq!(agg.events, 1);
        assert_eq!(agg.trace_batch.len(), 1);
        assert_eq!(agg.move_px, (10.0f64).hypot(5.0));
    }

    #[cfg(windows)]
    #[test]
    fn app_id_tagging_prevents_cross_window_hold_and_pair_attribution() {
        let (mut agg, km) = new_agg();
        let alpha = foreground::register_test_app("alpha.exe", r"C:\Test\Alpha.exe");
        let beta = foreground::register_test_app("beta.exe", r"C:\Test\Beta.exe");
        assert_ne!(alpha, 0);
        assert_ne!(beta, 0);
        let x = key_id(&km, 0x2d, false); // X
        let y = key_id(&km, 0x15, false); // Y
        let z = key_id(&km, 0x2c, false); // Z
        let t0 = Instant::now();

        // alpha 按下 X，随后 Y 形成同应用有向对；X 在 beta 窗口内抬起，按住时长仍归 alpha。
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Key {
                key_id: Some(x),
                down: true,
                at: t0,
                unmapped: None,
            },
            false,
            alpha,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Key {
                key_id: Some(y),
                down: true,
                at: t0 + Duration::from_millis(20),
                unmapped: None,
            },
            false,
            alpha,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Key {
                key_id: Some(x),
                down: false,
                at: t0 + Duration::from_millis(120),
                unmapped: None,
            },
            false,
            beta,
        ));
        // beta 的输入只能归 beta，且不继承 alpha 的相邻输入。
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Key {
                key_id: Some(z),
                down: true,
                at: t0 + Duration::from_millis(130),
                unmapped: None,
            },
            false,
            beta,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Button {
                btn: MouseBtn::Left,
                down: true,
                at: t0 + Duration::from_millis(140),
            },
            false,
            beta,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Wheel {
                delta: 120,
                at: t0 + Duration::from_millis(150),
            },
            false,
            beta,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Wheel {
                delta: -120,
                at: t0 + Duration::from_millis(160),
            },
            false,
            beta,
        ));
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::PadButton {
                index: 1,
                at: t0 + Duration::from_millis(170),
            },
            false,
            beta,
        ));
        // 移动只计入 beta；把速度窗口起始点拨早，flush 应结算 beta 的峰值。
        agg.handle_captured(CapturedEvent::with_app(
            RawEvent::Move {
                dx: 120,
                dy: 0,
                at: t0 + Duration::from_millis(180),
                cursor: None,
            },
            false,
            beta,
        ));
        agg.speed_window_start = Instant::now() - Duration::from_millis(200);
        agg.flush(&Shared::new(60));

        let a = agg.bucket.apps.get("alpha.exe").expect("alpha usage");
        let b = agg.bucket.apps.get("beta.exe").expect("beta usage");
        assert_eq!(a.keys, 2);
        assert_eq!(a.key_counts.get(&x), Some(&1));
        assert_eq!(a.key_counts.get(&y), Some(&1));
        assert_eq!(a.hold_sum.get(&x), Some(&120));
        assert_eq!(a.hold_max.get(&x), Some(&120));
        assert!(!a.hold_sum.contains_key(&z));
        let directed = ((x as u32) << 16) | y as u32;
        assert_eq!(a.directed_pair.get(&directed), Some(&1));
        assert_eq!(a.peak_speed, 0.0);

        assert_eq!(b.keys, 1);
        assert!(b.key_counts.get(&z) == Some(&1));
        assert!(b.hold_sum.is_empty(), "beta 不应拿到 alpha 的按住时长");
        assert!(
            !b.directed_pair.contains_key(&directed),
            "beta 不应与 alpha 的输入成对"
        );
        assert_eq!(
            b.directed_pair
                .get(&(((z as u32) << 16) | MOUSE_TOKEN_BASE as u32)),
            Some(&1),
            "beta 自己的相邻输入仍应有向成对"
        );
        assert_eq!(b.clicks, 1);
        assert_eq!(b.wheel, 2);
        assert_eq!(b.wheel_up, 1);
        assert_eq!(b.wheel_down, 1);
        assert_eq!(b.pad_buttons.get(&1), Some(&1));
        assert!(b.px >= 120.0);
        assert!(b.peak_speed > 0.0);
        agg.record_app_click(1, Some((4, 5)), beta);
        assert_eq!(
            agg.bucket.apps["beta.exe"]
                .click_button_grid
                .get(&(5 * 32 + 4)),
            Some(&[0, 1, 0, 0, 0])
        );
    }
}
