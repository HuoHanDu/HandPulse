//! 桶 payload：zstd(JSON)，只存聚合计数，不存按键顺序/输入内容。

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub const KEY_COUNT: usize = 104;
pub const GAP_BIN_COUNT: usize = 7;

/// 采集进程发现的前台应用元信息；不包含窗口标题，也不含用户输入内容。
///
/// `app_id` 仅在采集 helper 进程内有效，用于把已打标的事件关联回完整路径；
/// 主程序落库时按 `exe_name`（历史 bucket.apps 键）组织，完整路径只存在
/// `app_registry` 表，避免每个桶 payload 重复保存路径。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppMeta {
    pub app_id: u32,
    /// 小写 exe basename（与历史 bucket.apps 键一致）。
    pub exe_name: String,
    /// 完整进程镜像路径；仅在前台统计开启且非敏感/忽略进程时登记。
    pub exe_path: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppUsage {
    pub ms: u64,
    pub keys: u64,
    pub clicks: u64,
    pub wheel: u64,
    /// 滚轮上/下分项；旧数据只有 `wheel` 时为 0，读取侧用 `wheel - up - down` 兼容。
    #[serde(default)]
    pub wheel_up: u64,
    #[serde(default)]
    pub wheel_down: u64,
    pub px: f64,
    /// 100ms 窗口峰值速度（px/s）。
    #[serde(default)]
    pub peak_speed: f64,
    #[serde(default)]
    pub buttons: [u64; 5],
    /// 单键按住时长累计与最大值（毫秒）；键抬起时归因到按下时的应用。
    #[serde(default)]
    pub hold_sum: BTreeMap<u16, u64>,
    #[serde(default)]
    pub hold_max: BTreeMap<u16, u64>,
    #[serde(default)]
    pub key_counts: BTreeMap<u16, u32>,
    /// 手柄标准 17 键按下次数。
    #[serde(default)]
    pub pad_buttons: BTreeMap<u8, u32>,
    #[serde(default)]
    pub pair: BTreeMap<u32, u32>,
    /// 有向相邻输入对：`(prev_token << 16) | cur_token`。
    #[serde(default)]
    pub directed_pair: BTreeMap<u32, u32>,
    #[serde(default)]
    pub pair_gap: BTreeMap<u64, u32>,
    /// 窗口客户区归一化到 32×18 的点击格；index = y*32+x。
    #[serde(default)]
    pub click_grid: BTreeMap<u16, u32>,
    /// 单格按鼠标键拆分的点击次数：index = y*32+x → [左键, 右键, 中键, 侧1, 侧2]。
    #[serde(default)]
    pub click_button_grid: BTreeMap<u16, [u32; 5]>,
    /// 窗口客户区归一化到 32×18 的移动采样格；index = y*32+x。
    #[serde(default)]
    pub move_grid: BTreeMap<u16, u32>,
}

