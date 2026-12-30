//! 历史查询：优先读预聚合表；只有鼠标分项/峰值等必要字段才解 payload。

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Result, anyhow};
use chrono::{Datelike, Duration as ChronoDuration, Local, NaiveDate, TimeZone, Timelike};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use super::Db;
use super::payload::{
    AppUsage, CurrentBucket, GAP_BIN_COUNT, KbPayload, MousePayload, PadPayload, decode, px_to_cm,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    Session,
    Today,
    Last24h,
    Week,
    Month,
}

impl Range {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "session" => Ok(Self::Session),
            "today" => Ok(Self::Today),
            "week" => Ok(Self::Week),
            "month" => Ok(Self::Month),
            "24h" => Ok(Self::Last24h),
            other => Err(anyhow!("非法时间范围: {other}")),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LiveKey {
    pub key_id: u16,
    pub count: u64,
    pub hold_sum: u64,
    pub hold_max: u64,
    pub first_min: u32,
    pub last_min: u32,
}

#[derive(Clone, Debug, Default)]
pub struct LiveSnapshot {
    pub keys: Vec<LiveKey>,
    pub clicks: [u64; 5],
    pub wheel: [u64; 2],
    pub move_px: f64,
    pub peak_speed: f64,
    pub grid: Vec<(u8, u8, u32)>,
    pub move_grid: Vec<(u8, u8, u32)>,
    pub pad_counts: Vec<u64>,
    pub current: Option<CurrentBucket>,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub actions: u64,
    pub keys: u64,
    pub clicks: u64,
    pub move_km: f64,
    pub active_seconds: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyStat {
    pub key_id: u16,
    pub label: String,
    pub count: u64,
    pub ratio: f64,
    pub hold_avg_ms: u64,
    pub hold_max_ms: u64,
    pub first_ts: u32,
    pub last_ts: u32,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClickBreakdown {
    pub left: u64,
    pub right: u64,
    pub middle: u64,
    pub side1: u64,
    pub side2: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MouseStats {
    pub clicks: ClickBreakdown,
    pub wheel: [u64; 2],
    pub peak_speed: f64,
    pub move_km: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppStat {
    pub name: String,
    pub exe_path: Option<String>,
    pub seconds: u64,
    pub keys: u64,
    pub clicks: u64,
    pub wheel: u64,
    pub wheel_up: u64,
    pub wheel_down: u64,
    pub peak_speed: f64,
    pub move_px: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppSessionStat {
    pub id: i64,
    pub start_ts: i64,
    pub end_ts: i64,
    pub active_ms: u64,
    pub keys: u64,
    pub clicks: u64,
    pub move_px: f64,
    pub peak_speed: f64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AppDetail {
    pub name: String,
    pub exe_path: Option<String>,
    pub seconds: u64,
    pub keys: u64,
    pub clicks: u64,
    pub wheel: u64,
    pub wheel_up: u64,
    pub wheel_down: u64,
    pub move_px: f64,
    pub peak_speed: f64,
    pub hold_avg_ms: u64,
    pub hold_max_ms: u64,
    pub buttons: [u64; 5],
    pub key_stats: Vec<KeyStat>,
    pub pairs: Vec<PairStat>,
    pub directed_pairs: Vec<PairStat>,
    pub pad_buttons: Vec<(u8, u32)>,
    pub gap_hist: Vec<u32>,
    pub ad_fast: u32,
    pub ad_total: u32,
    pub click_grid: Vec<GridCell>,
    pub click_button_grid: Vec<GridButtonCell>,
    pub move_grid: Vec<GridCell>,
    pub sessions: Vec<AppSessionStat>,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PatternStats {
    pub pairs: Vec<PairStat>,
    pub total: u64,
    pub ad_fast: u64,
    pub ad_total: u64,
    pub gap_hist: [u64; GAP_BIN_COUNT],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairStat {
    pub a: String,
    pub b: String,
    pub count: u64,
    pub fast_count: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketPoint {
    pub ts: i64,
    pub actions: u64,
    pub keys: u64,
    pub clicks: u64,
    pub move_px: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Histogram {
    pub dim: String,
    pub items: Vec<HistItem>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistItem {
    pub label: String,
    pub value: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Heatmap {
    pub r#type: String,
    pub cells: Vec<HeatCell>,
    pub max: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeatCell {
    pub x: i64,
    pub y: i64,
    pub v: f64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GridCell {
    pub x: i64,
    pub y: i64,
    pub v: u64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GridButtonCell {
    pub x: i64,
    pub y: i64,
    /// [左键, 右键, 中键, 侧键1, 侧键2]
    pub counts: [u64; 5],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRow {
    pub ts: i64,
    pub label: String,
    pub actions: u64,
    pub keys: u64,
    pub clicks: u64,
    pub move_cm: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailPage {
    pub rows: Vec<DetailRow>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub gran_label: String,
}

struct Bounds {
    start_ts: i64,
    end_ts: i64,
    start_day: String,
    end_day: String,
}

fn now_local() -> chrono::DateTime<Local> {
    Local::now()
}

fn day_start(d: NaiveDate) -> i64 {
    d.and_hms_opt(0, 0, 0)
        .and_then(|dt| {
            let mapped = dt.and_local_timezone(Local);
            mapped.earliest().or_else(|| mapped.latest())
        })
        .map(|dt| dt.timestamp())
        .unwrap_or_else(|| Local::now().timestamp())
}

fn local_hour_start(ts: i64) -> i64 {
    let dt = Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(now_local);
    dt.date_naive()
        .and_hms_opt(dt.hour(), 0, 0)
        .and_then(|d| {
            let mapped = d.and_local_timezone(Local);
            mapped.earliest().or_else(|| mapped.latest())
        })
        .map(|d| d.timestamp())
        .unwrap_or(ts)
}

fn bounds(range: Range) -> Result<Bounds> {
    let now = now_local();
    let today = now.date_naive();
    let end_ts = now.timestamp() + 1;
    let (start_date, end_date) = match range {
        Range::Session => return Err(anyhow!("session 不读数据库")),
        Range::Today => (today, today),
        Range::Week => (today - ChronoDuration::days(6), today),
        Range::Month => (today - ChronoDuration::days(29), today),
        Range::Last24h => (today - ChronoDuration::days(1), today),
    };
    Ok(Bounds {
        start_ts: if range == Range::Last24h {
            now.timestamp() - 24 * 60 * 60
        } else {
            day_start(start_date)
        },
        end_ts,
        start_day: start_date.format("%Y-%m-%d").to_string(),
        end_day: end_date.format("%Y-%m-%d").to_string(),
    })
}

fn minute_of_day(ts: i64) -> u32 {
    let dt = Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(now_local);
    dt.hour() * 60 + dt.minute()
}

fn weekday_label(ts: i64) -> String {
    let wd = Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(now_local)
        .weekday();
    match wd.num_days_from_monday() {
        0 => "周一".into(),
        1 => "周二".into(),
        2 => "周三".into(),
        3 => "周四".into(),
        4 => "周五".into(),
        5 => "周六".into(),
        _ => "周日".into(),
    }
}

fn weekday_index(ts: i64) -> i64 {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(now_local)
        .weekday()
        .num_days_from_monday() as i64
}

fn current_bucket(live: &LiveSnapshot) -> Option<&CurrentBucket> {
    live.current.as_ref()
}

fn in_range_current(cur: &CurrentBucket, b: &Bounds) -> bool {
    cur.ts >= b.start_ts && cur.ts < b.end_ts
}

fn key_labels(conn: &Connection) -> Result<HashMap<u16, String>> {
    let mut stmt = conn.prepare("SELECT key_id,label FROM key_def WHERE layout='qwerty-104'")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, u16>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, label) = row?;
        out.insert(id, label);
    }
    Ok(out)
}

pub fn summary(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Summary> {
    if range == Range::Session {
        let keys: u64 = live.keys.iter().map(|k| k.count).sum();
        let clicks: u64 = live.clicks.iter().sum();
        return Ok(Summary {
            actions: keys + clicks,
            keys,
            clicks,
            move_km: px_to_cm(live.move_px) as f64 / 100_000.0,
            active_seconds: 0,
        });
    }
    // Today 与 Last24h 共用原始 bucket 表数据源（Today 最多 1440 桶，毫秒级解码），
    // 从数学上保证 [today 00:00, now] ⊆ [now - 24h, now]，杜绝旧库 agg_day 历史漂移导致 今日 > 24H。
    if matches!(range, Range::Today | Range::Last24h) {
        let b = bounds(range)?;
        let conn = db.open_read()?;
        let mut keys = 0u64;
        let mut clicks = 0u64;
        let mut px = 0.0f64;
        let mut active = HashSet::<(i64, u32)>::new();
        let mut stmt = conn
            .prepare("SELECT ts,granularity,device,payload FROM bucket WHERE ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        for row in rows {
            let (ts, granularity, device, blob) = row?;
            match device.as_str() {
                "kb" => {
                    let p: KbPayload = decode(&blob)?;
                    keys += p.keys();
                    if p.actions() > 0 {
                        active.insert((ts, granularity));
                    }
                }
                "mouse" => {
                    let p: MousePayload = decode(&blob)?;
                    clicks += p.clicks();
                    px += p.px;
                    if p.actions() > 0 || p.px > 0.0 {
                        active.insert((ts, granularity));
                    }
                }
                _ => {}
            }
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let k = cur.kb.keys();
            let c = cur.mouse.clicks();
            keys += k;
            clicks += c;
            px += cur.mouse.px;
            if k + c > 0 || cur.mouse.px > 0.0 {
                active.insert((cur.ts, cur.granularity));
            }
        }
        let active_seconds = active.iter().map(|(_, g)| *g as u64).sum();
        return Ok(Summary {
            actions: keys + clicks,
            keys,
            clicks,
            move_km: px_to_cm(px) as f64 / 100_000.0,
            active_seconds,
        });
    }
    let b = bounds(range)?;
    let conn = db.open_read()?;
    let (mut keys, mut clicks, mut move_px): (u64, u64, f64) = conn.query_row(
        "SELECT COALESCE(SUM(keys),0),COALESCE(SUM(clicks),0),COALESCE(SUM(move_px),0)
         FROM agg_day WHERE day BETWEEN ?1 AND ?2",
        [&b.start_day, &b.end_day],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let mut active_seconds: u64 = conn.query_row(
        "SELECT COALESCE(SUM(granularity),0)
         FROM (SELECT DISTINCT ts, granularity FROM bucket
               WHERE ts>=?1 AND ts<?2 AND actions>0)",
        [b.start_ts, b.end_ts],
        |r| r.get(0),
    )?;
    if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
        keys += cur.kb.keys();
        clicks += cur.mouse.clicks();
        move_px += cur.mouse.px;
        if cur.kb.keys() + cur.mouse.clicks() > 0 {
            active_seconds = active_seconds.saturating_add(cur.granularity as u64);
        }
    }
    Ok(Summary {
        actions: keys + clicks,
        keys,
        clicks,
        move_km: px_to_cm(move_px) as f64 / 100_000.0,
        active_seconds,
    })
}

pub fn key_stats(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Vec<KeyStat>> {
    let conn = db.open_read()?;
    let labels = key_labels(&conn)?;
    let mut agg: BTreeMap<u16, (u64, u64, u64, i64, i64)> = BTreeMap::new();

    if matches!(range, Range::Today | Range::Last24h) {
        let b = bounds(range)?;
        return custom_key_stats(db, b.start_ts, b.end_ts, live);
    }

    if range == Range::Session {
        for k in &live.keys {
            agg.insert(
                k.key_id,
                (
                    k.count,
                    k.hold_sum,
                    k.hold_max,
                    k.first_min as i64,
                    k.last_min as i64,
                ),
            );
        }
    } else {
        let b = bounds(range)?;
        let mut stmt = conn.prepare(
            "SELECT key_id,SUM(count),SUM(hold_sum),MAX(hold_max),MIN(first_ts),MAX(last_ts)
             FROM key_day WHERE day BETWEEN ?1 AND ?2 GROUP BY key_id",
        )?;
        let rows = stmt.query_map([&b.start_day, &b.end_day], |r| {
            Ok((
                r.get::<_, u16>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, u64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for row in rows {
            let (id, count, hold_sum, hold_max, first, last) = row?;
            let e = agg.entry(id).or_insert((0, 0, 0, i64::MAX, i64::MIN));
            e.0 += count;
            e.1 += hold_sum;
            e.2 = e.2.max(hold_max);
            e.3 = e.3.min(first);
            e.4 = e.4.max(last);
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            for (id, count) in &cur.kb.k {
                let e = agg.entry(*id).or_insert((0, 0, 0, i64::MAX, i64::MIN));
                e.0 += *count as u64;
                e.1 += cur.kb.hold_sum.get(id).copied().unwrap_or(0);
                e.2 = e.2.max(cur.kb.hold_max.get(id).copied().unwrap_or(0));
                e.3 = e.3.min(*cur.kb.first.get(id).unwrap_or(&cur.ts));
                e.4 = e.4.max(*cur.kb.last.get(id).unwrap_or(&cur.ts));
            }
        }
    }

    let total: u64 = agg.values().map(|v| v.0).sum();
    let mut out = Vec::new();
    for id in 0..super::payload::KEY_COUNT as u16 {
        let label = labels.get(&id).cloned().unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let (count, hold_sum, hold_max, first, last) =
            agg.get(&id).copied().unwrap_or((0, 0, 0, 0, 0));
        let (first_ts, last_ts) = if range == Range::Session {
            (first.max(0) as u32, last.max(0) as u32)
        } else {
            (
                if first > 0 { minute_of_day(first) } else { 0 },
                if last > 0 { minute_of_day(last) } else { 0 },
            )
        };
        out.push(KeyStat {
            key_id: id,
            label,
            count,
            ratio: if total > 0 {
                count as f64 / total as f64
            } else {
                0.0
            },
            hold_avg_ms: hold_sum.checked_div(count).unwrap_or(0),
            hold_max_ms: hold_max,
            first_ts,
            last_ts,
        });
    }
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    Ok(out)
}

pub fn mouse_stats(db: &Db, range: Range, live: &LiveSnapshot) -> Result<MouseStats> {
    if range == Range::Session {
        return Ok(mouse_from(
            live.clicks,
            live.wheel,
            live.move_px,
            live.peak_speed,
        ));
    }
    if matches!(range, Range::Today | Range::Last24h) {
        let b = bounds(range)?;
        return custom_mouse_stats(db, b.start_ts, b.end_ts, live);
    }
    let b = bounds(range)?;
    let conn = db.open_read()?;
    let (left, right, middle, side1, side2, wheel_up, wheel_down, mut peak): (
        u64,
        u64,
        u64,
        u64,
        u64,
        u64,
        u64,
        f64,
    ) = conn.query_row(
        "SELECT COALESCE(SUM(left),0),COALESCE(SUM(right),0),COALESCE(SUM(middle),0),
                COALESCE(SUM(side1),0),COALESCE(SUM(side2),0),
                COALESCE(SUM(wheel_up),0),COALESCE(SUM(wheel_down),0),
                COALESCE(MAX(peak_speed),0)
         FROM agg_mouse_day WHERE day BETWEEN ?1 AND ?2",
        [&b.start_day, &b.end_day],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        },
    )?;
    let mut clicks = [left, right, middle, side1, side2];
    let mut wheel = [wheel_up, wheel_down];
    let (db_px,): (f64,) = conn.query_row(
        "SELECT COALESCE(SUM(move_px),0) FROM agg_day WHERE day BETWEEN ?1 AND ?2",
        [&b.start_day, &b.end_day],
        |r| Ok((r.get(0)?,)),
    )?;
    let mut px = db_px;
    // 旧库/表刚建立时 agg_mouse_day 可能为空：回退到解 payload
    if clicks.iter().all(|v| *v == 0) && wheel == [0, 0] && peak == 0.0 {
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='mouse' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: MousePayload = decode(&row?)?;
            for (i, c) in clicks.iter_mut().enumerate() {
                *c += p.cl[i];
            }
            wheel[0] += p.wh[0];
            wheel[1] += p.wh[1];
            peak = peak.max(p.vmax);
        }
    }
    if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
        for (i, c) in clicks.iter_mut().enumerate() {
            *c += cur.mouse.cl[i];
        }
        wheel[0] += cur.mouse.wh[0];
        wheel[1] += cur.mouse.wh[1];
        px += cur.mouse.px;
        peak = peak.max(cur.mouse.vmax);
    }
    Ok(mouse_from(clicks, wheel, px, peak))
}

fn mouse_from(clicks: [u64; 5], wheel: [u64; 2], px: f64, peak: f64) -> MouseStats {
    let total = clicks.iter().sum();
    MouseStats {
        clicks: ClickBreakdown {
            left: clicks[0],
            right: clicks[1],
            middle: clicks[2],
            side1: clicks[3],
            side2: clicks[4],
            total,
        },
        wheel,
        peak_speed: peak * 2.54 / 96.0 / 100.0,
        move_km: px_to_cm(px) as f64 / 100_000.0,
    }
}

pub fn buckets(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Vec<BucketPoint>> {
    if range == Range::Session {
        return Ok(Vec::new());
    }
    let b = bounds(range)?;
    let conn = db.open_read()?;
    let mut out: BTreeMap<i64, BucketPoint> = BTreeMap::new();
    match range {
        Range::Today => {
            let mut stmt = conn.prepare(
                "SELECT (ts/60)*60 AS m,
                        SUM(CASE WHEN device='kb' THEN actions ELSE 0 END) AS keys,
                        SUM(CASE WHEN device='mouse' THEN actions ELSE 0 END) AS clicks
                 FROM bucket WHERE ts>=?1 AND ts<?2 GROUP BY m ORDER BY m",
            )?;
            let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, u64>(2)?,
                ))
            })?;
            for row in rows {
                let (m, keys, clicks) = row?;
                let ts = m * 1000;
                out.insert(
                    ts,
                    BucketPoint {
                        ts,
                        actions: keys + clicks,
                        keys,
                        clicks,
                        move_px: 0.0,
                    },
                );
            }
        }
        Range::Last24h => {
            let mut stmt = conn.prepare(
                "SELECT (ts/300)*300 AS m,
                        SUM(CASE WHEN device='kb' THEN actions ELSE 0 END) AS keys,
                        SUM(CASE WHEN device='mouse' THEN actions ELSE 0 END) AS clicks
                 FROM bucket WHERE ts>=?1 AND ts<?2 GROUP BY m ORDER BY m",
            )?;
            let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, u64>(2)?,
                ))
            })?;
            for row in rows {
                let (m, keys, clicks) = row?;
                let ts = m * 1000;
                out.insert(
                    ts,
                    BucketPoint {
                        ts,
                        actions: keys + clicks,
                        keys,
                        clicks,
                        move_px: 0.0,
                    },
                );
            }
        }
        Range::Week => {
            let mut stmt = conn.prepare(
                "SELECT ts,actions,keys,clicks,move_px FROM agg_hour WHERE ts>=?1 AND ts<?2 ORDER BY ts",
            )?;
            let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                Ok(BucketPoint {
                    ts: r.get::<_, i64>(0)? * 1000,
                    actions: r.get::<_, u64>(1)?,
                    keys: r.get::<_, u64>(2)?,
                    clicks: r.get::<_, u64>(3)?,
                    move_px: r.get::<_, f64>(4)?,
                })
            })?;
            for row in rows {
                let p = row?;
                out.insert(p.ts, p);
            }
        }
        Range::Month => {
            let mut stmt = conn.prepare(
                "SELECT day,actions,keys,clicks,move_px FROM agg_day WHERE day BETWEEN ?1 AND ?2 ORDER BY day",
            )?;
            let rows = stmt.query_map([&b.start_day, &b.end_day], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, u64>(2)?,
                    r.get::<_, u64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            })?;
            for row in rows {
                let (day, actions, keys, clicks, move_px) = row?;
                let ts = parse_day(&day) * 1000;
                out.insert(
                    ts,
                    BucketPoint {
                        ts,
                        actions,
                        keys,
                        clicks,
                        move_px,
                    },
                );
            }
        }
        Range::Session => {}
    }
    if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
        let period = match range {
            Range::Today => (cur.ts / 60) * 60,
            Range::Week => local_hour_start(cur.ts),
            Range::Month => day_start(
                Local
                    .timestamp_opt(cur.ts, 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .date_naive(),
            ),
            Range::Last24h => (cur.ts / 300) * 300,
            Range::Session => cur.ts,
        };
        let p = out.entry(period * 1000).or_insert(BucketPoint {
            ts: period * 1000,
            actions: 0,
            keys: 0,
            clicks: 0,
            move_px: 0.0,
        });
        let keys = cur.kb.keys();
        let clicks = cur.mouse.clicks();
        p.keys += keys;
        p.clicks += clicks;
        p.actions += keys + clicks;
        p.move_px += cur.mouse.px;
    }
    Ok(out.into_values().collect())
}

pub fn histogram(db: &Db, range: Range, dim: &str, live: &LiveSnapshot) -> Result<Histogram> {
    match dim {
        "key" | "top20" => {
            let stats = key_stats(db, range, live)?;
            let items = stats
                .into_iter()
                .filter(|s| s.count > 0)
                .take(20)
                .map(|s| HistItem {
                    label: s.label,
                    value: s.count,
                })
                .collect();
            Ok(Histogram {
                dim: "key".into(),
                items,
            })
        }
        "hour" | "hours" => {
            let mut vals = [0u64; 24];
            if range == Range::Last24h {
                let b = bounds(range)?;
                let conn = db.open_read()?;
                let mut stmt = conn.prepare(
                    "SELECT (ts/3600)*3600,SUM(actions) FROM bucket WHERE ts>=?1 AND ts<?2 GROUP BY 1",
                )?;
                let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?))
                })?;
                for row in rows {
                    let (ts, actions) = row?;
                    let h = Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[h] += actions;
                }
                if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
                    let h = Local
                        .timestamp_opt(cur.ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[h] += cur.kb.keys() + cur.mouse.clicks();
                }
                return Ok(Histogram {
                    dim: "hour".into(),
                    items: vals
                        .iter()
                        .enumerate()
                        .map(|(i, v)| HistItem {
                            label: format!("{i:02}"),
                            value: *v,
                        })
                        .collect(),
                });
            }
            if range == Range::Session {
                // session 只给当前小时
                if let Some(cur) = current_bucket(live) {
                    let h = Local
                        .timestamp_opt(cur.ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[h] += cur.kb.keys() + cur.mouse.clicks();
                }
            } else {
                let b = bounds(range)?;
                let conn = db.open_read()?;
                let mut stmt =
                    conn.prepare("SELECT ts,actions FROM agg_hour WHERE ts>=?1 AND ts<?2")?;
                let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?))
                })?;
                for row in rows {
                    let (ts, actions) = row?;
                    let h = Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[h] += actions;
                }
                if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
                    let h = Local
                        .timestamp_opt(cur.ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[h] += cur.kb.keys() + cur.mouse.clicks();
                }
            }
            Ok(Histogram {
                dim: "hour".into(),
                items: vals
                    .iter()
                    .enumerate()
                    .map(|(i, v)| HistItem {
                        label: format!("{i:02}"),
                        value: *v,
                    })
                    .collect(),
            })
        }
        "gap" | "gaps" => {
            let mut vals = [0u64; 5];
            if range == Range::Last24h {
                let b = bounds(range)?;
                let conn = db.open_read()?;
                let mut stmt = conn
                    .prepare("SELECT payload FROM bucket WHERE device='kb' AND ts>=?1 AND ts<?2")?;
                let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
                for row in rows {
                    let p: KbPayload = decode(&row?)?;
                    for (i, v) in p.gap.iter().enumerate() {
                        vals[i] += *v as u64;
                    }
                }
                if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
                    for (i, v) in cur.kb.gap.iter().enumerate() {
                        vals[i] += *v as u64;
                    }
                }
                return Ok(Histogram {
                    dim: "gap".into(),
                    items: ["<50", "50–100", "100–200", "200–500", ">500"]
                        .iter()
                        .enumerate()
                        .map(|(i, label)| HistItem {
                            label: label.to_string(),
                            value: vals[i],
                        })
                        .collect(),
                });
            }
            if range == Range::Session {
                if let Some(cur) = current_bucket(live) {
                    for (i, v) in cur.kb.gap.iter().enumerate() {
                        vals[i] += *v as u64;
                    }
                }
            } else {
                let b = bounds(range)?;
                let conn = db.open_read()?;
                let mut stmt = conn.prepare(
                    "SELECT bin,SUM(count) FROM gap_day WHERE day BETWEEN ?1 AND ?2 GROUP BY bin",
                )?;
                let rows = stmt.query_map([&b.start_day, &b.end_day], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?))
                })?;
                for row in rows {
                    let (bin, count) = row?;
                    if (0..5).contains(&bin) {
                        vals[bin as usize] += count;
                    }
                }
                if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
                    for (i, v) in cur.kb.gap.iter().enumerate() {
                        vals[i] += *v as u64;
                    }
                }
            }
            Ok(Histogram {
                dim: "gap".into(),
                items: ["<50", "50–100", "100–200", "200–500", ">500"]
                    .iter()
                    .enumerate()
                    .map(|(i, label)| HistItem {
                        label: label.to_string(),
                        value: vals[i],
                    })
                    .collect(),
            })
        }
        other => Err(anyhow!("非法直方图维度: {other}")),
    }
}

