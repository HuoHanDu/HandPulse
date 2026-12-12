import { useEffect, useState } from 'react';
import { RANGE_OPTS, TITLES, useApp } from '../app/store';
import { getSummary, isTauri } from '../ipc/client';
import type { Summary } from '../ipc/types';
import { useLiveOverlay } from '../state/useLiveOverlay';
import { useCaptureStatus } from '../state/useCaptureStatus';
import { localDateKey, useMonotonic } from '../state/useMonotonic';
import { Segmented } from '../ui/Segmented';
import { ShareCardModal } from '../share/ShareCardModal';
import type { ShareRange } from '../share/loadShareCard';

export function Transport() {
  const { state, dispatch } = useApp();
  const topRange = state.route === 'keyboard' || state.route === 'mouse' || state.route === 'trajectory' || state.route === 'stats' || state.route === 'apps'
    ? state.ranges[state.route]
    : 'today';
  const [summary, setSummary] = useState<Summary | null>(null);
  const [now, setNow] = useState(() => new Date());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(new Date()), 30000);
    return () => window.clearInterval(timer);
  }, []);
  useEffect(() => {
    let alive = true;
    getSummary(topRange)
      .then(v => { if (alive) setSummary(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, [topRange, state.dataVersion, state.sessionVersion]);
  const actionLabel = topRange === 'session' ? '本次动作' : topRange === '24h' ? '24H 动作' : topRange === 'week' ? '7 天动作' : topRange === 'month' ? '30 天动作' : '今日动作';
  const overlay = useLiveOverlay(summary);
  const {
    disconnected,
    connected,
    modeStatus,
    starting,
    busy: captureBusy,
    ensure
  } = useCaptureStatus();
  const effectiveMode = modeStatus?.effectiveMode ?? null;
  // modeStatus 未加载时退回 stats 的连接判断；加载后以 helperConnected 为准。
  const helperConnected = modeStatus ? modeStatus.helperConnected : connected;
  const modeError = modeStatus?.error ?? null;
  // 「采集异常」= helper 未连接且有错误；「正在启动」只在未连接时优先。
  const captureFault = !helperConnected && Boolean(modeError);
  // 文案优先级：已暂停 > 正在启动 > 采集异常 > 采集未连接 > 完整采集 > 普通采集
  const statusText = state.paused
    ? '已暂停'
    : !isTauri
      ? '运行中'
      : starting && !helperConnected
        ? '正在启动'
        : captureFault
          ? '采集异常'
          : !helperConnected
            ? '采集未连接'
            : effectiveMode === 'full'
              ? '完整采集'
              : effectiveMode === 'standard'
                ? '普通采集'
                : '运行中';
  const dotState = state.paused
    ? ' is-paused'
    : !isTauri
      ? ''
      : starting && !helperConnected
        ? ' is-starting'
        : (!helperConnected || disconnected)
          ? ' is-error'
          : effectiveMode === 'standard'
            ? ' is-standard'
            : '';
  const statusTitle = state.paused
    ? '恢复记录'
    : !isTauri
      ? '暂停记录'
      : !helperConnected || disconnected
        ? (captureFault ? '采集异常，点击尝试修复' : '采集组件未连接，点击启动')
        : '暂停记录';
  const onStatusClick = () => {
    if (state.paused) {
      dispatch({ type: 'togglePause' });
      return;
    }
    if (isTauri && (!helperConnected || disconnected)) {
      void ensure()
        .then(() => dispatch({ type: 'toast', message: '已请求启动采集组件；如弹出 UAC 请点“是”。' }))
        .catch((err) => dispatch({ type: 'toast', message: '启动采集组件失败：' + String(err) }));
      return;
    }
    dispatch({ type: 'togglePause' });
  };
  const dateKey = localDateKey(now);
  const monotonicKey = `${topRange}|${state.empty}|${dateKey}|${state.sessionVersion}`;
  const skipMonotonic = topRange === '24h';
  const totalActions = useMonotonic(
    (summary?.actions ?? 0) + overlay.keysTotal + overlay.clicksTotal,
    monotonicKey,
    skipMonotonic
  );
  const totalKeys = useMonotonic((summary?.keys ?? 0) + overlay.keysTotal, monotonicKey, skipMonotonic);
  const totalClicks = useMonotonic((summary?.clicks ?? 0) + overlay.clicksTotal, monotonicKey, skipMonotonic);
  const [shareOpen, setShareOpen] = useState(false);
  const number = (v: number | undefined) => (state.empty ? '0' : (v ?? 0).toLocaleString('en-US'));
  const week = ['周日', '周一', '周二', '周三', '周四', '周五', '周六'][now.getDay()];
  const dateText = `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, '0')}-${String(now.getDate()).padStart(2, '0')} ${week}`;
  const timeText = `${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}`;
  const shareRange: ShareRange = 'week';

  return (
    <>
      <header className="transport">
        <h1 className="tp-title" id="tpTitle">{TITLES[state.route]}</h1>
        <button
          className="status"
          id="statusBtn"
          type="button"
          aria-pressed={state.paused}
          title={statusTitle}
          disabled={captureBusy}
          onClick={onStatusClick}
        >
          <span className={'live-dot' + dotState} id="statusDot" />
          <span id="statusText">{statusText}</span>
        </button>
        <span className="tp-date mono">{dateText}</span>
        {state.route === 'settings' || state.route === 'data' || state.route === 'gamepad' ? (
          <div className="seg" id="rangeSeg" role="group" aria-label="时间范围">
            <span className="tp-static">
              {state.route === 'settings' ? '全部时间' : state.route === 'data' ? '自定义范围' : '实时检测'}
            </span>
          </div>
        ) : (
          <Segmented
            id="rangeSeg"
            label="时间范围"
            options={RANGE_OPTS[state.route].map(([value, label]) => ({ value, label }))}
            value={state.ranges[state.route]}
            onChange={(range) => dispatch({ type: 'setRange', route: state.route, range })}
          />
        )}
        <div className="tp-spacer" />
        <div className="tp-readout"><span>{actionLabel}</span><b className="mono" id="roActions">{number(totalActions)}</b></div>
        <div className="tp-readout"><span>按键</span><b className="mono" id="roKeys">{number(totalKeys)}</b></div>
        <div className="tp-readout"><span>点击</span><b className="mono" id="roClicks">{number(totalClicks)}</b></div>
        <span className="tp-time mono">{timeText}</span>
        <button
          className="icon-btn"
          id="shareBtn"
          type="button"
          aria-label="分享卡"
          title="分享卡"
          onClick={() => setShareOpen(true)}
        >
          <svg viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round">
            <path d="M6 3H3v10h10v-3" />
            <path d="M9 2h5v5M14 2 7 9" />
          </svg>
        </button>
        <button
          className="icon-btn"
          id="pauseBtn"
          type="button"
          aria-label={state.paused ? '恢复记录' : '暂停记录'}
          aria-pressed={state.paused}
          title={state.paused ? '恢复记录' : '暂停记录'}
          onClick={() => dispatch({ type: 'togglePause' })}
        >
          {state.paused ? (
            <svg viewBox="0 0 16 16" fill="currentColor"><path d="M4 2.5l9 5.5-9 5.5z" /></svg>
          ) : (
            <svg viewBox="0 0 16 16" fill="currentColor"><rect x="3" y="2" width="3.6" height="12" rx="1" /><rect x="9.4" y="2" width="3.6" height="12" rx="1" /></svg>
          )}
        </button>
      </header>
      <ShareCardModal open={shareOpen} onClose={() => setShareOpen(false)} defaultRange={shareRange} />
    </>
  );
}





