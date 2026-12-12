import { useMemo, useReducer, useRef, useEffect, useState, type CSSProperties } from 'react';
import { useApp } from '../app/store';
import { useReducedMotion } from '../app/useReducedMotion';
import { isTauri, loadKeyboard, loadPatterns } from '../ipc/client';
import { usePageData } from '../state/usePageData';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { localDateKey, useMonotonic } from '../state/useMonotonic';
import { KeyboardCanvas, type KeyboardHandle } from '../keyboard/KeyboardCanvas';
import { KEYS, displayKey, keyPos } from '../keyboard/layout';
import { Top10List } from '../keyboard/Top10List';
import { KeyboardPatterns } from '../keyboard/KeyboardPatterns';
import { CollapsibleCard } from '../ui/CollapsibleCard';
import { LEVELS } from '../mock/mock';
import type { KeyStat, PatternStats } from '../ipc/types';

const LEGEND_LABELS = ['无', '很低', '低', '中', '高', '最高'];
const KEY_LABEL_SET = new Set(KEYS.map((k) => k.label));

function pad2(n: number): string {
  return (n < 10 ? '0' : '') + n;
}

function levelOf(count: number, max: number): number {
  if (!count || !max) return 0;
  const r = count / max;
  if (r > 0.75) return 5;
  if (r > 0.45) return 4;
  if (r > 0.2) return 3;
  if (r > 0.05) return 2;
  return 1;
}

function fmtActiveMinute(val: number | undefined, count: number, sibling: number | undefined): string {
  if (count <= 0 || val === undefined || !Number.isFinite(val)) return '—';
  if (val === 0 && (!sibling || sibling === 0)) return '—';
  if (val > 1440) {
    const d = new Date(val);
    return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  }
  const h = Math.floor(val / 60) % 24;
  const m = Math.floor(val % 60);
  return `${pad2(h)}:${pad2(m)}`;
}

function mouseTokenLabel(token: number): string {
  return token === 104 ? '左键'
    : token === 105 ? '右键'
      : token === 106 ? '中键'
        : token === 107 ? '侧键1'
          : token === 108 ? '侧键2'
            : `#${token}`;
}

interface Props {
  active: boolean;
}

