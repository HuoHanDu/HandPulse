import type { AppDetail, LiveAppUsage, MouseExtra } from '../ipc/types';
import { KEYS, displayKey } from '../keyboard/layout.ts';

const PAIR_SEP = '\u0000';

function mouseLabel(token: number): string {
  return token === 104 ? '左键'
    : token === 105 ? '右键'
      : token === 106 ? '中键'
        : token === 107 ? '侧键1'
          : token === 108 ? '侧键2'
            : `#${token}`;
}

function rawKeyLabel(id: number): string {
  return KEYS[id]?.label ?? `#${id}`;
}

function keyLabel(id: number): string {
  if (id >= 104) return mouseLabel(id);
  const raw = KEYS[id]?.label;
  return raw ? displayKey(raw) : `#${id}`;
}

export function mergeDetail(base: AppDetail, live: LiveAppUsage | undefined): AppDetail {
  if (!live) return base;
  const seconds = base.seconds + Math.floor(live.ms / 1000);
  const keys = base.keys + live.keys;
  const clicks = base.clicks + live.clicks;
  const wheel = base.wheel + live.wheel;
  const wheelUp = base.wheelUp + live.wheelUp;
  const wheelDown = base.wheelDown + live.wheelDown;
  const movePx = base.movePx + live.px;
  const peakSpeed = Math.max(base.peakSpeed, live.peakSpeed);
  const buttons = base.buttons.map((n, i) => n + (live.buttons[i] || 0));

  const keyCounts = new Map<number, number>();
  const rawLabels = new Map<number, string>();
  const holdSum = new Map<number, number>();
  const holdMax = new Map<number, number>();
  const firstTs = new Map<number, number>();
  const lastTs = new Map<number, number>();
  for (const k of base.keyStats) {
    keyCounts.set(k.keyId, k.count);
    rawLabels.set(k.keyId, k.label);
    holdSum.set(k.keyId, (k.holdAvgMs || 0) * k.count);
    holdMax.set(k.keyId, k.holdMaxMs || 0);
    firstTs.set(k.keyId, k.firstTs || 0);
    lastTs.set(k.keyId, k.lastTs || 0);
  }
  for (const [id, count] of live.keyCounts) keyCounts.set(id, (keyCounts.get(id) || 0) + count);
  for (const [id, sum] of live.holdSum) holdSum.set(id, (holdSum.get(id) || 0) + sum);
  for (const [id, max] of live.holdMax) holdMax.set(id, Math.max(holdMax.get(id) || 0, max));
  const keyStats = Array.from(keyCounts.entries())
    .map(([keyId, count]) => ({
      keyId,
      label: rawLabels.get(keyId) ?? rawKeyLabel(keyId),
      count,
      ratio: keys ? count / keys : 0,
      holdAvgMs: count > 0 ? Math.round((holdSum.get(keyId) || 0) / count) : 0,
      holdMaxMs: holdMax.get(keyId) || 0,
      firstTs: firstTs.get(keyId) || 0,
      lastTs: lastTs.get(keyId) || 0
    }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));

  const pairMap = new Map<string, { a: string; b: string; count: number; fast: number }>();
  for (const p of base.pairs) {
    const a = displayKey(p.a);
    const b = displayKey(p.b);
    const k = `${a}${PAIR_SEP}${b}`;
    const cur = pairMap.get(k) || { a, b, count: 0, fast: 0 };
    cur.count += p.count;
    cur.fast += p.fastCount;
    pairMap.set(k, cur);
  }
  const liveFast = new Map<number, number>();
  for (const [rawKey, count] of live.pairGap) {
    const pair = Math.floor(rawKey / 8);
    const bin = rawKey % 8;
    if (bin <= 2) liveFast.set(pair, (liveFast.get(pair) || 0) + count);
  }
  for (const [pair, count] of live.pair) {
    const a = keyLabel((pair >>> 16) & 0xffff);
    const b = keyLabel(pair & 0xffff);
    const k = `${a}${PAIR_SEP}${b}`;
    const cur = pairMap.get(k) || { a, b, count: 0, fast: 0 };
    cur.count += count;
    cur.fast += liveFast.get(pair) || 0;
    pairMap.set(k, cur);
  }
  const pairs = Array.from(pairMap.values())
    .sort((a, b) => b.count - a.count)
    .map(p => ({ a: p.a, b: p.b, count: p.count, fastCount: p.fast }));

  const gapHist = [...base.gapHist];
  for (const [rawKey, count] of live.pairGap) {
    const bin = rawKey % 8;
    if (bin < gapHist.length) gapHist[bin] += count;
  }
  let adFast = 0;
  let adTotal = 0;
  for (const p of pairs) {
    if ((p.a === 'A' && p.b === 'D') || (p.a === 'D' && p.b === 'A')) {
      adTotal += p.count;
      adFast += p.fastCount;
    }
  }
  const padMap = new Map<number, number>();
  for (const [id, count] of base.padButtons || []) padMap.set(id, count);
  for (const [id, count] of live.padButtons || []) padMap.set(id, (padMap.get(id) || 0) + count);
  const padButtons = Array.from(padMap.entries()).sort((a, b) => a[0] - b[0]);
  const mergeGrid = (baseCells: AppDetail['clickGrid'], liveCells: Array<[number, number]>) => {
    const m = new Map<string, number>();
    for (const c of baseCells) m.set(`${c.x},${c.y}`, c.v);
    for (const [cell, count] of liveCells) {
      const x = cell % 32;
      const y = Math.floor(cell / 32);
      const k = `${x},${y}`;
      m.set(k, (m.get(k) || 0) + count);
    }
    return Array.from(m.entries()).map(([k, v]) => {
      const [x, y] = k.split(',').map(Number);
      return { x, y, v };
    });
  };
  const mergeButtonGrid = (
    baseCells: AppDetail['clickButtonGrid'],
    liveCells: Array<[number, number[]]>
  ) => {
    const m = new Map<string, number[]>();
    for (const c of baseCells || []) m.set(`${c.x},${c.y}`, [...c.counts]);
    for (const [cell, counts] of liveCells || []) {
      const x = cell % 32;
      const y = Math.floor(cell / 32);
      const k = `${x},${y}`;
      const cur = m.get(k) ?? [0, 0, 0, 0, 0];
      m.set(k, cur.map((n, i) => n + (counts[i] || 0)));
    }
    return Array.from(m.entries()).map(([k, counts]) => {
      const [x, y] = k.split(',').map(Number);
      return { x, y, counts };
    });
  };
  return {
    ...base,
    seconds,
    keys,
    clicks,
    wheel,
    wheelUp,
    wheelDown,
    movePx,
    peakSpeed,
    buttons,
    padButtons,
    keyStats,
    pairs,
    gapHist,
    adFast,
    adTotal,
    clickGrid: mergeGrid(base.clickGrid, live.clickGrid),
    clickButtonGrid: mergeButtonGrid(base.clickButtonGrid, live.clickButtonGrid),
    moveGrid: mergeGrid(base.moveGrid, live.moveGrid)
  };
}

