//! Standalone terminal ownership and cancellation-safe runtime orchestration.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Instant,
};

#[cfg(any(test, not(all(unix, feature = "images"))))]
use crate::presentation::BmuxPresenter;
#[cfg(any(test, not(all(unix, feature = "images"))))]
use bmux_tui::terminal::Terminal;
use bmux_tui::{
    event::Event,
    terminal_io::{TerminalGuard, terminal_size},
};
use bmux_tui_runtime::{ManagedTerminalInput, Runtime, RuntimeError};
use hyperchad_renderer::RenderRunner;

use crate::{
    program::{BmuxProgram, Message},
    renderer::{Error, Shared},
};

#[cfg(any(test, not(all(unix, feature = "images"))))]
use std::io::{BufWriter, Write};

// Buffer protocol fragments, not whole frames. Unlike BufWriter's default Drop,
// never retry a failed frame after protocol cleanup or terminal restoration.
#[cfg(any(test, not(all(unix, feature = "images"))))]
struct FrameWriter<W: Write> {
    inner: Option<BufWriter<W>>,
}

#[cfg(any(test, not(all(unix, feature = "images"))))]
impl<W: Write> FrameWriter<W> {
    fn new(writer: W) -> Self {
        Self {
            inner: Some(BufWriter::with_capacity(64 * 1024, writer)),
        }
    }

    fn discard_pending(&mut self) {
        let (writer, _) = self.inner.take().expect("owned frame writer").into_parts();
        self.inner = Some(BufWriter::with_capacity(64 * 1024, writer));
    }
}

#[cfg(any(test, not(all(unix, feature = "images"))))]
impl<W: Write> Write for FrameWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = self
            .inner
            .as_mut()
            .expect("owned frame writer")
            .write(bytes);
        if result.is_err() {
            self.discard_pending();
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = self.inner.as_mut().expect("owned frame writer").flush();
        if result.is_err() {
            self.discard_pending();
        }
        result
    }
}

#[cfg(any(test, not(all(unix, feature = "images"))))]
impl<W: Write> Drop for FrameWriter<W> {
    fn drop(&mut self) {
        if let Some(buffer) = self.inner.take() {
            // Explicit presenter flush owns publication; Drop must not publish.
            let _ = buffer.into_parts();
        }
    }
}

/// Single-use standalone runner. Terminal ownership never belongs to renderer clones.
pub struct BmuxRenderRunner {
    shared: Arc<Shared>,
    receiver: Mutex<Option<flume::Receiver<Message>>>,
}

impl BmuxRenderRunner {
    pub(crate) const fn new(shared: Arc<Shared>, receiver: flume::Receiver<Message>) -> Self {
        Self {
            shared,
            receiver: Mutex::new(Some(receiver)),
        }
    }
}

impl RenderRunner for BmuxRenderRunner {
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send>> {
        let receiver = self
            .receiver
            .lock()
            .map_err(|_| -> Box<dyn std::error::Error + Send> {
                Box::new(io::Error::other("bmux runner ownership poisoned"))
            })?
            .take()
            .ok_or_else(|| -> Box<dyn std::error::Error + Send> {
                Box::new(io::Error::other("bmux runner already consumed"))
            })?;
        let shared = Arc::clone(&self.shared);
        // Always cross an OS-thread boundary: App may invoke run from inside Tokio.
        // A private executor also prevents shutdown from stopping the application's runtime.
        let thread = std::thread::Builder::new()
            .name("hyperchad-bmux".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                runtime.block_on(run_terminal(shared, receiver))
            })
            .map_err(|error| -> Box<dyn std::error::Error + Send> { Box::new(error) })?;
        thread
            .join()
            .map_err(|_| -> Box<dyn std::error::Error + Send> {
                Box::new(io::Error::other("bmux terminal thread panicked"))
            })?
            .map_err(|error| -> Box<dyn std::error::Error + Send> { error })
    }
}

// Standalone ownership reserves quit chords; embedded hosts retain input policy.
const fn is_quit_event(event: &Event) -> bool {
    matches!(event, Event::Key(key)
        if key.modifiers.ctrl
            && !key.modifiers.alt
            && !key.modifiers.super_key
            && !key.modifiers.hyper
            && !key.modifiers.meta
            && matches!(key.key, bmux_keyboard::KeyCode::Char('c' | 'C' | 'q' | 'Q')))
}

