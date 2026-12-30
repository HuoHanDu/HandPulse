//! 轨迹页 TypedArray 缓冲的纯函数：增量追加、懒裁剪、去重合并与距离前缀和。
//!
//! 抽成独立模块便于用 Node 直接单测（无 React/DOM 依赖）。

import type { TracePoint } from '../ipc/types';

/** 相邻采样点间隔超过该阈值（ms）视为暂停/休眠断点，不画跨屏飞线、不计距离。 */
export const TRACE_GAP_MS = 3000;
/** 单次查询上限与前端缓冲上限（与后端抽稀上限一致）。 */
export const MAX_POINTS = 60000;
/** 懒裁剪头指针达到该阈值时原地 copyWithin 压实。 */
const COMPACT_HEAD_THRESHOLD = 4096;
/** 底层 TypedArray 容量（留出压实余量，避免频繁搬移）。 */
const BUFFER_CAP = MAX_POINTS + COMPACT_HEAD_THRESHOLD;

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

export interface AppendResult {
  added: number;
  pruned: boolean;
  compacted: boolean;
  exceeded: boolean;
  totalDistPx: number;
}

export function createTraceBuffer(): TraceBufferView {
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

export function clearBuffer(buf: TraceBufferView): void {
  buf.head = 0;
  buf.len = 0;
  buf.box = null;
  buf.appendCount = 0;
  buf.version += 1;
}

export function loadPointsIntoBuffer(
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
  } else {
    if (dist < 0) dist = 0;
    // 头部裁剪后包围盒可能包含已丢弃的旧点，重算以免适配视图仍框住旧范围。
    if (pruned) recomputeBox(buf);
  }
  return { pruned, totalDistPx: dist };
}

export function appendTuplesToBuffer(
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

/** 缓冲内按 ts 二分查找左边界（绝对下标）。 */
function bufferLowerBound(buf: TraceBufferView, ts: number): number {
  let lo = buf.head;
  let hi = buf.head + buf.len;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (buf.ts[mid] < ts) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** 缓冲内是否已包含完全相同的点（同 ts + 同坐标）。 */
function bufferHasPoint(buf: TraceBufferView, pt: [number, number, number]): boolean {
  let idx = bufferLowerBound(buf, pt[0]);
  const end = buf.head + buf.len;
  while (idx < end && buf.ts[idx] === pt[0]) {
    if (buf.x[idx] === pt[1] && buf.y[idx] === pt[2]) return true;
    idx += 1;
  }
  return false;
}

/** 合并已有缓冲与一批点（可包含中间缺口），排序去重后重建 TypedArray。 */
function rebuildBufferFromTuples(
  buf: TraceBufferView,
  batch: ReadonlyArray<[number, number, number]>,
  startTs: number
): AppendResult {
  const all: Array<[number, number, number]> = [];
  for (let i = buf.head; i < buf.head + buf.len; i++) {
    all.push([buf.ts[i], buf.x[i], buf.y[i]]);
  }
  for (let i = 0; i < batch.length; i++) {
    const pt = batch[i];
    if (pt[0] >= startTs) all.push([pt[0], pt[1], pt[2]]);
  }
  all.sort((a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2]);
  const dedup: Array<[number, number, number]> = [];
  for (let i = 0; i < all.length; i++) {
    const pt = all[i];
    const last = dedup[dedup.length - 1];
    if (!last || last[0] !== pt[0] || last[1] !== pt[1] || last[2] !== pt[2]) dedup.push(pt);
  }
  const exceeded = dedup.length > MAX_POINTS;
  const srcStart = exceeded ? dedup.length - MAX_POINTS : 0;
  const count = dedup.length - srcStart;
  buf.head = 0;
  buf.len = count;
  buf.appendCount = 0;
  buf.version += 1;
  if (count <= 0) {
    buf.box = null;
    return { added: 0, pruned: exceeded, compacted: true, exceeded, totalDistPx: 0 };
  }
  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;
  const p0 = dedup[srcStart];
  tsArr[0] = p0[0];
  xArr[0] = p0[1];
  yArr[0] = p0[2];
  let minX = p0[1];
  let maxX = p0[1];
  let minY = p0[2];
  let maxY = p0[2];
  let distPx = 0;
  for (let i = 1; i < count; i++) {
    const pt = dedup[srcStart + i];
    tsArr[i] = pt[0];
    xArr[i] = pt[1];
    yArr[i] = pt[2];
    if (pt[1] < minX) minX = pt[1];
    if (pt[1] > maxX) maxX = pt[1];
    if (pt[2] < minY) minY = pt[2];
    if (pt[2] > maxY) maxY = pt[2];
    if (pt[0] - tsArr[i - 1] <= TRACE_GAP_MS) {
      distPx += Math.hypot(pt[1] - xArr[i - 1], pt[2] - yArr[i - 1]);
    }
  }
  buf.box = { minX, maxX, minY, maxY };
  return { added: count, pruned: exceeded, compacted: true, exceeded, totalDistPx: distPx };
}

/**
 * 合并一批点（可能包含比缓冲尾更旧的缺口中点）：
 * - 正常情况只追加比尾更新的点（O(Δ)）；
 * - 检测到中间缺口时才排序重建（低频对账/背压补点）。
 */
export function mergeTuplesIntoBuffer(
  buf: TraceBufferView,
  batch: ReadonlyArray<[number, number, number]>,
  startTs: number,
  totalDistPx: number
): AppendResult {
  const len = buf.len;
  const lastTs = len > 0 ? buf.ts[buf.head + len - 1] : -Infinity;
  let hasOlder = false;
  let hasTail = false;
  for (let i = 0; i < batch.length; i++) {
    const ts = batch[i][0];
    if (ts < startTs) continue;
    if (ts > lastTs) hasTail = true;
    else hasOlder = true;
  }
  if (hasOlder) {
    let missing = false;
    for (let i = 0; i < batch.length && !missing; i++) {
      const pt = batch[i];
      if (pt[0] < startTs || pt[0] > lastTs) continue;
      if (len === 0) {
        missing = true;
        break;
      }
      // 早于缓冲头的点已被裁剪/超上限，不再视为缺口。
      if (pt[0] < buf.ts[buf.head]) continue;
      if (!bufferHasPoint(buf, pt)) missing = true;
    }
    if (missing) return rebuildBufferFromTuples(buf, batch, startTs);
  }
  if (!hasTail) {
    return { added: 0, pruned: false, compacted: false, exceeded: false, totalDistPx };
  }
  const tail: Array<[number, number, number]> = [];
  for (let i = 0; i < batch.length; i++) {
    const pt = batch[i];
    if (pt[0] >= startTs && pt[0] > lastTs) tail.push(pt);
  }
  return appendTuplesToBuffer(buf, tail, startTs, totalDistPx);
}

/** 构建回放用的距离前缀和（仅缓冲版本变化时重建一次，回放每帧 O(1) 查询）。 */
export function buildDistancePrefix(buf: TraceBufferView): Float64Array {
  const prefix = new Float64Array(buf.len);
  const head = buf.head;
  const tsArr = buf.ts;
  const xArr = buf.x;
  const yArr = buf.y;
  let px = 0;
  for (let i = 1; i < buf.len; i++) {
    const idx = head + i;
    if (tsArr[idx] - tsArr[idx - 1] <= TRACE_GAP_MS) {
      px += Math.hypot(xArr[idx] - xArr[idx - 1], yArr[idx] - yArr[idx - 1]);
    }
    prefix[i] = px;
  }
  return prefix;
}
