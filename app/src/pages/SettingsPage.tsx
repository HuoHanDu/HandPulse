import { useEffect, useRef, useState, type ChangeEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useApp } from '../app/store';
import { useForegroundEnabled, writeForegroundEnabled } from '../app/foregroundSetting';
import {
  clearTrajectory,
  getAutostartStatus,
  getSettings,
  getTraceEnabled,
  isTauri,
  openDataDir,
  setAutostart,
  setCaptureMode,
  setSettings,
  setTraceEnabled
} from '../ipc/client';
import type { CaptureMode } from '../ipc/types';
import { clearPageDataCache, usePageData } from '../state/usePageData';
import { useCaptureStatus } from '../state/useCaptureStatus';
import { Switch } from '../ui/Switch';
import { requestUpdateCheck } from '../update/UpdateCenter';
import {
  CLOSE_BEHAVIOR_EVENT,
  readCloseBehavior,
  writeCloseBehavior,
  type CloseBehavior
} from '../shell/CloseGuard';

interface Props {
  active: boolean;
}

export function SettingsPage({ active }: Props) {
  const { state, dispatch } = useApp();
  const toast = (message: string) => dispatch({ type: 'toast', message });
  const { data: settings } = usePageData('settings', getSettings);
  const [closeBehavior, setCloseBehavior] = useState<CloseBehavior>(readCloseBehavior);
  const [autostart, setAutostartState] = useState(false);
  const [autostartBusy, setAutostartBusy] = useState(false);
  const foregroundEnabled = useForegroundEnabled();
  const { modeStatus, busy: captureBusy, ensure: ensureCapture, refresh: refreshCaptureMode } = useCaptureStatus();
  const [modeBusy, setModeBusy] = useState(false);
  const [pendingFull, setPendingFull] = useState(false);
  const [traceOn, setTraceOn] = useState(false);
  const [traceBusy, setTraceBusy] = useState(false);
  const fileInput = useRef<HTMLInputElement>(null);

  // 轨迹记录开关：默认关闭，状态以后端持久化为准。
  useEffect(() => {
    if (!isTauri) return;
    let alive = true;
    getTraceEnabled()
      .then((v) => { if (alive) setTraceOn(v); })
      .catch(() => {});
    return () => { alive = false; };
  }, []);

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

  const clearTraceData = () => {
    if (!isTauri || traceBusy) return;
    if (!window.confirm('清除全部轨迹数据？删除后不可恢复（不影响其它统计）。')) return;
    setTraceBusy(true);
    clearTrajectory()
      .then(() => {
        toast('轨迹数据已清除。');
        clearPageDataCache();
      })
      .catch((err) => toast('清除轨迹数据失败：' + String(err)))
      .finally(() => setTraceBusy(false));
  };

  const importDatabase = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    e.target.value = '';
    if (!file) return;
    if (file.size > 200 * 1024 * 1024) {
      toast('数据库文件超过 200 MB，拒绝导入。');
      return;
    }
    try {
      const bytes = Array.from(new Uint8Array(await file.arrayBuffer()));
      await invoke('stage_database_import', { bytes });
      toast('已准备导入：请退出并重新打开手脉，导入时当前数据库会自动备份。');
    } catch (err) {
      toast('导入失败：' + String(err));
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
      toast('已取消管理员授权，保持普通采集。');
      setPendingFull(false);
    } else if (modeStatus?.effectiveMode === 'full') {
      setPendingFull(false);
    }
  }, [pendingFull, modeStatus?.captureMode, modeStatus?.effectiveMode, modeStatus?.error]);
  // 状态显示以「实际生效模式」为准；偏好与实际的差异用 hint 解释（见下方）。
  const captureModeValue: CaptureMode = modeStatus?.effectiveMode ?? modeStatus?.captureMode ?? 'standard';
  const switchCaptureMode = (mode: CaptureMode) => {
    if (!isTauri || modeBusy) return;
    if (modeStatus?.captureMode === mode && modeStatus?.effectiveMode === mode) return;
    setModeBusy(true);
    if (mode === 'full') setPendingFull(true);
    setCaptureMode(mode)
      .then((status) => {
        // Rust 的启动/UAC 是异步的：命令先返回，失败原因会出现在 status.error 或后续轮询里。
        if (mode === 'full' && status.captureMode !== 'full') {
          toast('已取消管理员授权，保持普通采集。');
        } else if (status.effectiveMode !== mode) {
          toast(mode === 'standard'
            ? '已保存为普通采集；管理员采集组件仍在运行，本次按完整采集工作，下次启动主程序生效。'
            : '已保存为完整采集；采集组件尚未以管理员权限运行，如弹出 UAC 请允许。');
        } else {
          toast(mode === 'full'
            ? '已切换到完整采集；如弹出 UAC 请点“是”，成功后将以管理员权限运行。'
            : '已切换到普通采集：不会弹出 UAC，管理员窗口中的输入无法记录。');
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
    if (state.granularity !== settings.bucketSeconds) {
      dispatch({ type: 'setGranularity', value: settings.bucketSeconds as 10 | 30 | 60 });
    }
    if (state.retention !== settings.retentionDays) {
      dispatch({ type: 'setRetention', value: settings.retentionDays as 7 | 30 | 90 });
    }
  }, [settings, state.granularity, state.retention, dispatch]);

  const save = (granularity: 10 | 30 | 60, retention: 7 | 30 | 90) => {
    const prevG = state.granularity;
    const prevK = state.retention;
    dispatch({ type: 'setGranularity', value: granularity });
    dispatch({ type: 'setRetention', value: retention });
    setSettings(granularity, retention)
      .then(() => {
        clearPageDataCache();
        toast('设置已保存。');
      })
      .catch((err) => {
        dispatch({ type: 'setGranularity', value: prevG });
        dispatch({ type: 'setRetention', value: prevK });
        toast('设置保存失败：' + String(err));
      });
  };

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="settings" aria-label="设置">
      <header className="g-head">
        <h1>设置</h1>
      </header>

      <div className="settings-wrap" id="settingsWrap">
        <div className="prefs">
          <div className="pref-group">
            <div className="pref-head">采集</div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">采集模式</div>
                <div className="pref-hint">
                  完整采集需要管理员权限，可采集管理员窗口与全屏游戏，首次切换需要一次 UAC；普通采集不弹 UAC，管理员窗口中的输入无法记录。
                </div>
                {modeStatus && modeStatus.captureMode !== modeStatus.effectiveMode ? (
                  <div className="pref-hint">
                    {modeStatus.effectiveMode === 'full'
                      ? '管理员采集组件正在运行，当前按完整采集工作；下次启动主程序生效。'
                      : '已选择完整采集，但采集组件尚未以管理员权限运行；如弹出 UAC 请允许（可点下方「启动/修复采集组件」重试）。'}
                  </div>
                ) : null}
              </div>
              <div className="pref-ctl">
                <div className="seg" id="captureModeSeg" role="group" aria-label="采集模式">
                  <button
                    type="button"
                    aria-pressed={captureModeValue === 'standard'}
                    disabled={!isTauri || modeBusy || captureBusy}
                    onClick={() => switchCaptureMode('standard')}
                  >普通采集</button>
                  <button
                    type="button"
                    aria-pressed={captureModeValue === 'full'}
                    disabled={!isTauri || modeBusy || captureBusy}
                    onClick={() => switchCaptureMode('full')}
                  >完整采集</button>
                </div>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">采集总开关</div>
                <div className="pref-hint">关闭后立即停止写入，已记录的数据保留。</div>
              </div>
              <div className="pref-ctl">
                <Switch id="swCollect" label="采集总开关" checked={!state.paused} onChange={() => dispatch({ type: 'togglePause' })} />
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">前台应用统计</div>
                <div className="pref-hint">
                  只记录前台程序的 exe 名称、前台时长和按键/点击聚合；开启后还会按应用保存按键次数与无序组合。不读取窗口标题或输入内容。默认关闭。
                </div>
              </div>
              <div className="pref-ctl">
                <Switch
                  id="swForeground"
                  label="前台应用统计"
                  checked={foregroundEnabled}
                  onChange={() => {
                    const next = !foregroundEnabled;
                    writeForegroundEnabled(next);
                    if (isTauri) {
                      invoke('set_foreground_enabled', { enabled: next }).catch((err) => {
                        toast('前台应用设置失败：' + String(err));
                      });
                    }
                  }}
                />
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">记录鼠标轨迹（实验）</div>
                <div className="pref-hint">
                  会记录光标位置与时间，仅存本机，不参与分享卡；随数据保留期清理；关闭后不再采集。
                  默认关闭，开启后可在左侧「轨迹」页查看与回放。
                </div>
              </div>
              <div className="pref-ctl">
                <Switch
                  id="swTrace"
                  label="记录鼠标轨迹"
                  checked={traceOn}
                  disabled={!isTauri || traceBusy}
                  onChange={toggleTrace}
                />
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">清除轨迹数据</div>
                <div className="pref-hint">只删除已记录的轨迹，不影响按键/点击等其它统计；删除后不可恢复。</div>
              </div>
              <div className="pref-ctl">
                <button
                  className="tbtn danger"
                  id="clearTrace"
                  type="button"
                  disabled={!isTauri || traceBusy}
                  onClick={clearTraceData}
                >清除轨迹数据</button>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">桶粒度</div>
                <div className="pref-hint">写入数据库的时间聚合粒度。</div>
              </div>
              <div className="pref-ctl">
                <div className="seg" id="granSeg" role="group" aria-label="桶粒度">
                  {[10, 30, 60].map(g => (
                    <button
                      key={g}
                      type="button"
                      data-g={g}
                      aria-pressed={state.granularity === g}
                      onClick={() => save(g as 10 | 30 | 60, state.retention)}
                    >{g} 秒</button>
                  ))}
                </div>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">后台运行</div>
                <div className="pref-hint">关闭窗口后继续采集；从系统托盘可重新打开或退出。首次关闭也可单独询问。</div>
              </div>
              <div className="pref-ctl">
                <div className="seg" id="closeBehaviorSeg" role="group" aria-label="关闭窗口时">
                  <button
                    type="button"
                    aria-pressed={closeBehavior === 'ask'}
                    onClick={() => chooseCloseBehavior('ask')}
                  >每次询问</button>
                  <button
                    type="button"
                    aria-pressed={closeBehavior === 'tray'}
                    onClick={() => chooseCloseBehavior('tray')}
                  >最小化到托盘</button>
                  <button
                    type="button"
                    aria-pressed={closeBehavior === 'quit'}
                    onClick={() => chooseCloseBehavior('quit')}
                  >直接退出</button>
                </div>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">开机自启</div>
                <div className="pref-hint">登录后自动启动主程序；完整采集时同时按需启动管理员采集组件，首次开启可能需要一次 UAC。</div>
              </div>
              <div className="pref-ctl">
                <Switch id="swAuto" label="开机自启" checked={autostart} disabled={!isTauri || autostartBusy} onChange={toggleAutostart} />
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">启动/修复采集组件</div>
                <div className="pref-hint">采集组件未连接时点此重新启动；启动方式跟随上面的采集模式（完整采集可能需要一次 UAC）。</div>
              </div>
              <div className="pref-ctl">
                <button
                  className="tbtn"
                  id="ensureCapture"
                  type="button"
                  disabled={!isTauri || captureBusy}
                  onClick={repairCapture}
                >{captureBusy ? '正在启动…' : '启动/修复采集组件'}</button>
              </div>
            </div>
          </div>

          <div className="pref-group">
            <div className="pref-head">数据</div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">数据保留</div>
                <div className="pref-hint">超过保留期的数据自动清理。</div>
              </div>
              <div className="pref-ctl">
                <div className="seg" id="keepSeg" role="group" aria-label="数据保留">
                  {[7, 30, 90].map(k => (
                    <button
                      key={k}
                      type="button"
                      data-k={k}
                      aria-pressed={state.retention === k}
                      onClick={() => save(state.granularity, k as 7 | 30 | 90)}
                    >{k} 天</button>
                  ))}
                </div>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">数据库路径</div>
                <div className="pref-hint">本地单文件；数据库本身不联网。迁移时关闭应用，复制整个目录或 data.db 到新机器同一路径。</div>
              </div>
              <div className="pref-ctl">
                <span className="path mono">{settings?.dbPath ?? '%APPDATA%\\com.handpulse.desktop\\data.db'}</span>
                <button
                  className="tbtn"
                  id="openDir"
                  type="button"
                  disabled={!isTauri}
                  title="在资源管理器中打开数据目录"
                  onClick={() => {
                    void openDataDir().catch((err) => toast('打开数据目录失败：' + String(err)));
                  }}
                >打开目录</button>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">导出全部数据 <span className="m4badge">M4</span></div>
                <div className="pref-hint">M4 再实现真实导出；当前不可用。</div>
              </div>
              <div className="pref-ctl">
                <button className="tbtn" id="expCsv" type="button" disabled title="M4 再实现">导出 CSV</button>
                <button className="tbtn" id="expJson" type="button" disabled title="M4 再实现">导出 JSON</button>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">迁移数据库</div>
                <div className="pref-hint">选择旧版 data.db；退出并重新打开后替换，当前库会自动备份。</div>
              </div>
              <div className="pref-ctl">
                <input
                  ref={fileInput}
                  type="file"
                  accept=".db,application/x-sqlite3"
                  hidden
                  onChange={(e) => void importDatabase(e)}
                />
                <button
                  className="tbtn"
                  id="importDb"
                  type="button"
                  disabled={!isTauri}
                  title="选择旧版 data.db 并排队导入"
                  onClick={() => fileInput.current?.click()}
                >导入旧数据库</button>
              </div>
            </div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">清空全部数据</div>
                <div className="pref-hint">需要二次确认并输入 DELETE。删除后不可恢复。</div>
              </div>
              <div className="pref-ctl">
                <button className="tbtn danger" id="clearAll" type="button" onClick={() => dispatch({ type: 'modal', modal: 'clear' })}>清空全部数据</button>
              </div>
            </div>
            <div className="banner" id="emptyBanner" hidden={!state.empty}>
              <span>{isTauri ? '全部数据已清空。' : '全部数据已清空（原型演示，刷新页面可恢复）。'}</span>
              {!isTauri && (
                <button className="tbtn" type="button" onClick={() => dispatch({ type: 'restore' })}>恢复演示数据</button>
              )}
            </div>
          </div>
          <div className="pref-group">
            <div className="pref-head">更新</div>
            <div className="pref-row">
              <div className="pref-label">
                <div className="pref-name">检查更新</div>
                <div className="pref-hint">从 GitHub Releases 获取新版本；安装包会校验更新签名。</div>
              </div>
              <div className="pref-ctl">
                <button className="tbtn" type="button" onClick={requestUpdateCheck}>检查更新</button>
              </div>
            </div>
          </div>
        </div>

        <div className="about">
          <div className="pref-head">关于</div>
          <div className="about-rows">
            <div className="pref-row">
              <div className="pref-label"><div className="pref-name">版本</div></div>
              <div className="pref-ctl"><span className="ver mono">0.9.19<span>原型</span></span></div>
            </div>
            <div className="pref-row">
              <div className="pref-label"><div className="pref-name">数据库 schema</div></div>
              <div className="pref-ctl"><span className="ver mono">v{settings?.schemaVersion ?? 1}</span></div>
            </div>
            <div className="pref-row">
              <div className="pref-label"><div className="pref-name">采集内核</div></div>
              <div className="pref-ctl"><span className="ver mono">HandPulse Core 0.4.2<span>源码公开</span></span></div>
            </div>
          </div>
          <div className="privacy">
            <p>手脉只记录你按下哪个物理键、按了多少次、鼠标移动了多远。</p>
            <p>它不记录你输入了什么字，不读取窗口标题，不截屏；除检查更新外不联网。</p>
            <p>它不保存完整按键顺序或每次按键的精确时间；操作习惯只保存无序组合计数和间隔区间。</p>
            <p>你可以随时在设置里暂停记录或清空全部数据。删除后不可恢复。</p>
            <p>采集内核 HandPulse Core 的源码公开，你可以自行验证上述承诺。</p>
          </div>
        </div>
      </div>
    </section>
  );
}











