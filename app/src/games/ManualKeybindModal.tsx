import { useEffect, useState } from 'react';
import type { ActionBinding, ActionCategory } from '../ipc/types';
import { CATEGORY_LABELS, CATEGORY_OPTIONS, TOKEN_OPTIONS } from './gameSemantics';

interface EditorRow {
  key: string;
  binding: ActionBinding;
}

interface Props {
  initialDisplayName: string;
  initialGenre: string;
  initialBindings: ActionBinding[];
  busy: boolean;
  onCancel: () => void;
  onSave: (displayName: string, genre: string, bindings: ActionBinding[]) => void;
}

const GENRES = [
  { value: 'fps', label: 'FPS' },
  { value: 'moba', label: 'MOBA' },
  { value: 'sandbox', label: '沙盒 / 建造' },
  { value: 'casual', label: '休闲 / 桌游' },
  { value: 'other', label: '其他' }
];

export function ManualKeybindModal({
  initialDisplayName,
  initialGenre,
  initialBindings,
  busy,
  onCancel,
  onSave
}: Props) {
  const [displayName, setDisplayName] = useState(initialDisplayName);
  const [genre, setGenre] = useState(initialGenre || 'other');
  const [rows, setRows] = useState<EditorRow[]>(() =>
    initialBindings.map((binding, i) => ({ key: `b-${i}-${binding.actionId}`, binding: { ...binding } }))
  );

  useEffect(() => {
    setDisplayName(initialDisplayName);
    setGenre(initialGenre || 'other');
    setRows(initialBindings.map((binding, i) => ({
      key: `b-${i}-${binding.actionId}`,
      binding: { ...binding }
    })));
  }, [initialDisplayName, initialGenre, initialBindings]);

  const updateRow = (index: number, patch: Partial<ActionBinding>) => {
    setRows(prev => prev.map((row, i) => (
      i === index ? { ...row, binding: { ...row.binding, ...patch } } : row
    )));
  };

  const removeRow = (index: number) => {
    setRows(prev => prev.filter((_, i) => i !== index));
  };

  const addRow = () => {
    const next = rows.length + 1;
    setRows(prev => [
      ...prev,
      {
        key: `new-${Date.now()}-${next}`,
        binding: {
          actionId: `custom_${next}`,
          label: '新动作',
          category: 'other',
          tokens: [],
          modifiers: [],
          scope: null,
          isDefault: false
        }
      }
    ]);
  };

  return (
    <div className="game-modal-backdrop" role="presentation" onMouseDown={(e) => {
      if (e.target === e.currentTarget && !busy) onCancel();
    }}>
      <div className="game-modal" role="dialog" aria-modal="true" aria-label="手动编辑游戏键位">
        <div className="game-modal-head">
          <div>
            <div className="game-modal-title">手动编辑键位</div>
            <div className="game-modal-sub">仅保存映射，不写入任何游戏配置文件</div>
          </div>
          <button className="game-modal-close" type="button" onClick={onCancel} disabled={busy} aria-label="关闭">×</button>
        </div>
        <div className="game-modal-meta">
          <label>
            <span>显示名称</span>
            <input value={displayName} onChange={(e) => setDisplayName(e.target.value)} maxLength={80} />
          </label>
          <label>
            <span>游戏类型</span>
            <select value={genre} onChange={(e) => setGenre(e.target.value)}>
              {GENRES.map(g => <option key={g.value} value={g.value}>{g.label}</option>)}
            </select>
          </label>
        </div>
        <div className="game-modal-list">
          <div className="game-modal-row game-modal-row-head">
            <span>动作标识</span>
            <span>中文标签</span>
            <span>语义分类</span>
            <span>绑定按键</span>
            <span />
          </div>
          {rows.map((row, i) => {
            const primary: number | null = row.binding.tokens.length ? row.binding.tokens[0] : null;
            return (
              <div className="game-modal-row" key={row.key}>
                <input
                  className="mono"
                  value={row.binding.actionId}
                  onChange={(e) => updateRow(i, { actionId: e.target.value })}
                  maxLength={96}
                  title={row.binding.actionId}
                />
                <input
                  value={row.binding.label}
                  onChange={(e) => updateRow(i, { label: e.target.value })}
                  maxLength={60}
                />
                <select
                  value={row.binding.category}
                  onChange={(e) => updateRow(i, { category: e.target.value as ActionCategory })}
                >
                  {CATEGORY_OPTIONS.map(c => (
                    <option key={c.value} value={c.value}>{CATEGORY_LABELS[c.value]}</option>
                  ))}
                </select>
                <select
                  value={primary === null ? '' : String(primary)}
                  onChange={(e) => updateRow(i, {
                    tokens: e.target.value === '' ? [] : [Number(e.target.value)],
                    isDefault: false
                  })}
                >
                  <option value="">未绑定</option>
                  {Array.from(new Set(TOKEN_OPTIONS.map(o => o.group))).map(group => (
                    <optgroup label={group} key={group}>
                      {TOKEN_OPTIONS.filter(o => o.group === group).map(o => (
                        <option key={o.value} value={o.value}>{o.label}</option>
                      ))}
                    </optgroup>
                  ))}
                </select>
                <button className="tbtn" type="button" onClick={() => removeRow(i)} title="删除该动作">
                  删除
                </button>
              </div>
            );
          })}
        </div>
        <div className="game-modal-foot">
          <button className="tbtn" type="button" onClick={addRow} disabled={busy}>＋ 添加动作</button>
          <div className="game-modal-foot-spacer" />
          <span className="game-modal-token-preview">
            {rows.length} 个动作 · 物理键 {rows.reduce((n, r) => n + r.binding.tokens.filter(t => t < 104).length, 0)} 个
          </span>
          <button className="tbtn" type="button" onClick={onCancel} disabled={busy}>取消</button>
          <button
            className="tbtn is-primary"
            type="button"
            disabled={busy}
            onClick={() => onSave(
              displayName.trim() || initialDisplayName,
              genre,
              rows
                .filter(r => r.binding.actionId.trim())
                .map(r => ({
                  ...r.binding,
                  actionId: r.binding.actionId.trim(),
                  label: r.binding.label.trim() || r.binding.actionId.trim(),
                  isDefault: false
                }))
            )}
          >
            {busy ? '保存中…' : '保存手动覆写'}
          </button>
        </div>
      </div>
    </div>
  );
}
