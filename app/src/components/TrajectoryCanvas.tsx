import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react';
import { useSize } from '../charts/useSize';
import type { TracePoint } from '../ipc/types';

/**
 * 鼠标轨迹画布（0.9.30 POC）。
 *
 * - 把虚拟桌面坐标按「等比例 + 8% padding」适配进画布；单点 / 全同坐标居中显示；
 * - 折线按时间渐变（蓝 → 青 → 白），点太多时只画折线；
 * - 滚轮缩放 0.5×–20×（以鼠标位置为锚点）、拖动平移、双击或外部 resetKey 重置；
 * - 回放进度用 progress(0–1) 表示，只绘制到该时刻为止的点。
 */

const PADDING = 0.08;
const MIN_ZOOM = 0.5;
const MAX_ZOOM = 20;
/** 可见点数超过此值只画折线不画点，避免糊成一片。 */
const DOT_LIMIT = 1500;
/** 折线按时间分成 24 段着色，一次一笔，避免每点一次 stroke。 */
const BUCKETS = 24;
const GRID = 48;

const START_COLOR = '#35d0a5';
const END_COLOR = '#ff9f0a';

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

export interface TrajectoryCanvasProps {
  points: TracePoint[];
  /** 0–1；1 表示显示全部点。 */
  progress: number;
  /** 变化时重置缩放/平移。 */
  resetKey: number;
  /** 缩放倍数（相对适配视图）变化回调。 */
  onZoomChange?: (zoom: number) => void;
}

export function TrajectoryCanvas({ points, progress, resetKey, onZoomChange }: TrajectoryCanvasProps) {
  const { ref: wrapRef, w, h } = useSize<HTMLDivElement>();
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const viewRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const fitRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const [dragging, setDragging] = useState(false);

  const bbox = useMemo(() => {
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
    return { minX, maxX, minY, maxY, spanX: maxX - minX, spanY: maxY - minY };
  }, [points]);

  const timeSpan = useMemo(() => {
    if (!points.length) return null;
    return { start: points[0].ts, end: points[points.length - 1].ts };
  }, [points]);

  /** 适配视图：等比例、居中、留 8% padding；退化坐标（单点/全同）居中且不除零。 */
  const fitView = useCallback((): View => {
    if (!bbox || w <= 0 || h <= 0) return { scale: 1, tx: w / 2, ty: h / 2 };
    const availW = Math.max(1, w * (1 - PADDING * 2));
    const availH = Math.max(1, h * (1 - PADDING * 2));
    const sx = bbox.spanX > 0 ? availW / bbox.spanX : Infinity;
    const sy = bbox.spanY > 0 ? availH / bbox.spanY : Infinity;
    let scale = Math.min(sx, sy);
    if (!Number.isFinite(scale)) scale = 1;
    const cx = (bbox.minX + bbox.maxX) / 2;
    const cy = (bbox.minY + bbox.maxY) / 2;
    return { scale, tx: w / 2 - cx * scale, ty: h / 2 - cy * scale };
  }, [bbox, w, h]);

  // 数据 / 尺寸 / 重置按钮变化时回到适配视图。
  useEffect(() => {
    const fit = fitView();
    fitRef.current = fit;
    viewRef.current = fit;
    onZoomChange?.(1);
  }, [fitView, resetKey, onZoomChange]);

  const draw = useCallback(() => {
    const canvas = canvasRef.current;
    if (!canvas || !bbox || !timeSpan || w <= 0 || h <= 0) return;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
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

    const view = viewRef.current;
    const X = (x: number) => view.tx + x * view.scale;
    const Y = (y: number) => view.ty + y * view.scale;
    const shown = visibleCount(points, progress);
    const span = Math.max(1, timeSpan.end - timeSpan.start);

    const paths: Path2D[] = [];
    for (let i = 0; i < BUCKETS; i++) paths.push(new Path2D());
    for (let i = 1; i < shown; i++) {
      const a = points[i - 1];
      const b = points[i];
      const t = Math.min(1, Math.max(0, (b.ts - timeSpan.start) / span));
      const bi = Math.min(BUCKETS - 1, Math.max(0, Math.floor(t * BUCKETS)));
      const path = paths[bi];
      path.moveTo(X(a.x), Y(a.y));
      path.lineTo(X(b.x), Y(b.y));
    }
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
    if (shown <= DOT_LIMIT) {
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
  }, [bbox, timeSpan, points, progress, w, h]);

  const drawRef = useRef(draw);
  drawRef.current = draw;

  // resetKey 也在依赖里：仅按「重置」时也要重画（其余参数未变）。
  useEffect(() => {
    draw();
  }, [draw, resetKey]);

  // 滚轮缩放：原生监听以便 preventDefault（React 的 wheel 是 passive）。
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onWheel = (e: WheelEvent) => {
      if (!bbox) return;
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
      viewRef.current = { scale: nextScale, tx: mx - wx * nextScale, ty: my - wy * nextScale };
      onZoomChange?.(nextScale / (fit.scale || 1));
      drawRef.current();
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', onWheel);
  }, [bbox, onZoomChange]);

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
    viewRef.current = { scale: view.scale, tx: view.tx + dx, ty: view.ty + dy };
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

  const resetView = () => {
    viewRef.current = fitRef.current;
    onZoomChange?.(1);
    drawRef.current();
  };

  return (
    <div className={'traj-canvas-wrap' + (dragging ? ' is-dragging' : '')} ref={wrapRef}>
      <canvas
        ref={canvasRef}
        className="traj-canvas"
        role="img"
        aria-label={'鼠标移动轨迹，共 ' + points.length + ' 个点，回放进度 ' + Math.round(progress * 100) + '%'}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onDoubleClick={resetView}
      />
    </div>
  );
}
