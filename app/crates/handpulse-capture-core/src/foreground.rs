//! 前台窗口 exe 识别：只取进程 basename，不读窗口标题。
//!
//! 统计功能默认关闭；由设置页显式开启。
//! 隐私保护（[`is_sensitive_foreground`]）始终生效，即使前台统计关闭也不记录密码管理器、
//! 锁屏、凭据框与屏幕键盘期间的键鼠输入，且不记录/持久化进程名。
//! 缓存按 `HWND` 键入（附带 2 秒兜底 TTL），避免窗口切换后的 1 秒内误归因。

#![cfg(windows)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetClientRect, GetCursorPos, GetForegroundWindow,
    GetWindowThreadProcessId, WINEVENT_OUTOFCONTEXT,
};
use windows::core::PWSTR;

const GRID_W: i32 = 32;
const GRID_H: i32 = 18;
const CACHE_FALLBACK_TTL: Duration = Duration::from_secs(2);
/// `is_sensitive_foreground()` 无锁快路径有效窗口（毫秒）；
/// 窗口切换时 `EVENT_SYSTEM_FOREGROUND` 钩子会立刻清零 `LAST_CHECK_MS` 触发即时刷新。
const SENSITIVE_POLL_WINDOW_MS: u64 = 50;

static ENABLED: AtomicBool = AtomicBool::new(false);
static SENSITIVE_CACHE: AtomicBool = AtomicBool::new(false);
/// 上次刷新敏感前台状态的单调毫秒（`0` 表示未初始化或刚被窗口切换事件作废）。
static LAST_CHECK_MS: AtomicU64 = AtomicU64::new(0);
static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

struct Cache {
    hwnd_raw: isize,
    checked_at: Instant,
    exe_name: Option<String>,
    name_loaded: bool,
    is_sensitive: bool,
}

#[inline]
fn mono_ms() -> u64 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

fn cache() -> &'static Mutex<Cache> {
    CACHE.get_or_init(|| {
        Mutex::new(Cache {
            hwnd_raw: 0,
            checked_at: Instant::now() - CACHE_FALLBACK_TTL,
            exe_name: None,
            name_loaded: false,
            is_sensitive: false,
        })
    })
}

/// 窗口切换事件触发时立刻作废快路径缓存（无锁、零分配，不阻塞 Raw Input 消息循环）。
#[inline]
pub(crate) fn invalidate_cache() {
    LAST_CHECK_MS.store(0, Ordering::Release);
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    invalidate_cache();
}

/// 在带消息循环的线程（如 `hp-raw-input`）上注册前台窗口切换事件钩子。
pub(crate) fn install_win_event_hook() -> HWINEVENTHOOK {
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    }
}

