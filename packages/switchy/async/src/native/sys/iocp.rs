//! Windows: an I/O completion port driver (sockets and named pipes through overlapped I/O with
//! per-object buffers, processes through wait registrations).
//!
//! Not written yet: the native backend builds on Unix only for now.

compile_error!(
    "switchy_async's native backend has no Windows driver yet (IOCP); use the `tokio` backend \
     on Windows"
);
