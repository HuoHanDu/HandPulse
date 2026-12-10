import { useEffect, useMemo, useRef, useState, type ChangeEvent } from 'react';
import { useApp } from '../app/store';
import { getMonitorLayout, getTraceEnabled, getTrajectory } from '../ipc/client';
import type { MonitorLayout, RangeKey, TracePoint, TrajectoryView } from '../ipc/types';
import { TrajectoryCanvas, visibleCount } from '../components/TrajectoryCanvas';

/**
 * 鼠标移动轨迹页（0.9.30 POC）。
 *
 * 数据来自 `get_trajectory`（轨迹记录默认关闭，开启后才采集）；页面本身只读，
 * 开关与清除入口在设置页「采集」组。轨迹不进入分享卡、不改现有统计口径。
 *
 * 实时性：首次/范围切换/dataVersion 变化时全量拉取；页面可见、已开启且未回放时
 * 每 2s 用 sinceTs 增量拉取并 append（不重置缩放）。回放时暂停轮询，进度按 ~30fps 推进。
 */

interface Props {
  active: boolean;
}

const EMPTY_POINTS: TracePoint[] = [];
/** 回放全程时长（毫秒），按真实时间比例推进。 */
const PLAYBACK_MS = 16000;
/** 单次查询上限（后端会按此抽稀并置 truncated）。 */
const MAX_POINTS = 60000;
/** 增量刷新间隔（后端 sinceTs 增量很轻，1s 一次才够“实时”）。 */
const POLL_MS = 1000;
/** 回放进度提交间隔（~30fps），避免 60fps 重渲染拖慢主线程。 */
const PLAYBACK_FRAME_MS = 33;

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

/** 「刚刚 / N 秒前」：实时更新状态点旁边的相对时间。 */
function fmtAgo(lastUpdate: number | null, now: number): string {
  if (lastUpdate === null) return '等待数据';
  const sec = Math.max(0, Math.round((now - lastUpdate) / 1000));
  if (sec <= 1) return '刚刚';
  return sec + ' 秒前';
}

/** 把增量结果 append 到已有视图；超过上限时丢最旧的点。 */
function mergeTrajectory(prev: TrajectoryView | null, inc: TrajectoryView): TrajectoryView {
  if (!prev || !prev.points.length) return inc;
  const lastTs = prev.points[prev.points.length - 1].ts;
  const fresh = inc.points.filter((p) => p.ts > lastTs);
  if (!fresh.length) return prev;
  let merged = prev.points.concat(fresh);
  if (merged.length > MAX_POINTS) merged = merged.slice(merged.length - MAX_POINTS);
  return {
    points: merged,
    truncated: prev.truncated || inc.truncated,
    startTs: merged[0].ts,
    endTs: merged[merged.length - 1].ts
  };
}