pub fn heatmap(db: &Db, range: Range, kind: &str, live: &LiveSnapshot) -> Result<Heatmap> {
    match kind {
        "week_hour" | "week" => {
            let b = if range == Range::Session {
                bounds(Range::Today)?
            } else {
                bounds(range)?
            };
            let conn = db.open_read()?;
            let mut vals = [[0f64; 24]; 7];
            if range == Range::Last24h {
                // Last24h 起点通常落在整点中间，直接扫 bucket 避免丢弃首个不完整小时。
                let mut stmt =
                    conn.prepare("SELECT ts,actions FROM bucket WHERE ts>=?1 AND ts<?2")?;
                let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?))
                })?;
                for row in rows {
                    let (ts, actions) = row?;
                    let wd = weekday_index(ts) as usize;
                    let h = Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[wd][h] += actions as f64;
                }
            } else {
                let mut stmt =
                    conn.prepare("SELECT ts,actions FROM agg_hour WHERE ts>=?1 AND ts<?2")?;
                let rows = stmt.query_map([b.start_ts, b.end_ts], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, u64>(1)?))
                })?;
                for row in rows {
                    let (ts, actions) = row?;
                    let wd = weekday_index(ts) as usize;
                    let h = Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour() as usize;
                    vals[wd][h] += actions as f64;
                }
            }
            // 每个 weekday 在范围内出现的天数
            let mut days = [0f64; 7];
            if range != Range::Session {
                let today = now_local().date_naive();
                let back = match range {
                    Range::Today => 0,
                    Range::Week => 6,
                    Range::Month => 29,
                    Range::Last24h => 1,
                    Range::Session => 0,
                };
                let start = today - ChronoDuration::days(back);
                let mut d = start;
                while d <= today {
                    days[d.weekday().num_days_from_monday() as usize] += 1.0;
                    d += ChronoDuration::days(1);
                }
            } else {
                days = [1.0; 7];
            }
            if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
                let wd = weekday_index(cur.ts) as usize;
                let h = Local
                    .timestamp_opt(cur.ts, 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .hour() as usize;
                vals[wd][h] += (cur.kb.keys() + cur.mouse.clicks()) as f64;
            }
            let mut cells = Vec::with_capacity(168);
            let mut max: f64 = 0.0;
            for y in 0..7 {
                for (x, raw) in vals[y].iter().enumerate() {
                    let v = if days[y] > 0.0 {
                        raw / (days[y] * 60.0)
                    } else {
                        0.0
                    };
                    max = max.max(v);
                    cells.push(HeatCell {
                        x: x as i64,
                        y: y as i64,
                        v,
                    });
                }
            }
            Ok(Heatmap {
                r#type: "week_hour".into(),
                cells,
                max,
            })
        }
        "calendar" | "cal" => {
            let conn = db.open_read()?;
            let today = now_local().date_naive();
            let start = today - ChronoDuration::days(370);
            let mut counts: BTreeMap<String, u64> = BTreeMap::new();
            let mut stmt =
                conn.prepare("SELECT day,actions FROM agg_day WHERE day>=?1 AND day<=?2")?;
            let rows = stmt.query_map(
                [
                    start.format("%Y-%m-%d").to_string(),
                    today.format("%Y-%m-%d").to_string(),
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)),
            )?;
            for row in rows {
                let (day, actions) = row?;
                counts.insert(day, actions);
            }
            if let Some(cur) = current_bucket(live) {
                let d = Local
                    .timestamp_opt(cur.ts, 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .format("%Y-%m-%d")
                    .to_string();
                *counts.entry(d).or_insert(0) += cur.kb.keys() + cur.mouse.clicks();
            }
            let offset = start.weekday().num_days_from_monday() as i64;
            let mut cells = Vec::with_capacity(371);
            let mut max: f64 = 0.0;
            for i in 0..371i64 {
                let d = start + ChronoDuration::days(i);
                let key = d.format("%Y-%m-%d").to_string();
                let v = counts.get(&key).copied().unwrap_or(0) as f64;
                max = max.max(v);
                cells.push(HeatCell {
                    x: (i + offset) / 7,
                    y: (i + offset) % 7,
                    v,
                });
            }
            Ok(Heatmap {
                r#type: "calendar".into(),
                cells,
                max,
            })
        }
        other => Err(anyhow!("非法热力图类型: {other}")),
    }
}

