import type { GameProfileCandidate, GameProfileSnapshot } from '../ipc/types';
import {
  buildSemanticRanking,
  computeSemanticDiagnostics,
  formatProfileTime,
  sourceLabel,
  tokenLabel
} from './gameSemantics';
import type { KeyStat } from '../ipc/types';

interface BarProps {
  profile: GameProfileSnapshot | null;
  candidates: GameProfileCandidate[];
  busy: boolean;
  error: string | null;
  onRefresh: () => void;
  onSelectInstance: (label: string) => void;
  onEdit: () => void;
}

export function GameProfileBar({
  profile,
  candidates,
  busy,
  error,
  onRefresh,
  onSelectInstance,
  onEdit
}: BarProps) {
  if (!profile) {
    return (
      <div className="game-profile-bar is-empty">
        <div className="game-profile-main">
          <span className="game-profile-kicker">游戏键位配置</span>
          <span className="game-profile-name">未识别到游戏键位配置</span>
          <span className="game-profile-meta">
            {error ? `读取失败：${error}` : '当前应用按普通应用展示；可手动编辑键位'}
          </span>
        </div>
        <div className="game-profile-actions">
          <button className="tbtn" type="button" onClick={onRefresh} disabled={busy}>
            {busy ? '读取中…' : '重新读取'}
          </button>
          <button className="tbtn" type="button" onClick={onEdit} disabled={busy}>
            手动编辑键位
          </button>
        </div>
      </div>
    );
  }

  const hasWarning = profile.warnings.length > 0;
  const canSwitch = candidates.length > 1 || (candidates.length === 1 && candidates[0].instanceLabel !== profile.instanceLabel);
  return (
    <div className="game-profile-bar" aria-label="游戏键位配置">
      <div className="game-profile-main">
        <div className="game-profile-title-row">
          <span className="game-profile-kicker">游戏键位配置</span>
          <b className="game-profile-name">{profile.displayName || profile.gameId}</b>
          <span className={`game-source-badge is-${profile.sourceType}`}>{sourceLabel(profile.sourceType)}</span>
          {profile.instanceLabel && (
            <span className="game-profile-instance mono">{profile.instanceLabel}</span>
          )}
        </div>
        <div className="game-profile-meta">
          <span>同步 {formatProfileTime(profile.capturedAt)}</span>
          {profile.fileMtimeTs != null && <span>文件 {formatProfileTime(profile.fileMtimeTs)}</span>}
          {profile.configPath && <span title={profile.configPath}>{profile.configPath}</span>}
          {hasWarning && (
            <details className="game-warnings">
              <summary>{profile.warnings.length} 条提示</summary>
              <ul>
                {profile.warnings.map((w, i) => <li key={i}>{w}</li>)}
              </ul>
            </details>
          )}
        </div>
        {error && <div className="game-profile-error">读取失败：{error}</div>}
      </div>
      <div className="game-profile-actions">
        {canSwitch && (
          <label className="game-instance-picker">
            <span>整合包 / 实例</span>
            <select
              value={profile.instanceLabel}
              disabled={busy}
              onChange={(e) => onSelectInstance(e.target.value)}
            >
              {candidates.map(c => (
                <option key={c.instanceLabel || c.configPath} value={c.instanceLabel}>
                  {c.instanceLabel || c.displayName}
                </option>
              ))}
            </select>
          </label>
        )}
        <button className="tbtn" type="button" onClick={onRefresh} disabled={busy}>
          {busy ? '读取中…' : '重新读取'}
        </button>
        <button className="tbtn" type="button" onClick={onEdit} disabled={busy}>
          手动编辑键位
        </button>
      </div>
    </div>
  );
}

interface DiagnosticsProps {
  profile: GameProfileSnapshot;
  keyStats: KeyStat[];
  totalKeys: number;
}

