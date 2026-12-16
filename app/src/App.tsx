import { useEffect, useReducer, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { AppContext, initialState, reducer } from './app/store';
import { ensureDefaultHash, useHashRoute } from './app/router';
import { startLive } from './ipc/live';
import { getDataVersion, isTauri } from './ipc/client';
import { clearPageDataCache } from './state/usePageData';
import { Rail } from './shell/Rail';
import { TopBar } from './shell/TopBar';
import { CaptureStatusBanner } from './shell/CaptureStatusBanner';
import { CaptureModeDialog } from './shell/CaptureModeDialog';
import { ResizeHandles } from './shell/ResizeHandles';
import { CloseGuard } from './shell/CloseGuard';
import { KeyboardPage } from './pages/KeyboardPage';
import { MousePage } from './pages/MousePage';
import { GamepadPage } from './pages/GamepadPage';
import { StatsPage } from './pages/StatsPage';
import { AppsPage } from './pages/AppsPage';
import { SettingsPage } from './pages/SettingsPage';
import { Modal } from './ui/Modal';
import { Toast } from './ui/Toast';
import { UpdateCenter } from './update/UpdateCenter';
import { useForegroundEnabled } from './app/foregroundSetting';
import { useCaptureStatus } from './state/useCaptureStatus';

export default function App() {
  const [state, dispatch] = useReducer(reducer, initialState);
  const route = useHashRoute();
  const pausedRef = useRef(state.paused);
  const foregroundEnabled = useForegroundEnabled();
  const captureStatus = useCaptureStatus();
  pausedRef.current = state.paused;

  useEffect(() => {
    ensureDefaultHash();
  }, []);

  useEffect(() => {
    dispatch({ type: 'setRoute', route });
    document.body.dataset.route = route;
    document.title = '手脉 HandPulse';
  }, [route]);

  useEffect(() => {
    if (!isTauri || !captureStatus.connected) return;
    invoke('set_foreground_enabled', { enabled: foregroundEnabled }).catch((err) => {
      dispatch({ type: 'toast', message: '前台应用设置失败：' + String(err) });
    });
  }, [foregroundEnabled, captureStatus.connected]);

  useEffect(() => {
    let alive = true;
    let stop: (() => void) | undefined;
    startLive({
      isPaused: () => pausedRef.current,
      onError: (message) => dispatch({ type: 'toast', message })
    })
      .then((fn) => {
        if (alive) stop = fn;
        else fn();
      })
      .catch((err) => {
        dispatch({ type: 'toast', message: '实时采集连接失败：' + String(err) });
      });
    return () => {
      alive = false;
      stop?.();
    };
  }, []);

  // clear / restore 后历史数据缓存失效，下一次访问重新加载
  useEffect(() => {
    clearPageDataCache();
  }, [state.empty]);

  // 历史数据版本：writer 落桶/清空/设置变更后递增；只在**版本真正变化**时刷新页面缓存。
  //
  // 之前每秒都 `gen + 1` 强制刷新：这会让所有页面每秒重新查询、实时 overlay 每秒被
  // 清空重建，表现为“每按几下数字就回退一下”。实时数据由 overlay 增量负责，
  // 历史查询只需在落桶/清空时刷新。
  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    let lastVersion = -1;
    let timer: number | null = null;
    const poll = () => {
      if (!alive || document.hidden) return;
      getDataVersion()
        .then((version) => {
          if (!alive || version === lastVersion) return;
          lastVersion = version;
          dispatch({ type: 'setDataVersion', value: version });
        })
        .catch(() => {});
    };
    const start = () => {
      if (!alive || timer !== null || document.hidden) return;
      poll();
      timer = window.setInterval(poll, 1000);
    };
    const stop = () => {
      if (timer !== null) {
        window.clearInterval(timer);
        timer = null;
      }
    };
    const onVisibility = () => {
      if (document.hidden) stop();
      else start();
    };
    if (!document.hidden) start();
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      alive = false;
      stop();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, []);

  useEffect(() => {
    if (state.dataVersion > 1) clearPageDataCache();
  }, [state.dataVersion]);

  // 暂停状态同步给 Rust 采集层：在 state.paused 变化以及采集组件刚连上时同步
  const pauseSyncedRef = useRef(false);
  useEffect(() => {
    if (!isTauri) return;
    if (!captureStatus.connected && !pauseSyncedRef.current && !state.paused) return;
    pauseSyncedRef.current = true;
    invoke('set_paused', { paused: state.paused }).catch((err) => {
      dispatch({ type: 'toast', message: '暂停状态同步失败：' + String(err) });
    });
  }, [state.paused, captureStatus.connected]);

  useEffect(() => {
    // 应用内没有右键菜单；同时屏蔽鼠标侧键（浏览器会映射为前进/后退）
    const blockContext = (e: MouseEvent) => e.preventDefault();
    const blockSide = (e: MouseEvent) => {
      if (e.button === 3 || e.button === 4) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    document.addEventListener('contextmenu', blockContext);
    window.addEventListener('mousedown', blockSide, true);
    window.addEventListener('mouseup', blockSide, true);
    window.addEventListener('auxclick', blockSide, true);
    return () => {
      document.removeEventListener('contextmenu', blockContext);
      window.removeEventListener('mousedown', blockSide, true);
      window.removeEventListener('mouseup', blockSide, true);
      window.removeEventListener('auxclick', blockSide, true);
    };
  }, []);

  useEffect(() => {
    if (!state.toast) return;
    const timer = window.setTimeout(() => dispatch({ type: 'hideToast' }), 2600);
    return () => window.clearTimeout(timer);
  }, [state.toast]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (state.modal) {
        dispatch({ type: 'modal', modal: null });
        return;
      }
      if (state.route === 'keyboard' && state.sel) {
        dispatch({ type: 'select', label: null });
      }
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [state.modal, state.route, state.sel]);

  return (
    <AppContext.Provider value={{ state, dispatch }}>
      <ResizeHandles />
      <CloseGuard />
      <div className="app-frame">
        <TopBar />
        <div className="app" id="app">
          <Rail />
          <main className="main">
            <CaptureStatusBanner />
            <div className="view" id="view">
              <StatsPage active={state.route === 'stats'} />
              <KeyboardPage active={state.route === 'keyboard'} />
              <MousePage active={state.route === 'mouse'} />
              <AppsPage active={state.route === 'apps'} />
              <GamepadPage active={state.route === 'gamepad'} />
              <SettingsPage active={state.route === 'settings'} />
            </div>
          </main>
        </div>
      </div>
      <Modal />
      <CaptureModeDialog
        modeStatus={captureStatus.modeStatus}
        busy={captureStatus.busy}
        applyMode={captureStatus.applyMode}
      />
      <UpdateCenter />
      <Toast />
    </AppContext.Provider>
  );
}
