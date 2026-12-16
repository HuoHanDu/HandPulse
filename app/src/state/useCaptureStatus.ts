import { useCallback, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  elevateCapture,
  getCaptureModeStatus,
  isTauri,
  setCapturePrefs,
  type CaptureModeChoice
} from '../ipc/client';
import type { CaptureMode, CaptureModeStatus, CaptureStats } from '../ipc/types';

interface CaptureStoreState {
  capture: CaptureStats | null;
  modeStatus: CaptureModeStatus | null;
  requestError: string | null;
  busy: boolean;
}

const DEFAULT_POLL_MS = 3000;
const FAST_POLL_MS = 1000;

let state: CaptureStoreState = {
  capture: null,
  modeStatus: null,
  requestError: null,
  busy: false
};

const listeners = new Set<() => void>();
let pollTimer: number | null = null;
let pollingActive = false;
let activePollMs = DEFAULT_POLL_MS;
let inFlightStats = false;
let inFlightMode = false;

function setState(patch: Partial<CaptureStoreState>) {
  state = { ...state, ...patch };
  for (const listener of Array.from(listeners)) listener();
}

function pollStats(): Promise<void> {
  if (!isTauri || inFlightStats) return Promise.resolve();
  inFlightStats = true;
  return invoke<CaptureStats>('get_capture_stats')
    .then((stats) => {
      setState({ capture: stats, requestError: null });
    })
    .catch((err) => {
      setState({ requestError: String(err) });
    })
    .finally(() => {
      inFlightStats = false;
    });
}

function pollMode(): Promise<void> {
  if (!isTauri || inFlightMode) return Promise.resolve();
  inFlightMode = true;
  return getCaptureModeStatus()
    .then((status) => {
      setState({ modeStatus: status });
    })
    .catch(() => {
      // 命令暂不可用（例如旧版 Rust）时保持上一次状态，不要污染采集连接错误。
    })
    .finally(() => {
      inFlightMode = false;
    });
}

async function refresh(): Promise<void> {
  if (!isTauri) return;
  void pollMode();
  try {
    const stats = await invoke<CaptureStats>('get_capture_stats');
    setState({ capture: stats, requestError: null });
  } catch (err) {
    setState({ requestError: String(err) });
  }
}

async function runBusy(task: () => Promise<unknown>): Promise<void> {
  if (!isTauri || state.busy) return;
  setState({ busy: true });
  try {
    await task();
    // UAC / 计划任务启动需要一点时间，不要立刻判定失败
    window.setTimeout(() => { void refresh(); }, 800);
  } finally {
    window.setTimeout(() => setState({ busy: false }), 1200);
  }
}

function ensure(): Promise<void> {
  return runBusy(() => invoke('ensure_capture'));
}

function elevate(): Promise<void> {
  return runBusy(() => elevateCapture());
}

/** 首次选择 / 设置页写入偏好；返回 Rust 侧最新状态，失败（如取消 UAC）会抛错。 */
async function applyMode(mode: CaptureModeChoice): Promise<CaptureModeStatus> {
  if (!isTauri) throw new Error('浏览器预览模式不支持采集模式设置');
  const status = await setCapturePrefs(mode);
  setState({ modeStatus: status });
  window.setTimeout(() => { void refresh(); }, 600);
  return status;
}

function nextPollDelay(): number {
  const isStarting = Boolean(state.modeStatus?.starting) || state.modeStatus === null;
  if (state.busy || isStarting) return FAST_POLL_MS;
  return Math.max(500, activePollMs);
}

function clearPollTimer() {
  if (pollTimer !== null) {
    window.clearTimeout(pollTimer);
    pollTimer = null;
  }
}

function scheduleNextPoll() {
  clearPollTimer();
  if (!isTauri || !pollingActive) return;
  if (typeof document !== 'undefined' && document.hidden) return;
  pollTimer = window.setTimeout(() => {
    pollTimer = null;
    void pollTick();
  }, nextPollDelay());
}

function pollTick() {
  if (!isTauri || !pollingActive) return;
  if (typeof document !== 'undefined' && document.hidden) return;
  void Promise.all([pollStats(), pollMode()]).finally(() => {
    scheduleNextPoll();
  });
}

function onVisibilityChange() {
  if (!pollingActive) return;
  if (document.hidden) {
    clearPollTimer();
  } else {
    clearPollTimer();
    void pollTick();
  }
}

function startPolling(pollMs: number) {
  if (!isTauri || pollingActive) return;
  activePollMs = pollMs;
  pollingActive = true;
  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', onVisibilityChange);
  }
  if (typeof document === 'undefined' || !document.hidden) {
    void pollTick();
  }
}

function stopPolling() {
  if (!pollingActive) return;
  pollingActive = false;
  clearPollTimer();
  if (typeof document !== 'undefined') {
    document.removeEventListener('visibilitychange', onVisibilityChange);
  }
}

function subscribe(listener: () => void, pollMs: number): () => void {
  listeners.add(listener);
  if (listeners.size === 1) startPolling(pollMs);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) stopPolling();
  };
}

function getSnapshot(): CaptureStoreState {
  return state;
}

/**
 * 采集组件连接状态 + 采集权限模式状态（模块级共享轮询 store）。
 *
 * 所有订阅组件（App / Transport / CaptureStatusBanner / SettingsPage / Inspector）
 * 共享同一条 2s 轮询通道与同一份 busy/modeStatus 状态，避免重复 IPC。
 */
export function useCaptureStatus(pollMs = DEFAULT_POLL_MS) {
  const subscribeStore = useCallback(
    (listener: () => void) => subscribe(listener, pollMs),
    [pollMs]
  );
  const snap = useSyncExternalStore(
    subscribeStore,
    getSnapshot,
    getSnapshot
  );

  // 未连接时的启动/UAC 错误由 get_capture_mode_status 的 error 提供；
  // 已连接时 Rust 只在 shared.error 有内容时才填它，因此这里可以直接合并。
  const error = snap.requestError || snap.capture?.error || snap.modeStatus?.error || null;
  const disconnected = Boolean(error) || (snap.capture !== null && !snap.capture.running);
  const connected = Boolean(snap.capture?.running && !error);
  // 首次状态还没返回时也先按「启动中」显示，避免窗口刚打开时闪一下「采集未连接」。
  const starting = Boolean(snap.modeStatus?.starting) || (isTauri && snap.modeStatus === null);
  const effectiveMode: CaptureMode | null = snap.modeStatus?.effectiveMode ?? null;

  return {
    capture: snap.capture,
    error,
    disconnected,
    connected,
    busy: snap.busy,
    refresh,
    ensure,
    elevate,
    applyMode,
    modeStatus: snap.modeStatus,
    starting,
    effectiveMode
  };
}
