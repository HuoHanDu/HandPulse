import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildActionHints,
  buildSemanticRanking,
  computeSemanticDiagnostics,
  sourceLabel,
  tokenLabel
} from '../src/games/gameSemantics.ts';

function binding(actionId, label, category, tokens, scope = null) {
  return { actionId, label, category, tokens, modifiers: [], scope, isDefault: false };
}

function keyStat(keyId, label, count, holdAvgMs = 0) {
  return { keyId, label, count, ratio: 0, holdAvgMs, holdMaxMs: holdAvgMs, firstTs: 0, lastTs: 0 };
}

test('source labels and token labels cover mouse and keyboard', () => {
  assert.equal(sourceLabel('auto_parsed'), '自动读取');
  assert.equal(sourceLabel('manual_override'), '手动覆写');
  assert.equal(sourceLabel('unparsed'), '未解析');
  assert.equal(tokenLabel(34), 'Q');
  assert.equal(tokenLabel(104), '鼠标左键');
});

test('buildActionHints maps bindings to keycaps with action ids, counts and hold time', () => {
  const bindings = [binding('evtCastSpell1', 'Q技能', 'skill1', [34])];
  const hints = buildActionHints(bindings, [keyStat(34, 'Q', 5, 42)]);
  const hint = hints.get('Q');
  assert.ok(hint);
  assert.equal(hint.short, 'Q技能');
  assert.match(hint.title, /evtCastSpell1/);
  assert.match(hint.title, /5 次/);
  assert.match(hint.title, /42 ms/);
});

test('diagnostics flag cold core keys and high-frequency unbound non-system keys', () => {
  const bindings = [
    binding('evtCastSpell1', 'Q技能', 'skill1', [34]),
    binding('evtCastSpell4', 'R技能', 'ultimate', [37]),
    binding('agent.spell', '特工技能', 'skill2', [36], 'Jett')
  ];
  const stats = [
    keyStat(34, 'Q', 0),
    keyStat(37, 'R', 150),
    keyStat(36, 'E', 0),
    keyStat(53, 'D', 80),
    keyStat(33, 'Tab', 200)
  ];
  const diag = computeSemanticDiagnostics(bindings, stats, 1000);
  assert.deepEqual(diag.coldKeys.map(x => x.actionId), ['evtCastSpell1']);
  assert.equal(diag.coldKeys[0].count, 0);
  assert.deepEqual(diag.suspectedHotkeys.map(x => x.label), ['D']);
});

test('full semantic ranking lists WASD and sorts by press count without truncation', () => {
  const bindings = [
    binding('move_forward', '前进', 'move_forward', [35]),
    binding('move_back', '后退', 'move_back', [52]),
    binding('move_left', '左移', 'move_left', [51]),
    binding('move_right', '右移', 'move_right', [53]),
    binding('jump', '跳跃', 'jump', [79]),
    binding('fire', '主要开火', 'primary_fire', [104])
  ];
  const stats = [
    keyStat(35, 'W', 90),
    keyStat(52, 'S', 25),
    keyStat(51, 'A', 40),
    keyStat(53, 'D', 45),
    keyStat(79, 'Space', 10, 65)
  ];
  const rows = buildSemanticRanking(bindings, stats, 210);
  assert.equal(rows.length, 6);
  assert.deepEqual(rows.slice(0, 5).map(r => r.actionId), [
    'move_forward', 'move_right', 'move_left', 'move_back', 'jump'
  ]);
  assert.equal(rows[0].keyLabel, 'W');
  assert.equal(rows[0].count, 90);
  assert.equal(rows[4].holdAvgMs, 65);
  const fire = rows.find(r => r.actionId === 'fire');
  assert.equal(fire.count, null);
  assert.match(fire.keyLabel, /鼠标左键/);
});
