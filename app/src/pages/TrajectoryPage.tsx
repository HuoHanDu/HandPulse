import { useCallback, useEffect, useMemo, useRef, useState, type ChangeEvent } from 'react';
import { useApp } from '../app/store';
import {
  clearTrajectory,
  getMonitorLayout,
  getTraceEnabled,
  getTrajectory,
  setTraceEnabled
} from '../ipc/client';
import type { MonitorLayout, RangeKey, TracePoint } from '../ipc/types';
import { liveStore } from '../state/liveStore';
import {
  TrajectoryCanvas,
  TRACE_GAP_MS,
  visibleCount,
  type TraceBufferView,
  type TrajectoryCanvasHandle
} from '../components/TrajectoryCanvas';
import { Switch } from '../ui/Switch';

/**
 * 鼠标移动轨迹视图（嵌入鼠标页「移动轨迹」子标签或独立呈现）。
 *
 * 性能优化架构：
 * - 零拷贝 TypedArray 缓冲（Float64Array + Int32Array，懒裁剪 head + 4096 压实），
 *   增量 O(Δ) 维护距离与包围盒；
 * - 零 1s SQLite 轮询：仅首次激活 / 切换时间范围 / 托盘恢复时各拉一次历史，
 *   实时态直连 `liveStore.subscribeTrace`（< 20ms 端到端延迟），通过命令式句柄
 *   `canvasRef.current.appendLive` 增量补画（< 0.3ms），无需 React 整页重渲染；
 * - 顶部轻量统计文本（点数 / 距离 / 时间）在有新点时最多 3Hz 节流刷新，空闲时 0Hz。
 */

interface Props {
  active: boolean;
  embedded?: boolean;
}

/** 1× 倍速下的回放全程时长（毫秒），按真实时间比例推进。 */
const PLAYBACK_MS = 16000;
/** 单次查询上限与前端缓冲上限（与后端抽稀上限一致）。 */
const MAX_POINTS = 60000;
/** 懒裁剪头指针达到该阈值时原地 copyWithin 压实。 */
const COMPACT_HEAD_THRESHOLD = 4096;
/** 底层 TypedArray 容量（留出压实余量，避免频繁搬移）。 */
const BUFFER_CAP = MAX_POINTS + COMPACT_HEAD_THRESHOLD;
/** 统计文案节流刷新间隔（~3Hz，仅在有新点到达时触发）。 */
const STATS_THROTTLE_MS = 350;
/** 回放进度提交间隔（~30fps）。 */
const PLAYBACK_FRAME_MS = 33;
const PLAYBACK_SPEEDS = [1, 2, 4] as const;

const PX_TO_KM = 2.54 / 96 / 100000;

interface StatsSnap {
  count: number;
  truncated: boolean;
  startTs: number | null;
  endTs: number | null;
  distanceKm: number;
  version: number;
  lastUpdate: number | null;
}

const EMPTY_STATS: StatsSnap = {
  count: 0,
  truncated: false,
  startTs: null,
  endTs: null,
  distanceKm: 0,
  version: 0,
  lastUpdate: null
};

function createTraceBuffer(): TraceBufferView {
  return {
    ts: new Float64Array(BUFFER_CAP),
    x: new Int32Array(BUFFER_CAP),
    y: new Int32Array(BUFFER_CAP),
    head: 0,
    len: 0,
    cap: BUFFER_CAP,
    version: 0,
    appendCount: 0,
    box: null
  };
}

function recomputeBox(buf: TraceBufferView): void {
  if (buf.len <= 0) {
    buf.box = null;
    return;
  }
  const head = buf.head;
  const end = head + buf.len;
  const xArr = buf.x;
  const yArr = buf.y;
  let minX = xArr[head];
  let maxX = minX;
  let minY = yArr[head];
  let maxY = minY;
  for (let i = head + 1; i < end; i++) {
    const xv = xArr[i];
    const yv = yArr[i];
    if (xv < minX) minX = xv;
    if (xv > maxX) maxX = xv;
    if (yv < minY) minY = yv;
    if (yv > maxY) maxY = yv;
  }
  buf.box = { minX, maxX, minY, maxY };
}

