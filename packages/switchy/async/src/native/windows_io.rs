//! Overlapped I/O on a handle associated with the current runtime's completion port: the
//! Windows counterpart of the readiness-based `io_source`.
//!
//! Reads go through an internal buffer: an idle reader starts one overlapped read, and the
//! completion stores its bytes for `poll_read` to hand out. Writes are copied into one in-flight
//! overlapped write; `poll_write` accepts the next write once the previous completed (and
//! reports its error, if any), and `poll_flush` waits for the one in flight. Dropping the object
//! cancels its pending operations; each op keeps the shared state (and so the handle) alive until
//! its completion is dequeued.

use std::{
    io,
    os::windows::io::{AsRawHandle, OwnedHandle, OwnedSocket, RawHandle},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
        ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE,
    },
    Networking::WinSock::{SOCKET, WSABUF, WSAGetLastError, WSARecv, WSASend},
    Storage::FileSystem::{ReadFile, WriteFile},
    System::{
        IO::{CancelIoEx, GetOverlappedResult},
        Pipes::ConnectNamedPipe,
    },
};

use super::{
    no_runtime,
    scheduler::{Shared, current},
    sys::iocp::Op,
};
use crate::shared::io::ReadBuf;

const READ_SIZE: usize = 64 * 1024;

/// The most of a write that a socket takes at once. The system takes any number of bytes while it
/// holds few, however slowly the other side reads: without a limit all of them would count as
/// written at once, and be copied.
const SOCKET_WRITE_SIZE: usize = 64 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the handle is, which decides the calls that read and write it.
#[derive(Debug)]
pub enum Owner {
    /// A file or pipe handle.
    Handle(OwnedHandle),
    /// A socket.
    Socket(OwnedSocket),
}

impl Owner {
    fn raw(&self) -> HANDLE {
        match self {
            Self::Handle(handle) => handle.as_raw_handle(),
            Self::Socket(socket) => {
                use std::os::windows::io::AsRawSocket;
                socket.as_raw_socket() as RawHandle
            }
        }
    }
}

#[derive(Debug, Default)]
enum ReadSide {
    #[default]
    Idle,
    Pending(Option<Waker>),
    Ready(Vec<u8>, usize),
    Eof,
    Error(io::Error),
}

#[derive(Debug, Default)]
enum WriteSide {
    #[default]
    Idle,
    Pending(Option<Waker>),
    Error(io::Error),
}

#[derive(Debug, Default)]
enum ConnectSide {
    #[default]
    Idle,
    Pending(Option<Waker>),
    Done(Option<io::Error>),
}

#[derive(Debug)]
struct IoShared {
    owner: Owner,
    read: Mutex<ReadSide>,
    write: Mutex<WriteSide>,
    connect: Mutex<ConnectSide>,
}

// SAFETY: the handle is used by one overlapped operation per direction at a time, guarded by
// the side's mutex; Windows handles may be used from any thread.
unsafe impl Send for IoShared {}
// SAFETY: as above.
unsafe impl Sync for IoShared {}

impl IoShared {
    fn handle(&self) -> HANDLE {
        self.owner.raw()
    }

    const fn is_socket(&self) -> bool {
        matches!(self.owner, Owner::Socket(_))
    }

    /// The result of a completed op on this handle.
    fn result(&self, op: &Op) -> io::Result<u32> {
        let mut n = 0_u32;
        // SAFETY: `op`'s operation completed; this only reads its result.
        let ok =
            unsafe { GetOverlappedResult(self.handle(), &raw const op.overlapped, &raw mut n, 0) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n)
        }
    }
}

/// An overlapped read in flight.
#[repr(C)]
struct ReadOp {
    header: Op,
    buf: Vec<u8>,
    shared: Arc<IoShared>,
}

/// An overlapped write in flight.
#[repr(C)]
struct WriteOp {
    header: Op,
    buf: Vec<u8>,
    written: usize,
    shared: Arc<IoShared>,
}

/// An overlapped `ConnectNamedPipe` in flight.
#[repr(C)]
struct ConnectOp {
    header: Op,
    shared: Arc<IoShared>,
}

