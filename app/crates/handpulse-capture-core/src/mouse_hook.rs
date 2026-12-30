//! 全局低级鼠标钩子：作为 Raw Input 的按键兜底。
//!
//! 某些游戏（尤其是无边框/独占全屏）会把鼠标输入抓走或屏蔽后台 Raw Input，
//! 但 WH_MOUSE_LL 仍能在桌面层拿到按键。移动仍由 Raw Input 负责，避免重复计数。

#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crossbeam_channel::Sender;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, MSG, MSLLHOOKSTRUCT, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use super::{CapturedEvent, MouseBtn, RawEvent, Shared};

static HOOK_TX: OnceLock<Sender<CapturedEvent>> = OnceLock::new();
static HOOK_SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        // 快路径：WM_MOUSEMOVE（1k~8kHz 占绝大多数）立即放行，避免在 Windows RIT
        // 关键路径上调用 Instant::now()（QPC）或解引用 lparam。
        if msg == WM_MOUSEMOVE {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }
        match msg {
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if let Some(tx) = HOOK_TX.get() {
                    let at = Instant::now();
                    let blocked = HOOK_SHARED
                        .get()
                        .is_some_and(|shared| shared.input_blocked());
                    let app_id = if blocked {
                        0
                    } else {
                        super::foreground::current_app_id()
                    };
                    let send = |ev: RawEvent| {
                        let _ = tx.try_send(CapturedEvent::with_app(ev, blocked, app_id));
                    };
                    match msg {
                        WM_LBUTTONDOWN => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Left,
                                down: true,
                                at,
                            });
                        }
                        WM_LBUTTONUP => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Left,
                                down: false,
                                at,
                            });
                        }
                        WM_RBUTTONDOWN => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Right,
                                down: true,
                                at,
                            });
                        }
                        WM_RBUTTONUP => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Right,
                                down: false,
                                at,
                            });
                        }
                        WM_MBUTTONDOWN => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Middle,
                                down: true,
                                at,
                            });
                        }
                        WM_MBUTTONUP => {
                            send(RawEvent::Button {
                                btn: MouseBtn::Middle,
                                down: false,
                                at,
                            });
                        }
                        WM_XBUTTONDOWN | WM_XBUTTONUP => {
                            let data = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
                            let x = (data.mouseData >> 16) as u16;
                            match (x, msg) {
                                (1, WM_XBUTTONDOWN) => {
                                    send(RawEvent::Button {
                                        btn: MouseBtn::Side1,
                                        down: true,
                                        at,
                                    });
                                }
                                (1, WM_XBUTTONUP) => {
                                    send(RawEvent::Button {
                                        btn: MouseBtn::Side1,
                                        down: false,
                                        at,
                                    });
                                }
                                (2, WM_XBUTTONDOWN) => {
                                    send(RawEvent::Button {
                                        btn: MouseBtn::Side2,
                                        down: true,
                                        at,
                                    });
                                }
                                (2, WM_XBUTTONUP) => {
                                    send(RawEvent::Button {
                                        btn: MouseBtn::Side2,
                                        down: false,
                                        at,
                                    });
                                }
                                _ => {}
                            }
                        }
                        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                            let data = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
                            let delta = ((data.mouseData >> 16) as u16) as i16;
                            send(RawEvent::Wheel { delta, at });
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub fn run(shared: Arc<Shared>, tx: Sender<CapturedEvent>) {
    let _ = HOOK_TX.set(tx);
    let _ = HOOK_SHARED.set(shared);
    let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) } {
        Ok(hook) => hook,
        Err(err) => {
            eprintln!("[handpulse] 鼠标低级钩子安装失败，继续使用 Raw Input: {err}");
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
