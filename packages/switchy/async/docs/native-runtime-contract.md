# switchy_async native runtime: the contract

The owned native backend (`native` feature) replaces Tokio under the `switchy_async`
facade for bmux's core (bare `bmux_cli --no-default-features` and the local-splits
build). This file lists what those consumers actually use; the backend implements
this, and nothing here may need `tokio`, `tokio-util`, `mio`, `futures*`, `socket2`,
`signal-hook-registry`, `pin-project-lite`, `slab`, `atomic-waker` or `scoped-tls`.

Counts are call sites in the bare + splits crates (`bmux_attach_pipeline`, `bmux_cli`,
`bmux_client`, `bmux_ipc`, `bmux_local_terminal`, `bmux_plugin`,
`bmux_plugin_runtime`, `bmux_plugin_sdk`, `bmux_server`, `bmux_tui`,
`bmux_terminal` and the clients, contexts, pane-runtime, sessions, tabs and
workspaces plugins), tests included, taken on 2026-11-29.

## MoosicBox crates bmux links

Only `switchy_async` reaches Tokio/futures in the bare build. `switchy_fs`,
`switchy_pty`, `switchy_thread`, `switchy_time`, `switchy_env`, `switchy_uuid`,
`moosicbox_log_runtime` and `moosicbox_log_watch` are Tokio-free there.
`switchy_async` reached: `tokio` (rt, io-util, macros, sync, time, multi-thread),
`tokio-util` (CancellationToken), `futures` (simulator select/join, oneshot,
`Abortable`), `pin-project-lite`, `scoped-tls`.