export function TrajectoryPage({ active }: Props) {
  const { state } = useApp();
  const range = state.ranges.trajectory;

  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [view, setView] = useState<TrajectoryView | null>(null);
  const [layout, setLayout] = useState<MonitorLayout | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reloadKey, setReloadKey] = useState(0);

  const [progress, setProgress] = useState(1);
  const [playing, setPlaying] = useState(false);
  const [fitKey, setFitKey] = useState(0);
  const [fitMode, setFitMode] = useState<'all' | 'screen'>('all');
  const [zoom, setZoom] = useState(1);
  const [lastUpdate, setLastUpdate] = useState<number | null>(null);
  /** 用于把「实时 · N 秒前」刷新成当前时间显示。 */
  const [liveNow, setLiveNow] = useState(() => Date.now());
  /** 窗口最小化/隐藏时暂停轮询，恢复可见立即补一次。 */
  const [pageVisible, setPageVisible] = useState(() => document.visibilityState !== 'hidden');

  const points = view?.points ?? EMPTY_POINTS;
  const hasPoints = points.length > 0;

  // 轮询回调里需要读到最新视图，避免把 old closure 的 points 当成最后一点。
  const viewRef = useRef<TrajectoryView | null>(null);
  viewRef.current = view;
  // 全量/增量的世代号：范围切换后丢弃晚到的旧响应。
  const seqRef = useRef(0);
  const pollBusyRef = useRef(false);
  // 用于区分「首次/范围切换/手动重试」（需要重新适配视图）与「dataVersion 刷新」（保留缩放）。
  const profileRef = useRef('');

  // 进入页面 / 范围变化 / 数据版本变化 / 手动重试时重新拉取。
  useEffect(() => {
    if (!active) return;
    const token = ++seqRef.current;
    const profile = `${range}|${state.empty}|${reloadKey}`;
    const shouldFit = profileRef.current !== profile;
    profileRef.current = profile;
    const { startTs, endTs } = rangeBounds(range);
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
        if (token === seqRef.current) setLoading(false);
      });
  }, [active, range, state.dataVersion, state.empty, reloadKey]);

  // 离开页面时停止回放。
  useEffect(() => {
    if (!active) setPlaying(false);
  }, [active]);

  // 窗口不可见（最小化/切到后台）时暂停轮询；恢复可见时立即补一次。
  useEffect(() => {
    const onVisibility = () => setPageVisible(document.visibilityState !== 'hidden');
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, []);

  // 「实时 · 刚刚 / N 秒前」的相对时间每秒刷新一次（轮询本身也在更新 lastUpdate）。
  useEffect(() => {
    if (!active || !hasPoints) return;
    const timer = window.setInterval(() => setLiveNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [active, hasPoints]);

  // 实时增量刷新：页面可见、已开启、且不在回放时每秒拉一次。
  useEffect(() => {
    if (!active || enabled !== true || playing || !pageVisible) return;
    const token = seqRef.current;
    const poll = () => {
      if (pollBusyRef.current || token !== seqRef.current) return;
      if (document.visibilityState === 'hidden') return;
      const cur = viewRef.current;
      const { startTs, endTs } = rangeBounds(range);
      pollBusyRef.current = true;
      if (!cur || !cur.points.length) {
        // 还没收到任何点：做一次全量，拿到第一段数据后自动适配视图。
        getTrajectory(startTs, endTs, MAX_POINTS)
          .then((data) => {
            if (token !== seqRef.current) return;
            // 全量结果才替换视图；空结果也保留（此时本来就没有数据）。
            setView(data);
            setLastUpdate(Date.now());
            if (data.points.length) {
              setFitMode('all');
              setFitKey((k) => k + 1);
            }
          })
          .catch(() => {})
          .finally(() => {
            pollBusyRef.current = false;
          });
        return;
      }
      const lastTs = cur.points[cur.points.length - 1].ts;
      getTrajectory(startTs, endTs, MAX_POINTS, lastTs)
        .then((data) => {
          if (token !== seqRef.current) return;
          // 增量可能为空（points=[]、startTs/endTs=null）：此时保留原有 span 和视图，
          // 只更新「最后检查时间」。
          if (data.points.length) setView((prev) => mergeTrajectory(prev, data));
          setLastUpdate(Date.now());
        })
        .catch(() => {})
        .finally(() => {
          pollBusyRef.current = false;
        });
    };
    poll();
    const timer = window.setInterval(poll, POLL_MS);
    return () => {
      window.clearInterval(timer);
      pollBusyRef.current = false;
    };
  }, [active, enabled, playing, pageVisible, range, state.dataVersion]);

  // 回放：按真实时间比例把 progress 从 0 推到 1；提交频率限制在 ~30fps。
  useEffect(() => {
    if (!playing) return;
    let raf = 0;
    let last = performance.now();
    const tick = (now: number) => {
      const dt = now - last;
      if (dt >= PLAYBACK_FRAME_MS) {
        last = now;
        setProgress((prev) => Math.min(1, prev + dt / PLAYBACK_MS));
      }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing]);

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

  const fitContent = () => {
    setFitMode('all');
    setFitKey((k) => k + 1);
  };

  const fitScreen = () => {
    setFitMode('screen');
    setFitKey((k) => k + 1);
  };

  const goSettings = () => {
    window.location.hash = '#/settings';
  };

  const screenText = layout ? layout.monitors.length + ' 块屏 · ' + layout.virtualWidth + '×' + layout.virtualHeight : '';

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
              <span className="ph-meta traj-ph-hint">滚轮缩放 · 拖动平移 · 双击适配</span>
              {screenText ? <span className="ph-meta traj-ph-screen">{screenText}</span> : null}
              <div className="ph-spacer" />
              {playing ? (
                <span className="traj-live is-paused"><i />回放中 · 暂停实时刷新</span>
              ) : loading ? (
                <span className="traj-live is-loading"><i />读取中…</span>
              ) : (
                <span
                  className="traj-live"
                  title={lastUpdate ? '最后更新 ' + fmtClock(lastUpdate) : undefined}
                ><i />实时 · {fmtAgo(lastUpdate, liveNow)}</span>
              )}
              <span className="ph-meta mono traj-zoom">{zoom.toFixed(1)}×</span>
              <button className="tbtn" type="button" onClick={fitContent}>适配内容</button>
              <button className="tbtn" type="button" onClick={fitScreen}>适配屏幕</button>
            </div>
            <TrajectoryCanvas
              points={points}
              layout={layout}
              progress={progress}
              fitKey={fitKey}
              fitMode={fitMode}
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