pub fn grid(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Vec<GridCell>> {
    grid_table(db, range, live, "grid_day", &live.grid, false)
}

pub fn move_grid(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Vec<GridCell>> {
    grid_table(db, range, live, "move_grid_day", &live.move_grid, true)
}

fn grid_table(
    db: &Db,
    range: Range,
    live: &LiveSnapshot,
    table: &str,
    session_grid: &[(u8, u8, u32)],
    movement: bool,
) -> Result<Vec<GridCell>> {
    let mut out: BTreeMap<(i64, i64), u64> = BTreeMap::new();
    if range == Range::Last24h {
        let b = bounds(range)?;
        let conn = db.open_read()?;
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='mouse' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: MousePayload = decode(&row?)?;
            let map = if movement { &p.mgrid } else { &p.grid };
            for (k, v) in map {
                if let Some((x, y)) = k.split_once(',')
                    && let (Ok(x), Ok(y)) = (x.parse::<i64>(), y.parse::<i64>())
                {
                    *out.entry((x, y)).or_insert(0) += *v as u64;
                }
            }
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let map = if movement {
                &cur.mouse.mgrid
            } else {
                &cur.mouse.grid
            };
            for (k, v) in map {
                if let Some((x, y)) = k.split_once(',')
                    && let (Ok(x), Ok(y)) = (x.parse::<i64>(), y.parse::<i64>())
                {
                    *out.entry((x, y)).or_insert(0) += *v as u64;
                }
            }
        }
        return Ok(out
            .into_iter()
            .map(|((x, y), v)| GridCell { x, y, v })
            .collect());
    }
    if range == Range::Session {
        for (x, y, v) in session_grid {
            out.insert((*x as i64, *y as i64), *v as u64);
        }
    } else {
        let b = bounds(range)?;
        let conn = db.open_read()?;
        let sql =
            format!("SELECT x,y,SUM(count) FROM {table} WHERE day BETWEEN ?1 AND ?2 GROUP BY x,y");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([&b.start_day, &b.end_day], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, u64>(2)?,
            ))
        })?;
        for row in rows {
            let (x, y, v) = row?;
            out.insert((x, y), v);
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let map = if movement {
                &cur.mouse.mgrid
            } else {
                &cur.mouse.grid
            };
            for (k, v) in map {
                if let Some((x, y)) = k.split_once(',')
                    && let (Ok(x), Ok(y)) = (x.parse::<i64>(), y.parse::<i64>())
                {
                    *out.entry((x, y)).or_insert(0) += *v as u64;
                }
            }
        }
    }
    Ok(out
        .into_iter()
        .map(|((x, y), v)| GridCell { x, y, v })
        .collect())
}

