import { useApp } from '../app/store';
import { isTauri } from '../ipc/client';
import { useCaptureStatus } from '../state/useCaptureStatus';

/**
 * 采集组件断开时的全局提示条。
 *
 * 不依赖右侧检查器，窗口宽窄、路由切换都能看到修复入口。
 */
export function CaptureStatusBanner() {
  const { dispatch } = useApp();
  const { disconnected, busy, ensure } = useCaptureStatus();
  if (!isTauri || !disconnected) return null;

  const toast = (message: string) => dispatch({ type: 'toast', message });
  const start = () => {
    void ensure()
      .then(() => toast('已请求启动采集组件；如弹出 UAC 请点“是”。'))
      .catch((err) => toast('启动采集组件失败：' + String(err)));
  };

  return (
    <div className="capture-banner" role="status" aria-live="polite">
      <div className="capture-banner-icon">!</div>
      <div className="capture-banner-copy">
        <b>采集组件未连接</b>
        <span>当前不会记录新的键鼠数据。启动采集组件需要管理员权限，只启动本次不会自动注册开机自启。</span>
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
