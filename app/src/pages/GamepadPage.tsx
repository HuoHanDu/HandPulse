import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ControllerGraphic, type ControllerLayout } from '../components/ControllerGraphic';

interface Props {
  active: boolean;
}

interface BackendPad {
  connected: boolean;
  index: number;
  buttons: boolean[];
  axes: number[];
  triggers: number[];
  counts?: number[];
}

const BUTTONS_BY_LAYOUT: Record<ControllerLayout, Array<[number, string]>> = {
  xbox: [
    [0, 'A'], [1, 'B'], [2, 'X'], [3, 'Y'],
    [4, 'LB'], [5, 'RB'], [6, 'LT'], [7, 'RT'],
    [8, 'View'], [9, 'Menu'], [10, 'LS'], [11, 'RS'],
    [12, '↑'], [13, '↓'], [14, '←'], [15, '→'], [16, 'Home']
  ],
  playstation: [
    [0, '✕'], [1, '○'], [2, '□'], [3, '△'],
    [4, 'L1'], [5, 'R1'], [6, 'L2'], [7, 'R2'],
    [8, 'Share'], [9, 'Options'], [10, 'L3'], [11, 'R3'],
    [12, '↑'], [13, '↓'], [14, '←'], [15, '→'], [16, 'PS']
  ],
  switch: [
    [0, 'B'], [1, 'A'], [2, 'Y'], [3, 'X'],
    [4, 'L'], [5, 'R'], [6, 'ZL'], [7, 'ZR'],
    [8, '−'], [9, '+'], [10, 'L3'], [11, 'R3'],
    [12, '↑'], [13, '↓'], [14, '←'], [15, '→'], [16, 'Home']
  ]
};

const TRIGGER_LABELS: Record<ControllerLayout, [string, string]> = {
  xbox: ['LT', 'RT'],
  playstation: ['L2', 'R2'],
  switch: ['ZL', 'ZR']
};

function emptyPad(): BackendPad {
  return { connected: false, index: 0, buttons: new Array(17).fill(false), axes: [0, 0, 0, 0], triggers: [0, 0] };
}

function fromBrowser(pad: Gamepad): BackendPad {
  const buttons = new Array(17).fill(false);
  pad.buttons.forEach((b, i) => { if (i < 17) buttons[i] = b.pressed; });
  const axes = [pad.axes[0] ?? 0, -(pad.axes[1] ?? 0), pad.axes[2] ?? 0, -(pad.axes[3] ?? 0)];
  const triggers = [pad.buttons[6]?.value ?? 0, pad.buttons[7]?.value ?? 0];
  return { connected: true, index: 0, buttons, axes, triggers };
}

