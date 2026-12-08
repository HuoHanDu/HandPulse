import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { isTauri } from '../ipc/client';
import type { CaptureStats } from '../ipc/types';

/**
 * 采集组件连接状态。
 *
 * 主程序和 handpulse-capture-helper 是两个进程；顶部「运行中」不能只看暂停状态。
 * 这里每 2 秒查询一次 helper 上报的 CaptureStats，未连接时返回 error。
 */
export function useCaptureStatus(pollMs = 2000) {
  const [capture, setCapture] = useState<CaptureStats | null>(null);
  const [requestError, setRequestError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(async () => {
    if (!isTauri) return;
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
    const poll = () => {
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
    poll();
    const timer = window.setInterval(poll, Math.max(500, pollMs));
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [pollMs]);

  const ensure = useCallback(async () => {
    if (!isTauri || busy) return;
    setBusy(true);
    try {
      await invoke('ensure_capture');
      // UAC / 计划任务启动需要一点时间，不要立刻判定失败
      window.setTimeout(() => { void refresh(); }, 800);
    } finally {
      window.setTimeout(() => setBusy(false), 1200);
    }
  }, [busy, refresh]);

  const error = requestError || capture?.error || null;
  const disconnected = Boolean(error) || (capture !== null && !capture.running);
  return {
    capture,
    error,
    disconnected,
    connected: Boolean(capture?.running && !error),
    busy,
    refresh,
    ensure
  };
}
