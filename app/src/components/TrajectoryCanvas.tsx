import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react';
import { useSize } from '../charts/useSize';
import type { MonitorLayout, TracePoint } from '../ipc/types';

/**
 * 鼠标轨迹画布（0.9.30 POC）。
 *
 * - 把虚拟桌面坐标按「等比例 + 8% padding」适配进画布；单点 / 全同坐标居中显示；
 * - 画出虚拟桌面外框与每块显示器矩形（主屏高亮、标注尺寸），屏幕外压暗；
 * - 折线按时间渐变（蓝 → 青 → 白），点太多时按 stride 抽稀，只画折线不画点；
 * - 滚轮缩放 0.5×–20×（以鼠标位置为锚点）、拖动平移；平移/缩放后视图被限制在屏幕附近，
 *   不会把内容拖丢；双击或置 fitKey 重新适配；
 * - 回放进度用 progress(0–1) 表示，只绘制到该时刻为止的点。
 */

const PADDING = 0.08;
const MIN_ZOOM = 0.5;
const MAX_ZOOM = 20;
/** 可见点数超过此值只画折线不画点，避免糊成一片。 */
const DOT_LIMIT = 1500;
/** 单帧最多绘制的折线段数；超过按 stride 抽稀（点很多时保住回放帧率）。 */
const MAX_DRAW_POINTS = 20000;
/** 折线按时间分成 24 段着色，一次一笔，避免每点一次 stroke。 */
const BUCKETS = 24;
const GRID = 48;
/** 平移/缩放后至少留在视口内的屏幕像素，避免内容被拖丢。 */
const KEEP_VISIBLE = 80;
/** 相邻采样点间隔超过该阈值（ms）视为暂停/休眠断点，不画跨屏飞线。 */
export const TRACE_GAP_MS = 3000;

const START_COLOR = '#35d0a5';
const END_COLOR = '#ff9f0a';
const MONITOR_LINE = 'rgba(255,255,255,.22)';
const PRIMARY_LINE = 'rgba(41,151,255,.75)';
const MONITOR_FILL = 'rgba(255,255,255,.025)';
const OUTSIDE_DIM = 'rgba(0,0,0,.5)';

/** 时间渐变：蓝 → 青 → 白。 */
const RAMP: Array<[number, number, number]> = [
  [41, 151, 255],
  [34, 211, 238],
  [245, 245, 247]
];

function colorAt(t: number): string {
  const x = Math.min(1, Math.max(0, t));
  const seg = x < 0.5 ? 0 : 1;
  const f = x < 0.5 ? x / 0.5 : (x - 0.5) / 0.5;
  const a = RAMP[seg];
  const b = RAMP[seg + 1];
  const c = (i: number) => Math.round(a[i] + (b[i] - a[i]) * f);
  return `rgb(${c(0)},${c(1)},${c(2)})`;
}

/** 回放进度对应的可见点数（含端点，至少 1 个）。 */
export function visibleCount(points: TracePoint[], progress: number): number {
  if (!points.length) return 0;
  if (progress >= 1) return points.length;
  const start = points[0].ts;
  const end = points[points.length - 1].ts;
  if (end <= start) return progress <= 0 ? 1 : points.length;
  if (progress <= 0) return 1;
  const target = start + (end - start) * Math.min(1, Math.max(0, progress));
  let lo = 0;
  let hi = points.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (points[mid].ts <= target) lo = mid;
    else hi = mid - 1;
  }
  return lo + 1;
}

interface View {
  scale: number;
  tx: number;
  ty: number;
}

interface Box {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

function boxOfPoints(points: TracePoint[]): Box | null {
  if (!points.length) return null;
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const p of points) {
    if (p.x < minX) minX = p.x;
    if (p.x > maxX) maxX = p.x;
    if (p.y < minY) minY = p.y;
    if (p.y > maxY) maxY = p.y;
  }
  return { minX, minY, maxX, maxY };
}