pub fn detail(db: &Db, range: Range, page: u32, live: &LiveSnapshot) -> Result<DetailPage> {
    let page_size = 50u32;
    let mut rows: Vec<DetailRow> = Vec::new();
    let b = bounds(range)?;
    if range == Range::Last24h {
        let mut page_data = custom_detail(db, b.start_ts, b.end_ts, page, live)?;
        page_data.gran_label = "每桶 60 秒".into();
        return Ok(page_data);
    }
    if range == Range::Today {
        let conn = db.open_read()?;
        let mut stmt = conn.prepare(
            "SELECT (ts/60)*60 AS m,
                    SUM(CASE WHEN device='kb' THEN actions ELSE 0 END) AS keys,
                    SUM(CASE WHEN device='mouse' THEN actions ELSE 0 END) AS clicks
             FROM bucket WHERE ts>=?1 AND ts<?2 GROUP BY m",
        )?;
        let mut map: BTreeMap<i64, (u64, u64, f64)> = BTreeMap::new();
        let rws = stmt.query_map([b.start_ts, b.end_ts], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
            ))
        })?;
        for row in rws {
            let (m, keys, clicks) = row?;
            map.insert(m, (keys, clicks, 0.0));
        }
        // 移动距离只能从鼠标 payload 解
        let mut stmt = conn
            .prepare("SELECT ts,payload FROM bucket WHERE device='mouse' AND ts>=?1 AND ts<?2")?;
        let mrows = stmt.query_map([b.start_ts, b.end_ts], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
        })?;
        for row in mrows {
            let (ts, blob) = row?;
            let p: MousePayload = decode(&blob).unwrap_or_default();
            let m = (ts / 60) * 60;
            let e = map.entry(m).or_insert((0, 0, 0.0));
            e.2 += p.px;
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let m = (cur.ts / 60) * 60;
            let e = map.entry(m).or_insert((0, 0, 0.0));
            e.0 += cur.kb.keys();
            e.1 += cur.mouse.clicks();
            e.2 += cur.mouse.px;
        }
        rows = map
            .into_iter()
            .filter(|(_, (keys, clicks, px))| keys + clicks > 0 || *px > 0.0)
            .map(|(ts, (keys, clicks, px))| DetailRow {
                ts: ts * 1000,
                label: Local
                    .timestamp_opt(ts, 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .format("%H:%M")
                    .to_string(),
                actions: keys + clicks,
                keys,
                clicks,
                move_cm: px_to_cm(px),
            })
            .collect();
    } else if range == Range::Week {
        let conn = db.open_read()?;
        let mut stmt = conn.prepare(
            "SELECT ts,actions,keys,clicks,move_px FROM agg_hour WHERE ts>=?1 AND ts<?2",
        )?;
        let rws = stmt.query_map([b.start_ts, b.end_ts], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, u64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;
        for row in rws {
            let (ts, actions, keys, clicks, px) = row?;
            if actions == 0 {
                continue;
            }
            rows.push(DetailRow {
                ts: ts * 1000,
                label: format!(
                    "{} {:02}:00",
                    weekday_label(ts),
                    Local
                        .timestamp_opt(ts, 0)
                        .single()
                        .unwrap_or_else(now_local)
                        .hour()
                ),
                actions,
                keys,
                clicks,
                move_cm: px_to_cm(px),
            });
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let hour = local_hour_start(cur.ts);
            let label = format!(
                "{} {:02}:00",
                weekday_label(hour),
                Local
                    .timestamp_opt(hour, 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .hour()
            );
            merge_row(
                &mut rows,
                hour,
                cur.kb.keys(),
                cur.mouse.clicks(),
                cur.mouse.px,
                &label,
            );
        }
    } else if range == Range::Month {
        let conn = db.open_read()?;
        let mut stmt = conn.prepare(
            "SELECT day,actions,keys,clicks,move_px FROM agg_day WHERE day BETWEEN ?1 AND ?2",
        )?;
        let rws = stmt.query_map([&b.start_day, &b.end_day], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, u64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;
        for row in rws {
            let (day, actions, keys, clicks, px) = row?;
            if actions == 0 {
                continue;
            }
            rows.push(DetailRow {
                ts: parse_day(&day) * 1000,
                label: Local
                    .timestamp_opt(parse_day(&day), 0)
                    .single()
                    .unwrap_or_else(now_local)
                    .format("%m/%d")
                    .to_string(),
                actions,
                keys,
                clicks,
                move_cm: px_to_cm(px),
            });
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            let day = Local
                .timestamp_opt(cur.ts, 0)
                .single()
                .unwrap_or_else(now_local)
                .date_naive();
            let ts = day_start(day);
            let label = Local
                .timestamp_opt(ts, 0)
                .single()
                .unwrap_or_else(now_local)
                .format("%m/%d")
                .to_string();
            merge_row(
                &mut rows,
                ts,
                cur.kb.keys(),
                cur.mouse.clicks(),
                cur.mouse.px,
                &label,
            );
        }
    }
    rows.sort_by_key(|b| std::cmp::Reverse(b.ts));
    let total = rows.len() as u64;
    let start = page as usize * page_size as usize;
    let page_rows = rows
        .into_iter()
        .skip(start)
        .take(page_size as usize)
        .collect();
    Ok(DetailPage {
        rows: page_rows,
        total,
        page,
        page_size,
        gran_label: match range {
            Range::Today => "每桶 60 秒".into(),
            Range::Last24h => "每桶 60 秒".into(),
            Range::Week => "每桶 1 小时".into(),
            Range::Month => "每桶 1 天".into(),
            Range::Session => "本次会话".into(),
        },
    })
}

/// 自定义时间范围（秒，end 开区间）的分钟明细；供“数据浏览”页使用。
pub fn custom_detail(
    db: &Db,
    start_ts: i64,
    end_ts: i64,
    page: u32,
    live: &LiveSnapshot,
) -> Result<DetailPage> {
    const PAGE_SIZE: u32 = 50;
    let mut map: BTreeMap<i64, (u64, u64, f64)> = BTreeMap::new();
    if start_ts < end_ts {
        let conn = db.open_read()?;
        let mut stmt = conn.prepare(
            "SELECT ts,device,actions,payload FROM bucket WHERE ts>=?1 AND ts<?2 ORDER BY ts",
        )?;
        let rows = stmt.query_map([start_ts, end_ts], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, Vec<u8>>(3)?,
            ))
        })?;
        for row in rows {
            let (ts, device, actions, payload) = row?;
            let e = map.entry((ts / 60) * 60).or_insert((0, 0, 0.0));
            if device == "mouse" {
                e.1 += actions;
                if let Ok(p) = decode::<MousePayload>(&payload) {
                    e.2 += p.px;
                }
            } else {
                e.0 += actions;
            }
        }
        if let Some(cur) = current_bucket(live).filter(|c| c.ts >= start_ts && c.ts < end_ts) {
            let e = map.entry((cur.ts / 60) * 60).or_insert((0, 0, 0.0));
            e.0 += cur.kb.keys();
            e.1 += cur.mouse.clicks();
            e.2 += cur.mouse.px;
        }
    }

    let multi_day = end_ts - start_ts > 86_400;
    let mut rows: Vec<DetailRow> = map
        .into_iter()
        .filter(|(_, (keys, clicks, px))| *keys + *clicks > 0 || *px > 0.0)
        .map(|(ts, (keys, clicks, px))| {
            let label = Local
                .timestamp_opt(ts, 0)
                .single()
                .unwrap_or_else(now_local)
                .format(if multi_day { "%m/%d %H:%M" } else { "%H:%M" })
                .to_string();
            DetailRow {
                ts: ts * 1000,
                label,
                actions: keys + clicks,
                keys,
                clicks,
                move_cm: px_to_cm(px),
            }
        })
        .collect();
    rows.sort_by_key(|b| std::cmp::Reverse(b.ts));
    let total = rows.len() as u64;
    let start = page as usize * PAGE_SIZE as usize;
    let page_rows = rows
        .into_iter()
        .skip(start)
        .take(PAGE_SIZE as usize)
        .collect();
    Ok(DetailPage {
        rows: page_rows,
        total,
        page,
        page_size: PAGE_SIZE,
        gran_label: "自定义范围 · 每桶 60 秒".into(),
    })
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PadButtonStat {
    pub index: u8,
    pub label: String,
    pub count: u64,
}

#[derive(Clone, Debug, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PadStats {
    pub total: u64,
    pub buttons: Vec<PadButtonStat>,
}

const PAD_LABELS: [&str; 17] = [
    "A", "B", "X", "Y", "LB", "RB", "LT", "RT", "Back", "Start", "LS", "RS", "↑", "↓", "←", "→",
    "Home",
];

