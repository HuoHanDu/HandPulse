import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent
} from 'react';
import { useSize } from '../charts/useSize';
import type { MonitorLayout } from '../ipc/types';

/**
 * 高性能鼠标轨迹画布（双层离屏缓存 + 连续折线 + 零拷贝 TypedArray 缓冲）。
 *
 * - 离屏层（offscreenRef）缓存静态网格、显示器边界与已绘制轨迹折线；
 * - 实时增量点到达时，通过 `appendLive(fromIndex, toIndex)` 仅向离屏层补画 Δ 段，
 *   再单次 `drawImage` 合成至可见画布并补画起止标记（O(Δ)，< 0.3ms）；
 * - 拖拽 / 缩放 / 回放 / 全量重载时执行分桶连续折线重绘，并用 rAF 节流交互重绘，
 *   大点数（> 2000）自动切 `butt`/`bevel` 避免 Skia 圆形端点细分开销。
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
/** 实时时间跨度偏移超过此比例时触发一次全量重绘以重新均衡渐变色。 */
const SPAN_DRIFT_RATIO = 0.05;
/** 高点数抽稀模式下，增量末端最多直接补画的点数；超过后做一次全量重绘。 */
const MAX_TIP_APPEND_STRIDED = 2000;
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

const BUCKET_COLORS: readonly string[] = Array.from({ length: BUCKETS }, (_, i) =>
  colorAt((i + 0.5) / BUCKETS)
);

export interface TraceBox {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

/** 扁平零拷贝轨迹缓冲视图，由 TrajectoryPage 持有并在原位增量写入。 */
export interface TraceBufferView {
  ts: Float64Array;
  x: Int32Array;
  y: Int32Array;
  /** 有效数据起始偏移（懒裁剪头指针）。 */
  head: number;
  /** 有效点数，物理区间为 [head, head + len)。 */
  len: number;
  /** TypedArray 总容量。 */
  cap: number;
  /** 全量加载 / 清除 / 压实 / 裁剪时递增。 */
  version: number;
  /** 实时增量追加计数。 */
  appendCount: number;
  /** 增量维护的点集包围盒（len === 0 时为 null）。 */
  box: TraceBox | null;
}

export interface TrajectoryCanvasHandle {
  /** 增量绘制新到达的实时段 [fromIndex .. toIndex)（逻辑索引），在下一 rAF 合批执行。 */
  appendLive: (fromIndex: number, toIndex: number) => void;
  /** 强制重新绘制离屏缓存并合成到可见画布。 */
  redraw: () => void;
}

/** 回放进度对应的可见点数（含端点，至少 1 个）。 */
export function visibleCount(buf: TraceBufferView, progress: number): number {
  const len = buf.len;
  if (len <= 0) return 0;
  if (progress >= 1) return len;
  const head = buf.head;
  const ts = buf.ts;
  const start = ts[head];
  const end = ts[head + len - 1];
  if (end <= start) return progress <= 0 ? 1 : len;
  if (progress <= 0) return 1;
  const target = start + (end - start) * Math.min(1, Math.max(0, progress));
  let lo = 0;
  let hi = len - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (ts[head + mid] <= target) lo = mid;
    else hi = mid - 1;
  }
  return lo + 1;
}

interface View {
  scale: number;
  tx: number;
  ty: number;
}

interface OffscreenMeta {
  w: number;
  h: number;
  dpr: number;
  bw: number;
  bh: number;
  scale: number;
  tx: number;
  ty: number;
  layoutKey: string;
  version: number;
  drawnLen: number;
  fullDrawLen: number;
  progress: number;
  spanStart: number;
  spanEnd: number;
  stride: number;
  dotsDrawn: boolean;
}