impl AppUsage {
    /// 合并另一段时间/另一个不完整桶的应用统计。
    pub fn merge(&mut self, other: &Self) {
        self.ms = self.ms.saturating_add(other.ms);
        self.keys = self.keys.saturating_add(other.keys);
        self.clicks = self.clicks.saturating_add(other.clicks);
        self.wheel = self.wheel.saturating_add(other.wheel);
        self.wheel_up = self.wheel_up.saturating_add(other.wheel_up);
        self.wheel_down = self.wheel_down.saturating_add(other.wheel_down);
        self.px += other.px;
        self.peak_speed = self.peak_speed.max(other.peak_speed);
        for (i, count) in other.buttons.iter().enumerate() {
            self.buttons[i] = self.buttons[i].saturating_add(*count);
        }
        for (id, hold) in &other.hold_sum {
            let entry = self.hold_sum.entry(*id).or_default();
            *entry = entry.saturating_add(*hold);
        }
        for (id, hold) in &other.hold_max {
            let entry = self.hold_max.entry(*id).or_default();
            *entry = (*entry).max(*hold);
        }
        for (id, count) in &other.key_counts {
            let entry = self.key_counts.entry(*id).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (id, count) in &other.pad_buttons {
            let entry = self.pad_buttons.entry(*id).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (pair, count) in &other.pair {
            let entry = self.pair.entry(*pair).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (pair, count) in &other.directed_pair {
            let entry = self.directed_pair.entry(*pair).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (key, count) in &other.pair_gap {
            let entry = self.pair_gap.entry(*key).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (cell, count) in &other.click_grid {
            let entry = self.click_grid.entry(*cell).or_default();
            *entry = entry.saturating_add(*count);
        }
        for (cell, counts) in &other.click_button_grid {
            let entry = self.click_button_grid.entry(*cell).or_default();
            for (i, count) in counts.iter().enumerate() {
                entry[i] = entry[i].saturating_add(*count);
            }
        }
        for (cell, count) in &other.move_grid {
            let entry = self.move_grid.entry(*cell).or_default();
            *entry = entry.saturating_add(*count);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KbPayload {
    pub v: u8,
    /// 本次启动的会话 id；用于区分“重放同一个桶”和“同一分钟的新不完整桶”。
    #[serde(default)]
    pub session: u64,
    /// key_id -> 次数
    pub k: BTreeMap<u16, u32>,
    pub hold_sum: BTreeMap<u16, u64>,
    pub hold_max: BTreeMap<u16, u64>,
    pub chord: u64,
    pub gap: [u32; 5],
    pub streak_ms: u64,
    /// 键位首次/最近出现（本地 unix 秒，附加字段，服务 get_key_stats）
    #[serde(default)]
    pub first: BTreeMap<u16, i64>,
    #[serde(default)]
    pub last: BTreeMap<u16, i64>,
    /// 无序输入对统计：低 16 位 / 高 16 位各一个 token；不保存方向。
    #[serde(default)]
    pub pair: BTreeMap<u32, u32>,
    /// (pair << 3 | gap_bin) -> 次数；只保存间隔区间，不保存时间戳。
    #[serde(default)]
    pub pair_gap: BTreeMap<u64, u32>,
    /// 前台 exe basename -> 聚合时长/操作量；不保存窗口标题。
    #[serde(default)]
    pub apps: BTreeMap<String, AppUsage>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MousePayload {
    pub v: u8,
    #[serde(default)]
    pub session: u64,
    /// left/right/middle/side1/side2
    pub cl: [u64; 5],
    pub wh: [u64; 2],
    pub px: f64,
    /// 固定 96 DPI 估算：px * 2.54 / 96
    pub cm: u64,
    pub vmax: f64,
    pub fast: u64,
    /// "x,y" -> count（点击）
    pub grid: BTreeMap<String, u32>,
    /// "x,y" -> count（移动采样，50ms 一次）
    #[serde(default)]
    pub mgrid: BTreeMap<String, u32>,
}

impl Default for MousePayload {
    fn default() -> Self {
        Self {
            v: 1,
            session: 0,
            cl: [0; 5],
            wh: [0; 2],
            px: 0.0,
            cm: 0,
            vmax: 0.0,
            fast: 0,
            grid: BTreeMap::new(),
            mgrid: BTreeMap::new(),
        }
    }
}

impl KbPayload {
    pub fn actions(&self) -> u64 {
        self.k.values().map(|v| *v as u64).sum()
    }

    pub fn keys(&self) -> u64 {
        self.k.values().map(|v| *v as u64).sum()
    }

    /// 同一分钟内正常关闭→重开→再关闭会生成两个不完整桶；
    /// 合并 payload，避免桶行被后者覆盖而“回档”。
    pub fn merge(&mut self, other: &Self) {
        self.v = self.v.max(other.v);
        self.session = other.session;
        for (id, count) in &other.k {
            *self.k.entry(*id).or_default() += *count;
        }
        for (id, hold) in &other.hold_sum {
            *self.hold_sum.entry(*id).or_default() += *hold;
        }
        for (id, hold) in &other.hold_max {
            let entry = self.hold_max.entry(*id).or_default();
            *entry = (*entry).max(*hold);
        }
        self.chord += other.chord;
        for (a, b) in self.gap.iter_mut().zip(other.gap.iter()) {
            *a = a.saturating_add(*b);
        }
        self.streak_ms = self.streak_ms.max(other.streak_ms);
        for (id, ts) in &other.first {
            let entry = self.first.entry(*id).or_insert(*ts);
            *entry = (*entry).min(*ts);
        }
        for (id, ts) in &other.last {
            let entry = self.last.entry(*id).or_insert(*ts);
            *entry = (*entry).max(*ts);
        }
        for (pair, count) in &other.pair {
            *self.pair.entry(*pair).or_default() += *count;
        }
        for (key, count) in &other.pair_gap {
            *self.pair_gap.entry(*key).or_default() += *count;
        }
        for (name, usage) in &other.apps {
            let entry = self.apps.entry(name.clone()).or_default();
            entry.merge(usage);
        }
    }
}

impl MousePayload {
    pub fn actions(&self) -> u64 {
        self.cl.iter().sum()
    }

    pub fn clicks(&self) -> u64 {
        self.cl.iter().sum()
    }

    /// 同 KbPayload::merge：同一分钟的不完整桶合并，而不是覆盖。
    pub fn merge(&mut self, other: &Self) {
        self.v = self.v.max(other.v);
        self.session = other.session;
        for (a, b) in self.cl.iter_mut().zip(other.cl.iter()) {
            *a = a.saturating_add(*b);
        }
        for (a, b) in self.wh.iter_mut().zip(other.wh.iter()) {
            *a = a.saturating_add(*b);
        }
        self.px += other.px;
        self.cm = self.cm.saturating_add(other.cm);
        self.vmax = self.vmax.max(other.vmax);
        self.fast = self.fast.saturating_add(other.fast);
        for (cell, count) in &other.grid {
            *self.grid.entry(cell.clone()).or_default() += *count;
        }
        for (cell, count) in &other.mgrid {
            *self.mgrid.entry(cell.clone()).or_default() += *count;
        }
    }
}

pub fn px_to_cm(px: f64) -> u64 {
    (px * 2.54 / 96.0).round() as u64
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PadPayload {
    pub v: u8,
    #[serde(default)]
    pub session: u64,
    /// 标准 17 键的按下次数：A/B/X/Y/LB/RB/LT/RT/Back/Start/LS/RS/Up/Down/Left/Right/Home
    pub buttons: BTreeMap<u8, u32>,
}

impl PadPayload {
    pub fn actions(&self) -> u64 {
        self.buttons.values().map(|v| *v as u64).sum()
    }

    pub fn merge(&mut self, other: &Self) {
        self.v = self.v.max(other.v);
        self.session = other.session;
        for (id, count) in &other.buttons {
            *self.buttons.entry(*id).or_default() += *count;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Kb,
    Mouse,
    Pad,
}

impl Device {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Kb => "kb",
            Self::Mouse => "mouse",
            Self::Pad => "pad",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PersistBucket {
    pub ts: i64,
    pub granularity: u32,
    pub device: Device,
    pub actions: u64,
    pub payload: Vec<u8>,
}

impl PersistBucket {
    pub fn new(ts: i64, granularity: u32, device: Device, actions: u64, payload: Vec<u8>) -> Self {
        Self {
            ts,
            granularity,
            device,
            actions,
            payload,
        }
    }
}

/// 当前未关闭桶；查询 `today` 时补上它，避免和 DB 重复。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CurrentBucket {
    pub ts: i64,
    pub granularity: u32,
    pub kb: KbPayload,
    pub mouse: MousePayload,
}

/// 单桶解压后的最大允许体积（16 MiB），防止恶意/损坏 zstd 流造成 OOM。
const MAX_DECODED_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(value).context("payload JSON 序列化失败")?;
    zstd::stream::encode_all(&json[..], 3).context("payload zstd 压缩失败")
}

pub fn decode<T: for<'de> Deserialize<'de>>(blob: &[u8]) -> Result<T> {
    use std::io::Read;

    let decoder = zstd::stream::read::Decoder::new(blob).context("payload zstd 解压初始化失败")?;
    let mut json = Vec::new();
    decoder
        .take((MAX_DECODED_PAYLOAD_BYTES + 1) as u64)
        .read_to_end(&mut json)
        .context("payload zstd 解压失败")?;
    if json.len() > MAX_DECODED_PAYLOAD_BYTES {
        anyhow::bail!("payload zstd 解压体积超过上限（>{MAX_DECODED_PAYLOAD_BYTES} 字节）");
    }
    serde_json::from_slice(&json).context("payload JSON 反序列化失败")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_usage_new_fields_roundtrip_and_merge() {
        let mut left = AppUsage {
            ms: 1000,
            keys: 2,
            wheel: 3,
            wheel_up: 2,
            wheel_down: 1,
            peak_speed: 120.5,
            ..Default::default()
        };
        left.hold_sum.insert(30, 150);
        left.hold_max.insert(30, 150);
        left.pad_buttons.insert(0, 1);
        left.directed_pair.insert((1 << 16) | 2, 1);
        left.click_button_grid.insert(42, [2, 0, 1, 0, 0]);

        let blob = encode(&left).unwrap();
        let decoded: AppUsage = decode(&blob).unwrap();
        assert_eq!(decoded, left);

        let mut right = AppUsage {
            wheel: 4,
            wheel_up: 1,
            wheel_down: 3,
            peak_speed: 300.0,
            ..Default::default()
        };
        right.hold_sum.insert(30, 50);
        right.hold_max.insert(30, 70);
        right.pad_buttons.insert(0, 2);
        right.directed_pair.insert((1 << 16) | 2, 2);
        right.click_button_grid.insert(42, [0, 3, 0, 1, 0]);
        left.merge(&right);
        assert_eq!(left.wheel, 7);
        assert_eq!(left.wheel_up, 3);
        assert_eq!(left.wheel_down, 4);
        assert_eq!(left.peak_speed, 300.0);
        assert_eq!(left.hold_sum[&30], 200);
        assert_eq!(left.hold_max[&30], 150);
        assert_eq!(left.pad_buttons[&0], 3);
        assert_eq!(left.directed_pair[&((1 << 16) | 2)], 3);
        assert_eq!(left.click_button_grid[&42], [2, 3, 1, 1, 0]);
    }
}
