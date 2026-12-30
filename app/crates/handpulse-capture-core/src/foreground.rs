//! 前台窗口 exe 识别：只取进程路径元信息，不读窗口标题。
//!
//! 统计功能默认关闭；由设置页显式开启。
//! 隐私保护（[`is_sensitive_foreground`]）始终生效，即使前台统计关闭也不记录密码管理器、
//! 锁屏、凭据框与屏幕键盘期间的键鼠输入，且不记录/持久化进程名。
//! 缓存按 `HWND` 键入（附带 2 秒兜底 TTL），避免窗口切换后的 1 秒内误归因。
//! 完整路径只在统计开启且进程非忽略/敏感时登记到进程内 `AppRegistry`；
//! 事件热路径只取 `u32 app_id`，不会分配字符串或访问注册表锁（50ms 原子缓存命中时）。

#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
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

use crate::payload::AppMeta;

const GRID_W: i32 = 32;
const GRID_H: i32 = 18;
const CACHE_FALLBACK_TTL: Duration = Duration::from_secs(2);
/// `is_sensitive_foreground()` 无锁快路径有效窗口（毫秒）；
/// 窗口切换时 `EVENT_SYSTEM_FOREGROUND` 钩子会立刻清零 `LAST_CHECK_MS` 触发即时刷新。
const SENSITIVE_POLL_WINDOW_MS: u64 = 50;

static ENABLED: AtomicBool = AtomicBool::new(false);
static SENSITIVE_CACHE: AtomicBool = AtomicBool::new(false);
/// 当前前台应用的注册表 id；与敏感缓存共用 50ms 快路径和窗口切换失效点。
static APP_ID_CACHE: AtomicU32 = AtomicU32::new(0);
/// 上次刷新敏感前台状态的单调毫秒（`0` 表示未初始化或刚被窗口切换事件作废）。
static LAST_CHECK_MS: AtomicU64 = AtomicU64::new(0);
static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
static APP_REGISTRY: OnceLock<Mutex<AppRegistry>> = OnceLock::new();

struct Cache {
    hwnd_raw: isize,
    checked_at: Instant,
    app_id: u32,
    loaded: bool,
    is_sensitive: bool,
}

impl Cache {
    fn empty() -> Self {
        Self {
            hwnd_raw: 0,
            checked_at: Instant::now() - CACHE_FALLBACK_TTL,
            app_id: 0,
            loaded: false,
            is_sensitive: false,
        }
    }
}

#[derive(Default)]
struct AppRegistry {
    /// 完整路径小写 → 进程内递增 id。
    by_path: HashMap<String, u32>,
    by_id: HashMap<u32, AppMeta>,
    /// 尚未经 IPC 上报给主程序的新发现应用（只追加，drain 取走后清空）。
    discovered: Vec<AppMeta>,
    next_id: u32,
}

impl AppRegistry {
    fn new() -> Self {
        Self {
            next_id: 1,
            ..Self::default()
        }
    }

    fn register(&mut self, exe_name: &str, exe_path: &str) -> u32 {
        let path_key = exe_path.to_lowercase();
        if let Some(&id) = self.by_path.get(&path_key) {
            return id;
        }
        let id = self.next_id;
        if id == 0 {
            return 0;
        }
        self.next_id = id.checked_add(1).unwrap_or(0);
        let meta = AppMeta {
            app_id: id,
            exe_name: exe_name.to_string(),
            exe_path: exe_path.to_string(),
        };
        self.by_path.insert(path_key, id);
        self.by_id.insert(id, meta.clone());
        self.discovered.push(meta);
        id
    }

    fn resolve(&self, app_id: u32) -> Option<AppMeta> {
        (app_id != 0)
            .then(|| self.by_id.get(&app_id).cloned())
            .flatten()
    }

    fn drain_discovered(&mut self) -> Vec<AppMeta> {
        std::mem::take(&mut self.discovered)
    }