export function moveKmFromPx(px: number): number {
  const km = (px * 2.54) / 96 / 100000;
  return Number.isFinite(km) && km > 0 ? km : 0;
}

export function buildAppMouseExtra(detail: AppDetail): MouseExtra {
  const [left = 0, right = 0, middle = 0, side1 = 0, side2 = 0] = detail.buttons;
  const total = Math.max(detail.clicks, left + right + middle + side1 + side2);
  return {
    clicks: { left, right, middle, side1, side2, total },
    wheel: [detail.wheelUp, detail.wheelDown],
    peakSpeed: detail.peakSpeed,
    moveKm: moveKmFromPx(detail.movePx)
  };
}

export function isLockedMouseView(detail: Pick<AppDetail, 'movePx' | 'moveGrid'>): boolean {
  if (detail.movePx <= 50_000 || !detail.moveGrid.length) return false;
  let total = 0;
  let maxSingle = 0;
  let center = 0;
  for (const cell of detail.moveGrid) {
    total += cell.v;
    if (cell.v > maxSingle) maxSingle = cell.v;
    if (cell.x >= 14 && cell.x <= 17 && cell.y >= 7 && cell.y <= 10) center += cell.v;
  }
  if (total <= 0) return false;
  return maxSingle / total > 0.7 || center / total > 0.7;
}