/// 自定义范围键盘键位统计：直接解码 bucket payload，并合并落在范围内的当前未关桶。
pub fn custom_key_stats(
    db: &Db,
    start_ts: i64,
    end_ts: i64,
    live: &LiveSnapshot,
) -> Result<Vec<KeyStat>> {
    let conn = db.open_read()?;
    let labels = key_labels(&conn)?;
    let mut agg: BTreeMap<u16, (u64, u64, u64, i64, i64)> = BTreeMap::new();
    if start_ts < end_ts {
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='kb' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([start_ts, end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: KbPayload = decode(&row?)?;
            for (id, count) in &p.k {
                let e = agg.entry(*id).or_insert((0, 0, 0, i64::MAX, i64::MIN));
                e.0 += *count as u64;
                e.1 += p.hold_sum.get(id).copied().unwrap_or(0);
                e.2 = e.2.max(p.hold_max.get(id).copied().unwrap_or(0));
                e.3 = e.3.min(*p.first.get(id).unwrap_or(&start_ts));
                e.4 = e.4.max(*p.last.get(id).unwrap_or(&start_ts));
            }
        }
        if let Some(cur) = current_bucket(live).filter(|c| c.ts >= start_ts && c.ts < end_ts) {
            for (id, count) in &cur.kb.k {
                let e = agg.entry(*id).or_insert((0, 0, 0, i64::MAX, i64::MIN));
                e.0 += *count as u64;
                e.1 += cur.kb.hold_sum.get(id).copied().unwrap_or(0);
                e.2 = e.2.max(cur.kb.hold_max.get(id).copied().unwrap_or(0));
                e.3 = e.3.min(*cur.kb.first.get(id).unwrap_or(&cur.ts));
                e.4 = e.4.max(*cur.kb.last.get(id).unwrap_or(&cur.ts));
            }
        }
    }
    let total: u64 = agg.values().map(|v| v.0).sum();
    let mut out = Vec::new();
    for id in 0..super::payload::KEY_COUNT as u16 {
        let label = labels.get(&id).cloned().unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let (count, hold_sum, hold_max, first, last) =
            agg.get(&id).copied().unwrap_or((0, 0, 0, 0, 0));
        out.push(KeyStat {
            key_id: id,
            label,
            count,
            ratio: 0.0,
            hold_avg_ms: hold_sum.checked_div(count).unwrap_or(0),
            hold_max_ms: hold_max,
            first_ts: if first > 0 { minute_of_day(first) } else { 0 },
            last_ts: if last > 0 { minute_of_day(last) } else { 0 },
        });
    }
    // ratio 需要 total，单独回填，避免上面初始化分支写错。
    for row in &mut out {
        row.ratio = if total > 0 {
            row.count as f64 / total as f64
        } else {
            0.0
        };
    }
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
    Ok(out)
}

/// 自定义范围鼠标统计（含落在范围内的当前未关桶）。
pub fn custom_mouse_stats(
    db: &Db,
    start_ts: i64,
    end_ts: i64,
    live: &LiveSnapshot,
) -> Result<MouseStats> {
    let conn = db.open_read()?;
    let mut clicks = [0u64; 5];
    let mut wheel = [0u64; 2];
    let mut px = 0.0;
    let mut peak: f64 = 0.0;
    if start_ts < end_ts {
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='mouse' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([start_ts, end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: MousePayload = decode(&row?)?;
            for (a, b) in clicks.iter_mut().zip(p.cl.iter()) {
                *a += *b;
            }
            for (a, b) in wheel.iter_mut().zip(p.wh.iter()) {
                *a += *b;
            }
            px += p.px;
            peak = peak.max(p.vmax);
        }
        if let Some(cur) = current_bucket(live).filter(|c| c.ts >= start_ts && c.ts < end_ts) {
            for (a, b) in clicks.iter_mut().zip(cur.mouse.cl.iter()) {
                *a += *b;
            }
            for (a, b) in wheel.iter_mut().zip(cur.mouse.wh.iter()) {
                *a += *b;
            }
            px += cur.mouse.px;
            peak = peak.max(cur.mouse.vmax);
        }
    }
    Ok(mouse_from(clicks, wheel, px, peak))
}

fn pad_stats_from_counts(counts: [u64; 17]) -> PadStats {
    let total = counts.iter().sum();
    let buttons = PAD_LABELS
        .iter()
        .enumerate()
        .map(|(index, label)| PadButtonStat {
            index: index as u8,
            label: (*label).to_string(),
            count: counts[index],
        })
        .collect();
    PadStats { total, buttons }
}

/// 手柄统计：Session 范围直接读实时手柄会话计数，历史范围读 `pad_bucket`。
pub fn pad_stats(db: &Db, range: Range, live: &LiveSnapshot) -> Result<PadStats> {
    if range == Range::Session {
        let mut counts = [0u64; 17];
        for (index, count) in live.pad_counts.iter().enumerate() {
            if let Some(slot) = counts.get_mut(index) {
                *slot = *count;
            }
        }
        return Ok(pad_stats_from_counts(counts));
    }
    let b = bounds(range)?;
    custom_pad_stats(db, b.start_ts, b.end_ts, live)
}

pub fn custom_pad_stats(
    db: &Db,
    start_ts: i64,
    end_ts: i64,
    live: &LiveSnapshot,
) -> Result<PadStats> {
    let _ = live;
    let conn = db.open_read()?;
    let mut counts = [0u64; 17];
    if start_ts < end_ts {
        let mut stmt = conn.prepare("SELECT payload FROM pad_bucket WHERE ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([start_ts, end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: PadPayload = decode(&row?)?;
            for (index, count) in &p.buttons {
                if let Some(slot) = counts.get_mut(*index as usize) {
                    *slot += *count as u64;
                }
            }
        }
    }
    Ok(pad_stats_from_counts(counts))
}

fn merge_row(rows: &mut Vec<DetailRow>, ts: i64, keys: u64, clicks: u64, px: f64, label: &str) {
    if let Some(row) = rows.iter_mut().find(|r| r.ts == ts * 1000) {
        row.keys += keys;
        row.clicks += clicks;
        row.actions += keys + clicks;
        row.move_cm += px_to_cm(px);
        return;
    }
    rows.push(DetailRow {
        ts: ts * 1000,
        label: label.to_string(),
        actions: keys + clicks,
        keys,
        clicks,
        move_cm: px_to_cm(px),
    });
}

fn parse_day(day: &str) -> i64 {
    NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .map(day_start)
        .unwrap_or_else(|| Local::now().timestamp())
}

pub fn app_detail(db: &Db, range: Range, app_name: &str, live: &LiveSnapshot) -> Result<AppDetail> {
    let conn = db.open_read()?;
    let labels = key_labels(&conn)?;
    let app_key = app_name.to_lowercase();
    let mut agg = AppUsage::default();

    let mut add_payload = |p: &KbPayload| {
        if let Some(usage) = p.apps.get(&app_key).or_else(|| p.apps.get(app_name)) {
            agg.merge(usage);
        }
    };

    if range == Range::Session {
        if let Some(cur) = current_bucket(live) {
            add_payload(&cur.kb);
        }
    } else {
        let b = bounds(range)?;
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='kb' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: KbPayload = decode(&row?)?;
            add_payload(&p);
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            add_payload(&cur.kb);
        }
    }

    let exe_path: Option<String> = conn
        .query_row(
            "SELECT exe_path FROM app_registry WHERE app_key=?1",
            [&app_key],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .filter(|p| !p.is_empty());

    let total_keys = agg.keys.max(1) as f64;
    let mut key_stats: Vec<KeyStat> = agg
        .key_counts
        .iter()
        .map(|(key_id, count)| {
            let count_u64 = *count as u64;
            let hold_sum = agg.hold_sum.get(key_id).copied().unwrap_or(0);
            KeyStat {
                key_id: *key_id,
                label: labels
                    .get(key_id)
                    .cloned()
                    .unwrap_or_else(|| format!("#{key_id}")),
                count: count_u64,
                ratio: *count as f64 / total_keys,
                hold_avg_ms: hold_sum.checked_div(count_u64).unwrap_or(0),
                hold_max_ms: agg.hold_max.get(key_id).copied().unwrap_or(0),
                first_ts: 0,
                last_ts: 0,
            }
        })
        .collect();
    key_stats.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));

    let mut pairs: Vec<PairStat> = agg
        .pair
        .iter()
        .map(|(pair, count)| {
            let a = ((pair >> 16) & 0xffff) as u16;
            let b = (pair & 0xffff) as u16;
            let fast = (0..=2u64)
                .map(|bin| {
                    *agg.pair_gap
                        .get(&(((*pair as u64) << 3) | bin))
                        .unwrap_or(&0) as u64
                })
                .sum();
            PairStat {
                a: token_label(a, &labels),
                b: token_label(b, &labels),
                count: *count as u64,
                fast_count: fast,
            }
        })
        .collect();
    pairs.sort_by_key(|p| std::cmp::Reverse(p.count));

    let mut directed_pairs: Vec<PairStat> = agg
        .directed_pair
        .iter()
        .map(|(pair, count)| {
            let a = ((pair >> 16) & 0xffff) as u16;
            let b = (pair & 0xffff) as u16;
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            let unordered = ((lo as u32) << 16) | hi as u32;
            let fast = (0..=2u64)
                .map(|bin| {
                    *agg.pair_gap
                        .get(&((unordered as u64) << 3 | bin))
                        .unwrap_or(&0) as u64
                })
                .sum();
            PairStat {
                a: token_label(a, &labels),
                b: token_label(b, &labels),
                count: *count as u64,
                fast_count: fast,
            }
        })
        .collect();
    directed_pairs.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.a.cmp(&b.a))
            .then_with(|| a.b.cmp(&b.b))
    });

    let mut gap_hist = vec![0u32; GAP_BIN_COUNT];
    for (key, count) in &agg.pair_gap {
        let bin = (*key % 8) as usize;
        if bin < gap_hist.len() {
            gap_hist[bin] += *count;
        }
    }

    let mut ad_fast = 0u32;
    let mut ad_total = 0u32;
    for p in &pairs {
        if (p.a == "A" && p.b == "D") || (p.a == "D" && p.b == "A") {
            ad_total += p.count as u32;
            ad_fast += p.fast_count as u32;
        }
    }

    let to_grid = |cells: &BTreeMap<u16, u32>| -> Vec<GridCell> {
        cells
            .iter()
            .map(|(cell, count)| GridCell {
                x: (cell % 32) as i64,
                y: (cell / 32) as i64,
                v: *count as u64,
            })
            .collect()
    };

    let click_button_grid: Vec<GridButtonCell> = agg
        .click_button_grid
        .iter()
        .map(|(cell, counts)| GridButtonCell {
            x: (cell % 32) as i64,
            y: (cell / 32) as i64,
            counts: [
                counts[0] as u64,
                counts[1] as u64,
                counts[2] as u64,
                counts[3] as u64,
                counts[4] as u64,
            ],
        })
        .collect();

    let hold_total_sum: u64 = agg.hold_sum.values().sum();
    let hold_total_n: u64 = agg
        .hold_sum
        .keys()
        .map(|key| agg.key_counts.get(key).copied().unwrap_or(0) as u64)
        .sum();
    let hold_max_ms = agg.hold_max.values().copied().max().unwrap_or(0);
    let pad_buttons: Vec<(u8, u32)> = agg.pad_buttons.into_iter().collect();

    let mut sessions = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id,start_ts,end_ts,active_ms,keys,clicks,move_px,peak_speed
             FROM app_session WHERE app_key=?1
             ORDER BY start_ts DESC, id DESC LIMIT 20",
        )?;
        let rows = stmt.query_map([&app_key], |r| {
            Ok(AppSessionStat {
                id: r.get(0)?,
                start_ts: r.get(1)?,
                end_ts: r.get(2)?,
                active_ms: r.get::<_, i64>(3)?.max(0) as u64,
                keys: r.get::<_, i64>(4)?.max(0) as u64,
                clicks: r.get::<_, i64>(5)?.max(0) as u64,
                move_px: r.get(6)?,
                peak_speed: r.get(7)?,
            })
        })?;
        for row in rows {
            sessions.push(row?);
        }
    }

    Ok(AppDetail {
        name: app_name.to_string(),
        exe_path,
        seconds: agg.ms / 1000,
        keys: agg.keys,
        clicks: agg.clicks,
        wheel: agg.wheel,
        wheel_up: agg.wheel_up,
        wheel_down: agg.wheel_down,
        move_px: agg.px,
        peak_speed: agg.peak_speed,
        hold_avg_ms: hold_total_sum.checked_div(hold_total_n).unwrap_or(0),
        hold_max_ms,
        buttons: agg.buttons,
        key_stats,
        pairs,
        directed_pairs,
        pad_buttons,
        gap_hist,
        ad_fast,
        ad_total,
        click_grid: to_grid(&agg.click_grid),
        click_button_grid,
        move_grid: to_grid(&agg.move_grid),
        sessions,
    })
}

