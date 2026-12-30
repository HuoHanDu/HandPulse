import { useCallback, useEffect, useMemo, useRef, useState, type ChangeEvent } from 'react';
import { useApp } from '../app/store';
import {
  clearTrajectory,
  getMonitorLayout,
  getTraceEnabled,
  getTrajectory,
  setTraceEnabled
} from '../ipc/client';
import type { MonitorLayout, RangeKey } from '../ipc/types';
import { liveStore } from '../state/liveStore';
import {
  TrajectoryCanvas,
  visibleCount,
  type TrajectoryCanvasHandle
} from '../components/TrajectoryCanvas';
import {
  MAX_POINTS,
  buildDistancePrefix,
  clearBuffer,
  createTraceBuffer,
  loadPointsIntoBuffer,
  mergeTuplesIntoBuffer,
  type TraceBufferView
} from './trajectoryBuffer';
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

/** 统计文案节流刷新间隔（~3Hz，仅在有新点到达时触发）。 */
const STATS_THROTTLE_MS = 350;
/** 回放进度提交间隔（~30fps）。 */
const PLAYBACK_FRAME_MS = 33;
/** 低频对账兜底间隔（覆盖背压/管道抖动丢点）。 */
const TRACE_RECONCILE_MS = 5000;
/** 加载/回放/对账期间实时点排队上限（防止长时间回放无界增长）。 */
const MAX_QUEUED_LIVE = 200000;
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

