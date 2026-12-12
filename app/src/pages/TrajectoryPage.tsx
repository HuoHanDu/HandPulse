import { useEffect, useMemo, useRef, useState, type ChangeEvent } from 'react';
import { useApp } from '../app/store';
import {
  clearTrajectory,
  getMonitorLayout,
  getTraceEnabled,
  getTrajectory,
  setTraceEnabled
} from '../ipc/client';
import type { MonitorLayout, RangeKey, TracePoint, TrajectoryView } from '../ipc/types';
import { TrajectoryCanvas, TRACE_GAP_MS, visibleCount } from '../components/TrajectoryCanvas';
import { Switch } from '../ui/Switch';

/**
 * 鼠标移动轨迹视图（嵌入鼠标页「移动轨迹」子标签或独立呈现）。
 *
 * - 支持页内直接开关 `记录鼠标轨迹`（调用 `setTraceEnabled`）与 `清除轨迹`（调用 `clearTrajectory`）；
 * - 关闭记录后仍展示已有历史数据，并以柔和琥珀提示条说明不再采集新点；
 * - 支持 1× / 2× / 4× 回放倍速、时间轴拖拽、适配模式（全部点 / 适应屏幕）与屏幕边界开关。
 */

interface Props {
  active: boolean;
  embedded?: boolean;
}

const EMPTY_POINTS: TracePoint[] = [];
/** 1× 倍速下的回放全程时长（毫秒），按真实时间比例推进。 */
const PLAYBACK_MS = 16000;
/** 单次查询上限（后端会按此抽稀并置 truncated）。 */
const MAX_POINTS = 60000;
/** 增量刷新间隔（1s）。 */
const POLL_MS = 1000;
/** 回放进度提交间隔（~30fps）。 */
const PLAYBACK_FRAME_MS = 33;
const PLAYBACK_SPEEDS = [1, 2, 4] as const;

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

function fmtAgo(lastUpdate: number | null, now: number): string {
  if (lastUpdate === null) return '等待数据';
  const sec = Math.max(0, Math.round((now - lastUpdate) / 1000));
  if (sec <= 1) return '刚刚';
  return sec + ' 秒前';
}

function mergeTrajectory(prev: TrajectoryView | null, inc: TrajectoryView, startTs: number): TrajectoryView {
  const prevPts = prev ? prev.points.filter((p) => p.ts >= startTs) : [];
  if (!prevPts.length) {
    const freshOnly = inc.points.filter((p) => p.ts >= startTs);
    if (!freshOnly.length) {
      return { points: [], truncated: false, startTs: null, endTs: null };
    }
    const exceeded = freshOnly.length > MAX_POINTS;
    const trimmed = exceeded ? freshOnly.slice(freshOnly.length - MAX_POINTS) : freshOnly;
    return {
      points: trimmed,
      truncated: Boolean(prev?.truncated) || inc.truncated || exceeded,
      startTs: trimmed[0].ts,
      endTs: trimmed[trimmed.length - 1].ts
    };
  }
  const lastTs = prevPts[prevPts.length - 1].ts;
  const fresh = inc.points.filter((p) => p.ts > lastTs && p.ts >= startTs);
  if (!fresh.length && prev && prevPts.length === prev.points.length) return prev;
  let merged = fresh.length ? prevPts.concat(fresh) : prevPts;
  const exceeded = merged.length > MAX_POINTS;
  if (exceeded) merged = merged.slice(merged.length - MAX_POINTS);
  return {
    points: merged,
    truncated: Boolean(prev?.truncated) || inc.truncated || exceeded,
    startTs: merged[0].ts,
    endTs: merged[merged.length - 1].ts
  };
}

