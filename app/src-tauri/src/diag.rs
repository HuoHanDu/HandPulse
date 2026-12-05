//! 主程序诊断日志。
//!
//! release 没有控制台，helper 连接失败时只能看到 UI 的“连接中…”。
//! 关键事件写到 `%LOCALAPPDATA%\HandPulse\logs\capture-client.log`，
//! helper 的日志在同目录 `capture-helper.log`，两份一起看能定位握手/权限问题。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub fn log_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|value| PathBuf::from(value).join("HandPulse").join("logs"))
}

pub fn init() {
    let Some(dir) = log_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("capture-client.log");
    rotate(&path);
    if LOG_PATH.set(path).is_err() {
        return;
    }
    log(format!(
        "app start version={} pid={} exe={}",
        env!("CARGO_PKG_VERSION"),
        std::process::id(),
        std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|e| format!("<{e}>"))
    ));
    log(format!(
        "user={}\\{}",
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default()
    ));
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

fn rotate(path: &PathBuf) {
    const MAX_BYTES: u64 = 4 * 1024 * 1024;
    let too_big = fs::metadata(path)
        .map(|meta| meta.len() > MAX_BYTES)
        .unwrap_or(false);
    if too_big {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
}
