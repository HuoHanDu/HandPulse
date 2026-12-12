import { useMemo, useState } from 'react';
import { useApp, type Cell } from '../app/store';
import { isTauri, loadMouse } from '../ipc/client';
import { usePageData } from '../state/usePageData';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { localDateKey, useMonotonic } from '../state/useMonotonic';
import { ScreenGrid } from '../mouse/ScreenGrid';
import { MetricList } from '../mouse/MetricList';
import { MouseSvg } from '../mouse/MouseSvg';
import { TrajectoryPage } from './TrajectoryPage';

function zoneOf(x: number, y: number): string {
  const nx = (x + 0.5) / 32;
  const ny = (y + 0.5) / 18;
  if (Math.abs(nx - 0.52) < 0.13 && Math.abs(ny - 0.62) < 0.15) return '准星区';
  if (nx > 0.75 && ny < 0.26) return '小地图';
  if (nx < 0.17 && ny < 0.19) return '菜单';
  return '其他区';
}

function fmtMoveSummary(km: number): string {
  if (!Number.isFinite(km) || km <= 0) return '0 m';
  if (km >= 1) return `${km.toFixed(1)} km`;
  return `${Math.round(km * 1000).toLocaleString('en-US')} m`;
}

interface Props {
  active: boolean;
}

