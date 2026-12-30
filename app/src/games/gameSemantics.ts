import type { ActionBinding, ActionCategory, KeyStat, ProfileSourceType } from '../ipc/types';
import { KEYS, displayKey } from '../keyboard/layout.ts';

export const CATEGORY_LABELS: Record<ActionCategory, string> = {
  move_forward: '前进',
  move_back: '后退',
  move_left: '左移',
  move_right: '右移',
  jump: '跳跃',
  crouch: '蹲下',
  sprint: '疾跑',
  primary_fire: '主要开火',
  secondary_aim: '瞄准',
  reload: '换弹',
  weapon_switch: '切换武器',
  skill1: '技能 1',
  skill2: '技能 2',
  skill3: '技能 3',
  ultimate: '终极技能',
  item: '物品 / 回复',
  interact: '交互',
  inventory: '背包 / 菜单',
  comms: '语音 / 标记',
  camera: '视角',
  system: '系统',
  other: '其他'
};

export const CATEGORY_OPTIONS = (Object.keys(CATEGORY_LABELS) as ActionCategory[]).map(value => ({
  value,
  label: CATEGORY_LABELS[value]
}));

export interface TokenOption {
  value: number;
  label: string;
  group: string;
}

const MOUSE_LABELS: Record<number, string> = {
  104: '鼠标左键',
  105: '鼠标右键',
  106: '鼠标中键',
  107: '鼠标侧键1',
  108: '鼠标侧键2',
  109: '滚轮上',
  110: '滚轮下'
};

const PAD_LABELS = [
  '手柄 A', '手柄 B', '手柄 X', '手柄 Y', '手柄 LB', '手柄 RB', '手柄 LT', '手柄 RT',
  '手柄 Back', '手柄 Start', '手柄 L3', '手柄 R3', '手柄 上', '手柄 下', '手柄 左', '手柄 右', '手柄 Home'
];

export const TOKEN_OPTIONS: TokenOption[] = [
  ...KEYS.map((k, id) => ({ value: id, label: displayKey(k.label), group: '键盘' })),
  ...Object.entries(MOUSE_LABELS).map(([id, label]) => ({ value: Number(id), label, group: '鼠标 / 滚轮' })),
  ...PAD_LABELS.map((label, i) => ({ value: 128 + i, label, group: '手柄' }))
];

const TOKEN_LABEL_MAP = new Map(TOKEN_OPTIONS.map(o => [o.value, o.label]));

export function tokenLabel(token: number): string {
  return TOKEN_LABEL_MAP.get(token) ?? `#${token}`;
}

export function sourceLabel(source: ProfileSourceType | string): string {
  switch (source) {
    case 'auto_parsed': return '自动读取';
    case 'preset': return '默认预设';
    case 'manual_override': return '手动覆写';
    case 'unparsed': return '未解析';
    default: return source || '未解析';
  }
}

export interface KeyActionHint {
  short: string;
  title: string;
}

/** 将动作绑定映射到物理键盘键帽标签与完整 tooltip。 */
export function buildActionHints(
  bindings: ActionBinding[],
  keyStats: KeyStat[]
): Map<string, KeyActionHint> {
  const statById = new Map(keyStats.map(k => [k.keyId, k]));
  const grouped = new Map<string, { labels: string[]; titles: string[] }>();
  for (const binding of bindings) {
    for (const token of binding.tokens) {
      if (token >= KEYS.length) continue;
      const keyLabel = KEYS[token]?.label;
      if (!keyLabel) continue;
      const stat = statById.get(token);
      const count = stat?.count ?? 0;
      const hold = Math.round(stat?.holdAvgMs ?? 0);
      const shortLabel = binding.label.length > 4 ? binding.label.slice(0, 4) : binding.label;
      const scope = binding.scope ? ` · 作用域 ${binding.scope}` : '';
      const mods = binding.modifiers.length
        ? ` · 修饰键 ${binding.modifiers.map(tokenLabel).join(' + ')}`
        : '';
      const title = `动作：${binding.label}（${binding.actionId}）${scope}${mods}\n` +
        `按键：${tokenLabel(token)}\n按压：${count.toLocaleString('en-US')} 次 · 平均按住：${hold} ms`;
      const entry = grouped.get(keyLabel) ?? { labels: [], titles: [] };
      if (!entry.labels.includes(shortLabel)) entry.labels.push(shortLabel);
      if (!entry.titles.includes(title)) entry.titles.push(title);
      grouped.set(keyLabel, entry);
    }
  }
  const out = new Map<string, KeyActionHint>();
  grouped.forEach((value, key) => {
    const shown = value.labels.slice(0, 2).join('/') + (value.labels.length > 2 ? '+' : '');
    out.set(key, { short: shown, title: value.titles.join('\n') });
  });
  return out;
}

export interface ColdKeyInsight {
  actionId: string;
  actionLabel: string;
  keyLabel: string;
  count: number;
  ratio: number;
}

export interface SuspectedHotkey {
  keyId: number;
  label: string;
  count: number;
  ratio: number;
}

