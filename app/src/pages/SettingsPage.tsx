import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getVersion } from '@tauri-apps/api/app';
import { useApp } from '../app/store';
import { useForegroundEnabled, writeForegroundEnabled } from '../app/foregroundSetting';
import {
  clearTrajectory,
  getAutostartStatus,
  getGameScanDirs,
  getSettings,
  getTraceEnabled,
  isTauri,
  openDataDir,
  setAutostart,
  setCaptureMode,
  setGameScanDirs,
  setSettings,
  setTraceEnabled
} from '../ipc/client';
import type { CaptureMode, CaptureStats } from '../ipc/types';
import { clearPageDataCache, usePageData } from '../state/usePageData';
import { useCaptureStatus } from '../state/useCaptureStatus';
import { liveStore } from '../state/liveStore';
import { Switch } from '../ui/Switch';
import { Segmented } from '../ui/Segmented';
import { readAutoUpdateCheck, requestUpdateCheck, writeAutoUpdateCheck } from '../update/UpdateCenter';
import {
  CLOSE_BEHAVIOR_EVENT,
  readCloseBehavior,
  writeCloseBehavior,
  type CloseBehavior
} from '../shell/CloseGuard';

interface Props {
  active: boolean;
}

type SettingsTab = 'capture' | 'storage' | 'general' | 'diagnostics';

const TAB_OPTIONS: Array<{ value: SettingsTab; label: string }> = [
  { value: 'capture', label: '采集与隐私' },
  { value: 'storage', label: '存储与数据' },
  { value: 'general', label: '常规与更新' },
  { value: 'diagnostics', label: '诊断与关于' }
];

function nf(n: number): string {
  return n.toLocaleString('en-US');
}

function formatLastEvent(lastEventMs: number): string {
  if (!lastEventMs) return '暂无';
  const diff = Date.now() - lastEventMs;
  if (diff < 1000) return '刚刚';
  return `${Math.round(diff / 1000)} 秒前`;
}

