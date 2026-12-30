//! helper 端到端测试：真实命名管道 + 模拟输入事件，覆盖握手、控制命令、数据桶、
//! 版本不匹配、Hello 超时、心跳超时与单实例。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use handpulse_capture_core::{Device, KbPayload, decode};
use handpulse_capture_helper::capture::CaptureMode;
use handpulse_capture_helper::sim::demo_script;
use handpulse_capture_helper::{HelperError, HelperOptions, ShutdownReason, run_helper};
use handpulse_capture_ipc::{FrameReader, FrameWriter, IpcError, PipeServer, connect};
use handpulse_capture_protocol::{
    ClientHello, ClientMessage, HelperMessage, PROTOCOL_VERSION, ResetSession, SetTraceEnabled,
    Shutdown, error_codes,
};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn unique_name(tag: &str) -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        r"\\.\pipe\handpulse-e2e-{}-{}-{}",
        std::process::id(),
        tag,
        id
    )
}

struct TestClient {
    reader: FrameReader,
    writer: FrameWriter,
}

impl TestClient {
    fn connect(name: &str) -> Self {
        let conn = connect(name, Duration::from_secs(5)).expect("连接 helper 管道");
        let (reader, writer) = conn.split().expect("split");
        Self { reader, writer }
    }

    fn read(&mut self, timeout: Duration) -> Result<HelperMessage, IpcError> {
        let frame = self.reader.read_frame(timeout)?;
        Ok(HelperMessage::decode(frame).expect("helper → client 帧应当能解码"))
    }

    fn send(&mut self, message: ClientMessage) {
        let frame = message.encode().expect("编码");
        self.writer
            .write_frame(&frame, Duration::from_secs(2))
            .expect("写入管道");
    }

    fn handshake(&mut self) {
        let hello = self.read(Duration::from_secs(2)).expect("HelperHello");
        let HelperMessage::Hello(hello) = hello else {
            panic!("首帧应当是 HelperHello");
        };
        assert_eq!(hello.protocol, PROTOCOL_VERSION);
        self.send(ClientMessage::Hello(ClientHello {
            protocol: PROTOCOL_VERSION,
            app_version: "0.9.25".into(),
            client_pid: std::process::id(),
        }));
    }
}

fn simulated_options(name: &str) -> HelperOptions {
    HelperOptions {
        pipe_name: Some(name.to_string()),
        client_timeout: Duration::from_secs(5),
        hello_timeout: Duration::from_secs(2),
        heartbeat_timeout: Duration::from_secs(2),
        write_timeout: Duration::from_secs(2),
        bucket_seconds: 60,
        capture: CaptureMode::Simulated(demo_script()),
    }
}

