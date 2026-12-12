//! `handpulse-capture-helper` 可执行入口。
//!
//! 用法：
//!
//! ```text
//! handpulse-capture-helper [--helper] [--simulate]
//!                          [--pipe <name>] [--client-timeout <secs>] [--hello-timeout <secs>]
//! handpulse-capture-helper --echo-test [--duration <secs>] [--quiet] [--pipe <name>]
//! handpulse-capture-helper --register-capture-task | --configure-autostart | --remove-autostart
//! ```
//!
//! helper 是 asInvoker 清单：**是否以管理员权限采集由启动方式决定**（docs/12 §2）。
//! - 普通 `CreateProcess` 启动 → 普通权限采集（不弹 UAC）；
//! - 计划任务 `HandPulse-Capture`（`RunLevel=HighestAvailable`）启动 → 管理员采集。
//!
//! 三个任务模式都由 helper 自己在管理员权限下完成，所以各弹一次 UAC（主程序全程 asInvoker）：
//! - `--register-capture-task`：注册**按需任务**（无 LogonTrigger）并触发一次；
//! - `--configure-autostart`：注册**登录任务**（LogonTrigger）并触发；
//! - `--remove-autostart`：删除任务。

// 计划任务 / runas 启动时不要弹 cmd 窗口；从命令行启动时 diag::attach_console 会把输出接回来。
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;
use std::time::Duration;

use handpulse_capture_helper::autostart;
use handpulse_capture_helper::capture::CaptureMode;
use handpulse_capture_helper::diag;
use handpulse_capture_helper::say;
use handpulse_capture_helper::{
    EchoOptions, HelperError, HelperOptions, run_echo_client, run_helper,
};

