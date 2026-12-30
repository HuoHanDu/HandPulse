import { useEffect, useRef, useState } from 'react';
import { liveStore, seqOfData } from './liveStore';
import type { LiveAppUsage } from '../ipc/types';

/**
 * 历史查询（DB + 当前桶，最多 1s 前）之上的「即时增量」。
 *
 * - 页面拿到一份历史数据时，记录当时 liveStore 的 seq 作为基线；
 * - 之后每个实时帧的 keys/clicks/wheel/move/grid 叠加到基线之上，按下键立刻反映到 UI；
 * - 下一次历史数据回来时重置基线，避免与 DB 中的当前桶重复计数。
 */
export interface LiveOverlay {
  keyCount: Map<number, number>;
  keysTotal: number;
  clicks: [number, number, number, number, number];
  clicksTotal: number;
  wheel: [number, number];
  movePx: number;
  grid: Map<string, number>;
  moveGrid: Map<string, number>;
  pairs: Map<number, number>;
  pairGap: Map<number, number>;
  apps: Map<string, LiveAppUsage>;
  currentApp: string | null;
}

export function emptyOverlay(): LiveOverlay {
  return {
    keyCount: new Map(),
    keysTotal: 0,
    clicks: [0, 0, 0, 0, 0],
    clicksTotal: 0,
    wheel: [0, 0],
    movePx: 0,
    grid: new Map(),
    moveGrid: new Map(),
    pairs: new Map(),
    pairGap: new Map(),
    apps: new Map(),
    currentApp: null
  };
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

function addDeltas(prev: LiveOverlay, d: ReturnType<typeof liveStore.getDeltas>): LiveOverlay {
  const keyCount = new Map(prev.keyCount);
  let keysTotal = prev.keysTotal;
  d.keys.forEach((delta, keyId) => {
    if (!delta) return;
    keyCount.set(keyId, (keyCount.get(keyId) || 0) + delta);
    keysTotal += delta;
  });
  const clicks: [number, number, number, number, number] = [
    prev.clicks[0] + d.clicks[0],
    prev.clicks[1] + d.clicks[1],
    prev.clicks[2] + d.clicks[2],
    prev.clicks[3] + d.clicks[3],
    prev.clicks[4] + d.clicks[4]
  ];
  const clicksTotal = prev.clicksTotal + d.clicks[0] + d.clicks[1] + d.clicks[2] + d.clicks[3] + d.clicks[4];
  const grid = prev.grid.size ? new Map(prev.grid) : new Map<string, number>();
  d.grid.forEach(([x, y, count]) => {
    const k = x + ',' + y;
    grid.set(k, (grid.get(k) || 0) + count);
  });
  const moveGrid = new Map(prev.moveGrid);
  d.moveGrid.forEach(([x, y, count]) => {
    const k = x + ',' + y;
    moveGrid.set(k, (moveGrid.get(k) || 0) + count);
  });
  const pairs = new Map(prev.pairs);
  d.pairs.forEach((delta, pair) => {
    if (delta) pairs.set(pair, (pairs.get(pair) || 0) + delta);
  });
  const pairGap = new Map(prev.pairGap);
  d.pairGap.forEach((delta, key) => {
    if (delta) pairGap.set(key, (pairGap.get(key) || 0) + delta);
  });
  const apps = new Map(prev.apps);
  d.apps.forEach((delta, app) => {
    apps.set(app, mergeApp(apps.get(app) || emptyApp(), delta));
  });
  return {
    keyCount,
    keysTotal,
    clicks,
    clicksTotal,
    wheel: [prev.wheel[0] + d.wheel[0], prev.wheel[1] + d.wheel[1]],
    movePx: prev.movePx + Math.hypot(d.dx, d.dy),
    grid,
    moveGrid,
    pairs,
    pairGap,
    apps,
    currentApp: d.currentApp ?? prev.currentApp
  };
}

/**
 * @param resetToken 历史数据对象；每次变化（range 切换 / 1s 查询返回）重置基线。
 */
export function useLiveOverlay(resetToken: unknown, enabled = true): LiveOverlay {
  const overlayRef = useRef<LiveOverlay>(emptyOverlay());
  const baselineRef = useRef(-1);
  const tokenRef = useRef<unknown>(undefined);
  const [, bump] = useState(0);

  // 新数据到达的**同一帧**就把 overlay 归零：放到 effect 里会先渲染一帧
  // “新 base + 旧 overlay”，数字瞬间跳增几十再回落（正是用户看到的回退）。
  if (tokenRef.current !== resetToken) {
    tokenRef.current = resetToken;
    baselineRef.current = seqOfData(resetToken) ?? liveStore.getSeq();
    overlayRef.current = emptyOverlay();
  }

  // 隐藏页面仍然累计增量（很便宜），但不触发 React 渲染；否则切回页面时
  // 中间这段时间的增量会丢，表现为“有的不计入”。
  const enabledRef = useRef(enabled);
  enabledRef.current = enabled;

  useEffect(() => {
    const stop = liveStore.subscribe(() => {
      const d = liveStore.getDeltas();
      if (d.seq < 0 || d.seq <= baselineRef.current) return;
      overlayRef.current = addDeltas(overlayRef.current, d);
      if (enabledRef.current) bump(v => v + 1);
    });
    return stop;
  }, []);

  // 重新可见时补一次渲染，把隐藏期间累计的增量画出来。
  useEffect(() => {
    if (enabled) bump(v => v + 1);
  }, [enabled]);

  return overlayRef.current;
}
