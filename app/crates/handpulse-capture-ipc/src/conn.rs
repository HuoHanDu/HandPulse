//! 连接：overlapped 读写 + 拆帧 + 超时。
//!
//! 读写各占一个线程：读线程只读（控制循环），写线程只写（保证帧不会交错）。
//! 两端共用一个管道 handle，但各自的 OVERLAPPED 独立；写失败时用
//! `CancelIoEx` 唤醒可能正阻塞在 5 秒读超时里的读线程。

use std::sync::Arc;
use std::time::{Duration, Instant};

use handpulse_capture_protocol::{Frame, FrameDecoder};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_NOT_CONNECTED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

use crate::IpcError;
use crate::win32_code;

const ERROR_IO_PENDING_CODE: u32 = 997;
const READ_CHUNK: usize = 16 * 1024;

/// 持有管道 handle 的引用计数；最后一个持有者负责 CloseHandle。
#[derive(Debug)]
pub(crate) struct PipeHandle(pub HANDLE);

// Windows 内核 handle 本身可以跨线程使用（ReadFile/WriteFile/CloseHandle 都是线程安全的）；
// windows-rs 把 HANDLE 定义成裸指针包装，因此需要显式声明。
unsafe impl Send for PipeHandle {}
unsafe impl Sync for PipeHandle {}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug)]
pub struct PipeConnection {
    pipe: Arc<PipeHandle>,
    client_pid: u32,
}

impl PipeConnection {
    pub(crate) fn adopt(handle: HANDLE) -> Result<Self, IpcError> {
        if handle.is_invalid() {
            return Err(IpcError::Internal("无效的管道 handle".into()));
        }
        Ok(Self {
            pipe: Arc::new(PipeHandle(handle)),
            client_pid: 0,
        })
    }

    /// 已连接客户端的进程 id（服务端才有）。
    pub fn client_pid(&self) -> u32 {
        self.client_pid
    }

    /// 通过 `GetNamedPipeClientProcessId` 读取并缓存客户端 PID。
    pub fn query_client_pid(&mut self) -> Result<u32, IpcError> {
        let mut pid = 0u32;
        unsafe { GetNamedPipeClientProcessId(self.pipe.0, &mut pid)? };
        if pid == 0 {
            return Err(IpcError::Internal("客户端 PID 为 0".into()));
        }
        self.client_pid = pid;
        Ok(pid)
    }

    /// 通过 `GetNamedPipeServerProcessId` 读取内核认证的服务端 PID（客户端防伪造管道校验用）。
    pub fn query_server_pid(&self) -> Result<u32, IpcError> {
        let mut pid = 0u32;
        unsafe { GetNamedPipeServerProcessId(self.pipe.0, &mut pid)? };
        if pid == 0 {
            return Err(IpcError::Internal("服务端 PID 为 0".into()));
        }
        Ok(pid)
    }

    pub fn split(self) -> Result<(FrameReader, FrameWriter), IpcError> {
        let reader = FrameReader::new(self.pipe.clone(), self.client_pid)?;
        let writer = FrameWriter::new(self.pipe)?;
        Ok((reader, writer))
    }
}

#[derive(Debug)]
pub struct FrameReader {
    pipe: Arc<PipeHandle>,
    decoder: FrameDecoder,
    event: HANDLE,
    client_pid: u32,
}

impl FrameReader {
    fn new(pipe: Arc<PipeHandle>, client_pid: u32) -> Result<Self, IpcError> {
        let event = unsafe { CreateEventW(None, true, false, None) }?;
        Ok(Self {
            pipe,
            decoder: FrameDecoder::new(),
            event,
            client_pid,
        })
    }

    pub fn client_pid(&self) -> u32 {
        self.client_pid
    }

    /// 在 `timeout` 内读取一帧；超时返回 `IpcError::ReadTimeout`（心跳判活用它）。
    pub fn read_frame(&mut self, timeout: Duration) -> Result<Frame, IpcError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(frame) = self.decoder.next_frame()? {
                return Ok(frame);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::ReadTimeout);
            }
            let mut buf = [0u8; READ_CHUNK];
            let read = self.read_chunk(&mut buf, remaining)?;
            self.decoder.push(&buf[..read]);
        }
    }

    fn read_chunk(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, IpcError> {
        let handle = self.pipe.0;
        let mut overlapped = OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        };
        unsafe { ResetEvent(self.event)? };
        if let Err(err) =
            unsafe { ReadFile(handle, Some(buf), None, Some(&mut overlapped as *mut _)) }
        {
            match win32_code(&err) {
                Some(ERROR_IO_PENDING_CODE) => {}
                Some(code) if is_disconnect_code(code) => return Err(IpcError::Disconnected),
                _ => return Err(IpcError::Windows(err)),
            }
        }
        wait_and_finish(handle, self.event, &overlapped, timeout, Direction::Read)
    }

    /// 调试用：当前缓存里还没成帧的字节数。
    pub fn buffered(&self) -> usize {
        self.decoder.buffered()
    }
}