function compactBuffer(buf: TraceBufferView): void {
  if (buf.head === 0) return;
  const head = buf.head;
  const len = buf.len;
  if (len > 0) {
    buf.ts.copyWithin(0, head, head + len);
    buf.x.copyWithin(0, head, head + len);
    buf.y.copyWithin(0, head, head + len);
  }
  buf.head = 0;
  recomputeBox(buf);
}

function clearBuffer(buf: TraceBufferView): void {
  buf.head = 0;
  buf.len = 0;
  buf.box = null;
  buf.appendCount = 0;
  buf.version += 1;
}

function loadPointsIntoBuffer(
  buf: TraceBufferView,
  points: TracePoint[]
): { totalDistPx: number; exceeded: boolean } {
  const exceeded = points.length > MAX_POINTS;
  const srcStart = exceeded ? points.length - MAX_POINTS : 0;
  const count = points.length - srcStart;
  buf.head = 0;
  buf.len = count;
  buf.appendCount = 0;
  buf.version += 1;
  if (count <= 0) {
    buf.box = null;
    return { totalDistPx: 0, exceeded };
  }
  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;
  const p0 = points[srcStart];
  tsArr[0] = p0.ts;
  xArr[0] = p0.x;
  yArr[0] = p0.y;
  let minX = p0.x;
  let maxX = p0.x;
  let minY = p0.y;
  let maxY = p0.y;
  let distPx = 0;
  for (let i = 1; i < count; i++) {
    const p = points[srcStart + i];
    tsArr[i] = p.ts;
    xArr[i] = p.x;
    yArr[i] = p.y;
    if (p.x < minX) minX = p.x;
    if (p.x > maxX) maxX = p.x;
    if (p.y < minY) minY = p.y;
    if (p.y > maxY) maxY = p.y;
    if (p.ts - tsArr[i - 1] <= TRACE_GAP_MS) {
      distPx += Math.hypot(p.x - xArr[i - 1], p.y - yArr[i - 1]);
    }
  }
  buf.box = { minX, maxX, minY, maxY };
  return { totalDistPx: distPx, exceeded };
}

function pruneHeadBefore(
  buf: TraceBufferView,
  startTs: number,
  totalDistPx: number
): { pruned: boolean; totalDistPx: number } {
  let pruned = false;
  let dist = totalDistPx;
  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;
  while (buf.len > 0 && tsArr[buf.head] < startTs) {
    if (buf.len > 1) {
      const h = buf.head;
      if (tsArr[h + 1] - tsArr[h] <= TRACE_GAP_MS) {
        dist -= Math.hypot(xArr[h + 1] - xArr[h], yArr[h + 1] - yArr[h]);
      }
    }
    buf.head += 1;
    buf.len -= 1;
    pruned = true;
  }
  if (buf.len === 0) {
    buf.head = 0;
    buf.box = null;
    dist = 0;
  } else if (dist < 0) {
    dist = 0;
  }
  return { pruned, totalDistPx: dist };
}

interface AppendResult {
  added: number;
  pruned: boolean;
  compacted: boolean;
  exceeded: boolean;
  totalDistPx: number;
}