function boxOfLayout(layout: MonitorLayout | null): Box | null {
  if (!layout) return null;
  const live = layout.monitors.filter((m) => m.width > 0 && m.height > 0);
  if (layout.virtualWidth > 0 && layout.virtualHeight > 0) {
    return {
      minX: layout.virtualX,
      minY: layout.virtualY,
      maxX: layout.virtualX + layout.virtualWidth,
      maxY: layout.virtualY + layout.virtualHeight
    };
  }
  if (!live.length) return null;
  let minX = Infinity;
  let maxX = -Infinity;
  let minY = Infinity;
  let maxY = -Infinity;
  for (const m of live) {
    minX = Math.min(minX, m.x);
    maxX = Math.max(maxX, m.x + m.width);
    minY = Math.min(minY, m.y);
    maxY = Math.max(maxY, m.y + m.height);
  }
  return { minX, minY, maxX, maxY };
}

function unionBox(a: Box | null, b: Box | null): Box | null {
  if (!a) return b;
  if (!b) return a;
  return {
    minX: Math.min(a.minX, b.minX),
    minY: Math.min(a.minY, b.minY),
    maxX: Math.max(a.maxX, b.maxX),
    maxY: Math.max(a.maxY, b.maxY)
  };
}

export interface TrajectoryCanvasProps {
  points: TracePoint[];
  /** 虚拟桌面 / 显示器布局；null 时只画轨迹。 */
  layout: MonitorLayout | null;
  /** 0–1；1 表示显示全部点。 */
  progress: number;
  /** 每次变化都按 fitMode 重新适配视图（append 新点不会触发）。 */
  fitKey: number;
  /** 'all' = 屏幕 ∪ 轨迹；'screen' = 只适配屏幕范围。 */
  fitMode: 'all' | 'screen';
  /** 缩放倍数（相对适配视图）变化回调。 */
  onZoomChange?: (zoom: number) => void;
  /** 画布主动切换适配模式（如双击适配内容）时通知父组件同步。 */
  onFitModeChange?: (mode: 'all' | 'screen') => void;
}