export function KeyboardPage({ active }: Props) {
  const { state, dispatch } = useApp();
  const range = state.ranges.keyboard;
  const { data } = usePageData(`keyboard:${range}`, () => loadKeyboard(range));
  const overlay = useLiveOverlay(data, active);
  const keyStats = useMemo(() => {
    const base = data?.keyStats ?? [];
    if (!overlay.keysTotal) return base;
    return base
      .map((s) => ({ ...s, count: s.count + (overlay.keyCount.get(s.keyId) || 0) }))
      .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
  }, [data, overlay]);
  const kbRef = useRef<KeyboardHandle>(null);
  const [, tick] = useReducer((x: number) => x + 1, 0);
  const reduceMotion = useReducedMotion();
  const [patterns, setPatterns] = useState<PatternStats | null>(null);

  useEffect(() => {
    if (!active) return;
    if (state.empty) {
      setPatterns(null);
      return;
    }
    let alive = true;
    loadPatterns(range)
      .then((res) => { if (alive) setPatterns(res); })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [active, range, state.dataVersion, state.empty, state.sessionVersion]);

  const patternsOverlay = useLiveOverlay(patterns, active);

  useEffect(() => {
    if (!state.paused) return;
    const timer = window.setInterval(tick, 1000);
    return () => window.clearInterval(timer);
  }, [state.paused]);

  const counts = useMemo(() => {
    const map = new Map<string, number>();
    keyStats.forEach((stat) => map.set(stat.label, stat.count));
    return map;
  }, [keyStats]);

  const keyStatMap = useMemo(() => {
    const map = new Map<string, KeyStat>();
    keyStats.forEach((stat) => map.set(stat.label, stat));
    return map;
  }, [keyStats]);

  const idToLabel = useMemo(() => {
    const map = new Map<number, string>();
    keyStats.forEach((stat) => map.set(stat.keyId, stat.label));
    return map;
  }, [keyStats]);

  const mergedPairs = useMemo(() => {
    if (state.empty || state.viewReset) return [] as Array<{ a: string; b: string; count: number }>;
    const map = new Map<string, { a: string; b: string; count: number }>();
    const add = (a: string, b: string, count: number) => {
      if (!count) return;
      const key = `${a}\u0000${b}`;
      const cur = map.get(key) || { a, b, count: 0 };
      cur.count += count;
      map.set(key, cur);
    };
    for (const p of patterns?.pairs ?? []) {
      add(p.a, p.b, p.count);
    }
    patternsOverlay.pairs.forEach((delta, pair) => {
      const tokA = (pair >>> 16) & 0xffff;
      const tokB = pair & 0xffff;
      const a = idToLabel.get(tokA) ?? mouseTokenLabel(tokA);
      const b = idToLabel.get(tokB) ?? mouseTokenLabel(tokB);
      add(a, b, delta);
    });
    return Array.from(map.values()).sort((x, y) => y.count - x.count);
  }, [patterns, patternsOverlay, idToLabel, state.empty, state.viewReset]);

  const cleared = state.empty || state.viewReset;
  const maxCount = cleared ? 0 : (keyStats[0]?.count ?? 0);
  const rawTotal = useMonotonic(
    (data?.total ?? 0) + overlay.keysTotal,
    `${range}|${state.empty}|${localDateKey()}|${state.sessionVersion}`,
    range === '24h'
  );
  const total = cleared ? 0 : rawTotal;
  const rangeLabel = data?.rangeLabel ?? '今日';
  const maskShown = state.paused || state.empty;
  const elapsed = state.paused ? Math.floor((Date.now() - state.pausedAt) / 1000) : 0;
  const pauseText = `已暂停 ${Math.floor(elapsed / 60)}:${pad2(elapsed % 60)}，恢复后继续写入。`;

  const topKey = !cleared && keyStats[0] && keyStats[0].count > 0 ? keyStats[0] : null;
  const activeKeyCount = cleared ? 0 : keyStats.filter((s) => s.count > 0).length;
  const activeKeyPct = Math.min(100, Math.round((activeKeyCount / state.layout) * 100));

  const longestHoldStat = useMemo(() => {
    if (cleared) return null;
    let best: KeyStat | null = null;
    for (const s of keyStats) {
      if (s.holdMaxMs > (best?.holdMaxMs ?? 0)) best = s;
    }
    return best && best.holdMaxMs > 0 ? best : null;
  }, [keyStats, cleared]);

  const topPair = mergedPairs[0] ?? null;

  const rangePrefix =
    state.ranges.keyboard === 'session'
      ? '本次'
      : state.ranges.keyboard === '24h'
        ? '近 24 小时'
        : state.ranges.keyboard === 'week'
          ? '近 7 天'
          : '今天';

  const summaryLine = state.empty
    ? '还没有记录到按键 —— 敲几个键试试。'
    : !data
      ? '正在读取按键数据…'
      : `${rangePrefix}累计 ${total.toLocaleString('en-US')} 次按键` +
        (topKey ? ` · 最高频 ${displayKey(topKey.label)} (${topKey.count.toLocaleString('en-US')} 次)` : '');

  const selectedKey = state.sel;
  const drawerOpen = selectedKey !== null;
  const selectedStat = selectedKey ? keyStatMap.get(selectedKey) : undefined;
  const selectedCount = cleared ? 0 : (selectedStat?.count ?? 0);
  const selectedRatio = total > 0 ? selectedCount / total : 0;
  const selectedRank = selectedKey && selectedCount > 0 ? keyStats.findIndex((s) => s.label === selectedKey) + 1 : 0;
  const selectedLevel = levelOf(selectedCount, maxCount);
  const selectedPos = selectedKey ? keyPos(selectedKey) : null;
  const selectedDisplay = selectedKey ? displayKey(selectedKey) : '';

  const relatedPairs = useMemo(() => {
    if (!selectedKey || !mergedPairs.length) return [];
    const out: Array<{ partnerRaw: string; partnerDisplay: string; count: number; canPick: boolean }> = [];
    for (const p of mergedPairs) {
      if (p.a === selectedKey || p.b === selectedKey) {
        const partnerRaw = p.a === selectedKey ? p.b : p.a;
        out.push({
          partnerRaw,
          partnerDisplay: displayKey(partnerRaw),
          count: p.count,
          canPick: KEY_LABEL_SET.has(partnerRaw)
        });
        if (out.length >= 4) break;
      }
    }
    return out;
  }, [selectedKey, mergedPairs]);

  const pick = (label: string, pulse = false) => {
    dispatch({ type: 'select', label });
    if (pulse) kbRef.current?.pulse(label);
  };

  const topSharePct = topKey && total > 0 ? ((topKey.count / total) * 100).toFixed(1) : '0.0';

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="keyboard" aria-label="键盘使用">
      <div className="kb-toolbar">
        <div className="kb-toolbar-summary">
          <span className="kb-summary-text">{summaryLine}</span>
          {state.viewReset && <span className="kb-reset-badge">视图已重置</span>}
        </div>
        <div className="kb-toolbar-controls">
          <div className="seg" id="dispSeg" role="group" aria-label="显示模式">
            {([['all', '全部'], ['heat', '热力'], ['real', '实时']] as const).map(([v, label]) => (
              <button
                key={v}
                type="button"
                data-v={v}
                aria-pressed={state.disp === v}
                onClick={() => dispatch({ type: 'setDisp', disp: v })}
              >
                {label}
              </button>
            ))}
          </div>
          <div className="seg" id="layoutSeg" role="group" aria-label="键盘布局">
            {([104, 87] as const).map((v) => (
              <button
                key={v}
                type="button"
                data-v={v}
                aria-pressed={state.layout === v}
                onClick={() => dispatch({ type: 'setLayout', layout: v })}
              >
                {v} 键
              </button>
            ))}
          </div>
          <button
            className="tbtn"
            id="resetView"
            type="button"
            onClick={() => {
              if (state.viewReset) {
                dispatch({ type: 'restore' });
                dispatch({ type: 'toast', message: '已恢复视图显示。' });
              } else {
                dispatch({ type: 'modal', modal: 'reset' });
              }
            }}
          >
            {state.viewReset ? '恢复视图' : '重置视图'}
          </button>
        </div>
      </div>

      <div className={'kb-workspace' + (drawerOpen ? ' has-drawer' : '')}>
        <div className="kb-main">
          <div className="hp-card kb-stage-card">
            <KeyboardCanvas
              ref={kbRef}
              active={active}
              layout={state.layout}
              disp={state.disp}
              counts={counts}
              maxCount={maxCount}
              sel={state.sel}
              paused={state.paused}
              empty={state.empty}
              reduce={reduceMotion}
              minU={20}
            />

            <div className="kb-legend-bar">
              <div className="legend" id="legend">
                <span className="legend-title">热力</span>
                {LEVELS.map((L, i) => (
                  <span className="legend-item" key={i}>
                    <i style={{ ['--c' as string]: L.c } as CSSProperties} />
                    {LEGEND_LABELS[i]}
                  </span>
                ))}
              </div>
              <span className="kb-legend-hint">
                {selectedKey
                  ? `已选中 ${selectedDisplay} · 按 Esc 或再次点击收起`
                  : '点击任意键位查看详情'}
              </span>
            </div>

            <div className="page-mask" id="kbMask" hidden={!maskShown}>
              <div className="mask-title" id="kbMaskTitle">
                {state.paused ? '记录已暂停' : '还没有记录到按键 —— 敲几个键试试'}
              </div>
              <div className="mask-note" id="kbMaskNote">
                {state.paused ? pauseText : isTauri ? '数据已清空，点「开始记录」后继续统计。' : '示例数据已清空。'}
              </div>
              <button
                className="mask-btn"
                id="kbMaskBtn"
                type="button"
                onClick={() => {
                  if (state.paused) dispatch({ type: 'togglePause' });
                  else dispatch({ type: 'restore' });
                }}
              >
                {state.paused ? '恢复采集' : isTauri ? '开始记录' : '恢复演示数据'}
              </button>
            </div>
          </div>
        </div>

        <aside
          className={'kb-drawer' + (drawerOpen ? ' is-open' : '')}
          aria-label="单键详情"
          aria-hidden={!drawerOpen}
        >
          {selectedKey && (
            <div className="kb-drawer-inner">
              <div className="kb-drawer-head">
                <div
                  className="kb-drawer-cap mono"
                  data-lv={selectedLevel}
                  style={{
                    ['--cap-fill' as string]: LEVELS[selectedLevel].c,
                    ['--cap-ink' as string]: LEVELS[selectedLevel].ink,
                    ['--cap-bd' as string]: LEVELS[selectedLevel].bd
                  } as CSSProperties}
                >
                  {selectedDisplay}
                </div>
                <div className="kb-drawer-title">
                  <div className="kb-drawer-name">
                    {selectedDisplay}
                    {selectedKey !== selectedDisplay && (
                      <span className="kb-drawer-raw mono">{selectedKey}</span>
                    )}
                  </div>
                  <div className="kb-drawer-sub">
                    {selectedRank > 0 ? `第 ${selectedRank} 位` : '暂无触发'}
                    {selectedPos && selectedPos.row > 0 ? ` · 第 ${selectedPos.row} 行 ${selectedPos.col} 列` : ''}
                  </div>
                </div>
                <button
                  type="button"
                  className="kb-drawer-close"
                  aria-label="关闭键位详情"
                  onClick={() => dispatch({ type: 'select', label: null })}
                >
                  ×
                </button>
              </div>

              <div className="kb-drawer-primary">
                <div className="kb-drawer-count-row">
                  <span className="kb-drawer-label">按键次数</span>
                  <span className="kb-drawer-share mono">{(selectedRatio * 100).toFixed(1)}%</span>
                </div>
                <div className="kb-drawer-big mono">{selectedCount.toLocaleString('en-US')}</div>
                <div className="kb-drawer-meter">
                  <i
                    style={{
                      width: `${selectedCount > 0 ? Math.max(2, Math.min(100, selectedRatio * 100)) : 0}%`,
                      background: selectedLevel > 0 ? LEVELS[selectedLevel].c : 'var(--accent)'
                    }}
                  />
                </div>
              </div>

              <div className="kb-drawer-metrics">
                <div className="kb-dm-item">
                  <span>平均按住</span>
                  <b className="mono">
                    {selectedCount > 0 && selectedStat ? `${selectedStat.holdAvgMs.toLocaleString('en-US')} ms` : '—'}
                  </b>
                </div>
                <div className="kb-dm-item">
                  <span>最长按住</span>
                  <b className="mono">
                    {selectedCount > 0 && selectedStat ? `${selectedStat.holdMaxMs.toLocaleString('en-US')} ms` : '—'}
                  </b>
                </div>
                <div className="kb-dm-item">
                  <span>首次活跃</span>
                  <b className="mono">
                    {fmtActiveMinute(selectedStat?.firstTs, selectedCount, selectedStat?.lastTs)}
                  </b>
                </div>
                <div className="kb-dm-item">
                  <span>最近活跃</span>
                  <b className="mono">
                    {fmtActiveMinute(selectedStat?.lastTs, selectedCount, selectedStat?.firstTs)}
                  </b>
                </div>
              </div>

              {relatedPairs.length > 0 && (
                <div className="kb-drawer-pairs">
                  <div className="kb-drawer-sec-title">高频关联键对</div>
                  <div className="kb-drawer-pair-list">
                    {relatedPairs.map((item) => {
                      const pct = Math.max(8, Math.round((item.count / relatedPairs[0].count) * 100));
                      return (
                        <button
                          key={item.partnerRaw}
                          type="button"
                          className="kb-drawer-pair-row"
                          disabled={!item.canPick}
                          title={item.canPick ? `点击查看 ${item.partnerDisplay}` : undefined}
                          onClick={() => {
                            if (item.canPick) pick(item.partnerRaw, true);
                          }}
                        >
                          <span className="kb-pair-name">
                            {selectedDisplay} + {item.partnerDisplay}
                          </span>
                          <span className="kb-pair-bar">
                            <i style={{ width: `${pct}%` }} />
                          </span>
                          <span className="kb-pair-cnt mono">{item.count.toLocaleString('en-US')}</span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}
            </div>
          )}
        </aside>
      </div>

      <div className="kb-kpi-grid">
        <div className="hp-card kb-kpi-card">
          <div className="kb-kpi-head">
            <span className="kb-kpi-label">总按键数</span>
            <span className="kb-kpi-tag">{rangeLabel}</span>
          </div>
          <div className="kb-kpi-val mono">{total.toLocaleString('en-US')}</div>
          <div className="kb-kpi-sub">
            活跃 {activeKeyCount} / {state.layout} 键（{activeKeyPct}%）
          </div>
        </div>

        <button
          type="button"
          className={'hp-card kb-kpi-card kb-kpi-interactive' + (topKey && state.sel === topKey.label ? ' is-sel' : '')}
          disabled={!topKey}
          onClick={() => { if (topKey) pick(topKey.label, true); }}
        >
          <div className="kb-kpi-head">
            <span className="kb-kpi-label">最高频键</span>
            {topKey && <span className="kb-kpi-tag mono">{topSharePct}%</span>}
          </div>
          <div className="kb-kpi-val mono">{topKey ? displayKey(topKey.label) : '—'}</div>
          <div className="kb-kpi-sub">
            {topKey
              ? `${topKey.count.toLocaleString('en-US')} 次 · 点击查看详情`
              : '暂无按键记录'}
          </div>
        </button>

        <div className="hp-card kb-kpi-card">
          <div className="kb-kpi-head">
            <span className="kb-kpi-label">最长按住 / 组合键</span>
            {longestHoldStat && <span className="kb-kpi-tag">{displayKey(longestHoldStat.label)} 键</span>}
          </div>
          <div className="kb-kpi-val mono">
            {longestHoldStat
              ? `${longestHoldStat.holdMaxMs.toLocaleString('en-US')} ms`
              : topPair
                ? `${displayKey(topPair.a)} + ${displayKey(topPair.b)}`
                : '—'}
          </div>
          <div className="kb-kpi-sub">
            {topPair
              ? `高频组合 ${displayKey(topPair.a)} + ${displayKey(topPair.b)}（${topPair.count.toLocaleString('en-US')} 次）`
              : longestHoldStat
                ? `平均按住 ${longestHoldStat.holdAvgMs.toLocaleString('en-US')} ms`
                : '暂无组合与按住数据'}
          </div>
        </div>
      </div>

      <div className="kb-cards-grid">
        <CollapsibleCard
          title="Top 10 键位"
          badge={topKey ? `最高 ${displayKey(topKey.label)}` : undefined}
          subtitle="点击行查看单键详情"
          storageKey="hp.kb.top10"
          defaultOpen={true}
        >
          <Top10List
            keyStats={keyStats}
            total={total}
            sel={state.sel}
            empty={state.empty}
            viewReset={state.viewReset}
            onPick={(label) => pick(label, true)}
          />
        </CollapsibleCard>

        <CollapsibleCard
          title="操作习惯"
          subtitle="高频相邻键对与击键间隔"
          storageKey="hp.kb.patterns"
          defaultOpen={true}
        >
          <KeyboardPatterns patterns={patterns} overlay={patternsOverlay} keyStats={keyStats} />
        </CollapsibleCard>
      </div>
    </section>
  );
}