function appendTuplesToBuffer(
  buf: TraceBufferView,
  batch: ReadonlyArray<[number, number, number]>,
  startTs: number,
  totalDistPx: number
): AppendResult {
  const pruneRes = pruneHeadBefore(buf, startTs, totalDistPx);
  let dist = pruneRes.totalDistPx;
  let pruned = pruneRes.pruned;
  let compacted = false;
  let exceeded = false;
  let added = 0;

  if (buf.head >= COMPACT_HEAD_THRESHOLD || buf.head + buf.len + batch.length > buf.cap) {
    compactBuffer(buf);
    compacted = true;
  }

  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;

  for (let i = 0; i < batch.length; i++) {
    const pt = batch[i];
    const ptTs = pt[0];
    const ptX = pt[1];
    const ptY = pt[2];
    if (ptTs < startTs) continue;
    if (buf.len > 0) {
      const lastIdx = buf.head + buf.len - 1;
      const lastTs = tsArr[lastIdx];
      if (ptTs < lastTs) continue;
      if (ptTs === lastTs && ptX === xArr[lastIdx] && ptY === yArr[lastIdx]) continue;
    }
    if (buf.len >= MAX_POINTS) {
      const h = buf.head;
      if (buf.len > 1 && tsArr[h + 1] - tsArr[h] <= TRACE_GAP_MS) {
        dist -= Math.hypot(xArr[h + 1] - xArr[h], yArr[h + 1] - yArr[h]);
      }
      buf.head += 1;
      buf.len -= 1;
      pruned = true;
      exceeded = true;
      if (buf.head + buf.len >= buf.cap) {
        compactBuffer(buf);
        compacted = true;
      }
    }
    const writeIdx = buf.head + buf.len;
    tsArr[writeIdx] = ptTs;
    xArr[writeIdx] = ptX;
    yArr[writeIdx] = ptY;
    if (buf.len > 0 && ptTs - tsArr[writeIdx - 1] <= TRACE_GAP_MS) {
      dist += Math.hypot(ptX - xArr[writeIdx - 1], ptY - yArr[writeIdx - 1]);
    }
    if (!buf.box) {
      buf.box = { minX: ptX, maxX: ptX, minY: ptY, maxY: ptY };
    } else {
      if (ptX < buf.box.minX) buf.box.minX = ptX;
      if (ptX > buf.box.maxX) buf.box.maxX = ptX;
      if (ptY < buf.box.minY) buf.box.minY = ptY;
      if (ptY > buf.box.maxY) buf.box.maxY = ptY;
    }
    buf.len += 1;
    added += 1;
  }

  if (dist < 0) dist = 0;
  return { added, pruned, compacted, exceeded, totalDistPx: dist };
}

function pad2(n: number): string {
  return (n < 10 ? '0' : '') + n;
}

