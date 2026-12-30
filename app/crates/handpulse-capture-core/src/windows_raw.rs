//! Windows Raw Input：消息专用窗口 + 后台输入监听。
//!
//! 只做解析与转发：不碰磁盘、不碰 UI、不记录输入内容。
//! 失败（窗口创建 / 注册设备）写入 `Shared::error`，应用仍能启动，设置页会显示“采集不可用”。

#![cfg(windows)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, WPARAM,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RAWKEYBOARD, RAWMOUSE, RID_INPUT, RIDEV_DEVNOTIFY,
    RIDEV_INPUTSINK, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId, MSG,
    PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, TranslateMessage, WINDOW_STYLE,
    WM_DISPLAYCHANGE, WM_ENDSESSION, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WM_QUERYENDSESSION,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
use windows::core::w;

use super::keymap::Keymap;
use super::{CapturedEvent, MouseBtn, RawEvent, Shared};

const RI_KEY_BREAK: u16 = 0x01;
const RI_KEY_E0: u16 = 0x02;
const RI_KEY_E1: u16 = 0x04;

const VK_PAUSE: u16 = 0x13;
const VK_NUMLOCK: u16 = 0x90;
const VK_FAKE: u16 = 0xFF;

const RI_MOUSE_LEFT_BUTTON_DOWN: u16 = 0x0001;
const RI_MOUSE_LEFT_BUTTON_UP: u16 = 0x0002;
const RI_MOUSE_RIGHT_BUTTON_DOWN: u16 = 0x0004;
const RI_MOUSE_RIGHT_BUTTON_UP: u16 = 0x0008;
const RI_MOUSE_MIDDLE_BUTTON_DOWN: u16 = 0x0010;
const RI_MOUSE_MIDDLE_BUTTON_UP: u16 = 0x0020;
const RI_MOUSE_BUTTON_4_DOWN: u16 = 0x0040;
const RI_MOUSE_BUTTON_4_UP: u16 = 0x0080;
const RI_MOUSE_BUTTON_5_DOWN: u16 = 0x0100;
const RI_MOUSE_BUTTON_5_UP: u16 = 0x0200;
const RI_MOUSE_WHEEL: u16 = 0x0400;
const RI_MOUSE_HWHEEL: u16 = 0x0800;

fn raw_shared() -> &'static Mutex<Option<Arc<Shared>>> {
    static SLOT: OnceLock<Mutex<Option<Arc<Shared>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// 通知 Raw Input 消息循环在下次处理绝对坐标鼠标前重置原点（无锁，仅用于显示器/设备变更）。
static ABS_ORIGIN_RESET_PENDING: AtomicBool = AtomicBool::new(false);

/// 虚拟桌面与主屏分辨率无锁缓存；在 `WM_DISPLAYCHANGE` / 重新注册时失效，
/// 消除 `cursor_grid()` 每 50ms 的 4× `GetSystemMetrics` 系统调用。
static METRICS_VALID: AtomicBool = AtomicBool::new(false);
static METRICS_VX: AtomicI32 = AtomicI32::new(0);
static METRICS_VY: AtomicI32 = AtomicI32::new(0);
static METRICS_VW: AtomicI32 = AtomicI32::new(0);
static METRICS_VH: AtomicI32 = AtomicI32::new(0);
static METRICS_SW: AtomicI32 = AtomicI32::new(0);
static METRICS_SH: AtomicI32 = AtomicI32::new(0);

/// 诊断计数：收到的 `WM_INPUT_DEVICE_CHANGE` 通知数（只读，不参与逻辑）。
static DEVICE_CHANGE_NOTIFICATIONS: AtomicU64 = AtomicU64::new(0);