fn main() -> ExitCode {
    diag::attach_console();
    diag::init();
    match run() {
        Ok(code) => {
            diag::log("exit ok");
            code
        }
        Err(message) => {
            diag::log(format!("fatal: {message}"));
            say!("[handpulse-capture] {message}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<ExitCode, String> {
    let config = parse_args(std::env::args().skip(1))?;
    match config.mode {
        Mode::RegisterCaptureTask => {
            // 按需任务：完整采集但不开机自启；主程序启动时用 schtasks /Run 触发。
            diag::log("register-capture-task begin");
            autostart::register_task(false).map_err(|e| {
                diag::log(format!("register-capture-task failed: {e}"));
                e.to_string()
            })?;
            say!(
                "[handpulse-capture] 已注册计划任务 {}（按需启动，以管理员权限采集）",
                autostart::CAPTURE_TASK
            );
            Ok(ExitCode::SUCCESS)
        }
        Mode::ConfigureAutostart => {
            // 登录任务：完整采集 + 开机自启（带 LogonTrigger）。
            diag::log("configure-autostart begin");
            autostart::register_task(true).map_err(|e| {
                diag::log(format!("configure-autostart failed: {e}"));
                e.to_string()
            })?;
            say!(
                "[handpulse-capture] 已注册计划任务 {}（登录时以管理员权限启动）",
                autostart::CAPTURE_TASK
            );
            Ok(ExitCode::SUCCESS)
        }
        Mode::RemoveAutostart => {
            diag::log("remove-autostart begin");
            autostart::remove().map_err(|e| {
                diag::log(format!("remove-autostart failed: {e}"));
                e.to_string()
            })?;
            say!("[handpulse-capture] 已删除采集组件计划任务");
            Ok(ExitCode::SUCCESS)
        }
        Mode::Echo => {
            let options = EchoOptions {
                pipe_name: config.pipe.clone(),
                connect_timeout: config.client_timeout,
                duration: config.echo_duration,
                heartbeat_interval: Duration::from_secs(2),
                quiet: config.quiet,
            };
            let summary = run_echo_client(&options).map_err(|e| e.to_string())?;
            say!(
                "[echo] helper v{} elevated={}，共收到 {} 帧、{} 个数据桶、{} 个 ack；移动 {:.1}px / {} 帧 / {} 个热力采样；轨迹 {} 点",
                summary.helper_version,
                summary.helper_elevated,
                summary.frames.values().sum::<u64>(),
                summary.buckets.len(),
                summary.acks,
                summary.move_px,
                summary.move_frames,
                summary.move_samples,
                summary.trace_points
            );
            for (kind, count) in &summary.frames {
                say!("[echo]   {kind}: {count}");
            }
            for bucket in &summary.buckets {
                say!(
                    "[echo]   Bucket {} actions={} ts={}",
                    bucket.device,
                    bucket.actions,
                    bucket.ts
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Mode::Helper => {
            // 旧版「整程序以管理员启动」任务已被新架构取代，helper 有管理员权限时顺手清掉。
            autostart::cleanup_legacy_task();
            // 旧版本注册的任务没有收紧 ACL，每次以管理员启动时补一次（幂等）。
            autostart::harden_task_acl();
            if !config.simulate && !acquire_single_instance() {
                diag::log("single-instance mutex already held，退出");
                say!("[handpulse-capture] 已有采集组件在运行，本次退出");
                return Ok(ExitCode::SUCCESS);
            }
            diag::log(format!(
                "helper mode start simulate={} pipe={:?} client_timeout={}s",
                config.simulate,
                config.pipe,
                config.client_timeout.as_secs()
            ));
            let mut options = HelperOptions {
                pipe_name: config.pipe.clone(),
                client_timeout: config.client_timeout,
                hello_timeout: config.hello_timeout,
                ..HelperOptions::default()
            };
            if config.simulate {
                options.capture = CaptureMode::simulated_demo();
            }
            say!(
                "[handpulse-capture] 等待主程序连接（模拟采集={}，无客户端 {}s 后退出）",
                config.simulate,
                config.client_timeout.as_secs()
            );
            let accept_deadline = std::time::Instant::now() + config.client_timeout;
            // 客户端校验失败（陌生进程连管道）只重试等待，不能让 helper 退出：
            // 否则同用户任意进程连一次管道就能打断采集（DoS）；但总等待时间受限于 client_timeout，
            // 防止非特权进程反复连接将 helper 永久吊活。
            let result = loop {
                let remaining =
                    accept_deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break Err(HelperError::ClientTimeout);
                }
                options.client_timeout = remaining;
                match run_helper(&options) {
                    Ok(outcome) => break Ok(outcome),
                    Err(HelperError::ClientRejected) => {
                        diag::log("客户端校验失败，重新等待主程序连接");
                        continue;
                    }
                    Err(err) => break Err(err),
                }
            };
            match result {
                Ok(outcome) => {
                    say!(
                        "[handpulse-capture] 已退出：reason={:?} client_pid={} frames_sent={} buckets_dropped={} live_dropped={}",
                        outcome.reason,
                        outcome.client_pid,
                        outcome.frames_sent,
                        outcome.buckets_dropped,
                        outcome.live_frames_dropped
                    );
                    Ok(ExitCode::SUCCESS)
                }
                Err(err) => {
                    say!("[handpulse-capture] {err}");
                    if err.is_expected_end() {
                        Ok(ExitCode::SUCCESS)
                    } else {
                        Ok(ExitCode::from(exit_code_for(&err)))
                    }
                }
            }
        }
    }
}

fn exit_code_for(err: &HelperError) -> u8 {
    if err.is_expected_end() {
        0
    } else {
        1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Helper,
    Echo,
    RegisterCaptureTask,
    ConfigureAutostart,
    RemoveAutostart,
}

#[derive(Debug)]
struct Config {
    mode: Mode,
    pipe: Option<String>,
    client_timeout: Duration,
    hello_timeout: Duration,
    echo_duration: Duration,
    quiet: bool,
    simulate: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::Helper,
            pipe: None,
            client_timeout: Duration::from_secs(30),
            hello_timeout: Duration::from_secs(3),
            echo_duration: Duration::from_secs(5),
            quiet: false,
            simulate: false,
        }
    }
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Config, String> {
    let mut config = Config::default();
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--helper" => config.mode = Mode::Helper,
            "--echo-test" => config.mode = Mode::Echo,
            autostart::REGISTER_ARG => config.mode = Mode::RegisterCaptureTask,
            autostart::AUTOSTART_ARG => config.mode = Mode::ConfigureAutostart,
            autostart::REMOVE_ARG => config.mode = Mode::RemoveAutostart,
            "--simulate" => config.simulate = true,
            "--quiet" => config.quiet = true,
            "--pipe" => config.pipe = Some(next_value(&mut args, "--pipe")?),
            "--client-timeout" => {
                config.client_timeout = seconds(&next_value(&mut args, "--client-timeout")?)?
            }
            "--hello-timeout" => {
                config.hello_timeout = seconds(&next_value(&mut args, "--hello-timeout")?)?
            }
            "--duration" => config.echo_duration = seconds(&next_value(&mut args, "--duration")?)?,
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => return Err(format!("未知参数：{other}（用 --help 查看用法）")),
        }
    }
    Ok(config)
}

fn next_value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next().ok_or_else(|| format!("{flag} 缺少取值"))
}

fn seconds(value: &str) -> Result<Duration, String> {
    let seconds: u64 = value
        .parse()
        .map_err(|_| format!("需要秒数，实际是：{value}"))?;
    Ok(Duration::from_secs(seconds.max(1)))
}

fn print_help() {
    say!(
        "handpulse-capture-helper {}\n\
         \n\
         用法：\n\
           handpulse-capture-helper [--helper] [--simulate] [--pipe <name>] \\\n\
                                    [--client-timeout <secs>] [--hello-timeout <secs>]\n\
           handpulse-capture-helper --echo-test [--duration <secs>] [--quiet] [--pipe <name>]\n\
           handpulse-capture-helper --register-capture-task | --configure-autostart | --remove-autostart\n\
         \n\
         说明：\n\
           --helper          采集组件模式（默认），等主程序通过命名管道连接\n\
                             （权限由启动方式决定：普通启动=普通采集，计划任务启动=管理员采集）\n\
           --simulate        用脚本事件代替真实键鼠（测试/演示）\n\
           --echo-test       作为测试客户端连接 helper，打印帧统计\n\
           --register-capture-task  注册 HandPulse-Capture 按需任务（无登录触发，一次 UAC）\n\
           --configure-autostart    注册 HandPulse-Capture 登录任务（登录后静默启动，一次 UAC）\n\
           --remove-autostart       删除计划任务（一次 UAC）\n\
           --pipe            覆盖管道名（默认 handpulse-capture-v1-<会话 id>）",
        env!("CARGO_PKG_VERSION")
    );
}

/// 单实例：同名命名互斥量；进程存活期间持有（不 CloseHandle）。
#[cfg(windows)]
fn acquire_single_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::{HSTRING, PCWSTR};

    let session = handpulse_capture_ipc::current_session_id().unwrap_or(0);
    let name = HSTRING::from(format!(r"Local\HandPulse-Capture-Helper-{session}"));
    match unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) } {
        Ok(_handle) => {
            let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            !already
        }
        Err(err) => {
            // 高权限实例已持有同名互斥量时，普通权限 CreateMutexW 会报 ERROR_ACCESS_DENIED，
            // 必须视为已有实例在运行。
            let denied = (err.code().0 as u32) == (0x8007_0000 | ERROR_ACCESS_DENIED.0)
                || unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
            !denied
        }
    }
}

