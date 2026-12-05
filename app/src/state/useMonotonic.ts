import { useRef } from 'react';

/**
 * 累计类数字只增不减。
 *
 * 实时值 = 历史查询基线 + 实时增量；当历史查询在「桶落库瞬间」返回时，
 * 基线可能短暂缺少刚闭合的桶，造成数字回退。同一范围/同一数据版本下
 * 取历史最大值即可避免视觉回退；切换范围或清空数据（resetKey 变化）时正常重置。
 */
export function useMonotonic(value: number, resetKey: unknown): number {
  const keyRef = useRef<unknown>(resetKey);
  const valueRef = useRef<number>(value);
  if (keyRef.current !== resetKey) {
    keyRef.current = resetKey;
    valueRef.current = value;
    return value;
  }
  if (Number.isFinite(value) && value > valueRef.current) {
    valueRef.current = value;
  }
  return valueRef.current;
}
