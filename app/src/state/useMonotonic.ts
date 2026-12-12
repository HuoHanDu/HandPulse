import { useRef } from 'react';

/** 本地日期键（YYYY-MM-DD），用于跨午夜自动重置累计单调锁。 */
export function localDateKey(d = new Date()): string {
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, '0');
  const day = String(d.getDate()).padStart(2, '0');
  return `${y}-${m}-${day}`;
}

/**
 * 累计类数字只增不减。
 *
 * 实时值 = 历史查询基线 + 实时增量；当历史查询在「桶落库瞬间」返回时，
 * 基线可能短暂缺少刚闭合的桶，造成数字回退。同一范围/同一数据版本下
 * 取历史最大值即可避免视觉回退；切换范围、跨午夜、清空/重置会话（resetKey 变化）
 * 或滚动窗口（disabled=true，如 24h）时正常重置/直通。
 */
export function useMonotonic(value: number, resetKey: unknown, disabled = false): number {
  const keyRef = useRef<unknown>(resetKey);
  const valueRef = useRef<number>(value);
  if (disabled || keyRef.current !== resetKey) {
    keyRef.current = resetKey;
    valueRef.current = value;
    return value;
  }
  if (Number.isFinite(value) && value > valueRef.current) {
    valueRef.current = value;
  }
  return valueRef.current;
}