function startOfLocalDay(ts: number): number {
  const d = new Date(ts);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

function rangeBounds(range: RangeKey): { startTs: number; endTs: number } {
  const endTs = Date.now();
  if (range === 'week') return { startTs: startOfLocalDay(endTs - 6 * 86400000), endTs };
  if (range === 'month') return { startTs: startOfLocalDay(endTs - 29 * 86400000), endTs };
  if (range === '24h') return { startTs: endTs - 24 * 3600000, endTs };
  return { startTs: startOfLocalDay(endTs), endTs };
}

function fmtClock(ts: number): string {
  const d = new Date(ts);
  return pad2(d.getHours()) + ':' + pad2(d.getMinutes()) + ':' + pad2(d.getSeconds());
}

function fmtDay(ts: number): string {
  const d = new Date(ts);
  return (d.getMonth() + 1) + '/' + d.getDate();
}

function fmtSpan(startTs: number, endTs: number): string {
  const sameDay = new Date(startTs).toDateString() === new Date(endTs).toDateString();
  if (sameDay) return fmtClock(startTs) + ' – ' + fmtClock(endTs);
  return fmtDay(startTs) + ' ' + fmtClock(startTs) + ' – ' + fmtDay(endTs) + ' ' + fmtClock(endTs);
}

function fmtDistance(km: number): string {
  if (!Number.isFinite(km) || km <= 0) return '0 m';
  if (km < 1) return Math.round(km * 1000) + ' m';
  return km.toFixed(2) + ' km';
}

function distanceUpTo(buf: TraceBufferView, shown: number): number {
  if (shown < 2 || buf.len < 2) return 0;
  const head = buf.head;
  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;
  const limit = Math.min(shown, buf.len);
  let px = 0;
  for (let i = 1; i < limit; i++) {
    const idx = head + i;
    if (tsArr[idx] - tsArr[idx - 1] > TRACE_GAP_MS) continue;
    px += Math.hypot(xArr[idx] - xArr[idx - 1], yArr[idx] - yArr[idx - 1]);
  }
  return px * PX_TO_KM;
}

export function TrajectoryPage({ active, embedded = false }: Props) {
  const { state, dispatch } = useApp();
  const range = state.ranges.trajectory;

  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [traceBusy, setTraceBusy] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearBusy, setClearBusy] = useState(false);

  const [stats, setStats] = useState<StatsSnap>(EMPTY_STATS);
  const [layout, setLayout] = useState<MonitorLayout | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);

  const [progress, setProgress] = useState(1);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<(typeof PLAYBACK_SPEEDS)[number]>(1);
  const [fitKey, setFitKey] = useState(0);
  const [fitMode, setFitMode] = useState<'all' | 'screen'>('all');
  const [zoom, setZoom] = useState(1);
  const [showMonitors, setShowMonitors] = useState(true);

  // 零拷贝 TypedArray 缓冲与增量指标（均存于 ref，避免实时帧触发 React diff）
  const bufRef = useRef<TraceBufferView | null>(null);
  if (!bufRef.current) bufRef.current = createTraceBuffer();
  const totalDistPxRef = useRef(0);
  const truncatedRef = useRef(false);
  const lastUpdateRef = useRef<number | null>(null);
  const canvasRef = useRef<TrajectoryCanvasHandle>(null);

  const seqRef = useRef(0);
  const fullLoadingRef = useRef(false);
  const resyncingRef = useRef(false);
  const catchupQueueRef = useRef<Array<[number, number, number]>>([]);
  const profileRef = useRef('');
  const statsTimerRef = useRef<number | null>(null);
  const wasHiddenRef = useRef(typeof document !== 'undefined' && document.hidden);

  const rangeRef = useRef(range);
  rangeRef.current = range;
  const activeRef = useRef(active);
  activeRef.current = active;
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;
  const playingRef = useRef(playing);
  playingRef.current = playing;

  const publishStatsNow = useCallback(() => {
    if (statsTimerRef.current !== null) {
      window.clearTimeout(statsTimerRef.current);
      statsTimerRef.current = null;
    }
    const buf = bufRef.current!;
    const count = buf.len;
    setStats({
      count,
      truncated: truncatedRef.current,
      startTs: count > 0 ? buf.ts[buf.head] : null,
      endTs: count > 0 ? buf.ts[buf.head + count - 1] : null,
      distanceKm: totalDistPxRef.current * PX_TO_KM,
      version: buf.version,
      lastUpdate: lastUpdateRef.current
    });
  }, []);

  const scheduleStatsUpdate = useCallback(() => {
    if (statsTimerRef.current !== null) return;
    statsTimerRef.current = window.setTimeout(() => {
      statsTimerRef.current = null;
      publishStatsNow();
    }, STATS_THROTTLE_MS);
  }, [publishStatsNow]);

  useEffect(() => {
    return () => {
      if (statsTimerRef.current !== null) {
        window.clearTimeout(statsTimerRef.current);
        statsTimerRef.current = null;
      }
    };
  }, []);

  // 1. 仅在激活 / 切换范围 / 清空 / 重载时执行一次全量历史加载（无 1s SQLite 轮询）
  useEffect(() => {
    if (!active) return;
    const token = ++seqRef.current;
    const profile = `${range}|${state.empty}|${state.sessionVersion}|${reloadKey}`;
    const shouldFit = profileRef.current !== profile;
    profileRef.current = profile;
    const { startTs, endTs } = rangeBounds(range);
    fullLoadingRef.current = true;
    resyncingRef.current = false;
    catchupQueueRef.current = [];
    setLoading(true);
    setError(null);
    Promise.all([
      getTraceEnabled(),
      getTrajectory(startTs, endTs, MAX_POINTS),
      getMonitorLayout()
    ])
      .then(([on, data, monitors]) => {
        if (token !== seqRef.current) return;
        const buf = bufRef.current!;
        const { totalDistPx, exceeded } = loadPointsIntoBuffer(buf, data.points);
        totalDistPxRef.current = totalDistPx;
        truncatedRef.current = data.truncated || exceeded;
        lastUpdateRef.current = Date.now();
        setEnabled(on);
        setLayout(monitors);
        setProgress(1);
        setPlaying(false);
        publishStatsNow();
        if (shouldFit) {
          setFitMode('all');
          setFitKey((k) => k + 1);
        } else {
          canvasRef.current?.redraw();
        }
      })
      .catch((err: unknown) => {
        if (token !== seqRef.current) return;
        setError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (token === seqRef.current) {
          fullLoadingRef.current = false;
          setLoading(false);
        }
      });
  }, [active, range, state.empty, state.sessionVersion, reloadKey, publishStatsNow]);

  useEffect(() => {
    if (!active) {
      setPlaying(false);
      setConfirmClear(false);
    }
  }, [active]);

  // 2. 实时轨迹直通订阅：零 SQLite 轮询、零 React 逐帧重渲染、< 0.3ms 增量画布补画
  useEffect(() => {
    if (!active || enabled !== true || playing) return;
    const unsubscribe = liveStore.subscribeTrace((batch) => {
      if (!batch.length || fullLoadingRef.current) return;
      if (typeof document !== 'undefined' && document.hidden) return;

      // 托盘恢复正在做一次性历史补齐时，先暂存实时点，补齐完成后按序合入避免乱序丢点
      if (resyncingRef.current) {
        for (let i = 0; i < batch.length; i++) catchupQueueRef.current.push(batch[i]);
        return;
      }

      const buf = bufRef.current!;
      const prevLen = buf.len;
      const { startTs } = rangeBounds(rangeRef.current);
      const res = appendTuplesToBuffer(buf, batch, startTs, totalDistPxRef.current);
      totalDistPxRef.current = res.totalDistPx;
      if (res.exceeded) truncatedRef.current = true;
      if (res.added === 0 && !res.pruned && !res.compacted) return;

      buf.appendCount += res.added;
      lastUpdateRef.current = Date.now();

      // 从空态收到首批实时点：立刻挂载画布并适配视图
      if (prevLen === 0 && buf.len > 0) {
        buf.version += 1;
        publishStatsNow();
        setFitMode('all');
        setFitKey((k) => k + 1);
        return;
      }

      if (res.compacted) {
        // 仅在满 4096 点原地压实时才触发一次 rAF 合批全量重绘；
        // 普通单点尾挤（res.pruned）走 O(Δ) 增量补画，避免满 60,000 点后每 16ms 全量重绘。
        buf.version += 1;
        canvasRef.current?.redraw();
      } else {
        // O(Δ) 极速增量补画
        canvasRef.current?.appendLive(prevLen, buf.len);
      }

      scheduleStatsUpdate();
    });
    return unsubscribe;
  }, [active, enabled, playing, publishStatsNow, scheduleStatsUpdate]);

  // 3. 托盘恢复一次性补齐：仅在从隐藏恢复可见时拉取后台期间写入 SQLite 的缺失轨迹
  useEffect(() => {
    const onVisibility = () => {
      if (document.hidden) {
        wasHiddenRef.current = true;
        return;
      }
      if (!wasHiddenRef.current) return;
      wasHiddenRef.current = false;

      if (!activeRef.current || enabledRef.current !== true || playingRef.current || fullLoadingRef.current) {
        return;
      }
      const token = seqRef.current;
      const buf = bufRef.current!;
      const { startTs, endTs } = rangeBounds(rangeRef.current);
      const hadPoints = buf.len > 0;
      const lastTs = hadPoints ? buf.ts[buf.head + buf.len - 1] : undefined;

      resyncingRef.current = true;
      catchupQueueRef.current = [];

      getTrajectory(startTs, endTs, MAX_POINTS, lastTs)
        .then((data) => {
          if (token !== seqRef.current) return;
          const queued = catchupQueueRef.current;
          catchupQueueRef.current = [];
          resyncingRef.current = false;

          let changed = false;
          if (!hadPoints) {
            if (data.points.length > 0) {
              const { totalDistPx, exceeded } = loadPointsIntoBuffer(buf, data.points);
              totalDistPxRef.current = totalDistPx;
              if (data.truncated || exceeded) truncatedRef.current = true;
              changed = true;
            }
          } else if (data.points.length > 0) {
            const tuples: Array<[number, number, number]> = new Array(data.points.length);
            for (let i = 0; i < data.points.length; i++) {
              const p = data.points[i];
              tuples[i] = [p.ts, p.x, p.y];
            }
            const res = appendTuplesToBuffer(buf, tuples, startTs, totalDistPxRef.current);
            totalDistPxRef.current = res.totalDistPx;
            if (data.truncated || res.exceeded) truncatedRef.current = true;
            if (res.added > 0 || res.pruned || res.compacted) changed = true;
          }

          if (queued.length > 0) {
            const res = appendTuplesToBuffer(buf, queued, startTs, totalDistPxRef.current);
            totalDistPxRef.current = res.totalDistPx;
            if (res.exceeded) truncatedRef.current = true;
            if (res.added > 0 || res.pruned || res.compacted) changed = true;
          }

          if (changed) {
            buf.version += 1;
            lastUpdateRef.current = Date.now();
            publishStatsNow();
            if (!hadPoints && buf.len > 0) {
              setFitMode('all');
              setFitKey((k) => k + 1);
            } else {
              canvasRef.current?.redraw();
            }
          }
        })
        .catch(() => {
          if (token !== seqRef.current) return;
          const queued = catchupQueueRef.current;
          catchupQueueRef.current = [];
          resyncingRef.current = false;
          if (queued.length > 0) {
            const res = appendTuplesToBuffer(buf, queued, startTs, totalDistPxRef.current);
            totalDistPxRef.current = res.totalDistPx;
            if (res.added > 0) {
              buf.version += 1;
              lastUpdateRef.current = Date.now();
              publishStatsNow();
              canvasRef.current?.redraw();
            }
          }
        });
    };

    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [publishStatsNow]);

  useEffect(() => {
    if (!playing) return;
    let raf = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = now - last;
      if (dt >= PLAYBACK_FRAME_MS) {
        last = now;
        setProgress((prev) => Math.min(1, prev + (dt * speed) / PLAYBACK_MS));
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing, speed]);

  useEffect(() => {
    if (playing && progress >= 1) setPlaying(false);
  }, [playing, progress]);

  const buf = bufRef.current!;
  const hasPoints = stats.count > 0;
  const span = stats.startTs !== null && stats.endTs !== null
    ? { startTs: stats.startTs, endTs: stats.endTs }
    : null;

  const shown = useMemo(() => {
    if (progress >= 1) return stats.count;
    return visibleCount(buf, progress);
  }, [buf, progress, stats.count, stats.version]);

  const currentTs = useMemo(() => {
    if (shown <= 0) return null;
    if (progress >= 1) return stats.endTs;
    const clamped = Math.min(shown, buf.len);
    return clamped > 0 ? buf.ts[buf.head + clamped - 1] : null;
  }, [buf, progress, shown, stats.endTs, stats.version]);

  const distanceKm = useMemo(() => {
    // 实时态（progress >= 1）O(1) 读取增量距离；仅历史回放/拖拽时间轴时按进度计算
    if (progress >= 1) return stats.distanceKm;
    return distanceUpTo(buf, shown);
  }, [buf, progress, shown, stats.distanceKm, stats.version]);

  const handleToggleTrace = (target?: boolean) => {
    if (traceBusy) return;
    const next = target !== undefined ? target : !enabled;
    setTraceBusy(true);
    setTraceEnabled(next)
      .then((actual) => {
        setEnabled(actual);
        dispatch({
          type: 'toast',
          message: actual ? '已开启鼠标轨迹记录（仅存本机）。' : '已关闭鼠标轨迹记录，已有历史仍可查看。'
        });
        if (actual) setReloadKey((k) => k + 1);
      })
      .catch((err: unknown) => {
        dispatch({
          type: 'toast',
          message: '切换轨迹记录失败：' + (err instanceof Error ? err.message : String(err))
        });
      })
      .finally(() => setTraceBusy(false));
  };

  const handleClear = () => {
    if (clearBusy) return;
    setClearBusy(true);
    clearTrajectory()
      .then(() => {
        clearBuffer(bufRef.current!);
        totalDistPxRef.current = 0;
        truncatedRef.current = false;
        lastUpdateRef.current = null;
        publishStatsNow();
        setProgress(1);
        setPlaying(false);
        setConfirmClear(false);
        setReloadKey((k) => k + 1);
        dispatch({ type: 'toast', message: '已清除全部鼠标轨迹数据。' });
      })
      .catch((err: unknown) => {
        dispatch({
          type: 'toast',
          message: '清除轨迹失败：' + (err instanceof Error ? err.message : String(err))
        });
      })
      .finally(() => setClearBusy(false));
  };

  const togglePlay = () => {
    if (!hasPoints) return;
    if (playing) {
      setPlaying(false);
      return;
    }
    if (progress >= 1) setProgress(0);
    setPlaying(true);
  };

  const seek = (e: ChangeEvent<HTMLInputElement>) => {
    setPlaying(false);
    setProgress(Math.min(1, Math.max(0, Number(e.target.value) / 1000)));
  };

  const fitContent = () => {
    setFitMode('all');
    setFitKey((k) => k + 1);
  };

  const fitScreen = () => {
    setFitMode('screen');
    setFitKey((k) => k + 1);
  };

  const screenText = layout ? `${layout.monitors.length} 块屏 · ${layout.virtualWidth}×${layout.virtualHeight}` : '';

  const content = (
    <>
      <div className="hp-card traj-toolbar">
        <div className="traj-toolbar-left">
          <div className="traj-switch-group">
            <Switch
              id="trajRecordSwitch"
              label="记录鼠标轨迹"
              checked={enabled === true}
              disabled={enabled === null || traceBusy}
              onChange={() => handleToggleTrace()}
            />
            <span className="traj-switch-label">记录鼠标轨迹</span>
            {enabled === false ? (
              <span className="traj-live is-paused"><i />已关闭</span>
            ) : enabled === null ? (
              <span className="traj-live is-loading"><i />读取中…</span>
            ) : playing ? (
              <span className="traj-live is-paused"><i />回放中</span>
            ) : loading ? (
              <span className="traj-live is-loading"><i />同步中…</span>
            ) : (
              <span
                className="traj-live"
                title={stats.lastUpdate ? '最后更新 ' + fmtClock(stats.lastUpdate) : undefined}
              >
                <i />实时 · {stats.lastUpdate !== null ? '刚刚' : '等待数据'}
              </span>
            )}
          </div>
        </div>

        <div className="traj-toolbar-right">
          <div className="seg" role="group" aria-label="画布适配模式">
            <button type="button" aria-pressed={fitMode === 'all'} onClick={fitContent}>全部点</button>
            <button type="button" aria-pressed={fitMode === 'screen'} onClick={fitScreen}>适应屏幕</button>
          </div>
          <button
            type="button"
            className={'tbtn' + (showMonitors ? ' is-on' : '')}
            aria-pressed={showMonitors}
            onClick={() => setShowMonitors((v) => !v)}
          >
            屏幕边界
          </button>
          {confirmClear ? (
            <div className="traj-confirm-inline" role="alertdialog" aria-label="确认清除轨迹">
              <span>确认清除全部轨迹？</span>
              <button
                type="button"
                className="tbtn danger"
                disabled={clearBusy}
                onClick={handleClear}
              >
                {clearBusy ? '清除中…' : '确认清除'}
              </button>
              <button
                type="button"
                className="tbtn"
                disabled={clearBusy}
                onClick={() => setConfirmClear(false)}
              >
                取消
              </button>
            </div>
          ) : (
            <button
              type="button"
              className="tbtn danger"
              disabled={clearBusy || !hasPoints}
              onClick={() => setConfirmClear(true)}
            >
              清除轨迹
            </button>
          )}
        </div>
      </div>

      {enabled === false && hasPoints && (
        <div className="traj-banner-amber" role="status">
          <span className="traj-banner-dot" aria-hidden="true" />
          <span className="traj-banner-copy">
            轨迹记录已关闭：当前仅展示已有历史数据，不再采集新轨迹。
          </span>
          <button
            type="button"
            className="tbtn traj-banner-btn"
            disabled={traceBusy}
            onClick={() => handleToggleTrace(true)}
          >
            开启记录
          </button>
        </div>
      )}

      {error && hasPoints && (
        <div className="traj-error">读取轨迹失败：{error}（下方仍为上一次成功的数据）</div>
      )}

      {error && !hasPoints ? (
        <div className="hp-card traj-empty">
          <div className="traj-empty-title">读取轨迹失败</div>
          <div className="traj-empty-note">{error}</div>
          <button className="mask-btn" type="button" onClick={() => setReloadKey((k) => k + 1)}>重试</button>
        </div>
      ) : enabled === null ? (
        <div className="hp-card traj-empty">
          <div className="traj-empty-note">正在读取轨迹…</div>
        </div>
      ) : enabled === false && !hasPoints ? (
        <div className="hp-card traj-empty">
          <div className="traj-empty-title">未开启轨迹记录</div>
          <div className="traj-empty-note">
            开启后会记录光标位置与时间，仅保存在本机，不参与分享卡，随保留期自动清理。
          </div>
          <button
            className="mask-btn"
            type="button"
            disabled={traceBusy}
            onClick={() => handleToggleTrace(true)}
          >
            开启轨迹记录
          </button>
        </div>
      ) : !hasPoints ? (
        <div className="hp-card traj-empty">
          <div className="traj-empty-title">还没有轨迹数据</div>
          <div className="traj-empty-note">已开启记录，移动鼠标后画布会自动更新。</div>
        </div>
      ) : (
        <>
          <div className="traj-stats">
            <div className="traj-stat">
              <span>点数</span>
              <b className="mono">{stats.count.toLocaleString('en-US')}</b>
              {stats.truncated ? <em className="traj-chip">已抽稀</em> : null}
            </div>
            <div className="traj-stat">
              <span>时段</span>
              <b className="mono">{span ? fmtSpan(span.startTs, span.endTs) : '—'}</b>
            </div>
            <div className="traj-stat">
              <span>估算距离</span>
              <b className="mono">{fmtDistance(distanceKm)}</b>
            </div>
            <div className="traj-spacer" />
            {screenText ? <span className="traj-meta-pill mono">{screenText}</span> : null}
            <span className="traj-meta-pill mono">{zoom.toFixed(1)}×</span>
          </div>

          <div className="hp-card traj-panel">
            <div className="traj-panel-head">
              <span className="traj-panel-title">轨迹画布</span>
              <span className="traj-panel-hint">滚轮缩放 · 拖动平移 · 双击适配</span>
              <div className="ph-spacer" />
              <span className="traj-panel-time mono">
                当前 {currentTs !== null ? fmtClock(currentTs) : '—'}
              </span>
            </div>

            <TrajectoryCanvas
              ref={canvasRef}
              buffer={buf}
              bufferVersion={stats.version}
              layout={showMonitors ? layout : null}
              progress={progress}
              fitKey={fitKey}
              fitMode={fitMode}
              onZoomChange={setZoom}
              onFitModeChange={setFitMode}
            />

            <div className="traj-controls">
              <button
                className="tbtn traj-play"
                type="button"
                aria-label={playing ? '暂停回放' : progress >= 1 ? '重新播放' : '播放回放'}
                onClick={togglePlay}
              >
                {playing ? '暂停' : progress >= 1 ? '重新播放' : '播放'}
              </button>
              <div className="seg traj-speed-seg" role="group" aria-label="回放倍速">
                {PLAYBACK_SPEEDS.map((s) => (
                  <button
                    key={s}
                    type="button"
                    aria-pressed={speed === s}
                    onClick={() => setSpeed(s)}
                  >
                    {s}×
                  </button>
                ))}
              </div>
              <input
                className="traj-range"
                type="range"
                min={0}
                max={1000}
                step={1}
                value={Math.round(progress * 1000)}
                aria-label="回放进度"
                onChange={seek}
              />
              <span className="traj-time mono">
                {currentTs !== null ? fmtClock(currentTs) : '—'}
                {span ? ' / ' + fmtClock(span.endTs) : ''}
              </span>
            </div>
          </div>
        </>
      )}
    </>
  );

  if (embedded) {
    return <div className="traj-embedded" aria-label="移动轨迹">{content}</div>;
  }

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="trajectory" aria-label="移动轨迹">
      {content}
    </section>
  );
}