export function GameSemanticDiagnostics({ profile, keyStats, totalKeys }: DiagnosticsProps) {
  const { coldKeys, suspectedHotkeys } = computeSemanticDiagnostics(
    profile.bindings,
    keyStats,
    totalKeys
  );
  const ranking = buildSemanticRanking(profile.bindings, keyStats, totalKeys);
  return (
    <section className="app-card game-diagnostics-card" aria-label="键位语义诊断">
      <div className="game-diagnostics-head">
        <div>
          <div className="app-kicker">键位语义诊断</div>
          <div className="game-diagnostics-sub">
            基于「{profile.displayName}」当前配置与选定时间范围按键次数
          </div>
        </div>
        <span className="game-diagnostics-tag mono">
          {sourceLabel(profile.sourceType)} · {profile.bindings.length} 个动作
        </span>
      </div>
      <div className="game-diagnostics-grid">
        <div className="game-diagnostic-col">
          <div className="game-diagnostic-title">冷键提示</div>
          {coldKeys.length ? (
            <div className="game-diagnostic-list">
              {coldKeys.map(item => (
                <div className="game-diagnostic-row" key={`${item.actionId}:${item.keyLabel}`}>
                  <span className="game-diagnostic-key mono">{item.keyLabel}</span>
                  <span className="game-diagnostic-label">{item.actionLabel}</span>
                  <em className="mono">
                    {item.count === 0 ? '未使用' : `${item.count} 次 · ${(item.ratio * 100).toFixed(1)}%`}
                  </em>
                </div>
              ))}
            </div>
          ) : (
            <div className="app-empty-line">当前核心动作均有使用，无明显冷键。</div>
          )}
        </div>
        <div className="game-diagnostic-col">
          <div className="game-diagnostic-title">疑似误触热点</div>
          {suspectedHotkeys.length ? (
            <div className="game-diagnostic-list">
              {suspectedHotkeys.map(item => (
                <div className="game-diagnostic-row" key={item.keyId}>
                  <span className="game-diagnostic-key mono">{item.label}</span>
                  <span className="game-diagnostic-label">未绑定动作</span>
                  <em className="mono">
                    {item.count.toLocaleString('en-US')} 次 · {(item.ratio * 100).toFixed(1)}%
                  </em>
                </div>
              ))}
            </div>
          ) : (
            <div className="app-empty-line">当前时段没有明显的高频未绑定键。</div>
          )}
          <div className="game-diagnostic-foot">
            已排除 Win / Alt / Tab / Esc / Enter / Backspace 等系统通用键
          </div>
        </div>
      </div>
      <div className="game-ranking">
        <div className="game-ranking-head">
          <div>
            <div className="game-diagnostic-title">完整键位语义排名</div>
            <div className="game-diagnostic-foot" style={{ marginTop: 0 }}>
              按当前时间范围键盘按压次数排序，包含 WASD 等全部已绑定动作
            </div>
          </div>
          <span className="game-diagnostics-tag mono">{ranking.length} 个已绑定动作</span>
        </div>
        {ranking.length ? (
          <>
            <div className="game-ranking-row game-ranking-row-head">
              <span>键位</span>
              <span>动作</span>
              <span>分类</span>
              <span>次数</span>
              <span>占比</span>
              <span>平均按住</span>
            </div>
            <div className="game-ranking-list" role="table" aria-label="完整键位语义排名">
              {ranking.map((row, index) => (
                <div
                  className="game-ranking-row"
                  role="row"
                  key={`${row.actionId}:${row.keyLabel}:${index}`}
                  title={`${row.actionLabel}（${row.actionId}）${row.scope ? ` · ${row.scope}` : ''}`}
                >
                  <span className="game-diagnostic-key mono">{row.keyLabel}</span>
                  <span className="game-ranking-action">
                    {row.actionLabel}
                    {row.scope && <em className="game-scope-tag">{row.scope}</em>}
                  </span>
                  <span className="game-ranking-cat">{row.categoryLabel}</span>
                  <em className="mono">{row.count === null ? '—' : row.count.toLocaleString('en-US')}</em>
                  <em className="mono">{row.ratio === null ? '—' : `${(row.ratio * 100).toFixed(1)}%`}</em>
                  <em className="mono">{row.holdAvgMs === null ? '—' : `${row.holdAvgMs.toLocaleString('en-US')} ms`}</em>
                </div>
              ))}
            </div>
          </>
        ) : (
          <div className="app-empty-line">当前配置没有已绑定的动作。</div>
        )}
      </div>
    </section>
  );
}

export function formatBindingToken(token: number): string {
  return tokenLabel(token);
}
