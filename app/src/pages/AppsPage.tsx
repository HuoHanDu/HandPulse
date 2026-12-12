import { useEffect, useMemo, useState } from 'react';
import { useApp, type Cell, type Layer } from '../app/store';
import { useReducedMotion } from '../app/useReducedMotion';
import { useForegroundEnabled, writeForegroundEnabled } from '../app/foregroundSetting';
import { loadAppDetail, loadAppStats } from '../ipc/client';
import type { AppDetail, AppStat, LiveAppUsage, MouseExtra } from '../ipc/types';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { KeyboardCanvas } from '../keyboard/KeyboardCanvas';
import { Top10List } from '../keyboard/Top10List';
import { KEYS, displayKey } from '../keyboard/layout';
import { MouseSvg } from '../mouse/MouseSvg';
import { ScreenGrid } from '../mouse/ScreenGrid';
import { CollapsibleCard } from '../ui/CollapsibleCard';
import { Segmented } from '../ui/Segmented';

const GAP_LABELS = ['0–40', '40–80', '80–120', '120–200', '200–350', '350–500', '500+'];
const BUTTON_LABELS = ['左键', '右键', '中键', '侧键1', '侧键2'];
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

function mergeDetail(base: AppDetail, live: LiveAppUsage | undefined): AppDetail {
  if (!live) return base;
  const seconds = base.seconds + Math.floor(live.ms / 1000);
  const keys = base.keys + live.keys;
  const clicks = base.clicks + live.clicks;
  const wheel = base.wheel + live.wheel;
  const movePx = base.movePx + live.px;
  const buttons = base.buttons.map((n, i) => n + (live.buttons[i] || 0));

  const keyCounts = new Map<number, number>();
  const rawLabels = new Map<number, string>();
  for (const k of base.keyStats) {
    keyCounts.set(k.keyId, k.count);
    rawLabels.set(k.keyId, k.label);
  }
  for (const [id, count] of live.keyCounts) keyCounts.set(id, (keyCounts.get(id) || 0) + count);
  const keyStats = Array.from(keyCounts.entries())
    .map(([keyId, count]) => ({
      keyId,
      label: rawLabels.get(keyId) ?? rawKeyLabel(keyId),
      count,
      ratio: keys ? count / keys : 0,
      holdAvgMs: 0,
      holdMaxMs: 0,
      firstTs: 0,
      lastTs: 0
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
  return {
    ...base,
    seconds,
    keys,
    clicks,
    wheel,
    movePx,
    buttons,
    keyStats,
    pairs,
    gapHist,
    adFast,
    adTotal,
    clickGrid: mergeGrid(base.clickGrid, live.clickGrid),
    moveGrid: mergeGrid(base.moveGrid, live.moveGrid)
  };
}

function duration(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = seconds % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

function moveKmFromPx(px: number): number {
  const km = (px * 2.54) / 96 / 100000;
  return Number.isFinite(km) && km > 0 ? km : 0;
}

function formatDistance(px: number): string {
  const km = moveKmFromPx(px);
  if (km <= 0) return '0 m';
  if (km >= 1) return `${km.toFixed(2)} km`;
  const m = km * 1000;
  if (m >= 1) return `${Math.round(m)} m`;
  return `${Math.round(px)} px`;
}

function buildAppMouseExtra(detail: AppDetail): MouseExtra {
  const [left = 0, right = 0, middle = 0, side1 = 0, side2 = 0] = detail.buttons;
  const total = Math.max(detail.clicks, left + right + middle + side1 + side2);
  return {
    clicks: { left, right, middle, side1, side2, total },
    wheel: [detail.wheel, 0],
    peakSpeed: 0,
    moveKm: moveKmFromPx(detail.movePx)
  };
}

function MiniBars({ values, labels }: { values: number[]; labels: string[] }) {
  const max = Math.max(1, ...values);
  return (
    <div className="app-mini-bars">
      {values.map((v, i) => (
        <div className="app-mini-bar" key={labels[i]}>
          <span>{labels[i]}</span>
          <i><b style={{ width: `${v > 0 ? Math.max(3, Math.round((v / max) * 100)) : 0}%` }} /></i>
          <em className="mono">{v.toLocaleString('en-US')}</em>
        </div>
      ))}
    </div>
  );
}

function AppHabits({ detail }: { detail: AppDetail }) {
  const gapMax = Math.max(1, ...detail.gapHist);
  const adRate = detail.adTotal > 0 ? Math.round((detail.adFast / detail.adTotal) * 100) : 0;
  const pairs = detail.pairs.slice(0, 6);
  return (
    <div className="app-habits">
      <div className="app-habit-col">
        <div className="app-kicker">快速交替 A / D</div>
        <div className="app-habit-big mono">{detail.adFast.toLocaleString('en-US')}<span>次</span></div>
        <div className="app-habit-hint">
          {detail.adTotal > 0
            ? `120ms 内 · 共 ${detail.adTotal.toLocaleString('en-US')} 次 · 占比 ${adRate}%`
            : '该应用暂无 A/D 交替记录'}
        </div>
        <div className="app-meter"><i style={{ width: `${adRate}%` }} /></div>
      </div>

      <div className="app-habit-col app-habit-pairs">
        <div className="app-kicker">高频组合</div>
        {pairs.length ? pairs.map(p => (
          <div className="app-habit-row" key={`${p.a}:${p.b}`}>
            <span title={`${p.a} + ${p.b}`}>{p.a} + {p.b}</span>
            <i><b style={{ width: `${Math.max(4, Math.round((p.count / pairs[0].count) * 100))}%` }} /></i>
            <em className="mono">{p.count.toLocaleString('en-US')}</em>
          </div>
        )) : <div className="app-empty-line">暂无组合数据</div>}
      </div>

      <div className="app-habit-col">
        <div className="app-kicker">按键间隔分布 (ms)</div>
        <div className="app-gap-grid">
          {GAP_LABELS.map((label, i) => {
            const count = detail.gapHist[i] ?? 0;
            const pct = count > 0 ? Math.max(6, Math.round((count / gapMax) * 100)) : 0;
            return (
              <div className="app-gap-cell" key={label} title={`${label} ms：${count.toLocaleString('en-US')} 次`}>
                <span><i style={{ height: `${pct}%` }} /></span>
                <em className="mono">{label}</em>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}

export function AppsPage({ active }: { active: boolean }) {
  const { state } = useApp();
  const range = state.ranges.apps;
  const enabled = useForegroundEnabled();
  const reduce = useReducedMotion();
  const [apps, setApps] = useState<AppStat[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [detail, setDetail] = useState<AppDetail | null>(null);
  const [followCurrent, setFollowCurrent] = useState(true);
  const [mouseLayer, setMouseLayer] = useState<Layer>('clicks');
  const [mouseCell, setMouseCell] = useState<Cell | null>(null);

  // 历史基准每次返回新对象时立即重置对应的实时增量基线，避免切回标签页或落桶后重复叠加。
  const appsLive = useLiveOverlay(apps, active);
  const live = useLiveOverlay(detail, active);
  const currentApp = live.currentApp ?? appsLive.currentApp;

  const liveApps = useMemo(() => {
    const map = new Map<string, AppStat>();
    for (const a of apps) map.set(a.name, { ...a });
    appsLive.apps.forEach((d, name) => {
      const cur = map.get(name);
      if (cur) {
        cur.seconds += Math.floor(d.ms / 1000);
        cur.keys += d.keys;
        cur.clicks += d.clicks;
        cur.wheel += d.wheel;
        cur.movePx += d.px;
      } else if (d.ms > 0 || d.keys > 0 || d.clicks > 0 || d.wheel > 0 || d.px > 0) {
        map.set(name, {
          name,
          seconds: Math.floor(d.ms / 1000),
          keys: d.keys,
          clicks: d.clicks,
          wheel: d.wheel,
          movePx: d.px
        });
      }
    });
    return Array.from(map.values()).sort((a, b) => b.seconds - a.seconds || a.name.localeCompare(b.name));
  }, [apps, appsLive]);

  const viewDetail = useMemo(
    () => (detail ? mergeDetail(detail, live.apps.get(detail.name)) : null),
    [detail, live]
  );

  useEffect(() => {
    if (!followCurrent || !enabled || !currentApp) return;
    if (selected === currentApp) return;
    setDetail(null);
    setSelected(currentApp);
    setMouseCell(null);
  }, [followCurrent, enabled, currentApp, selected]);

  useEffect(() => {
    if (!active || !enabled) return;
    if (state.empty) {
      setApps([]);
      setSelected(null);
      setDetail(null);
      return;
    }
    let alive = true;
    loadAppStats(range)
      .then(list => {
        if (!alive) return;
        setApps(list);
        setSelected(prev => (prev && list.some(a => a.name === prev)) ? prev : (list[0]?.name ?? null));
      })
      .catch(() => {});
    return () => { alive = false; };
  }, [active, enabled, range, state.dataVersion, state.empty, state.sessionVersion]);

  useEffect(() => {
    if (!active || !enabled || !selected || state.empty) {
      setDetail(null);
      return;
    }
    let alive = true;
    loadAppDetail(selected, range)
      .then(d => { if (alive) setDetail(d); })
      .catch(() => {});
    return () => { alive = false; };
  }, [active, enabled, range, selected, state.dataVersion, state.empty, state.sessionVersion]);

  const keyStats = viewDetail?.keyStats ?? [];
  const counts = useMemo(() => {
    const m = new Map<string, number>();
    for (const k of keyStats) m.set(k.label, k.count);
    return m;
  }, [keyStats]);
  const maxCount = keyStats[0]?.count ?? 0;
  const total = viewDetail?.keys ?? 0;

  const appMouseExtra = useMemo<MouseExtra | null>(
    () => (viewDetail ? buildAppMouseExtra(viewDetail) : null),
    [viewDetail]
  );

  if (!enabled) {
    return (
      <section className={'page' + (active ? ' active' : '')} data-page="apps" aria-label="前台应用">
        <div className="apps-optin-wrap">
          <div className="apps-optin-card">
            <div className="apps-optin-icon" aria-hidden="true">
              <svg width="28" height="28" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
                <rect x="3.5" y="4.5" width="7" height="7" rx="1.4" />
                <rect x="13.5" y="4.5" width="7" height="7" rx="1.4" />
                <rect x="3.5" y="14.5" width="7" height="5" rx="1.4" />
                <rect x="13.5" y="14.5" width="7" height="5" rx="1.4" />
              </svg>
            </div>
            <h2>按前台应用查看键鼠画像</h2>
            <p className="apps-optin-desc">
              开启后仅在本地按进程名（如 Code.exe）汇总键鼠统计，不记录窗口标题，密码管理器与虚拟键盘自动暂停采集。
            </p>
            <div className="apps-optin-pills" aria-label="隐私保障">
              <span>仅存本机 SQLite</span>
              <span>不读窗口标题</span>
              <span>敏感窗口自动暂停</span>
            </div>
            <button
              className="apps-optin-btn"
              type="button"
              onClick={() => writeForegroundEnabled(true)}
            >
              开启前台应用统计
            </button>
          </div>
        </div>
      </section>
    );
  }

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="apps" aria-label="前台应用">
      <div className="apps-layout">
        <aside className="apps-nav" aria-label="应用列表">
          <div className="apps-now-bar">
            <div className="apps-now-top">
              <span className="apps-now-label">
                <i className={'apps-now-dot' + (currentApp ? ' is-live' : '')} aria-hidden="true" />
                当前前台
              </span>
              <button
                type="button"
                className={'apps-follow-pill' + (followCurrent ? ' is-on' : '')}
                aria-pressed={followCurrent}
                onClick={() => setFollowCurrent(v => !v)}
              >
                {followCurrent ? '跟随中' : '跟随当前'}
              </button>
            </div>
            <div className="apps-now-exe mono" title={currentApp ?? undefined}>
              {currentApp ?? '等待检测…'}
            </div>
          </div>

          <div className="apps-nav-head">
            <span className="apps-nav-title">应用排行</span>
            <span className="apps-nav-count mono">{liveApps.length} 个</span>
          </div>

          <div className="apps-list">
            {liveApps.length ? liveApps.map((a, i) => {
              const maxSec = Math.max(1, liveApps[0]?.seconds || 1);
              const isCurrent = currentApp === a.name;
              return (
                <button
                  key={a.name}
                  type="button"
                  className={'apps-item' + (selected === a.name ? ' is-sel' : '')}
                  onClick={() => {
                    setFollowCurrent(false);
                    setDetail(null);
                    setSelected(a.name);
                    setMouseCell(null);
                  }}
                >
                  <span className="apps-rank mono">{String(i + 1).padStart(2, '0')}</span>
                  <span className="apps-name" title={a.name}>
                    {isCurrent && <i className="apps-item-live" aria-hidden="true" />}
                    {a.name}
                  </span>
                  <span className="apps-time mono">{duration(a.seconds)}</span>
                  <span className="apps-bar">
                    <i style={{ width: `${Math.max(3, Math.round((a.seconds / maxSec) * 100))}%` }} />
                  </span>
                </button>
              );
            }) : (
              <div className="apps-list-empty">
                还没有应用数据。<br />
                让任意窗口在前台停留几秒，或敲击键盘即可记录。
              </div>
            )}
          </div>
        </aside>

        <div className="apps-detail">
          {viewDetail && appMouseExtra ? (
            <>
              <div className="app-header-strip">
                <div className="app-header-id">
                  <h2 className="app-header-name mono" title={viewDetail.name}>{viewDetail.name}</h2>
                  <div className="app-header-tags">
                    <span className="app-tag mono">前台 {duration(viewDetail.seconds)}</span>
                    {currentApp === viewDetail.name && (
                      <span className="app-tag is-live">当前活跃</span>
                    )}
                  </div>
                </div>
                <div className="app-header-metrics">
                  <div className="app-metric">
                    <span>按键</span>
                    <b className="mono">{viewDetail.keys.toLocaleString('en-US')}</b>
                  </div>
                  <div className="app-metric">
                    <span>点击</span>
                    <b className="mono">{viewDetail.clicks.toLocaleString('en-US')}</b>
                  </div>
                  <div className="app-metric">
                    <span>滚轮</span>
                    <b className="mono">{viewDetail.wheel.toLocaleString('en-US')}</b>
                  </div>
                  <div className="app-metric">
                    <span>移动</span>
                    <b className="mono">{formatDistance(viewDetail.movePx)}</b>
                  </div>
                </div>
              </div>

              <div className="apps-primary-row">
                <section className="app-card app-kb-card" aria-label="该应用键盘实时热力图">
                  <div className="app-card-head">
                    <span className="app-card-title">键盘实时热力图</span>
                    <span className="app-card-meta mono">
                      {state.layout} 键 · {viewDetail.keys.toLocaleString('en-US')} 次
                    </span>
                  </div>
                  <div className="app-kb-stage">
                    <KeyboardCanvas
                      active={active}
                      layout={state.layout}
                      disp="all"
                      counts={counts}
                      maxCount={maxCount}
                      sel={null}
                      paused={state.paused}
                      empty={state.empty}
                      reduce={reduce}
                      minU={15}
                      maxU={26}
                      interactive={false}
                    />
                  </div>
                </section>

                <section className="app-card app-mouse-card" aria-label="该应用鼠标实时卡片">
                  <div className="app-card-head">
                    <span className="app-card-title">鼠标实时热力</span>
                    <span className="app-card-meta mono">
                      {viewDetail.clicks.toLocaleString('en-US')} 次点击
                    </span>
                  </div>
                  <div className="app-mouse-live-body">
                    <div className="app-mouse-svg-wrap">
                      <MouseSvg
                        extra={appMouseExtra}
                        factor={1}
                        empty={state.empty}
                        active={active}
                        compact
                      />
                    </div>
                    <div className="app-mouse-readouts">
                      <div className="app-mouse-stat">
                        <span>滚轮累计</span>
                        <b className="mono">{viewDetail.wheel.toLocaleString('en-US')}</b>
                      </div>
                      <div className="app-mouse-stat">
                        <span>移动距离</span>
                        <b className="mono">{formatDistance(viewDetail.movePx)}</b>
                      </div>
                      <div className="app-mouse-stat">
                        <span>双侧键</span>
                        <b className="mono">
                          {((viewDetail.buttons[3] || 0) + (viewDetail.buttons[4] || 0)).toLocaleString('en-US')}
                        </b>
                      </div>
                    </div>
                  </div>
                </section>
              </div>

              <div className="apps-collapsible-stack">
                <CollapsibleCard
                  title="Top 10 键位"
                  badge={keyStats.length ? `Top ${Math.min(10, keyStats.length)}` : undefined}
                  subtitle="占比 = 次数 / 该应用按键"
                  storageKey="hp.apps.top10"
                  defaultOpen={true}
                  className="app-top10-card"
                >
                  {keyStats.length ? (
                    <Top10List
                      keyStats={keyStats}
                      total={total}
                      sel={null}
                      empty={state.empty || !viewDetail.keys}
                      viewReset={false}
                      onPick={() => {}}
                    />
                  ) : (
                    <div className="app-empty-line">
                      {viewDetail.keys > 0
                        ? '这个应用仅在升级后采集的新数据才会包含键位明细。'
                        : '该应用在当前时间范围内还没有按键记录。'}
                    </div>
                  )}
                </CollapsibleCard>

                <CollapsibleCard
                  title="操作习惯"
                  subtitle="该应用下的高频键对"
                  badge={viewDetail.pairs.length ? `${viewDetail.pairs.length} 组` : undefined}
                  storageKey="hp.apps.patterns"
                  defaultOpen={false}
                  className="app-habits-card"
                >
                  <AppHabits detail={viewDetail} />
                </CollapsibleCard>

                <CollapsibleCard
                  title="鼠标屏幕热力图"
                  subtitle="窗口内相对位置"
                  storageKey="hp.apps.mousegrid"
                  defaultOpen={false}
                  className="app-mousegrid-card"
                  headerRight={(
                    <Segmented<Layer>
                      label="鼠标图层"
                      value={mouseLayer}
                      onChange={(v) => {
                        setMouseLayer(v);
                        setMouseCell(null);
                      }}
                      options={[
                        { value: 'clicks', label: '点击' },
                        { value: 'move', label: '移动' }
                      ]}
                    />
                  )}
                >
                  <div className="app-mouse-body">
                    <div className="app-mouse-grid">
                      <ScreenGrid
                        cells={mouseLayer === 'clicks' ? viewDetail.clickGrid : viewDetail.moveGrid}
                        factor={1}
                        layer={mouseLayer}
                        empty={state.empty}
                        cell={mouseCell}
                        onHover={setMouseCell}
                        onSelect={setMouseCell}
                      />
                    </div>
                    <div className="app-mouse-side">
                      <div className="app-kicker">按键分布</div>
                      <MiniBars values={viewDetail.buttons} labels={BUTTON_LABELS} />
                      <div className="app-mouse-cell mono">
                        {mouseCell
                          ? `格 (${mouseCell.x}, ${mouseCell.y}) · ${mouseCell.v.toLocaleString('en-US')} 次`
                          : '悬停或点击格子查看明细'}
                      </div>
                    </div>
                  </div>
                </CollapsibleCard>
              </div>
            </>
          ) : (
            <div className="app-card apps-detail-empty">
              {liveApps.length ? '在左侧选择一个应用查看实时热力与统计' : '还没有可展示的应用数据'}
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