/// 窗口消息对应的处理策略。
///
/// 关键约束：`WM_INPUT_DEVICE_CHANGE` **绝不能**同步调用 `register()`。
/// `RIDEV_DEVNOTIFY` 注册本身会为现有设备产生一批 `WM_INPUT_DEVICE_CHANGE`，
/// 在处理器里再次注册会形成自激消息循环（空载 60% 单核）。
/// Raw Input 注册对后续热插拔设备持续生效，设备变更只需重置绝对坐标原点/缓存。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChangeAction {
    /// 显示器变化：失效分辨率缓存并重新注册一次（注册产生的设备通知不会再触发注册）。
    Reregister,
    /// 设备变化：只重置绝对坐标原点与分辨率缓存，不重新注册。
    ResetOriginOnly,
}

fn change_action(msg: u32) -> Option<ChangeAction> {
    if msg == WM_DISPLAYCHANGE {
        Some(ChangeAction::Reregister)
    } else if msg == WM_INPUT_DEVICE_CHANGE {
        Some(ChangeAction::ResetOriginOnly)
    } else {
        None
    }
}

/// 诊断：累计收到的设备变更通知数（用于确认消息循环能排空、没有自激）。
pub fn device_change_notifications() -> u64 {
    DEVICE_CHANGE_NOTIFICATIONS.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn invalidate_display_metrics() {
    METRICS_VALID.store(false, Ordering::Release);
}

fn ensure_display_metrics() {
    if METRICS_VALID.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        METRICS_VX.store(GetSystemMetrics(SM_XVIRTUALSCREEN), Ordering::Relaxed);
        METRICS_VY.store(GetSystemMetrics(SM_YVIRTUALSCREEN), Ordering::Relaxed);
        METRICS_VW.store(GetSystemMetrics(SM_CXVIRTUALSCREEN), Ordering::Relaxed);
        METRICS_VH.store(GetSystemMetrics(SM_CYVIRTUALSCREEN), Ordering::Relaxed);
        METRICS_SW.store(GetSystemMetrics(SM_CXSCREEN), Ordering::Relaxed);
        METRICS_SH.store(GetSystemMetrics(SM_CYSCREEN), Ordering::Relaxed);
    }
    METRICS_VALID.store(true, Ordering::Release);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DISPLAYCHANGE | WM_INPUT_DEVICE_CHANGE => {
            if msg == WM_INPUT_DEVICE_CHANGE {
                DEVICE_CHANGE_NOTIFICATIONS.fetch_add(1, Ordering::Relaxed);
            }
            match change_action(msg) {
                Some(ChangeAction::Reregister) => {
                    invalidate_display_metrics();
                    // 显示器变化后重新注册一次；设备变更通知只重置原点，不再注册。
                    if let Err(err) = register(hwnd)
                        && let Some(shared) =
                            raw_shared().lock().ok().and_then(|guard| guard.clone())
                    {
                        *shared.error.lock() = Some(err);
                    }
                }
                Some(ChangeAction::ResetOriginOnly) => {
                    // 热插拔后绝对坐标原点可能变化；只重置原点与分辨率缓存，不重新注册。
                    ABS_ORIGIN_RESET_PENDING.store(true, Ordering::Release);
                    invalidate_display_metrics();
                }
                None => {}
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            if let Some(shared) = raw_shared().lock().ok().and_then(|guard| guard.clone()) {
                shared.shutdown_request.store(true, Ordering::Relaxed);
            }
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                if let Some(shared) = raw_shared().lock().ok().and_then(|guard| guard.clone()) {
                    shared.shutdown_request.store(true, Ordering::Relaxed);
                    let deadline = Instant::now() + std::time::Duration::from_millis(500);
                    while Instant::now() < deadline && !shared.shutdown_ack.load(Ordering::Relaxed)
                    {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                unsafe { PostQuitMessage(0) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

pub fn run(shared: Arc<Shared>, keymap: Arc<Keymap>, tx: crossbeam_channel::Sender<CapturedEvent>) {
    if let Err(err) = unsafe { run_inner(&shared, &keymap, &tx) } {
        *shared.error.lock() = Some(err);
    }
}

unsafe fn run_inner(
    shared: &Arc<Shared>,
    keymap: &Arc<Keymap>,
    tx: &crossbeam_channel::Sender<CapturedEvent>,
) -> Result<(), String> {
    if let Ok(mut slot) = raw_shared().lock() {
        *slot = Some(shared.clone());
    }

    let class_name = w!("HandPulseRawInputSink");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: HINSTANCE::default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        return Err(format!(
            "注册 Raw Input 窗口类失败：Win32 错误 {}",
            unsafe { GetLastError() }.0
        ));
    }

    // 隐藏顶层窗口（parent = None 而非 HWND_MESSAGE），这样才能收到广播的
    // WM_DISPLAYCHANGE / WM_QUERYENDSESSION / WM_ENDSESSION。
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("HandPulseSink"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )
    }
    .map_err(|e| format!("创建 Raw Input 消息窗口失败：{e}"))?;

    register(hwnd)?;
    // 在 Raw Input 消息循环上挂载事件驱动的前台窗口切换钩子（零额外线程）。
    let fg_hook = super::foreground::install_win_event_hook();

    let mut pending_e1 = false;
    let mut last_abs: Option<(i32, i32)> = None;
    let mut last_trace_sample: Option<Instant> = None;
    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        if msg.message == WM_INPUT {
            unsafe {
                read_raw_input(
                    msg.lParam,
                    shared,
                    keymap,
                    tx,
                    &mut pending_e1,
                    &mut last_abs,
                    &mut last_trace_sample,
                );
            }
            // WM_INPUT 跳过 TranslateMessage / DispatchMessageW 开销；仅在前台 RIM_INPUT(0)
            // 时按 Win32 文档调用 DefWindowProcW 执行系统清理（后台 RIM_INPUTSINK(1) 无需清理）。
            if (msg.wParam.0 & 0xff) == 0 {
                unsafe {
                    let _ = DefWindowProcW(msg.hwnd, msg.message, msg.wParam, msg.lParam);
                }
            }
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    super::foreground::uninstall_win_event_hook(fg_hook);
    let _ = unsafe { DestroyWindow(hwnd) };
    Ok(())
}

fn register(hwnd: HWND) -> Result<(), String> {
    let devices = [
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x06,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: hwnd,
        },
        RAWINPUTDEVICE {
            usUsagePage: 0x01,
            usUsage: 0x02,
            dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
            hwndTarget: hwnd,
        },
    ];
    unsafe {
        RegisterRawInputDevices(&devices, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| format!("RegisterRawInputDevices 失败：{e}"))?;
    }
    // 重新注册（首次 / 显示器变更 / 设备变更）后绝对坐标原点与分辨率缓存作废，避免第一帧大跳变。
    ABS_ORIGIN_RESET_PENDING.store(true, Ordering::Release);
    invalidate_display_metrics();
    Ok(())
}

/// 绝对坐标所覆盖的屏幕范围：(left, top, width, height)（走无锁缓存）。
fn screen_bounds(virtual_desktop: bool) -> (i32, i32, i32, i32) {
    ensure_display_metrics();
    if virtual_desktop {
        (
            METRICS_VX.load(Ordering::Relaxed),
            METRICS_VY.load(Ordering::Relaxed),
            METRICS_VW.load(Ordering::Relaxed),
            METRICS_VH.load(Ordering::Relaxed),
        )
    } else {
        (
            0,
            0,
            METRICS_SW.load(Ordering::Relaxed),
            METRICS_SH.load(Ordering::Relaxed),
        )
    }
}

/// 纯函数：把 0..65535 的绝对坐标映射到屏幕像素。
///
/// 分母用 65536 而不是 65535：65535 是坐标上界（含），除以 65535 会让最大值落到
/// width（越界一个像素），除以 65536 则最大值落在 width-1。
pub fn absolute_screen_pos(x: i32, y: i32, bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    let (left, top, width, height) = bounds;
    let width = width.max(1) as i64;
    let height = height.max(1) as i64;
    let x = (x.clamp(0, 65535) as i64 * width / 65536) as i32;
    let y = (y.clamp(0, 65535) as i64 * height / 65536) as i32;
    (left + x, top + y)
}

/// 纯函数：由「上一次绝对位置 + 当前绝对位置」得到移动增量。
///
/// 返回 `(新的上一次位置, 可选增量)`；第一次采样只记录原点，不产生增量。
#[allow(clippy::type_complexity)]
pub fn absolute_move_delta(
    prev: Option<(i32, i32)>,
    current: (i32, i32),
) -> (Option<(i32, i32)>, Option<(i32, i32)>) {
    match prev {
        Some((prev_x, prev_y)) => {
            let delta = (current.0 - prev_x, current.1 - prev_y);
            (Some(current), (delta != (0, 0)).then_some(delta))
        }
        None => (Some(current), None),
    }
}

/// 规范化 Raw Input 键盘扫描码：
/// - 跟踪 Pause 的 `E1 1D 45` 双包序列并还原为 `(0x45, true)`；
/// - 过滤 Windows 合成的 `VKey == 0xFF`（fake-shift 等，但 Pause 第二包除外）；
/// - 修正 `VK_NUMLOCK` / `VK_PAUSE` 的 extended 标志，使之与 `qwerty-104.json` 一致。
fn normalize_raw_keyboard(
    scan: u16,
    flags: u16,
    vkey: u16,
    pending_e1: &mut bool,
) -> Option<(u16, bool)> {
    if flags & RI_KEY_E1 != 0 {
        if scan == 0x1D {
            *pending_e1 = true;
            return None;
        }
        if vkey == VK_PAUSE {
            *pending_e1 = false;
            return Some((0x45, true));
        }
    }
    if *pending_e1 {
        *pending_e1 = false;
        if scan == 0x45 {
            return Some((0x45, true));
        }
    }
    if vkey == VK_FAKE {
        return None;
    }
    if vkey == VK_NUMLOCK {
        return Some((0x45, false));
    }
    if vkey == VK_PAUSE {
        return Some((0x45, true));
    }
    Some((scan, flags & RI_KEY_E0 != 0))
}

unsafe fn read_raw_input(
    lparam: LPARAM,
    shared: &Shared,
    keymap: &Keymap,
    tx: &crossbeam_channel::Sender<CapturedEvent>,
    pending_e1: &mut bool,
    last_abs: &mut Option<(i32, i32)>,
    last_trace_sample: &mut Option<Instant>,
) {
    let header_size = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let raw_handle = HRAWINPUT(lparam.0 as *mut core::ffi::c_void);
    // 零堆分配单次系统调用快路径：128B 栈缓冲（8 字节对齐，远超 RAWINPUT 的 48B），
    // 消除 1k~8kHz 鼠标下的每事件堆分配与双倍 GetRawInputData 调用。
    let mut stack_buf = [0u64; 16];
    let stack_bytes = std::mem::size_of_val(&stack_buf) as u32;
    let mut size = stack_bytes;
    let mut heap_buf: Vec<u64> = Vec::new();
    let (ptr, read): (*const u64, usize) = {
        let r = unsafe {
            GetRawInputData(
                raw_handle,
                RID_INPUT,
                Some(stack_buf.as_mut_ptr() as *mut core::ffi::c_void),
                &mut size,
                header_size,
            )
        };
        if r != u32::MAX {
            if (r as usize) < header_size as usize || (r as usize) > stack_bytes as usize {
                return;
            }
            (stack_buf.as_ptr(), r as usize)
        } else {
            // 慢路径：罕见超大包（>128B），退回探测长度 + 8 字节对齐堆缓冲。
            let mut needed = 0u32;
            let probe =
                unsafe { GetRawInputData(raw_handle, RID_INPUT, None, &mut needed, header_size) };
            if probe == u32::MAX || (needed as usize) < header_size as usize {
                return;
            }
            let alloc = (needed as usize).max(std::mem::size_of::<RAWINPUT>());
            heap_buf.resize(alloc.div_ceil(std::mem::size_of::<u64>()), 0u64);
            let r2 = unsafe {
                GetRawInputData(
                    raw_handle,
                    RID_INPUT,
                    Some(heap_buf.as_mut_ptr() as *mut core::ffi::c_void),
                    &mut needed,
                    header_size,
                )
            };
            if r2 == u32::MAX
                || (r2 as usize) < header_size as usize
                || r2 as usize > heap_buf.len() * std::mem::size_of::<u64>()
            {
                return;
            }
            (heap_buf.as_ptr(), r2 as usize)
        }
    };
    let raw = unsafe { &*(ptr as *const RAWINPUT) };
    let at = Instant::now();
    // 在事件到达瞬间同步判定暂停/敏感前台，并随事件传给聚合器；
    // 聚合器不再事后查询当前前台（避免敏感窗口期间的事件在失焦后才被处理而漏判）。
    let blocked = shared.input_blocked();
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        if super::keyboard_hook::active() {
            *pending_e1 = false;
            return;
        }
        if read < header_size as usize + std::mem::size_of::<RAWKEYBOARD>() {
            return;
        }
        {
            let kb = unsafe { raw.data.keyboard };
            let Some((scan, extended)) =
                normalize_raw_keyboard(kb.MakeCode, kb.Flags, kb.VKey, pending_e1)
            else {
                return;
            };
            let down = kb.Flags & RI_KEY_BREAK == 0;
            let key_id = keymap.id_for(scan, extended);
            send(
                tx,
                shared,
                RawEvent::Key {
                    key_id,
                    down,
                    at,
                    unmapped: key_id.is_none().then_some(scan),
                },
                blocked,
            );
        }
    } else if raw.header.dwType == RIM_TYPEMOUSE.0 {
        if read < header_size as usize + std::mem::size_of::<RAWMOUSE>() {
            return;
        }
        {
            let mouse = unsafe { raw.data.mouse };
            let buttons = unsafe { mouse.Anonymous.Anonymous };
            let flags = buttons.usButtonFlags;
            let buttons_active = !super::mouse_hook::active();
            if buttons_active && (flags & (RI_MOUSE_WHEEL | RI_MOUSE_HWHEEL) != 0) {
                let delta = buttons.usButtonData as i16;
                send(tx, shared, RawEvent::Wheel { delta, at }, blocked);
            }
            if buttons_active {
                for (flag, btn) in [
                    (RI_MOUSE_LEFT_BUTTON_DOWN, MouseBtn::Left),
                    (RI_MOUSE_RIGHT_BUTTON_DOWN, MouseBtn::Right),
                    (RI_MOUSE_MIDDLE_BUTTON_DOWN, MouseBtn::Middle),
                    (RI_MOUSE_BUTTON_4_DOWN, MouseBtn::Side1),
                    (RI_MOUSE_BUTTON_5_DOWN, MouseBtn::Side2),
                ] {
                    if flags & flag != 0 {
                        send(
                            tx,
                            shared,
                            RawEvent::Button {
                                btn,
                                down: true,
                                at,
                            },
                            blocked,
                        );
                    }
                }
                for (flag, btn) in [
                    (RI_MOUSE_LEFT_BUTTON_UP, MouseBtn::Left),
                    (RI_MOUSE_RIGHT_BUTTON_UP, MouseBtn::Right),
                    (RI_MOUSE_MIDDLE_BUTTON_UP, MouseBtn::Middle),
                    (RI_MOUSE_BUTTON_4_UP, MouseBtn::Side1),
                    (RI_MOUSE_BUTTON_5_UP, MouseBtn::Side2),
                ] {
                    if flags & flag != 0 {
                        send(
                            tx,
                            shared,
                            RawEvent::Button {
                                btn,
                                down: false,
                                at,
                            },
                            blocked,
                        );
                    }
                }
            }
            let absolute =
                (mouse.usFlags.0 & (MOUSE_MOVE_ABSOLUTE.0 | MOUSE_VIRTUAL_DESKTOP.0)) != 0;
            if absolute {
                // 部分触摸板/数位板/虚拟鼠标在纯按键包里把 lLastX/lLastY 置为 0，跳过避免原点跳到左上角。
                if !(mouse.lLastX == 0 && mouse.lLastY == 0 && flags != 0) {
                    // 远程桌面 / 触摸板 / 数位板 / 虚拟桌面：lLastX/lLastY 是 0..65535 的绝对坐标，
                    // 不能当增量用。以前直接丢成 AbsoluteMove（“移动统计不到”），现在映射到屏幕
                    // 坐标后与上一次位置相减，还原成正常的移动事件。
                    let virtual_desktop = (mouse.usFlags.0 & MOUSE_VIRTUAL_DESKTOP.0) != 0;
                    let bounds = screen_bounds(virtual_desktop);
                    if bounds.2 <= 0 || bounds.3 <= 0 {
                        send(tx, shared, RawEvent::AbsoluteMove { at }, blocked);
                    } else {
                        if ABS_ORIGIN_RESET_PENDING.swap(false, Ordering::Acquire) {
                            *last_abs = None;
                        }
                        let current = absolute_screen_pos(mouse.lLastX, mouse.lLastY, bounds);
                        let (next, delta) = absolute_move_delta(*last_abs, current);
                        *last_abs = next;
                        if let Some((dx, dy)) = delta {
                            // 设备切换 / 显示器变化可能让绝对原点跳变；单次超过屏幕范围的位移
                            // 只更新原点、不计入移动，避免一次切换凭空多出几公里。
                            // 用欧氏距离而不是逐轴判断，避免对角跳变绕过阈值。
                            let distance_sq =
                                i64::from(dx) * i64::from(dx) + i64::from(dy) * i64::from(dy);
                            if distance_sq <= 8192_i64 * 8192_i64 {
                                let cursor = if !blocked
                                    && shared.trace_enabled.load(Ordering::Relaxed)
                                    && last_trace_sample.is_none_or(|prev| {
                                        at.saturating_duration_since(prev)
                                            >= std::time::Duration::from_millis(
                                                super::trace::TRACE_MIN_INTERVAL_MS as u64,
                                            )
                                    }) {
                                    *last_trace_sample = Some(at);
                                    Some(current)
                                } else {
                                    None
                                };
                                send(tx, shared, RawEvent::Move { dx, dy, at, cursor }, blocked);
                            }
                        }
                    }
                }
            } else if mouse.lLastX != 0 || mouse.lLastY != 0 {
                // 用的是普通（相对）鼠标：本地直接清空绝对坐标原点（零锁），避免下次切回触摸板时
                // 把「相对鼠标移动过的距离」再算一遍（重复计数）。
                if last_abs.is_some() {
                    *last_abs = None;
                }
                let cursor = if !blocked
                    && shared.trace_enabled.load(Ordering::Relaxed)
                    && last_trace_sample.is_none_or(|prev| {
                        at.saturating_duration_since(prev)
                            >= std::time::Duration::from_millis(
                                super::trace::TRACE_MIN_INTERVAL_MS as u64,
                            )
                    }) {
                    *last_trace_sample = Some(at);
                    cursor_pos()
                } else {
                    None
                };
                send(
                    tx,
                    shared,
                    RawEvent::Move {
                        dx: mouse.lLastX,
                        dy: mouse.lLastY,
                        at,
                        cursor,
                    },
                    blocked,
                );
            }
        }
    }
}

fn send(
    tx: &crossbeam_channel::Sender<CapturedEvent>,
    shared: &Shared,
    ev: RawEvent,
    blocked: bool,
) {
    use crossbeam_channel::TrySendError;
    let app_id = if blocked {
        0
    } else {
        super::foreground::current_app_id()
    };
    match tx.try_send(CapturedEvent::with_app(ev, blocked, app_id)) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) => {
            shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// 当前进程与前台窗口是否处于提升后的权限。
/// 只返回布尔值，不读取窗口标题/路径，避免把前台应用信息带进数据库。
pub fn elevation_status() -> (bool, bool) {
    unsafe {
        let app_elevated = token_elevated(GetCurrentProcess());
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(fg, Some(&mut pid));
        let process =
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).unwrap_or_default();
        let foreground_elevated = token_elevated(process);
        if process != HANDLE::default() {
            let _ = CloseHandle(process);
        }
        (foreground_elevated, app_elevated)
    }
}

fn token_elevated(process: HANDLE) -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// 当前光标位置（虚拟桌面屏幕坐标，可能为负）。
pub fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return None;
        }
        Some((pt.x, pt.y))
    }
}

