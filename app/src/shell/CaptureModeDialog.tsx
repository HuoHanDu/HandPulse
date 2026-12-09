import { useEffect, useState } from 'react';
import { useApp } from '../app/store';
import { isTauri, type CaptureModeChoice } from '../ipc/client';
import type { CaptureModeStatus } from '../ipc/types';

interface Option {
  value: CaptureModeChoice;
  title: string;
  desc: string;
}

/** 文案严格对齐 docs/12-capture-privilege-modes.md §6「首次选择窗口文案」。 */
const OPTIONS: Option[] = [
  {
    value: 'full',
    title: '完整采集',
    desc: '允许采集组件以管理员权限运行；可以采集管理员窗口和全屏游戏；需要一次 UAC 确认。'
  },
  {
    value: 'standard',
    title: '普通采集',
    desc: '不弹 UAC；只能采集普通窗口；管理员窗口中的输入无法记录。'
  },
  {
    value: 'later',
    title: '稍后决定',
    desc: '本次使用普通采集，不保存为永久选择。'
  }
];

interface Props {
  modeStatus: CaptureModeStatus | null;
  busy: boolean;
  applyMode: (mode: CaptureModeChoice) => Promise<CaptureModeStatus>;
}

/**
 * 首次启动 / 配置损坏 / consentSchema 变化时的采集模式选择窗口。
 *
 * 仅 Tauri 环境且 `modeStatus.needsConsent` 时显示；必须显式选择，
 * 点击遮罩不关闭，也不响应 Esc（App 的 Esc 只处理清空/重置弹窗）。
 */
export function CaptureModeDialog({ modeStatus, busy, applyMode }: Props) {
  const { dispatch } = useApp();
  const [pending, setPending] = useState<CaptureModeChoice | null>(null);
  const [pendingFull, setPendingFull] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const needsConsent = Boolean(modeStatus?.needsConsent);

  // 本次选择成功后先本地隐藏；等 needsConsent 真正变回 false 再复位，
  // 这样即使 Rust 暂时仍返回 needsConsent=true 也不会闪回。
  useEffect(() => {
    if (!needsConsent) setDismissed(false);
  }, [needsConsent]);

  // 完整采集的 UAC 是异步的：命令先返回，取消会稍后体现在轮询 error 里。
  // 这里监听后续状态，避免用户只看到“已选择完整采集”，实际却被静默改回普通采集。
  useEffect(() => {
    if (!pendingFull) return;
    const canceled = modeStatus?.captureMode === 'standard'
      && Boolean(modeStatus?.error);
    if (canceled) {
      dispatch({ type: 'toast', message: '已取消管理员授权，保持普通采集。' });
      setPendingFull(false);
    } else if (modeStatus?.effectiveMode === 'full') {
      setPendingFull(false);
    }
  }, [pendingFull, modeStatus?.captureMode, modeStatus?.effectiveMode, modeStatus?.error, dispatch]);

  if (!isTauri || !needsConsent || dismissed) return null;

  const toast = (message: string) => dispatch({ type: 'toast', message });
  const choose = (choice: CaptureModeChoice) => {
    if (busy || pending) return;
    setPending(choice);
    void applyMode(choice)
      .then((status) => {
        setDismissed(true);
        if (choice === 'full') {
          // Rust 启动策略是异步的：命令先返回，UAC 取消会体现在后续 error 里。
          if (status.captureMode !== 'full') {
            toast('已取消管理员授权，保持普通采集。');
          } else if (status.error) {
            toast('已选择完整采集，但启动失败：' + status.error);
          } else {
            setPendingFull(true);
            toast('已选择完整采集；如弹出 UAC 请点“是”。');
          }
        } else if (choice === 'standard') {
          toast('已选择普通采集：不会弹出 UAC，管理员窗口中的输入无法记录。');
        } else {
          toast('本次使用普通采集，下次启动会再次询问。');
        }
      })
      .catch((err) => {
        toast('采集模式设置失败：' + String(err));
      })
      .finally(() => setPending(null));
  };

  return (
    <div className="capture-mode-dialog" id="captureModeDialog">
      <div
        className="capture-mode-panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="captureModeTitle"
        aria-describedby="captureModeLead"
      >
        <h2 className="capture-mode-title" id="captureModeTitle">选择采集模式</h2>
        <p className="capture-mode-lead" id="captureModeLead">
          采集组件是否以管理员权限运行由你决定；之后可以随时在「设置 → 采集」里切换。
        </p>
        {modeStatus?.corrupt ? (
          <div className="capture-mode-corrupt" role="alert">配置文件损坏，已按普通采集运行</div>
        ) : null}
        <div className="capture-mode-options" role="group" aria-label="采集模式">
          {OPTIONS.map((option) => {
            const applying = pending === option.value;
            return (
              <button
                key={option.value}
                type="button"
                className={'capture-mode-option' + (option.value === 'full' ? ' is-primary' : '')}
                disabled={busy || pending !== null}
                aria-busy={applying}
                onClick={() => choose(option.value)}
              >
                <span className="capture-mode-option-mark" aria-hidden="true" />
                <span className="capture-mode-option-copy">
                  <span className="capture-mode-option-title">
                    {option.title}
                    {applying ? '（正在应用…）' : ''}
                  </span>
                  <span className="capture-mode-option-desc">{option.desc}</span>
                </span>
              </button>
            );
          })}
        </div>
        <p className="capture-mode-foot">
          需要显式选择，点击背景不会关闭。选择完整采集时如弹出 UAC，请点「是」。
        </p>
      </div>
    </div>
  );
}

