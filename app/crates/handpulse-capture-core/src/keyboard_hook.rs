//! 全局低级键盘钩子：桌面层物理键采集。
//!
//! 游戏全屏或独占输入时，后台 Raw Input 可能收不到键盘；WH_KEYBOARD_LL
//! 在桌面层仍能拿到物理键。当本钩子活跃时，Raw Input 跳过键盘事件，避免双源竞态。

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crossbeam_channel::Sender;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, KBDLLHOOKSTRUCT, MSG, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};

use super::keymap::Keymap;
use super::{CapturedEvent, RawEvent, Shared};

const LLKHF_EXTENDED: u32 = 0x01;
const VK_PAUSE: u32 = 0x13;
const VK_NUMLOCK: u32 = 0x90;
const VK_PACKET: u32 = 0xE7;

static HOOK_TX: OnceLock<Sender<CapturedEvent>> = OnceLock::new();
static KEYMAP: OnceLock<Arc<Keymap>> = OnceLock::new();
static HOOK_SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let data = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
        let up = matches!(msg, WM_KEYUP | WM_SYSKEYUP);
        if (down || up) && data.scanCode != 0 && data.vkCode != VK_PACKET {
            let at = Instant::now();
            // WH_KEYBOARD_LL 对 NumLock / Pause 的 LLKHF_EXTENDED 标志与 qwerty-104.json 相反，
            // 按虚拟键码显式规范化。
            let (scan, extended) = match data.vkCode {
                VK_NUMLOCK => (0x45u16, false),
                VK_PAUSE => (0x45u16, true),
                _ => (
                    data.scanCode.min(u16::MAX as u32) as u16,
                    data.flags.0 & LLKHF_EXTENDED != 0,
                ),
            };
            let key_id = KEYMAP.get().and_then(|km| km.id_for(scan, extended));
            if let Some(tx) = HOOK_TX.get() {
                let blocked = HOOK_SHARED
                    .get()
                    .is_some_and(|shared| shared.input_blocked());
                let app_id = if blocked {
                    0
                } else {
                    super::foreground::current_app_id()
                };
                let _ = tx.try_send(CapturedEvent::with_app(
                    RawEvent::Key {
                        key_id,
                        down,
                        at,
                        unmapped: key_id.is_none().then_some(scan),
                    },
                    blocked,
                    app_id,
                ));
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub fn run(shared: Arc<Shared>, tx: Sender<CapturedEvent>, keymap: Arc<Keymap>) {
    let _ = KEYMAP.set(keymap);
    let _ = HOOK_TX.set(tx);
    let _ = HOOK_SHARED.set(shared);
    let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) } {
        Ok(hook) => hook,
        Err(err) => {
            eprintln!("[handpulse] 键盘低级钩子安装失败，继续使用 Raw Input: {err}");
            return;
        }
    };
    ACTIVE.store(true, Ordering::Relaxed);
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = unsafe { UnhookWindowsHookEx(hook) };
    ACTIVE.store(false, Ordering::Relaxed);
}
