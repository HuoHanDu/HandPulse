import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  elevateCapture,
  getCaptureModeStatus,
  isTauri,
  setCapturePrefs,
  type CaptureModeChoice
} from '../ipc/client';
import type { CaptureMode, CaptureModeStatus, CaptureStats } from '../ipc/types';

/**
 * 采集组件连接状态 + 采集权限模式状态。
 *
 * 主程序和 handpulse-capture-helper 是两个进程；顶部「运行中」不能只看暂停状态。
 * 这里每 2 秒查询一次 helper 上报的 CaptureStats 和 get_capture_mode_status：
 * - 旧字段（capture/error/disconnected/connected/busy/refresh/ensure）保持兼容；
 * - 新增 modeStatus / starting / effectiveMode，以及 elevate / applyMode。
 */
export function useCaptureStatus(pollMs = 2000) {
  const [capture, setCapture] = useState<CaptureStats | null>(null);
  const [modeStatus, setModeStatus] = useState<CaptureModeStatus | null>(null);
  const [requestError, setRequestError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    if (!isTauri) return;
    // 模式状态查询失败不影响采集连接状态：Rust 侧命令暂不可用时静默保留旧值。
    void getCaptureModeStatus()
      .then((status) => setModeStatus(status))
      .catch(() => {});
    try {
      const stats = await invoke<CaptureStats>('get_capture_stats');
      setCapture(stats);
      setRequestError(null);
    } catch (err) {
      setRequestError(String(err));
    }
  }, []);

  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    const pollStats = () => {
      invoke<CaptureStats>('get_capture_stats')
        .then((stats) => {
          if (!alive) return;
          setCapture(stats);
          setRequestError(null);
        })
        .catch((err) => {
          if (alive) setRequestError(String(err));
        });
    };
    const pollMode = () => {
      getCaptureModeStatus()
        .then((status) => {
          if (alive) setModeStatus(status);
        })
        .catch(() => {
          // 命令暂不可用（例如旧版 Rust）时保持上一次状态，不要污染采集连接错误。
        });
    };
    pollStats();
    pollMode();
    const timer = window.setInterval(() => {
      pollStats();
      pollMode();
    }, Math.max(500, pollMs));
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [pollMs]);

  /** 启动/修复类操作共用的 busy 处理：发起后留出启动时间再刷新。 */
  const runBusy = useCallback(async (task: () => Promise<unknown>) => {
    if (!isTauri || busy) return;
    setBusy(true);
    try {
      await task();
      // UAC / 计划任务启动需要一点时间，不要立刻判定失败
      window.setTimeout(() => { void refresh(); }, 800);
    } finally {
      window.setTimeout(() => setBusy(false), 1200);
    }
  }, [busy, refresh]);

  const ensure = useCallback(() => runBusy(() => invoke('ensure_capture')), [runBusy]);
  const elevate = useCallback(() => runBusy(() => elevateCapture()), [runBusy]);

  /** 首次选择 / 设置页写入偏好；返回 Rust 侧最新状态，失败（如取消 UAC）会抛错。 */
  const applyMode = useCallback(async (mode: CaptureModeChoice): Promise<CaptureModeStatus> => {
    if (!isTauri) throw new Error('浏览器预览模式不支持采集模式设置');
    const status = await setCapturePrefs(mode);
    setModeStatus(status);
    window.setTimeout(() => { void refresh(); }, 600);
    return status;
  }, [refresh]);

  // 未连接时的启动/UAC 错误由 get_capture_mode_status 的 error 提供；
  // 已连接时 Rust 只在 shared.error 有内容时才填它，因此这里可以直接合并。
  const error = requestError || capture?.error || modeStatus?.error || null;
  const disconnected = Boolean(error) || (capture !== null && !capture.running);
  const connected = Boolean(capture?.running && !error);
  // 首次状态还没返回时也先按「启动中」显示，避免窗口刚打开时闪一下「采集未连接」。
  const starting = Boolean(modeStatus?.starting) || (isTauri && modeStatus === null);
  const effectiveMode: CaptureMode | null = modeStatus?.effectiveMode ?? null;
  return {
    capture,
    error,
    disconnected,
    connected,
    busy,
    refresh,
    ensure,
    elevate,
    applyMode,
    modeStatus,
    starting,
    effectiveMode
  };
}