// These spans end at runtime FIFO admission, not Program::update or presentation.
// The managed reader's internal queue precedes observed_at and is not measured here.
// Admission wait includes task scheduling and diagnostic logging, not just capacity wait.
fn input_admission_spans(
    observed_at: Instant,
    enqueue_at: Instant,
    delivered_at: Instant,
) -> Option<(std::time::Duration, std::time::Duration)> {
    Some((
        enqueue_at.checked_duration_since(observed_at)?,
        delivered_at.checked_duration_since(enqueue_at)?,
    ))
}

/// Retrieve unchanged opaque input for one explicit raw terminal connection.
#[cfg(all(unix, feature = "image-kitty"))]
pub fn take_unmatched_terminal_input(connection: u64) -> Option<Vec<u8>> {
    unmatched_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&connection)?
        .take()
}
/// Enumerate raw connections with retained opaque input handles.
#[cfg(all(unix, feature = "image-kitty"))]
#[must_use]
pub fn unmatched_terminal_connections() -> Vec<u64> {
    unmatched_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .copied()
        .collect()
}
/// Release a retained connection queue after the host has drained or explicitly discarded it.
#[cfg(all(unix, feature = "image-kitty"))]
pub fn release_unmatched_terminal_input(connection: u64) {
    unmatched_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&connection);
}
#[cfg(all(unix, feature = "image-kitty"))]
fn unmatched_registry()
-> &'static Mutex<std::collections::BTreeMap<u64, bmux_tui_runtime::input::OpaqueInputQueue>> {
    static QUEUES: std::sync::OnceLock<
        Mutex<std::collections::BTreeMap<u64, bmux_tui_runtime::input::OpaqueInputQueue>>,
    > = std::sync::OnceLock::new();
    QUEUES.get_or_init(Mutex::default)
}
#[cfg(all(test, unix, feature = "image-kitty"))]
fn unmatched_terminal_input() -> io::Result<bmux_tui_runtime::input::OpaqueInputQueue> {
    let (_, queue) = register_unmatched_terminal_input()?;
    Ok(queue)
}
#[cfg(all(unix, feature = "image-kitty"))]
fn register_unmatched_terminal_input()
-> io::Result<(u64, bmux_tui_runtime::input::OpaqueInputQueue)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut queues = unmatched_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if queues.len() >= 16 {
        return Err(io::Error::other(
            "unmatched terminal connection budget exhausted; drain/release retained queues",
        ));
    }
    let connection = NEXT
        .try_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |id| id.checked_add(1),
        )
        .map_err(|_| io::Error::other("terminal connection identity exhausted"))?;
    let queue = bmux_tui_runtime::input::OpaqueInputQueue::default();
    queues.insert(connection, queue.clone());
    drop(queues);
    Ok((connection, queue))
}

#[cfg(all(unix, feature = "image-kitty"))]
struct OpaqueConnectionLease(u64);
#[cfg(all(unix, feature = "image-kitty"))]
impl Drop for OpaqueConnectionLease {
    fn drop(&mut self) {
        let mut queues = unmatched_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queues
            .get(&self.0)
            .is_some_and(bmux_tui_runtime::input::OpaqueInputQueue::is_empty)
        {
            queues.remove(&self.0);
        }
    }
}

#[cfg(all(unix, feature = "image-kitty"))]
async fn forward_raw_input(
    shared: Arc<Shared>,
    mut reader: bmux_tui_runtime::input::ManagedRawInput,
    replies: bmux_tui_runtime::input::OpaqueInputQueue,
    handle: bmux_tui_runtime::RuntimeHandle<Message>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    use bmux_tui::terminal_io::input::RawInputPacket;
    loop {
        let packet = tokio::select! { biased; _ = stop.changed() => break, packet = reader.recv() => packet };
        let result = match packet {
            Some(Ok(RawInputPacket::Opaque(bytes))) => {
                if let Err(error) = replies.push(bytes) {
                    let _ = handle.send(Message::InputFailed(error.to_string())).await;
                    break;
                }
                // Wake the runtime without reinterpreting or duplicating input bytes.
                handle.request_redraw();
                Ok(())
            }
            // Repeats are delivered as key events; releases carry no TUI action.
            Some(Ok(packet)) => match packet.into_event() {
                Some(event) if is_quit_event(&event) => {
                    shared
                        .stopping
                        .store(true, std::sync::atomic::Ordering::Release);
                    let _ = handle.send(Message::Quit).await;
                    break;
                }
                Some(Event::Paste(text)) if text.len() > shared.config.max_event_bytes => Ok(()),
                Some(event) => handle.send_terminal(event).await.map_err(|_| ()),
                None => Ok(()),
            },
            Some(Err(error)) => {
                let _ = handle.send(Message::InputFailed(error.to_string())).await;
                break;
            }
            None => break,
        };
        if result.is_err() {
            break;
        }
    }
    reader.shutdown().await;
}