#[test]
fn simulated_capture_flows_through_pipe() {
    let name = unique_name("flow");
    let options = simulated_options(&name);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    client.handshake();

    // 等实时帧与统计帧
    let mut saw_live = false;
    let mut saw_stats = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !(saw_live && saw_stats) {
        match client.read(Duration::from_millis(500)) {
            Ok(HelperMessage::Live(_)) => saw_live = true,
            Ok(HelperMessage::Stats(_)) => saw_stats = true,
            Ok(_) => {}
            Err(IpcError::ReadTimeout) => {}
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(saw_live, "应当收到 LiveFrame");
    assert!(saw_stats, "应当收到 CaptureStats");

    // 复位会先关桶（产生 Bucket），再回 Ack
    client.send(ClientMessage::ResetSession(ResetSession { request_id: 42 }));
    let mut buckets = Vec::new();
    let mut acked = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !acked {
        match client.read(Duration::from_millis(500)) {
            Ok(HelperMessage::Bucket(bucket)) => buckets.push(bucket),
            Ok(HelperMessage::Ack(ack)) => {
                assert_eq!(ack.request_id, 42);
                assert!(ack.ok, "ResetSession 应当成功");
                acked = true;
            }
            Ok(_) => {}
            Err(IpcError::ReadTimeout) => {}
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(acked, "ResetSession 应当有 ack");
    assert!(!buckets.is_empty(), "复位前应当 flush 出数据桶");
    let kb = buckets
        .iter()
        .find(|bucket| bucket.device == Device::Kb)
        .expect("应当有键盘桶");
    assert!(kb.actions > 0, "键盘桶动作数应当大于 0");
    let payload: KbPayload = decode(&kb.payload).expect("桶 payload 应当可解码");
    assert!(
        payload.k.values().sum::<u32>() > 0,
        "键盘桶里应当有按键计数"
    );

    // 关闭：先 Ack，再 flush
    client.send(ClientMessage::Shutdown(Shutdown { request_id: 7 }));
    let mut shutdown_acked = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !shutdown_acked {
        match client.read(Duration::from_millis(500)) {
            Ok(HelperMessage::Ack(ack)) => {
                if ack.request_id == 7 {
                    assert!(ack.ok);
                    shutdown_acked = true;
                }
            }
            Ok(_) => {}
            Err(IpcError::ReadTimeout) => {}
            Err(IpcError::Disconnected) => break,
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(shutdown_acked, "Shutdown 应当有 ack");

    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::Requested);
    assert!(outcome.client_pid > 0);
    assert!(outcome.frames_sent > 0);
}

#[test]
fn rejects_protocol_mismatch() {
    let name = unique_name("mismatch");
    let options = simulated_options(&name);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    let hello = client.read(Duration::from_secs(2)).expect("HelperHello");
    assert!(matches!(hello, HelperMessage::Hello(_)));
    client.send(ClientMessage::Hello(ClientHello {
        protocol: PROTOCOL_VERSION + 1,
        app_version: "0.9.25".into(),
        client_pid: std::process::id(),
    }));

    let error = client
        .read(Duration::from_secs(2))
        .expect("应当收到 Error 帧");
    let HelperMessage::Error(error) = error else {
        panic!("应当是 Error 帧");
    };
    assert_eq!(error.code, error_codes::PROTOCOL_MISMATCH);

    let err = helper
        .join()
        .expect("helper 线程")
        .expect_err("应当返回错误");
    assert!(matches!(err, HelperError::Protocol(_)), "实际: {err:?}");
}

#[test]
fn rejects_client_that_never_sends_hello() {
    let name = unique_name("hello-timeout");
    let mut options = simulated_options(&name);
    options.hello_timeout = Duration::from_millis(300);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    let hello = client.read(Duration::from_secs(2)).expect("HelperHello");
    assert!(matches!(hello, HelperMessage::Hello(_)));
    // 不发 ClientHello
    let error = client
        .read(Duration::from_secs(3))
        .expect("应当收到 hello_timeout 错误");
    let HelperMessage::Error(error) = error else {
        panic!("应当是 Error 帧");
    };
    assert_eq!(error.code, error_codes::HELLO_TIMEOUT);

    let err = helper
        .join()
        .expect("helper 线程")
        .expect_err("应当返回错误");
    assert!(matches!(err, HelperError::HelloTimeout), "实际: {err:?}");
}

#[test]
fn exits_when_no_client_connects() {
    let name = unique_name("no-client");
    let mut options = simulated_options(&name);
    options.client_timeout = Duration::from_millis(300);
    let started = Instant::now();
    let err = run_helper(&options).expect_err("没有客户端时应当超时退出");
    assert!(matches!(err, HelperError::ClientTimeout), "实际: {err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn exits_on_heartbeat_timeout() {
    let name = unique_name("heartbeat");
    let mut options = simulated_options(&name);
    options.heartbeat_timeout = Duration::from_millis(300);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    client.handshake();
    // 握手后保持沉默，不发 Ping
    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::HeartbeatTimeout);
}

#[test]
fn shutdown_flushes_current_bucket() {
    let name = unique_name("shutdown-flush");
    let mut options = simulated_options(&name);
    // 只喂一小段键盘事件，然后静默；shutdown 时必须把当前桶 flush 出来。
    options.capture = CaptureMode::Simulated(vec![
        handpulse_capture_helper::sim::ScriptedStep {
            delay_ms: 20,
            event: handpulse_capture_helper::sim::SimEvent::Key {
                key_id: 17,
                down: true,
            },
        },
        handpulse_capture_helper::sim::ScriptedStep {
            delay_ms: 40,
            event: handpulse_capture_helper::sim::SimEvent::Key {
                key_id: 17,
                down: false,
            },
        },
    ]);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    client.handshake();
    std::thread::sleep(Duration::from_millis(250));
    client.send(ClientMessage::Shutdown(Shutdown { request_id: 9 }));

    let mut acked = false;
    let mut buckets = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        // ack 之后 helper 还要 flush，因此收到 ack 也要继续收一小段。
        if acked && !buckets.is_empty() {
            break;
        }
        match client.read(Duration::from_millis(200)) {
            Ok(HelperMessage::Ack(ack)) => {
                assert_eq!(ack.request_id, 9);
                assert!(ack.ok);
                acked = true;
            }
            Ok(HelperMessage::Bucket(bucket)) => buckets.push(bucket),
            Ok(_) => {}
            Err(IpcError::ReadTimeout) => {}
            Err(IpcError::Disconnected) => break,
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(acked, "Shutdown 应当有 ack");
    assert!(!buckets.is_empty(), "退出前应当 flush 出当前桶");
    let kb = buckets
        .iter()
        .find(|bucket| bucket.device == Device::Kb)
        .expect("应当有键盘桶");
    assert!(kb.actions >= 1);

    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::Requested);
    assert_eq!(outcome.buckets_dropped, 0);
}

#[test]
fn reconnect_after_client_disconnect() {
    let name = unique_name("reconnect");

    // 第一轮：客户端握手后直接断开，helper 应当 flush 后退出。
    let options = simulated_options(&name);
    let helper = std::thread::spawn(move || run_helper(&options));
    let mut client = TestClient::connect(&name);
    client.handshake();
    drop(client);
    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("断开后 helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::ClientDisconnected);
    // 断开时写线程已退出，当前桶的投递失败会被计入 dropped（0 或 1 都正常）。
    assert!(outcome.buckets_dropped <= 1);

    // 第二轮：同名管道可以重新创建，新客户端可以正常握手并关闭。
    let options = simulated_options(&name);
    let helper = std::thread::spawn(move || run_helper(&options));
    let mut client = TestClient::connect(&name);
    client.handshake();
    client.send(ClientMessage::Shutdown(Shutdown { request_id: 5 }));
    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("第二轮 helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::Requested);
}

#[test]
fn trace_enable_acks_and_streams_points() {
    let name = unique_name("trace");
    let options = simulated_options(&name);
    let helper = std::thread::spawn(move || run_helper(&options));

    let mut client = TestClient::connect(&name);
    client.handshake();
    // 无交互桌面（部分 CI）拿不到光标位置，跳过而不是误报失败。
    if handpulse_capture_core::windows_raw::cursor_pos().is_none() {
        drop(client);
        let _ = helper.join();
        return;
    }

    client.send(ClientMessage::SetTraceEnabled(SetTraceEnabled {
        request_id: 77,
        enabled: true,
    }));

    let mut acked = false;
    let mut trace_points = 0usize;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline && !(acked && trace_points > 0) {
        match client.read(Duration::from_millis(500)) {
            Ok(HelperMessage::Ack(ack)) if ack.request_id == 77 => {
                assert!(ack.ok, "SetTraceEnabled 应当成功");
                acked = true;
            }
            Ok(HelperMessage::Trace(chunk)) => trace_points += chunk.points.len(),
            Ok(_) => {}
            Err(IpcError::ReadTimeout) => {}
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(acked, "SetTraceEnabled 应当 Ack");
    assert!(
        trace_points > 0,
        "开启轨迹后 simulate 的移动事件应当产生 Trace 帧"
    );

    // 关闭屏障：Ack 后不应再有 Trace 帧（Ack 之前到达的帧允许，读循环里丢弃）。
    client.send(ClientMessage::SetTraceEnabled(SetTraceEnabled {
        request_id: 79,
        enabled: false,
    }));
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut stop_acked = false;
    while Instant::now() < deadline && !stop_acked {
        match client.read(Duration::from_millis(500)) {
            Ok(HelperMessage::Ack(ack)) if ack.request_id == 79 => {
                assert!(ack.ok, "停止轨迹采集应在屏障确认后成功");
                stop_acked = true;
            }
            Ok(_) | Err(IpcError::ReadTimeout) => {}
            Err(err) => panic!("读取失败：{err}"),
        }
    }
    assert!(stop_acked, "SetTraceEnabled(false) 应当 Ack");
    let quiet_until = Instant::now() + Duration::from_millis(400);
    while Instant::now() < quiet_until {
        match client.read(Duration::from_millis(100)) {
            Ok(HelperMessage::Trace(_)) => panic!("停采 Ack 之后不应再出现 Trace 帧"),
            Ok(_) | Err(IpcError::ReadTimeout) => {}
            Err(_) => break,
        }
    }

    // 收尾：请求关闭，避免 helper 等心跳超时。
    client.send(ClientMessage::Shutdown(Shutdown { request_id: 78 }));
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        match client.read(Duration::from_millis(300)) {
            Ok(HelperMessage::Ack(ack)) if ack.request_id == 78 => break,
            Ok(_) | Err(IpcError::ReadTimeout) => {}
            Err(_) => break,
        }
    }
    let outcome = helper
        .join()
        .expect("helper 线程")
        .expect("helper 应当正常退出");
    assert_eq!(outcome.reason, ShutdownReason::Requested);
}

#[cfg(windows)]
#[test]
fn helper_process_is_per_monitor_dpi_aware() {
    use std::process::{Command, Stdio};
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::HiDpi::{GetProcessDpiAwareness, PROCESS_PER_MONITOR_DPI_AWARE};

    let name = unique_name("dpi-aware");
    let mut child = Command::new(env!("CARGO_BIN_EXE_handpulse-capture-helper"))
        .args(["--helper", "--simulate", "--quiet", "--pipe", &name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("启动 helper");
    std::thread::sleep(Duration::from_millis(800));

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, child.id()) }
        .expect("打开 helper 进程");
    let awareness = unsafe { GetProcessDpiAwareness(Some(handle)) }.expect("查询 DPI 感知");
    unsafe {
        let _ = CloseHandle(handle);
    }
    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(
        awareness, PROCESS_PER_MONITOR_DPI_AWARE,
        "helper 必须和主程序一样是 Per-Monitor DPI 感知，否则轨迹坐标会被 Windows 缩放"
    );
}

#[test]
fn refuses_to_start_when_pipe_is_taken() {
    let name = unique_name("already-running");
    let _occupied = PipeServer::create(&name).expect("占用管道名");
    let options = simulated_options(&name);
    let err = run_helper(&options).expect_err("同名管道已存在时应当拒绝启动");
    assert!(matches!(err, HelperError::AlreadyRunning), "实际: {err:?}");
}
