//! 模拟输入：Phase 2 的端到端测试 / `--simulate` 手动演示用。
//!
//! 走的是和真实采集完全相同的 `Aggregator` 与 sink，只是把 `RawEvent` 的来源换成脚本，
//! 因此可以用它验证「事件 → 桶/实时帧 → 管道 → 客户端」整条链路。

use std::time::Instant;

use handpulse_capture_core::{MouseBtn, RawEvent, keymap};

#[derive(Clone, Copy, Debug)]
pub struct ScriptedStep {
    /// 相对上一步的等待时间。
    pub delay_ms: u64,
    pub event: SimEvent,
}

#[derive(Clone, Copy, Debug)]
pub enum SimEvent {
    Key { key_id: u16, down: bool },
    Button { button: MouseBtn, down: bool },
    Wheel { delta: i16 },
    Move { dx: i32, dy: i32 },
}

impl SimEvent {
    pub fn to_raw(self) -> RawEvent {
        let at = Instant::now();
        match self {
            Self::Key { key_id, down } => RawEvent::Key {
                key_id: Some(key_id),
                down,
                at,
                unmapped: None,
            },
            Self::Button { button, down } => RawEvent::Button {
                btn: button,
                down,
                at,
            },
            Self::Wheel { delta } => RawEvent::Wheel { delta, at },
            Self::Move { dx, dy } => RawEvent::Move {
                dx,
                dy,
                at,
                cursor: None,
            },
        }
    }
}

/// 演示脚本：约 1.5 秒，含键盘按下/抬起、点击、滚轮与移动。
pub fn demo_script() -> Vec<ScriptedStep> {
    let km = keymap::load();
    let key = |scan: u16| km.id_for(scan, false).unwrap_or(0);
    let (w, a, s, d) = (key(0x11), key(0x1e), key(0x1f), key(0x20));
    let mut steps = Vec::new();
    for id in [w, a, s, d] {
        steps.push(ScriptedStep {
            delay_ms: 80,
            event: SimEvent::Key {
                key_id: id,
                down: true,
            },
        });
        steps.push(ScriptedStep {
            delay_ms: 60,
            event: SimEvent::Key {
                key_id: id,
                down: false,
            },
        });
    }
    for _ in 0..3 {
        steps.push(ScriptedStep {
            delay_ms: 100,
            event: SimEvent::Button {
                button: MouseBtn::Left,
                down: true,
            },
        });
        steps.push(ScriptedStep {
            delay_ms: 40,
            event: SimEvent::Button {
                button: MouseBtn::Left,
                down: false,
            },
        });
    }
    steps.push(ScriptedStep {
        delay_ms: 60,
        event: SimEvent::Wheel { delta: 120 },
    });
    steps.push(ScriptedStep {
        delay_ms: 60,
        event: SimEvent::Wheel { delta: -120 },
    });
    for i in 0..6 {
        steps.push(ScriptedStep {
            delay_ms: 50,
            event: SimEvent::Move {
                dx: 12 * i + 4,
                dy: 8 * i + 2,
            },
        });
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_script_covers_all_event_kinds() {
        let script = demo_script();
        assert!(script.len() >= 20);
        assert!(
            script
                .iter()
                .any(|s| matches!(s.event, SimEvent::Key { .. }))
        );
        assert!(
            script
                .iter()
                .any(|s| matches!(s.event, SimEvent::Button { .. }))
        );
        assert!(
            script
                .iter()
                .any(|s| matches!(s.event, SimEvent::Wheel { .. }))
        );
        assert!(
            script
                .iter()
                .any(|s| matches!(s.event, SimEvent::Move { .. }))
        );
        // 键盘事件必须映射到有效 key_id（0 是合法的 W 键 id，但这里用 104 键表校验非越界）
        for step in &script {
            if let SimEvent::Key { key_id, .. } = step.event {
                assert!((key_id as usize) < 104);
            }
        }
    }
}