async fn forward_terminal_input(
    shared: Arc<Shared>,
    handle: bmux_tui_runtime::RuntimeHandle<Message>,
    mut input_stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut reader = ManagedTerminalInput::start(64);
    let origin = Instant::now();
    let mut sequence = Some(0_u64);
    loop {
        tokio::select! {
            biased;
            _ = input_stop.changed() => break,
            event = reader.recv() => {
                let event = match event {
                    Some(Ok(Some(event))) => event,
                    Some(Ok(None)) => continue,
                    Some(Err(error)) => {
                        let _ = handle.send(Message::InputFailed(error.to_string())).await;
                        break;
                    }
                    None => {
                        let _ = handle.send(Message::Shutdown).await;
                        break;
                    }
                };
                let observed_at = log::log_enabled!(log::Level::Debug).then(Instant::now);
                sequence = sequence.and_then(|value| value.checked_add(1));
                if is_quit_event(&event) {
                    shared.stopping.store(true, std::sync::atomic::Ordering::Release);
                    let _ = handle.send(Message::Quit).await;
                    break;
                }
                // Keep all input ordered: coalescing resize past a click changes meaning.
                let oversized = matches!(&event, Event::Paste(text) if text.len() > shared.config.max_event_bytes);
                if oversized { continue; }
                let enqueue_at = observed_at.map(|observed_at| {
                    let enqueue_at = Instant::now();
                    log::debug!(
                        "bmux input admission_attempt sequence={sequence:?} observed_us={} enqueue_us={}",
                        observed_at.duration_since(origin).as_micros(),
                        enqueue_at.duration_since(origin).as_micros(),
                    );
                    enqueue_at
                });
                tokio::select! {
                    biased;
                    _ = input_stop.changed() => {
                        if enqueue_at.is_some() {
                            log::debug!("bmux input admission_cancelled sequence={sequence:?}");
                        }
                        break;
                    },
                    result = handle.send_terminal(event) => {
                        if let (Some(observed_at), Some(enqueue_at)) = (observed_at, enqueue_at) {
                            let delivered_at = Instant::now();
                            let spans = input_admission_spans(observed_at, enqueue_at, delivered_at);
                            log::debug!(
                                "bmux input admission_result sequence={sequence:?} accepted={} completion_us={} pre_enqueue_and_wait={spans:?}",
                                result.is_ok(),
                                delivered_at.duration_since(origin).as_micros(),
                            );
                        }
                        if result.is_err() { break; }
                    },
                }
            }
        }
    }
    reader.shutdown().await;
}

