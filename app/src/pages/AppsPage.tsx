import { useEffect, useMemo, useState } from 'react';
import { useApp, type Cell, type Layer } from '../app/store';
import { useReducedMotion } from '../app/useReducedMotion';
import { useForegroundEnabled, writeForegroundEnabled } from '../app/foregroundSetting';
import {
  getAppGameProfile,
  listGameProfiles,
  loadAppDetail,
  loadAppStats,
  refreshAppGameProfile,
  saveManualKeybinds,
  selectGameProfileInstance
} from '../ipc/client';
import type {
  ActionBinding,
  AppDetail,
  AppGameProfileView,
  AppStat,
  GameListItem,
  MouseExtra
} from '../ipc/types';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { KeyboardCanvas } from '../keyboard/KeyboardCanvas';
import { Top10List } from '../keyboard/Top10List';
import { displayKey } from '../keyboard/layout';
import { MouseSvg } from '../mouse/MouseSvg';
import { ScreenGrid } from '../mouse/ScreenGrid';
import { CollapsibleCard } from '../ui/CollapsibleCard';
import { Segmented } from '../ui/Segmented';
import { buildAppMouseExtra, isLockedMouseView, mergeDetail, moveKmFromPx } from './appMetrics';
import { GameProfileBar, GameSemanticDiagnostics } from '../games/GameProfilePanel';
import { ManualKeybindModal } from '../games/ManualKeybindModal';
import { buildActionHints } from '../games/gameSemantics';

const GAP_LABELS = ['0–40', '40–80', '80–120', '120–200', '200–350', '350–500', '500+'];
const BUTTON_LABELS = ['左键', '右键', '中键', '侧键1', '侧键2'];
const EMPTY_BINDINGS: ActionBinding[] = [];

