import { useEffect, useMemo, useState } from 'react';
import { useApp } from '../app/store';
import { useReducedMotion } from '../app/useReducedMotion';
import { isTauri, loadKeyboard, loadMouse, loadStats } from '../ipc/client';
import type { HeatType, HistDim, MouseExtra, RangeKey } from '../ipc/types';
import { usePageData } from '../state/usePageData';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { localDateKey, useMonotonic } from '../state/useMonotonic';
import { KeyboardCanvas } from '../keyboard/KeyboardCanvas';
import { MouseSvg } from '../mouse/MouseSvg';
import { LineChart } from '../charts/LineChart';
import { Histogram } from '../charts/Histogram';
import { WeekHeatmap } from '../charts/WeekHeatmap';
import { CalendarHeatmap } from '../charts/CalendarHeatmap';
import { MonthHeatmap } from '../charts/MonthHeatmap';
import { DataPage } from './DataPage';

const HIST_OPTS: Array<[HistDim, string]> = [
  ['top20', '前 20 键'],
  ['hours', '时段'],
  ['gaps', '间隔']
];

const HEAT_OPTS: Array<[HeatType, string]> = [
  ['week', '周×时'],
  ['cal', '365 天'],
  ['month', '当月']
];

function formatDuration(seconds: number): string {
  if (!seconds || seconds <= 0) return '0m';
  const totalMin = Math.floor(seconds / 60);
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (totalMin > 0) return `${totalMin}m`;
  return '< 1m';
}

function fmtNum(v: number, empty: boolean): string {
  return empty ? '0' : Math.round(v).toLocaleString('en-US');
}

interface Props {
  active: boolean;
}

