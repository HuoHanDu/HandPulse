//! 诊断日志 + 无控制台启动支持。
//!
//! helper 是 GUI 子系统程序：计划任务 / `runas` 启动时不应该弹出 cmd 窗口。
//! 代价是没有控制台，所以关键事件写到诊断日志：
//! - 提升权限（管理员）时写入 `%ProgramData%\HandPulse\logs\capture-helper.log`，
//!   避免写入普通用户可写的 `%LOCALAPPDATA%` 引发 NTFS junction/symlink 提权；
//! - 普通权限时写入 `%LOCALAPPDATA%\HandPulse\logs\capture-helper.log`；
//!
//! 从命令行启动（父进程有控制台）时再把标准输出/错误接回控制台，
//! 保留 `--help` / `--echo-test` 的可用性。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// 是否成功附加到父控制台（决定是否同时打印到 stdout）。
static CONSOLE: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 当前进程是否处于管理员提升令牌（Win32 `TokenElevation`）。
#[cfg(windows)]
fn is_process_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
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

#[cfg(not(windows))]
fn is_process_elevated() -> bool {
    false
}

/// 脱敏路径中的用户目录前缀（`%USERPROFILE%`），避免日志泄露明文用户名。
pub fn redact_path(path: &Path) -> String {
    redact_user_profile(&path.display().to_string())
}

fn redact_user_profile(text: &str) -> String {
    let Ok(profile) = std::env::var("USERPROFILE") else {
        return text.to_string();
    };
    if profile.is_empty() {
        return text.to_string();
    }
    let norm_profile = profile.replace('/', "\\");
    let norm_text = text.replace('/', "\\");
    let p_len = norm_profile.len();
    if norm_text.len() >= p_len
        && norm_text.is_char_boundary(p_len)
        && norm_text[..p_len].eq_ignore_ascii_case(&norm_profile)
    {
        return format!("%USERPROFILE%{}", &norm_text[p_len..]);
    }
    let extended_prefix = format!(r"\\?\{norm_profile}");
    let ep_len = extended_prefix.len();
    if norm_text.len() >= ep_len
        && norm_text.is_char_boundary(ep_len)
        && norm_text[..ep_len].eq_ignore_ascii_case(&extended_prefix)
    {
        return format!(r"\\?\%USERPROFILE%{}", &norm_text[ep_len..]);
    }
    text.to_string()
}

/// 日志目录：提权时 `%ProgramData%\HandPulse\logs`，普通权限时 `%LOCALAPPDATA%\HandPulse\logs`。
pub fn log_dir() -> Option<PathBuf> {
    if is_process_elevated() {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Some(base.join("HandPulse").join("logs"))
    } else {
        std::env::var_os("LOCALAPPDATA")
            .map(|value| PathBuf::from(value).join("HandPulse").join("logs"))
    }
}

/// 初始化日志与 panic 钩子；重复调用无副作用。
pub fn init() {
    let Some(dir) = log_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("capture-helper.log");
    rotate(&path);
    if LOG_PATH.set(path).is_err() {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let exe = std::env::current_exe()
        .map(|p| redact_path(&p))
        .unwrap_or_else(|e| format!("<{e}>"));
    log(format!(
        "start pid={} elevated={} exe={exe} args={args:?}",
        std::process::id(),
        is_process_elevated(),
    ));

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log(format!("PANIC {info}"));
        default_hook(info);
    }));
}

/// 追加一行日志；未初始化时静默丢弃（测试/库调用不写文件）。
/// 同时写文件、并在有控制台时打印；没有控制台也不会 panic。
pub fn say(message: impl AsRef<str>) {
    log(message.as_ref());
    if CONSOLE.load(Ordering::Relaxed) {
        let _ = writeln!(std::io::stdout(), "{}", message.as_ref());
    }
}

pub fn log(message: impl AsRef<str>) {
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    let _guard = WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            file,
            "{} {}",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            message.as_ref()
        );
    }
}

/// 从命令行启动时，把 stdout/stderr 接回父进程的控制台。
#[cfg(windows)]
pub fn attach_console() {
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    use windows::core::{HSTRING, PCWSTR};

    unsafe {
        if windows::Win32::System::Console::AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        CONSOLE.store(true, Ordering::Relaxed);
        let out_name = HSTRING::from("CONOUT$");
        let in_name = HSTRING::from("CONIN$");
        if let Ok(handle) = CreateFileW(
            PCWSTR(out_name.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        ) {
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, handle);
            let _ = SetStdHandle(STD_ERROR_HANDLE, handle);
        }
        if let Ok(handle) = CreateFileW(
            PCWSTR(in_name.as_ptr()),
            FILE_GENERIC_READ.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            Default::default(),
            None,
        ) {
            let _ = SetStdHandle(STD_INPUT_HANDLE, handle);
        }
    }
}

#[cfg(not(windows))]
pub fn attach_console() {}

/// 统一输出入口：无控制台时只写日志，不 panic。
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {
        $crate::diag::say(format!($($arg)*))
    };
}

fn rotate(path: &PathBuf) {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let too_big = fs::metadata(path)
        .map(|meta| meta.len() > MAX_BYTES)
        .unwrap_or(false);
    if too_big {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
}