export function TrajectoryCanvas({ points, layout, progress, fitKey, fitMode, onZoomChange, onFitModeChange }: TrajectoryCanvasProps) {
  const { ref: wrapRef, w, h } = useSize<HTMLDivElement>();
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const viewRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const fitRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const lastKeyRef = useRef('');

  const pointsBox = useMemo(() => boxOfPoints(points), [points]);
  const screenBox = useMemo(() => boxOfLayout(layout), [layout]);
  const contentBox = useMemo(() => unionBox(screenBox, pointsBox), [screenBox, pointsBox]);

  const timeSpan = useMemo(() => {
    if (!points.length) return null;
    return { start: points[0].ts, end: points[points.length - 1].ts };
  }, [points]);

  const layoutKey = useMemo(() => {
    if (!layout) return '';
    return [
      layout.virtualX,
      layout.virtualY,
      layout.virtualWidth,
      layout.virtualHeight,
      layout.monitors.map((m) => [m.x, m.y, m.width, m.height, m.primary ? 1 : 0].join(',')).join(';')
    ].join('|');
  }, [layout]);

  /** 适配视图：等比例、居中、留 8% padding；退化坐标（单点/全同）居中且不除零。 */
  const computeFit = useCallback((mode: 'all' | 'screen'): View => {
    const box = mode === 'screen' ? (screenBox ?? contentBox) : contentBox;
    if (!box || w <= 0 || h <= 0) return { scale: 1, tx: w / 2, ty: h / 2 };
    const availW = Math.max(1, w * (1 - PADDING * 2));
    const availH = Math.max(1, h * (1 - PADDING * 2));
    const spanX = box.maxX - box.minX;
    const spanY = box.maxY - box.minY;
    const sx = spanX > 0 ? availW / spanX : Infinity;
    const sy = spanY > 0 ? availH / spanY : Infinity;
    let scale = Math.min(sx, sy);
    if (!Number.isFinite(scale)) scale = 1;
    const cx = (box.minX + box.maxX) / 2;
    const cy = (box.minY + box.maxY) / 2;
    return { scale, tx: w / 2 - cx * scale, ty: h / 2 - cy * scale };
  }, [screenBox, contentBox, w, h]);

  const computeFitRef = useRef(computeFit);
  computeFitRef.current = computeFit;

  /** 把视图限制在内容（屏幕 ∪ 轨迹，若无则回退屏幕）范围附近：至少保留 KEEP_VISIBLE 像素可见。 */
  const clampView = useCallback((view: View): View => {
    const box = contentBox ?? screenBox;
    if (!box || w <= 0 || h <= 0) return view;
    const keepX = Math.min(KEEP_VISIBLE, Math.max(24, w * 0.12));
    const keepY = Math.min(KEEP_VISIBLE, Math.max(24, h * 0.12));
    const scale = view.scale;
    // 约束：box 的屏幕矩形右/下边 ≥ keep，左/上边 ≤ 画布边长 - keep
    const loX = keepX - box.maxX * scale;
    const hiX = w - keepX - box.minX * scale;
    const loY = keepY - box.maxY * scale;
    const hiY = h - keepY - box.minY * scale;
    // 区间通常非空（w - 2*keep + 屏幕宽*scale > 0）；万一为空则居中对齐，绝不把内容甩出视口。
    const tx = loX <= hiX ? Math.min(hiX, Math.max(loX, view.tx)) : w / 2 - ((box.minX + box.maxX) / 2) * scale;
    const ty = loY <= hiY ? Math.min(hiY, Math.max(loY, view.ty)) : h / 2 - ((box.minY + box.maxY) / 2) * scale;
    if (tx === view.tx && ty === view.ty) return view;
    return { scale, tx, ty };
  }, [screenBox, contentBox, w, h]);

  const clampRef = useRef(clampView);
  clampRef.current = clampView;

  const draw = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas || w <= 0 || h <= 0) return;
    const view = viewRef.current;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const shown = visibleCount(points, progress);
    const firstTs = points.length ? points[0].ts : 0;
    const lastTs = points.length ? points[points.length - 1].ts : 0;
    // 相同视图/相同数据时跳过重绘（父组件每次轮询重渲染也会触发本回调）。
    const key = [
      w, h, dpr,
      view.scale.toFixed(5), view.tx.toFixed(2), view.ty.toFixed(2),
      progress.toFixed(5), shown, points.length, firstTs, lastTs, layoutKey
    ].join(',');
    if (lastKeyRef.current === key) return;
    lastKeyRef.current = key;

    const bw = Math.round(w * dpr);
    const bh = Math.round(h * dpr);
    if (canvas.width !== bw || canvas.height !== bh) {
      canvas.width = bw;
      canvas.height = bh;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    // 背景静态网格
    ctx.lineWidth = 1;
    ctx.strokeStyle = 'rgba(255,255,255,.045)';
    for (let gx = GRID; gx < w; gx += GRID) {
      ctx.beginPath();
      ctx.moveTo(gx + 0.5, 0);
      ctx.lineTo(gx + 0.5, h);
      ctx.stroke();
    }
    for (let gy = GRID; gy < h; gy += GRID) {
      ctx.beginPath();
      ctx.moveTo(0, gy + 0.5);
      ctx.lineTo(w, gy + 0.5);
      ctx.stroke();
    }

    const X = (x: number) => view.tx + x * view.scale;
    const Y = (y: number) => view.ty + y * view.scale;

    // ---- 屏幕边界：显示器矩形 + 屏幕外压暗 + 主屏高亮 + 尺寸标注 ----
    if (layout) {
      const monitors = layout.monitors.filter((m) => m.width > 0 && m.height > 0);
      if (monitors.length) {
        ctx.fillStyle = MONITOR_FILL;
        for (const m of monitors) {
          ctx.fillRect(X(m.x), Y(m.y), m.width * view.scale, m.height * view.scale);
        }
        // 屏幕外压暗：整个画布减去各显示器矩形（even-odd 挖洞）
        ctx.beginPath();
        ctx.rect(0, 0, w, h);
        for (const m of monitors) {
          ctx.rect(X(m.x), Y(m.y), m.width * view.scale, m.height * view.scale);
        }
        ctx.fillStyle = OUTSIDE_DIM;
        ctx.fill('evenodd');

        ctx.font = '11px "JetBrains Mono", ui-monospace, monospace';
        ctx.textBaseline = 'alphabetic';
        monitors.forEach((m, i) => {
          const mx = X(m.x);
          const my = Y(m.y);
          const mw = m.width * view.scale;
          const mh = m.height * view.scale;
          if (mw < 1 || mh < 1) return;
          ctx.lineWidth = m.primary ? 1.5 : 1;
          ctx.strokeStyle = m.primary ? PRIMARY_LINE : MONITOR_LINE;
          ctx.strokeRect(mx, my, mw, mh);
          // 标注尺寸（矩形太小时不标注，避免糊成一片）
          const onScreen = mx < w && mx + mw > 0 && my < h && my + mh > 0;
          if (!onScreen || mw < 96 || mh < 34) return;
          const label = (m.primary ? '主屏' : '显示器 ' + (i + 1)) + '  ' + Math.round(m.width) + '×' + Math.round(m.height);
          const textW = ctx.measureText(label).width;
          const bx = mx + 8;
          const by = my + 8;
          ctx.fillStyle = 'rgba(0,0,0,.55)';
          ctx.fillRect(bx - 4, by - 2, textW + 8, 18);
          ctx.fillStyle = m.primary ? 'rgba(156,202,255,.95)' : 'rgba(255,255,255,.55)';
          ctx.fillText(label, bx, by + 11);
        });

        // 虚拟桌面外框（虚线），多屏时能看出整体范围
        const vx = X(layout.virtualX);
        const vy = Y(layout.virtualY);
        const vw = layout.virtualWidth * view.scale;
        const vh = layout.virtualHeight * view.scale;
        if (vw > 1 && vh > 1) {
          ctx.setLineDash([6, 5]);
          ctx.lineWidth = 1;
          ctx.strokeStyle = 'rgba(255,255,255,.30)';
          ctx.strokeRect(vx, vy, vw, vh);
          ctx.setLineDash([]);
        }
      }
    }

    if (!points.length || !timeSpan) return;

    // ---- 轨迹折线：按时间分桶着色，点太多时按 stride 抽稀 ----
    const span = Math.max(1, timeSpan.end - timeSpan.start);
    const stride = shown > MAX_DRAW_POINTS ? Math.ceil(shown / MAX_DRAW_POINTS) : 1;
    const paths: Path2D[] = [];
    for (let i = 0; i < BUCKETS; i++) paths.push(new Path2D());
    const addSeg = (a: TracePoint, b: TracePoint) => {
      if (b.ts - a.ts > TRACE_GAP_MS) return;
      const t = Math.min(1, Math.max(0, (b.ts - timeSpan.start) / span));
      const bi = Math.min(BUCKETS - 1, Math.max(0, Math.floor(t * BUCKETS)));
      const path = paths[bi];
      path.moveTo(X(a.x), Y(a.y));
      path.lineTo(X(b.x), Y(b.y));
    };
    let prevIdx = 0;
    for (let i = stride; i < shown; i += stride) {
      addSeg(points[prevIdx], points[i]);
      prevIdx = i;
    }
    if (shown > 1 && prevIdx !== shown - 1) addSeg(points[prevIdx], points[shown - 1]);

    ctx.lineJoin = 'round';
    ctx.lineCap = 'round';
    ctx.lineWidth = 1.3;
    for (let i = 0; i < BUCKETS; i++) {
      ctx.strokeStyle = colorAt((i + 0.5) / BUCKETS);
      ctx.globalAlpha = 0.92;
      ctx.stroke(paths[i]);
    }
    ctx.globalAlpha = 1;

    // 点很多时只画折线。
    if (stride === 1 && shown <= DOT_LIMIT) {
      for (let i = 0; i < shown; i++) {
        const p = points[i];
        const t = (p.ts - timeSpan.start) / span;
        ctx.beginPath();
        ctx.arc(X(p.x), Y(p.y), 2, 0, Math.PI * 2);
        ctx.globalAlpha = 0.85;
        ctx.fillStyle = colorAt(t);
        ctx.fill();
      }
      ctx.globalAlpha = 1;
    }

    const marker = (p: TracePoint, color: string) => {
      const cx = X(p.x);
      const cy = Y(p.y);
      ctx.beginPath();
      ctx.arc(cx, cy, 6, 0, Math.PI * 2);
      ctx.fillStyle = 'rgba(0,0,0,.65)';
      ctx.fill();
      ctx.beginPath();
      ctx.arc(cx, cy, 6, 0, Math.PI * 2);
      ctx.lineWidth = 2;
      ctx.strokeStyle = color;
      ctx.stroke();
      ctx.beginPath();
      ctx.arc(cx, cy, 2, 0, Math.PI * 2);
      ctx.fillStyle = color;
      ctx.fill();
    };
    marker(points[0], START_COLOR);
    if (shown > 1) marker(points[shown - 1], END_COLOR);
  }, [points, progress, w, h, layoutKey, layout, timeSpan]);

  const drawRef = useRef(draw);
  drawRef.current = draw;

  // 只在 fitKey / fitMode / 屏幕布局 / 画布尺寸变化时重新适配；append 新点不重置视图。
  useEffect(() => {
    const fit = computeFitRef.current(fitMode);
    fitRef.current = fit;
    viewRef.current = fit;
    onZoomChange?.(1);
    drawRef.current();
  }, [fitKey, fitMode, layoutKey, w, h, onZoomChange]);

  useEffect(() => {
    draw();
  }, [draw]);

  // 滚轮缩放：原生监听以便 preventDefault（React 的 wheel 是 passive）。
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      const fit = fitRef.current;
      const view = viewRef.current;
      const minScale = (fit.scale || 1) * MIN_ZOOM;
      const maxScale = (fit.scale || 1) * MAX_ZOOM;
      const factor = Math.exp(-e.deltaY * 0.0015);
      const nextScale = Math.min(maxScale, Math.max(minScale, view.scale * factor));
      if (nextScale === view.scale) return;
      const rect = canvas.getBoundingClientRect();
      const mx = e.clientX - rect.left;
      const my = e.clientY - rect.top;
      const wx = (mx - view.tx) / view.scale;
      const wy = (my - view.ty) / view.scale;
      const next = clampRef.current({ scale: nextScale, tx: mx - wx * nextScale, ty: my - wy * nextScale });
      viewRef.current = next;
      onZoomChange?.(next.scale / (fit.scale || 1));
      drawRef.current();
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', onWheel);
  }, [onZoomChange]);

  const onPointerDown = (e: ReactPointerEvent<HTMLCanvasElement>) => {
    if (e.button !== 0) return;
    e.currentTarget.setPointerCapture(e.pointerId);
    dragRef.current = { x: e.clientX, y: e.clientY };
    setDragging(true);
  };

  const onPointerMove = (e: ReactPointerEvent<HTMLCanvasElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    const dx = e.clientX - drag.x;
    const dy = e.clientY - drag.y;
    drag.x = e.clientX;
    drag.y = e.clientY;
    const view = viewRef.current;
    viewRef.current = clampRef.current({ scale: view.scale, tx: view.tx + dx, ty: view.ty + dy });
    drawRef.current();
  };

  const endDrag = (e: ReactPointerEvent<HTMLCanvasElement>) => {
    if (!dragRef.current) return;
    dragRef.current = null;
    setDragging(false);
    if (e.currentTarget.hasPointerCapture(e.pointerId)) {
      e.currentTarget.releasePointerCapture(e.pointerId);
    }
  };

  /** 双击：重新适配内容（屏幕 ∪ 轨迹）。 */
  const fitAll = () => {
    const fit = computeFitRef.current('all');
    fitRef.current = fit;
    viewRef.current = fit;
    onFitModeChange?.('all');
    onZoomChange?.(1);
    drawRef.current();
  };

  return (
    <div className={'traj-canvas-wrap' + (dragging ? ' is-dragging' : '')} ref={wrapRef}>
      <canvas
        ref={canvasRef}
        className="traj-canvas"
        role="img"
        aria-label={
          '鼠标移动轨迹，共 ' + points.length + ' 个点，回放进度 ' + Math.round(progress * 100) + '%'
          + (layout ? '，' + layout.monitors.length + ' 块显示器，虚拟桌面 ' + layout.virtualWidth + '×' + layout.virtualHeight : '')
        }
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onDoubleClick={fitAll}
      />
    </div>
  );
}