export interface SemanticRankingRow {
  actionId: string;
  actionLabel: string;
  categoryLabel: string;
  keyLabel: string;
  scope: string | null;
  count: number | null;
  ratio: number | null;
  holdAvgMs: number | null;
  isDefault: boolean;
}

export interface SemanticDiagnostics {
  coldKeys: ColdKeyInsight[];
  suspectedHotkeys: SuspectedHotkey[];
}

const CORE_ACTION_CATEGORIES = new Set<ActionCategory>([
  'skill1', 'skill2', 'skill3', 'ultimate', 'item', 'interact', 'reload'
]);

const EXCLUDED_HOTKEY_LABELS = new Set([
  'LWin', 'RWin', 'Win', 'LAlt', 'RAlt', 'Alt', 'Tab', 'Esc', 'Escape', 'Enter', 'Backspace'
]);

/** 冷键与疑似误触的初步诊断；只看全局绑定，避免 Valorant 特工作用域造成误报。 */
export function computeSemanticDiagnostics(
  bindings: ActionBinding[],
  keyStats: KeyStat[],
  totalKeys: number
): SemanticDiagnostics {
  const statById = new Map(keyStats.map(k => [k.keyId, k]));
  const boundKeyboard = new Set<number>();
  const cold: ColdKeyInsight[] = [];
  const seenCold = new Set<string>();
  for (const binding of bindings) {
    for (const token of binding.tokens) {
      if (token < KEYS.length) boundKeyboard.add(token);
    }
    if (binding.scope) continue;
    if (!CORE_ACTION_CATEGORIES.has(binding.category)) continue;
    const keys = binding.tokens.filter(token => token < KEYS.length);
    if (!keys.length) continue;
    const maxCount = Math.max(...keys.map(token => statById.get(token)?.count ?? 0));
    const ratio = totalKeys > 0 ? maxCount / totalKeys : 0;
    if (maxCount === 0 || ratio < 0.005) {
      const keyLabel = keys.map(tokenLabel).join(' / ');
      const dedupe = `${binding.actionId}:${keyLabel}`;
      if (seenCold.has(dedupe)) continue;
      seenCold.add(dedupe);
      cold.push({
        actionId: binding.actionId,
        actionLabel: binding.label,
        keyLabel,
        count: maxCount,
        ratio
      });
    }
  }
  cold.sort((a, b) => a.count - b.count || a.actionLabel.localeCompare(b.actionLabel));

  const hotKeys: SuspectedHotkey[] = [];
  for (const stat of keyStats) {
    if (stat.count <= 0 || stat.keyId >= KEYS.length) continue;
    if (boundKeyboard.has(stat.keyId)) continue;
    const raw = KEYS[stat.keyId]?.label;
    if (!raw || EXCLUDED_HOTKEY_LABELS.has(raw)) continue;
    hotKeys.push({
      keyId: stat.keyId,
      label: displayKey(raw),
      count: stat.count,
      ratio: totalKeys > 0 ? stat.count / totalKeys : 0
    });
  }
  hotKeys.sort((a, b) => b.count - a.count);
  return { coldKeys: cold.slice(0, 8), suspectedHotkeys: hotKeys.slice(0, 5) };
}

export function formatProfileTime(tsSeconds: number | null | undefined): string {
  if (!tsSeconds) return '尚未同步';
  const d = new Date(tsSeconds * 1000);
  if (Number.isNaN(d.getTime())) return '尚未同步';
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/**
 * 完整键位语义排名：列出配置中的所有已绑定动作（含 WASD / 移动等非冷键），
 * 按选定范围的键盘按压次数降序。鼠标/滚轮/手柄 Token 暂无单键次数，显示为 —。
 */
export function buildSemanticRanking(
  bindings: ActionBinding[],
  keyStats: KeyStat[],
  totalKeys: number
): SemanticRankingRow[] {
  const statById = new Map(keyStats.map(k => [k.keyId, k]));
  const rows: SemanticRankingRow[] = [];
  for (const binding of bindings) {
    if (!binding.tokens.length) continue;
    const keyboardTokens = binding.tokens.filter(token => token < KEYS.length);
    let count: number | null = null;
    let holdAvgMs: number | null = null;
    for (const token of keyboardTokens) {
      const stat = statById.get(token);
      const current = stat?.count ?? 0;
      if (count === null || current > count) {
        count = current;
        holdAvgMs = Math.round(stat?.holdAvgMs ?? 0);
      }
    }
    const keyLabel = [
      ...binding.modifiers.map(tokenLabel),
      ...binding.tokens.map(tokenLabel)
    ].join(' + ');
    rows.push({
      actionId: binding.actionId,
      actionLabel: binding.label,
      categoryLabel: CATEGORY_LABELS[binding.category] ?? binding.category,
      keyLabel,
      scope: binding.scope,
      count,
      ratio: count === null ? null : (totalKeys > 0 ? count / totalKeys : 0),
      holdAvgMs,
      isDefault: binding.isDefault
    });
  }
  rows.sort((a, b) => {
    const ac = a.count ?? -1;
    const bc = b.count ?? -1;
    return bc - ac || a.actionLabel.localeCompare(b.actionLabel) || a.keyLabel.localeCompare(b.keyLabel);
  });
  return rows;
}
