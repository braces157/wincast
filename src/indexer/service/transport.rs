use super::{NTFS_PIPE_NAME, codec::MAX_FRAME_BYTES, to_wide_null};
use anyhow::{Context, Result, anyhow, bail};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

const IO_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn send_pipe_request(payload: &[u8]) -> Result<Vec<u8>> {
    send_pipe_request_to(NTFS_PIPE_NAME, payload)
}

pub(super) fn send_pipe_request_to(pipe_name: &str, payload: &[u8]) -> Result<Vec<u8>> {
    let wide = to_wide_null(pipe_name);
    // Quick non-blocking wait check so missing service fails in <1ms.
    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 25) };
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .context("connect to Wincast NTFS pipe")?;
    if handle == INVALID_HANDLE_VALUE {
        return Err(anyhow!("invalid pipe handle"));
    }
    let result = (|| {
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?;
        let io = PipeIo::new(handle, event, None);
        let response = io.write_frame(payload).and_then(|()| io.read_frame());
        let _ = unsafe { CloseHandle(event) };
        response
    })();
    let _ = unsafe { CloseHandle(handle) };
    result
}

pub(super) struct PipeIo {
    pipe: HANDLE,
    event: HANDLE,
    stop: Option<HANDLE>,
    deadline: Instant,
}

impl PipeIo {
    pub(super) fn new(pipe: HANDLE, event: HANDLE, stop: Option<HANDLE>) -> Self {
        Self {
            pipe,
            event,
            stop,
            deadline: Instant::now() + IO_TIMEOUT,
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        Instant::now() >= self.deadline
            || self.stop.is_some_and(|stop| unsafe {
                WaitForMultipleObjects(&[stop], false, 0) == WAIT_OBJECT_0
            })
    }

    fn transfer(
        &self,
        issue: impl FnOnce(&mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> Result<usize> {
        if self.cancelled() {
            bail!("pipe I/O stopped or timed out");
        }
        unsafe { ResetEvent(self.event) }?;
        let mut ov = OVERLAPPED {
            hEvent: self.event,
            ..Default::default()
        };
        let mut n = 0;
        if let Err(err) = issue(&mut ov) {
            if err.code() != ERROR_IO_PENDING.to_hresult() {
                return Err(err.into());
            }
            let handles = [self.event, self.stop.unwrap_or_default()];
            let count = if self.stop.is_some() { 2 } else { 1 };
            let timeout = self
                .deadline
                .saturating_duration_since(Instant::now())
                .as_millis() as u32;
            if unsafe { WaitForMultipleObjects(&handles[..count], false, timeout) } != WAIT_OBJECT_0
            {
                // The kernel may still reference ov and the borrowed buffer. Drain
                // the cancellation even when completion raced with CancelIoEx.
                unsafe {
                    let _ = CancelIoEx(self.pipe, Some(&ov));
                    let _ = GetOverlappedResult(self.pipe, &ov, &mut n, true);
                }
                bail!("pipe I/O stopped or timed out");
            }
        }
        unsafe { GetOverlappedResult(self.pipe, &ov, &mut n, false) }?;
        if n == 0 {
            bail!("unexpected EOF on named pipe");
        }
        Ok(n as usize)
    }

    pub(super) fn write_frame(&self, payload: &[u8]) -> Result<()> {
        if payload.is_empty() || payload.len() > MAX_FRAME_BYTES {
            bail!("invalid IPC frame length {}", payload.len());
        }
        for mut data in [&(payload.len() as u32).to_le_bytes()[..], payload] {
            while !data.is_empty() {
                let written = self
                    .transfer(|ov| unsafe { WriteFile(self.pipe, Some(data), None, Some(ov)) })?;
                data = &data[written..];
            }
        }
        Ok(())
    }

    pub(super) fn read_frame(&self) -> Result<Vec<u8>> {
        let mut header = [0; 4];
        self.read_exact(&mut header)?;
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 || len > MAX_FRAME_BYTES {
            bail!("invalid IPC frame length {len}");
        }
        let mut buf = vec![0; len];
        self.read_exact(&mut buf)?;
        Ok(buf)
    }

    pub(super) fn read_exact(&self, mut buf: &mut [u8]) -> Result<()> {
        while !buf.is_empty() {
            let read =
                self.transfer(|ov| unsafe { ReadFile(self.pipe, Some(buf), None, Some(ov)) })?;
            buf = &mut buf[read..];
        }
        Ok(())
    }
}
