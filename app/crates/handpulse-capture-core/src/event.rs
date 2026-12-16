//! 采集事件：Raw Input / 钩子 / 手柄线程 → Aggregator 线程的输入类型。
//!
//! 体积小、只带 `Instant`，不带任何字符串；不记录输入内容。

use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseBtn {
    Left,
    Right,
    Middle,
    Side1,
    Side2,
}

/// Raw Input 线程 → Aggregator 线程的事件。体积小、只带 Instant，不带任何字符串。
#[derive(Clone, Copy, Debug)]
pub enum RawEvent {
    Key {
        key_id: Option<u16>,
        down: bool,
        at: Instant,
        unmapped: Option<u16>,
    },
    Button {
        btn: MouseBtn,
        down: bool,
        at: Instant,
    },
    Wheel {
        delta: i16,
        at: Instant,
    },
    Move {
        dx: i32,
        dy: i32,
        at: Instant,
        /// 在 Raw Input 线程到达瞬间顺带采好的光标物理坐标（仅轨迹开启且满 8ms 时填充），
        /// 避免低优 Aggregator 线程在系统/GPU 卡顿延迟消费时用过期的 GetCursorPos 丢失中间轨迹。
        cursor: Option<(i32, i32)>,
    },
    /// 绝对坐标/虚拟桌面鼠标的移动包：M2 只承诺主屏相对坐标，直接跳过并计数。
    AbsoluteMove {
        at: Instant,
    },
    /// XInput 手柄按键按下沿；标准 17 键索引。
    PadButton {
        index: u8,
        at: Instant,
    },
}

/// 当前 unix 毫秒时间戳；采集线程与快照共享同一时钟口径。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
