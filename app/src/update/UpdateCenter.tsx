import { useCallback, useEffect, useRef, useState } from 'react';
import { check, type Update } from '@tauri-apps/plugin-updater';
import { invoke } from '@tauri-apps/api/core';
import { relaunch } from '@tauri-apps/plugin-process';
import { isTauri } from '../ipc/client';
import { useApp } from '../app/store';

const CHECK_EVENT = 'handpulse:check-update';
const AUTO_CHECK_KEY = 'hp.update.autoCheck';

export function readAutoUpdateCheck(): boolean {
  if (typeof window === 'undefined') return true;
  try {
    const raw = window.localStorage.getItem(AUTO_CHECK_KEY);
    if (raw === null) return true;
    return raw !== '0' && raw !== 'false';
  } catch {
    return true;
  }
}

export function writeAutoUpdateCheck(enabled: boolean): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(AUTO_CHECK_KEY, enabled ? '1' : '0');
  } catch {
    // 忽略存储配额/隐私模式异常
  }
}

export function requestUpdateCheck() {
  window.dispatchEvent(new Event(CHECK_EVENT));
}

type Phase = 'idle' | 'checking' | 'available' | 'downloading' | 'installing' | 'ready' | 'error';

export function UpdateCenter() {
  const { dispatch } = useApp();
  const [phase, setPhase] = useState<Phase>('idle');
  const [update, setUpdate] = useState<Update | null>(null);
  const [percent, setPercent] = useState<number | null>(null);
  const [error, setError] = useState('');
  const updateRef = useRef<Update | null>(null);
  const checking = useRef(false);

  const toast = useCallback((message: string) => dispatch({ type: 'toast', message }), [dispatch]);

  const closeUpdate = useCallback(async () => {
    const current = updateRef.current;
    updateRef.current = null;
    setUpdate(null);
    setPhase('idle');
    setPercent(null);
    setError('');
    if (current) await current.close().catch(() => {});
  }, []);

  const checkNow = useCallback(async (manual: boolean) => {
    if (!isTauri) {
      if (manual) toast('浏览器预览模式不检查更新。');
      return;
    }
    if (checking.current) return;
    checking.current = true;
    if (manual) setPhase('checking');
    try {
      const found = await check();
      if (found) {
        const prev = updateRef.current;
        updateRef.current = found;
        if (prev && prev !== found) {
          void prev.close().catch(() => {});
        }
        setUpdate(found);
        setPhase('available');
      } else {
        setPhase('idle');
        if (manual) toast('已是最新版本。');
      }
    } catch (err) {
      setPhase('idle');
      if (manual) toast('检查更新失败：' + String(err));
    } finally {
      checking.current = false;
    }
  }, [toast]);

  const checkNowRef = useRef(checkNow);
  checkNowRef.current = checkNow;

  useEffect(() => {
    if (!isTauri || !readAutoUpdateCheck()) return;
    const timer = window.setTimeout(() => { void checkNowRef.current(false); }, 4500);
    return () => window.clearTimeout(timer);
  }, []);

  useEffect(() => {
    const onCheck = () => { void checkNowRef.current(true); };
    window.addEventListener(CHECK_EVENT, onCheck);
    return () => {
      window.removeEventListener(CHECK_EVENT, onCheck);
    };
  }, []);

  useEffect(() => {
    return () => {
      const current = updateRef.current;
      updateRef.current = null;
      if (current) void current.close().catch(() => {});
    };
  }, []);

  const download = async () => {
    const current = updateRef.current;
    if (!current) return;
    setPhase('downloading');
    setPercent(0);
    try {
      let total = 0;
      let received = 0;
      // 先完成下载，再通知采集组件退出并执行安装，避免下载失败导致采集提前中断。
      await current.download((event) => {
        if (event.event === 'Started') {
          total = event.data.contentLength ?? 0;
          setPercent(total > 0 ? 0 : null);
        } else if (event.event === 'Progress') {
          received += event.data.chunkLength;
          if (total > 0) setPercent(Math.min(100, (received / total) * 100));
        } else if (event.event === 'Finished') {
          setPhase('installing');
        }
      });
      setPhase('installing');
      if (isTauri) {
        try {
          await invoke('prepare_update');
        } catch {
          // 采集组件本来就没运行：忽略
        }
      }
      try {
        await current.install();
      } catch (installErr) {
        if (isTauri) {
          void invoke('ensure_capture').catch(() => {});
        }
        throw installErr;
      }
      setPhase('ready');
      setPercent(100);
    } catch (err) {
      setPhase('error');
      setError(String(err));
    }
  };

  const restart = async () => {
    try {
      await relaunch();
    } catch (err) {
      setError(String(err));
      setPhase('error');
    }
  };

  if (phase === 'idle') return null;

  return (
    <div className="modal update-modal" onClick={(e) => { if (e.target === e.currentTarget && phase === 'available') void closeUpdate(); }}>
      <div className="modal-panel update-panel" role="dialog" aria-modal="true" aria-labelledby="updateTitle">
        <div className="modal-head">
          <span id="updateTitle">
            {phase === 'available' ? '发现新版本' : phase === 'checking' ? '检查更新' : phase === 'error' ? '更新失败' : '正在更新'}
          </span>
          {phase === 'available' && <button type="button" aria-label="关闭" onClick={() => void closeUpdate()}>×</button>}
        </div>
        <div className="modal-body">
          {phase === 'checking' && <p className="modal-p">正在检查新版本（huohandu.cn 镜像 / GitHub Releases）…</p>}

          {phase === 'available' && update && (
            <>
              <p className="modal-p">当前版本 <span className="mono">{update.currentVersion}</span>，新版本 <b className="mono">v{update.version}</b>。</p>
              {update.body ? <pre className="update-notes">{update.body}</pre> : null}
              <p className="update-hint">更新包会校验签名；安装后应用会重启，本地数据库不受影响。</p>
              <div className="modal-actions">
                <button className="btn" type="button" onClick={() => void closeUpdate()}>稍后</button>
                <button className="btn primary" type="button" onClick={() => void download()}>下载并安装</button>
              </div>
            </>
          )}

          {(phase === 'downloading' || phase === 'installing') && (
            <>
              <p className="modal-p">{phase === 'installing' ? '下载完成，正在安装…' : '正在下载更新…'}</p>
              <div className="update-progress"><span style={{ width: `${percent ?? 8}%` }} /></div>
              <div className="update-progress-meta mono">
                {percent === null ? '下载中' : `${percent.toFixed(0)}%`}
              </div>
            </>
          )}

          {phase === 'ready' && (
            <>
              <p className="modal-p">更新已安装。如果窗口没有自动重启，请点“立即重启”。</p>
              <div className="modal-actions">
                <button className="btn primary" type="button" onClick={() => void restart()}>立即重启</button>
              </div>
            </>
          )}

          {phase === 'error' && (
            <>
              <p className="modal-p">更新失败：{error}</p>
              <div className="modal-actions">
                <button className="btn" type="button" onClick={() => void closeUpdate()}>关闭</button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