export function GamepadPage({ active }: Props) {
  const [pad, setPad] = useState<BackendPad>(emptyPad);
  const [source, setSource] = useState<'xinput' | 'browser' | ''>('');
  const [layout, setLayout] = useState<'auto' | ControllerLayout>('auto');
  const [detected, setDetected] = useState<ControllerLayout>('xbox');
  const [counts, setCounts] = useState<number[]>(new Array(17).fill(0));
  const countsRef = useRef<number[]>(new Array(17).fill(0));
  const [last, setLast] = useState('等待输入…');
  const previous = useRef<boolean[]>(new Array(17).fill(false));
  const clearGenRef = useRef(0);
  const clearHoldUntilRef = useRef(0);
  const view: ControllerLayout = layout === 'auto' ? detected : layout;
  const viewRef = useRef<ControllerLayout>(view);
  viewRef.current = view;

  useEffect(() => {
    if (!active) return;
    let alive = true;
    let timer = 0;
    let inFlight = false;

    const tick = async () => {
      timer = 0;
      if (!alive || document.hidden || inFlight) return;
      inFlight = true;
      const genAtStart = clearGenRef.current;
      let next = emptyPad();
      let src: 'xinput' | 'browser' | '' = '';
      try {
        const raw = await invoke<BackendPad>('get_gamepad_state');
        if (raw?.connected) {
          next = raw;
          src = 'xinput';
          setDetected('xbox');
        }
      } catch {
        // 非 Windows 构建或命令不存在时，退回浏览器 Gamepad API。
      } finally {
        inFlight = false;
      }
      if (!alive || document.hidden) return;
      if (!next.connected && typeof navigator.getGamepads === 'function') {
        const pads = navigator.getGamepads();
        const browserPad = pads ? Array.from(pads).find((p): p is Gamepad => !!p && p.connected) : undefined;
        if (browserPad) {
          next = fromBrowser(browserPad);
          src = 'browser';
          const id = browserPad.id || '';
          setDetected(
            /dualsense|dualshock|playstation|\bps[45]\b/i.test(id)
              ? 'playstation'
              : /joy-?con|switch|pro controller/i.test(id)
                ? 'switch'
                : 'xbox'
          );
        }
      }
      setPad(next);
      setSource(src);
      if (next.connected) {
        const prev = previous.current;
        const local = countsRef.current.slice();
        next.buttons.forEach((down, i) => {
          if (down && !prev[i]) local[i] = (local[i] ?? 0) + 1;
        });
        const clearedDuringTick = clearGenRef.current !== genAtStart || Date.now() < clearHoldUntilRef.current;
        const backend = !clearedDuringTick && next.counts?.length === 17 ? next.counts : null;
        const merged = backend
          ? local.map((value, i) => Math.max(value, backend[i] ?? 0))
          : local;
        countsRef.current = merged;
        setCounts(merged);
        previous.current = next.buttons.slice();
        const down = next.buttons.findIndex(Boolean);
        if (down >= 0) {
          const activeButtons = BUTTONS_BY_LAYOUT[viewRef.current];
          const label = activeButtons.find(([i]) => i === down)?.[1] ?? 'B' + down;
          setLast('按下 ' + label + ' · ' + new Date().toLocaleTimeString('zh-CN', { hour12: false }));
        }
      } else {
        previous.current = new Array(17).fill(false);
      }
      if (alive && !document.hidden) {
        timer = window.setTimeout(tick, 50);
      }
    };

    const onVisibility = () => {
      if (document.hidden) {
        if (timer) {
          window.clearTimeout(timer);
          timer = 0;
        }
      } else if (alive && !inFlight && !timer) {
        void tick();
      }
    };

    if (!document.hidden) void tick();
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      alive = false;
      window.clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [active]);

  const axisLabel = (i: number) => ['左摇杆 X', '左摇杆 Y', '右摇杆 X', '右摇杆 Y'][i] ?? '轴 ' + i;
  const activeButtons = BUTTONS_BY_LAYOUT[view];
  const triggerLabels = TRIGGER_LABELS[view];

  const clearCounts = async () => {
    clearGenRef.current += 1;
    clearHoldUntilRef.current = Date.now() + 600;
    countsRef.current = new Array(17).fill(0);
    previous.current = new Array(17).fill(false);
    setCounts(new Array(17).fill(0));
    setLast('计数已清零');
    try {
      await invoke('reset_gamepad_counts');
    } catch {
      // 浏览器预览或非 Windows 构建没有该命令，清空前端即可。
    }
  };

  return (
    <section className={'page' + (active ? ' active' : '')} data-page="gamepad" aria-label="手柄使用">
      <header className="g-head">
        <h1>手柄使用</h1>
      </header>

      <div className="panel pad-status">
        <div className={'pad-dot' + (pad.connected ? ' on' : '')} />
        <div>
          <div className="pad-status-title">{pad.connected ? '已连接' : '未检测到手柄'}</div>
          <div className="pad-status-sub">
            {pad.connected
              ? (source === 'xinput' ? `XInput 手柄 #${pad.index}` : '浏览器 Gamepad API')
              : '插上 USB / 蓝牙手柄，然后按一下任意键'}
          </div>
        </div>
        <div className="pad-status-meta">
          <span>{pad.connected ? (source === 'xinput' ? 'XInput' : 'Gamepad API') : '前台适配页'}</span>
          <span>{last}</span>
        </div>
        <button
          className="tbtn"
          type="button"
          disabled={!pad.connected && counts.every((c) => c === 0)}
          onClick={clearCounts}
        >清零计数</button>
      </div>

      <div className="pad-stage">
        <div className="panel pad-visual">
          <div className="ph">
            <span className="ph-title">手柄示意</span>
            <span className="ph-meta">按键 / 摇杆 / 扳机实时状态</span>
            <div className="ph-spacer" />
            <div className="pad-layout-tabs" role="group" aria-label="手柄布局">
              {([
                ['auto', '自动'],
                ['xbox', 'Xbox'],
                ['playstation', 'PS'],
                ['switch', 'Switch']
              ] as const).map(([value, label]) => (
                <button
                  key={value}
                  type="button"
                  className={layout === value ? 'is-active' : ''}
                  aria-pressed={layout === value}
                  onClick={() => setLayout(value)}
                >{label}</button>
              ))}
            </div>
          </div>
          <ControllerGraphic type={view} buttons={pad.buttons} axes={pad.axes} connected={pad.connected} />
        </div>

        <div className="pad-side">
          <div className="panel pad-trigger-panel">
            <div className="ph"><span className="ph-title">扳机键</span><span className="ph-meta">线性压感 (0–1)</span></div>
            <div className="pad-trigger-grid">
              {[0, 1].map((i) => {
                const value = Math.max(0, Math.min(1, pad.triggers[i] ?? 0));
                return (
                  <div className="pad-trigger-item" key={i}>
                    <div className={'pad-trigger-column' + (value > 0.02 ? ' is-live' : '')}>
                      <span className="pad-trigger-fill" style={{ height: (value * 100).toFixed(1) + '%' }} />
                      <b className="pad-trigger-value mono">{value.toFixed(2)}</b>
                    </div>
                    <span className="pad-trigger-label">{triggerLabels[i]}</span>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="panel pad-buttons-panel">
            <div className="ph"><span className="ph-title">按键</span><span className="ph-meta">按下计数</span></div>
            <div className="pad-buttons">
              {activeButtons.map(([i, label]) => (
                <div key={i} className={'pad-btn' + (pad.buttons[i] ? ' is-down' : '')}>
                  <span className="pad-btn-label">{label}</span>
                  <span className="pad-btn-idx mono">{i}</span>
                  <span className="pad-btn-count mono">{String(counts[i] ?? 0).padStart(2, '0')}</span>
                </div>
              ))}
            </div>
          </div>

          <div className="panel pad-axes-panel">
            <div className="ph"><span className="ph-title">摇杆</span><span className="ph-meta">轴数值</span></div>
            <div className="pad-axes">
              {pad.axes.map((v, i) => (
                <div className="pad-axis" key={i}>
                  <div className="pad-axis-top"><span>{axisLabel(i)}</span><span className="mono">{v >= 0 ? '+' : ''}{v.toFixed(2)}</span></div>
                  <div className="pad-axis-track">
                    <span className="pad-axis-zero" />
                    <span
                      className="pad-axis-fill"
                      style={v >= 0
                        ? { left: '50%', width: (Math.min(1, v) * 50).toFixed(1) + '%' }
                        : { right: '50%', width: (Math.min(1, -v) * 50).toFixed(1) + '%' }}
                    />
                  </div>
                </div>
              ))}
            </div>
          </div>
        </div>
      </div>

      <div className="panel pad-note">
        <span className="pad-note-title">说明</span>
        <span>手柄数据可在“数据浏览 → 手柄”查看历史。摇杆/扳机目前仅有实时显示。</span>
      </div>
    </section>
  );
}