pub fn app_stats(db: &Db, range: Range, live: &LiveSnapshot) -> Result<Vec<AppStat>> {
    let conn = db.open_read()?;
    let mut registry: HashMap<String, (String, Option<String>)> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT app_key,exe_name,exe_path FROM app_registry")?;
        let rows = stmt.query_map([], |r| {
            let key: String = r.get(0)?;
            let name: String = r.get(1)?;
            let path: String = r.get(2)?;
            Ok((
                key.to_lowercase(),
                (name, (!path.is_empty()).then_some(path)),
            ))
        })?;
        for row in rows {
            let (key, meta) = row?;
            registry.insert(key, meta);
        }
    }
    let mut agg: HashMap<String, AppUsage> = HashMap::new();

    let add = |agg: &mut HashMap<String, AppUsage>, p: &KbPayload| {
        for (name, usage) in &p.apps {
            let key = name.to_lowercase();
            agg.entry(key).or_default().merge(usage);
        }
    };

    if range == Range::Session {
        if let Some(cur) = current_bucket(live) {
            add(&mut agg, &cur.kb);
        }
    } else if matches!(range, Range::Week | Range::Month) {
        // 7d/30d 优先读 app_day，避免在全量 bucket payload 上做 zstd/JSON 解压。
        let b = bounds(range)?;
        let mut stmt = conn.prepare(
            "SELECT app_key,
                    COALESCE(SUM(ms),0),
                    COALESCE(SUM(keys),0),
                    COALESCE(SUM(clicks),0),
                    COALESCE(SUM(wheel_up),0),
                    COALESCE(SUM(wheel_down),0),
                    COALESCE(SUM(move_px),0),
                    COALESCE(MAX(peak_speed),0)
             FROM app_day WHERE day>=?1 AND day<=?2
             GROUP BY app_key",
        )?;
        let rows = stmt.query_map(rusqlite::params![b.start_day, b.end_day], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, f64>(6)?,
                r.get::<_, f64>(7)?,
            ))
        })?;
        for row in rows {
            let (key, ms, keys, clicks, wheel_up, wheel_down, move_px, peak_speed) = row?;
            let up = wheel_up.max(0) as u64;
            let down = wheel_down.max(0) as u64;
            agg.insert(
                key.to_lowercase(),
                AppUsage {
                    ms: ms.max(0) as u64,
                    keys: keys.max(0) as u64,
                    clicks: clicks.max(0) as u64,
                    wheel: up.saturating_add(down),
                    wheel_up: up,
                    wheel_down: down,
                    px: move_px,
                    peak_speed,
                    ..AppUsage::default()
                },
            );
        }
        // 当天尚未关闭的当前桶不在 app_day 中，补上这最后一段实时增量。
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            add(&mut agg, &cur.kb);
        }
    } else {
        let b = bounds(range)?;
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='kb' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: KbPayload = decode(&row?)?;
            add(&mut agg, &p);
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            add(&mut agg, &cur.kb);
        }
    }

    let mut out: Vec<AppStat> = agg
        .into_iter()
        .map(|(key, usage)| {
            let (name, exe_path) = registry
                .get(&key)
                .cloned()
                .unwrap_or_else(|| (key.clone(), None));
            AppStat {
                name,
                exe_path,
                seconds: usage.ms / 1000,
                keys: usage.keys,
                clicks: usage.clicks,
                wheel: usage.wheel,
                wheel_up: usage.wheel_up,
                wheel_down: usage.wheel_down,
                peak_speed: usage.peak_speed,
                move_px: usage.px,
            }
        })
        .collect();
    out.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

/// 组合/连键分析：只读取无序 pair 计数和间隔分桶，不读取任何原始事件。
pub fn patterns(db: &Db, range: Range, live: &LiveSnapshot) -> Result<PatternStats> {
    let conn = db.open_read()?;
    let labels = key_labels(&conn)?;
    let mut pairs: HashMap<u32, u64> = HashMap::new();
    let mut pair_gap: HashMap<u64, u64> = HashMap::new();

    let mut add_payload = |p: &KbPayload| {
        for (pair, count) in &p.pair {
            *pairs.entry(*pair).or_default() += *count as u64;
        }
        for (key, count) in &p.pair_gap {
            *pair_gap.entry(*key).or_default() += *count as u64;
        }
    };

    if range == Range::Session {
        if let Some(cur) = current_bucket(live) {
            add_payload(&cur.kb);
        }
    } else {
        let b = bounds(range)?;
        let mut stmt =
            conn.prepare("SELECT payload FROM bucket WHERE device='kb' AND ts>=?1 AND ts<?2")?;
        let rows = stmt.query_map([b.start_ts, b.end_ts], |r| r.get::<_, Vec<u8>>(0))?;
        for row in rows {
            let p: KbPayload = decode(&row?)?;
            add_payload(&p);
        }
        if let Some(cur) = current_bucket(live).filter(|c| in_range_current(c, &b)) {
            add_payload(&cur.kb);
        }
    }

    let mut gap_hist = [0u64; GAP_BIN_COUNT];
    for (key, count) in &pair_gap {
        let bin = (*key & 7) as usize;
        if bin < gap_hist.len() {
            gap_hist[bin] += *count;
        }
    }

    let mut fast_by_pair: HashMap<u32, u64> = HashMap::new();
    for (key, count) in &pair_gap {
        let pair = (*key >> 3) as u32;
        let bin = (*key & 7) as usize;
        if bin <= 2 {
            *fast_by_pair.entry(pair).or_default() += *count;
        }
    }

    let mut out: Vec<PairStat> = pairs
        .iter()
        .map(|(pair, count)| {
            let a = (pair >> 16) as u16;
            let b = (*pair & 0xffff) as u16;
            PairStat {
                a: token_label(a, &labels),
                b: token_label(b, &labels),
                count: *count,
                fast_count: *fast_by_pair.get(pair).unwrap_or(&0),
            }
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.a.cmp(&b.a)));
    out.truncate(12);

    let total = pairs.values().sum();
    let ad_id = |label: &str| {
        labels
            .iter()
            .find_map(|(id, l)| (l == label).then_some(*id))
    };
    let (ad_fast, ad_total) = match (ad_id("A"), ad_id("D")) {
        (Some(a), Some(d)) => {
            let pair = ((a.min(d) as u32) << 16) | a.max(d) as u32;
            (
                *fast_by_pair.get(&pair).unwrap_or(&0),
                *pairs.get(&pair).unwrap_or(&0),
            )
        }
        _ => (0, 0),
    };

    Ok(PatternStats {
        pairs: out,
        total,
        ad_fast,
        ad_total,
        gap_hist,
    })
}