#[cfg(not(windows))]
fn acquire_single_instance() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config, String> {
        parse_args(args.iter().map(|arg| (*arg).to_string()))
    }

    #[test]
    fn defaults_to_helper_mode() {
        let config = parse(&[]).expect("默认参数应当可解析");
        assert_eq!(config.mode, Mode::Helper);
        assert_eq!(config.pipe, None);
        assert_eq!(config.client_timeout, Duration::from_secs(30));
        assert_eq!(config.hello_timeout, Duration::from_secs(3));
        assert!(!config.simulate);
        assert!(!config.quiet);
    }

    #[test]
    fn parses_register_capture_task() {
        // 主程序按这个字符串调用（docs/12 §4）：注册按需任务，不带登录触发。
        assert_eq!(
            parse(&["--register-capture-task"])
                .expect("应当可解析")
                .mode,
            Mode::RegisterCaptureTask
        );
        assert_eq!(autostart::REGISTER_ARG, "--register-capture-task");
    }

    #[test]
    fn parses_autostart_and_remove_modes() {
        assert_eq!(
            parse(&["--configure-autostart"]).expect("应当可解析").mode,
            Mode::ConfigureAutostart
        );
        assert_eq!(
            parse(&["--remove-autostart"]).expect("应当可解析").mode,
            Mode::RemoveAutostart
        );
        assert_eq!(autostart::AUTOSTART_ARG, "--configure-autostart");
        assert_eq!(autostart::REMOVE_ARG, "--remove-autostart");
    }

    #[test]
    fn parses_helper_and_echo_modes() {
        assert_eq!(parse(&["--helper"]).expect("应当可解析").mode, Mode::Helper);
        assert_eq!(
            parse(&["--echo-test"]).expect("应当可解析").mode,
            Mode::Echo
        );
    }

    #[test]
    fn parses_helper_options() {
        let config = parse(&[
            "--helper",
            "--simulate",
            "--quiet",
            "--pipe",
            r"\\.\pipe\handpulse-test",
            "--client-timeout",
            "12",
            "--hello-timeout",
            "4",
            "--duration",
            "7",
        ])
        .expect("应当可解析");
        assert_eq!(config.mode, Mode::Helper);
        assert_eq!(config.pipe.as_deref(), Some(r"\\.\pipe\handpulse-test"));
        assert_eq!(config.client_timeout, Duration::from_secs(12));
        assert_eq!(config.hello_timeout, Duration::from_secs(4));
        assert_eq!(config.echo_duration, Duration::from_secs(7));
        assert!(config.simulate);
        assert!(config.quiet);
    }

    #[test]
    fn rejects_unknown_arg_and_missing_value() {
        let err = parse(&["--not-a-flag"]).expect_err("未知参数应当报错");
        assert!(err.contains("--not-a-flag"), "实际：{err}");
        let err = parse(&["--pipe"]).expect_err("缺少取值应当报错");
        assert!(err.contains("--pipe"), "实际：{err}");
        let err = parse(&["--client-timeout", "abc"]).expect_err("非法秒数应当报错");
        assert!(err.contains("abc"), "实际：{err}");
    }
}
