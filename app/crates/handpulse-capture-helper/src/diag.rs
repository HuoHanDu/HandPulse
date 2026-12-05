//! 诊断日志 + 无控制台启动支持。
//!
//! helper 是 GUI 子系统程序：计划任务 / `runas` 启动时不应该弹出 cmd 窗口。
//! 代价是没有控制台，所以关键事件写到
//! `%LOCALAPPDATA%\HandPulse\logs\capture-helper.log`；
//! 从命令行启动（父进程有控制台）时再把标准输出/错误接回控制台，
//! 保留 `--help` / `--echo-test` 的可用性。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
/// 是否成功附加到父控制台（决定是否同时打印到 stdout）。
static CONSOLE: AtomicBool = AtomicBool::new(false);
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 日志目录：`%LOCALAPPDATA%\HandPulse\logs`。
pub fn log_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|value| PathBuf::from(value).join("HandPulse").join("logs"))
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
    log(format!(
        "start pid={} exe={} args={args:?} user={}\\{}",
        std::process::id(),
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("<{e}>")),
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default(),
    ));
    log(format!("whoami: {}", whoami()));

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

#[cfg(windows)]
fn whoami() -> String {
    use std::os::windows::process::CommandExt;
    let output = std::process::Command::new("whoami.exe")
        .args(["/user", "/fo", "csv", "/nh"])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .output();
    match output {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        Ok(output) => format!("whoami 退出码 {:?}", output.status.code()),
        Err(err) => format!("whoami 失败：{err}"),
    }
}

#[cfg(not(windows))]
fn whoami() -> String {
    format!(
        "{}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    )
}
