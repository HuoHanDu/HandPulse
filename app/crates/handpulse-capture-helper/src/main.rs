//! `handpulse-capture-helper` 可执行入口。
//!
//! 用法：
//!
//! ```text
//! handpulse-capture-helper [--helper] [--simulate]
//!                          [--pipe <name>] [--client-timeout <secs>] [--hello-timeout <secs>]
//! handpulse-capture-helper --echo-test [--duration <secs>] [--quiet] [--pipe <name>]
//! handpulse-capture-helper --configure-autostart | --remove-autostart
//! ```
//!
//! helper 带 `requireAdministrator` 清单：普通模式需要管理员权限；两个 autostart 模式
//! 会弹一次 UAC 注册/删除 `HandPulse-Capture` 计划任务（主程序自己始终 asInvoker）。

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
        Mode::ConfigureAutostart => {
            diag::log("configure-autostart begin");
            autostart::configure().map_err(|e| {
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
                "[echo] helper v{} elevated={}，共收到 {} 帧、{} 个数据桶、{} 个 ack",
                summary.helper_version,
                summary.helper_elevated,
                summary.frames.values().sum::<u64>(),
                summary.buckets.len(),
                summary.acks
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
            // 客户端校验失败（陌生进程连管道）只重试等待，不能让 helper 退出：
            // 否则同用户任意进程连一次管道就能打断采集（DoS）。
            let result = loop {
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
                    let code = exit_code_for(&err);
                    say!("[handpulse-capture] {err}");
                    Ok(ExitCode::from(code))
                }
            }
        }
    }
}

fn exit_code_for(err: &HelperError) -> u8 {
    match err {
        HelperError::AlreadyRunning => 2,
        HelperError::ClientTimeout | HelperError::HelloTimeout => 3,
        _ => 1,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Helper,
    Echo,
    ConfigureAutostart,
    RemoveAutostart,
}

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
            "--configure-autostart" => config.mode = Mode::ConfigureAutostart,
            "--remove-autostart" => config.mode = Mode::RemoveAutostart,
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
           handpulse-capture-helper --configure-autostart | --remove-autostart\n\
         \n\
         说明：\n\
           --helper          采集组件模式（默认），等主程序通过命名管道连接\n\
           --simulate        用脚本事件代替真实键鼠（测试/演示）\n\
           --echo-test       作为测试客户端连接 helper，打印帧统计\n\
           --configure-autostart  注册 HandPulse-Capture 计划任务（一次 UAC）\n\
           --remove-autostart     删除计划任务（一次 UAC）\n\
           --pipe            覆盖管道名（默认 handpulse-capture-v1-<会话 id>）",
        env!("CARGO_PKG_VERSION")
    );
}

/// 单实例：同名命名互斥量；进程存活期间持有（不 CloseHandle）。
#[cfg(windows)]
fn acquire_single_instance() -> bool {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::{HSTRING, PCWSTR};

    let session = handpulse_capture_ipc::current_session_id().unwrap_or(0);
    let name = HSTRING::from(format!(r"Local\HandPulse-Capture-Helper-{session}"));
    match unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) } {
        Ok(_handle) => {
            let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            !already
        }
        Err(_) => true,
    }
}

#[cfg(not(windows))]
fn acquire_single_instance() -> bool {
    true
}