    fn snapshot(&self) -> Vec<AppMeta> {
        self.by_id.values().cloned().collect()
    }
}

fn registry() -> &'static Mutex<AppRegistry> {
    APP_REGISTRY.get_or_init(|| Mutex::new(AppRegistry::new()))
}

/// 按进程内 app_id 查完整路径元信息。主程序/聚合器仅用于把事件归因回名称。
pub fn resolve_app_meta(app_id: u32) -> Option<AppMeta> {
    if app_id == 0 {
        return None;
    }
    registry().lock().ok().and_then(|r| r.resolve(app_id))
}

/// 取走自上次调用以来新发现的应用；helper 通过 `AppsDiscovered` 上报主程序。
pub fn drain_discovered_apps() -> Vec<AppMeta> {
    registry()
        .lock()
        .map(|mut r| r.drain_discovered())
        .unwrap_or_default()
}

/// 返回当前已登记的全部应用（不断清空发现队列），供握手/重连时做幂等快照同步。
pub fn snapshot_discovered_apps() -> Vec<AppMeta> {
    let mut apps: Vec<AppMeta> = registry().lock().map(|r| r.snapshot()).unwrap_or_default();
    apps.sort_by_key(|meta| meta.app_id);
    apps
}

#[cfg(test)]
pub(crate) fn register_test_app(exe_name: &str, exe_path: &str) -> u32 {
    registry()
        .lock()
        .map(|mut r| r.register(&exe_name.to_lowercase(), exe_path))
        .unwrap_or(0)
}

