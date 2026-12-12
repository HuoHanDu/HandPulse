//! 前台窗口 exe 识别：只取进程 basename，不读窗口标题。
//!
//! 统计功能默认关闭；由设置页显式开启。
//! 隐私保护（[`is_sensitive_foreground`]）始终生效，即使前台统计关闭也不记录密码管理器、
//! 锁屏、凭据框与屏幕键盘期间的键鼠输入，且不记录/持久化进程名。
//! 缓存按 `HWND` 键入（附带 2 秒兜底 TTL），避免窗口切换后的 1 秒内误归因。

#![cfg(windows)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId,
};
use windows::core::PWSTR;

const GRID_W: i32 = 32;
const GRID_H: i32 = 18;
const CACHE_FALLBACK_TTL: Duration = Duration::from_secs(2);

static ENABLED: AtomicBool = AtomicBool::new(false);
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

struct Cache {
    hwnd_raw: isize,
    checked_at: Instant,
    exe_name: Option<String>,
    is_sensitive: bool,
}

fn cache() -> &'static Mutex<Cache> {
    CACHE.get_or_init(|| {
        Mutex::new(Cache {
            hwnd_raw: 0,
            checked_at: Instant::now() - CACHE_FALLBACK_TTL,
            exe_name: None,
            is_sensitive: false,
        })
    })
}

pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
    if let Ok(mut c) = cache().lock() {
        c.hwnd_raw = 0;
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
pub fn is_sensitive_foreground() -> bool {
    current_cached(enabled()).1
}

/// 当前前台 exe basename；按 HWND 缓存（附带 2 秒兜底 TTL）。权限不足/锁屏/敏感程序返回 None。
pub fn current_app() -> Option<String> {
    if !enabled() {
        return None;
    }
    current_cached(true).0
}

fn current_cached(keep_name: bool) -> (Option<String>, bool) {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let hwnd_raw = hwnd.0 as isize;
    if hwnd_raw == 0 {
        return (None, false);
    }
    let Ok(mut c) = cache().lock() else {
        return (None, false);
    };
    if c.hwnd_raw == hwnd_raw && c.checked_at.elapsed() < CACHE_FALLBACK_TTL {
        return (
            if keep_name { c.exe_name.clone() } else { None },
            c.is_sensitive,
        );
    }
    let (exe_name, is_sensitive) = query_foreground_info(hwnd, keep_name);
    c.hwnd_raw = hwnd_raw;
    c.checked_at = Instant::now();
    c.exe_name = if keep_name { exe_name.clone() } else { None };
    c.is_sensitive = is_sensitive;
    (exe_name, is_sensitive)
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
