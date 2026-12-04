//! 命名管道传输层集成测试：真实创建管道、真实收发帧。

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use handpulse_capture_ipc::{IpcError, PipeServer, connect};
use handpulse_capture_protocol::{ClientHello, ClientMessage, Frame, HelperMessage, Kind};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn unique_name(tag: &str) -> String {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!(
        r"\\.\pipe\handpulse-test-{}-{}-{}",
        std::process::id(),
        tag,
        id
    )
}

fn client_hello() -> ClientMessage {
    ClientMessage::Hello(ClientHello {
        protocol: handpulse_capture_protocol::PROTOCOL_VERSION,
        app_version: "0.9.25".into(),
        client_pid: std::process::id(),
    })
}

#[test]
fn roundtrip_small_and_large_frames() {
    let name = unique_name("roundtrip");
    let server_name = name.clone();
    let server = std::thread::spawn(move || {
        let server = PipeServer::create(&server_name).expect("create server");
        let conn = server.accept(Duration::from_secs(5)).expect("accept");
        assert!(conn.client_pid() > 0, "服务端应能读到客户端 PID");
        let (mut reader, mut writer) = conn.split().expect("split");
        // 收 ClientHello
        let frame = reader
            .read_frame(Duration::from_secs(5))
            .expect("read hello");
        assert_eq!(frame.kind, Kind::ClientHello);
        // 回 Pong
        writer
            .write_frame(
                &HelperMessage::Pong.encode().unwrap(),
                Duration::from_secs(5),
            )
            .expect("write pong");
        // 发 1MB 大帧，验证分块读写
        let big = Frame::new(Kind::LiveFrame, vec![7u8; 1024 * 1024]).unwrap();
        writer
            .write_frame(&big, Duration::from_secs(5))
            .expect("write big frame");
        // 等客户端断开
        let _ = reader.read_frame(Duration::from_secs(5));
    });

    let conn = connect(&name, Duration::from_secs(5)).expect("client connect");
    let (mut reader, mut writer) = conn.split().expect("split");
    writer
        .write_frame(&client_hello().encode().unwrap(), Duration::from_secs(5))
        .expect("write hello");

    let pong = reader
        .read_frame(Duration::from_secs(5))
        .expect("read pong");
    assert_eq!(pong.kind, Kind::Pong);

    let big = reader.read_frame(Duration::from_secs(5)).expect("read big");
    assert_eq!(big.kind, Kind::LiveFrame);
    assert_eq!(big.payload.len(), 1024 * 1024);
    assert!(big.payload.iter().all(|b| *b == 7));

    drop(reader);
    drop(writer);
    server.join().expect("server thread");
}

#[test]
fn connect_times_out_when_no_server() {
    let name = unique_name("no-server");
    let started = Instant::now();
    let err = connect(&name, Duration::from_millis(200)).expect_err("应当超时");
    assert!(matches!(err, IpcError::ClientTimeout), "实际: {err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn accept_times_out_when_no_client() {
    let name = unique_name("no-client");
    let server = PipeServer::create(&name).expect("create server");
    let started = Instant::now();
    let err = server
        .accept(Duration::from_millis(200))
        .expect_err("应当超时");
    assert!(matches!(err, IpcError::ClientTimeout), "实际: {err:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn second_server_on_same_name_is_rejected() {
    let name = unique_name("single-instance");
    let _first = PipeServer::create(&name).expect("first server");
    let err = PipeServer::create(&name).expect_err("同名第二个实例应当失败");
    assert!(matches!(err, IpcError::AlreadyRunning), "实际: {err:?}");
}

#[test]
fn client_sees_disconnect_when_server_closes() {
    let name = unique_name("disconnect");
    let server_name = name.clone();
    let server = std::thread::spawn(move || {
        let server = PipeServer::create(&server_name).expect("create server");
        let conn = server.accept(Duration::from_secs(5)).expect("accept");
        // 立刻关闭连接
        drop(conn);
    });

    let conn = connect(&name, Duration::from_secs(5)).expect("client connect");
    let (mut reader, _writer) = conn.split().expect("split");
    let err = reader
        .read_frame(Duration::from_secs(2))
        .expect_err("服务端关闭后读应失败");
    assert!(
        matches!(err, IpcError::Disconnected | IpcError::ReadTimeout),
        "实际: {err:?}"
    );
    server.join().expect("server thread");
}

#[test]
fn reader_times_out_when_peer_idle() {
    let name = unique_name("idle");
    let server_name = name.clone();
    let server = std::thread::spawn(move || {
        let server = PipeServer::create(&server_name).expect("create server");
        let conn = server.accept(Duration::from_secs(5)).expect("accept");
        let (reader, _writer) = conn.split().expect("split");
        std::thread::sleep(Duration::from_millis(800));
        drop(reader);
    });

    let conn = connect(&name, Duration::from_secs(5)).expect("client connect");
    let (mut reader, _writer) = conn.split().expect("split");
    let started = Instant::now();
    let err = reader
        .read_frame(Duration::from_millis(200))
        .expect_err("对端静默时应读超时");
    assert!(matches!(err, IpcError::ReadTimeout), "实际: {err:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
    server.join().expect("server thread");
}