#[inline]
fn mono_ms() -> u64 {
    MONO_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

fn cache() -> &'static Mutex<Cache> {
    CACHE.get_or_init(|| Mutex::new(Cache::empty()))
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
    APP_ID_CACHE.store(0, Ordering::Relaxed);
    invalidate_cache();
    if let Ok(mut c) = cache().lock() {
        *c = Cache::empty();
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
    refresh_foreground(now_ms).0
}

/// 事件到达瞬间的当前前台应用 id；统计关闭时返回 `0`（零锁原子快路径）。
///
/// 缓存窗口与 `is_sensitive_foreground()` 一致，由 `EVENT_SYSTEM_FOREGROUND`
/// 钩子立即清零 `LAST_CHECK_MS`；命中窗口内只读一次原子变量。
#[inline]
pub fn current_app_id() -> u32 {
    if !enabled() {
        return 0;
    }
    let now_ms = mono_ms();
    let last = LAST_CHECK_MS.load(Ordering::Acquire);
    if last != 0 && now_ms.saturating_sub(last) < SENSITIVE_POLL_WINDOW_MS {
        return APP_ID_CACHE.load(Ordering::Relaxed);
    }
    refresh_foreground(now_ms).1
}

/// 同时刷新敏感判定与当前 app_id；两者共享一次进程查询和同一个失效点。
fn refresh_foreground(now_ms: u64) -> (bool, u32) {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    let hwnd_raw = hwnd.0 as isize;
    if hwnd_raw == 0 {
        SENSITIVE_CACHE.store(false, Ordering::Relaxed);
        APP_ID_CACHE.store(0, Ordering::Relaxed);
        LAST_CHECK_MS.store(now_ms, Ordering::Release);
        return (false, 0);
    }
    let Ok(mut c) = cache().lock() else {
        LAST_CHECK_MS.store(now_ms, Ordering::Release);
        return (
            SENSITIVE_CACHE.load(Ordering::Relaxed),
            APP_ID_CACHE.load(Ordering::Relaxed),
        );
    };
    let (sensitive, app_id) =
        if c.loaded && c.hwnd_raw == hwnd_raw && c.checked_at.elapsed() < CACHE_FALLBACK_TTL {
            let sensitive = c.is_sensitive;
            (sensitive, if enabled() { c.app_id } else { 0 })
        } else {
            let info = query_foreground_process(hwnd);
            let sensitive = info.as_ref().is_some_and(|i| i.sensitive);
            // 敏感/忽略/统计关闭时不登记路径；注册表只在合格进程 + 统计开启时写入。
            let app_id = if !sensitive && enabled() {
                let eligible = info.and_then(|i| i.eligible);
                eligible
                    .map(|(name, path)| {
                        registry()
                            .lock()
                            .ok()
                            .map(|mut r| r.register(&name, &path))
                            .unwrap_or(0)
                    })
                    .unwrap_or(0)
            } else {
                0
            };
            c.hwnd_raw = hwnd_raw;
            c.checked_at = Instant::now();
            c.app_id = app_id;
            c.loaded = true;
            c.is_sensitive = sensitive;
            (sensitive, app_id)
        };
    SENSITIVE_CACHE.store(sensitive, Ordering::Relaxed);
    APP_ID_CACHE.store(app_id, Ordering::Relaxed);
    LAST_CHECK_MS.store(now_ms, Ordering::Release);
    (sensitive, app_id)
}

/// 当前前台 exe basename（兼容接口）；权限不足/锁屏/敏感程序/统计关闭时返回 None。
pub fn current_app() -> Option<String> {
    resolve_app_meta(current_app_id()).map(|meta| meta.exe_name)
}

struct ProcessQuery {
    sensitive: bool,
    /// 仅对非敏感、非忽略进程返回 `(exe_name, exe_path)`。
    eligible: Option<(String, String)>,
}

fn query_foreground_process(hwnd: HWND) -> Option<ProcessQuery> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return None;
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
        return None;
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    let name = Path::new(&path)
        .file_name()
        .map(|s| s.to_string_lossy().to_lowercase())?;
    if name.is_empty() {
        return None;
    }
    let sensitive = is_sensitive_exe(&name);
    if sensitive {
        // 敏感进程只返回布尔判定，绝不把路径或名称放进可缓存结构。
        Some(ProcessQuery {
            sensitive: true,
            eligible: None,
        })
    } else if is_ignored(&name) {
        Some(ProcessQuery {
            sensitive: false,
            eligible: None,
        })
    } else {
        Some(ProcessQuery {
            sensitive: false,
            eligible: Some((name, path)),
        })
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

    #[test]
    fn app_registry_dedupes_paths_and_drains_new_entries_once() {
        let mut reg = AppRegistry::new();
        let first = reg.register("code.exe", r"C:\Users\Demo\AppData\Local\Programs\Code.exe");
        let same = reg.register("code.exe", r"c:\users\demo\appdata\local\programs\code.exe");
        assert_eq!(first, 1);
        assert_eq!(same, first);
        let second = reg.register("other.exe", r"D:\Apps\Other.exe");
        assert_eq!(second, 2);
        assert_eq!(reg.resolve(0), None);
        let meta = reg.resolve(second).unwrap();
        assert_eq!(meta.exe_name, "other.exe");
        assert_eq!(meta.exe_path, r"D:\Apps\Other.exe");
        assert_eq!(reg.discovered.len(), 2);
        assert_eq!(reg.drain_discovered().len(), 2);
        assert!(reg.drain_discovered().is_empty());
    }

    #[test]
    fn app_registry_snapshot_keeps_discovery_queue() {
        let mut reg = AppRegistry::new();
        let first = reg.register("alpha.exe", r"C:\Apps\Alpha.exe");
        let second = reg.register("beta.exe", r"D:\Games\Beta.exe");
        let mut snapshot = reg.snapshot();
        snapshot.sort_by_key(|meta| meta.app_id);
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0].app_id, first);
        assert_eq!(snapshot[1].app_id, second);
        assert_eq!(snapshot[1].exe_path, reg.resolve(second).unwrap().exe_path);
        assert_eq!(reg.discovered.len(), 2);
        assert_eq!(reg.drain_discovered().len(), 2);
        assert!(reg.snapshot().len() == 2);
    }
}
