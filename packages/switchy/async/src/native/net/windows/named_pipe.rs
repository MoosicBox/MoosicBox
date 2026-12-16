//! Windows named pipes, through the runtime's completion port (as `tokio::net::windows::named_pipe`).

use std::{
    ffi::{OsStr, c_void},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle, RawHandle},
    },
};

use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
        SECURITY_SQOS_PRESENT, WRITE_DAC,
    },
    System::Pipes::{
        CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_READMODE_MESSAGE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_TYPE_MESSAGE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    },
};

use crate::native::windows_io::{OverlappedIo, Owner, overlapped_io_traits};

fn wide(name: &OsStr) -> Vec<u16> {
    name.encode_wide().chain(std::iter::once(0)).collect()
}

/// How a pipe transfers data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipeMode {
    /// A stream of bytes.
    Byte,
    /// Messages (the reads still see bytes here).
    Message,
}

/// Builds the server end of a named pipe ([`ServerOptions::create`]).
#[derive(Debug, Clone)]
pub struct ServerOptions {
    access_inbound: bool,
    access_outbound: bool,
    first_pipe_instance: bool,
    write_dac: bool,
    reject_remote_clients: bool,
    pipe_mode: PipeMode,
    max_instances: u32,
    out_buffer_size: u32,
    in_buffer_size: u32,
    default_timeout: u32,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerOptions {
    /// Duplex, byte mode, local clients only, unlimited instances, 64 KiB buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            access_inbound: true,
            access_outbound: true,
            first_pipe_instance: false,
            write_dac: false,
            reject_remote_clients: true,
            pipe_mode: PipeMode::Byte,
            max_instances: PIPE_UNLIMITED_INSTANCES,
            out_buffer_size: 65_536,
            in_buffer_size: 65_536,
            default_timeout: 0,
        }
    }

    /// Whether the server reads.
    pub const fn access_inbound(&mut self, allowed: bool) -> &mut Self {
        self.access_inbound = allowed;
        self
    }

    /// Whether the server writes.
    pub const fn access_outbound(&mut self, allowed: bool) -> &mut Self {
        self.access_outbound = allowed;
        self
    }

    /// Fails creation if an instance of this pipe already exists.
    pub const fn first_pipe_instance(&mut self, first: bool) -> &mut Self {
        self.first_pipe_instance = first;
        self
    }

    /// Requests `WRITE_DAC` access to the pipe.
    pub const fn write_dac(&mut self, requested: bool) -> &mut Self {
        self.write_dac = requested;
        self
    }

    /// Whether remote clients are refused.
    pub const fn reject_remote_clients(&mut self, reject: bool) -> &mut Self {
        self.reject_remote_clients = reject;
        self
    }

    /// Byte or message mode.
    pub const fn pipe_mode(&mut self, mode: PipeMode) -> &mut Self {
        self.pipe_mode = mode;
        self
    }

    /// The most instances of this pipe (255: unlimited).
    ///
    /// # Panics
    ///
    /// * If `instances` is more than 254 (and not 255)
    pub fn max_instances(&mut self, instances: usize) -> &mut Self {
        let instances = u32::try_from(instances).unwrap_or(u32::MAX);
        assert!(
            instances <= PIPE_UNLIMITED_INSTANCES,
            "cannot specify more than 254 instances"
        );
        self.max_instances = instances;
        self
    }

    /// The output buffer size.
    pub const fn out_buffer_size(&mut self, buffer: u32) -> &mut Self {
        self.out_buffer_size = buffer;
        self
    }

    /// The input buffer size.
    pub const fn in_buffer_size(&mut self, buffer: u32) -> &mut Self {
        self.in_buffer_size = buffer;
        self
    }

    /// Creates an instance of the pipe `addr` (`\\.\pipe\name`) on the current runtime.
    ///
    /// # Errors
    ///
    /// * The OS error (an existing first instance, ...), or outside a runtime
    pub fn create(&self, addr: impl AsRef<OsStr>) -> io::Result<NamedPipeServer> {
        // SAFETY: null security attributes are the default ones.
        unsafe { self.create_with_security_attributes_raw(addr, std::ptr::null_mut()) }
    }

    /// As [`Self::create`], with the security attributes `attrs` points to (as
    /// `tokio::net::windows::named_pipe::ServerOptions::create_with_security_attributes_raw`).
    ///
    /// # Safety
    ///
    /// `attrs` is null (as [`Self::create`]) or points to a valid `SECURITY_ATTRIBUTES`
    /// that outlives the call.
    ///
    /// # Errors
    ///
    /// * The OS error (an existing first instance, ...), or outside a runtime
    pub unsafe fn create_with_security_attributes_raw(
        &self,
        addr: impl AsRef<OsStr>,
        attrs: *mut c_void,
    ) -> io::Result<NamedPipeServer> {
        let name = wide(addr.as_ref());
        let mut open_mode = FILE_FLAG_OVERLAPPED;
        open_mode |= match (self.access_inbound, self.access_outbound) {
            (true, true) => PIPE_ACCESS_DUPLEX,
            (true, false) => PIPE_ACCESS_INBOUND,
            (false, true) => PIPE_ACCESS_OUTBOUND,
            (false, false) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a pipe must be inbound, outbound or both",
                ));
            }
        };
        if self.first_pipe_instance {
            open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        if self.write_dac {
            open_mode |= WRITE_DAC;
        }
        let mut pipe_mode = PIPE_WAIT;
        pipe_mode |= match self.pipe_mode {
            PipeMode::Byte => PIPE_TYPE_BYTE | PIPE_READMODE_BYTE,
            PipeMode::Message => PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE,
        };
        if self.reject_remote_clients {
            pipe_mode |= PIPE_REJECT_REMOTE_CLIENTS;
        }
        // SAFETY: `name` is a null-terminated wide string, `attrs` is null or valid (the
        // caller's contract); the handle is new and owned here.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                pipe_mode,
                self.max_instances,
                self.out_buffer_size,
                self.in_buffer_size,
                self.default_timeout,
                attrs.cast_const().cast(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(NamedPipeServer {
            io: OverlappedIo::new(Owner::Handle(owned))?,
        })
    }
}