/// 全虚拟桌面光标归一化到 32×18 网格（支持多显示器及负坐标原点；分辨率走无锁缓存）。
pub fn cursor_grid() -> Option<(u8, u8)> {
    let (x, y) = cursor_pos()?;
    ensure_display_metrics();
    let vw = METRICS_VW.load(Ordering::Relaxed);
    let vh = METRICS_VH.load(Ordering::Relaxed);
    if vw > 0 && vh > 0 {
        let vx = METRICS_VX.load(Ordering::Relaxed);
        let vy = METRICS_VY.load(Ordering::Relaxed);
        Some(super::aggregator::grid_coords(x - vx, y - vy, vw, vh))
    } else {
        let w = METRICS_SW.load(Ordering::Relaxed);
        let h = METRICS_SH.load(Ordering::Relaxed);
        Some(super::aggregator::grid_coords(x, y, w, h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_screen_pos_maps_primary_screen() {
        let bounds = (0, 0, 1920, 1080);
        assert_eq!(absolute_screen_pos(0, 0, bounds), (0, 0));
        assert_eq!(absolute_screen_pos(65535, 65535, bounds), (1919, 1079));
        assert_eq!(absolute_screen_pos(32767, 32767, bounds), (959, 539));
        // 越界值被夹回范围，不能产生负坐标/越界。
        assert_eq!(absolute_screen_pos(-10, 70000, bounds), (0, 1079));
    }

    #[test]
    fn absolute_screen_pos_offsets_virtual_desktop() {
        // 多显示器：虚拟桌面原点可能为负（左侧副屏）。
        let bounds = (-1920, 0, 3840, 1080);
        assert_eq!(absolute_screen_pos(0, 0, bounds), (-1920, 0));
        assert_eq!(absolute_screen_pos(32767, 32767, bounds), (-1, 539));
    }

    #[test]
    fn absolute_move_delta_first_sample_sets_origin_only() {
        assert_eq!(
            absolute_move_delta(None, (100, 200)),
            (Some((100, 200)), None)
        );
    }

    #[test]
    fn absolute_move_delta_computes_increment() {
        assert_eq!(
            absolute_move_delta(Some((100, 200)), (130, 180)),
            (Some((130, 180)), Some((30, -20)))
        );
    }

    #[test]
    fn absolute_move_delta_ignores_noop() {
        assert_eq!(
            absolute_move_delta(Some((5, 5)), (5, 5)),
            (Some((5, 5)), None)
        );
    }

    #[test]
    fn display_metrics_cache_populates_and_invalidates() {
        invalidate_display_metrics();
        assert!(!METRICS_VALID.load(Ordering::Acquire));
        let _ = screen_bounds(true);
        assert!(METRICS_VALID.load(Ordering::Acquire));
        invalidate_display_metrics();
        assert!(!METRICS_VALID.load(Ordering::Acquire));
    }

    #[test]
    fn device_change_never_reregisters_raw_input() {
        // 回归：WM_INPUT_DEVICE_CHANGE 只能重置原点，不能调用 register()，
        // 否则 RIDEV_DEVNOTIFY 产生的设备通知会自激成无限消息循环。
        assert_eq!(
            change_action(WM_INPUT_DEVICE_CHANGE),
            Some(ChangeAction::ResetOriginOnly)
        );
        assert_eq!(
            change_action(WM_DISPLAYCHANGE),
            Some(ChangeAction::Reregister)
        );
        assert_eq!(change_action(WM_INPUT), None);
    }
}