function duration(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = seconds % 60;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

function formatDistance(px: number): string {
  const km = moveKmFromPx(px);
  if (km <= 0) return '0 m';
  if (km >= 1) return `${km.toFixed(2)} km`;
  const m = km * 1000;
  if (m >= 1) return `${Math.round(m)} m`;
  return `${Math.round(px)} px`;
}

function genreLabel(genre: string): string {
  switch (genre) {
    case 'fps': return 'FPS';
    case 'moba': return 'MOBA';
    case 'sandbox': return '沙盒';
    case 'casual': return '休闲';
    default: return '其他';
  }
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
  const pairs = detail.pairs.slice(0, 6);
  const topDirected = detail.directedPairs[0];
  const topAlternating = detail.pairs[0];
  const top = topDirected ?? topAlternating;
  const hasDirection = Boolean(topDirected);
  const topRate = top && top.count > 0 ? Math.round((top.fastCount / top.count) * 100) : 0;
  return (
    <div className="app-habits">
      <div className="app-habit-col">
        <div className="app-kicker">{hasDirection ? 'Top 有向连键' : '高频交替组合'}</div>
        {top ? (
          <>
            <div className="app-habit-big mono">
              {displayKey(top.a)} <span>{hasDirection ? '→' : '↔'}</span> {displayKey(top.b)}
            </div>
            <div className="app-habit-hint">
              {top.count.toLocaleString('en-US')} 次 · 120ms 内 {top.fastCount.toLocaleString('en-US')} 次 · 快速占比 {topRate}%
            </div>
            <div className="app-meter"><i style={{ width: `${topRate}%` }} /></div>
            <div className="app-habit-hint">
              {hasDirection ? '方向按实际按下顺序统计' : '历史数据未保存方向，当前显示无向组合'}
            </div>
          </>
        ) : (
          <div className="app-empty-line">该应用暂无连键记录</div>
        )}
      </div>

      <div className="app-habit-col app-habit-pairs">
        <div className="app-kicker">高频交替组合</div>
        {pairs.length ? pairs.map(p => (
          <div className="app-habit-row" key={`${p.a}:${p.b}`}>
            <span title={`${p.a} ↔ ${p.b}`}>{displayKey(p.a)} ↔ {displayKey(p.b)}</span>
            <i><b style={{ width: `${Math.max(4, Math.round((p.count / Math.max(1, pairs[0].count)) * 100))}%` }} /></i>
            <em className="mono">{p.count.toLocaleString('en-US')}</em>
          </div>
        )) : <div className="app-empty-line">暂无交替组合数据</div>}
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
  const [games, setGames] = useState<GameListItem[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [detail, setDetail] = useState<AppDetail | null>(null);
  const [followCurrent, setFollowCurrent] = useState(true);
  const [mouseLayer, setMouseLayer] = useState<Layer>('clicks');
  const [mouseCell, setMouseCell] = useState<Cell | null>(null);
  const [gameProfile, setGameProfile] = useState<AppGameProfileView | null>(null);
  const [profileBusy, setProfileBusy] = useState(false);
  const [profileError, setProfileError] = useState<string | null>(null);
  const [keyMode, setKeyMode] = useState<'physical' | 'actions'>('physical');
  const [manualOpen, setManualOpen] = useState(false);
  const [manualBusy, setManualBusy] = useState(false);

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
        cur.wheelUp += d.wheelUp;
        cur.wheelDown += d.wheelDown;
        cur.peakSpeed = Math.max(cur.peakSpeed, d.peakSpeed);
        cur.movePx += d.px;
      } else if (d.ms > 0 || d.keys > 0 || d.clicks > 0 || d.wheel > 0 || d.px > 0) {
        map.set(name, {
          name,
          exePath: null,
          seconds: Math.floor(d.ms / 1000),
          keys: d.keys,
          clicks: d.clicks,
          wheel: d.wheel,
          wheelUp: d.wheelUp,
          wheelDown: d.wheelDown,
          peakSpeed: d.peakSpeed,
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
  const mouseLocked = useMemo(
    () => (viewDetail ? isLockedMouseView(viewDetail) : false),
    [viewDetail]
  );
  const padTotal = useMemo(
    () => (viewDetail ? viewDetail.padButtons.reduce((sum, [, count]) => sum + count, 0) : 0),
    [viewDetail]
  );
  const mouseCellButtons = useMemo<number[] | null>(() => {
    if (!viewDetail || !mouseCell) return null;
    return viewDetail.clickButtonGrid.find(c => c.x === mouseCell.x && c.y === mouseCell.y)?.counts
      ?? [0, 0, 0, 0, 0];
  }, [viewDetail, mouseCell]);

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
      setGames([]);
      setSelected(null);
      setDetail(null);
      return;
    }
    let alive = true;
    loadAppStats(range)
      .then(list => {
        if (!alive) return;
        setApps(list);
        setSelected(prev => {
          if (prev && (list.some(a => a.name === prev) || games.some(g => g.appKey === prev))) return prev;
          return list[0]?.name ?? null;
        });
      })
      .catch(() => {});
    return () => { alive = false; };
  }, [active, enabled, range, state.dataVersion, state.empty, state.sessionVersion, games]);

  // 独立游戏列表：已保存配置或安装配置能匹配到已发现应用的游戏。
  useEffect(() => {
    if (!active || !enabled || state.empty) {
      setGames([]);
      return;
    }
    let alive = true;
    listGameProfiles()
      .then(list => { if (alive) setGames(list); })
      .catch(() => {});
    return () => { alive = false; };
  }, [active, enabled, state.empty, state.dataVersion]);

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

  // 游戏键位配置：选中应用时读取当前快照与候选实例；未知应用由后端兜底为预设模板。
  useEffect(() => {
    if (!active || !enabled || !selected || state.empty) {
      setGameProfile(null);
      setProfileError(null);
      setManualOpen(false);
      return;
    }
    let alive = true;
    setProfileBusy(true);
    getAppGameProfile(selected)
      .then(view => {
        if (!alive) return;
        setGameProfile(view);
        setProfileError(null);
        if (!view.profile || view.profile.bindings.length === 0) setKeyMode('physical');
      })
      .catch(err => {
        if (!alive) return;
        setGameProfile(null);
        setProfileError(err instanceof Error ? err.message : String(err));
      })
      .finally(() => { if (alive) setProfileBusy(false); });
    return () => { alive = false; };
  }, [active, enabled, selected, state.empty, state.dataVersion]);

  const reloadGameProfile = () => {
    if (!selected || profileBusy) return;
    setProfileBusy(true);
    refreshAppGameProfile(selected)
      .then(view => {
        setGameProfile(view);
        setProfileError(null);
      })
      .catch(err => setProfileError(err instanceof Error ? err.message : String(err)))
      .finally(() => setProfileBusy(false));
  };

  const changeGameInstance = (label: string) => {
    if (!selected || profileBusy) return;
    setProfileBusy(true);
    selectGameProfileInstance(selected, label)
      .then(view => {
        setGameProfile(view);
        setProfileError(null);
      })
      .catch(err => setProfileError(err instanceof Error ? err.message : String(err)))
      .finally(() => setProfileBusy(false));
  };

  const saveManualBinds = (
    displayName: string,
    genre: string,
    bindings: ActionBinding[]
  ) => {
    if (!selected || manualBusy) return;
    setManualBusy(true);
    saveManualKeybinds(selected, displayName, genre, bindings)
      .then(snapshot => {
        setGameProfile(prev => ({
          appKey: selected,
          profile: snapshot,
          candidates: prev?.candidates ?? []
        }));
        setManualOpen(false);
        setProfileError(null);
      })
      .catch(err => setProfileError(err instanceof Error ? err.message : String(err)))
      .finally(() => setManualBusy(false));
  };

  const keyStats = viewDetail?.keyStats ?? [];
  const counts = useMemo(() => {
    const m = new Map<string, number>();
    for (const k of keyStats) m.set(k.label, k.count);
    return m;
  }, [keyStats]);
  const maxCount = keyStats[0]?.count ?? 0;
  const total = viewDetail?.keys ?? 0;
  const profile = gameProfile?.profile ?? null;
  const profileCandidates = gameProfile?.candidates ?? [];
  const actionHints = useMemo(
    () => buildActionHints(profile?.bindings ?? [], keyStats),
    [profile, keyStats]
  );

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

          {games.length > 0 && (
            <div className="apps-games-block">
              <div className="apps-nav-head">
                <span className="apps-nav-title">游戏</span>
                <span className="apps-nav-count mono">{games.length} 个</span>
              </div>
              <div className="apps-games-list">
                {games.map(g => (
                  <button
                    key={g.appKey}
                    type="button"
                    className={'apps-game-item' + (selected === g.appKey ? ' is-sel' : '')}
                    onClick={() => {
                      setFollowCurrent(false);
                      setDetail(null);
                      setSelected(g.appKey);
                      setMouseCell(null);
                    }}
                    title={`${g.displayName} · ${g.exeName}`}
                  >
                    <span className="apps-game-name">{g.displayName}</span>
                    <span className="apps-game-tags">
                      <span>{genreLabel(g.genre)}</span>
                      <span className={`game-source-dot is-${g.sourceType}`}>
                        {g.sourceType === 'auto_parsed' ? '自动' : g.sourceType === 'manual_override' ? '手动' : g.sourceType === 'unparsed' ? '未解析' : '预设'}
                      </span>
                    </span>
                  </button>
                ))}
              </div>
            </div>
          )}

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
                  <h2 className="app-header-name mono" title={viewDetail.exePath ?? viewDetail.name}>{viewDetail.name}</h2>
                  <div className="app-header-tags">
                    <span className="app-tag mono">前台 {duration(viewDetail.seconds)}</span>
                    {padTotal > 0 && (
                      <span className="app-tag mono">手柄 {padTotal.toLocaleString('en-US')} 次</span>
                    )}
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

              <GameProfileBar
                profile={profile}
                candidates={profileCandidates}
                busy={profileBusy}
                error={profileError}
                onRefresh={reloadGameProfile}
                onSelectInstance={changeGameInstance}
                onEdit={() => setManualOpen(true)}
              />

              <div className="apps-primary-row">
                <section className="app-card app-kb-card" aria-label="该应用键盘实时热力图">
                  <div className="app-card-head">
                    <span className="app-card-title">键盘实时热力图</span>
                    <div className="game-kb-mode">
                      <Segmented<'physical' | 'actions'>
                        label="键盘显示模式"
                        value={keyMode}
                        onChange={(mode) => {
                          if (mode === 'actions' && (!profile || profile.bindings.length === 0)) return;
                          setKeyMode(mode);
                        }}
                        options={[
                          { value: 'physical', label: '物理键帽' },
                          { value: 'actions', label: '游戏动作', disabled: !profile || profile.bindings.length === 0 }
                        ]}
                      />
                    </div>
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
                      actionMode={keyMode === 'actions' && !!profile && profile.bindings.length > 0}
                      actionHints={actionHints}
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
                        <span>滚轮上 / 下</span>
                        <b className="mono">
                          ↑{viewDetail.wheelUp.toLocaleString('en-US')} / ↓{viewDetail.wheelDown.toLocaleString('en-US')}
                        </b>
                      </div>
                      <div className="app-mouse-stat">
                        <span>移动距离</span>
                        <b className="mono">{formatDistance(viewDetail.movePx)}</b>
                      </div>
                      <div className="app-mouse-stat">
                        <span>峰值速度</span>
                        <b className="mono">{Math.round(viewDetail.peakSpeed).toLocaleString('en-US')} px/s</b>
                      </div>
                      <div className="app-mouse-stat">
                        <span>双侧键</span>
                        <b className="mono">
                          {((viewDetail.buttons[3] || 0) + (viewDetail.buttons[4] || 0)).toLocaleString('en-US')}
                        </b>
                      </div>
                      {mouseLocked && (
                        <div className="app-lock-inline" role="status">
                          检测到锁鼠视角应用，空间热力图已折叠
                        </div>
                      )}
                    </div>
                  </div>
                </section>
              </div>

              {profile && profile.bindings.length > 0 && (
                <GameSemanticDiagnostics profile={profile} keyStats={keyStats} totalKeys={total} />
              )}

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
                      showHolds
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
                  subtitle="该应用下的有向连键与高频交替组合"
                  badge={viewDetail.pairs.length ? `${viewDetail.pairs.length} 组` : undefined}
                  storageKey="hp.apps.patterns"
                  defaultOpen={false}
                  className="app-habits-card"
                >
                  <AppHabits detail={viewDetail} />
                </CollapsibleCard>

                <CollapsibleCard
                  title="鼠标屏幕热力图"
                  subtitle={mouseLocked ? '检测到锁鼠视角应用，空间热力图已折叠' : '窗口内相对位置'}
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
                    {mouseLocked ? (
                      <div className="app-lock-hint" role="status">
                        <b>检测到锁鼠视角应用，空间热力图已折叠</b>
                        <span>
                          优先关注按键构成与移动速度：峰值 {Math.round(viewDetail.peakSpeed).toLocaleString('en-US')} px/s · 移动 {formatDistance(viewDetail.movePx)}
                        </span>
                      </div>
                    ) : (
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
                    )}
                    <div className="app-mouse-side">
                      <div className="app-kicker">按键分布</div>
                      <MiniBars values={viewDetail.buttons} labels={BUTTON_LABELS} />
                      <div className="app-mouse-cell mono">
                        {mouseLocked
                          ? '已折叠空间热力图，继续显示按键分布'
                          : mouseCell
                          ? `格 (${mouseCell.x}, ${mouseCell.y}) · ${mouseCell.v.toLocaleString('en-US')} 次`
                          : '悬停或点击格子查看明细'}
                      </div>
                      {!mouseLocked && mouseCell && mouseCellButtons && (
                        <div className="app-cell-buttons" aria-label="该格鼠标键位分布">
                          <div className="app-kicker">该格鼠标键位</div>
                          {BUTTON_LABELS.map((label, i) => (
                            <div className="app-cell-button-row" key={label}>
                              <span>{label}</span>
                              <b className="mono">{(mouseCellButtons[i] ?? 0).toLocaleString('en-US')}</b>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  </div>
                </CollapsibleCard>
              </div>
            </>
          ) : (
            <div className="app-card apps-detail-empty">
              {liveApps.length || games.length ? '在左侧选择一个应用或游戏查看实时热力与统计' : '还没有可展示的应用数据'}
            </div>
          )}
        </div>
      </div>
      {manualOpen && selected && (
        <ManualKeybindModal
          initialDisplayName={profile?.displayName ?? selected}
          initialGenre={profile?.genre ?? 'other'}
          initialBindings={profile?.bindings ?? EMPTY_BINDINGS}
          busy={manualBusy}
          onCancel={() => { if (!manualBusy) setManualOpen(false); }}
          onSave={saveManualBinds}
        />
      )}
    </section>
  );
}
