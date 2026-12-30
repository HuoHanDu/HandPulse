//! 采集线程编排：Aggregator + 平台输入线程。
//!
//! Phase 1 由主程序在 `CaptureHandle::start` 里调用，仍是单进程；
//! Phase 2 起 helper 的 `main.rs` 会调用同一个入口，主程序不再启动本地采集。
//!
//! 线程失败的处理与基线一致：
//! - Aggregator 启动失败 → 标记采集不可用并放弃后续线程；
//! - Raw Input 启动失败 → 标记采集不可用，但钩子/手柄继续（钩子仍能兜底）；
//! - 键鼠钩子 / 手柄线程启动失败 → 只记 stderr，不影响应用启动。

use std::sync::Arc;

use crossbeam_channel::bounded;

use crate::aggregator;
use crate::event::CapturedEvent;
use crate::keymap;
use crate::sink::BucketSink;
use crate::state::Shared;

/// 启动全部采集线程。返回后线程在后台运行，由 `Shared` 里的请求位控制退出。
pub fn start(shared: Arc<Shared>, bucket_sink: Option<Arc<dyn BucketSink>>) {
    let keymap = Arc::new(keymap::load());

    let (tx, rx) = bounded::<CapturedEvent>(8192);
    let agg_shared = shared.clone();
    let agg_keymap = keymap.clone();
    let agg_sink = bucket_sink;
    if let Err(err) = std::thread::Builder::new()
        .name("hp-aggregator".into())
        .spawn(move || aggregator::run(agg_shared, agg_keymap, rx, agg_sink))
    {
        mark_error(&shared, format!("aggregator 线程启动失败：{err}"));
        return;
    }

    #[cfg(windows)]
    let gamepad_tx = tx.clone();
    #[cfg(windows)]
    let mouse_tx = tx.clone();
    #[cfg(windows)]
    let keyboard_tx = tx.clone();
    #[cfg(windows)]
    {
        use crate::gamepad;
        use crate::keyboard_hook;
        use crate::mouse_hook;
        use crate::windows_raw;

        let hook_shared = shared.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("hp-mouse-hook".into())
            .spawn(move || mouse_hook::run(hook_shared, mouse_tx))
        {
            eprintln!("[handpulse] 鼠标钩子线程启动失败: {err}");
        }
        let keyboard_shared = shared.clone();
        let keyboard_keymap = keymap.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("hp-keyboard-hook".into())
            .spawn(move || keyboard_hook::run(keyboard_shared, keyboard_tx, keyboard_keymap))
        {
            eprintln!("[handpulse] 键盘钩子线程启动失败: {err}");
        }
        let raw_shared = shared.clone();
        let raw_keymap = keymap.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("hp-raw-input".into())
            .spawn(move || windows_raw::run(raw_shared, raw_keymap, tx))
        {
            mark_error(&shared, format!("Raw Input 线程启动失败：{err}"));
        }
        let gp_shared = shared.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("hp-gamepad".into())
            .spawn(move || gamepad::run(gp_shared, gamepad_tx))
        {
            eprintln!("[handpulse] 手柄线程启动失败: {err}");
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (tx, keymap);
        mark_error(&shared, "当前平台不支持采集（仅 Windows）".into());
    }
}

/// 启动失败时同时写 error 与快照，保证 `get_capture_stats` 能立刻显示“采集不可用”。
pub(crate) fn mark_error(shared: &Shared, message: String) {
    *shared.error.lock() = Some(message.clone());
    let mut snapshot = shared.snapshot.lock();
    snapshot.stats.running = false;
    snapshot.stats.error = Some(message);
}
