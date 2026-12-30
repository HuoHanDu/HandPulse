import type { LiveAppUsage, LiveFrame } from '../ipc/types';

export type TraceListener = (batch: ReadonlyArray<[number, number, number]>) => void;

export interface LiveDeltas {
  seq: number;
  ts: number;
  keys: Map<number, number>;
  clicks: [number, number, number, number, number];
  wheel: [number, number];
  dx: number;
  dy: number;
  grid: Array<[number, number, number]>;
  moveGrid: Array<[number, number, number]>;
  pairs: Map<number, number>;
  pairGap: Map<number, number>;
  apps: Map<string, LiveAppUsage>;
  currentApp: string | null;
}

function emptyClicks(): [number, number, number, number, number] {
  return [0, 0, 0, 0, 0];
}

/** 历史查询结果对象 → 查询**发起时**的实时 seq（用于 overlay 对齐基线）。 */
const dataSeq = new WeakMap<object, number>();

/** 记录某次历史数据的查询起始 seq；返回 value 便于链式使用。 */
export function rememberDataSeq<T extends object>(value: T, seq: number): T {
  dataSeq.set(value, seq);
  return value;
}

/** 取历史数据对应的查询起始 seq；不是对象/未记录时返回 null。 */
export function seqOfData(value: unknown): number | null {
  if (value && typeof value === 'object') {
    const seq = dataSeq.get(value as object);
    return seq ?? null;
  }
  return null;
}

function emptyApp(): LiveAppUsage {
  return {
    ms: 0, keys: 0, clicks: 0, wheel: 0, wheelUp: 0, wheelDown: 0, px: 0, peakSpeed: 0,
    buttons: [0, 0, 0, 0, 0], holdSum: [], holdMax: [], keyCounts: [], padButtons: [],
    pair: [], pairGap: [], clickGrid: [], clickButtonGrid: [], moveGrid: []
  };
}

function mergePairs(a: Array<[number, number]>, b: Array<[number, number]>): Array<[number, number]> {
  if (!b.length) return a;
  const m = new Map(a);
  for (const [k, v] of b) m.set(k, (m.get(k) || 0) + v);
  return Array.from(m.entries());
}

function mergeMaxPairs(a: Array<[number, number]>, b: Array<[number, number]>): Array<[number, number]> {
  if (!b.length) return a;
  const m = new Map(a);
  for (const [k, v] of b) m.set(k, Math.max(m.get(k) || 0, v));
  return Array.from(m.entries());
}

function mergeButtonGrids(
  a: Array<[number, number[]]>,
  b: Array<[number, number[]]>
): Array<[number, number[]]> {
  if (!b.length) return a;
  const m = new Map(a.map(([cell, counts]) => [cell, [...counts]]));
  for (const [cell, counts] of b) {
    const cur = m.get(cell);
    if (!cur) m.set(cell, [...counts]);
    else m.set(cell, cur.map((n, i) => n + (counts[i] || 0)));
  }
  return Array.from(m.entries());
}

function mergeApp(a: LiveAppUsage, b: LiveAppUsage): LiveAppUsage {
  const buttons = [0, 0, 0, 0, 0];
  for (let i = 0; i < 5; i++) buttons[i] = (a.buttons[i] || 0) + (b.buttons[i] || 0);
  return {
    ms: a.ms + b.ms,
    keys: a.keys + b.keys,
    clicks: a.clicks + b.clicks,
    wheel: a.wheel + b.wheel,
    wheelUp: a.wheelUp + b.wheelUp,
    wheelDown: a.wheelDown + b.wheelDown,
    px: a.px + b.px,
    peakSpeed: Math.max(a.peakSpeed, b.peakSpeed),
    buttons,
    holdSum: mergePairs(a.holdSum, b.holdSum),
    holdMax: mergeMaxPairs(a.holdMax, b.holdMax),
    keyCounts: mergePairs(a.keyCounts, b.keyCounts),
    padButtons: mergePairs(a.padButtons, b.padButtons),
    pair: mergePairs(a.pair, b.pair),
    pairGap: mergePairs(a.pairGap, b.pairGap),
    clickGrid: mergePairs(a.clickGrid, b.clickGrid),
    clickButtonGrid: mergeButtonGrids(a.clickButtonGrid, b.clickButtonGrid),
    moveGrid: mergePairs(a.moveGrid, b.moveGrid)
  };
}

/**
 * 实时增量 store。
 *
 * - 收到的帧按 seq 去重，晚到的旧帧直接丢弃；
 * - 增量先累加，requestAnimationFrame 时合并成一批通知订阅者（10Hz → 每帧最多一次）；
 * - 页面不可见（document.hidden）时不 flush，恢复可见后补一次；
 * - 键盘/鼠标组件只消费本批 delta，不触发 React 全树重渲染。
 */
