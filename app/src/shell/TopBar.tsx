import { useEffect, useRef, useState, type MouseEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { RANGE_OPTS, TITLES, useApp, type Route } from '../app/store';
import { useForegroundEnabled, writeForegroundEnabled } from '../app/foregroundSetting';
import { getTraceEnabled, isTauri, setTraceEnabled } from '../ipc/client';
import type { CaptureMode } from '../ipc/types';
import { useCaptureStatus } from '../state/useCaptureStatus';
import { clearPageDataCache } from '../state/usePageData';
import { liveStore } from '../state/liveStore';
import { Segmented } from '../ui/Segmented';
import { Switch } from '../ui/Switch';
import { ShareCardModal } from '../share/ShareCardModal';
import type { ShareRange } from '../share/loadShareCard';

const win = isTauri ? getCurrentWindow() : null;

export function TopBar() {
  const { state, dispatch } = useApp();
  const [max, setMax] = useState(false);
  const [popoverOpen, setPopoverOpen] = useState(false);
  const [shareOpen, setShareOpen] = useState(false);
  const [modeBusy, setModeBusy] = useState(false);
  const [traceOn, setTraceOn] = useState(false);
  const [traceBusy, setTraceBusy] = useState(false);
  const popoverWrapRef = useRef<HTMLDivElement>(null);

  const foregroundEnabled = useForegroundEnabled();
  const captureStatus = useCaptureStatus();
  const { disconnected, connected, modeStatus, starting, busy: captureBusy, ensure, applyMode } = captureStatus;

  const toast = (message: string) => dispatch({ type: 'toast', message });

  useEffect(() => {
    if (!win) return;
    let alive = true;
    const sync = () => {
      win.isMaximized().then((v) => { if (alive) setMax(v); }).catch(() => {});
    };
    sync();
    const un = win.onResized(sync);
    return () => {
      alive = false;
      un.then((fn) => fn());
    };
  }, []);

  // 同步鼠标轨迹记录开关（首次及每次打开弹层时拉取最新状态）
  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getTraceEnabled()
      .then((v) => { if (alive) setTraceOn(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, [popoverOpen]);

  // 点击外部或按 Escape 关闭状态弹层
  useEffect(() => {
    if (!popoverOpen) return;
    const onPointerDown = (e: globalThis.MouseEvent) => {
      if (!popoverWrapRef.current?.contains(e.target as Node)) {
        setPopoverOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        setPopoverOpen(false);
      }
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown, true);
    };
  }, [popoverOpen]);

  const onDrag = (e: MouseEvent<HTMLElement>) => {
    if (!win || e.button !== 0) return;
    if ((e.target as HTMLElement).closest('button, a, input, [data-tauri-drag-region="false"], .topbar-popover')) return;
    e.preventDefault();
    if (e.detail === 2) void win.toggleMaximize();
    else void win.startDragging();
  };

  // 统一时间范围路由映射；gamepad / settings / stats(detail) 完全隐藏
  const activeRangeRoute: Route | null =
    state.route === 'gamepad' || state.route === 'settings' || state.route === 'data'
      ? null
      : state.route === 'stats'
        ? (state.statsTab === 'overview' ? 'stats' : null)
        : state.route === 'mouse'
          ? (state.mouseTab === 'trajectory' ? 'trajectory' : 'mouse')
          : state.route;

  const effectiveMode = modeStatus?.effectiveMode ?? null;
  const helperConnected = modeStatus ? modeStatus.helperConnected : connected;
  const isStarting = isTauri && starting && !helperConnected;
  const isDisconnected = isTauri && (!helperConnected || disconnected) && !isStarting;

  // 状态文案与指示点色值：已暂停 > 采集启动中 > 采集未连接 > 普通采集 > 完整采集
  const statusText = state.paused
    ? '已暂停'
    : isStarting
      ? '采集启动中'
      : isDisconnected
        ? '采集未连接'
        : effectiveMode === 'standard'
          ? '普通采集'
          : '完整采集';

  const dotClass = state.paused
    ? ' is-paused'
    : isStarting
      ? ' is-starting'
      : isDisconnected
        ? ' is-error'
        : effectiveMode === 'standard'
          ? ' is-standard'
          : '';

  const captureModeValue: CaptureMode = modeStatus?.effectiveMode ?? modeStatus?.captureMode ?? 'standard';
  const modeBadgeText = !isTauri
    ? '预览模式'
    : effectiveMode === 'full'
      ? '完整模式'
      : '普通模式';

  const onEnsureCapture = () => {
    void ensure()
      .then(() => toast('已请求启动采集组件；如弹出 UAC 请点“是”。'))
      .catch((err) => toast('启动采集组件失败：' + String(err)));
  };

  const onSwitchMode = (mode: CaptureMode) => {
    if (!isTauri || captureBusy || modeBusy) return;
    if (modeStatus?.captureMode === mode && modeStatus?.effectiveMode === mode) return;
    setModeBusy(true);
    void applyMode(mode)
      .then((status) => {
        if (mode === 'full' && status.captureMode !== 'full') {
          toast('已取消管理员授权，保持普通采集。');
        } else if (status.effectiveMode !== mode) {
          toast(mode === 'standard'
            ? '已保存为普通模式；管理员采集组件仍在运行，下次启动生效。'
            : '已保存为完整模式；如弹出 UAC 请点“是”。');
        } else {
          toast(mode === 'full'
            ? '已切换到完整模式。'
            : '已切换到普通模式：不会弹出 UAC。');
        }
      })
      .catch((err) => toast('切换采集模式失败：' + String(err)))
      .finally(() => setModeBusy(false));
  };

  const onToggleForeground = () => {
    const next = !foregroundEnabled;
    writeForegroundEnabled(next);
    toast(next ? '已开启前台应用统计。' : '已关闭前台应用统计。');
  };

  const onToggleTrace = () => {
    if (!isTauri || traceBusy) return;
    const next = !traceOn;
    setTraceBusy(true);
    setTraceEnabled(next)
      .then((actual) => {
        setTraceOn(actual);
        toast(actual ? '已开启鼠标轨迹记录（仅存本机）。' : '已关闭鼠标轨迹记录。');
        clearPageDataCache();
      })
      .catch((err) => toast('轨迹记录设置失败：' + String(err)))
      .finally(() => setTraceBusy(false));
  };

  const onResetSession = () => {
    const done = () => {
      clearPageDataCache();
      liveStore.reset();
      dispatch({ type: 'bumpSession' });
      toast('本次会话已重置。');
      setPopoverOpen(false);
    };
    if (!isTauri) {
      done();
      return;
    }
    invoke('reset_session')
      .then(done)
      .catch((err) => toast('重置会话失败：' + String(err)));
  };

  const shareRange: ShareRange = 'week';

  return (
    <>
      <header className="topbar" id="topbar" data-tauri-drag-region onMouseDown={onDrag}>
        <div className="topbar-left" data-tauri-drag-region>
          <span className="topbar-brand" title="手脉 HandPulse" aria-hidden="true">
            <span className="topbar-mark"><i /><i /><i /></span>
          </span>
          <span className="topbar-sep" aria-hidden="true" />
          <h1 className="topbar-title" id="tpTitle">{TITLES[state.route]}</h1>
        </div>

        {activeRangeRoute !== null && (
          <div className="topbar-range" data-tauri-drag-region="false">
            <Segmented
              id="rangeSeg"
              label="时间范围"
              options={RANGE_OPTS[activeRangeRoute].map(([value, label]) => ({ value, label }))}
              value={state.ranges[activeRangeRoute]}
              onChange={(range) => dispatch({ type: 'setRange', route: activeRangeRoute, range })}
            />
          </div>
        )}

        <div className="topbar-spacer" data-tauri-drag-region />

        <div className="topbar-right" data-tauri-drag-region="false">
          <div className="topbar-popover-wrap" ref={popoverWrapRef}>
            <button
              className={'topbar-status' + (popoverOpen ? ' is-open' : '')}
              id="statusBtn"
              type="button"
              aria-expanded={popoverOpen}
              aria-haspopup="dialog"
              title="采集与隐私状态"
              onClick={() => setPopoverOpen((v) => !v)}
            >
              <span className={'live-dot' + dotClass} id="statusDot" />
              <span id="statusText">{statusText}</span>
              <svg className="topbar-caret" viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
                <path d="M3 4.5 6 7.5l3-3" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
            </button>

            {popoverOpen && (
              <div className="topbar-popover" role="dialog" aria-label="采集与隐私状态">
                <div className="pop-sec pop-head">
                  <div className="pop-status-line">
                    <span className={'live-dot' + dotClass} />
                    <span className="pop-status-label">{statusText}</span>
                    <span className="pop-badge">{modeBadgeText}</span>
                  </div>
                  <div className="pop-btn-row">
                    <button
                      type="button"
                      className={'pop-action' + (state.paused ? ' is-primary' : '')}
                      onClick={() => dispatch({ type: 'togglePause' })}
                    >
                      {state.paused ? '恢复采集' : '暂停采集'}
                    </button>
                    {isDisconnected && (
                      <button
                        type="button"
                        className="pop-action is-warn"
                        disabled={captureBusy}
                        onClick={onEnsureCapture}
                      >
                        {captureBusy ? '正在启动…' : '启动 / 修复采集'}
                      </button>
                    )}
                  </div>
                </div>

                <div className="pop-sec">
                  <div className="pop-row-head">
                    <span className="pop-sec-label">采集权限模式</span>
                    <span className="pop-sec-hint">{captureModeValue === 'full' ? '含管理员窗口' : '不弹 UAC'}</span>
                  </div>
                  <div className="pop-mode-seg" role="group" aria-label="采集权限模式">
                    <button
                      type="button"
                      aria-pressed={captureModeValue === 'standard'}
                      disabled={!isTauri || captureBusy || modeBusy}
                      onClick={() => onSwitchMode('standard')}
                    >
                      普通模式
                    </button>
                    <button
                      type="button"
                      aria-pressed={captureModeValue === 'full'}
                      disabled={!isTauri || captureBusy || modeBusy}
                      onClick={() => onSwitchMode('full')}
                    >
                      完整模式
                    </button>
                  </div>
                </div>

                <div className="pop-sec pop-toggles">
                  <div className="pop-toggle-row">
                    <div className="pop-toggle-copy">
                      <span>前台应用统计</span>
                      <small>仅记 exe 名与聚合次数</small>
                    </div>
                    <Switch
                      id="popForeground"
                      label="前台应用统计"
                      checked={foregroundEnabled}
                      onChange={onToggleForeground}
                    />
                  </div>
                  <div className="pop-toggle-row">
                    <div className="pop-toggle-copy">
                      <span>鼠标轨迹记录</span>
                      <small>仅存本机，不进分享卡</small>
                    </div>
                    <Switch
                      id="popTrace"
                      label="鼠标轨迹记录"
                      checked={traceOn}
                      disabled={!isTauri || traceBusy}
                      onChange={onToggleTrace}
                    />
                  </div>
                </div>

                <div className="pop-foot">
                  <button type="button" className="pop-foot-btn" onClick={onResetSession}>
                    重置本次会话
                  </button>
                  <button
                    type="button"
                    className="pop-foot-link"
                    onClick={() => {
                      setPopoverOpen(false);
                      window.location.hash = '#/settings';
                    }}
                  >
                    更多设置 →
                  </button>
                </div>
              </div>
            )}
          </div>

          <button
            className="topbar-share"
            id="shareBtn"
            type="button"
            aria-label="分享卡片"
            title="生成并导出分享卡片"
            onClick={() => setShareOpen(true)}
          >
            <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
              <path d="M6 3H3v10h10v-3" />
              <path d="M9 2h5v5M14 2 7 9" />
            </svg>
            <span>分享卡片</span>
          </button>

          <div className="tb-controls" aria-label="窗口控制">
            <button
              className="tb-btn"
              type="button"
              aria-label="最小化"
              title="最小化"
              disabled={!win}
              onClick={() => void win?.minimize()}
            >
              <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true"><path d="M2 5h6" stroke="currentColor" strokeWidth="1.2" /></svg>
            </button>
            <button
              className="tb-btn"
              type="button"
              aria-label={max ? '还原' : '最大化'}
              title={max ? '还原' : '最大化'}
              disabled={!win}
              onClick={() => void win?.toggleMaximize()}
            >
              {max
                ? <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true"><path d="M3 3h4v4H3zM4 3V2h4v4H7" fill="none" stroke="currentColor" strokeWidth="1.1" /></svg>
                : <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true"><rect x="2.2" y="2.2" width="5.6" height="5.6" fill="none" stroke="currentColor" strokeWidth="1.1" /></svg>}
            </button>
            <button
              className="tb-btn tb-close"
              type="button"
              aria-label="关闭"
              title="关闭"
              disabled={!win}
              onClick={() => void win?.close()}
            >
              <svg viewBox="0 0 10 10" width="10" height="10" aria-hidden="true"><path d="M2.2 2.2l5.6 5.6M7.8 2.2L2.2 7.8" stroke="currentColor" strokeWidth="1.2" /></svg>
            </button>
          </div>
        </div>
      </header>
      <ShareCardModal open={shareOpen} onClose={() => setShareOpen(false)} defaultRange={shareRange} />
    </>
  );
}
