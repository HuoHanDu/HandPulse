//! 各游戏解析器与默认值合并。
//!
//! 每个解析器模块都暴露"纯文本 → 绑定"的函数（用于单测/自定义输入）以及一个
//! `pub(crate) fn discover(...)` 发现函数（读取本地文件并组装 [`crate::model::GameProfile`]）。
//! 所有读取都是只读、有大小上限的；不会写入游戏文件，也不会发起网络请求。

pub mod apex;
pub mod cs2;
pub mod lol;
pub mod minecraft;
pub mod preset;
pub mod valorant;

use crate::model::{ActionBinding, ActionCategory, TokenId};

/// 合并默认绑定与覆盖绑定。
///
/// 规则：
/// - 以 `defaults` 的顺序和内容为基底；
/// - `overrides` 中每条按 `action_id` 覆盖：**原地替换**（保持原顺序与位置）；
/// - 显式未绑定：`tokens` 为空的覆盖条目表示"清空该动作的按键"，合并结果保留该条目、
///   `tokens` 与 `modifiers` 均为空、`is_default = false`（不丢弃条目，也不回退到默认键）；
/// - 覆盖条目的 `label` 为空时沿用默认条目的 `label`；`category` 以覆盖条目为准；
/// - `overrides` 中 `defaults` 没有的 `action_id` 追加到末尾；同一 `action_id` 的多个覆盖后者生效；
/// - `tokens`/`modifiers` 内的重复项会被去掉（保持首次出现顺序）。
pub fn merge_bindings(
    defaults: &[ActionBinding],
    overrides: &[ActionBinding],
) -> Vec<ActionBinding> {
    let mut out: Vec<ActionBinding> = defaults.to_vec();
    for over in overrides {
        let mut merged = over.clone();
        merged.tokens = dedupe_tokens(&merged.tokens);
        merged.modifiers = dedupe_tokens(&merged.modifiers);
        if merged.tokens.is_empty() {
            merged.modifiers.clear();
            merged.is_default = false;
        }
        if merged.label.trim().is_empty() {
            merged.label = defaults
                .iter()
                .find(|d| d.action_id == over.action_id)
                .map(|d| d.label.clone())
                .unwrap_or_default();
        }
        match out.iter_mut().find(|b| b.action_id == over.action_id) {
            Some(existing) => {
                if merged.label.trim().is_empty() {
                    merged.label = existing.label.clone();
                }
                *existing = merged;
            }
            None => out.push(merged),
        }
    }
    out
}

/// 构造一条绑定（内部辅助）。
pub(crate) fn make_binding(
    action_id: impl Into<String>,
    label: impl Into<String>,
    category: ActionCategory,
    tokens: Vec<TokenId>,
    modifiers: Vec<TokenId>,
    scope: Option<String>,
    is_default: bool,
) -> ActionBinding {
    let tokens = dedupe_tokens(&tokens);
    let modifiers = if tokens.is_empty() {
        Vec::new()
    } else {
        dedupe_tokens(&modifiers)
    };
    ActionBinding {
        action_id: action_id.into(),
        label: label.into(),
        category,
        tokens,
        modifiers,
        scope: scope.filter(|s| !s.trim().is_empty()),
        is_default,
    }
}

pub(crate) fn dedupe_tokens(tokens: &[TokenId]) -> Vec<TokenId> {
    let mut out = Vec::with_capacity(tokens.len());
    for &t in tokens {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

pub(crate) fn push_warning(warnings: &mut Vec<String>, msg: impl Into<String>) {
    let msg = msg.into();
    if !msg.is_empty() && !warnings.contains(&msg) {
        warnings.push(msg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(
        action_id: &str,
        label: &str,
        category: ActionCategory,
        tokens: &[TokenId],
    ) -> ActionBinding {
        ActionBinding::new(action_id, label, category, tokens.to_vec())
    }

    #[test]
    fn override_replaces_in_place_and_appends_new_actions() {
        let defaults = vec![
            binding("forward", "前进", ActionCategory::MoveForward, &[35]),
            binding("jump", "跳跃", ActionCategory::Jump, &[79]),
            binding("fire", "开火", ActionCategory::PrimaryFire, &[104]),
        ];
        let overrides = vec![
            ActionBinding::new("jump", "跳跃", ActionCategory::Jump, vec![0]).with_default(false),
            binding("extra", "额外动作", ActionCategory::Other, &[51]),
        ];
        let merged = merge_bindings(&defaults, &overrides);
        assert_eq!(merged.len(), 4);
        // 原地替换，顺序保持
        assert_eq!(
            merged
                .iter()
                .map(|b| b.action_id.as_str())
                .collect::<Vec<_>>(),
            vec!["forward", "jump", "fire", "extra"]
        );
        assert_eq!(merged[1].tokens, vec![0]);
        assert!(!merged[1].is_default);
        // 未被覆盖的保持原样
        assert_eq!(merged[0], defaults[0]);
        assert_eq!(merged[2], defaults[2]);
    }

    #[test]
    fn explicit_unbound_clears_tokens_but_keeps_entry() {
        let defaults = vec![
            binding("spell1", "技能 1", ActionCategory::Skill1, &[34]),
            binding("jump", "跳跃", ActionCategory::Jump, &[79]),
        ];
        let overrides = vec![
            // 显式未绑定：空 tokens；即便调用方误标 is_default=true 也强制为 false
            ActionBinding::new("spell1", "", ActionCategory::Skill1, vec![])
                .with_modifiers(vec![76])
                .with_default(true),
        ];
        let merged = merge_bindings(&defaults, &overrides);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].action_id, "spell1");
        assert_eq!(merged[0].label, "技能 1", "空 label 回退到默认 label");
        assert!(merged[0].tokens.is_empty());
        assert!(merged[0].modifiers.is_empty());
        assert!(!merged[0].is_default);
        // 没有被覆盖的动作仍在
        assert_eq!(merged[1], defaults[1]);
    }

    #[test]
    fn last_override_wins_and_duplicate_tokens_are_removed() {
        let defaults = vec![binding("jump", "跳跃", ActionCategory::Jump, &[79])];
        let overrides = vec![
            ActionBinding::new("jump", "跳跃 A", ActionCategory::Jump, vec![35, 35])
                .with_default(false),
            ActionBinding::new("jump", "跳跃 B", ActionCategory::Jump, vec![32, 32, 33])
                .with_default(false),
        ];
        let merged = merge_bindings(&defaults, &overrides);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].label, "跳跃 B");
        assert_eq!(merged[0].tokens, vec![32, 33]);
    }

    #[test]
    fn modifiers_and_scope_are_carried_from_override() {
        let defaults = vec![binding(
            "attack",
            "攻击",
            ActionCategory::PrimaryFire,
            &[104],
        )];
        let overrides = vec![
            ActionBinding::new("attack", "攻击", ActionCategory::PrimaryFire, vec![51])
                .with_modifiers(vec![63])
                .with_scope(Some("Jett".into()))
                .with_default(false),
        ];
        let merged = merge_bindings(&defaults, &overrides);
        assert_eq!(merged[0].tokens, vec![51]);
        assert_eq!(merged[0].modifiers, vec![63]);
        assert_eq!(merged[0].scope.as_deref(), Some("Jett"));
    }

    #[test]
    fn empty_defaults_and_overrides_work() {
        assert!(merge_bindings(&[], &[]).is_empty());
        let merged = merge_bindings(&[], &[binding("x", "X", ActionCategory::Other, &[65])]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].action_id, "x");
    }
}