fn token_label(token: u16, labels: &HashMap<u16, String>) -> String {
    if let Some(label) = labels.get(&token) {
        return label.clone();
    }
    match token {
        104 => "左键".into(),
        105 => "右键".into(),
        106 => "中键".into(),
        107 => "侧键1".into(),
        108 => "侧键2".into(),
        _ => format!("#{token}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::payload::{
        Device, KbPayload, MousePayload, PadPayload, PersistBucket, encode,
    };
    use crate::storage::writer::apply_bucket;
    use std::path::PathBuf;

    fn temp_db(tag: &str) -> (Db, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("hp-query-{tag}-{}-{nanos}.db", std::process::id()));
        let db = Db::open(&path).unwrap();
        (db, path)
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    fn kb_bucket(ts: i64, count: u32) -> PersistBucket {
        let mut p = KbPayload::default();
        p.k.insert(51, count);
        p.hold_sum.insert(51, count as u64 * 50);
        p.hold_max.insert(51, 60);
        p.first.insert(51, ts);
        p.last.insert(51, ts + 10);
        p.gap = [1, 2, 3, 4, 5];
        PersistBucket::new(ts, 60, Device::Kb, count as u64, encode(&p).unwrap())
    }

    fn mouse_bucket(ts: i64, clicks: u64) -> PersistBucket {
        let mut p = MousePayload::default();
        p.cl[0] = clicks;
        p.wh = [2, 1];
        p.px = 960.0;
        p.grid.insert("16,9".into(), clicks as u32);
        PersistBucket::new(ts, 60, Device::Mouse, clicks, encode(&p).unwrap())
    }

    fn live_current(ts: i64, keys: u32, clicks: u64) -> LiveSnapshot {
        let mut kb = KbPayload::default();
        if keys > 0 {
            kb.k.insert(51, keys);
            kb.first.insert(51, ts);
            kb.last.insert(51, ts);
        }
        let mut m = MousePayload::default();
        m.cl[0] = clicks;
        LiveSnapshot {
            current: Some(CurrentBucket {
                ts,
                granularity: 60,
                kb,
                mouse: m,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn retention_purge_removes_old_rows() {
        let (db, p) = temp_db("purge");
        let now = Local::now().timestamp();
        let old = now - 40 * 86400;
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(old, 2)).unwrap();
        let before = db
            .open_read()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get::<_, i64>(0))
            .unwrap();
        assert!(before > 0);
        let conn = db.open_write().unwrap();
        crate::storage::purge_tx(&conn, 30).unwrap();
        let after = db
            .open_read()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM bucket", [], |r| r.get::<_, i64>(0))
            .unwrap();
        assert_eq!(after, 0);
        cleanup(&p);
    }

    #[test]
    fn empty_db_all_zero() {
        let (db, p) = temp_db("empty");
        let live = LiveSnapshot::default();
        let s = summary(&db, Range::Today, &live).unwrap();
        assert_eq!((s.actions, s.keys, s.clicks), (0, 0, 0));
        assert_eq!(key_stats(&db, Range::Today, &live).unwrap().len(), 104);
        let d = detail(&db, Range::Today, 0, &live).unwrap();
        assert_eq!(d.total, 0);
        cleanup(&p);
    }

    #[test]
    fn summary_adds_current_bucket_once() {
        let (db, p) = temp_db("summary");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(ts - 60, 3)).unwrap();
        let live = live_current(ts, 2, 0);
        let s = summary(&db, Range::Today, &live).unwrap();
        assert_eq!(s.keys, 5);
        assert_eq!(s.active_seconds, 120);
        // 当前桶落盘后清空 current：仍为 5
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(ts, 2)).unwrap();
        let empty_live = live_current(ts + 60, 0, 0);
        let s2 = summary(&db, Range::Today, &empty_live).unwrap();
        assert_eq!(s2.keys, 5);
        assert_eq!(s2.active_seconds, 120);
        cleanup(&p);
    }

    #[test]
    fn duplicate_partial_bucket_merges_instead_of_rolling_back() {
        let (db, p) = temp_db("duplicate_bucket");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut conn = db.open_write().unwrap();
        apply_bucket(&mut conn, &kb_bucket(ts, 3)).unwrap();
        apply_bucket(&mut conn, &kb_bucket(ts, 2)).unwrap();
        drop(conn);

        let s = summary(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        assert_eq!(s.keys, 5);
        let stats = key_stats(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        assert_eq!(stats.iter().find(|s| s.label == "A").unwrap().count, 5);
        let actions: u64 = db
            .open_read()
            .unwrap()
            .query_row(
                "SELECT actions FROM bucket WHERE ts=?1 AND granularity=60 AND device='kb'",
                [ts],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(actions, 5);
        cleanup(&p);
    }

    #[test]
    fn app_detail_sums_keys_pairs_and_buttons() {
        let (db, p) = temp_db("app_detail");
        let km = handpulse_capture_core::keymap::load();
        let a = km.id_for(0x1e, false).unwrap();
        let d = km.id_for(0x20, false).unwrap();
        let (lo, hi) = if a < d { (a, d) } else { (d, a) };
        let pair = ((lo as u32) << 16) | hi as u32;
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut usage = AppUsage {
            ms: 120_000,
            keys: 3,
            clicks: 4,
            wheel: 2,
            wheel_up: 1,
            wheel_down: 1,
            px: 500.0,
            peak_speed: 777.0,
            buttons: [3, 1, 0, 0, 0],
            ..Default::default()
        };
        usage.key_counts.insert(a, 2);
        usage.key_counts.insert(d, 1);
        usage.hold_sum.insert(a, 300);
        usage.hold_sum.insert(d, 100);
        usage.hold_max.insert(a, 200);
        usage.hold_max.insert(d, 100);
        usage.pad_buttons.insert(2, 5);
        let directed = ((d as u32) << 16) | a as u32;
        usage.directed_pair.insert(directed, 1);
        usage.pair.insert(pair, 3);
        usage.pair_gap.insert(((pair as u64) << 3) | 1, 2);
        usage.pair_gap.insert(((pair as u64) << 3) | 3, 1);
        usage.click_grid.insert(16 * 32 + 9, 4);
        usage.click_button_grid.insert(16 * 32 + 9, [3, 0, 1, 0, 0]);
        usage.move_grid.insert(4 * 32 + 4, 2);
        let mut kb = KbPayload {
            v: 2,
            ..Default::default()
        };
        kb.apps.insert("game.exe".into(), usage);
        let mut conn = db.open_write().unwrap();
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts, 60, Device::Kb, 7, encode(&kb).unwrap()),
        )
        .unwrap();
        conn.execute(
            "UPDATE app_registry SET exe_path=?1 WHERE app_key='game.exe'",
            [r"C:\Games\Game.exe"],
        )
        .unwrap();
        let detail = app_detail(&db, Range::Today, "game.exe", &LiveSnapshot::default()).unwrap();
        assert_eq!(detail.seconds, 120);
        assert_eq!(detail.exe_path.as_deref(), Some(r"C:\Games\Game.exe"));
        assert_eq!(detail.keys, 3);
        assert_eq!(detail.clicks, 4);
        assert_eq!((detail.wheel_up, detail.wheel_down), (1, 1));
        assert_eq!(detail.peak_speed, 777.0);
        assert_eq!(detail.buttons, [3, 1, 0, 0, 0]);
        assert_eq!(detail.key_stats.len(), 2);
        assert_eq!(detail.key_stats[0].count, 2);
        assert_eq!(detail.key_stats[0].hold_avg_ms, 150);
        assert_eq!(detail.key_stats[0].hold_max_ms, 200);
        assert_eq!(detail.key_stats[1].hold_avg_ms, 100);
        assert_eq!(detail.hold_avg_ms, 133);
        assert_eq!(detail.hold_max_ms, 200);
        assert_eq!(detail.pad_buttons, vec![(2, 5)]);
        assert_eq!(detail.pairs.len(), 1);
        assert_eq!(detail.pairs[0].count, 3);
        assert_eq!(detail.pairs[0].fast_count, 2);
        assert_eq!(detail.directed_pairs.len(), 1);
        assert_eq!(detail.directed_pairs[0].a, "D");
        assert_eq!(detail.directed_pairs[0].b, "A");
        assert_eq!(detail.directed_pairs[0].count, 1);
        assert_eq!(detail.directed_pairs[0].fast_count, 2);
        assert_eq!(detail.sessions.len(), 1);
        assert_eq!(detail.sessions[0].active_ms, 120_000);
        assert_eq!(detail.ad_fast, 2);
        assert_eq!(detail.ad_total, 3);
        assert_eq!(detail.gap_hist[1], 2);
        assert_eq!(detail.gap_hist[3], 1);
        assert_eq!(detail.click_grid.len(), 1);
        assert_eq!(detail.click_grid[0].x, 9);
        assert_eq!(detail.click_grid[0].y, 16);
        assert_eq!(detail.click_grid[0].v, 4);
        assert_eq!(detail.click_button_grid.len(), 1);
        assert_eq!(detail.click_button_grid[0].x, 9);
        assert_eq!(detail.click_button_grid[0].y, 16);
        assert_eq!(detail.click_button_grid[0].counts, [3, 0, 1, 0, 0]);
        assert_eq!(detail.move_grid[0].v, 2);
        cleanup(&p);
    }
    #[test]
    fn custom_pad_stats_sums_buttons() {
        let (db, p) = temp_db("custom_pad");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut pad = PadPayload::default();
        pad.buttons.insert(0, 3);
        pad.buttons.insert(12, 2);
        let b = PersistBucket::new(ts, 60, Device::Pad, pad.actions(), encode(&pad).unwrap());
        apply_bucket(&mut db.open_write().unwrap(), &b).unwrap();
        let stats = custom_pad_stats(&db, ts, ts + 60, &LiveSnapshot::default()).unwrap();
        assert_eq!(stats.total, 5);
        assert_eq!(
            stats.buttons.iter().find(|b| b.label == "A").unwrap().count,
            3
        );
        assert_eq!(
            stats.buttons.iter().find(|b| b.label == "↑").unwrap().count,
            2
        );
        cleanup(&p);
    }

    #[test]
    fn custom_detail_merges_kb_and_mouse_in_range() {
        let (db, p) = temp_db("custom_detail");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut conn = db.open_write().unwrap();
        apply_bucket(&mut conn, &kb_bucket(ts, 3)).unwrap();
        apply_bucket(&mut conn, &mouse_bucket(ts, 2)).unwrap();
        drop(conn);
        let page = custom_detail(&db, ts, ts + 60, 0, &LiveSnapshot::default()).unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.rows[0].keys, 3);
        assert_eq!(page.rows[0].clicks, 2);
        assert_eq!(page.rows[0].actions, 5);
        cleanup(&p);
    }

    #[test]
    fn key_stats_labels_and_holds() {
        let (db, p) = temp_db("keys");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(ts, 3)).unwrap();
        let stats = key_stats(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        let a = stats.iter().find(|s| s.label == "A").unwrap();
        assert_eq!(a.count, 3);
        assert_eq!(a.hold_avg_ms, 50);
        assert_eq!(a.hold_max_ms, 60);
        assert!(a.ratio > 0.0);
        // 排序：按次数倒序
        assert_eq!(stats[0].key_id, 51);
        cleanup(&p);
    }

    #[test]
    fn mouse_stats_breakdown_and_wheel() {
        let (db, p) = temp_db("mouse");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        apply_bucket(&mut db.open_write().unwrap(), &mouse_bucket(ts, 4)).unwrap();
        let m = mouse_stats(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        assert_eq!(m.clicks.left, 4);
        assert_eq!(m.clicks.total, 4);
        assert_eq!(m.wheel, [2, 1]);
        assert!((m.move_km - 0.0).abs() < 0.001); // 960px ≈ 0.00025km，四舍五入后可能为 0
        cleanup(&p);
    }

    #[test]
    fn detail_pagination_total() {
        let (db, p) = temp_db("detail");
        let now = Local::now().timestamp();
        let midnight = Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|d| d.and_local_timezone(Local).single())
            .map(|d| d.timestamp())
            .unwrap_or(now);
        // 刚过午夜时 60 个分钟桶会跨到前一天；这个测试依赖“今天”范围，跳过。
        if now - midnight < 59 * 60 {
            cleanup(&p);
            return;
        }
        let end = now - now.rem_euclid(60);
        let mut conn = db.open_write().unwrap();
        for i in 0..60i64 {
            apply_bucket(&mut conn, &kb_bucket(end - i * 60, 1)).unwrap();
        }
        let d0 = detail(&db, Range::Today, 0, &LiveSnapshot::default()).unwrap();
        assert_eq!(d0.total, 60);
        assert_eq!(d0.rows.len(), 50);
        let d1 = detail(&db, Range::Today, 1, &LiveSnapshot::default()).unwrap();
        assert_eq!(d1.rows.len(), 10);
        cleanup(&p);
    }

    #[test]
    fn settings_validation_and_clear() {
        let (db, p) = temp_db("settings");
        assert!(db.set_settings(60, 30).is_ok());
        assert!(db.set_settings(15, 30).is_err());
        assert!(db.set_settings(60, 15).is_err());
        let s = db.get_settings().unwrap();
        assert_eq!((s.bucket_seconds, s.retention_days), (60, 30));
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(ts, 2)).unwrap();
        let mut conn = db.open_write().unwrap();
        crate::storage::writer::clear_conn(&mut conn).unwrap();
        let s2 = summary(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        assert_eq!(s2.keys, 0);
        let keys: u32 = conn
            .query_row("SELECT COUNT(*) FROM key_def", [], |r| r.get(0))
            .unwrap();
        assert_eq!(keys, 104);
        cleanup(&p);
    }

    #[test]
    fn patterns_are_unordered_and_read_gap_bins() {
        let (db, p) = temp_db("patterns");
        let km = handpulse_capture_core::keymap::load();
        let a = km.id_for(0x1e, false).unwrap();
        let d = km.id_for(0x20, false).unwrap();
        let (lo, hi) = if a < d { (a, d) } else { (d, a) };
        let pair = ((lo as u32) << 16) | hi as u32;
        let mut kb = KbPayload {
            v: 2,
            ..Default::default()
        };
        kb.pair.insert(pair, 10);
        kb.pair_gap.insert(((pair as u64) << 3) | 1, 7);
        kb.pair_gap.insert(((pair as u64) << 3) | 2, 3);
        let ts = Local::now().timestamp();
        let ts = ts - ts.rem_euclid(60);
        apply_bucket(
            &mut db.open_write().unwrap(),
            &PersistBucket::new(ts, 60, Device::Kb, 10, encode(&kb).unwrap()),
        )
        .unwrap();

        let out = patterns(&db, Range::Today, &LiveSnapshot::default()).unwrap();
        assert_eq!(out.ad_total, 10);
        assert_eq!(out.ad_fast, 10);
        assert_eq!(out.gap_hist[1], 7);
        assert_eq!(out.gap_hist[2], 3);
        assert!(
            out.pairs
                .iter()
                .any(|x| (x.a == "A" && x.b == "D") || (x.a == "D" && x.b == "A"))
        );
        cleanup(&p);
    }

    #[test]
    fn buckets_merges_overlapping_current_bucket_without_duplicates() {
        let (db, p) = temp_db("buckets_dedupe");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        apply_bucket(&mut db.open_write().unwrap(), &kb_bucket(ts, 3)).unwrap();
        let live = live_current(ts, 2, 1);

        // Today：DB 与 current_bucket 落在同一分钟，必须合并为一条，不能出现重复时间戳
        let today_points = buckets(&db, Range::Today, &live).unwrap();
        let matching: Vec<_> = today_points
            .iter()
            .filter(|pt| pt.ts == (ts / 60) * 60 * 1000)
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "Today 不应产生重复时间戳: {today_points:?}"
        );
        assert_eq!(matching[0].keys, 5);
        assert_eq!(matching[0].clicks, 1);
        assert_eq!(matching[0].actions, 6);

        // Last24h：DB 与 current_bucket 落在同一 5 分钟桶，必须合并为一条
        let h24_points = buckets(&db, Range::Last24h, &live).unwrap();
        let matching_24: Vec<_> = h24_points
            .iter()
            .filter(|pt| pt.ts == (ts / 300) * 300 * 1000)
            .collect();
        assert_eq!(
            matching_24.len(),
            1,
            "Last24h 不应产生重复时间戳: {h24_points:?}"
        );
        assert_eq!(matching_24[0].keys, 5);
        assert_eq!(matching_24[0].clicks, 1);
        cleanup(&p);
    }

    #[test]
    fn app_stats_accumulates_ms_before_dividing() {
        let (db, p) = temp_db("app_ms");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut conn = db.open_write().unwrap();
        // 三个桶各 600ms，总计 1800ms -> 应得 1s，而非 0+0+0=0s
        for i in 0..3i64 {
            let mut kb = KbPayload {
                v: 2,
                ..Default::default()
            };
            kb.apps.insert(
                "code.exe".into(),
                AppUsage {
                    ms: 600,
                    keys: 1,
                    ..Default::default()
                },
            );
            apply_bucket(
                &mut conn,
                &PersistBucket::new(ts - i * 60, 60, Device::Kb, 1, encode(&kb).unwrap()),
            )
            .unwrap();
        }
        drop(conn);
        let stats = app_stats(&db, Range::Last24h, &LiveSnapshot::default()).unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].seconds, 1);
        cleanup(&p);
    }

    #[test]
    fn app_stats_week_uses_app_day_without_truncating_to_twelve() {
        let (db, p) = temp_db("app_day_week");
        let now = Local::now().timestamp();
        let ts = now - now.rem_euclid(60);
        let mut kb = KbPayload {
            v: 2,
            ..Default::default()
        };
        for i in 0..14u32 {
            kb.apps.insert(
                format!("app{i:02}.exe"),
                AppUsage {
                    ms: (u64::from(i + 1)) * 1000,
                    keys: u64::from(i + 1),
                    clicks: u64::from(i),
                    wheel_up: 1,
                    wheel_down: 2,
                    wheel: 3,
                    px: 10.0,
                    peak_speed: 50.0 + f64::from(i),
                    ..Default::default()
                },
            );
        }
        let mut conn = db.open_write().unwrap();
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts, 60, Device::Kb, 14, encode(&kb).unwrap()),
        )
        .unwrap();
        // 删除原始 bucket 以证明 Week/Month 的 app_stats 确实走 app_day 预聚合。
        conn.execute("DELETE FROM bucket", []).unwrap();

        let week = app_stats(&db, Range::Week, &LiveSnapshot::default()).unwrap();
        assert_eq!(week.len(), 14, "不得再硬截断前 12 条");
        let first = week.iter().find(|a| a.name == "app13.exe").unwrap();
        assert_eq!(first.seconds, 14);
        assert_eq!(first.keys, 14);
        assert_eq!(first.clicks, 13);
        assert_eq!(first.wheel, 3);
        assert_eq!((first.wheel_up, first.wheel_down), (1, 2));
        assert_eq!(first.peak_speed, 63.0);

        // 当前未落盘桶应作为增量叠加在 app_day 上。
        let mut cur = CurrentBucket {
            ts,
            granularity: 60,
            ..Default::default()
        };
        cur.kb.apps.insert(
            "app13.exe".into(),
            AppUsage {
                ms: 6000,
                keys: 2,
                ..Default::default()
            },
        );
        let live = LiveSnapshot {
            current: Some(cur),
            ..Default::default()
        };
        let week_live = app_stats(&db, Range::Week, &live).unwrap();
        let first_live = week_live.iter().find(|a| a.name == "app13.exe").unwrap();
        assert_eq!(first_live.seconds, 20);
        assert_eq!(first_live.keys, 16);
        assert_eq!(
            app_stats(&db, Range::Month, &LiveSnapshot::default())
                .unwrap()
                .len(),
            14
        );
        cleanup(&p);
    }

    #[test]
    fn pad_stats_supports_session_range() {
        let (db, p) = temp_db("pad_session");
        let mut counts = vec![0u64; 17];
        counts[0] = 4;
        counts[1] = 2;
        let live = LiveSnapshot {
            pad_counts: counts,
            ..Default::default()
        };
        let stats = pad_stats(&db, Range::Session, &live).unwrap();
        assert_eq!(stats.total, 6);
        assert_eq!(stats.buttons[0].count, 4);
        assert_eq!(stats.buttons[1].count, 2);
        cleanup(&p);
    }

    #[test]
    fn today_never_exceeds_last_24h_even_with_agg_day_drift() {
        let (db, p) = temp_db("today_le_24h");
        let now = Local::now();
        let ts = now.timestamp() - now.timestamp().rem_euclid(60);
        let today = now.date_naive().format("%Y-%m-%d").to_string();
        let mut conn = db.open_write().unwrap();

        let mut kb = KbPayload::default();
        kb.k.insert(0, 100);
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts, 60, Device::Kb, 100, encode(&kb).unwrap()),
        )
        .unwrap();

        let mut mouse = MousePayload::default();
        mouse.cl[0] = 50;
        apply_bucket(
            &mut conn,
            &PersistBucket::new(ts, 60, Device::Mouse, 50, encode(&mouse).unwrap()),
        )
        .unwrap();

        // 模拟旧库预聚合表因历史覆盖/重复累加而虚高于 bucket
        conn.execute(
            "UPDATE agg_day SET actions=actions+500, keys=keys+300, clicks=clicks+200 WHERE day=?1",
            [&today],
        )
        .unwrap();
        conn.execute(
            "UPDATE key_day SET count=count+300 WHERE day=?1 AND key_id=0",
            [&today],
        )
        .unwrap();
        conn.execute(
            "UPDATE agg_mouse_day SET left=left+200 WHERE day=?1",
            [&today],
        )
        .unwrap();
        drop(conn);

        let live = LiveSnapshot::default();
        let s_today = summary(&db, Range::Today, &live).unwrap();
        let s_24h = summary(&db, Range::Last24h, &live).unwrap();
        assert_eq!(s_today.actions, 150);
        assert!(s_today.actions <= s_24h.actions);

        let k_today: u64 = key_stats(&db, Range::Today, &live)
            .unwrap()
            .iter()
            .map(|k| k.count)
            .sum();
        let k_24h: u64 = key_stats(&db, Range::Last24h, &live)
            .unwrap()
            .iter()
            .map(|k| k.count)
            .sum();
        assert_eq!(k_today, 100);
        assert!(k_today <= k_24h);

        let m_today = mouse_stats(&db, Range::Today, &live).unwrap();
        let m_24h = mouse_stats(&db, Range::Last24h, &live).unwrap();
        assert_eq!(m_today.clicks.total, 50);
        assert!(m_today.clicks.total <= m_24h.clicks.total);

        cleanup(&p);
    }
}