export function StatsPage({ active }: Props) {
  const { state, dispatch } = useApp();
  const reduceMotion = useReducedMotion();
  const range = state.ranges.stats;
  const overviewActive = active && state.statsTab === 'overview';

  // 概览主统计数据
  const { data } = usePageData(`stats:${range}`, () => loadStats(range));
  const statsOverlay = useLiveOverlay(data, overviewActive);

  // 实时热力双卡数据（键盘与鼠标，30 天范围回落至 7 天以匹配后端支持范围）
  const deviceRange: RangeKey = range === 'month' ? 'week' : range;
  const { data: kbData } = usePageData(`keyboard:${deviceRange}`, () => loadKeyboard(deviceRange));
  const kbOverlay = useLiveOverlay(kbData, overviewActive);

  const { data: mouseData } = usePageData(`mouse:${deviceRange}`, () => loadMouse(deviceRange));
  const mouseOverlay = useLiveOverlay(mouseData, overviewActive);

  const [lineReadout, setLineReadout] = useState('');
  const [histReadout, setHistReadout] = useState('');
  const [heatReadout, setHeatReadout] = useState('');

  const line = data?.line;
  const hist = data?.histograms[state.hist];
  const activeHeat: HeatType = range === '24h' ? 'week' : state.heat;
  const heat = data?.heatmaps[activeHeat];
  const heatOpts = range === '24h' ? HEAT_OPTS.filter(([v]) => v === 'week') : HEAT_OPTS;

  useEffect(() => {
    if (line) setLineReadout(state.empty ? '该时段无记录' : line.peakText);
  }, [line, state.empty]);

  useEffect(() => {
    if (hist) setHistReadout(state.empty ? '该时段无记录' : hist.readout);
  }, [hist, state.empty]);

  useEffect(() => {
    if (heat) setHeatReadout(state.empty ? '无记录' : heat.readout);
  }, [heat, state.empty]);

  // 顶部 4-KPI 实时增量与单调防回退
  const dateKey = localDateKey();
  const statsMonotonicKey = `${range}|${state.empty}|${dateKey}|${state.sessionVersion}`;
  const skipStatsMono = range === '24h';
  const totalActions = useMonotonic(
    (data?.summary.actions ?? 0) + statsOverlay.keysTotal + statsOverlay.clicksTotal,
    statsMonotonicKey,
    skipStatsMono
  );
  const totalKeys = useMonotonic(
    (data?.summary.keys ?? 0) + statsOverlay.keysTotal,
    statsMonotonicKey,
    skipStatsMono
  );
  const totalClicks = useMonotonic(
    (data?.summary.clicks ?? 0) + statsOverlay.clicksTotal,
    statsMonotonicKey,
    skipStatsMono
  );
  const activeSeconds = state.empty ? 0 : (data?.summary.activeSeconds ?? 0);

  // 键盘实时热力图数据合成
  const kbStats = useMemo(() => {
    const base = kbData?.keyStats ?? [];
    if (!kbOverlay.keysTotal) return base;
    return base
      .map((s) => ({ ...s, count: s.count + (kbOverlay.keyCount.get(s.keyId) || 0) }))
      .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
  }, [kbData, kbOverlay]);

  const kbCounts = useMemo(() => {
    const map = new Map<string, number>();
    kbStats.forEach((s) => map.set(s.label, s.count));
    return map;
  }, [kbStats]);

  const kbMaxCount = state.empty || state.viewReset ? 0 : (kbStats[0]?.count ?? 0);
  const deviceMonotonicKey = `${deviceRange}|${state.empty}|${dateKey}|${state.sessionVersion}`;
  const skipDeviceMono = deviceRange === '24h';
  const kbTotal = useMonotonic(
    (kbData?.total ?? 0) + kbOverlay.keysTotal,
    deviceMonotonicKey,
    skipDeviceMono
  );

  // 鼠标俯视实时热力图数据合成
  const liveMouse = useMemo(() => {
    const base: MouseExtra = mouseData?.extra ?? {
      clicks: { left: 0, right: 0, middle: 0, side1: 0, side2: 0, total: 0 },
      wheel: [0, 0],
      peakSpeed: 0,
      moveKm: 0
    };
    const factor = mouseData?.factor ?? 1;
    if (!mouseOverlay.clicksTotal && !mouseOverlay.wheel[0] && !mouseOverlay.wheel[1] && !mouseOverlay.movePx) {
      return { extra: base, factor };
    }
    return {
      factor,
      extra: {
        ...base,
        clicks: {
          left: base.clicks.left + mouseOverlay.clicks[0],
          right: base.clicks.right + mouseOverlay.clicks[1],
          middle: base.clicks.middle + mouseOverlay.clicks[2],
          side1: base.clicks.side1 + mouseOverlay.clicks[3],
          side2: base.clicks.side2 + mouseOverlay.clicks[4],
          total: base.clicks.total + mouseOverlay.clicksTotal
        },
        wheel: [
          base.wheel[0] + mouseOverlay.wheel[0],
          base.wheel[1] + mouseOverlay.wheel[1]
        ] as [number, number],
        moveKm: base.moveKm + (mouseOverlay.movePx * 2.54) / 96 / 100000
      }
    };
  }, [mouseData, mouseOverlay]);

  const mouseMoveKm = useMonotonic(
    liveMouse.extra.moveKm * liveMouse.factor,
    deviceMonotonicKey,
    skipDeviceMono
  );

  const rangeHint = range === 'month' ? '近 7 天' : null;

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="stats" aria-label="概览">
      <div className="ov-subbar">
        <div className="hp-subtabs" role="tablist" aria-label="概览视图">
          <button
            type="button"
            role="tab"
            aria-selected={state.statsTab === 'overview'}
            onClick={() => dispatch({ type: 'setStatsTab', tab: 'overview' })}
          >
            趋势概览
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={state.statsTab === 'detail'}
            onClick={() => dispatch({ type: 'setStatsTab', tab: 'detail' })}
          >
            历史明细
          </button>
        </div>
      </div>

      {state.statsTab === 'detail' ? (
        <DataPage active={active && state.statsTab === 'detail'} />
      ) : (
        <div className="ov-body">
          {/* 4-KPI 紧凑摘要条 */}
          <div className="hp-kpi-strip">
            <div className="hp-kpi">
              <span className="hp-kpi-label">总动作</span>
              <b className="hp-kpi-value mono">{fmtNum(totalActions, state.empty)}</b>
            </div>
            <div className="hp-kpi">
              <span className="hp-kpi-label">键盘按键</span>
              <b className="hp-kpi-value mono">{fmtNum(totalKeys, state.empty)}</b>
            </div>
            <div className="hp-kpi">
              <span className="hp-kpi-label">鼠标点击</span>
              <b className="hp-kpi-value mono">{fmtNum(totalClicks, state.empty)}</b>
            </div>
            <div className="hp-kpi">
              <span className="hp-kpi-label">活跃时长</span>
              <b className="hp-kpi-value mono">{formatDuration(activeSeconds)}</b>
            </div>
          </div>

          {/* 输入活跃趋势卡片 */}
          <div className="hp-card ov-trend-card">
            <div className="hp-card-head">
              <span className="hp-card-title">输入活跃趋势</span>
              <span className="hp-card-meta" id="lineUnit">{line?.unit ?? '次/分'}</span>
              <div className="hp-card-spacer" />
              <span className="line-readout mono" id="lineReadout">{lineReadout}</span>
            </div>
            <div className="chart ov-trend-chart" id="lineChart">
              {line && <LineChart series={line} onReadout={setLineReadout} />}
            </div>
          </div>

          {/* 实时热力双卡行：键盘实时热力图 + 鼠标俯视实时热力图 左右并排 */}
          <div className="ov-live-row">
            <div className="hp-card ov-live-kb">
              <div className="hp-card-head">
                <span className="hp-card-title">键盘实时热力图</span>
                {rangeHint && <span className="hp-card-meta">{rangeHint}</span>}
                <div className="hp-card-spacer" />
                <span className="hp-card-meta mono">{fmtNum(kbTotal, state.empty)} 次</span>
                <button
                  type="button"
                  className="hp-card-link"
                  onClick={() => { window.location.hash = '#/keyboard'; }}
                >
                  详情 →
                </button>
              </div>
              <div className="ov-kb-stage">
                <KeyboardCanvas
                  active={overviewActive}
                  layout={state.layout}
                  disp="all"
                  counts={kbCounts}
                  maxCount={kbMaxCount}
                  sel={null}
                  paused={state.paused}
                  empty={state.empty}
                  reduce={reduceMotion}
                  minU={15}
                  maxU={28}
                  interactive={false}
                />
              </div>
            </div>

            <div className="hp-card ov-live-mouse">
              <div className="hp-card-head">
                <span className="hp-card-title">鼠标俯视实时热力图</span>
                {rangeHint && <span className="hp-card-meta">{rangeHint}</span>}
                <div className="hp-card-spacer" />
                <span className="hp-card-meta mono">{state.empty ? '0.0' : mouseMoveKm.toFixed(1)} km</span>
                <button
                  type="button"
                  className="hp-card-link"
                  onClick={() => { window.location.hash = '#/mouse'; }}
                >
                  详情 →
                </button>
              </div>
              <div className="ov-mouse-stage">
                <MouseSvg
                  extra={liveMouse.extra}
                  factor={liveMouse.factor}
                  empty={state.empty}
                  active={overviewActive}
                  compact
                />
              </div>
            </div>
          </div>

          {/* 下方双列分析卡片 */}
          <div className="stat-mid">
            <div className="hp-card ov-chart-card">
              <div className="hp-card-head">
                <span className="hp-card-title">分布直方图</span>
                <div className="seg" id="histSeg" role="group" aria-label="直方图视图">
                  {HIST_OPTS.map(([v, label]) => (
                    <button
                      key={v}
                      type="button"
                      data-v={v}
                      aria-pressed={state.hist === v}
                      onClick={() => dispatch({ type: 'setHist', hist: v })}
                    >
                      {label}
                    </button>
                  ))}
                </div>
                <div className="hp-card-spacer" />
                <span className="hp-card-meta" id="histReadout">{histReadout}</span>
              </div>
              <div className="chart ov-sub-chart" id="histChart">
                {hist && <Histogram chart={hist} empty={state.empty} onReadout={setHistReadout} />}
              </div>
            </div>

            <div className="hp-card ov-chart-card">
              <div className="hp-card-head">
                <span className="hp-card-title">活跃热力图</span>
                <div className="seg" id="heatSeg" role="group" aria-label="热力图视图">
                  {heatOpts.map(([v, label]) => (
                    <button
                      key={v}
                      type="button"
                      data-v={v}
                      aria-pressed={activeHeat === v}
                      onClick={() => dispatch({ type: 'setHeat', heat: v })}
                    >
                      {label}
                    </button>
                  ))}
                </div>
                <div className="hp-card-spacer" />
                <span className="hp-card-meta" id="heatReadout">{heatReadout}</span>
              </div>
              <div className="chart ov-sub-chart" id="heatChart">
                {heat && activeHeat === 'week' && <WeekHeatmap chart={heat} empty={state.empty} onReadout={setHeatReadout} />}
                {heat && activeHeat === 'cal' && <CalendarHeatmap chart={heat} empty={state.empty} onReadout={setHeatReadout} />}
                {heat && activeHeat === 'month' && <MonthHeatmap chart={heat} empty={state.empty} onReadout={setHeatReadout} />}
              </div>
            </div>
          </div>

          <div className="page-mask" id="statsMask" hidden={!state.empty}>
            <div className="mask-title">还没有数据，先在键盘或鼠标上敲几下</div>
            <div className="mask-note">{isTauri ? '数据已清空，点「开始记录」后继续统计。' : '示例数据已清空。'}</div>
            <button className="mask-btn" type="button" onClick={() => dispatch({ type: 'restore' })}>
              {isTauri ? '开始记录' : '恢复演示数据'}
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