#[cfg(all(unix, feature = "images"))]
#[derive(Default)]
struct RestorationWriter {
    bytes: Vec<u8>,
}
#[cfg(all(unix, feature = "images"))]
impl std::io::Write for RestorationWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "single terminal lifecycle scope keeps guard, owned writer and joined ingress cleanup ordered across all outcomes"
)]
async fn run_terminal(
    shared: Arc<Shared>,
    receiver: flume::Receiver<Message>,
) -> Result<(), Error> {
    #[cfg(all(unix, feature = "images"))]
    let output = bmux_tui::terminal::TtyOutput::open()?;
    // Verify stdout output ownership before entering raw/alternate-screen mode.
    // Guard remains in this stack through every success, failure and unwinding path.
    #[cfg(all(unix, feature = "images"))]
    let mut guard = TerminalGuard::enter(RestorationWriter::default())?;
    #[cfg(not(all(unix, feature = "images")))]
    let guard = TerminalGuard::enter(io::stdout())?;
    let size = terminal_size()?;
    let mut program = BmuxProgram::from_shared(Arc::clone(&shared));
    program.resize(size);
    #[cfg(all(unix, feature = "images"))]
    let mut presenter = crate::presentation::AsyncBmuxPresenter::new(
        output,
        bmux_tui::geometry::Rect::new(0, 0, size.width, size.height),
        &shared.config,
    );
    #[cfg(not(all(unix, feature = "images")))]
    let presenter = {
        let (writer, timing) = crate::presentation::TimedWriter::new(io::stdout());
        let terminal = Terminal::new(
            FrameWriter::new(writer),
            bmux_tui::geometry::Rect::new(0, 0, size.width, size.height),
        );
        let mut presenter = BmuxPresenter::new(terminal, &shared.config);
        presenter.set_writer_timing(timing);
        presenter
    };
    #[cfg(all(unix, feature = "images"))]
    presenter
        .deliver_control(std::mem::take(
            &mut guard
                .writer_mut()
                .ok_or_else(|| io::Error::other("terminal guard writer unavailable"))?
                .bytes,
        ))
        .await?;
    #[cfg(all(unix, feature = "image-kitty"))]
    let opaque_lease;
    #[cfg(all(unix, feature = "image-kitty"))]
    // Ask the terminal whether it can read images from shared memory, which
    // spares sending every image through the terminal as base64. Terminals
    // that can't, or that are on another computer, fail the probe and get
    // images the usual way. `HYPERCHAD_BMUX_LOCAL_SHM=0` skips the probe.
    let raw = if std::env::var("HYPERCHAD_BMUX_LOCAL_SHM").as_deref() == Ok("0") {
        opaque_lease = None;
        None
    } else {
        match ManagedTerminalInput::start_raw_packets(64) {
            Ok(reader) => {
                let replies = bmux_tui_runtime::input::OpaqueInputQueue::default();
                let (connection, unmatched) = register_unmatched_terminal_input()?;
                opaque_lease = Some(OpaqueConnectionLease(connection));
                presenter
                    .enable_local_probe(replies.clone(), unmatched.clone())
                    .await?;
                Some((reader, replies, unmatched))
            }
            Err(error) => {
                log::debug!("bmux shared memory probe unavailable: {error}");
                opaque_lease = None;
                None
            }
        }
    };
    let (runtime, handle) = Runtime::new(program, presenter, shared.config.runtime);
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let mut ingress_stop = stop_rx.clone();
    let ingress_handle = handle.clone();
    let ingress = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = ingress_stop.changed() => break,
                message = receiver.recv_async() => {
                    let Ok(message) = message else { break; };
                    tokio::select! {
                        biased;
                        _ = ingress_stop.changed() => break,
                        result = ingress_handle.send(message) => if result.is_err() { break; },
                    }
                }
            }
        }
    });
    #[cfg(all(unix, feature = "image-kitty"))]
    let input = match raw {
        Some((reader, replies, _unmatched)) => {
            tokio::spawn(forward_raw_input(shared, reader, replies, handle, stop_rx))
        }
        None => tokio::spawn(forward_terminal_input(shared, handle, stop_rx)),
    };
    #[cfg(not(all(unix, feature = "image-kitty")))]
    let input = tokio::spawn(forward_terminal_input(shared, handle, stop_rx));
    let result = Box::pin(runtime.run()).await;
    let _ = stop_tx.send(true);
    let ingress_result = ingress.await;
    let input_result = input.await;
    // Runtime errors retain ownership, allowing the same cleanup as a graceful exit.
    let (mut output, primary): (_, Option<Error>) = match result {
        Ok(output) => (output, None),
        Err(
            RuntimeError::Program {
                error,
                cleanup_error,
                output,
            }
            | RuntimeError::Presenter {
                error,
                cleanup_error,
                output,
            },
        ) => {
            if let Some(cleanup_error) = cleanup_error {
                log::error!("bmux runtime restoration after {error}: {cleanup_error}");
            }
            (*output, Some(error))
        }
    };
    #[cfg(all(unix, feature = "images"))]
    let cleanup = output.presenter.cleanup().await;
    #[cfg(not(all(unix, feature = "images")))]
    let cleanup = output.presenter.cleanup();
    #[cfg(all(unix, feature = "images"))]
    let leave = match guard.leave() {
        Ok(writer) if cleanup.is_ok() => output.presenter.deliver_control(writer.bytes).await,
        Ok(_) => Err(Box::new(io::Error::other(
            "parser repair failed; terminal restoration unverified",
        )) as Error),
        Err(error) => Err(Box::new(error) as Error),
    };
    #[cfg(not(all(unix, feature = "images")))]
    let leave = guard.leave();
    #[cfg(all(unix, feature = "image-kitty"))]
    drop(opaque_lease);
    if let Some(error) = primary {
        if let Err(cleanup_error) = cleanup {
            log::error!("bmux image cleanup after {error}: {cleanup_error}");
        }
        if let Err(leave_error) = leave {
            log::error!("bmux terminal restoration after {error}: {leave_error}");
        }
        return Err(error);
    }
    cleanup?;
    leave?;
    ingress_result?;
    input_result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(all(unix, feature = "image-kitty"))]
    #[test]
    fn opaque_connection_retrieval_is_exact_and_isolated() {
        let before = unmatched_terminal_connections();
        let first = unmatched_terminal_input().unwrap();
        let first_id = unmatched_terminal_connections()
            .into_iter()
            .find(|id| !before.contains(id))
            .unwrap();
        let second = unmatched_terminal_input().unwrap();
        let second_id = unmatched_terminal_connections()
            .into_iter()
            .find(|id| !before.contains(id) && *id != first_id)
            .unwrap();
        let bytes = b"\x1b_Gi=unmatched;NO\x1b\\".to_vec();
        first.push(bytes.clone()).unwrap();
        second.push(b"\xff\x00".to_vec()).unwrap();
        assert_eq!(take_unmatched_terminal_input(first_id), Some(bytes));
        assert_eq!(
            take_unmatched_terminal_input(second_id),
            Some(b"\xff\x00".to_vec())
        );
        assert!(take_unmatched_terminal_input(first_id).is_none());
        release_unmatched_terminal_input(first_id);
        release_unmatched_terminal_input(second_id);
        assert!(!unmatched_terminal_connections().contains(&first_id));
    }

    #[cfg(all(unix, feature = "images"))]
    #[tokio::test]
    async fn actual_bmux_runtime_quits_before_delayed_flush_without_publishing_frame() {
        use bmux_tui::geometry::Rect;
        use bmux_tui_runtime::RuntimeConfig;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::time::Duration;
        struct DelayedOutput {
            entered: Arc<AtomicBool>,
            active: Arc<AtomicUsize>,
        }
        impl bmux_tui_runtime::CancellableOutput for DelayedOutput {
            fn deliver(&mut self, _: &[u8], cancelled: &AtomicBool) -> io::Result<()> {
                self.active.fetch_add(1, Ordering::SeqCst);
                self.entered.store(true, Ordering::Release);
                while !cancelled.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.active.fetch_sub(1, Ordering::SeqCst);
                Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "cancelled gated flush",
                ))
            }
        }
        let config = crate::renderer::BmuxConfig::default();
        let (action_tx, _action_rx) = flume::unbounded();
        let (resize_tx, _resize_rx) = flume::unbounded();
        let mut program = BmuxProgram::new(config.clone(), action_tx, resize_tx);
        program.resize(bmux_tui::geometry::Size::new(20, 4));
        let entered = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let presenter = crate::presentation::AsyncBmuxPresenter::new(
            DelayedOutput {
                entered: Arc::clone(&entered),
                active: Arc::clone(&active),
            },
            Rect::new(0, 0, 20, 4),
            &config,
        );
        let (runtime, handle) = Runtime::new(
            program,
            presenter,
            RuntimeConfig {
                frame_interval: None,
                ..RuntimeConfig::default()
            },
        );
        let drive = async {
            while !entered.load(Ordering::Acquire) {
                tokio::task::yield_now().await;
            }
            // These reliable updates must be serviced without releasing flush.
            handle.send(Message::Background(None)).await.unwrap();
            handle.send(Message::Background(None)).await.unwrap();
            handle.send(Message::Quit).await.unwrap();
        };
        let (result, ()) = Box::pin(tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(Box::pin(runtime.run()), drive)
        }))
        .await
        .expect("quit services application messages before flush release");
        let output =
            result.unwrap_or_else(|_| panic!("runtime must exit without presentation error"));
        assert_eq!(output.stats.frames_presented, 0);
        assert!(output.stats.updates_completed >= 3);
        assert_eq!(active.load(Ordering::SeqCst), 0, "no worker survives exit");
    }

    #[cfg(all(unix, feature = "images"))]
    #[test]
    fn restoration_writer_captures_bytes_without_resolving_stdout() {
        use std::io::Write;
        let mut writer = super::RestorationWriter::default();
        writer.write_all(b"\x1b[?1049l").unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.bytes, b"\x1b[?1049l");
    }
    use super::*;
    use bmux_keyboard::{KeyCode, KeyStroke, Modifiers};

    #[test]
    fn input_admission_spans_separate_pre_enqueue_from_admission_wait() {
        use std::time::Duration;

        let observed = Instant::now();
        let enqueue = observed + Duration::from_millis(3);
        let delivered = enqueue + Duration::from_millis(17);
        assert_eq!(
            input_admission_spans(observed, enqueue, delivered),
            Some((Duration::from_millis(3), Duration::from_millis(17)))
        );
        // Invalid/missing chronology must not become a zero-duration sample.
        assert_eq!(input_admission_spans(enqueue, observed, delivered), None);
        assert_eq!(input_admission_spans(observed, delivered, enqueue), None);
    }

    /// Exercises the real runtime admission/scheduling path, unlike the direct
    /// `BmuxProgram::update` performance fixture. All input is admitted from the
    /// first presenter call, after real geometry has been committed.
    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "self-contained deterministic runtime fixture, presenter and admission assertions"
    )]
    async fn runtime_mixed_flood_preserves_click_targets_wheels_and_frame_progress() {
        use bmux_tui::{
            event::{MouseButton, MouseEvent, MouseEventKind},
            geometry::{Point, Rect, Size},
        };
        use bmux_tui_runtime::{
            LatestSendOutcome, PresentReport, Presenter, ResetReason, RuntimeConfig, RuntimeHandle,
        };
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        use hyperchad_renderer::View;
        use hyperchad_transformer::{
            Container, Number,
            models::{LayoutDirection, LayoutOverflow},
        };

        const ROUNDS: usize = 32;
        const APPLICATION_MESSAGES: usize = 64;
        const INPUT_EVENTS: usize = ROUNDS * 5;

        struct FloodPresenter {
            inner: BmuxPresenter<Vec<u8>>,
            handle: flume::Receiver<RuntimeHandle<Message>>,
            admitted: Option<RuntimeHandle<Message>>,
            terminal_progress: Vec<u64>,
            sizes: Vec<Size>,
        }

        impl Presenter<BmuxProgram> for FloodPresenter {
            type Error = Error;

            fn resize(&mut self, size: Size) {
                self.sizes.push(size);
                self.inner.resize(size);
            }

            fn reset(&mut self, reason: ResetReason) {
                self.inner.reset(reason);
            }

            fn present(&mut self, program: &mut BmuxProgram) -> Result<PresentReport, Error> {
                let report = self.inner.present(program)?;
                if self.admitted.is_none() {
                    let handle = self.handle.try_recv().expect("handle installed before run");
                    // A bounded application flood competes with the independent
                    // terminal FIFO. Neither application work nor latest resize
                    // admission may reorder clicks around individual wheels.
                    for _ in 0..APPLICATION_MESSAGES {
                        assert!(handle.try_send(Message::Background(None)).is_ok());
                    }
                    for round in 0..ROUNDS {
                        for kind in [
                            MouseEventKind::Down(MouseButton::Left),
                            MouseEventKind::Up(MouseButton::Left),
                            MouseEventKind::ScrollDown,
                            MouseEventKind::Down(MouseButton::Left),
                            MouseEventKind::Up(MouseButton::Left),
                        ] {
                            handle
                                .try_send_terminal(Event::Mouse(MouseEvent::new(
                                    kind,
                                    Point::new(1, 1),
                                )))
                                .unwrap();
                        }
                        assert_eq!(
                            handle
                                .send_latest_terminal(Event::Resize(Size::new(
                                    81 + u16::try_from(round).unwrap(),
                                    24,
                                )))
                                .unwrap(),
                            if round == 0 {
                                LatestSendOutcome::Inserted
                            } else {
                                LatestSendOutcome::Replaced
                            }
                        );
                    }
                    assert!(
                        handle
                            .send_latest_terminal(Event::Mouse(MouseEvent::new(
                                MouseEventKind::ScrollDown,
                                Point::new(1, 1),
                            )))
                            .is_err(),
                        "wheel input must not be admitted to the coalescing lane"
                    );
                    self.admitted = Some(handle);
                }
                self.terminal_progress
                    .push(self.admitted.as_ref().unwrap().stats().terminal_processed);
                Ok(report)
            }
        }

        let config = crate::renderer::BmuxConfig::default();
        let (action_tx, action_rx) = flume::unbounded();
        let (resize_tx, _resize_rx) = flume::unbounded();
        let mut program = BmuxProgram::new(config.clone(), action_tx, resize_tx);
        program.resize(Size::new(80, 24));
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("scroll".into()),
                    direction: LayoutDirection::Column,
                    overflow_y: LayoutOverflow::Scroll,
                    width: Some(Number::Integer(640)),
                    height: Some(Number::Integer(384)),
                    children: (0..256)
                        .map(|row| Container {
                            str_id: Some(format!("row-{row}")),
                            width: Some(Number::Integer(640)),
                            height: Some(Number::Integer(16)),
                            actions: vec![Action {
                                trigger: ActionTrigger::Click,
                                effect: ActionType::Custom {
                                    action: format!("row-{row}"),
                                }
                                .into(),
                            }],
                            ..Container::default()
                        })
                        .collect(),
                    ..Container::default()
                }),
                None,
            )
            .unwrap();
        let (handle_tx, handle_rx) = flume::bounded(1);
        let presenter = FloodPresenter {
            inner: BmuxPresenter::new(Terminal::new(Vec::new(), Rect::new(0, 0, 80, 24)), &config),
            handle: handle_rx,
            admitted: None,
            terminal_progress: Vec::new(),
            sizes: Vec::new(),
        };
        let (runtime, handle) = Runtime::new(
            program,
            presenter,
            RuntimeConfig {
                reliable_capacity: APPLICATION_MESSAGES + 8,
                terminal_capacity: INPUT_EVENTS,
                messages_per_turn: 1,
                frame_interval: None,
                ..RuntimeConfig::default()
            },
        );
        handle_tx.send(handle.clone()).unwrap();
        // Start through a ready turn rather than the runtime's blocking receive
        // branch, so admission counters cover the entire subsequent flood.
        assert!(handle.try_send(Message::Background(None)).is_ok());
        let observed = Arc::new(Mutex::new(Vec::new()));
        let observed_actions = observed.clone();
        let diagnostics = handle.clone();
        let observe = async move {
            let mut actions = Vec::new();
            for _ in 0..ROUNDS * 2 {
                let action = action_rx.recv_async().await.unwrap().0;
                observed_actions.lock().unwrap().push(action.clone());
                actions.push(action);
            }
            // Synchronize on effects, not a sleep or guessed runtime duration.
            // Graceful shutdown lets the last custom completion settle.
            handle.send(Message::Shutdown).await.unwrap();
            (actions, action_rx)
        };
        // Timeout is solely a deadlock guard: correctness/progress is checked
        // below in events and scheduler turns, never milliseconds.
        let (output, (actions, action_rx)) = Box::pin(tokio::time::timeout(
            std::time::Duration::from_secs(30),
            async { tokio::join!(Box::pin(runtime.run()), observe) },
        ))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "runtime flood stalled: {:?}; actions={:?}",
                diagnostics.stats(),
                observed.lock().unwrap()
            )
        });
        let output = output.unwrap_or_else(|error| match error {
            RuntimeError::Program { error, .. } | RuntimeError::Presenter { error, .. } => {
                panic!("headless runtime failed: {error}")
            }
        });
        let expected: Vec<_> = (0..ROUNDS)
            .flat_map(|round| {
                [
                    format!("row-{}", 1 + round * 3),
                    format!("row-{}", 4 + round * 3),
                ]
            })
            .collect();
        assert_eq!(
            actions, expected,
            "clicks must straddle every individual wheel in FIFO order"
        );
        assert!(
            action_rx.is_empty(),
            "no duplicate clicks may remain after shutdown"
        );
        assert_eq!(
            output.stats.terminal_processed,
            u64::try_from(INPUT_EVENTS + 1).unwrap()
        );
        assert_eq!(
            output.stats.latest_replaced,
            u64::try_from(ROUNDS - 1).unwrap()
        );
        assert_eq!(output.stats.terminal_rejected, 0);
        assert_eq!(output.stats.reliable_rejected, 0);
        assert_eq!(output.stats.latest_rejected, 0);
        assert_eq!(output.stats.terminal_high_water, INPUT_EVENTS);
        assert!(
            output.stats.reliable_processed >= u64::try_from(APPLICATION_MESSAGES + 1).unwrap()
        );
        assert!(output.stats.scheduler_budget_exhausted > 0);
        assert_eq!(output.presenter.sizes.last(), Some(&Size::new(112, 24)));
        let progress = &output.presenter.terminal_progress;
        assert_eq!(progress.first(), Some(&0));
        assert_eq!(progress.last(), Some(&output.stats.terminal_processed));
        assert!(
            progress
                .windows(2)
                .all(|pair| pair[1] >= pair[0] && pair[1] - pair[0] <= 1),
            "a one-message turn must present before admitting the next terminal event"
        );
        assert!(output.stats.frames_presented >= u64::try_from(INPUT_EVENTS + 1).unwrap());
    }

    #[derive(Default)]
    struct OutputProbe {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
        fail_after: Option<usize>,
        fail_flush: bool,
    }

    impl Write for OutputProbe {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            let count = self.fail_after.map_or(bytes.len(), |limit| {
                limit.saturating_sub(self.bytes.len()).min(bytes.len())
            });
            if count == 0 {
                return Err(io::Error::other("test partial write"));
            }
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.fail_flush {
                return Err(io::Error::other("test flush"));
            }
            Ok(())
        }
    }

    #[test]
    fn frame_buffer_preserves_bytes_flush_boundary_and_bounded_capacity() {
        let mut probe = OutputProbe::default();
        {
            let mut output = FrameWriter::new(&mut probe);
            for _ in 0..2000 {
                output.write_all(b"\x1b[1;2Hpixel").unwrap();
            }
            let buffer = output.inner.as_ref().unwrap();
            assert_eq!(buffer.get_ref().bytes.len(), 0);
            assert_eq!(buffer.capacity(), 64 * 1024);
            output.flush().unwrap();
            let inner = output.inner.as_ref().unwrap().get_ref();
            assert_eq!(inner.bytes, b"\x1b[1;2Hpixel".repeat(2000));
            assert_eq!(inner.writes, 1);
            assert_eq!(inner.flushes, 1);
            output.write_all(&vec![b'x'; 128 * 1024]).unwrap();
            output.flush().unwrap();
        }
        assert_eq!(
            probe.bytes.len(),
            b"\x1b[1;2Hpixel".len() * 2000 + 128 * 1024
        );
    }

    #[test]
    fn failed_buffer_is_not_replayed_during_cleanup_or_drop() {
        let mut probe = OutputProbe {
            fail_after: Some(3),
            ..OutputProbe::default()
        };
        {
            let mut output = FrameWriter::new(&mut probe);
            output.write_all(b"failed-frame").unwrap();
            assert!(output.flush().is_err());
            output.inner.as_mut().unwrap().get_mut().fail_after = None;
            output.write_all(b"cleanup").unwrap();
            output.flush().unwrap();
            // Even an unflushed tail must never escape after terminal restoration.
            output.write_all(b"discard-on-drop").unwrap();
        }
        assert_eq!(probe.bytes, b"faicleanup");
    }

    #[test]
    fn underlying_flush_failure_propagates_without_duplicate_output() {
        let mut probe = OutputProbe {
            fail_flush: true,
            ..OutputProbe::default()
        };
        {
            let mut output = FrameWriter::new(&mut probe);
            output.write_all(b"frame").unwrap();
            assert!(output.flush().is_err());
            output.inner.as_mut().unwrap().get_mut().fail_flush = false;
            output.write_all(b"cleanup").unwrap();
            output.flush().unwrap();
        }
        assert_eq!(probe.bytes, b"framecleanup");
    }

    #[test]
    fn quit_chords_are_reserved_only_with_control() {
        for character in ['c', 'C', 'q', 'Q'] {
            let key = KeyStroke::simple(KeyCode::Char(character));
            assert!(!is_quit_event(&Event::Key(key)));
            let mut key = key;
            key.modifiers = Modifiers {
                ctrl: true,
                ..Modifiers::NONE
            };
            assert!(is_quit_event(&Event::Key(key)));
            key.modifiers.alt = true;
            assert!(!is_quit_event(&Event::Key(key)));
        }
        assert!(!is_quit_event(&Event::Key(KeyStroke::simple(
            KeyCode::Escape
        ))));
        assert!(!is_quit_event(&Event::Paste("\u{3}\u{11}".into())));
    }
}