function boxOfLayout(layout: MonitorLayout | null): TraceBox | null {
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

function unionBox(a: TraceBox | null, b: TraceBox | null): TraceBox | null {
  if (!a) return b;
  if (!b) return a;
  return {
    minX: Math.min(a.minX, b.minX),
    minY: Math.min(a.minY, b.minY),
    maxX: Math.max(a.maxX, b.maxX),
    maxY: Math.max(a.maxY, b.maxY)
  };
}

function drawMarker(ctx: CanvasRenderingContext2D, cx: number, cy: number, color: string) {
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
}

export interface TrajectoryCanvasProps {
  buffer: TraceBufferView;
  /** 仅在全量加载 / 清除 / 压实时递增；普通实时 append 不变，避免触发整页重绘。 */
  bufferVersion: number;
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

const TrajectoryCanvasInner = forwardRef<TrajectoryCanvasHandle, TrajectoryCanvasProps>(function TrajectoryCanvas(
  { buffer, bufferVersion, layout, progress, fitKey, fitMode, onZoomChange, onFitModeChange },
  ref
) {
  const { ref: wrapRef, w, h } = useSize<HTMLDivElement>();
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const offscreenRef = useRef<HTMLCanvasElement | null>(null);
  const offscreenMetaRef = useRef<OffscreenMeta | null>(null);
  const viewRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const fitRef = useRef<View>({ scale: 1, tx: 0, ty: 0 });
  const dragRef = useRef<{ x: number; y: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const lastKeyRef = useRef('');

  const bufferRef = useRef(buffer);
  bufferRef.current = buffer;
  const progressRef = useRef(progress);
  progressRef.current = progress;
  const layoutRef = useRef(layout);
  layoutRef.current = layout;
  const sizeRef = useRef({ w, h });
  sizeRef.current = { w, h };

  // rAF 调度：分别合批实时增量 append 与拖拽/滚轮交互重绘
  const pendingAppendRef = useRef<{ from: number; to: number } | null>(null);
  const appendRafRef = useRef(0);
  const interactionRafRef = useRef(0);
  const pendingZoomRef = useRef<number | null>(null);

  const screenBox = useMemo(() => boxOfLayout(layout), [layout]);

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
  const layoutKeyRef = useRef(layoutKey);
  layoutKeyRef.current = layoutKey;

  /** 适配视图：等比例、居中、留 8% padding；退化坐标（单点/全同）居中且不除零。 */
  const computeFit = useCallback((mode: 'all' | 'screen'): View => {
    const contentBox = unionBox(screenBox, bufferRef.current.box);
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
  }, [screenBox, w, h]);

  const computeFitRef = useRef(computeFit);
  computeFitRef.current = computeFit;

  /** 把视图限制在内容（屏幕 ∪ 轨迹，若无则回退屏幕）范围附近：至少保留 KEEP_VISIBLE 像素可见。 */
  const clampView = useCallback((view: View): View => {
    const contentBox = unionBox(screenBox, bufferRef.current.box);
    const box = contentBox ?? screenBox;
    if (!box || w <= 0 || h <= 0) return view;
    const keepX = Math.min(KEEP_VISIBLE, Math.max(24, w * 0.12));
    const keepY = Math.min(KEEP_VISIBLE, Math.max(24, h * 0.12));
    const scale = view.scale;
    const loX = keepX - box.maxX * scale;
    const hiX = w - keepX - box.minX * scale;
    const loY = keepY - box.maxY * scale;
    const hiY = h - keepY - box.minY * scale;
    const tx = loX <= hiX ? Math.min(hiX, Math.max(loX, view.tx)) : w / 2 - ((box.minX + box.maxX) / 2) * scale;
    const ty = loY <= hiY ? Math.min(hiY, Math.max(loY, view.ty)) : h / 2 - ((box.minY + box.maxY) / 2) * scale;
    if (tx === view.tx && ty === view.ty) return view;
    return { scale, tx, ty };
  }, [screenBox, w, h]);

  const clampRef = useRef(clampView);
  clampRef.current = clampView;

  const ensureOffscreen = (bw: number, bh: number): HTMLCanvasElement => {
    let off = offscreenRef.current;
    if (!off) {
      off = document.createElement('canvas');
      offscreenRef.current = off;
    }
    if (off.width !== bw || off.height !== bh) {
      off.width = bw;
      off.height = bh;
    }
    return off;
  };

  /** 将离屏缓存单次 drawImage 到可见画布，并在顶层绘制起止标记（避免离屏层残留旧终点）。 */
  const compositeToVisible = useCallback((shown: number, dpr: number, bw: number, bh: number) => {
    const canvas = canvasRef.current;
    const offscreen = offscreenRef.current;
    if (!canvas || !offscreen) return;
    if (canvas.width !== bw || canvas.height !== bh) {
      canvas.width = bw;
      canvas.height = bh;
    }
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, bw, bh);
    ctx.drawImage(offscreen, 0, 0);
    if (shown <= 0) return;

    const buf = bufferRef.current;
    const view = viewRef.current;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const startIdx = buf.head;
    drawMarker(ctx, view.tx + buf.x[startIdx] * view.scale, view.ty + buf.y[startIdx] * view.scale, START_COLOR);
    if (shown > 1) {
      const endIdx = buf.head + shown - 1;
      drawMarker(ctx, view.tx + buf.x[endIdx] * view.scale, view.ty + buf.y[endIdx] * view.scale, END_COLOR);
    }
  }, []);

  const buildRenderKey = (
    cw: number,
    ch: number,
    dpr: number,
    view: View,
    prog: number,
    shown: number,
    buf: TraceBufferView,
    lKey: string
  ) => {
    const firstTs = buf.len > 0 ? buf.ts[buf.head] : 0;
    const lastTs = buf.len > 0 ? buf.ts[buf.head + buf.len - 1] : 0;
    return [
      cw, ch, dpr,
      view.scale.toFixed(5), view.tx.toFixed(2), view.ty.toFixed(2),
      prog.toFixed(5), shown, buf.len, buf.version, firstTs, lastTs, lKey
    ].join(',');
  };

  /** 全量重绘离屏缓存（背景网格 + 显示器边界 + 分桶连续折线）并合成。 */
  const renderFull = useCallback((force = false) => {
    const { w: cw, h: ch } = sizeRef.current;
    const canvas = canvasRef.current;
    if (!canvas || cw <= 0 || ch <= 0) return;

    // 一旦进入全量重绘，丢弃过期的增量 append 排队
    pendingAppendRef.current = null;

    const buf = bufferRef.current;
    const view = viewRef.current;
    const prog = progressRef.current;
    const curLayout = layoutRef.current;
    const lKey = layoutKeyRef.current;
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const shown = visibleCount(buf, prog);

    const key = buildRenderKey(cw, ch, dpr, view, prog, shown, buf, lKey);
    if (!force && lastKeyRef.current === key) return;
    lastKeyRef.current = key;

    const bw = Math.round(cw * dpr);
    const bh = Math.round(ch * dpr);
    const offscreen = ensureOffscreen(bw, bh);
    const octx = offscreen.getContext('2d');
    if (!octx) return;

    octx.setTransform(dpr, 0, 0, dpr, 0, 0);
    octx.clearRect(0, 0, cw, ch);

    // 1. 背景静态网格（合并为单次 stroke）
    octx.lineWidth = 1;
    octx.strokeStyle = 'rgba(255,255,255,.045)';
    octx.beginPath();
    for (let gx = GRID; gx < cw; gx += GRID) {
      octx.moveTo(gx + 0.5, 0);
      octx.lineTo(gx + 0.5, ch);
    }
    for (let gy = GRID; gy < ch; gy += GRID) {
      octx.moveTo(0, gy + 0.5);
      octx.lineTo(cw, gy + 0.5);
    }
    octx.stroke();

    const scale = view.scale;
    const tx = view.tx;
    const ty = view.ty;

    // 2. 屏幕边界：显示器矩形 + 屏幕外压暗 + 主屏高亮 + 尺寸标注
    if (curLayout) {
      const monitors = curLayout.monitors.filter((m) => m.width > 0 && m.height > 0);
      if (monitors.length) {
        octx.fillStyle = MONITOR_FILL;
        for (const m of monitors) {
          octx.fillRect(tx + m.x * scale, ty + m.y * scale, m.width * scale, m.height * scale);
        }
        octx.beginPath();
        octx.rect(0, 0, cw, ch);
        for (const m of monitors) {
          octx.rect(tx + m.x * scale, ty + m.y * scale, m.width * scale, m.height * scale);
        }
        octx.fillStyle = OUTSIDE_DIM;
        octx.fill('evenodd');

        octx.font = '11px "JetBrains Mono", ui-monospace, monospace';
        octx.textBaseline = 'alphabetic';
        monitors.forEach((m, i) => {
          const mx = tx + m.x * scale;
          const my = ty + m.y * scale;
          const mw = m.width * scale;
          const mh = m.height * scale;
          if (mw < 1 || mh < 1) return;
          octx.lineWidth = m.primary ? 1.5 : 1;
          octx.strokeStyle = m.primary ? PRIMARY_LINE : MONITOR_LINE;
          octx.strokeRect(mx, my, mw, mh);
          const onScreen = mx < cw && mx + mw > 0 && my < ch && my + mh > 0;
          if (!onScreen || mw < 96 || mh < 34) return;
          const label = (m.primary ? '主屏' : '显示器 ' + (i + 1)) + '  ' + Math.round(m.width) + '×' + Math.round(m.height);
          const textW = octx.measureText(label).width;
          const bx = mx + 8;
          const by = my + 8;
          octx.fillStyle = 'rgba(0,0,0,.55)';
          octx.fillRect(bx - 4, by - 2, textW + 8, 18);
          octx.fillStyle = m.primary ? 'rgba(156,202,255,.95)' : 'rgba(255,255,255,.55)';
          octx.fillText(label, bx, by + 11);
        });

        const vx = tx + curLayout.virtualX * scale;
        const vy = ty + curLayout.virtualY * scale;
        const vw = curLayout.virtualWidth * scale;
        const vh = curLayout.virtualHeight * scale;
        if (vw > 1 && vh > 1) {
          octx.setLineDash([6, 5]);
          octx.lineWidth = 1;
          octx.strokeStyle = 'rgba(255,255,255,.30)';
          octx.strokeRect(vx, vy, vw, vh);
          octx.setLineDash([]);
        }
      }
    }

    let spanStart = 0;
    let spanEnd = 0;
    let stride = 1;
    let dotsDrawn = false;

    // 3. 轨迹折线：连续折线（仅断线/换桶 moveTo，同桶连续段仅 lineTo）
    if (shown > 0 && buf.len > 0) {
      const head = buf.head;
      const tsArr = buf.ts;
      const xArr = buf.x;
      const yArr = buf.y;
      spanStart = tsArr[head];
      spanEnd = tsArr[head + buf.len - 1];
      const invSpan = 1 / Math.max(1, spanEnd - spanStart);
      stride = shown > MAX_DRAW_POINTS ? Math.ceil(shown / MAX_DRAW_POINTS) : 1;

      const paths: Path2D[] = new Array(BUCKETS);
      for (let i = 0; i < BUCKETS; i++) paths[i] = new Path2D();
      const bucketUsed = new Uint8Array(BUCKETS);

      let lastBucket = -1;
      let lastConnectedIdx = -1;

      const addSeg = (aIdx: number, bIdx: number) => {
        const aTs = tsArr[aIdx];
        const bTs = tsArr[bIdx];
        if (bTs - aTs > TRACE_GAP_MS) {
          lastBucket = -1;
          lastConnectedIdx = -1;
          return;
        }
        let bi = Math.floor((bTs - spanStart) * invSpan * BUCKETS);
        if (bi < 0) bi = 0;
        else if (bi >= BUCKETS) bi = BUCKETS - 1;
        const path = paths[bi];
        if (bi !== lastBucket || aIdx !== lastConnectedIdx) {
          path.moveTo(tx + xArr[aIdx] * scale, ty + yArr[aIdx] * scale);
        }
        path.lineTo(tx + xArr[bIdx] * scale, ty + yArr[bIdx] * scale);
        bucketUsed[bi] = 1;
        lastBucket = bi;
        lastConnectedIdx = bIdx;
      };

      let prevLogical = 0;
      for (let i = stride; i < shown; i += stride) {
        addSeg(head + prevLogical, head + i);
        prevLogical = i;
      }
      if (shown > 1 && prevLogical !== shown - 1) {
        addSeg(head + prevLogical, head + shown - 1);
      }

      if (shown > 2000) {
        octx.lineCap = 'butt';
        octx.lineJoin = 'bevel';
      } else {
        octx.lineCap = 'round';
        octx.lineJoin = 'round';
      }
      octx.lineWidth = 1.3;
      octx.globalAlpha = 0.92;
      for (let i = 0; i < BUCKETS; i++) {
        if (!bucketUsed[i]) continue;
        octx.strokeStyle = BUCKET_COLORS[i];
        octx.stroke(paths[i]);
      }
      octx.globalAlpha = 1;

      // 点较少时按桶合批绘制圆点（最多 24 次 fill，替代逐点 fill）
      if (stride === 1 && shown <= DOT_LIMIT) {
        dotsDrawn = true;
        const dotPaths: Path2D[] = new Array(BUCKETS);
        for (let i = 0; i < BUCKETS; i++) dotPaths[i] = new Path2D();
        const dotUsed = new Uint8Array(BUCKETS);
        for (let i = 0; i < shown; i++) {
          const idx = head + i;
          let bi = Math.floor((tsArr[idx] - spanStart) * invSpan * BUCKETS);
          if (bi < 0) bi = 0;
          else if (bi >= BUCKETS) bi = BUCKETS - 1;
          const cx = tx + xArr[idx] * scale;
          const cy = ty + yArr[idx] * scale;
          const dp = dotPaths[bi];
          dp.moveTo(cx + 2, cy);
          dp.arc(cx, cy, 2, 0, Math.PI * 2);
          dotUsed[bi] = 1;
        }
        octx.globalAlpha = 0.85;
        for (let i = 0; i < BUCKETS; i++) {
          if (!dotUsed[i]) continue;
          octx.fillStyle = BUCKET_COLORS[i];
          octx.fill(dotPaths[i]);
        }
        octx.globalAlpha = 1;
      }
    }

    offscreenMetaRef.current = {
      w: cw,
      h: ch,
      dpr,
      bw,
      bh,
      scale,
      tx,
      ty,
      layoutKey: lKey,
      version: buf.version,
      drawnLen: shown,
      fullDrawLen: shown,
      progress: prog,
      spanStart,
      spanEnd,
      stride,
      dotsDrawn
    };

    compositeToVisible(shown, dpr, bw, bh);
  }, [compositeToVisible]);

  const renderFullRef = useRef(renderFull);
  renderFullRef.current = renderFull;

  /** O(Δ) 实时增量绘制：只向离屏层补画新到达的线段，再单次 drawImage + 起止标记。 */
  const flushAppend = useCallback(() => {
    appendRafRef.current = 0;
    const pending = pendingAppendRef.current;
    pendingAppendRef.current = null;
    if (!pending) return;

    const prog = progressRef.current;
    // 回放/暂停在历史时刻时，不往当前回放帧上叠加实时点
    if (prog < 1) return;

    const { w: cw, h: ch } = sizeRef.current;
    if (cw <= 0 || ch <= 0) return;

    const buf = bufferRef.current;
    const meta = offscreenMetaRef.current;
    const offscreen = offscreenRef.current;
    const view = viewRef.current;
    const dpr = Math.min(2, window.devicePixelRatio || 1);

    if (
      !meta ||
      !offscreen ||
      dragRef.current !== null ||
      buf.len <= 0 ||
      meta.drawnLen <= 0 ||
      meta.w !== cw ||
      meta.h !== ch ||
      meta.dpr !== dpr ||
      meta.layoutKey !== layoutKeyRef.current ||
      meta.scale !== view.scale ||
      meta.tx !== view.tx ||
      meta.ty !== view.ty ||
      meta.version !== buf.version ||
      meta.progress < 1 ||
      pending.from > meta.drawnLen ||
      pending.to > buf.len
    ) {
      renderFullRef.current(true);
      return;
    }

    const to = pending.to;
    if (to <= meta.drawnLen) return;

    // 跨过圆点阈值、跨过抽稀阈值、抽稀模式下累积过多或时间渐变偏移 > 5% 时回退一次全量重绘
    const newEnd = buf.ts[buf.head + to - 1];
    const newSpan = Math.max(1, newEnd - meta.spanStart);
    const drifted = newEnd > meta.spanEnd && (newEnd - meta.spanEnd) / newSpan > SPAN_DRIFT_RATIO;
    const crossedDotLimit = meta.dotsDrawn && to > DOT_LIMIT;
    const crossedMaxDraw = meta.stride === 1 && to > MAX_DRAW_POINTS;
    const tipExceeded = meta.stride > 1 && to - meta.fullDrawLen > MAX_TIP_APPEND_STRIDED;

    if (drifted || crossedDotLimit || crossedMaxDraw || tipExceeded) {
      renderFullRef.current(true);
      return;
    }

    const octx = offscreen.getContext('2d');
    if (!octx) return;

    const head = buf.head;
    const tsArr = buf.ts;
    const xArr = buf.x;
    const yArr = buf.y;
    const scale = view.scale;
    const tx = view.tx;
    const ty = view.ty;
    const spanStart = meta.spanStart;
    const invSpan = 1 / Math.max(1, newEnd - spanStart);
    const startLogical = Math.max(1, meta.drawnLen);

    octx.setTransform(dpr, 0, 0, dpr, 0, 0);
    if (to > 2000) {
      octx.lineCap = 'butt';
      octx.lineJoin = 'bevel';
    } else {
      octx.lineCap = 'round';
      octx.lineJoin = 'round';
    }
    octx.lineWidth = 1.3;
    octx.globalAlpha = 0.92;

    // 实时新点几乎全部落在最末时间桶；按当前桶连续链式绘制
    let curBucket = -1;
    let pathOpen = false;
    let lastConnectedIdx = -1;
    let curPath: Path2D | null = null;

    const flushCurPath = () => {
      if (curPath && pathOpen && curBucket >= 0) {
        octx.strokeStyle = BUCKET_COLORS[curBucket];
        octx.stroke(curPath);
      }
      curPath = null;
      pathOpen = false;
    };

    for (let i = startLogical; i < to; i++) {
      const aIdx = head + i - 1;
      const bIdx = head + i;
      const bTs = tsArr[bIdx];
      if (bTs - tsArr[aIdx] > TRACE_GAP_MS) {
        lastConnectedIdx = -1;
        continue;
      }
      let bi = Math.floor((bTs - spanStart) * invSpan * BUCKETS);
      if (bi < 0) bi = 0;
      else if (bi >= BUCKETS) bi = BUCKETS - 1;
      if (bi !== curBucket) {
        flushCurPath();
        curBucket = bi;
        curPath = new Path2D();
      }
      if (!curPath) curPath = new Path2D();
      if (!pathOpen || aIdx !== lastConnectedIdx) {
        curPath.moveTo(tx + xArr[aIdx] * scale, ty + yArr[aIdx] * scale);
        pathOpen = true;
      }
      curPath.lineTo(tx + xArr[bIdx] * scale, ty + yArr[bIdx] * scale);
      lastConnectedIdx = bIdx;
    }
    flushCurPath();
    octx.globalAlpha = 1;

    if (meta.dotsDrawn && to <= DOT_LIMIT) {
      let dotBucket = -1;
      let dotPath: Path2D | null = null;
      const flushDotPath = () => {
        if (dotPath && dotBucket >= 0) {
          octx.fillStyle = BUCKET_COLORS[dotBucket];
          octx.fill(dotPath);
        }
        dotPath = null;
      };
      octx.globalAlpha = 0.85;
      for (let i = startLogical; i < to; i++) {
        const idx = head + i;
        let bi = Math.floor((tsArr[idx] - spanStart) * invSpan * BUCKETS);
        if (bi < 0) bi = 0;
        else if (bi >= BUCKETS) bi = BUCKETS - 1;
        if (bi !== dotBucket) {
          flushDotPath();
          dotBucket = bi;
          dotPath = new Path2D();
        }
        if (!dotPath) dotPath = new Path2D();
        const cx = tx + xArr[idx] * scale;
        const cy = ty + yArr[idx] * scale;
        dotPath.moveTo(cx + 2, cy);
        dotPath.arc(cx, cy, 2, 0, Math.PI * 2);
      }
      flushDotPath();
      octx.globalAlpha = 1;
    }

    meta.drawnLen = to;
    lastKeyRef.current = buildRenderKey(cw, ch, dpr, view, prog, to, buf, layoutKeyRef.current);
    compositeToVisible(to, dpr, meta.bw, meta.bh);
  }, [compositeToVisible]);

  const flushAppendRef = useRef(flushAppend);
  flushAppendRef.current = flushAppend;

  const scheduleInteractionDraw = useCallback(() => {
    if (interactionRafRef.current) return;
    interactionRafRef.current = requestAnimationFrame(() => {
      interactionRafRef.current = 0;
      const z = pendingZoomRef.current;
      if (z !== null) {
        pendingZoomRef.current = null;
        onZoomChange?.(z);
      }
      renderFullRef.current(false);
    });
  }, [onZoomChange]);

  const scheduleInteractionDrawRef = useRef(scheduleInteractionDraw);
  scheduleInteractionDrawRef.current = scheduleInteractionDraw;

  useImperativeHandle(
    ref,
    () => ({
      appendLive(fromIndex: number, toIndex: number) {
        if (toIndex <= fromIndex) return;
        const cur = pendingAppendRef.current;
        if (!cur) {
          pendingAppendRef.current = { from: fromIndex, to: toIndex };
        } else {
          if (fromIndex < cur.from) cur.from = fromIndex;
          if (toIndex > cur.to) cur.to = toIndex;
        }
        if (!appendRafRef.current) {
          appendRafRef.current = requestAnimationFrame(() => flushAppendRef.current());
        }
      },
      redraw() {
        pendingAppendRef.current = null;
        if (appendRafRef.current) {
          cancelAnimationFrame(appendRafRef.current);
          appendRafRef.current = 0;
        }
        renderFullRef.current(true);
      }
    }),
    []
  );

  // 卸载时清理所有未执行 rAF
  useEffect(() => {
    return () => {
      if (appendRafRef.current) cancelAnimationFrame(appendRafRef.current);
      if (interactionRafRef.current) cancelAnimationFrame(interactionRafRef.current);
    };
  }, []);

  // 只在 fitKey / fitMode / 屏幕布局 / 画布尺寸变化时重新适配；append 新点不重置视图。
  useEffect(() => {
    const fit = computeFitRef.current(fitMode);
    fitRef.current = fit;
    viewRef.current = fit;
    onZoomChange?.(1);
    renderFullRef.current(true);
  }, [fitKey, fitMode, layoutKey, w, h, onZoomChange]);

  // 仅在全量版本 / 回放进度 / 布局 / 尺寸变化时同步重绘。
  useEffect(() => {
    renderFullRef.current(false);
  }, [bufferVersion, progress, layoutKey, w, h]);

  // 滚轮缩放：原生监听以便 preventDefault（React 的 wheel 是 passive），rAF 节流重绘。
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
      pendingZoomRef.current = next.scale / (fit.scale || 1);
      scheduleInteractionDrawRef.current();
    };
    canvas.addEventListener('wheel', onWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', onWheel);
  }, []);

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
    scheduleInteractionDrawRef.current();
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
    renderFullRef.current(true);
  };

  return (
    <div className={'traj-canvas-wrap' + (dragging ? ' is-dragging' : '')} ref={wrapRef}>
      <canvas
        ref={canvasRef}
        className="traj-canvas"
        role="img"
        aria-label={
          '鼠标移动轨迹，回放进度 ' + Math.round(progress * 100) + '%'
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
});

export const TrajectoryCanvas = memo(TrajectoryCanvasInner);
