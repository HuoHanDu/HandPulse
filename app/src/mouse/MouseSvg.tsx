import { useEffect, useRef } from 'react';
import { useApp } from '../app/store';
import { liveStore } from '../state/liveStore';
import type { MouseExtra } from '../ipc/types';

interface Props {
  extra: MouseExtra;
  factor: number;
  empty: boolean;
  active?: boolean;
  compact?: boolean;
}

const FLASH_PARTS = ['mLeft', 'mRight', 'mMiddle', 'mSide1', 'mSide2'];

function heatLevel(val: number, max: number): number {
  if (!val || !max) return 0;
  const r = val / max;
  if (r > 0.75) return 5;
  if (r > 0.45) return 4;
  if (r > 0.2) return 3;
  if (r > 0.05) return 2;
  return 1;
}

export function MouseSvg({ extra, factor, empty, active = true, compact = false }: Props) {
  const { state } = useApp();
  const ref = useRef<SVGSVGElement>(null);
  const pausedRef = useRef(state.paused);
  const activeRef = useRef(active);
  pausedRef.current = state.paused;
  activeRef.current = active;

  const f = empty ? 0 : factor;
  const val = (v: number) => Math.round(v * f);
  const n = (v: number) => val(v).toLocaleString('en-US');

  const left = val(extra.clicks.left);
  const right = val(extra.clicks.right);
  const middle = val(extra.clicks.middle);
  const side1 = val(extra.clicks.side1);
  const side2 = val(extra.clicks.side2);
  const wheelTotal = val(extra.wheel[0] + extra.wheel[1]);
  const maxPart = Math.max(1, left, right, middle, side1, side2, wheelTotal);

  useEffect(() => {
    const stop = liveStore.subscribe(() => {
      if (!activeRef.current || pausedRef.current || state.empty) return;
      const deltas = liveStore.getDeltas();
      const svg = ref.current;
      if (!svg) return;
      const flash = (part: string) => {
        const el = svg.querySelector(`[data-part="${part}"]`);
        if (!el) return;
        el.classList.add('lit');
        window.setTimeout(() => el.classList.remove('lit'), 140);
      };
      deltas.clicks.forEach((v, i) => { if (v > 0) flash(FLASH_PARTS[i]); });
      if (deltas.wheel[0] || deltas.wheel[1]) flash('mWheel');
    });
    return stop;
  }, [state.empty]);

  return (
    <svg
      ref={ref}
      className={`mouse-svg${compact ? ' is-compact' : ''}`}
      width={compact ? 248 : 288}
      height={compact ? 200 : 232}
      viewBox="0 0 288 232"
      role="img"
      aria-label="鼠标俯视实时热力图，显示左键、右键、中键、双侧键与滚轮的点击热力与次数"
    >
      <path className="m-case" d="M144 10 C176 10 196 34 200 72 L204 168 C206 204 180 224 144 224 C108 224 82 204 84 168 L88 72 C92 34 112 10 144 10 Z" />
      <path className="m-btn" data-part="mLeft" data-lv={heatLevel(left, maxPart)} d="M144 12 C114 12 92 34 90 72 L90 104 H144 Z" />
      <path className="m-btn" data-part="mRight" data-lv={heatLevel(right, maxPart)} d="M144 12 C174 12 196 34 198 72 L198 104 H144 Z" />
      <line x1="144" y1="12" x2="144" y2="104" stroke="#2c3138" strokeWidth="1" />
      <line x1="90" y1="104" x2="198" y2="104" stroke="#2c3138" strokeWidth="1" />
      <rect className="m-wheel" data-part="mWheel" data-lv={heatLevel(wheelTotal, maxPart)} x="136" y="50" width="16" height="34" rx="8" />
      <rect className="m-mid" data-part="mMiddle" data-lv={heatLevel(middle, maxPart)} x="131" y="44" width="26" height="46" rx="12" />
      <rect className="m-side" data-part="mSide1" data-lv={heatLevel(side1, maxPart)} x="76" y="84" width="9" height="17" rx="2.5" />
      <rect className="m-side" data-part="mSide2" data-lv={heatLevel(side2, maxPart)} x="76" y="110" width="9" height="17" rx="2.5" />
      <text className="m-num" x="112" y="74" textAnchor="middle">{n(extra.clicks.left)}</text>
      <text className="m-lbl" x="112" y="92" textAnchor="middle">左键</text>
      <text className="m-num" x="176" y="74" textAnchor="middle">{n(extra.clicks.right)}</text>
      <text className="m-lbl" x="176" y="92" textAnchor="middle">右键</text>
      <text className="m-lbl" x="144" y="128" textAnchor="middle">中键</text>
      <text className="m-num" x="144" y="146" textAnchor="middle">{n(extra.clicks.middle)}</text>
      <line x1="200" y1="66" x2="220" y2="66" stroke="#2c3138" strokeWidth="1" />
      <text className="m-lbl" x="226" y="54">滚轮</text>
      <text className="m-num" x="226" y="72">↑{n(extra.wheel[0])}</text>
      <text className="m-num" x="226" y="90">↓{n(extra.wheel[1])}</text>
      <text className="m-lbl" x="68" y="92" textAnchor="end">侧键</text>
      <text className="m-num" x="68" y="110" textAnchor="end">{n(extra.clicks.side1 + extra.clicks.side2)}</text>
      <text className="m-lbl" x="144" y="196" textAnchor="middle">总点击</text>
      <text className="m-num" x="144" y="214" textAnchor="middle">{n(extra.clicks.total)}</text>
    </svg>
  );
}
