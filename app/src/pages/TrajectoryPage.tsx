import { useEffect, useMemo, useState, type ChangeEvent } from 'react';
import { useApp } from '../app/store';
import { getTraceEnabled, getTrajectory } from '../ipc/client';
import type { RangeKey, TracePoint, TrajectoryView } from '../ipc/types';
import { TrajectoryCanvas, visibleCount } from '../components/TrajectoryCanvas';

/**
 * 鼠标移动轨迹页（0.9.30 POC）。
 *
 * 数据来自 `get_trajectory`（轨迹记录默认关闭，开启后才采集）；页面本身只读，
 * 开关与清除入口在设置页「采集」组。轨迹不进入分享卡、不改现有统计口径。
 */

interface Props {
  active: boolean;
}

const EMPTY_POINTS: TracePoint[] = [];
/** 回放全程时长（毫秒），按真实时间比例推进。 */
const PLAYBACK_MS = 16000;

function pad2(n: number): string {
  return (n < 10 ? '0' : '') + n;
}

function startOfLocalDay(ts: number): number {
  const d = new Date(ts);
  return new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
}

/** 今日 / 近 7 天 / 近 30 天（与 stats 口径一致）。 */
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

export function TrajectoryPage({ active }: Props) {
  const { state } = useApp();
  const range = state.ranges.trajectory;

  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [view, setView] = useState<TrajectoryView | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);

  const [progress, setProgress] = useState(1);
  const [playing, setPlaying] = useState(false);
  const [resetKey, setResetKey] = useState(0);
  const [zoom, setZoom] = useState(1);

  // 进入页面 / 范围变化 / 数据版本变化 / 手动重试时重新拉取。
  useEffect(() => {
    if (!active) return;
    let alive = true;
    const { startTs, endTs } = rangeBounds(range);
    setLoading(true);
    setError(null);
    Promise.all([getTraceEnabled(), getTrajectory(startTs, endTs)])
      .then(([on, data]) => {
        if (!alive) return;
        setEnabled(on);
        setView(data);
        setProgress(1);
        setPlaying(false);
      })
      .catch((err: unknown) => {
        if (!alive) return;
        setError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [active, range, state.dataVersion, state.empty, reloadKey]);

  // 离开页面时停止回放。
  useEffect(() => {
    if (!active) setPlaying(false);
  }, [active]);

  // 回放：按真实时间比例把 progress 从 0 推到 1。
  useEffect(() => {
    if (!playing) return;
    let raf = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = now - last;
      last = now;
      setProgress((prev) => Math.min(1, prev + dt / PLAYBACK_MS));
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing]);

  useEffect(() => {
    if (playing && progress >= 1) setPlaying(false);
  }, [playing, progress]);

  const points = view?.points ?? EMPTY_POINTS;

  const span = useMemo(() => {
    if (!points.length) return null;
    return {
      startTs: view?.startTs ?? points[0].ts,
      endTs: view?.endTs ?? points[points.length - 1].ts
    };
  }, [points, view]);

  // 估算距离：相邻点 hypot 求和，px → km 按 96 DPI（px*2.54/96/100000）。
  const distanceKm = useMemo(() => {
    if (points.length < 2) return 0;
    let px = 0;
    for (let i = 1; i < points.length; i++) {
      px += Math.hypot(points[i].x - points[i - 1].x, points[i].y - points[i - 1].y);
    }
    return (px * 2.54) / 96 / 100000;
  }, [points]);

  const shown = useMemo(() => visibleCount(points, progress), [points, progress]);
  const currentTs = shown > 0 ? points[shown - 1].ts : null;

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

  const goSettings = () => {
    window.location.hash = '#/settings';
  };

  const hasPoints = points.length > 0;

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="trajectory" aria-label="移动轨迹">
      <header className="g-head">
        <h1>移动轨迹</h1>
        <p className="traj-note">
          轨迹仅保存在本机，不参与分享卡，并随数据保留期清理；在设置中关闭后不再采集新的轨迹。
        </p>
      </header>

      {error && !hasPoints ? (
        <div className="traj-empty">
          <div className="traj-empty-title">读取轨迹失败</div>
          <div className="traj-empty-note">{error}</div>
          <button className="mask-btn" type="button" onClick={() => setReloadKey((k) => k + 1)}>重试</button>
        </div>
      ) : enabled === null ? (
        <div className="traj-empty">
          <div className="traj-empty-note">正在读取轨迹…</div>
        </div>
      ) : enabled === false ? (
        <div className="traj-empty">
          <div className="traj-empty-title">未开启轨迹记录</div>
          <div className="traj-empty-note">
            开启后会记录光标位置与时间，仅存本机，不参与分享卡，随保留期清理；默认关闭。
          </div>
          <button className="mask-btn" type="button" onClick={goSettings}>去设置开启</button>
        </div>
      ) : !hasPoints ? (
        <div className="traj-empty">
          <div className="traj-empty-title">还没有轨迹数据</div>
          <div className="traj-empty-note">移动鼠标后再来看。</div>
        </div>
      ) : (
        <>
          <div className="traj-stats">
            <div className="traj-stat">
              <span>点数</span>
              <b className="mono">{points.length.toLocaleString('en-US')}</b>
              {view?.truncated ? <em className="traj-chip">数据已抽稀</em> : null}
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
            <div className="traj-stat">
              <span>当前时间</span>
              <b className="mono">{currentTs !== null ? fmtClock(currentTs) : '—'}</b>
            </div>
          </div>

          {error ? <div className="traj-error">读取轨迹失败：{error}（下面是上一次成功的数据）</div> : null}

          <div className="panel traj-panel">
            <div className="ph">
              <span className="ph-title">轨迹画布</span>
              <span className="ph-meta">滚轮缩放 · 拖动平移 · 双击重置</span>
              <div className="ph-spacer" />
              <span className="ph-meta mono">{loading ? '读取中…' : zoom.toFixed(1) + '×'}</span>
              <button className="tbtn" type="button" onClick={() => setResetKey((k) => k + 1)}>重置视图</button>
            </div>
            <TrajectoryCanvas
              points={points}
              progress={progress}
              resetKey={resetKey}
              onZoomChange={setZoom}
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
    </section>
  );
}
