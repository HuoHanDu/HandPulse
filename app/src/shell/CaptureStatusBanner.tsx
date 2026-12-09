import { useApp } from '../app/store';
import { isTauri } from '../ipc/client';
import { useCaptureStatus } from '../state/useCaptureStatus';

/**
 * 采集组件断开 / 普通采集遇到管理员窗口时的全局提示条。
 *
 * 不依赖右侧检查器，窗口宽窄、路由切换都能看到修复入口。
 */
export function CaptureStatusBanner() {
  const { dispatch } = useApp();
  const { connected, disconnected, modeStatus, starting, busy, ensure, elevate } = useCaptureStatus();
  if (!isTauri) return null;
  // 首次采集模式选择窗口优先；它自己会说明当前按普通采集运行。
  if (modeStatus?.needsConsent) return null;

  const toast = (message: string) => dispatch({ type: 'toast', message });
  const start = () => {
    void ensure()
      .then(() => toast('已请求启动采集组件；如弹出 UAC 请点“是”。'))
      .catch((err) => toast('启动采集组件失败：' + String(err)));
  };
  const upgrade = () => {
    void elevate()
      .then(() => toast('已请求提升采集权限；如弹出 UAC 请点“是”。'))
      .catch((err) => toast('提升采集权限失败：' + String(err)));
  };

  const helperConnected = modeStatus ? modeStatus.helperConnected : connected;
  // 刚启动 / 刚切换模式 / helper 刚掉线：先显示「启动中」，超过阈值才落回「未连接」。
  const startingUp = Boolean(starting) && !helperConnected;
  const uipiWarning = !disconnected
    && helperConnected
    && modeStatus?.effectiveMode === 'standard'
    && Boolean(modeStatus?.uipiSuspected);

  if (!disconnected && !uipiWarning && !startingUp) return null;

  if (startingUp) {
    return (
      <div className="capture-banner is-starting" role="status" aria-live="polite">
        <div className="capture-banner-icon">…</div>
        <div className="capture-banner-copy">
          <b>采集组件启动中</b>
          <span>
            正在按当前采集模式启动，通常几秒内完成；若超过启动阈值仍未连接，才会提示「采集未连接」。
            完整采集首次注册任务时可能弹出 UAC，请在弹窗中确认。
          </span>
        </div>
      </div>
    );
  }

  if (uipiWarning) {
    return (
      <div className="capture-banner is-mode" role="status" aria-live="polite">
        <div className="capture-banner-icon">!</div>
        <div className="capture-banner-copy">
          <b>当前为普通采集，管理员窗口无法接收输入</b>
          <span>
            前台应用以管理员权限运行，Windows 会拦截普通权限采集组件的输入；提升采集权限会切换到完整采集并注册按需任务，首次可能需要一次 UAC 确认。
          </span>
        </div>
        <div className="capture-banner-actions">
          <button type="button" className="capture-banner-primary" disabled={busy} onClick={upgrade}>
            {busy ? '正在提升…' : '提升采集权限'}
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="capture-banner" role="status" aria-live="polite">
      <div className="capture-banner-icon">!</div>
      <div className="capture-banner-copy">
        <b>采集组件未连接</b>
        <span>
          {modeStatus?.error
            ? `当前不会记录新的键鼠数据。${modeStatus.error}`
            : '当前不会记录新的键鼠数据。启动方式跟随采集模式设置，完整采集可能需要一次 UAC 授权。'}
        </span>
      </div>
      <div className="capture-banner-actions">
        <button type="button" className="capture-banner-primary" disabled={busy} onClick={start}>
          {busy ? '正在启动…' : '启动采集组件'}
        </button>
        <button
          type="button"
          className="capture-banner-secondary"
          onClick={() => { window.location.hash = '#/settings'; }}
        >
          开机自启设置
        </button>
      </div>
    </div>
  );
}
