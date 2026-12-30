//! Xbox / XInput 手柄适配。
//!
//! 浏览器 Gamepad API 在 WebView2 里不一定拿得到手柄；XInput 是 Windows 自带、
//! 不需要浏览器焦点，轮询结果直接给前端画手柄图。

#![cfg(windows)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
    XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
    XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
    XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XInputGetState,
};

use super::Shared;
use super::snapshot::GamepadState;
use super::{CapturedEvent, RawEvent};

const STICK_DEADZONE: f32 = 0.24;
const TRIGGER_PRESS_THRESHOLD: u8 = 40;
const TRIGGER_RELEASE_THRESHOLD: u8 = 20;
const POLL_INTERVAL_ACTIVE_MS: u64 = 12;
const POLL_INTERVAL_IDLE_MS: u64 = 500;

/// 后台线程维护的会话计数；前端只读，避免页面刷新/切换导致计数丢失。
fn session_counts() -> &'static Mutex<[u64; 17]> {
    static COUNTS: OnceLock<Mutex<[u64; 17]>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new([0; 17]))
}

/// 后台轮询线程发布的最新手柄状态，供 helper 状态线程直接读取，避免重复调 `XInputGetState`。
fn latest_state_slot() -> &'static Mutex<GamepadState> {
    static LATEST: OnceLock<Mutex<GamepadState>> = OnceLock::new();
    LATEST.get_or_init(|| Mutex::new(GamepadState::default()))
}

/// 读取最近一次后台轮询缓存的手柄状态（不触发 `XInputGetState` 系统调用）。
pub fn latest_state() -> GamepadState {
    latest_state_slot()
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default()
}

#[inline]
pub(crate) fn poll_interval_ms(any_connected: bool) -> u64 {
    if any_connected {
        POLL_INTERVAL_ACTIVE_MS
    } else {
        POLL_INTERVAL_IDLE_MS
    }
}

pub fn reset_counts() {
    if let Ok(mut counts) = session_counts().lock() {
        *counts = [0; 17];
    }
    if let Ok(mut latest) = latest_state_slot().lock()
        && latest.connected
    {
        latest.counts = vec![0; 17];
    }
}

/// 摇杆径向死区（约 0.24），避免漂移并按平滑比例重映射至 `[0, 1]`。
fn stick_axes(x: i16, y: i16) -> (f32, f32) {
    let fx = (x as f32 / 32767.0).clamp(-1.0, 1.0);
    let fy = (y as f32 / 32767.0).clamp(-1.0, 1.0);
    let mag = (fx * fx + fy * fy).sqrt();
    if mag < STICK_DEADZONE {
        (0.0, 0.0)
    } else {
        let scaled = ((mag - STICK_DEADZONE) / (1.0 - STICK_DEADZONE)).min(1.0);
        let factor = scaled / mag;
        (
            (fx * factor).clamp(-1.0, 1.0),
            (fy * factor).clamp(-1.0, 1.0),
        )
    }
}

/// 扳机迟滞判定：按下 `> 40`，松开 `< 20`，防止在阈值附近抖动连点。
fn trigger_down(value: u8, prev_down: bool) -> bool {
    if prev_down {
        value >= TRIGGER_RELEASE_THRESHOLD
    } else {
        value > TRIGGER_PRESS_THRESHOLD
    }
}

fn extract_buttons(g: &XINPUT_GAMEPAD, prev: &[bool; 17]) -> [bool; 17] {
    [
        g.wButtons.contains(XINPUT_GAMEPAD_A),
        g.wButtons.contains(XINPUT_GAMEPAD_B),
        g.wButtons.contains(XINPUT_GAMEPAD_X),
        g.wButtons.contains(XINPUT_GAMEPAD_Y),
        g.wButtons.contains(XINPUT_GAMEPAD_LEFT_SHOULDER),
        g.wButtons.contains(XINPUT_GAMEPAD_RIGHT_SHOULDER),
        trigger_down(g.bLeftTrigger, prev[6]),
        trigger_down(g.bRightTrigger, prev[7]),
        g.wButtons.contains(XINPUT_GAMEPAD_BACK),
        g.wButtons.contains(XINPUT_GAMEPAD_START),
        g.wButtons.contains(XINPUT_GAMEPAD_LEFT_THUMB),
        g.wButtons.contains(XINPUT_GAMEPAD_RIGHT_THUMB),
        g.wButtons.contains(XINPUT_GAMEPAD_DPAD_UP),
        g.wButtons.contains(XINPUT_GAMEPAD_DPAD_DOWN),
        g.wButtons.contains(XINPUT_GAMEPAD_DPAD_LEFT),
        g.wButtons.contains(XINPUT_GAMEPAD_DPAD_RIGHT),
        // XInput 不提供 Guide/Home 键状态；保留位，前端不点亮。
        false,
    ]
}