fn is_eof(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error().and_then(|code| u32::try_from(code).ok()),
        Some(ERROR_BROKEN_PIPE | ERROR_HANDLE_EOF | ERROR_PIPE_NOT_CONNECTED)
    )
}

fn last_error(socket: bool) -> io::Error {
    if socket {
        // SAFETY: reads this thread's last socket error.
        io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
    } else {
        io::Error::last_os_error()
    }
}

fn is_pending(err: &io::Error) -> bool {
    err.raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        .is_some_and(|code| code == ERROR_IO_PENDING)
}

unsafe fn read_complete(op: *mut Op) {
    // SAFETY: this op was leaked from a `Box<ReadOp>` (its header first) by `start_read`.
    let mut op = unsafe { Box::from_raw(op.cast::<ReadOp>()) };
    let result = op.shared.result(&op.header);
    let next = match result {
        Ok(0) => ReadSide::Eof,
        Ok(n) => {
            op.buf.truncate(usize::try_from(n).unwrap_or(0));
            ReadSide::Ready(std::mem::take(&mut op.buf), 0)
        }
        Err(e) if is_eof(&e) => ReadSide::Eof,
        Err(e) if e.raw_os_error() == i32::try_from(ERROR_OPERATION_ABORTED).ok() => ReadSide::Idle,
        Err(e) => ReadSide::Error(e),
    };
    let waker = {
        let mut side = lock(&op.shared.read);
        let waker = match &mut *side {
            ReadSide::Pending(waker) => waker.take(),
            _ => None,
        };
        *side = next;
        waker
    };
    drop(op);
    if let Some(waker) = waker {
        waker.wake();
    }
}