export function MousePage({ active }: Props) {
  const { state, dispatch } = useApp();
  const range = state.ranges.mouse;
  const isHeatmapTab = state.mouseTab === 'heatmap';
  const { data } = usePageData(`mouse:${range}`, () => loadMouse(range));
  const overlay = useLiveOverlay(data, active && isHeatmapTab);
  const [hoverCell, setHoverCell] = useState<Cell | null>(null);

  const extra = useMemo(() => {
    const base = data?.extra ?? {
      clicks: { left: 0, right: 0, middle: 0, side1: 0, side2: 0, total: 0 },
      wheel: [0, 0] as [number, number],
      peakSpeed: 0,
      moveKm: 0
    };
    if (!overlay.clicksTotal && !overlay.wheel[0] && !overlay.wheel[1] && !overlay.movePx) return base;
    return {
      ...base,
      clicks: {
        left: base.clicks.left + overlay.clicks[0],
        right: base.clicks.right + overlay.clicks[1],
        middle: base.clicks.middle + overlay.clicks[2],
        side1: base.clicks.side1 + overlay.clicks[3],
        side2: base.clicks.side2 + overlay.clicks[4],
        total: base.clicks.total + overlay.clicksTotal
      },
      wheel: [base.wheel[0] + overlay.wheel[0], base.wheel[1] + overlay.wheel[1]] as [number, number],
      moveKm: base.moveKm + (overlay.movePx * 2.54) / 96 / 100000
    };
  }, [data, overlay]);

  const grid = useMemo(() => {
    const base = data?.grid ?? [];
    if (!overlay.grid.size) return base;
    const map = new Map<string, number>();
    base.forEach((g) => map.set(g.x + ',' + g.y, g.v));
    overlay.grid.forEach((v, k) => map.set(k, (map.get(k) || 0) + v));
    return Array.from(map.entries()).map(([k, v]) => {
      const [x, y] = k.split(',').map(Number);
      return { x, y, v };
    });
  }, [data, overlay]);

  const moveGrid = useMemo(() => {
    const base = data?.moveGrid ?? [];
    if (!overlay.moveGrid.size) return base;
    const map = new Map<string, number>();
    base.forEach((g) => map.set(g.x + ',' + g.y, g.v));
    overlay.moveGrid.forEach((v, k) => map.set(k, (map.get(k) || 0) + v));
    return Array.from(map.entries()).map(([k, v]) => {
      const [x, y] = k.split(',').map(Number);
      return { x, y, v };
    });
  }, [data, overlay]);

  const monotonicKey = `${range}|${state.empty}|${localDateKey()}|${state.sessionVersion}`;
  const skipMonotonic = range === '24h';
  const liveClicks = data ? data.summary.clicks + overlay.clicksTotal : 0;
  const liveActions = data ? data.summary.actions + overlay.clicksTotal : 0;
  const liveMoveKm = data ? data.summary.moveKm + (overlay.movePx * 2.54) / 96 / 100000 : 0;
  const clicksTotal = useMonotonic(liveClicks, monotonicKey, skipMonotonic);
  const actionsTotal = useMonotonic(liveActions, monotonicKey, skipMonotonic);
  const moveKmTotal = useMonotonic(liveMoveKm, monotonicKey, skipMonotonic);
  const summary = data
    ? {
        ...data.summary,
        clicks: clicksTotal,
        actions: actionsTotal,
        moveKm: moveKmTotal
      }
    : data;

  const cells = state.layer === 'clicks' ? grid : moveGrid;
  const factor = state.layer === 'clicks' ? (data?.factor ?? 1) : 1;
  const displayFactor = state.empty ? 0 : factor;
  const unit = state.layer === 'clicks' ? '次' : '点';

  const layerTotal = useMemo(() => cells.reduce((a, g) => a + g.v, 0), [cells]);
  const cellLookup = useMemo(() => {
    const map = new Map<string, number>();
    cells.forEach((g) => map.set(`${g.x},${g.y}`, g.v));
    return map;
  }, [cells]);

  let gridFoot = '准星区 —';
  if (data) {
    const cross = cells.reduce((a, g) => a + (zoneOf(g.x, g.y) === '准星区' ? g.v : 0), 0);
    gridFoot = state.empty
      ? '当前范围无记录'
      : `准星区 ${Math.round(cross * displayFactor).toLocaleString('en-US')} ${unit}（${layerTotal > 0 ? ((cross / layerTotal) * 100).toFixed(1) : '0.0'}%）`;
  }

  const activeCell = state.cell ?? hoverCell;
  const activeCellRaw = activeCell ? (cellLookup.get(`${activeCell.x},${activeCell.y}`) ?? 0) : 0;
  const activeCellVal = Math.round(activeCellRaw * displayFactor);
  const activeCellShare = layerTotal > 0 ? ((activeCellRaw / layerTotal) * 100).toFixed(1) : '0.0';

  const clickFactor = state.empty ? 0 : (data?.factor ?? 1);
  const clicks = extra.clicks;
  const sideTotal = clicks.side1 + clicks.side2;
  const breakdownItems: Array<{ label: string; raw: number; color: string }> = [
    { label: '左键', raw: clicks.left, color: '#2997ff' },
    { label: '右键', raw: clicks.right, color: '#35d0a5' },
    { label: '中键', raw: clicks.middle, color: '#f5a623' },
    { label: '侧键', raw: sideTotal, color: '#a78bfa' }
  ];
  const rawBreakdownSum = clicks.left + clicks.right + clicks.middle + sideTotal;
  const breakdownTotal = clicks.total > 0 ? clicks.total : rawBreakdownSum;
  const breakdownDisplayTotal = Math.round(breakdownTotal * clickFactor);

  const rangePrefix =
    state.ranges.mouse === 'session'
      ? '本次'
      : state.ranges.mouse === '24h'
        ? '近 24 小时'
        : state.ranges.mouse === 'week'
          ? '近 7 天'
          : '今天';

  const summaryLine = state.empty
    ? '移动或点击一下鼠标即可开始记录。'
    : !data
      ? '正在读取鼠标数据…'
      : `${rangePrefix}累计点击 ${(summary?.clicks ?? 0).toLocaleString('en-US')} 次 · 移动约 ${fmtMoveSummary(summary?.moveKm ?? 0)}`;

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="mouse" aria-label="鼠标使用">
      <div className="mouse-topbar">
        <div className="hp-subtabs" id="mouseTabSeg" role="tablist" aria-label="鼠标视图切换">
          <button
            type="button"
            role="tab"
            aria-selected={isHeatmapTab}
            aria-pressed={isHeatmapTab}
            onClick={() => dispatch({ type: 'setMouseTab', tab: 'heatmap' })}
          >
            热力与按键
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={!isHeatmapTab}
            aria-pressed={!isHeatmapTab}
            onClick={() => dispatch({ type: 'setMouseTab', tab: 'trajectory' })}
          >
            移动轨迹
          </button>
        </div>
        <span className="mouse-summary-text">
          {isHeatmapTab ? summaryLine : '轨迹仅保存在本机，不参与分享卡，随保留期自动清理'}
        </span>
      </div>

      {!isHeatmapTab ? (
        <TrajectoryPage active={active && !isHeatmapTab} embedded />
      ) : (
        <>
          <div className="mouse-main-grid">
            <div className="hp-card mouse-svg-card">
              <div className="mouse-card-head">
                <div className="mouse-card-titles">
                  <span className="mouse-card-title">鼠标按键热力</span>
                  <span className="mouse-card-sub">实时按键高亮与频次分布</span>
                </div>
                <span className="mouse-card-tag">{data?.rangeLabel ?? '今日'}</span>
              </div>
              <div className="mouseshape">
                <MouseSvg
                  extra={extra}
                  factor={data?.factor ?? 1}
                  empty={state.empty}
                  active={active && isHeatmapTab}
                />
              </div>
              <div className="mouse-card-foot">
                <span>按下鼠标按键或滚动滚轮时实时点亮</span>
              </div>
            </div>

            <div className="hp-card mouse-grid-card">
              <div className="mouse-card-head">
                <div className="mouse-card-titles">
                  <span className="mouse-card-title">屏幕热力分布</span>
                  <span className="mouse-card-sub">主屏 32 × 18 网格</span>
                </div>
                <div className="seg" id="layerSeg" role="group" aria-label="热力图层">
                  {([['clicks', '点击热力'], ['move', '移动热力']] as const).map(([v, label]) => (
                    <button
                      key={v}
                      type="button"
                      data-v={v}
                      aria-pressed={state.layer === v}
                      onClick={() => {
                        setHoverCell(null);
                        dispatch({ type: 'setLayer', layer: v });
                        dispatch({ type: 'setCell', cell: null });
                      }}
                    >
                      {label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="screenwrap">
                <ScreenGrid
                  cells={cells}
                  factor={factor}
                  layer={state.layer}
                  empty={state.empty}
                  cell={state.cell}
                  onHover={(cell) => setHoverCell(cell)}
                  onLeave={() => setHoverCell(null)}
                  onSelect={(cell) => {
                    const same = state.cell && state.cell.x === cell.x && state.cell.y === cell.y;
                    dispatch({ type: 'setCell', cell: same ? null : cell });
                  }}
                />
              </div>

              <div className="mouse-cell-strip">
                {activeCell ? (
                  <>
                    <div className="mouse-cell-info">
                      <span className="mouse-cell-coord mono">({activeCell.x}, {activeCell.y})</span>
                      <span className="mouse-cell-zone">{zoneOf(activeCell.x, activeCell.y)}</span>
                      <span className="mouse-cell-val mono">
                        {activeCellVal.toLocaleString('en-US')} {unit}
                      </span>
                      <span className="mouse-cell-share mono">占 {activeCellShare}%</span>
                    </div>
                    {state.cell ? (
                      <button
                        type="button"
                        className="mouse-cell-clear"
                        onClick={() => dispatch({ type: 'setCell', cell: null })}
                      >
                        清除选择 ×
                      </button>
                    ) : (
                      <span className="mouse-cell-hint">点击锁定该格</span>
                    )}
                  </>
                ) : (
                  <>
                    <span className="mouse-cell-hint">点击网格查看单格读数</span>
                    <span className="mouse-cell-foot mono">{gridFoot}</span>
                  </>
                )}
              </div>

              <div className="page-mask" id="mouseMask" hidden={!state.empty}>
                <div className="mask-title">移动一下鼠标</div>
                <div className="mask-note">
                  {isTauri ? '数据已清空，点「开始记录」后继续统计。' : '示例数据已清空。'}
                </div>
                <button
                  className="mask-btn"
                  type="button"
                  onClick={() => dispatch({ type: 'restore' })}
                >
                  {isTauri ? '开始记录' : '恢复演示数据'}
                </button>
              </div>
            </div>
          </div>

          <div className="mouse-bottom-grid">
            <div className="hp-card mouse-breakdown-card">
              <div className="mouse-card-head">
                <div className="mouse-card-titles">
                  <span className="mouse-card-title">点击构成</span>
                  <span className="mouse-card-sub">各按键占比分布</span>
                </div>
                <span className="mouse-card-tag mono">
                  {breakdownDisplayTotal.toLocaleString('en-US')} 次
                </span>
              </div>

              <div className="mouse-stackbar" aria-label="点击构成占比条">
                {breakdownItems.map((item) => {
                  const pct = breakdownTotal > 0 && !state.empty ? (item.raw / breakdownTotal) * 100 : 0;
                  return (
                    <i
                      key={item.label}
                      style={{ width: `${pct.toFixed(2)}%`, background: item.color }}
                      title={`${item.label} ${pct.toFixed(1)}%`}
                    />
                  );
                })}
              </div>

              <div className="mouse-breakdown-rows">
                {breakdownItems.map((item) => {
                  const count = Math.round(item.raw * clickFactor);
                  const pctText = breakdownTotal > 0 && !state.empty
                    ? `${((item.raw / breakdownTotal) * 100).toFixed(1)}%`
                    : '0.0%';
                  return (
                    <div className="mouse-bd-row" key={item.label}>
                      <span className="mouse-bd-label">
                        <i style={{ background: item.color }} />
                        {item.label}
                      </span>
                      <span className="mouse-bd-val mono">{count.toLocaleString('en-US')}</span>
                      <span className="mouse-bd-pct mono">{pctText}</span>
                    </div>
                  );
                })}
              </div>
            </div>

            <div className="hp-card mouse-metrics-card">
              <div className="mouse-card-head">
                <div className="mouse-card-titles">
                  <span className="mouse-card-title">鼠标指标</span>
                  <span className="mouse-card-sub">点击、滚轮与运动表现</span>
                </div>
                <span className="mouse-card-tag">{data?.rangeLabel ?? '今日'}</span>
              </div>
              <MetricList extra={extra} factor={data?.factor ?? 1} empty={state.empty} />
            </div>
          </div>
        </>
      )}
    </section>
  );
}