pub(crate) fn uninstall_win_event_hook(hook: HWINEVENTHOOK) {
    if !hook.0.is_null() {
        let _ = unsafe { UnhookWinEvent(hook) };
    }
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    invalidate_cache();
    if let Ok(mut c) = cache().lock() {
        c.hwnd_raw = 0;
        c.name_loaded = false;
        if !enabled {
            c.exe_name = None;
        }
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// 敏感前台程序（锁屏/UAC/凭据框/屏幕键盘/密码管理器）：始终触发隐私保护，跳过输入采集。
fn is_sensitive_exe(name: &str) -> bool {
    matches!(
        name,
        "lockapp.exe"
            | "logonui.exe"
            | "consent.exe"
            | "winlogon.exe"
            | "credentialuibroker.exe"
            | "osk.exe"
            | "tabtip.exe"
            | "keepass.exe"
            | "keepassxc.exe"
            | "1password.exe"
            | "bitwarden.exe"
            | "lastpass.exe"
            | "enpass.exe"
            | "dashlane.exe"
            | "nordpass.exe"
            | "roboform.exe"
    )
}

/// 系统壳/锁屏/已知敏感程序不参与前台应用统计。
fn is_ignored(name: &str) -> bool {
    is_sensitive_exe(name)
        || matches!(
            name,
            "csrss.exe"
                | "dwm.exe"
                | "searchhost.exe"
                | "shellexperiencehost.exe"
                | "startmenuexperiencehost.exe"
        )
}

/// 始终生效的隐私保护：当前前台是否处于锁屏、凭据框、屏幕键盘或密码管理器。
///
/// 即使 [`enabled()`] 为 `false` 也会工作，且不会记录、返回或持久化进程名。
/// 50ms 窗口内纯原子无锁直出（零 `GetForegroundWindow`、零互斥锁、零堆分配）；
/// 前台切换时由 `EVENT_SYSTEM_FOREGROUND` 钩子即时作废缓存。
#[inline]
pub fn is_sensitive_foreground() -> bool {
    let now_ms = mono_ms();
    let last = LAST_CHECK_MS.load(Ordering::Acquire);
    if last != 0 && now_ms.saturating_sub(last) < SENSITIVE_POLL_WINDOW_MS {
        return SENSITIVE_CACHE.load(Ordering::Relaxed);
    }
    refresh_sensitive(now_ms)
}

fn refresh_sensitive(now_ms: u64) -> bool {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let hwnd_raw = hwnd.0 as isize;
    if hwnd_raw == 0 {
        SENSITIVE_CACHE.store(false, Ordering::Relaxed);
        LAST_CHECK_MS.store(now_ms, Ordering::Release);
        return false;
    }
    let Ok(mut c) = cache().lock() else {
        return SENSITIVE_CACHE.load(Ordering::Relaxed);
    };
    if c.hwnd_raw == hwnd_raw && c.checked_at.elapsed() < CACHE_FALLBACK_TTL {
        let sensitive = c.is_sensitive;
        SENSITIVE_CACHE.store(sensitive, Ordering::Relaxed);
        LAST_CHECK_MS.store(now_ms, Ordering::Release);
        return sensitive;
    }
    // 绝不在这里传 keep_name=true，避免热路径分配/克隆进程名。
    let (_, is_sensitive) = query_foreground_info(hwnd, false);
    c.hwnd_raw = hwnd_raw;
    c.checked_at = Instant::now();
    c.exe_name = None;
    c.name_loaded = false;
    c.is_sensitive = is_sensitive;
    SENSITIVE_CACHE.store(is_sensitive, Ordering::Relaxed);
    LAST_CHECK_MS.store(now_ms, Ordering::Release);
    is_sensitive
}

/// 当前前台 exe basename；按 HWND 缓存（附带 2 秒兜底 TTL）。权限不足/锁屏/敏感程序返回 None。
pub fn current_app() -> Option<String> {
    if !enabled() {
        return None;
    }
    current_cached_app()
}

fn current_cached_app() -> Option<String> {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let hwnd_raw = hwnd.0 as isize;
    if hwnd_raw == 0 {
        return None;
    }
    let Ok(mut c) = cache().lock() else {
        return None;
    };
    if c.hwnd_raw == hwnd_raw && c.name_loaded && c.checked_at.elapsed() < CACHE_FALLBACK_TTL {
        return c.exe_name.clone();
    }
    let (exe_name, is_sensitive) = query_foreground_info(hwnd, true);
    c.hwnd_raw = hwnd_raw;
    c.checked_at = Instant::now();
    c.exe_name = exe_name.clone();
    c.name_loaded = true;
    c.is_sensitive = is_sensitive;
    SENSITIVE_CACHE.store(is_sensitive, Ordering::Relaxed);
    LAST_CHECK_MS.store(mono_ms(), Ordering::Release);
    exe_name
}

fn query_foreground_info(hwnd: HWND, keep_name: bool) -> (Option<String>, bool) {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return (None, false);
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return (None, false);
    };
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    if result.is_err() {
        return (None, false);
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let Some(name) = Path::new(&path)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())
    else {
        return (None, false);
    };
    if name.is_empty() {
        return (None, false);
    }
    let sensitive = is_sensitive_exe(&name);
    if !keep_name || is_ignored(&name) {
        (None, sensitive)
    } else {
        (Some(name), sensitive)
    }
}

/// 当前光标在前台窗口客户区中的归一化网格（32×18，客户端坐标，不含标题栏/边框）。
/// 光标不在窗口内、窗口最小化或无法读取时返回 None。
pub fn cursor_grid_in_client() -> Option<(u16, u16)> {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
        return None;
    }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }
    if !unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
        return None;
    }
    let x = pt.x - rect.left;
    let y = pt.y - rect.top;
    if x < 0 || y < 0 || x >= width || y >= height {
        return None;
    }
    let gx = ((x as f64 / width as f64) * GRID_W as f64).floor() as i32;
    let gy = ((y as f64 / height as f64) * GRID_H as f64).floor() as i32;
    Some((
        gx.clamp(0, GRID_W - 1) as u16,
        gy.clamp(0, GRID_H - 1) as u16,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_and_ignored_exe_lists_work() {
        assert!(is_sensitive_exe("keepassxc.exe"));
        assert!(is_sensitive_exe("1password.exe"));
        assert!(!is_sensitive_exe("notepad.exe"));
        assert!(is_ignored("dwm.exe"));
        assert!(is_ignored("bitwarden.exe"));
        assert!(!is_ignored("code.exe"));
    }

    #[test]
    fn invalidate_cache_clears_fast_path_timestamp() {
        LAST_CHECK_MS.store(mono_ms(), Ordering::Release);
        assert_ne!(LAST_CHECK_MS.load(Ordering::Acquire), 0);
        invalidate_cache();
        assert_eq!(LAST_CHECK_MS.load(Ordering::Acquire), 0);
    }
}