/// The server end of a named pipe.
#[derive(Debug)]
pub struct NamedPipeServer {
    io: OverlappedIo,
}

impl NamedPipeServer {
    /// Waits for a client to connect (at once if one already did).
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn connect(&self) -> io::Result<()> {
        std::future::poll_fn(|cx| self.io.poll_connect(cx)).await
    }

    /// Disconnects the client, so the instance can serve another.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn disconnect(&self) -> io::Result<()> {
        // SAFETY: disconnects our live pipe handle.
        if unsafe { DisconnectNamedPipe(self.io.raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl AsRawHandle for NamedPipeServer {
    fn as_raw_handle(&self) -> RawHandle {
        self.io.raw_handle()
    }
}

impl AsHandle for NamedPipeServer {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: the handle is owned by `self`, so it stays open while it is borrowed.
        unsafe { BorrowedHandle::borrow_raw(self.io.raw_handle()) }
    }
}

overlapped_io_traits!(NamedPipeServer);

/// Opens the client end of a named pipe ([`ClientOptions::open`]).
#[derive(Debug, Clone)]
pub struct ClientOptions {
    read: bool,
    write: bool,
    security_qos_flags: u32,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientOptions {
    /// Read and write access, identification-level impersonation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            read: true,
            write: true,
            security_qos_flags: SECURITY_SQOS_PRESENT
                | windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION,
        }
    }

    /// Whether the client reads.
    pub const fn read(&mut self, allowed: bool) -> &mut Self {
        self.read = allowed;
        self
    }

    /// Whether the client writes.
    pub const fn write(&mut self, allowed: bool) -> &mut Self {
        self.write = allowed;
        self
    }

    /// The security quality of service the server may use (`SECURITY_SQOS_PRESENT` is added).
    pub const fn security_qos_flags(&mut self, flags: u32) -> &mut Self {
        self.security_qos_flags = flags | SECURITY_SQOS_PRESENT;
        self
    }

    /// Opens the pipe `addr` on the current runtime. A busy pipe fails with
    /// `ERROR_PIPE_BUSY` (231), for the caller to retry.
    ///
    /// # Errors
    ///
    /// * The OS error, or outside a runtime
    pub fn open(&self, addr: impl AsRef<OsStr>) -> io::Result<NamedPipeClient> {
        let name = wide(addr.as_ref());
        let mut access = 0;
        if self.read {
            access |= GENERIC_READ;
        }
        if self.write {
            access |= GENERIC_WRITE;
        }
        // SAFETY: `name` is a null-terminated wide string; the handle is new and owned here.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                access,
                FILE_SHARE_NONE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | self.security_qos_flags,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: as above.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle) };
        Ok(NamedPipeClient {
            io: OverlappedIo::new(Owner::Handle(owned))?,
        })
    }
}

/// The client end of a named pipe.
#[derive(Debug)]
pub struct NamedPipeClient {
    io: OverlappedIo,
}

impl AsRawHandle for NamedPipeClient {
    fn as_raw_handle(&self) -> RawHandle {
        self.io.raw_handle()
    }
}

impl AsHandle for NamedPipeClient {
    fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: the handle is owned by `self`, so it stays open while it is borrowed.
        unsafe { BorrowedHandle::borrow_raw(self.io.raw_handle()) }
    }
}

overlapped_io_traits!(NamedPipeClient);
