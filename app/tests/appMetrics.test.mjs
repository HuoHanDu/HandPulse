import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildAppMouseExtra,
  isLockedMouseView,
  mergeDetail
} from '../src/pages/appMetrics.ts';

function baseDetail() {
  return {
    name: 'code.exe',
    exePath: 'C:\\Apps\\Code.exe',
    seconds: 10,
    keys: 2,
    clicks: 1,
    wheel: 2,
    wheelUp: 1,
    wheelDown: 1,
    movePx: 100,
    peakSpeed: 50,
    holdAvgMs: 150,
    holdMaxMs: 200,
    buttons: [1, 0, 0, 0, 0],
    keyStats: [{
      keyId: 30, label: 'A', count: 2, ratio: 1,
      holdAvgMs: 150, holdMaxMs: 200, firstTs: 0, lastTs: 0
    }],
    pairs: [{ a: 'A', b: 'D', count: 1, fastCount: 1 }],
    directedPairs: [{ a: 'A', b: 'D', count: 1, fastCount: 1 }],
    padButtons: [[0, 1]],
    gapHist: [1, 0, 0, 0, 0, 0, 0],
    adFast: 1,
    adTotal: 1,
    clickGrid: [{ x: 1, y: 2, v: 1 }],
    clickButtonGrid: [{ x: 1, y: 2, counts: [1, 0, 0, 0, 0] }],
    moveGrid: [{ x: 1, y: 2, v: 1 }],
    sessions: []
  };
}

function liveUsage() {
  return {
    ms: 3000, keys: 2, clicks: 1, wheel: 3,
    wheelUp: 2, wheelDown: 1, px: 50, peakSpeed: 120,
    buttons: [0, 1, 0, 0, 0],
    holdSum: [[30, 500]], holdMax: [[30, 400]],
    keyCounts: [[30, 2]], padButtons: [[1, 2]],
    pair: [], pairGap: [], clickGrid: [],
    clickButtonGrid: [[2 * 32 + 1, [0, 2, 0, 0, 1]]],
    moveGrid: []
  };
}

test('mergeDetail merges hold duration, wheel directions, peak speed and pad buttons', () => {
  const merged = mergeDetail(baseDetail(), liveUsage());
  assert.equal(merged.wheel, 5);
  assert.equal(merged.wheelUp, 3);
  assert.equal(merged.wheelDown, 2);
  assert.equal(merged.peakSpeed, 120);
  assert.equal(merged.keyStats[0].count, 4);
  assert.equal(merged.keyStats[0].holdAvgMs, 200);
  assert.equal(merged.keyStats[0].holdMaxMs, 400);
  assert.deepEqual(merged.padButtons, [[0, 1], [1, 2]]);
  assert.deepEqual(merged.clickButtonGrid, [{ x: 1, y: 2, counts: [1, 2, 0, 0, 1] }]);
});

test('buildAppMouseExtra uses real directional wheel counts and peak speed', () => {
  const extra = buildAppMouseExtra(baseDetail());
  assert.deepEqual(extra.wheel, [1, 1]);
  assert.equal(extra.peakSpeed, 50);
});

test('isLockedMouseView requires both high movement and concentrated grid', () => {
  assert.equal(isLockedMouseView({ movePx: 50_000, moveGrid: [{ x: 16, y: 9, v: 100 }] }), false);
  assert.equal(isLockedMouseView({ movePx: 50_001, moveGrid: [{ x: 16, y: 9, v: 80 }, { x: 1, y: 1, v: 20 }] }), true);
  assert.equal(isLockedMouseView({
    movePx: 60_000,
    moveGrid: [
      { x: 14, y: 7, v: 20 }, { x: 15, y: 8, v: 20 }, { x: 16, y: 9, v: 20 }, { x: 17, y: 10, v: 20 },
      { x: 1, y: 1, v: 20 }
    ]
  }), true);
  assert.equal(isLockedMouseView({
    movePx: 60_000,
    moveGrid: [{ x: 1, y: 1, v: 25 }, { x: 2, y: 2, v: 25 }, { x: 3, y: 3, v: 25 }, { x: 4, y: 4, v: 25 }]
  }), false);
});