export function TrajectoryPage({ active, embedded = false }: Props) {
  const { state, dispatch } = useApp();
  const range = state.ranges.trajectory;

  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [traceBusy, setTraceBusy] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const [clearBusy, setClearBusy] = useState(false);

  const [view, setView] = useState<TrajectoryView | null>(null);
  const [layout, setLayout] = useState<MonitorLayout | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);

  const [progress, setProgress] = useState(1);
  const [playing, setPlaying] = useState(false);
  const [speed, setSpeed] = useState<(typeof PLAYBACK_SPEEDS)[number]>(1);
  const [fitKey, setFitKey] = useState(0);
  const [fitMode, setFitMode] = useState<'all' | 'screen'>('all');
  const [showMonitors, setShowMonitors] = useState(true);
  const [zoom, setZoom] = useState(1);
  const [lastUpdate, setLastUpdate] = useState<number | null>(null);
  const [liveNow, setLiveNow] = useState(() => Date.now());
  const [pageVisible, setPageVisible] = useState(() => document.visibilityState !== 'hidden');

  const points = view?.points ?? EMPTY_POINTS;
  const hasPoints = points.length > 0;

  const viewRef = useRef<TrajectoryView | null>(null);
  viewRef.current = view;
  const seqRef = useRef(0);
  const fullLoadingRef = useRef(false);
  const profileRef = useRef('');

  useEffect(() => {
    if (!active) return;
    const token = ++seqRef.current;
    const profile = `${range}|${state.empty}|${state.sessionVersion}|${reloadKey}`;
    const shouldFit = profileRef.current !== profile;
    profileRef.current = profile;
    const { startTs, endTs } = rangeBounds(range);
    fullLoadingRef.current = true;
    setLoading(true);
    setError(null);
    Promise.all([
      getTraceEnabled(),
      getTrajectory(startTs, endTs, MAX_POINTS),
      getMonitorLayout()
    ])
      .then(([on, data, monitors]) => {
        if (token !== seqRef.current) return;
        setEnabled(on);
        setView(data);
        setLayout(monitors);
        setProgress(1);
        setPlaying(false);
        setLastUpdate(Date.now());
        if (shouldFit) {
          setFitMode('all');
          setFitKey((k) => k + 1);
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
  }, [active, range, state.empty, state.sessionVersion, reloadKey]);

  useEffect(() => {
    if (!active) {
      setPlaying(false);
      setConfirmClear(false);
    }
  }, [active]);

  useEffect(() => {
    const onVisibility = () => setPageVisible(document.visibilityState !== 'hidden');
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, []);

  useEffect(() => {
    if (!active || !hasPoints) return;
    const timer = window.setInterval(() => setLiveNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active, hasPoints]);

  useEffect(() => {
    if (!active || enabled !== true || playing || !pageVisible) return;
    let alive = true;
    let inFlight = false;
    const poll = () => {
      if (!alive || inFlight || fullLoadingRef.current) return;
      if (document.visibilityState === 'hidden') return;
      const token = seqRef.current;
      const cur = viewRef.current;
      const { startTs, endTs } = rangeBounds(range);
      inFlight = true;
      if (!cur || !cur.points.length) {
        getTrajectory(startTs, endTs, MAX_POINTS)
          .then((data) => {
            if (!alive || token !== seqRef.current) return;
            setView(data);
            setLastUpdate(Date.now());
            if (data.points.length) {
              setFitMode('all');
              setFitKey((k) => k + 1);
            }
          })
          .catch(() => {})
          .finally(() => {
            inFlight = false;
          });
        return;
      }
      const lastTs = cur.points[cur.points.length - 1].ts;
      getTrajectory(startTs, endTs, MAX_POINTS, lastTs)
        .then((data) => {
          if (!alive || token !== seqRef.current) return;
          setView((prev) => mergeTrajectory(prev, data, startTs));
          setLastUpdate(Date.now());
        })
        .catch(() => {})
        .finally(() => {
          inFlight = false;
        });
    };
    const timer = window.setInterval(poll, POLL_MS);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [active, enabled, playing, pageVisible, range]);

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

  const span = useMemo(() => {
    if (!points.length) return null;
    return {
      startTs: view?.startTs ?? points[0].ts,
      endTs: view?.endTs ?? points[points.length - 1].ts
    };
  }, [points, view]);

  const shown = useMemo(() => visibleCount(points, progress), [points, progress]);
  const currentTs = shown > 0 ? points[shown - 1].ts : null;

  const distanceKm = useMemo(() => {
    if (shown < 2) return 0;
    let px = 0;
    for (let i = 1; i < shown; i++) {
      if (points[i].ts - points[i - 1].ts > TRACE_GAP_MS) continue;
      px += Math.hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y);
    }
    return (px * 2.54) / 96 / 100000;
  }, [points, shown]);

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
        setView({ points: [], truncated: false, startTs: null, endTs: null });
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
    if (!points.length) return;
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
                title={lastUpdate ? '最后更新 ' + fmtClock(lastUpdate) : undefined}
              >
                <i />实时 · {fmtAgo(lastUpdate, liveNow)}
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
              <b className="mono">{points.length.toLocaleString('en-US')}</b>
              {view?.truncated ? <em className="traj-chip">已抽稀</em> : null}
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
              points={points}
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