unsafe fn write_complete(op: *mut Op) {
    // SAFETY: this op was leaked from a `Box<WriteOp>` (its header first) by `start_write`.
    let mut op = unsafe { Box::from_raw(op.cast::<WriteOp>()) };
    let shared = Arc::clone(&op.shared);
    let result = shared.result(&op.header);
    let next = match result {
        Ok(n) => {
            op.written += usize::try_from(n).unwrap_or(0);
            if op.written < op.buf.len() && n > 0 {
                // A short write: send the rest with a new op.
                let rest = op.buf.split_off(op.written);
                match start_write(&shared, rest) {
                    Ok(()) => return,
                    Err(e) => WriteSide::Error(e),
                }
            } else {
                WriteSide::Idle
            }
        }
        Err(e) => WriteSide::Error(e),
    };
    let waker = {
        let mut side = lock(&shared.write);
        let waker = match &mut *side {
            WriteSide::Pending(waker) => waker.take(),
            _ => None,
        };
        *side = next;
        waker
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

unsafe fn connect_complete(op: *mut Op) {
    // SAFETY: this op was leaked from a `Box<ConnectOp>` (its header first) by `connect`.
    let op = unsafe { Box::from_raw(op.cast::<ConnectOp>()) };
    let error = op.shared.result(&op.header).err();
    let waker = {
        let mut side = lock(&op.shared.connect);
        let waker = match &mut *side {
            ConnectSide::Pending(waker) => waker.take(),
            _ => None,
        };
        *side = ConnectSide::Done(error);
        waker
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Starts an overlapped read of up to `len` bytes. On an immediate failure no completion is
/// queued: the op is reclaimed and the error returned.
fn start_read(shared: &Arc<IoShared>, len: usize) -> io::Result<()> {
    let op = Box::into_raw(Box::new(ReadOp {
        header: Op::new(read_complete),
        buf: vec![0; len],
        shared: Arc::clone(shared),
    }));
    // SAFETY: `op` is a live allocation leaked until its completion (or reclaimed below).
    let started = unsafe {
        let buf = (*op).buf.as_mut_ptr();
        let len = u32::try_from((*op).buf.len()).unwrap_or(u32::MAX);
        let overlapped = &raw mut (*op).header.overlapped;
        if shared.is_socket() {
            let wsabuf = WSABUF { len, buf };
            let mut flags = 0_u32;
            WSARecv(
                shared.handle() as SOCKET,
                &raw const wsabuf,
                1,
                std::ptr::null_mut(),
                &raw mut flags,
                overlapped,
                None,
            ) == 0
        } else {
            ReadFile(shared.handle(), buf, len, std::ptr::null_mut(), overlapped) != 0
        }
    };
    if started {
        return Ok(());
    }
    let err = last_error(shared.is_socket());
    if is_pending(&err) {
        return Ok(());
    }
    // SAFETY: the operation failed to start, so no completion will hand the op back.
    drop(unsafe { Box::from_raw(op) });
    Err(err)
}

/// Starts an overlapped write of `buf` (see [`start_read`] for failures).
fn start_write(shared: &Arc<IoShared>, buf: Vec<u8>) -> io::Result<()> {
    let op = Box::into_raw(Box::new(WriteOp {
        header: Op::new(write_complete),
        buf,
        written: 0,
        shared: Arc::clone(shared),
    }));
    // SAFETY: `op` is a live allocation leaked until its completion (or reclaimed below).
    let started = unsafe {
        let buf = (*op).buf.as_ptr();
        let len = u32::try_from((*op).buf.len()).unwrap_or(u32::MAX);
        let overlapped = &raw mut (*op).header.overlapped;
        if shared.is_socket() {
            let wsabuf = WSABUF {
                len,
                buf: buf.cast_mut(),
            };
            WSASend(
                shared.handle() as SOCKET,
                &raw const wsabuf,
                1,
                std::ptr::null_mut(),
                0,
                overlapped,
                None,
            ) == 0
        } else {
            WriteFile(shared.handle(), buf, len, std::ptr::null_mut(), overlapped) != 0
        }
    };
    if started {
        return Ok(());
    }
    let err = last_error(shared.is_socket());
    if is_pending(&err) {
        return Ok(());
    }
    // SAFETY: the operation failed to start, so no completion will hand the op back.
    drop(unsafe { Box::from_raw(op) });
    Err(err)
}

/// A handle opened for overlapped I/O and associated with the current runtime's port.
#[derive(Debug)]
pub struct OverlappedIo {
    shared: Arc<IoShared>,
    _runtime: Arc<Shared>,
}

impl OverlappedIo {
    /// Associates `owner` with the current runtime.
    ///
    /// # Errors
    ///
    /// * Outside a runtime, or if the association fails
    pub fn new(owner: Owner) -> io::Result<Self> {
        let runtime = current().ok_or_else(no_runtime)?;
        runtime.driver.poller().associate(owner.raw())?;
        Ok(Self {
            shared: Arc::new(IoShared {
                owner,
                read: Mutex::new(ReadSide::Idle),
                write: Mutex::new(WriteSide::Idle),
                connect: Mutex::new(ConnectSide::Idle),
            }),
            _runtime: runtime,
        })
    }

    pub fn raw_handle(&self) -> HANDLE {
        self.shared.handle()
    }

    pub fn owner(&self) -> &Owner {
        &self.shared.owner
    }

    pub fn poll_read(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut side = lock(&self.shared.read);
        loop {
            match &mut *side {
                ReadSide::Ready(data, pos) => {
                    let n = (data.len() - *pos).min(buf.remaining());
                    buf.put_slice(&data[*pos..*pos + n]);
                    *pos += n;
                    if *pos >= data.len() {
                        *side = ReadSide::Idle;
                    }
                    return Poll::Ready(Ok(()));
                }
                ReadSide::Eof => return Poll::Ready(Ok(())),
                ReadSide::Error(_) => {
                    let ReadSide::Error(e) = std::mem::take(&mut *side) else {
                        unreachable!()
                    };
                    return Poll::Ready(Err(e));
                }
                ReadSide::Pending(waker) => {
                    *waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                ReadSide::Idle => {
                    *side = ReadSide::Pending(Some(cx.waker().clone()));
                    let len = buf.remaining().clamp(1, READ_SIZE);
                    if let Err(e) = start_read(&self.shared, len) {
                        *side = if is_eof(&e) {
                            ReadSide::Eof
                        } else {
                            ReadSide::Error(e)
                        };
                    }
                }
            }
        }
    }

    pub fn poll_write(&self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let mut side = lock(&self.shared.write);
        match &mut *side {
            WriteSide::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            WriteSide::Error(_) => {
                let WriteSide::Error(e) = std::mem::take(&mut *side) else {
                    unreachable!()
                };
                Poll::Ready(Err(e))
            }
            WriteSide::Idle => {
                if data.is_empty() {
                    return Poll::Ready(Ok(0));
                }
                // (Not of a pipe, where a write may be a message.)
                let data = if self.shared.is_socket() {
                    &data[..data.len().min(SOCKET_WRITE_SIZE)]
                } else {
                    data
                };
                *side = WriteSide::Pending(None);
                match start_write(&self.shared, data.to_vec()) {
                    Ok(()) => Poll::Ready(Ok(data.len())),
                    Err(e) => {
                        *side = WriteSide::Idle;
                        Poll::Ready(Err(e))
                    }
                }
            }
        }
    }

    pub fn poll_flush(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut side = lock(&self.shared.write);
        match &mut *side {
            WriteSide::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            WriteSide::Error(_) => {
                let WriteSide::Error(e) = std::mem::take(&mut *side) else {
                    unreachable!()
                };
                Poll::Ready(Err(e))
            }
            WriteSide::Idle => Poll::Ready(Ok(())),
        }
    }

    /// Waits for a client to connect to this named pipe server handle.
    pub fn poll_connect(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut side = lock(&self.shared.connect);
        match &mut *side {
            ConnectSide::Done(error) => {
                let error = error.take();
                *side = ConnectSide::Idle;
                Poll::Ready(error.map_or(Ok(()), Err))
            }
            ConnectSide::Pending(waker) => {
                *waker = Some(cx.waker().clone());
                Poll::Pending
            }
            ConnectSide::Idle => {
                let op = Box::into_raw(Box::new(ConnectOp {
                    header: Op::new(connect_complete),
                    shared: Arc::clone(&self.shared),
                }));
                // SAFETY: `op` is leaked until its completion (or reclaimed below).
                let ok = unsafe {
                    ConnectNamedPipe(self.shared.handle(), &raw mut (*op).header.overlapped)
                };
                if ok != 0 {
                    *side = ConnectSide::Pending(Some(cx.waker().clone()));
                    return Poll::Pending;
                }
                let err = io::Error::last_os_error();
                if is_pending(&err) {
                    *side = ConnectSide::Pending(Some(cx.waker().clone()));
                    return Poll::Pending;
                }
                // SAFETY: nothing was queued: reclaim the op.
                drop(unsafe { Box::from_raw(op) });
                if err.raw_os_error() == i32::try_from(ERROR_PIPE_CONNECTED).ok() {
                    return Poll::Ready(Ok(()));
                }
                Poll::Ready(Err(err))
            }
        }
    }
}

impl Drop for OverlappedIo {
    fn drop(&mut self) {
        // Cancel what is in flight; the completions (aborted) release the shared state.
        // SAFETY: cancels every operation on our live handle.
        unsafe { CancelIoEx(self.shared.handle(), std::ptr::null()) };
    }
}

/// `AsyncRead`/`AsyncWrite` glue for a type holding an [`OverlappedIo`] in field `io`.
macro_rules! overlapped_io_traits {
    ($ty:ty) => {
        impl $crate::shared::io::AsyncRead for $ty {
            fn poll_read(
                self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
                buf: &mut $crate::shared::io::ReadBuf<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                self.io.poll_read(cx, buf)
            }
        }

        impl $crate::shared::io::AsyncWrite for $ty {
            fn poll_write(
                self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
                buf: &[u8],
            ) -> ::std::task::Poll<::std::io::Result<usize>> {
                self.io.poll_write(cx, buf)
            }

            fn poll_flush(
                self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                self.io.poll_flush(cx)
            }

            fn poll_shutdown(
                self: ::std::pin::Pin<&mut Self>,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<::std::io::Result<()>> {
                self.io.poll_flush(cx)
            }
        }
    };
}

pub(crate) use overlapped_io_traits;
