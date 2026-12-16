//! 出站写线程：整个进程只有它写管道，保证帧不会交错。
//!
//! 队列有界（`OUTBOUND_CAPACITY`）：Live 帧满了直接丢，数据桶满了由 core 计入
//! `Shared::dropped`；退出时先 `stop` 再 join，把已入队的数据桶尽量写完。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, bounded};
use handpulse_capture_ipc::FrameWriter;
use handpulse_capture_protocol::{Frame, HelperMessage};

use crate::{HelperError, OUTBOUND_CAPACITY};

/// 出站通道句柄（只暴露 Sender 给 sink，写线程自己拿 Receiver）。
pub struct Outbound {
    tx: Sender<Frame>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<WriterReport>>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WriterReport {
    pub sent: u64,
}

impl Outbound {
    pub fn spawn(writer: FrameWriter, write_timeout: Duration) -> Self {
        let (tx, rx) = bounded::<Frame>(OUTBOUND_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let handle = std::thread::Builder::new()
            .name("hp-pipe-writer".into())
            .spawn(move || writer_loop(writer, rx, thread_stop, write_timeout))
            .expect("spawn hp-pipe-writer");
        Self {
            tx,
            stop,
            handle: Some(handle),
        }
    }

    pub fn sender(&self) -> Sender<Frame> {
        self.tx.clone()
    }

    /// 控制消息 / 握手：走阻塞发送（队列里只有少量控制帧）。
    pub fn send(&self, message: HelperMessage) -> Result<(), HelperError> {
        let frame = message.encode()?;
        self.tx.send(frame).map_err(|_| HelperError::ClientGone)
    }

    /// 非关键数据（轨迹块）：队列满就丢弃，绝不阻塞采集/状态线程。
    pub fn try_send(&self, message: HelperMessage) -> bool {
        match message.encode() {
            Ok(frame) => self.tx.try_send(frame).is_ok(),
            Err(_) => false,
        }
    }

    /// 停止写线程并尽量排空队列；返回成功写出的帧数。
    pub fn shutdown(mut self) -> u64 {
        self.stop.store(true, Ordering::Relaxed);
        match self.handle.take() {
            Some(handle) => handle.join().map(|report| report.sent).unwrap_or(0),
            None => 0,
        }
    }
}

#[cfg(windows)]
fn set_below_normal_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

fn writer_loop(
    mut writer: FrameWriter,
    rx: Receiver<Frame>,
    stop: Arc<AtomicBool>,
    write_timeout: Duration,
) -> WriterReport {
    #[cfg(windows)]
    set_below_normal_priority();

    let mut sent = 0u64;
    let mut dead = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(frame) => {
                if !write_one(&mut writer, &frame, write_timeout) {
                    dead = true;
                    break;
                }
                sent += 1;
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if stop.load(Ordering::Relaxed) {
                    for frame in rx.try_iter() {
                        if !write_one(&mut writer, &frame, write_timeout) {
                            dead = true;
                            break;
                        }
                        sent += 1;
                    }
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    if dead {
        // 唤醒可能阻塞在 5 秒心跳读里的控制线程，让它走断开收尾。
        writer.cancel_pending_io();
    }
    WriterReport { sent }
}

fn write_one(writer: &mut FrameWriter, frame: &Frame, timeout: Duration) -> bool {
    writer.write_frame(frame, timeout).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use handpulse_capture_protocol::Kind;

    #[test]
    fn writer_report_default_is_zero() {
        assert_eq!(WriterReport::default().sent, 0);
        assert_eq!(Kind::Pong.as_u16(), 16);
    }
}