export function SettingsPage({ active }: Props) {
  const { state, dispatch } = useApp();
  const toast = (message: string) => dispatch({ type: 'toast', message });
  const { data: settings } = usePageData('settings', getSettings);
  const [tab, setTab] = useState<SettingsTab>('capture');
  const [closeBehavior, setCloseBehavior] = useState<CloseBehavior>(readCloseBehavior);
  const [autostart, setAutostartState] = useState(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const foregroundEnabled = useForegroundEnabled();
  const {
    capture: sharedCapture,
    modeStatus,
    busy: captureBusy,
    connected,
    starting,
    ensure: ensureCapture,
    refresh: refreshCaptureMode
  } = useCaptureStatus();
  const [modeBusy, setModeBusy] = useState(false);
  const [pendingFull, setPendingFull] = useState(false);
  const [traceOn, setTraceOn] = useState(false);
  const [traceBusy, setTraceBusy] = useState(false);
  const [confirmClearTrace, setConfirmClearTrace] = useState(false);
  const [importBusy, setImportBusy] = useState(false);
  const [resetBusy, setResetBusy] = useState(false);
  const [autoCheckUpdate, setAutoCheckUpdate] = useState<boolean>(readAutoUpdateCheck);
  const [appVersion, setAppVersion] = useState('0.9.32');
  const [diagCapture, setDiagCapture] = useState<CaptureStats | null>(null);
  const [liveFps, setLiveFps] = useState<number | null>(null);
  const [scanDirs, setScanDirs] = useState<string[]>([]);
  const [scanDirInput, setScanDirInput] = useState('');
  const [scanDirsBusy, setScanDirsBusy] = useState(false);

  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getVersion()
      .then((v) => { if (alive && v) setAppVersion(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, []);

  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getGameScanDirs()
      .then(dirs => { if (alive) setScanDirs(dirs); })
      .catch(() => {});
    return () => { alive = false; };
  }, []);

  const addScanDir = async () => {
    const value = scanDirInput.trim();
    if (!value) {
      toast('请输入游戏配置扫描目录，例如 D:\\mc');
      return;
    }
    if (scanDirs.some(d => d.toLowerCase() === value.toLowerCase())) {
      toast('该扫描目录已经存在。');
      return;
    }
    setScanDirsBusy(true);
    try {
      const actual = await setGameScanDirs([...scanDirs, value]);
      setScanDirs(actual);
      setScanDirInput('');
      toast('游戏配置扫描目录已更新。');
    } catch (err) {
      toast('保存扫描目录失败：' + String(err));
    } finally {
      setScanDirsBusy(false);
    }
  };

  const removeScanDir = async (dir: string) => {
    setScanDirsBusy(true);
    try {
      const actual = await setGameScanDirs(scanDirs.filter(d => d !== dir));
      setScanDirs(actual);
      toast('已移除游戏配置扫描目录。');
    } catch (err) {
      toast('移除扫描目录失败：' + String(err));
    } finally {
      setScanDirsBusy(false);
    }
  };

  // 轨迹记录开关：默认关闭，状态以后端持久化为准。
  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getTraceEnabled()
      .then((v) => { if (alive) setTraceOn(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, []);

  // 切走标签页或离开设置页时收起内联二次确认条。
  useEffect(() => {
    if (!active || tab !== 'capture') setConfirmClearTrace(false);
  }, [active, tab]);

  // 仅在「诊断与关于」标签可见时按 1s 轮询采集内核实时指标与帧率，避免后台空转开销。
  useEffect(() => {
    if (!isTauri || !active || tab !== 'diagnostics') {
      setLiveFps(null);
      return;
    }
    let alive = true;
    let prevReceived = liveStore.getStats().received;
    const poll = () => {
      invoke<CaptureStats>('get_capture_stats')
        .then((stats) => { if (alive) setDiagCapture(stats); })
        .catch(() => {});
    };
    poll();
    const timer = window.setInterval(() => {
      const nowReceived = liveStore.getStats().received;
      if (alive) setLiveFps(Math.max(0, nowReceived - prevReceived));
      prevReceived = nowReceived;
      poll();
    }, 1000);
    return () => {
      alive = false;
      window.clearInterval(timer);
    };
  }, [active, tab]);

  const toggleTrace = () => {
    if (!isTauri || traceBusy) return;
    const next = !traceOn;
    setTraceBusy(true);
    setTraceEnabled(next)
      .then((actual) => {
        setTraceOn(actual);
        toast(actual
          ? '已开启轨迹记录（实验）：仅存本机，不参与分享卡，随数据保留期清理。'
          : '已关闭轨迹记录：不再采集新的轨迹，已有数据保留，可在下方清除。');
        clearPageDataCache();
      })
      .catch((err) => toast('轨迹记录设置失败：' + String(err)))
      .finally(() => setTraceBusy(false));
  };

  const executeClearTrace = () => {
    if (!isTauri || traceBusy) return;
    setTraceBusy(true);
    clearTrajectory()
      .then(() => {
        setConfirmClearTrace(false);
        toast('轨迹数据已清除。');
        clearPageDataCache();
      })
      .catch((err) => toast('清除轨迹数据失败：' + String(err)))
      .finally(() => setTraceBusy(false));
  };

  const importDatabase = async () => {
    if (!isTauri || importBusy) return;
    setImportBusy(true);
    try {
      const staged = await invoke<boolean>('pick_and_stage_database_import');
      if (staged) {
        toast('已准备导入：请退出并重新打开手脉，导入时当前数据库会自动备份。');
      }
    } catch (err) {
      toast('导入失败：' + String(err));
    } finally {
      setImportBusy(false);
    }
  };

  useEffect(() => {
    const sync = () => setCloseBehavior(readCloseBehavior());
    window.addEventListener(CLOSE_BEHAVIOR_EVENT, sync);
    return () => window.removeEventListener(CLOSE_BEHAVIOR_EVENT, sync);
  }, []);

  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getAutostartStatus()
      .then(v => { if (alive) setAutostartState(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, []);

  const toggleAutostart = () => {
    if (!isTauri || autostartBusy) return;
    const next = !autostart;
    setAutostartBusy(true);
    setAutostart(next)
      .then(v => {
        setAutostartState(v);
        toast(v ? '已开启开机自启：登录 Windows 后会在托盘静默运行。' : '已关闭开机自启。');
        void refreshCaptureMode();
      })
      .catch(err => toast('开机自启设置失败：' + String(err)))
      .finally(() => setAutostartBusy(false));
  };

  // UAC 取消是异步的：轮询到 error 后再提示，避免被同步返回的 status 掩盖。
  useEffect(() => {
    if (!pendingFull) return;
    if (modeStatus?.captureMode === 'standard' && modeStatus?.error) {
      toast('已取消管理员授权，保持普通模式。');
      setPendingFull(false);
    } else if (modeStatus?.effectiveMode === 'full') {
      setPendingFull(false);
    }
  }, [pendingFull, modeStatus?.captureMode, modeStatus?.effectiveMode, modeStatus?.error]);

  // 状态显示以「实际生效模式」为准；偏好与实际的差异用 hint 解释。
  const captureModeValue: CaptureMode = modeStatus?.effectiveMode ?? modeStatus?.captureMode ?? 'standard';
  const switchCaptureMode = (mode: CaptureMode) => {
    if (!isTauri || modeBusy) return;
    if (modeStatus?.captureMode === mode && modeStatus?.effectiveMode === mode) return;
    setModeBusy(true);
    if (mode === 'full') setPendingFull(true);
    else setPendingFull(false);
    setCaptureMode(mode)
      .then((status) => {
        if (mode === 'full' && status.captureMode !== 'full') {
          toast('已取消管理员授权，保持普通模式。');
        } else if (status.effectiveMode !== mode) {
          toast(mode === 'standard'
            ? '已保存为普通模式；管理员采集组件仍在运行，本次按完整模式工作，下次启动主程序生效。'
            : '已保存为完整模式；采集组件尚未以管理员权限运行，如弹出 UAC 请允许。');
        } else {
          toast(mode === 'full'
            ? '已切换到完整模式；如弹出 UAC 请点“是”，成功后将以管理员权限运行。'
            : '已切换到普通模式：不会弹出 UAC，管理员窗口中的输入无法记录。');
        }
        void refreshCaptureMode();
      })
      .catch((err) => toast('切换采集模式失败：' + String(err)))
      .finally(() => setModeBusy(false));
  };

  const repairCapture = () => {
    void ensureCapture()
      .then(() => toast('已请求启动采集组件；如弹出 UAC 请点“是”。'))
      .catch((err) => toast('启动采集组件失败：' + String(err)));
  };

  const resetSession = () => {
    if (!isTauri || resetBusy) return;
    setResetBusy(true);
    invoke('reset_session')
      .then(() => {
        clearPageDataCache();
        liveStore.reset();
        dispatch({ type: 'bumpSession' });
        toast('本次会话已重置。');
      })
      .catch((err) => {
        toast('重置会话失败：' + String(err));
      })
      .finally(() => setResetBusy(false));
  };

  const chooseCloseBehavior = (behavior: CloseBehavior) => {
    writeCloseBehavior(behavior);
    setCloseBehavior(behavior);
    toast(behavior === 'tray'
      ? '已启用后台运行：关闭窗口后会留在系统托盘继续采集。'
      : behavior === 'quit'
        ? '关闭窗口将直接退出应用。'
        : '关闭窗口时会询问你。'
    );
  };

  useEffect(() => {
    if (!settings) return;
    dispatch({ type: 'setGranularity', value: settings.bucketSeconds as 10 | 30 | 60 });
    dispatch({ type: 'setRetention', value: settings.retentionDays as 7 | 30 | 90 });
  }, [settings, dispatch]);

  const save = (granularity: 10 | 30 | 60, retention: 7 | 30 | 90) => {
    const prevG = state.granularity;
    const prevK = state.retention;
    dispatch({ type: 'setGranularity', value: granularity });
    dispatch({ type: 'setRetention', value: retention });
    setSettings(granularity, retention)
      .then((saved) => {
        dispatch({ type: 'setGranularity', value: saved.bucketSeconds as 10 | 30 | 60 });
        dispatch({ type: 'setRetention', value: saved.retentionDays as 7 | 30 | 90 });
        clearPageDataCache();
        toast('设置已保存。');
      })
      .catch((err) => {
        dispatch({ type: 'setGranularity', value: prevG });
        dispatch({ type: 'setRetention', value: prevK });
        toast('设置保存失败：' + String(err));
      });
  };

  const capture = diagCapture ?? sharedCapture;
  const effectiveLabel = !isTauri
    ? '浏览器预览'
    : starting
      ? '采集组件启动中…'
      : !connected
        ? '采集组件未连接'
        : state.paused
          ? '已暂停采集'
          : captureModeValue === 'full'
            ? '完整模式（管理员）'
            : '普通模式（标准用户）';

  const statusTone = !isTauri
    ? 'is-idle'
    : starting
      ? 'is-starting'
      : !connected
        ? 'is-error'
        : state.paused
          ? 'is-idle'
          : captureModeValue === 'full'
            ? 'is-ok'
            : 'is-standard';

  const realAutostartText = isTauri
    ? (modeStatus ? (modeStatus.autostartEnabled ? '已开启' : '未开启') : (autostart ? '已开启' : '未开启'))
    : '—';

  const dbPath = settings?.dbPath ?? '%APPDATA%\\com.handpulse.desktop\\data.db';
  const dbFileName = dbPath.split(/[\\/]/).pop() ?? 'data.db';

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="settings" aria-label="设置">
      <div className="settings-shell">
        <div className="settings-topbar">
          <Segmented<SettingsTab>
            id="settingsTabSeg"
            label="设置分类"
            options={TAB_OPTIONS}
            value={tab}
            onChange={setTab}
          />
        </div>

        <div className="settings-wrap" id="settingsWrap">
          {tab === 'capture' && (
            <div className="settings-pane" role="tabpanel" aria-label="采集与隐私">
              <div className="settings-status-card">
                <div className="settings-status-main">
                  <div className="settings-status-row">
                    <span className={`settings-status-dot ${statusTone}`} aria-hidden="true" />
                    <span className="settings-status-title">{effectiveLabel}</span>
                    {isTauri && modeStatus && (
                      <span className="settings-status-pill mono">
                        {modeStatus.helperConnected ? 'Helper 已连接' : 'Helper 未连接'}
                      </span>
                    )}
                  </div>
                  <p className="settings-status-desc">
                    完整模式以管理员权限运行，可采集管理员窗口与全屏游戏（首次切换需一次 UAC）；普通模式不弹 UAC，但管理员窗口中的输入无法记录。
                  </p>
                  {modeStatus && modeStatus.captureMode !== modeStatus.effectiveMode && (
                    <p className="settings-status-note">
                      {modeStatus.effectiveMode === 'full'
                        ? '管理员采集组件仍在运行，当前按完整模式工作；下次启动主程序后切换为普通模式。'
                        : '已选择完整模式，但采集组件尚未以管理员权限运行；如弹出 UAC 请允许，或点击右侧修复按钮重试。'}
                    </p>
                  )}
                  {modeStatus?.error && (
                    <p className="settings-status-warn">{modeStatus.error}</p>
                  )}
                </div>

                <div className="settings-status-actions">
                  <div className="seg" id="captureModeSeg" role="group" aria-label="采集权限模式">
                    <button
                      type="button"
                      aria-pressed={captureModeValue === 'standard'}
                      disabled={!isTauri || modeBusy || captureBusy}
                      onClick={() => switchCaptureMode('standard')}
                    >
                      普通模式
                    </button>
                    <button
                      type="button"
                      aria-pressed={captureModeValue === 'full'}
                      disabled={!isTauri || modeBusy || captureBusy}
                      onClick={() => switchCaptureMode('full')}
                    >
                      完整模式
                    </button>
                  </div>
                  <button
                    className="tbtn"
                    id="ensureCapture"
                    type="button"
                    disabled={!isTauri || captureBusy}
                    onClick={repairCapture}
                  >
                    {captureBusy ? '正在启动…' : '启动 / 修复采集'}
                  </button>
                </div>
              </div>

              <div className="settings-card">
                <div className="settings-card-head">采集控制</div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">采集总开关</div>
                    <div className="pref-hint">关闭后立即停止写入本地数据库，已记录的历史统计保留不变。</div>
                  </div>
                  <div className="pref-ctl">
                    <Switch
                      id="swCollect"
                      label="采集总开关"
                      checked={!state.paused}
                      onChange={() => dispatch({ type: 'togglePause' })}
                    />
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">前台应用统计</div>
                    <div className="pref-hint">
                      仅在本地按进程名（如 Code.exe）汇总前台时长、键鼠次数与无序组合，不读取窗口标题或输入内容；检测到密码管理器与虚拟键盘时始终自动暂停采集。
                    </div>
                  </div>
                  <div className="pref-ctl">
                    <Switch
                      id="swForeground"
                      label="前台应用统计"
                      checked={foregroundEnabled}
                      onChange={() => writeForegroundEnabled(!foregroundEnabled)}
                    />
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">鼠标轨迹记录（实验）</div>
                    <div className="pref-hint">
                      记录光标屏幕位置与时间，仅存本机，不参与分享卡并随数据保留期自动清理；开启后可在「鼠标 → 移动轨迹」查看与回放。
                    </div>
                  </div>
                  <div className="pref-ctl">
                    <Switch
                      id="swTrace"
                      label="鼠标轨迹记录"
                      checked={traceOn}
                      disabled={!isTauri || traceBusy}
                      onChange={toggleTrace}
                    />
                  </div>
                </div>

                <div className="pref-row pref-row-stack">
                  <div className="pref-row-main">
                    <div className="pref-label">
                      <div className="pref-name">清除轨迹数据</div>
                      <div className="pref-hint">仅删除已记录的鼠标轨迹点，不影响键盘、点击与应用等其它统计；删除后不可恢复。</div>
                    </div>
                    <div className="pref-ctl">
                      {!confirmClearTrace ? (
                        <button
                          className="tbtn danger"
                          id="clearTrace"
                          type="button"
                          disabled={!isTauri || traceBusy}
                          onClick={() => setConfirmClearTrace(true)}
                        >
                          清除轨迹数据
                        </button>
                      ) : null}
                    </div>
                  </div>
                  {confirmClearTrace && (
                    <div className="inline-confirm" role="alertdialog" aria-label="确认清除轨迹数据">
                      <span className="inline-confirm-text">
                        确认清除全部鼠标轨迹数据？删除后不可恢复，不影响其它统计。
                      </span>
                      <div className="inline-confirm-actions">
                        <button
                          className="tbtn"
                          type="button"
                          disabled={traceBusy}
                          onClick={() => setConfirmClearTrace(false)}
                        >
                          取消
                        </button>
                        <button
                          className="tbtn danger is-solid"
                          type="button"
                          disabled={traceBusy}
                          onClick={executeClearTrace}
                        >
                          {traceBusy ? '正在清除…' : '确认清除'}
                        </button>
                      </div>
                    </div>
                  )}
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">统计桶粒度</div>
                    <div className="pref-hint">写入 SQLite 数据库的时间聚合粒度，粒度越细曲线越密。</div>
                  </div>
                  <div className="pref-ctl">
                    <div className="seg" id="granSeg" role="group" aria-label="统计桶粒度">
                      {[10, 30, 60].map(g => (
                        <button
                          key={g}
                          type="button"
                          data-g={g}
                          aria-pressed={state.granularity === g}
                          onClick={() => save(g as 10 | 30 | 60, state.retention)}
                        >
                          {g} 秒
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              </div>

              <div className="settings-card">
                <div className="settings-card-head">游戏键位配置</div>
                <div className="pref-row pref-row-stack">
                  <div className="pref-row-main">
                    <div className="pref-label">
                      <div className="pref-name">游戏配置扫描目录</div>
                      <div className="pref-hint">
                        仅以普通权限只读本地游戏配置文件，绝不注入进程或读取内存。
                        Minecraft 可添加 <span className="mono">D:\mc</span>；留空时也会检查默认的 <span className="mono">%APPDATA%\.minecraft</span>。
                      </div>
                    </div>
                    <div className="pref-ctl game-scan-add">
                      <input
                        type="text"
                        className="game-scan-input mono"
                        placeholder="例如 D:\mc"
                        value={scanDirInput}
                        disabled={!isTauri || scanDirsBusy}
                        onChange={(e) => setScanDirInput(e.target.value)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter') void addScanDir();
                        }}
                      />
                      <button
                        className="tbtn"
                        type="button"
                        disabled={!isTauri || scanDirsBusy}
                        onClick={() => void addScanDir()}
                      >
                        {scanDirsBusy ? '保存中…' : '添加目录'}
                      </button>
                    </div>
                  </div>
                  {scanDirs.length > 0 ? (
                    <div className="game-scan-list" aria-label="已配置的游戏扫描目录">
                      {scanDirs.map(dir => (
                        <div className="game-scan-item" key={dir}>
                          <span className="mono" title={dir}>{dir}</span>
                          <button
                            className="tbtn"
                            type="button"
                            disabled={!isTauri || scanDirsBusy}
                            onClick={() => void removeScanDir(dir)}
                          >
                            移除
                          </button>
                        </div>
                      ))}
                    </div>
                  ) : (
                    <div className="game-scan-empty">尚未添加自定义扫描目录。</div>
                  )}
                </div>
              </div>

              <div className="settings-privacy-card">
                <div className="settings-privacy-title">隐私承诺</div>
                <ul className="settings-privacy-list">
                  <li>仅统计物理键位次数、鼠标点击分布与移动距离；不记录输入文字，不读取窗口标题，不截屏。</li>
                  <li>密码管理器与系统虚拟键盘处于前台时，采集内核始终自动暂停，不记录任何输入事件。</li>
                  <li>不保存完整按键顺序或单次按键精确时间戳；操作习惯只保存无序键对计数与间隔区间。</li>
                  <li>全部统计仅存于本机 SQLite，除检查更新外不联网；采集内核 HandPulse Core 源码公开可审计。</li>
                </ul>
              </div>
            </div>
          )}

          {tab === 'storage' && (
            <div className="settings-pane" role="tabpanel" aria-label="存储与数据">
              <div className="settings-card">
                <div className="settings-card-head">本地存储</div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">数据保留期</div>
                    <div className="pref-hint">超过保留期的历史聚合桶与鼠标轨迹会自动清理，控制本地体积。</div>
                  </div>
                  <div className="pref-ctl">
                    <div className="seg" id="keepSeg" role="group" aria-label="数据保留期">
                      {[7, 30, 90].map(k => (
                        <button
                          key={k}
                          type="button"
                          data-k={k}
                          aria-pressed={state.retention === k}
                          onClick={() => save(state.granularity, k as 7 | 30 | 90)}
                        >
                          {k} 天
                        </button>
                      ))}
                    </div>
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">数据目录与数据库</div>
                    <div className="pref-hint">
                      本地单文件 SQLite（{dbFileName} · Schema v{settings?.schemaVersion ?? 1} · 数据版本 {nf(settings?.dataVersion ?? 0)}）。迁移时退出应用并复制目录即可。
                    </div>
                  </div>
                  <div className="pref-ctl">
                    <span className="path mono" title={dbPath}>{dbPath}</span>
                    <button
                      className="tbtn"
                      id="openDir"
                      type="button"
                      disabled={!isTauri}
                      title="在资源管理器中打开数据目录"
                      onClick={() => {
                        void openDataDir().catch((err) => toast('打开数据目录失败：' + String(err)));
                      }}
                    >
                      打开目录
                    </button>
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">导入旧版数据库</div>
                    <div className="pref-hint">选择旧版 data.db 并排队迁移；退出并重新打开手脉后生效，当前数据库会自动备份。</div>
                  </div>
                  <div className="pref-ctl">
                    <button
                      className="tbtn"
                      id="importDb"
                      type="button"
                      disabled={!isTauri || importBusy}
                      title="选择旧版 data.db 并排队导入"
                      onClick={() => void importDatabase()}
                    >
                      {importBusy ? '导入中…' : '导入旧数据库'}
                    </button>
                  </div>
                </div>
              </div>

              <div className="settings-card settings-danger-card">
                <div className="settings-card-head is-danger">危险操作</div>
                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">清空全部数据</div>
                    <div className="pref-hint">永久删除本地数据库中的全部按键、鼠标、应用与轨迹记录；需要二次确认并输入 DELETE，删除后不可恢复。</div>
                  </div>
                  <div className="pref-ctl">
                    <button
                      className="tbtn danger"
                      id="clearAll"
                      type="button"
                      onClick={() => dispatch({ type: 'modal', modal: 'clear' })}
                    >
                      清空全部数据
                    </button>
                  </div>
                </div>
                <div className="banner" id="emptyBanner" hidden={!state.empty}>
                  <span>{isTauri ? '全部数据已清空。' : '全部数据已清空（原型演示，刷新页面可恢复）。'}</span>
                  {!isTauri && (
                    <button className="tbtn" type="button" onClick={() => dispatch({ type: 'restore' })}>
                      恢复演示数据
                    </button>
                  )}
                </div>
              </div>
            </div>
          )}

          {tab === 'general' && (
            <div className="settings-pane" role="tabpanel" aria-label="常规与更新">
              <div className="settings-card">
                <div className="settings-card-head">窗口与启动</div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">关闭主窗口行为</div>
                    <div className="pref-hint">最小化到托盘后会在后台持续统计，从系统托盘图标可重新打开或彻底退出。</div>
                  </div>
                  <div className="pref-ctl">
                    <div className="seg" id="closeBehaviorSeg" role="group" aria-label="关闭主窗口行为">
                      <button
                        type="button"
                        aria-pressed={closeBehavior === 'ask'}
                        onClick={() => chooseCloseBehavior('ask')}
                      >
                        每次询问
                      </button>
                      <button
                        type="button"
                        aria-pressed={closeBehavior === 'tray'}
                        onClick={() => chooseCloseBehavior('tray')}
                      >
                        最小化到托盘
                      </button>
                      <button
                        type="button"
                        aria-pressed={closeBehavior === 'quit'}
                        onClick={() => chooseCloseBehavior('quit')}
                      >
                        直接退出
                      </button>
                    </div>
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">开机自启</div>
                    <div className="pref-hint">登录 Windows 后在托盘静默启动；完整模式下会按需拉起管理员采集组件（首次开启可能需要一次 UAC）。</div>
                  </div>
                  <div className="pref-ctl">
                    <Switch
                      id="swAuto"
                      label="开机自启"
                      checked={autostart}
                      disabled={!isTauri || autostartBusy}
                      onChange={toggleAutostart}
                    />
                  </div>
                </div>
              </div>

              <div className="settings-card">
                <div className="settings-card-head">软件更新</div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">启动时自动检查更新</div>
                    <div className="pref-hint">关闭后仅在你手动点击「检查更新」时联网拉取版本清单。</div>
                  </div>
                  <div className="pref-ctl">
                    <Switch
                      id="swAutoUpdate"
                      label="启动时自动检查更新"
                      checked={autoCheckUpdate}
                      onChange={() => {
                        const next = !autoCheckUpdate;
                        setAutoCheckUpdate(next);
                        writeAutoUpdateCheck(next);
                        toast(next ? '已开启启动时自动检查更新。' : '已关闭启动时自动检查更新。');
                      }}
                    />
                  </div>
                </div>

                <div className="pref-row">
                  <div className="pref-label">
                    <div className="pref-name">手动检查更新</div>
                    <div className="pref-hint">
                      更新请求优先走国内加速镜像 <span className="mono">huohandu.cn</span>，不可达时自动回退至 GitHub Releases；安装包全程校验发布签名。
                    </div>
                  </div>
                  <div className="pref-ctl">
                    <button className="tbtn" type="button" onClick={requestUpdateCheck}>
                      检查更新
                    </button>
                  </div>
                </div>
              </div>
            </div>
          )}

          {tab === 'diagnostics' && (
            <div className="settings-pane" role="tabpanel" aria-label="诊断与关于">
              <div className="settings-card">
                <div className="settings-card-head-row">
                  <div className="settings-card-head-copy">
                    <span className="settings-card-head-title">采集内核实时诊断</span>
                    <span className="settings-card-head-sub">仅打开本页时按秒拉取内核遥测</span>
                  </div>
                  <div className="settings-diag-actions">
                    {isTauri && capture && (capture.error || !capture.running) && (
                      <button
                        className="tbtn"
                        type="button"
                        disabled={captureBusy}
                        onClick={repairCapture}
                      >
                        启动采集组件
                      </button>
                    )}
                    {isTauri && (
                      <button
                        className="tbtn"
                        type="button"
                        disabled={resetBusy}
                        onClick={resetSession}
                      >
                        {resetBusy ? '重置中…' : '重置本次会话'}
                      </button>
                    )}
                  </div>
                </div>

                <div className="diag-grid">
                  <div className="diag-cell">
                    <span>运行状态</span>
                    <b className="mono">
                      {!isTauri
                        ? '浏览器预览'
                        : capture
                          ? (capture.error ? '不可用' : capture.paused ? '已暂停' : capture.running ? '运行中' : '未连接')
                          : '连接中…'}
                    </b>
                  </div>
                  <div className="diag-cell">
                    <span>生效权限模式</span>
                    <b className="mono">
                      {!isTauri
                        ? '—'
                        : modeStatus
                          ? (modeStatus.effectiveMode === 'full' ? '完整模式（管理员）' : '普通模式')
                          : '—'}
                    </b>
                  </div>
                  <div className="diag-cell">
                    <span>采样间隔</span>
                    <b className="mono">100 ms</b>
                  </div>
                  <div className="diag-cell">
                    <span>实时帧 / 秒</span>
                    <b className="mono">{isTauri ? (liveFps === null ? '—' : `${liveFps} fps`) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>累计事件</span>
                    <b className="mono">{capture ? nf(capture.events) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>最后事件</span>
                    <b className="mono">{capture ? formatLastEvent(capture.lastEventMs) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>丢弃帧</span>
                    <b className="mono">{capture ? nf(capture.dropped) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>延迟 P95 / P99</span>
                    <b className="mono">{capture ? `${capture.latencyP95Ms} / ${capture.latencyP99Ms} ms` : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>未映射键次</span>
                    <b className="mono">{capture ? nf(capture.unmapped) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>绝对坐标跳过</span>
                    <b className="mono">{capture ? nf(capture.absoluteSkipped) : '—'}</b>
                  </div>
                  <div className="diag-cell">
                    <span>采集 / 前台权限</span>
                    <b className="mono">
                      {capture
                        ? `${capture.appElevated ? '管理员' : '普通'} / ${capture.uipiSuspected ? 'UIPI 拦截风险' : '正常'}`
                        : '—'}
                    </b>
                  </div>
                  <div className="diag-cell">
                    <span>开机自启（真实）</span>
                    <b className="mono">{realAutostartText}</b>
                  </div>
                  <div className="diag-cell">
                    <span>Schema 版本</span>
                    <b className="mono">v{settings?.schemaVersion ?? 1}</b>
                  </div>
                  <div className="diag-cell">
                    <span>数据版本</span>
                    <b className="mono">{nf(settings?.dataVersion ?? 0)}</b>
                  </div>
                  <div className="diag-cell">
                    <span>写入桶粒度</span>
                    <b className="mono">{settings?.bucketSeconds ?? state.granularity} 秒</b>
                  </div>
                </div>

                <p className="diag-footnote">
                  聚合器设计为 10Hz（100ms/帧；有输入时 20ms/帧，最高约 50Hz），空闲时 9–10 fps 属正常。
                </p>

                {capture?.error && (
                  <div className="diag-alert is-warn">采集组件异常：{capture.error}</div>
                )}
                {capture?.storageError && (
                  <div className="diag-alert is-warn">存储写入异常：{capture.storageError}</div>
                )}
                {capture?.uipiSuspected && (
                  <div className="diag-alert is-info">
                    检测到当前前台应用以管理员权限运行，Windows UIPI 会阻止普通权限采集组件接收其输入；可在「采集与隐私」中切换为完整模式。
                  </div>
                )}
              </div>

              <div className="settings-card settings-about-card">
                <div className="settings-card-head">关于手脉 HandPulse</div>
                <div className="about-meta-rows">
                  <div className="pref-row">
                    <div className="pref-label">
                      <div className="pref-name">应用版本</div>
                    </div>
                    <div className="pref-ctl">
                      <span className="ver mono">
                        v{appVersion}
                        {!isTauri ? <span>浏览器预览</span> : null}
                      </span>
                    </div>
                  </div>
                  <div className="pref-row">
                    <div className="pref-label">
                      <div className="pref-name">采集内核</div>
                      <div className="pref-hint">HandPulse Core 源码公开，支持独立验证本机采集与隐私边界。</div>
                    </div>
                    <div className="pref-ctl">
                      <span className="ver mono">HandPulse Core<span>源码公开</span></span>
                    </div>
                  </div>
                  <div className="pref-row">
                    <div className="pref-label">
                      <div className="pref-name">开源与第三方许可摘要</div>
                      <div className="pref-hint">
                        基于 Tauri（MIT / Apache-2.0）、Rust 生态（MIT / Apache-2.0）、React（MIT）、SQLite（Public Domain）以及 Inter / JetBrains Mono（SIL OFL 1.1）构建。
                      </div>
                    </div>
                  </div>
                </div>
              </div>
            </div>
          )}
        </div>
      </div>
    </section>
  );
}