function fmtAgo(ms: number): string {
  if (!Number.isFinite(ms) || ms < 5000) return '刚刚';
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return seconds + ' 秒前';
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return minutes + ' 分钟前';
  return Math.floor(minutes / 60) + ' 小时前';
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
  const [nowMs, setNowMs] = useState(() => Date.now());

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
  /** 已与 DB 对账到的最后时间戳；周期/恢复/回放结束后从该水位做 sinceTs 补齐。 */
  const dbSyncedTsRef = useRef<number | null>(null);
  const distanceCacheRef = useRef<{ key: string; prefix: Float64Array } | null>(null);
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

  /** 把一批轨迹点（可含中间缺口）合入缓冲并增量/全量刷新画布。 */
  const applyTuples = useCallback(
    (batch: ReadonlyArray<[number, number, number]>): boolean => {
      if (!batch.length) return false;
      const buf = bufRef.current!;
      const prevLen = buf.len;
      const { startTs } = rangeBounds(rangeRef.current);
      const res = mergeTuplesIntoBuffer(buf, batch, startTs, totalDistPxRef.current);
      totalDistPxRef.current = res.totalDistPx;
      if (res.exceeded) truncatedRef.current = true;
      if (res.added === 0 && !res.pruned && !res.compacted) return false;

      buf.appendCount += res.added;
      lastUpdateRef.current = Date.now();

      // 从空态收到首批点：立刻挂载画布并适配视图
      if (prevLen === 0 && buf.len > 0) {
        buf.version += 1;
        publishStatsNow();
        setFitMode('all');
        setFitKey((k) => k + 1);
        return true;
      }

      if (res.compacted) {
        buf.version += 1;
        canvasRef.current?.redraw();
      } else {
        canvasRef.current?.appendLive(prevLen, buf.len);
      }
      scheduleStatsUpdate();
      return true;
    },
    [publishStatsNow, scheduleStatsUpdate]
  );

  /**
   * 与 SQLite+pending 做一次 `sinceTs` 对账：补齐加载/回放/隐藏恢复/背压期间漏掉的点。
   * 先保留实时队列，对账完成后再合并，保证不丢点也不乱序。
   */
  const reconcileFromDb = useCallback(async () => {
    if (resyncingRef.current || fullLoadingRef.current || playingRef.current) return;
    if (!activeRef.current || enabledRef.current !== true) return;
    if (typeof document !== 'undefined' && document.hidden) return;
    const token = seqRef.current;
    resyncingRef.current = true;
    const { startTs, endTs } = rangeBounds(rangeRef.current);
    const since = dbSyncedTsRef.current ?? undefined;
    try {
      const data = await getTrajectory(startTs, endTs, MAX_POINTS, since);
      if (token !== seqRef.current) return;
      if (data.points.length > 0) {
        const tuples: Array<[number, number, number]> = new Array(data.points.length);
        for (let i = 0; i < data.points.length; i++) {
          const p = data.points[i];
          tuples[i] = [p.ts, p.x, p.y];
        }
        applyTuples(tuples);
        if (data.endTs !== null) {
          dbSyncedTsRef.current = Math.max(
            dbSyncedTsRef.current ?? Number.NEGATIVE_INFINITY,
            data.endTs
          );
        }
      }
      const queued = catchupQueueRef.current;
      catchupQueueRef.current = [];
      if (queued.length > 0) applyTuples(queued);
    } catch {
      // 对账失败不打扰用户：下一轮低频补拉/恢复可见会重试。
      if (token === seqRef.current) {
        const queued = catchupQueueRef.current;
        catchupQueueRef.current = [];
        if (queued.length > 0) applyTuples(queued);
      }
    } finally {
      if (token === seqRef.current) resyncingRef.current = false;
    }
  }, [applyTuples]);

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
    dbSyncedTsRef.current = null;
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
        dbSyncedTsRef.current = data.endTs;
        lastUpdateRef.current = Date.now();
        // 加载期间到达的 live 点先排队，历史加载完成后按序合入。
        const queued = catchupQueueRef.current;
        catchupQueueRef.current = [];
        if (queued.length > 0) applyTuples(queued);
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
  }, [active, range, state.empty, state.sessionVersion, reloadKey, publishStatsNow, applyTuples]);

  useEffect(() => {
    if (!active) {
      setPlaying(false);
      setConfirmClear(false);
    }
  }, [active]);

  // 2. 实时轨迹直通订阅：始终订阅（回放/加载/对账期间先排队），零 SQLite 轮询
  useEffect(() => {
    if (!active || enabled !== true) return;
    const queue = (batch: ReadonlyArray<[number, number, number]>) => {
      const q = catchupQueueRef.current;
      for (let i = 0; i < batch.length; i++) q.push(batch[i]);
      if (q.length > MAX_QUEUED_LIVE) q.splice(0, q.length - MAX_QUEUED_LIVE);
    };
    const unsubscribe = liveStore.subscribeTrace((batch) => {
      if (!batch.length) return;
      if (typeof document !== 'undefined' && document.hidden) return;
      if (fullLoadingRef.current || resyncingRef.current || playingRef.current) {
        queue(batch);
        return;
      }
      applyTuples(batch);
    });
    // 订阅建立/重订阅后立即对账一次，补齐订阅建立前已写入 DB/pending 的点。
    void reconcileFromDb();
    return unsubscribe;
  }, [active, enabled, applyTuples, reconcileFromDb]);

  // 加载完成 / 回放结束后对账一次
  useEffect(() => {
    if (!active || enabled !== true || loading || playing) return;
    void reconcileFromDb();
  }, [active, enabled, loading, playing, reconcileFromDb]);

  // 3. 低频补拉兜底：覆盖实时帧背压丢点、管道抖动等场景
  useEffect(() => {
    if (!active || enabled !== true) return;
    const timer = window.setInterval(() => {
      if (document.hidden || playingRef.current || fullLoadingRef.current) return;
      void reconcileFromDb();
    }, TRACE_RECONCILE_MS);
    return () => window.clearInterval(timer);
  }, [active, enabled, reconcileFromDb]);

  // 4. 托盘恢复：从隐藏回到可见时立即对账
  useEffect(() => {
    const onVisibility = () => {
      if (document.hidden) {
        wasHiddenRef.current = true;
        return;
      }
      if (!wasHiddenRef.current) return;
      wasHiddenRef.current = false;
      if (!activeRef.current || enabledRef.current !== true) return;
      void reconcileFromDb();
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, [reconcileFromDb]);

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

  // 状态文案老化：无新点时每秒刷新一次“刚刚 / N 秒前”，避免一直显示“刚刚”。
  useEffect(() => {
    if (!active || enabled !== true) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active, enabled]);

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
    // 实时态（progress >= 1）O(1) 读取增量距离；回放时用缓存的前缀和 O(1) 查询。
    if (progress >= 1) return stats.distanceKm;
    const key = `${buf.version}:${buf.head}:${buf.len}:${stats.version}`;
    let cache = distanceCacheRef.current;
    if (!cache || cache.key !== key || cache.prefix.length !== buf.len) {
      cache = { key, prefix: buildDistancePrefix(buf) };
      distanceCacheRef.current = cache;
    }
    const limit = Math.min(shown, buf.len);
    return limit >= 2 ? cache.prefix[limit - 1] * PX_TO_KM : 0;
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
                <i />
                实时 · {stats.lastUpdate !== null ? fmtAgo(nowMs - stats.lastUpdate) : '等待数据'}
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
