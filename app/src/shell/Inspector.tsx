import { useEffect, useMemo, useState, type ReactNode } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useApp } from '../app/store';
import { HP, LEVELS } from '../mock/mock';
import { displayKey, keyPos } from '../keyboard/layout';
import { getDetailPage, getSettings, getSummary, isTauri, loadKeyboard, loadMouse, loadStats } from '../ipc/client';
import { clearPageDataCache, usePageData } from '../state/usePageData';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { liveStore } from '../state/liveStore';
import type { CaptureStats, KeyStat } from '../ipc/types';

function nf(n: number) { return n.toLocaleString('en-US'); }
function pf(v: number) { return (v * 100).toFixed(1) + '%'; }
function clk(m: number) { return HP.fmt.min(m); }

function Kv({ label, value, hint }: { label: string; value: string; hint?: string }) {
  return (
    <div className="row">
      <span>{label}</span>
      <b className="mono">{value}{hint ? <em>{hint}</em> : null}</b>
    </div>
  );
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

function zoneOf(x: number, y: number): string {
  const nx = (x + 0.5) / 32, ny = (y + 0.5) / 18;
  if (Math.abs(nx - 0.52) < 0.13 && Math.abs(ny - 0.62) < 0.15) return '准星区';
  if (nx > 0.75 && ny < 0.26) return '小地图';
  if (nx < 0.17 && ny < 0.19) return '菜单';
  return '其他区';
}

export function Inspector() {
  const { state, dispatch } = useApp();
  const { data: kb } = usePageData(`keyboard:${state.ranges.keyboard}`, () => loadKeyboard(state.ranges.keyboard));
  const { data: mouse } = usePageData(`mouse:${state.ranges.mouse}`, () => loadMouse(state.ranges.mouse));
  const { data: stats } = usePageData(`stats:${state.ranges.stats}`, () => loadStats(state.ranges.stats));
  const { data: detail } = usePageData(`inspector-detail:${state.ranges.stats}:0`, () => getDetailPage(state.ranges.stats, 0));
  const { data: today } = usePageData('summary:today', () => getSummary('today'));
  const { data: statsSummary } = usePageData("summary:" + state.ranges.stats, () => getSummary(state.ranges.stats));
  const { data: settings } = usePageData('settings', getSettings);
  const kbOverlay = useLiveOverlay(kb);
  const statsOverlay = useLiveOverlay(statsSummary);
  const mergedKeyStats = useMemo(() => {
    const base = kb?.keyStats ?? [];
    if (!kbOverlay.keysTotal) return base;
    return base
      .map(s => ({ ...s, count: s.count + (kbOverlay.keyCount.get(s.keyId) || 0) }))
      .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
  }, [kb, kbOverlay]);

  const [capture, setCapture] = useState<CaptureStats | null>(null);
  const [liveFps, setLiveFps] = useState<number | null>(null);

  // 每秒统计实时帧数：用于区分“UI 卡住”与“主程序不再发帧”。
  useEffect(() => {
    if (!isTauri) return;
    let prev = liveStore.getStats().received;
    const timer = window.setInterval(() => {
      const now = liveStore.getStats().received;
      setLiveFps(now - prev);
      prev = now;
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);

  // Tauri 下每秒拉一次采集层状态；浏览器 mock 不请求
  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    const poll = () => {
      invoke<CaptureStats>('get_capture_stats')
        .then((stats) => { if (alive) setCapture(stats); })
        .catch(() => {});
    };
    poll();
    const timer = window.setInterval(poll, 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, []);

  const resetSession = () => {
    invoke('reset_session')
      .then(() => {
        clearPageDataCache();
        dispatch({ type: 'toast', message: '本次会话已重置。' });
      })
      .catch(() => {});
  };

  const showKey = state.route === 'keyboard' && state.sel && !state.empty && !state.viewReset;
  const sub = showKey ? '键位 · ' + state.sel : (state.route === 'keyboard' ? '键位' : state.route === 'mouse' ? '点击分布' : state.route === 'stats' ? '图表摘要' : '采集与存储');

  let body: ReactNode = null;

  if (state.route === 'keyboard') {
    if (state.empty || state.viewReset) {
      body = (
        <div className="insp-empty">
          <b>没有可展示的键位证据。</b><br />当前视图已被清空，历史数据未受影响。{isTauri ? '点「开始记录」继续采集。' : '刷新页面或点「恢复演示数据」可回到示例。'}
        </div>
      );
    } else {
      const label = state.hover || state.sel;
      const map = new Map<string, KeyStat>();
      mergedKeyStats.forEach(s => map.set(s.label, s));
      const maxCount = mergedKeyStats[0]?.count ?? 0;
      const kRange = state.ranges.keyboard;
      const kName = kRange === 'session' ? '本次' : kRange === '24h' ? '24H' : kRange === 'week' ? '7 天' : '今日';
      const total = (kb?.total ?? 0) + kbOverlay.keysTotal;
      if (!label) {
        body = (
          <>
            <div className="insp-empty">
              <b>选一个键，查看它的全部证据。</b><br />悬停预览，点击固定，ESC 关闭。键盘上显示的是{kName}累计次数映射的 6 级热力。
            </div>
            <div className="insp-sec">
              <div className="sec-head">{kName}总览</div>
              <div className="rows">
                <Kv label="按键次数" value={nf((kb?.summary.keys ?? 0) + kbOverlay.keysTotal)} />
                <Kv label="点击次数" value={nf((kb?.summary.clicks ?? 0) + kbOverlay.clicksTotal)} />
                <Kv label="动作合计" value={nf((kb?.summary.actions ?? 0) + kbOverlay.keysTotal + kbOverlay.clicksTotal)} />
                <Kv label="键位数量" value="104" />
              </div>
            </div>
          </>
        );
      } else {
        const stat = map.get(label);
        const cnt = stat?.count ?? 0;
        const ratio = total ? cnt / total : 0;
        const lv = levelOf(cnt, maxCount);
        const L = LEVELS[lv];
        const pos = keyPos(label);
        const times = stat ? [clk(stat.firstTs), clk(stat.lastTs)] : ['00:00', '00:00'];
        const rank = (mergedKeyStats.findIndex(s => s.label === label) ?? -1) + 1;
        const name = displayKey(label);
        const rangeKey = state.ranges.keyboard;
        const rt = rangeKey === 'session' ? '本次（启动/重置以来）' : rangeKey === '24h' ? '24H' : rangeKey === 'week' ? '7 天' : '今日';
        const rankText = rangeKey === 'today' ? '按次数第 ' + rank + ' 位' : rt + ' 读数';
        body = (
          <>
            <div className="hero">
              <span className="hero-key mono">{name}</span>
              <div className="hero-meta">
                <span className="hero-name">{label} 键</span>
                <span className="hero-rank">{rankText}</span>
              </div>
            </div>
            <div className="hero-meter"><i style={{ width: (ratio * 100).toFixed(1) + '%' }} /></div>
            <div className="hero-note">
              <span className="swatch-line" style={{ background: L.c }} />热力 L{lv}，占全部按键 {pf(ratio)}
            </div>
            <div className="rows">
              <Kv label="次数" value={nf(cnt)} />
              <Kv label="占比" value={pf(ratio)} />
              <Kv label="平均按住" value={nf(stat?.holdAvgMs ?? 0) + ' ms'} hint={label === 'A' ? undefined : '全局'} />
              <Kv label="最长按住" value={nf(stat?.holdMaxMs ?? 0) + ' ms'} hint={label === 'A' ? undefined : 'A 键'} />
              <Kv label="首次出现" value={times[0]} />
              <Kv label="最近出现" value={times[1]} />
              <Kv label="物理位置" value={'第 ' + pos.row + ' 行 / 第 ' + pos.col + ' 列'} />
            </div>
            <p className="insp-p">长按只计 1 次，松开再按才 +1。修饰键左右分开计数，和输入内容无关。</p>
            <div className="insp-rule">ESC 关闭详情。</div>
          </>
        );
      }
    }
  } else if (state.route === 'mouse') {
    const f = state.empty ? 0 : (state.layer === 'clicks' ? (mouse?.factor ?? 1) : 1);
    const src = state.layer === 'clicks' ? (mouse?.grid ?? []) : (mouse?.moveGrid ?? []);
    const c = mouse?.extra.clicks ?? { left: 0, right: 0, middle: 0, side1: 0, side2: 0, total: 0 };
    const layerTotal = src.reduce((a, g) => a + g.v, 0);
    const cell = state.cell || { x: 16, y: 10, v: mouse?.gridMax ?? 0 };
    let cellRaw = 0;
    src.forEach(g => { if (g.x === cell.x && g.y === cell.y) cellRaw = g.v; });
    const zone = zoneOf(cell.x, cell.y);
    const cellVal = Math.round(cellRaw * f);
    const parts: Array<[string, number, string]> = [
      ['左键', c.left, '#4c8dff'], ['右键', c.right, '#2f5f96'],
      ['中键', c.middle, '#6f8aa6'], ['侧键', c.side1 + c.side2, '#3a4654']
    ];
    body = (
      <>
        <div className="insp-sec">
          <div className="sec-head">点击构成</div>
          <div className="stackbar">
            {parts.map(p => <i key={p[0]} style={{ width: (p[1] / c.total * 100).toFixed(2) + '%', background: p[2] }} />)}
          </div>
          <div className="rows">
            {parts.map(p => (
              <div className="row" key={p[0]}>
                <span><span className="swatch-line" style={{ background: p[2] }} />{p[0]}</span>
                <b className="mono">{nf(Math.round(p[1] * f))}<em>{pf(p[1] / c.total)}</em></b>
              </div>
            ))}
          </div>
        </div>
        <div className="insp-sec">
          <div className="sec-head">选中格（{state.layer === 'clicks' ? '点击' : '移动'}图层）</div>
          <div className="zone-hero mono">({cell.x}, {cell.y}) <span className="zone-num">{nf(cellVal)}</span></div>
          <div className="rows">
            <Kv label="区域" value={zone} />
            <Kv label={state.layer === 'clicks' ? '占全部点击' : '占移动点数'} value={pf(layerTotal ? cellRaw / layerTotal : 0)} />
            <Kv label="滚轮" value={'↑' + nf(Math.round((mouse?.extra.wheel[0] ?? 0) * f)) + ' / ↓' + nf(Math.round((mouse?.extra.wheel[1] ?? 0) * f))} />
            <Kv label="移动距离" value={'≈ ' + ((mouse?.extra.moveKm ?? 0) * f).toFixed(1) + ' km'} />
          </div>
        </div>
        <p className="insp-p">
          {state.empty
            ? '示例数据已清空。'
            : state.layer === 'clicks'
              ? '范围换算：本次取启动/重置以来，7 天按点击总量等比折算。'
              : '移动图层：每 50ms 采样一次光标位置，反映移动落点分布。'}
        </p>
      </>
    );
  } else if (state.route === 'stats') {
    const r = state.ranges.stats;
    const view = r === 'today' ? '今日 · 分钟桶' : r === '24h' ? '近 24 小时 · 分钟桶' : r === 'week' ? '7 天 · 小时桶' : '30 天 · 天桶';
    const viewRows = detail?.total ?? 0;
    const rangePrefix = r === "today" ? "今日" : r === "24h" ? "24H" : r === "week" ? "7 天" : "30 天";
    const covered = stats?.line.values.length ?? 0;
    body = (
      <>
        <div className="insp-sec">
          <div className="sec-head">图表摘要</div>
          <p className="insp-p" style={{ padding: 0 }}>{state.empty ? '该时段无记录。' : (stats?.line.note ?? '')}</p>
        </div>
        <div className="insp-sec">
          <div className="sec-head">关键读数</div>
          <div className="rows">
            <Kv label={rangePrefix + "总动作"} value={nf((statsSummary?.actions ?? 0) + statsOverlay.keysTotal + statsOverlay.clicksTotal)} />
            <Kv label={rangePrefix + "按键"} value={nf((statsSummary?.keys ?? 0) + statsOverlay.keysTotal)} />
            <Kv label={rangePrefix + "点击"} value={nf((statsSummary?.clicks ?? 0) + statsOverlay.clicksTotal)} />
            <Kv label="峰值" value={(stats?.line.peak.val ?? 0).toLocaleString('en-US') + ' ' + (stats?.line.unit === '次/分' ? 'APM' : stats?.line.unit ?? '')} />
            <Kv label="峰值时刻" value={stats?.line.peakText.split('，').slice(1).join('，') || '—'} />
          </div>
        </div>
        <div className="insp-sec">
          <div className="sec-head">当前视图</div>
          <div className="rows">
            <Kv label="范围" value={view} />
            <Kv label="数据行" value={nf(viewRows) + ' 行'} hint={'覆盖 ' + nf(covered) + ' 个时间点'} />
            <Kv label="粒度" value={r === 'today' || r === '24h' ? '1 分钟' : r === 'week' ? '1 小时' : '1 天'} />
          </div>
          <div style={{ paddingTop: 10 }}>
            <button
              className="tbtn"
              id="inspExport"
              type="button"
              disabled
              title="M4 再实现真实导出"
            >导出当前范围 CSV <span className="m4badge">M4</span></button>
          </div>
        </div>
      </>
    );
  } else {
    body = (
      <>
        <div className="insp-sec">
          <div className="sec-head">采集内核</div>
          <div className="rows">
            <Kv label="HandPulse Core" value={(capture?.paused ?? state.paused) ? '已暂停' : '运行中'} />
            <Kv label="采样间隔" value="100 ms" />
            <Kv label="写入粒度" value={(settings?.bucketSeconds ?? state.granularity) + ' 秒'} />
            <Kv label="开机自启" value="M4" />
          </div>
        </div>
        <div className="insp-sec">
          <div className="sec-head">采集实时</div>
          <div className="rows">
            {!isTauri ? (
              <Kv label="数据源" value="浏览器 mock" />
            ) : capture ? (
              <>
                <Kv label="运行状态" value={capture.error ? '不可用' : capture.paused ? '已暂停' : '运行中'} />
                <Kv label="事件" value={nf(capture.events)} />
                <Kv label="实时帧/秒" value={liveFps === null ? '—' : String(liveFps)} />
                <Kv label="最后事件" value={
                  capture.lastEventMs
                    ? (Date.now() - capture.lastEventMs < 1000
                      ? '刚刚'
                      : Math.round((Date.now() - capture.lastEventMs) / 1000) + ' 秒前')
                    : '暂无'
                } />
                <Kv label="前台权限" value={capture.uipiSuspected ? '更高（可能被 UIPI 拦截）' : '正常'} />
                <Kv label="采集权限" value={capture.appElevated ? '管理员' : '普通用户'} />
                <Kv label="丢弃" value={nf(capture.dropped)} />
                <Kv label="延迟 P95 / P99" value={capture.latencyP95Ms + ' / ' + capture.latencyP99Ms + ' ms'} />
                <Kv label="未映射" value={nf(capture.unmapped)} />
                <Kv label="绝对坐标跳过" value={nf(capture.absoluteSkipped)} />
              </>
            ) : (
              <Kv label="采集状态" value="连接中…" />
            )}
          </div>
          {isTauri && capture ? (
            <p className="insp-p" style={{ padding: '8px 0 0', opacity: 0.72 }}>
              聚合器设计为 10Hz（100ms/帧；有输入时 20ms/帧，最高约 50Hz），9–10 属正常。
            </p>
          ) : null}
          {capture?.error ? <p className="insp-p" style={{ padding: '8px 0 0' }}>{capture.error}</p> : null}
          {capture?.storageError ? <p className="insp-p" style={{ padding: '8px 0 0' }}>{capture.storageError}</p> : null}
          {isTauri && capture && (capture.error || !capture.running) ? (
            <div style={{ paddingTop: 8 }}>
              <p className="insp-p" style={{ padding: '0 0 6px' }}>
                {capture.error
                  ? `采集组件未连接：${capture.error}`
                  : '采集组件未连接或正在启动。点「启动采集组件」会按当前采集模式启动；完整采集可能需要一次 UAC，普通采集不会弹出 UAC。'}
                {capture.appElevated ? ' 采集组件当前以管理员身份运行，修复入口仍可用。' : ''}
              </p>
              <button
                className="tbtn"
                type="button"
                onClick={() => {
                  void invoke('ensure_capture')
                    .then(() => dispatch({ type: 'toast', message: '已请求启动采集组件（如弹出 UAC 请允许）' }))
                    .catch((err) => dispatch({ type: 'toast', message: '启动采集组件失败：' + String(err) }));
                }}
              >启动采集组件</button>
            </div>
          ) : null}
          {capture?.uipiSuspected ? (
            <p className="insp-p" style={{ padding: '8px 0 0' }}>
              前台应用以管理员权限运行，Windows UIPI 会阻止采集组件接收它的输入。
            </p>
          ) : null}
          {isTauri ? (
            <div style={{ paddingTop: 10 }}>
              <button className="tbtn" type="button" onClick={resetSession}>重置本次会话</button>
            </div>
          ) : null}
        </div>
        <div className="insp-sec">
          <div className="sec-head">存储</div>
          <div className="rows">
            <Kv label="数据库" value={settings?.dbPath ? settings.dbPath.split(/[\\/]/).pop() ?? 'data.db' : 'data.db'} />
            <Kv label="保留" value={(settings?.retentionDays ?? state.retention) + ' 天'} />
            <Kv label="Schema 版本" value={'v' + (settings?.schemaVersion ?? 1)} />
            <Kv label="数据版本" value={nf(settings?.dataVersion ?? 0)} />
            <Kv label="今日动作" value={nf(today?.actions ?? 0)} />
          </div>
        </div>
        <p className="insp-p">关闭总开关会立即停止写入；清空需要输入 DELETE，删除后不可恢复。</p>
      </>
    );
  }

  return (
    <aside className="insp" id="insp" aria-label="检查器">
      <div className="insp-head">
        <span className="insp-title">检查器</span>
        <span className="insp-sub" id="inspSub">{sub}</span>
        <button
          className="insp-x"
          id="inspX"
          type="button"
          aria-label="关闭详情"
          hidden={!showKey}
          onClick={() => dispatch({ type: 'select', label: null })}
        >×</button>
      </div>
      <div className="insp-body" id="inspBody">{body}</div>
    </aside>
  );
}