class LiveStore {
  private lastSeq = -1;
  private pendingKeys = new Map<number, number>();
  private pendingClicks = emptyClicks();
  private pendingWheel: [number, number] = [0, 0];
  private pendingDx = 0;
  private pendingDy = 0;
  private pendingGrid = new Map<number, number>();
  private pendingMoveGrid = new Map<number, number>();
  private pendingPairs = new Map<number, number>();
  private pendingPairGap = new Map<number, number>();
  private pendingApps = new Map<string, LiveAppUsage>();
  private pendingCurrentApp: string | null = null;

  private published: LiveDeltas = {
    seq: -1, ts: 0, keys: new Map(), clicks: emptyClicks(), wheel: [0, 0], dx: 0, dy: 0, grid: [], moveGrid: [],
    pairs: new Map(), pairGap: new Map(), apps: new Map(), currentApp: null
  };

  private listeners = new Set<() => void>();
  private traceListeners = new Set<TraceListener>();
  private timer: number | null = null;
  /** 累计收到的实时帧数（诊断用）。 */
  private received = 0;
  /** 最近一帧的到达时间（performance.now，诊断用）。 */
  private lastFrameAt = 0;

  constructor() {
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', () => {
        if (document.hidden) {
          if (this.timer !== null) {
            window.clearTimeout(this.timer);
            this.timer = null;
          }
          this.clearPending();
        }
      });
    }
  }

  push(frame: LiveFrame): void {
    if (frame.seq <= this.lastSeq) return;
    this.lastSeq = frame.seq;
    this.received += 1;
    this.lastFrameAt = typeof performance !== 'undefined' ? performance.now() : Date.now();
    // 窗口隐藏到托盘时直接丢弃实时增量，避免后台无界堆积；恢复可见后由 dataVersion 刷新历史基准。
    if (typeof document !== 'undefined' && document.hidden) return;
    // 轨迹直通通道：零 React 开销，同步直达轨迹页 TypedArray 缓冲（< 20ms 端到端延迟）。
    if (frame.trace && frame.trace.length > 0 && this.traceListeners.size > 0) {
      for (const listener of this.traceListeners) listener(frame.trace);
    }
    const nextCurrentApp = frame.currentApp ?? null;
    const prevCurrentApp = this.timer !== null ? this.pendingCurrentApp : this.published.currentApp;
    const hasNonTrace =
      frame.keys.length > 0 ||
      frame.clicks[0] !== 0 || frame.clicks[1] !== 0 || frame.clicks[2] !== 0 || frame.clicks[3] !== 0 || frame.clicks[4] !== 0 ||
      frame.wheel[0] !== 0 || frame.wheel[1] !== 0 ||
      (frame.dx || 0) !== 0 || (frame.dy || 0) !== 0 ||
      frame.grid.length > 0 ||
      (frame.moveGrid !== undefined && frame.moveGrid.length > 0) ||
      (frame.pairs !== undefined && frame.pairs.length > 0) ||
      (frame.pairGap !== undefined && frame.pairGap.length > 0) ||
      (frame.apps !== undefined && frame.apps.length > 0) ||
      nextCurrentApp !== prevCurrentApp;
    this.pendingCurrentApp = nextCurrentApp;
    // 仅含 trace（或纯空闲心跳）的帧不触发通用监听器的定时合批与 React 通知。
    if (!hasNonTrace) return;
    for (const [keyId, delta] of frame.keys) {
      this.pendingKeys.set(keyId, (this.pendingKeys.get(keyId) || 0) + delta);
    }
    for (let i = 0; i < 5; i++) this.pendingClicks[i] += frame.clicks[i] || 0;
    this.pendingWheel[0] += frame.wheel[0] || 0;
    this.pendingWheel[1] += frame.wheel[1] || 0;
    this.pendingDx += frame.dx || 0;
    this.pendingDy += frame.dy || 0;
    for (const [x, y] of frame.grid) {
      if (x >= 0 && x < 32 && y >= 0 && y < 18) {
        const idx = y * 32 + x;
        this.pendingGrid.set(idx, (this.pendingGrid.get(idx) || 0) + 1);
      }
    }
    for (const [x, y] of frame.moveGrid || []) {
      if (x >= 0 && x < 32 && y >= 0 && y < 18) {
        const idx = y * 32 + x;
        this.pendingMoveGrid.set(idx, (this.pendingMoveGrid.get(idx) || 0) + 1);
      }
    }
    for (const [pair, delta] of frame.pairs || []) {
      this.pendingPairs.set(pair, (this.pendingPairs.get(pair) || 0) + delta);
    }
    for (const [key, delta] of frame.pairGap || []) {
      this.pendingPairGap.set(key, (this.pendingPairGap.get(key) || 0) + delta);
    }
    for (const [app, delta] of frame.apps || []) {
      const cur = this.pendingApps.get(app) || emptyApp();
      this.pendingApps.set(app, mergeApp(cur, delta));
    }
    this.schedule();
  }

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  /** 订阅原始鼠标轨迹点流（不经过 React 33ms 节流与普通订阅者通知）。 */
  subscribeTrace(listener: TraceListener): () => void {
    this.traceListeners.add(listener);
    return () => { this.traceListeners.delete(listener); };
  }

  /** 最近一次 flush 的增量；订阅回调里读取。 */
  getDeltas(): LiveDeltas {
    return this.published;
  }

  /** 当前已接收的最大 seq（用于在历史查询回来时建立增量基线）。 */
  getSeq(): number {
    return this.lastSeq;
  }

  /** 诊断：累计帧数与最近一帧到达时间（performance.now）。 */
  getStats(): { received: number; lastFrameAt: number } {
    return { received: this.received, lastFrameAt: this.lastFrameAt };
  }

  reset(): void {
    this.clearPending();
    this.published = { seq: this.lastSeq, ts: 0, keys: new Map(), clicks: emptyClicks(), wheel: [0, 0], dx: 0, dy: 0, grid: [], moveGrid: [], pairs: new Map(), pairGap: new Map(), apps: new Map(), currentApp: null };
  }

  /**
   * 重新开始一条流：重置 seq 水位与所有累计增量。
   * Tauri 重新订阅 / Rust 侧 seq 从 0 开始时调用，避免新帧被当成旧帧丢弃。
   */
  restart(seqBase = -1): void {
    if (this.timer !== null) {
      window.clearTimeout(this.timer);
      this.timer = null;
    }
    this.lastSeq = seqBase;
    this.clearPending();
    this.published = { seq: seqBase, ts: 0, keys: new Map(), clicks: emptyClicks(), wheel: [0, 0], dx: 0, dy: 0, grid: [], moveGrid: [], pairs: new Map(), pairGap: new Map(), apps: new Map(), currentApp: null };
  }

  private clearPending(): void {
    this.pendingKeys.clear();
    this.pendingClicks = emptyClicks();
    this.pendingWheel = [0, 0];
    this.pendingDx = 0;
    this.pendingDy = 0;
    this.pendingGrid.clear();
    this.pendingMoveGrid.clear();
    this.pendingPairs.clear();
    this.pendingPairGap.clear();
    this.pendingApps.clear();
    this.pendingCurrentApp = null;
  }

  private schedule(): void {
    if (typeof window === 'undefined') return;
    if (typeof document !== 'undefined' && document.hidden) {
      this.clearPending();
      return;
    }
    if (this.timer !== null) return;
    // 33ms 合批（约 30fps）：快速输入时采集侧是 20ms 一帧，React 不需要按 50fps 重渲染。
    this.timer = window.setTimeout(() => {
      this.timer = null;
      this.flush();
    }, 33);
  }

  private flush(): void {
    if (typeof document !== 'undefined' && document.hidden) {
      this.clearPending();
      return;
    }
    const keys = this.pendingKeys;
    this.pendingKeys = new Map();
    const clicks = this.pendingClicks;
    this.pendingClicks = emptyClicks();
    const wheel: [number, number] = [this.pendingWheel[0], this.pendingWheel[1]];
    this.pendingWheel = [0, 0];
    const dx = this.pendingDx, dy = this.pendingDy;
    this.pendingDx = 0;
    this.pendingDy = 0;
    const grid: Array<[number, number, number]> = [];
    this.pendingGrid.forEach((count, idx) => {
      grid.push([idx % 32, Math.floor(idx / 32), count]);
    });
    this.pendingGrid.clear();
    const moveGrid: Array<[number, number, number]> = [];
    this.pendingMoveGrid.forEach((count, idx) => {
      moveGrid.push([idx % 32, Math.floor(idx / 32), count]);
    });
    this.pendingMoveGrid.clear();
    const pairs = this.pendingPairs;
    this.pendingPairs = new Map();
    const pairGap = this.pendingPairGap;
    this.pendingPairGap = new Map();
    const apps = this.pendingApps;
    this.pendingApps = new Map();
    const currentApp = this.pendingCurrentApp;
    const hasDeltas =
      keys.size > 0 ||
      clicks.some(v => v !== 0) ||
      wheel[0] !== 0 || wheel[1] !== 0 ||
      dx !== 0 || dy !== 0 ||
      grid.length > 0 || moveGrid.length > 0 ||
      pairs.size > 0 || pairGap.size > 0 ||
      apps.size > 0 ||
      currentApp !== this.published.currentApp;
    this.published = {
      seq: this.lastSeq, ts: Date.now(), keys, clicks, wheel, dx, dy, grid, moveGrid, pairs, pairGap,
      apps, currentApp
    };
    // 空闲心跳帧（无任何增量）不触发 React 重渲染，减少无谓的合成与抖动。
    if (!hasDeltas) return;
    for (const listener of Array.from(this.listeners)) listener();
  }
}

export const liveStore = new LiveStore();