// 每个 Reader/Writer 只归属一个线程，但事件 HANDLE 是裸指针，需要显式 Send。
unsafe impl Send for FrameReader {}

impl Drop for FrameReader {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[derive(Debug)]
pub struct FrameWriter {
    pipe: Arc<PipeHandle>,
    event: HANDLE,
}

impl FrameWriter {
    fn new(pipe: Arc<PipeHandle>) -> Result<Self, IpcError> {
        let event = unsafe { CreateEventW(None, true, false, None) }?;
        Ok(Self { pipe, event })
    }

    pub fn write_frame(&mut self, frame: &Frame, timeout: Duration) -> Result<(), IpcError> {
        let bytes = frame.encode();
        self.write_all(&bytes, timeout)
    }

    fn write_all(&mut self, mut data: &[u8], timeout: Duration) -> Result<(), IpcError> {
        let deadline = Instant::now() + timeout;
        while !data.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::WriteTimeout);
            }
            let handle = self.pipe.0;
            let mut overlapped = OVERLAPPED {
                hEvent: self.event,
                ..Default::default()
            };
            unsafe { ResetEvent(self.event)? };
            if let Err(err) =
                unsafe { WriteFile(handle, Some(data), None, Some(&mut overlapped as *mut _)) }
            {
                match win32_code(&err) {
                    Some(ERROR_IO_PENDING_CODE) => {}
                    Some(code) if is_disconnect_code(code) => return Err(IpcError::Disconnected),
                    _ => return Err(IpcError::Windows(err)),
                }
            }
            let written =
                wait_and_finish(handle, self.event, &overlapped, remaining, Direction::Write)?;
            if written == 0 {
                return Err(IpcError::Disconnected);
            }
            data = &data[written..];
        }
        Ok(())
    }

    /// 取消该管道上所有未完成的 I/O（用于写失败后唤醒读线程）。
    pub fn cancel_pending_io(&self) {
        unsafe {
            let _ = CancelIoEx(self.pipe.0, None);
        }
    }
}

unsafe impl Send for FrameWriter {}

impl Drop for FrameWriter {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.event);
        }
    }
}

#[derive(Clone, Copy)]
enum Direction {
    Read,
    Write,
}

fn wait_and_finish(
    handle: HANDLE,
    event: HANDLE,
    overlapped: &OVERLAPPED,
    timeout: Duration,
    direction: Direction,
) -> Result<usize, IpcError> {
    let timeout_ms = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
    let wait = unsafe { WaitForSingleObject(event, timeout_ms) };
    if wait == WAIT_TIMEOUT {
        unsafe {
            let _ = CancelIoEx(handle, Some(overlapped as *const _));
        }
        let mut transferred = 0u32;
        // 必须等取消完成，避免栈上的 OVERLAPPED 先失效；
        // 若 I/O 在 CancelIoEx 生效前已完成并传输了字节，必须返回给调用方，
        // 否则丢弃已读/已写字节会破坏后续帧边界。
        let result = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, true) };
        if result.is_ok() && transferred > 0 {
            return Ok(transferred as usize);
        }
        return Err(match direction {
            Direction::Read => IpcError::ReadTimeout,
            Direction::Write => IpcError::WriteTimeout,
        });
    }
    if wait != WAIT_OBJECT_0 {
        return Err(IpcError::Internal(format!(
            "WaitForSingleObject 返回 {}",
            wait.0
        )));
    }
    let mut transferred = 0u32;
    match unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, false) } {
        Ok(()) => Ok(transferred as usize),
        Err(err) => match win32_code(&err) {
            Some(code) if is_disconnect_code(code) => Err(IpcError::Disconnected),
            _ => Err(IpcError::Windows(err)),
        },
    }
}

fn is_disconnect_code(code: u32) -> bool {
    matches!(
        code,
        x if x == ERROR_BROKEN_PIPE.0
            || x == ERROR_PIPE_NOT_CONNECTED.0
            || x == ERROR_NO_DATA.0
            || x == ERROR_OPERATION_ABORTED.0
    )
}