/// 返回第一个已连接手柄；没有则 connected=false。
pub fn poll() -> GamepadState {
    for index in 0..4u32 {
        let mut raw = XINPUT_STATE::default();
        let rc = unsafe { XInputGetState(index, &mut raw) };
        if rc != 0 {
            continue;
        }
        let g = raw.Gamepad;
        let buttons = extract_buttons(&g, &[false; 17]).to_vec();
        let (lx, ly) = stick_axes(g.sThumbLX, g.sThumbLY);
        let (rx, ry) = stick_axes(g.sThumbRX, g.sThumbRY);
        return GamepadState {
            connected: true,
            index,
            buttons,
            axes: vec![lx, ly, rx, ry],
            triggers: vec![
                g.bLeftTrigger as f32 / 255.0,
                g.bRightTrigger as f32 / 255.0,
            ],
            counts: session_counts()
                .lock()
                .map(|counts| counts.to_vec())
                .unwrap_or_default(),
        };
    }
    GamepadState::default()
}

/// 后台轮询按键沿，写入 aggregator 当前桶；不依赖窗口焦点。
///
/// 无手柄连接时自动退避至 500ms（2 Hz）；一旦检测到任意手柄连接立刻恢复 12ms（83 Hz）。
pub fn run(shared: Arc<Shared>, tx: crossbeam_channel::Sender<CapturedEvent>) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut previous = [[false; 17]; 4];
    loop {
        if shared.shutdown_request.load(Ordering::Relaxed) {
            break;
        }
        let paused = shared.paused.load(Ordering::Relaxed);
        let sensitive = super::foreground::is_sensitive_foreground();
        let mut any_connected = false;
        let mut first_state: Option<GamepadState> = None;
        for slot in 0..4u32 {
            let mut raw = XINPUT_STATE::default();
            let rc = unsafe { XInputGetState(slot, &mut raw) };
            if rc != 0 {
                previous[slot as usize] = [false; 17];
                continue;
            }
            any_connected = true;
            let current = extract_buttons(&raw.Gamepad, &previous[slot as usize]);
            if !paused && !sensitive {
                for (i, (&down, &was_down)) in current
                    .iter()
                    .zip(previous[slot as usize].iter())
                    .enumerate()
                {
                    if down && !was_down {
                        if let Ok(mut counts) = session_counts().lock() {
                            counts[i] = counts[i].saturating_add(1);
                        }
                        let _ = tx.try_send(CapturedEvent::with_app(
                            RawEvent::PadButton {
                                index: i as u8,
                                at: Instant::now(),
                            },
                            false,
                            super::foreground::current_app_id(),
                        ));
                    }
                }
            }
            if first_state.is_none() {
                let g = raw.Gamepad;
                let (lx, ly) = stick_axes(g.sThumbLX, g.sThumbLY);
                let (rx, ry) = stick_axes(g.sThumbRX, g.sThumbRY);
                first_state = Some(GamepadState {
                    connected: true,
                    index: slot,
                    buttons: current.to_vec(),
                    axes: vec![lx, ly, rx, ry],
                    triggers: vec![
                        g.bLeftTrigger as f32 / 255.0,
                        g.bRightTrigger as f32 / 255.0,
                    ],
                    counts: session_counts()
                        .lock()
                        .map(|counts| counts.to_vec())
                        .unwrap_or_default(),
                });
            }
            previous[slot as usize] = current;
        }
        if let Ok(mut slot) = latest_state_slot().lock() {
            *slot = first_state.unwrap_or_default();
        }
        std::thread::sleep(Duration::from_millis(poll_interval_ms(any_connected)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_poll_interval_backs_off_when_idle() {
        assert_eq!(poll_interval_ms(true), POLL_INTERVAL_ACTIVE_MS);
        assert_eq!(poll_interval_ms(false), POLL_INTERVAL_IDLE_MS);
        assert!(poll_interval_ms(false) >= 500);
    }

    #[test]
    fn latest_state_defaults_disconnected_and_reset_clears_counts() {
        if let Ok(mut slot) = latest_state_slot().lock() {
            *slot = GamepadState {
                connected: true,
                index: 0,
                buttons: vec![false; 17],
                axes: vec![0.0; 4],
                triggers: vec![0.0; 2],
                counts: vec![5; 17],
            };
        }
        reset_counts();
        let state = latest_state();
        assert!(state.connected);
        assert_eq!(state.counts, vec![0; 17]);
        // 恢复默认状态，避免污染同进程其他测试。
        if let Ok(mut slot) = latest_state_slot().lock() {
            *slot = GamepadState::default();
        }
        assert!(!latest_state().connected);
    }
}
