import type { MouseExtra } from '../ipc/types';

interface Props {
  extra: MouseExtra;
  factor: number;
  empty: boolean;
}

function formatDistance(km: number): { value: string; unit: string } {
  if (!Number.isFinite(km) || km <= 0) return { value: '0', unit: 'm' };
  if (km >= 1) return { value: km.toFixed(2), unit: 'km' };
  const meters = Math.round(km * 1000);
  return { value: meters.toLocaleString('en-US'), unit: 'm' };
}

export function MetricList({ extra, factor, empty }: Props) {
  const f = empty ? 0 : factor;
  const nf = (v: number) => v.toLocaleString('en-US');
  const c = extra.clicks;
  const total = Math.round(c.total * f);
  const left = Math.round(c.left * f);
  const right = Math.round(c.right * f);
  const wheelUp = Math.round(extra.wheel[0] * f);
  const wheelDown = Math.round(extra.wheel[1] * f);
  const dist = formatDistance(extra.moveKm * f);
  const peakMps = empty ? 0 : Math.max(0, extra.peakSpeed);
  // 后端 query.rs 按 96 DPI 将 px/s 换算为 m/s（* 2.54 / 96 / 100），此处还原为 px/s 展示
  const peakPxPerSec = Math.round((peakMps * 9600) / 2.54);

  const items: Array<{ label: string; value: string; unit?: string; sub?: string }> = [
    { label: '总点击', value: nf(total), unit: '次' },
    { label: '左键 / 右键', value: `${nf(left)} / ${nf(right)}` },
    { label: '滚轮上 / 下', value: `↑${nf(wheelUp)} / ↓${nf(wheelDown)}` },
    { label: '移动距离', value: dist.value, unit: dist.unit },
    {
      label: '峰值速度',
      value: nf(peakPxPerSec),
      unit: 'px/s',
      sub: peakMps > 0 ? `≈ ${peakMps.toFixed(1)} m/s` : undefined
    }
  ];

  return (
    <div className="metrics">
      {items.map((item) => (
        <div className="metric" key={item.label}>
          <span className="metric-l">{item.label}</span>
          <span className="metric-v mono">
            {item.value}
            {item.unit ? <small>{item.unit}</small> : null}
            {item.sub ? <em className="metric-sub">{item.sub}</em> : null}
          </span>
        </div>
      ))}
    </div>
  );
}