The simulator backend itself needed Tokio for: `task::yield_now`, the I/O traits
(`AsyncRead`/`AsyncWrite`/`AsyncBufRead`/`AsyncSeek`, `ReadBuf`, the `*Ext` traits,
`BufReader`), the unbounded `mpsc` it wraps, and `bounded` (Tokio's bounded mpsc);
and `futures` for `select_biased!`/`join!`/`try_join!` in its macros, its join
handles (`oneshot`, `Abortable`) and `FusedFuture`.

## Runtime

| API | uses |
|---|---|
| `runtime::Builder::new_current_thread` / `new_multi_thread` (`worker_threads`, `enable_all`, `thread_name`, `build`) | 52 |
| `runtime::Runtime` (`block_on`, `handle`, `spawn`, drop = shutdown) | 6 |
| `runtime::Handle::current` / `try_current` | 55 |
| `Handle::{block_on, spawn, spawn_blocking, enter, runtime_flavor}` | many |
| `RuntimeFlavor::{CurrentThread, MultiThread}` | 7 |
| `#[test]` (plain, `flavor = "multi_thread"`, `worker_threads = N`, `flavor = "current_thread"`, `start_paused = true`) | 430 |
| `#[main]` | 1 |

`start_paused = true` (14 tests) needs a paused, auto-advancing clock per runtime and
`time::advance`.

## Tasks

| API | uses |
|---|---|
| `spawn` (`tokio::spawn`, `task::spawn`) | 70 |
| `task::spawn_blocking` | 32 |
| `task::block_in_place` (multi-thread runtime only) | 11 |
| `task::yield_now` | 29 |
| `task::JoinHandle` (`await`, `abort`, `is_finished`, `abort_handle`) | 12 |
| `task::AbortHandle` | 4 |
| `task::JoinError` (`is_cancelled`, `is_panic`, `into_panic`) | 2 |
| `task::JoinSet` (`spawn`, `join_next`, `abort_all`, `len`, `is_empty`) | 3 |
| `task::spawn_local` | 2 |
| `task_local!` (`scope`, `try_with`, `with`) | 2 |

## Macros

`select!` (52; `biased;`, refutable patterns that disable a branch, `, if cond`
preconditions, `else =>`), `join!` (24), `try_join!`, `pin!` (20).

## Time

`sleep` (111), `sleep_until` (11), `timeout` (122), `timeout_at` (14),
`Instant` (`now`, `from_std`, `into_std`, `elapsed`, `duration_since`,
`checked_add`, arithmetic; 61), `interval` (10) with `MissedTickBehavior::Skip`
(and `Burst`, `Delay`), `Interval::{tick, reset}`, `Sleep` (`reset`, `deadline`,
`is_elapsed`), `error::Elapsed`, `advance` (paused clock, 3).

## Sync

| API | uses |
|---|---|
| `oneshot::{channel, Sender, Receiver}` (`send`, `is_closed`, `closed`, `try_recv`, `blocking_recv`) | 51 |
| `mpsc::{channel, Sender, Receiver}` (`send`, `try_send`, `reserve`, `recv`, `try_recv`, `blocking_send`, `capacity`, `max_capacity`, `closed`, `is_closed`, `downgrade`) | 44 |
| `mpsc::{unbounded_channel, UnboundedSender, UnboundedReceiver}` | 16 |
| `mpsc::error::{TrySendError::{Full, Closed}, TryRecvError::{Empty, Disconnected}, SendError}` | 8 |
| `watch::{channel, Sender, Receiver}` (`send`, `send_replace`, `send_modify`, `send_if_modified`, `subscribe`, `borrow`, `borrow_and_update`, `changed`, `has_changed`, `mark_changed`, `wait_for`) | 25 |
| `broadcast::{channel, Sender, Receiver}`, `error::RecvError::{Closed, Lagged}`, `TryRecvError` | 20 |
| `Notify` (`notify_one`, `notify_waiters`, `notified`) | 22 |
| `Semaphore`, `OwnedSemaphorePermit` (`acquire`, `acquire_owned`, `try_acquire_owned`, `acquire_many`, `add_permits`, `available_permits`, `forget`, `close`) | 46 |
| `Mutex` (`lock`, `try_lock`, `lock_owned`) | 16 |
| `RwLock` | few |
| `Barrier` | 6 |
| `OnceCell` | 2 |

## I/O

`AsyncRead`, `AsyncWrite`, `AsyncBufRead`, `ReadBuf`, `AsyncReadExt` (`read`,
`read_exact`, `read_to_end`, `read_to_string`, `read_u8`/`u32`…), `AsyncWriteExt`
(`write`, `write_all`, `flush`, `shutdown`), `AsyncBufReadExt` (`read_line`,
`read_until`, `lines`), `BufReader`, `split` / `ReadHalf` / `WriteHalf`,
`duplex` (25, in-memory pipes in tests and in-process transports), `join`,
`copy`, `stdin`/`stdout`. Custom `AsyncRead`/`AsyncWrite` impls exist in
`bmux_ipc` (`LocalIpcStream`, `CompressedStream`) and `bmux_plugin_runtime`.

## Net

`UnixStream` (`connect`, `pair`, `into_split`, `split`, `peer_cred`,
`readable`/`writable`, `try_read`/`try_write`), `UnixListener` (`bind`, `accept`,
`from_std`), `unix::SocketAddr` (`as_pathname`), `TcpStream` (`connect`,
`into_split`, `peer_addr`, `local_addr`), `TcpListener` (`bind`, `accept`,
`local_addr`), `UdpSocket` (`bind`, `connect`, `send`/`recv`, `send_to`/`recv_from`
and their `poll_*`/`try_*` forms, `readable`/`writable`, `from_std`/`into_std`, broadcast,
TTL and multicast options; overlapped `WSASendTo`/`WSARecvFrom` on Windows), `lookup_host`.
Windows: `windows::named_pipe::{ServerOptions,
ClientOptions, NamedPipeServer (connect), NamedPipeClient}`.

## Process

`process::Command` (`new`, `arg(s)`, `env(s)`, `current_dir`, `stdin/stdout/stderr`,
`kill_on_drop`, `process_group`, `pre_exec`, `spawn`, `output`, `status`), `Child`
(`wait`, `try_wait`, `kill`, `start_kill`, `id`, `stdin/stdout/stderr` fields),
`ChildStdin` (AsyncWrite), `ChildStdout`/`ChildStderr` (AsyncRead).

## Signals

`signal::ctrl_c`, `signal::unix::{signal, SignalKind::{hangup, terminate,
window_change, interrupt}}` (`Signal::recv`), `signal::windows::ctrl_c`/`ctrl_break`.

## Util

`CancellationToken` (`new`, `child_token`, `cancel`, `is_cancelled`, `cancelled`,
`cancelled_owned`, `drop_guard`, `run_until_cancelled`).

## futures crates

`futures_util`: `FutureExt::{now_or_never, fuse}`, `future::{lazy, poll_fn,
join_all}`, `stream::{iter, pending, repeat_with, FuturesUnordered}`, `StreamExt`,
`Stream` / `futures_core::Stream`, `poll!`. The owned replacements are
`switchy_async::futures_lite`-style helpers in `switchy_async::util` (`Stream`,
`StreamExt::next`, `poll_fn`, `join_all`, `now_or_never`, `FuturesUnordered`-like
`JoinAll`), or std (`std::future::poll_fn`).

## Design (as built)

* Executor: one injector queue plus per-worker local queues with stealing;
  current-thread and multi-thread flavours share the task type. A woken task is queued
  once (state bits); a worker with nothing to run parks on the reactor (the thread that
  owns the driver) or on a condvar, never spins.
* Reactor: `kqueue` (macOS/BSD), `epoll` (Linux/Android), IOCP (Windows; overlapped
  I/O with per-object buffers for sockets and named pipes). Timers live in the driver
  (a `BTreeMap` wheel keyed by deadline and sequence), so ties fire in registration
  order.
* Sync primitives: the simulator's own (each keeps one FIFO waiter list), shared by
  both backends; the simulator keeps its fault switch points.
* The simulator backend keeps its executor and draws; it no longer re-exports Tokio's
  I/O traits or wraps Tokio's channels.
