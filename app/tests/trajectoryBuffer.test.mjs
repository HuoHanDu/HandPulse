import test from 'node:test';
import assert from 'node:assert/strict';
import {
  MAX_POINTS,
  appendTuplesToBuffer,
  buildDistancePrefix,
  clearBuffer,
  createTraceBuffer,
  loadPointsIntoBuffer,
  mergeTuplesIntoBuffer
} from '../src/pages/trajectoryBuffer.ts';

const tuple = (ts, x, y) => [ts, x, y];

function dump(buf) {
  const out = [];
  for (let i = buf.head; i < buf.head + buf.len; i++) out.push([buf.ts[i], buf.x[i], buf.y[i]]);
  return out;
}

test('append handles tail, distance and gap break', () => {
  const buf = createTraceBuffer();
  let dist = 0;
  let r = appendTuplesToBuffer(buf, [tuple(1000, 0, 0), tuple(1010, 3, 4)], 0, dist);
  dist = r.totalDistPx;
  assert.equal(r.added, 2);
  assert.equal(dist, 5);
  // 超过 TRACE_GAP_MS：计入点但不计入距离
  r = appendTuplesToBuffer(buf, [tuple(5000, 6, 8)], 0, dist);
  dist = r.totalDistPx;
  assert.equal(r.added, 1);
  assert.equal(dist, 5);
  assert.deepEqual(dump(buf), [tuple(1000, 0, 0), tuple(1010, 3, 4), tuple(5000, 6, 8)]);
  assert.deepEqual(buf.box, { minX: 0, maxX: 6, minY: 0, maxY: 8 });
  assert.equal(buildDistancePrefix(buf)[1], 5);
  assert.equal(buildDistancePrefix(buf)[2], 5);
});

test('merge fills a missing middle point from reconciliation instead of dropping it', () => {
  const buf = createTraceBuffer();
  let r = appendTuplesToBuffer(
    buf,
    [tuple(1000, 0, 0), tuple(1010, 10, 0), tuple(1020, 20, 0), tuple(1030, 30, 0)],
    0,
    0
  );
  let dist = r.totalDistPx;
  // 实时帧背压丢了 1015；对账从 DB 拿到重叠点 1000/1015/1020 和新点 1040。
  r = mergeTuplesIntoBuffer(
    buf,
    [tuple(1000, 0, 0), tuple(1015, 15, 0), tuple(1020, 20, 0), tuple(1040, 40, 0)],
    0,
    dist
  );
  dist = r.totalDistPx;
  assert.equal(r.compacted, true, '检测到缺口应重建缓冲');
  assert.deepEqual(
    dump(buf).map(p => p[0]),
    [1000, 1010, 1015, 1020, 1030, 1040]
  );
  assert.equal(dist, 40, '重建后距离应是连续路径总长');
  assert.deepEqual(
    dump(buf),
    dump(buf).slice().sort((a, b) => a[0] - b[0])
  );
});

test('merge with only already-present points is a no-op; tail-only stays incremental', () => {
  const buf = createTraceBuffer();
  let r = appendTuplesToBuffer(buf, [tuple(1000, 0, 0), tuple(1010, 10, 0)], 0, 0);
  let dist = r.totalDistPx;
  r = mergeTuplesIntoBuffer(buf, [tuple(1000, 0, 0), tuple(1010, 10, 0)], 0, dist);
  assert.equal(r.added, 0);
  assert.equal(r.compacted, false);
  assert.equal(r.pruned, false);
  r = mergeTuplesIntoBuffer(buf, [tuple(1020, 20, 0)], 0, dist);
  assert.equal(r.added, 1);
  assert.equal(r.compacted, false);
});

test('startTs pruning drops old head points and distance', () => {
  const buf = createTraceBuffer();
  let r = appendTuplesToBuffer(buf, [tuple(1000, 0, 0), tuple(1010, 10, 0), tuple(1020, 20, 0)], 0, 0);
  let dist = r.totalDistPx;
  assert.equal(dist, 20);
  r = appendTuplesToBuffer(buf, [tuple(1030, 30, 0)], 1015, dist);
  dist = r.totalDistPx;
  assert.equal(r.pruned, true);
  assert.deepEqual(dump(buf), [tuple(1020, 20, 0), tuple(1030, 30, 0)]);
  assert.equal(dist, 10);
  assert.equal(buf.box.minX, 20);
});

test('buffer caps at MAX_POINTS keeping newest points', () => {
  const buf = createTraceBuffer();
  const batch = [];
  for (let i = 0; i < MAX_POINTS + 5; i++) batch.push(tuple(1000 + i, i, 0));
  const r = appendTuplesToBuffer(buf, batch, 0, 0);
  assert.equal(r.exceeded, true);
  assert.equal(buf.len, MAX_POINTS);
  assert.equal(buf.ts[buf.head], 1000 + 5);
  assert.equal(buf.ts[buf.head + buf.len - 1], 1000 + MAX_POINTS + 4);
});

test('load and clear reset buffer state', () => {
  const buf = createTraceBuffer();
  const pts = [
    { ts: 1000, x: 1, y: 2 },
    { ts: 1010, x: 4, y: 6 }
  ];
  const { totalDistPx, exceeded } = loadPointsIntoBuffer(buf, pts);
  assert.equal(exceeded, false);
  assert.equal(totalDistPx, 5);
  assert.equal(buf.len, 2);
  const ver = buf.version;
  clearBuffer(buf);
  assert.equal(buf.len, 0);
  assert.equal(buf.box, null);
  assert.equal(buf.version, ver + 1);
});
