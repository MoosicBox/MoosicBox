//! Text/image presentation and host-owned embedding transactions.

use std::{
    io::{self, Write},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use bmux_tui::{
    event::Event,
    geometry::Size,
    paint::{LocalRect, PaintCx},
    terminal::Terminal,
};
use bmux_tui_runtime::{PresentReport, Presenter, Program, ResetReason, RuntimeEvent, Update};

use crate::{
    program::{BmuxProgram, Message},
    renderer::{BmuxRenderer, Error},
};

type TimingHandle = Arc<Mutex<Option<WriterTiming>>>;

#[derive(Default)]
pub(crate) struct WriterTiming {
    bytes: usize,
    writes: usize,
    flushes: usize,
    write_time: Duration,
    max_write: Duration,
    flush_time: Duration,
}

/// Transparent writer instrumentation, active only during a debug presentation.
#[cfg(any(test, not(all(unix, feature = "images"))))]
pub(crate) struct TimedWriter<W> {
    inner: W,
    timing: TimingHandle,
}
#[cfg(any(test, not(all(unix, feature = "images"))))]
impl<W> TimedWriter<W> {
    pub(crate) fn new(inner: W) -> (Self, TimingHandle) {
        let timing = Arc::new(Mutex::new(None));
        (
            Self {
                inner,
                timing: Arc::clone(&timing),
            },
            timing,
        )
    }
}
#[cfg(any(test, not(all(unix, feature = "images"))))]
impl<W: Write> Write for TimedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if !log::log_enabled!(log::Level::Debug) {
            return self.inner.write(bytes);
        }
        let start = Instant::now();
        let result = self.inner.write(bytes);
        let elapsed = start.elapsed();
        if let Ok(mut timing) = self.timing.lock()
            && let Some(timing) = timing.as_mut()
        {
            timing.writes += 1;
            timing.bytes = timing
                .bytes
                .saturating_add(result.as_ref().copied().unwrap_or(0));
            timing.write_time += elapsed;
            timing.max_write = timing.max_write.max(elapsed);
        }
        result
    }
    fn flush(&mut self) -> io::Result<()> {
        if !log::log_enabled!(log::Level::Debug) {
            return self.inner.flush();
        }
        let start = Instant::now();
        let result = self.inner.flush();
        let elapsed = start.elapsed();
        if let Ok(mut timing) = self.timing.lock()
            && let Some(timing) = timing.as_mut()
        {
            timing.flushes += 1;
            timing.flush_time += elapsed;
        }
        result
    }
}

/// Presenter which prepares layout before any output and commits it only after flush.
pub struct BmuxPresenter<W: Write> {
    timing: Option<TimingHandle>,
    #[cfg(feature = "images")]
    graphics_available: bool,
    #[cfg(feature = "images")]
    kitty_graphics_available: bool,
    #[cfg(feature = "images")]
    cell_pixels: (u16, u16),
    #[cfg(feature = "images")]
    inner: bmux_tui_runtime::ImageTerminalPresenter<W, fn(&mut BmuxProgram, &mut PaintCx<'_, '_>)>,
    #[cfg(not(feature = "images"))]
    inner: bmux_tui_runtime::TerminalPresenter<W, fn(&mut BmuxProgram, &mut PaintCx<'_, '_>)>,
}

impl<W: Write> BmuxPresenter<W> {
    #[must_use]
    pub fn new(terminal: Terminal<W>, policy: &crate::renderer::BmuxConfig) -> Self {
        #[cfg(feature = "images")]
        {
            let mut capabilities = bmux_image::host_caps::detect_from_env();
            let selected = std::env::var("HYPERCHAD_BMUX_IMAGE_PROTOCOL").ok();
            let protocol = match selected.as_deref() {
                Some("kitty") => crate::renderer::ImageProtocol::Kitty,
                Some("sixel") => crate::renderer::ImageProtocol::Sixel,
                Some("iterm2") => crate::renderer::ImageProtocol::Iterm2,
                Some("none" | "disabled") => crate::renderer::ImageProtocol::Disabled,
                _ => policy.image_protocol,
            };
            if protocol != crate::renderer::ImageProtocol::Auto {
                capabilities.kitty_graphics = protocol == crate::renderer::ImageProtocol::Kitty;
                capabilities.sixel = protocol == crate::renderer::ImageProtocol::Sixel;
                capabilities.iterm2_inline = protocol == crate::renderer::ImageProtocol::Iterm2;
            }
            let config = bmux_image::config::ImageConfig {
                enabled: policy.graphics_enabled
                    && protocol != crate::renderer::ImageProtocol::Disabled,
                max_image_bytes: policy.graphics.max_resource_bytes,
                // Allow headroom for lightweight synthetic rounded-corner tiles
                // alongside decoded artwork and icons.
                max_images_per_pane: policy.graphics.max_entries.saturating_mul(4),
            };
            Self {
                timing: None,
                graphics_available: config.enabled && capabilities.any_supported(),
                kitty_graphics_available: config.enabled && capabilities.kitty_graphics,
                cell_pixels: capabilities.fitting_cell_size(),
                inner: bmux_tui_runtime::ImageTerminalPresenter::new(
                    terminal,
                    paint_program as fn(&mut BmuxProgram, &mut PaintCx<'_, '_>),
                    capabilities,
                    config,
                ),
            }
        }
        #[cfg(not(feature = "images"))]
        {
            let _ = policy;
            Self {
                timing: None,
                inner: bmux_tui_runtime::TerminalPresenter::new(
                    terminal,
                    paint_program as fn(&mut BmuxProgram, &mut PaintCx<'_, '_>),
                ),
            }
        }
    }

    #[cfg(not(all(unix, feature = "images")))]
    pub(crate) fn set_writer_timing(&mut self, timing: TimingHandle) {
        self.timing = Some(timing);
    }

    /// Release protocol resources before returning the terminal to its owner.
    ///
    /// # Errors
    /// * Returns an error if terminal cleanup or flushing fails.
    pub fn cleanup(&mut self) -> Result<(), Error> {
        #[cfg(feature = "images")]
        self.inner.cleanup_images()?;
        Ok(())
    }
}

impl<W: Write> Presenter<BmuxProgram> for BmuxPresenter<W> {
    type Error = Error;

    fn resize(&mut self, size: Size) {
        self.inner.resize(size);
    }
    fn reset(&mut self, reason: ResetReason) {
        self.inner.reset(reason);
    }

    fn present(&mut self, program: &mut BmuxProgram) -> Result<PresentReport, Error> {
        #[cfg(feature = "images")]
        {
            program.set_graphics_available(self.graphics_available);
            program.set_kitty_graphics_available(self.kitty_graphics_available);
            program.set_cell_pixels(self.cell_pixels);
        }
        #[cfg(not(feature = "images"))]
        {
            program.set_graphics_available(false);
            program.set_kitty_graphics_available(false);
        }
        program.prepare()?;
        let measured = log::log_enabled!(log::Level::Debug) && self.timing.is_some();
        if measured
            && let Some(timing) = &self.timing
            && let Ok(mut timing) = timing.lock()
        {
            *timing = Some(WriterTiming::default());
        }
        let start = measured.then(Instant::now);
        let result = self.inner.present(program);
        let stages = program.performance_snapshot();
        log::debug!(
            "bmux stages sequence={} project_us={} controls_us={} reveal_us={} resource_us={} paint_us={} project_visited={} retained_nodes={} controls_visited={} reveal_visited={} resource_visited={} paint_visited={} full_layouts={} projection_used={} success={}",
            stages.sequence,
            stages.project_us,
            stages.controls_us,
            stages.reveal_us,
            stages.resource_us,
            stages.paint_us,
            stages.project_visited,
            stages.retained_nodes,
            stages.controls_visited,
            stages.reveal_visited,
            stages.resource_visited,
            stages.paint_visited,
            stages.full_layouts,
            stages.projection_used,
            result.is_ok(),
        );
        if let Some(start) = start {
            let elapsed = start.elapsed();
            if let Some(timing) = &self.timing
                && let Ok(mut timing) = timing.lock()
                && let Some(timing) = timing.take()
            {
                log::debug!(
                    "bmux presenter output present_us={} write_us={} max_write_us={} flush_us={} bytes={} writes={} flushes={} success={}",
                    elapsed.as_micros(),
                    timing.write_time.as_micros(),
                    timing.max_write.as_micros(),
                    timing.flush_time.as_micros(),
                    timing.bytes,
                    timing.writes,
                    timing.flushes,
                    result.is_ok()
                );
            }
        }
        match result {
            Ok(report) => {
                program.commit_prepared();
                Ok(report)
            }
            Err(error) => {
                program.discard_prepared();
                Err(Box::new(error))
            }
        }
    }
}

#[cfg(all(unix, feature = "images"))]
type AsyncInner<O> = bmux_tui_runtime::AsyncImageTerminalPresenter<
    fn(&mut BmuxProgram, &mut PaintCx<'_, '_>),
    bmux_tui_runtime::image_terminal_presenter::NoopPreparedConfiguration,
    O,
    Option<crate::program::PreparedCandidate>,
    fn(&mut BmuxProgram) -> Option<crate::program::PreparedCandidate>,
    fn(
        &mut BmuxProgram,
        Option<crate::program::PreparedCandidate>,
        &bmux_tui::hit::HitMap,
        &bmux_tui::focus::FocusTrap,
    ),
>;

/// Standalone Linux presenter: staging stays on the update loop; owned tty output
/// runs independently. Application authority advances only with the exact token.
#[cfg(all(unix, feature = "images"))]
pub(crate) struct AsyncBmuxPresenter<O: bmux_tui_runtime::CancellableOutput> {
    graphics_available: bool,
    kitty_graphics_available: bool,
    cell_pixels: (u16, u16),
    inner: AsyncInner<O>,
    replies: Option<bmux_tui_runtime::input::OpaqueInputQueue>,
    unmatched: bmux_tui_runtime::input::OpaqueInputQueue,
}

#[cfg(all(unix, feature = "images"))]
impl<O: bmux_tui_runtime::CancellableOutput> AsyncBmuxPresenter<O> {
    pub(crate) fn new(
        output: O,
        area: bmux_tui::geometry::Rect,
        policy: &crate::renderer::BmuxConfig,
    ) -> Self {
        let sync = BmuxPresenter::new(Terminal::new(Vec::new(), area), policy);
        Self {
            replies: None,
            unmatched: bmux_tui_runtime::input::OpaqueInputQueue::default(),
            graphics_available: sync.graphics_available,
            kitty_graphics_available: sync.kitty_graphics_available,
            cell_pixels: sync.cell_pixels,
            inner: bmux_tui_runtime::AsyncImageTerminalPresenter::new(
                sync.inner,
                output,
                BmuxProgram::take_prepared_candidate
                    as fn(&mut BmuxProgram) -> Option<crate::program::PreparedCandidate>,
                acknowledge_candidate
                    as fn(
                        &mut BmuxProgram,
                        Option<crate::program::PreparedCandidate>,
                        &bmux_tui::hit::HitMap,
                        &bmux_tui::focus::FocusTrap,
                    ),
            ),
        }
    }

    #[cfg(feature = "image-kitty")]
    pub(crate) async fn enable_local_probe(
        &mut self,
        replies: bmux_tui_runtime::input::OpaqueInputQueue,
        unmatched: bmux_tui_runtime::input::OpaqueInputQueue,
    ) -> Result<(), Error> {
        self.replies = Some(replies);
        self.unmatched = unmatched;
        self.inner.begin_shared_memory_probe(Instant::now()).await?;
        Ok(())
    }
    #[cfg_attr(
        not(feature = "image-kitty"),
        allow(
            clippy::needless_pass_by_ref_mut,
            reason = "kitty replies update the presenter's shared-memory probe"
        )
    )]
    fn process_replies(&mut self) -> Result<(), Error> {
        if let Some(replies) = &self.replies {
            while let Some(frame) = replies.take() {
                #[cfg(feature = "image-kitty")]
                if self
                    .inner
                    .handle_shared_memory_reply(&frame, Instant::now())
                {
                    continue;
                }
                self.unmatched.push(frame)?;
            }
        }
        Ok(())
    }

    pub(crate) async fn deliver_control(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        self.inner
            .deliver_control(bytes, std::time::Duration::from_millis(250))
            .await?;
        Ok(())
    }

    pub(crate) async fn cleanup(&mut self) -> Result<(), Error> {
        self.inner
            .cleanup_images(std::time::Duration::from_millis(250))
            .await?;
        Ok(())
    }
}

#[cfg(all(unix, feature = "images"))]
fn acknowledge_candidate(
    program: &mut BmuxProgram,
    token: Option<crate::program::PreparedCandidate>,
    _: &bmux_tui::hit::HitMap,
    _: &bmux_tui::focus::FocusTrap,
) {
    if let Some(token) = token {
        program.commit_candidate(token);
    }
}

#[cfg(all(unix, feature = "images"))]
impl<O: bmux_tui_runtime::CancellableOutput> Presenter<BmuxProgram> for AsyncBmuxPresenter<O> {
    type Error = Error;
    fn resize(&mut self, size: Size) {
        self.inner.resize(size);
    }
    fn reset(&mut self, reason: ResetReason) {
        self.inner.reset(reason);
    }
    fn present(&mut self, _: &mut BmuxProgram) -> Result<PresentReport, Error> {
        Err(Box::new(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "asynchronous presenter requires Runtime",
        )))
    }
    fn start_present(&mut self, program: &mut BmuxProgram) -> Result<Option<PresentReport>, Error> {
        self.process_replies()?;
        program.set_graphics_available(self.graphics_available);
        program.set_kitty_graphics_available(self.kitty_graphics_available);
        program.set_cell_pixels(self.cell_pixels);
        program.prepare()?;
        match self.inner.start_present(program) {
            Ok(report) => Ok(report),
            Err(error) => {
                program.discard_prepared();
                Err(Box::new(error))
            }
        }
    }
    fn poll_present(
        &mut self,
        cx: &mut std::task::Context<'_>,
        program: &mut BmuxProgram,
    ) -> std::task::Poll<Result<PresentReport, Error>> {
        let result = self.inner.poll_present(cx, program);
        if result.is_ready()
            && let Err(error) = self.process_replies()
        {
            return std::task::Poll::Ready(Err(error));
        }
        result.map(|result| result.map_err(|error| Box::new(error) as Error))
    }
    fn cancel_present(&mut self) {
        self.inner.cancel_present();
    }
}

fn paint_program(program: &mut BmuxProgram, cx: &mut PaintCx<'_, '_>) {
    program.paint(cx);
}

/// A host-driven interactive surface. It never owns a writer or reads terminal input.
/// The host must commit only after its enclosing output transaction succeeds.
pub struct EmbeddedSurface {
    pub program: BmuxProgram,
    receiver: flume::Receiver<Message>,
    next_ticket: u64,
    prepared_ticket: Option<u64>,
}

impl BmuxRenderer {
    /// Transfer the sole document owner to an embedding host.
    ///
    /// # Errors
    /// * Returns an error if a runner or another embedded owner already exists.
    pub fn into_embedded(self) -> Result<EmbeddedSurface, Error> {
        let receiver = self.take_receiver()?;
        Ok(EmbeddedSurface {
            program: BmuxProgram::from_shared(Arc::clone(&self.shared)),
            receiver,
            next_ticket: 0,
            prepared_ticket: None,
        })
    }
}

impl EmbeddedSurface {
    /// Apply at most one bounded runtime turn. The host schedules returned commands/subscriptions.
    ///
    /// # Errors
    /// * Returns document/action errors without committing candidate presentation state.
    pub fn drain(&mut self) -> Result<Update<Message>, Error> {
        self.discard();
        let mut update = Update::none();
        let start = std::time::Instant::now();
        for _ in 0..self.program.config().runtime.messages_per_turn.max(1) {
            let Ok(message) = self.receiver.try_recv() else {
                break;
            };
            update = update.merge(self.program.update(RuntimeEvent::Message(message))?);
            if start.elapsed() >= self.program.config().runtime.processing_time_per_turn {
                break;
            }
        }
        Ok(update)
    }

    /// Route local-coordinate input against the last successfully committed layout.
    ///
    /// # Errors
    /// * Returns an error when the input effect fails validation.
    pub fn event(&mut self, event: Event) -> Result<Update<Message>, Error> {
        self.discard();
        self.program.update(RuntimeEvent::Terminal(event))
    }

    /// Prepare a bounded scene for the supplied local viewport.
    ///
    /// # Errors
    /// * Returns a layout/resource error, or ticket exhaustion.
    pub fn prepare(&mut self, size: Size) -> Result<u64, Error> {
        self.program.resize(size);
        self.program.prepare()?;
        self.next_ticket = self
            .next_ticket
            .checked_add(1)
            .ok_or_else(|| io::Error::other("embedded presentation ticket exhausted"))?;
        self.prepared_ticket = Some(self.next_ticket);
        Ok(self.next_ticket)
    }

    /// Paint into the host's already translated/clipped context. The host compositor owns images.
    ///
    /// # Errors
    /// * Returns an error for an expired preparation ticket.
    pub fn paint(&mut self, ticket: u64, cx: &mut PaintCx<'_, '_>) -> Result<(), Error> {
        self.check(ticket)?;
        self.program.paint(cx);
        Ok(())
    }

    /// Publish input geometry after the host flush succeeds.
    ///
    /// # Errors
    /// * Returns an error for an expired preparation ticket.
    pub fn commit(&mut self, ticket: u64, report: PresentReport) -> Result<Update<Message>, Error> {
        self.check(ticket)?;
        self.program.commit_prepared();
        self.prepared_ticket = None;
        Ok(self.program.presentation_committed(report))
    }

    /// Discard a candidate after failed or cancelled host output.
    pub fn discard(&mut self) {
        self.prepared_ticket = None;
        self.program.discard_prepared();
    }

    fn check(&self, ticket: u64) -> Result<(), Error> {
        if self.prepared_ticket == Some(ticket) {
            Ok(())
        } else {
            Err(io::Error::other("stale embedded presentation ticket").into())
        }
    }
}

/// Paint only the authoritative layout's preformatted text; no geometry is recomputed.
#[cfg(test)]
pub(crate) fn paint_text(
    tree: &crate::layout::LayoutTree,
    controls: &crate::controls::Controls,
    cx: &mut PaintCx<'_, '_>,
) {
    for node in &tree.nodes {
        paint_node_text_with_options(node, controls, cx, &[]);
    }
}

fn subtract_cell_rects(
    base: crate::layout::CellRect,
    cutouts: &[crate::layout::CellRect],
) -> Vec<crate::layout::CellRect> {
    let mut regions = vec![base];
    for &cut in cutouts {
        let mut next = Vec::with_capacity(regions.len());
        for region in regions {
            let overlap = region.intersection(cut);
            if overlap.width == 0 || overlap.height == 0 {
                next.push(region);
                continue;
            }
            if overlap.y > region.y {
                next.push(crate::layout::CellRect::new(
                    region.x,
                    region.y,
                    region.width,
                    u64::try_from(overlap.y - region.y).unwrap_or(0),
                ));
            }
            if overlap.bottom() < region.bottom() {
                next.push(crate::layout::CellRect::new(
                    region.x,
                    overlap.bottom(),
                    region.width,
                    u64::try_from(region.bottom() - overlap.bottom()).unwrap_or(0),
                ));
            }
            if overlap.x > region.x {
                next.push(crate::layout::CellRect::new(
                    region.x,
                    overlap.y,
                    u64::try_from(overlap.x - region.x).unwrap_or(0),
                    overlap.height,
                ));
            }
            if overlap.right() < region.right() {
                next.push(crate::layout::CellRect::new(
                    overlap.right(),
                    overlap.y,
                    u64::try_from(region.right() - overlap.right()).unwrap_or(0),
                    overlap.height,
                ));
            }
        }
        regions = next;
        if regions.is_empty() {
            break;
        }
    }
    regions
}

fn cell_rect_to_local(bounds: crate::layout::CellRect) -> LocalRect {
    LocalRect::new(
        i32::try_from(bounds.x).unwrap_or(if bounds.x < 0 { i32::MIN } else { i32::MAX }),
        bounds.y,
        u16::try_from(bounds.width).unwrap_or(u16::MAX),
        u16::try_from(bounds.height).unwrap_or(u16::MAX),
    )
}

pub(crate) fn paint_node_text_with_options(
    node: &crate::layout::ResolvedNode,
    controls: &crate::controls::Controls,
    cx: &mut PaintCx<'_, '_>,
    kitty_covered_tiles: &[crate::layout::CellRect],
) {
    if !node.visible {
        return;
    }
    let skip_unicode_border = !kitty_covered_tiles.is_empty();
    let has_border = node.decoration.border.any();
    let paint_bg = node.style.style.bg.is_some()
        && node.style.background_fill != crate::layout::BackgroundFill::Transparent;
    if paint_bg || (has_border && !skip_unicode_border) {
        // Backgrounds and borders cover the border box, including padding;
        // only ancestors clip them. The node's own overflow clip applies to its content.
        let clip = node.clip.terminal();
        cx.with_child(
            0,
            0,
            LocalRect::new(
                i32::from(clip.x),
                i64::from(clip.y),
                clip.width,
                clip.height,
            ),
            |cx| {
                let bounds = node.bounds;
                let rect = cell_rect_to_local(bounds);
                if let Some(bg) = node.style.style.bg {
                    match node.style.background_fill {
                        crate::layout::BackgroundFill::Opaque => {
                            if kitty_covered_tiles.is_empty() {
                                cx.fill(rect, " ", node.style.style);
                            } else {
                                // Leave Kitty-covered perimeter cells untouched so transparent
                                // pixels outside the rounded curve reveal whatever is behind.
                                for uncovered in subtract_cell_rects(bounds, kitty_covered_tiles) {
                                    cx.fill(cell_rect_to_local(uncovered), " ", node.style.style);
                                }
                            }
                        }
                        crate::layout::BackgroundFill::Translucent => {
                            cx.restyle(
                                rect,
                                bmux_tui::style::Style::new()
                                    .bg(bg)
                                    .add_modifier(bmux_tui::style::Modifier::DIM),
                            );
                        }
                        crate::layout::BackgroundFill::Transparent => {}
                    }
                }
                if has_border && !skip_unicode_border {
                    paint_box_border(rect, &node.decoration, node.style.style.bg, cx);
                }
            },
        );
    }
    let clip = node.text_clip.terminal();
    cx.with_child(
        0,
        0,
        LocalRect::new(
            i32::from(clip.x),
            i64::from(clip.y),
            clip.width,
            clip.height,
        ),
        |cx| {
            for fragment in &node.text {
                if fragment.visible {
                    let style = fragment
                        .sources
                        .iter()
                        .fold(fragment.style, |style, source| {
                            controls.inline_style(&source.path, style)
                        });
                    cx.write_line(
                        LocalRect::new(
                            i32::try_from(fragment.bounds.x).unwrap_or(if fragment.bounds.x < 0 {
                                i32::MIN
                            } else {
                                i32::MAX
                            }),
                            fragment.bounds.y,
                            u16::try_from(fragment.bounds.width).unwrap_or(u16::MAX),
                            1,
                        ),
                        &bmux_tui::text::Line::from_spans(vec![bmux_tui::text::Span::styled(
                            fragment.text.clone(),
                            style,
                        )]),
                    );
                }
            }
        },
    );
}

#[allow(clippy::too_many_lines)]
fn paint_box_border(
    rect: LocalRect,
    decoration: &crate::layout::BoxDecoration,
    box_bg: Option<bmux_tui::style::Color>,
    cx: &mut PaintCx<'_, '_>,
) {
    if rect.width == 0 || rect.height == 0 {
        return;
    }
    let border = &decoration.border;
    let radius = &decoration.radius;
    let draw_top = border.top.is_some() && (rect.height >= 2 || border.bottom.is_none());
    let draw_bottom = border.bottom.is_some() && (rect.height >= 2 || border.top.is_none());
    let draw_left = border.left.is_some() && (rect.width >= 2 || border.right.is_none());
    let draw_right = border.right.is_some() && (rect.width >= 2 || border.left.is_none());

    let corner_style = |fg: bmux_tui::style::Color, rounded: bool| {
        let mut style = bmux_tui::style::Style::new().fg(fg);
        if let Some(bg) = if rounded {
            decoration.parent_bg.or(box_bg)
        } else {
            box_bg.or(decoration.parent_bg)
        } {
            style = style.bg(bg);
        }
        style
    };
    let edge_style = |fg: bmux_tui::style::Color| {
        let mut style = bmux_tui::style::Style::new().fg(fg);
        if let Some(bg) = box_bg.or(decoration.parent_bg) {
            style = style.bg(bg);
        }
        style
    };
    let write_cell = |cx: &mut PaintCx<'_, '_>, x: i32, y: i64, glyph: &str, style| {
        cx.write_line(
            LocalRect::new(x, y, 1, 1),
            &bmux_tui::text::Line::from_spans(vec![bmux_tui::text::Span::styled(
                glyph.to_owned(),
                style,
            )]),
        );
    };

    let right_x = rect.x + i32::from(rect.width - 1);
    let bottom_y = rect.y + i64::from(rect.height - 1);

    if draw_top && let Some(top) = border.top {
        let left_inset = u16::from(draw_left);
        let right_inset = u16::from(draw_right);
        let span = rect.width.saturating_sub(left_inset + right_inset);
        if span > 0 {
            cx.write_line(
                LocalRect::new(rect.x + i32::from(left_inset), rect.y, span, 1),
                &bmux_tui::text::Line::from_spans(vec![bmux_tui::text::Span::styled(
                    "─".repeat(usize::from(span)),
                    edge_style(top.color),
                )]),
            );
        }
    }
    if draw_bottom && let Some(bottom) = border.bottom {
        let left_inset = u16::from(draw_left);
        let right_inset = u16::from(draw_right);
        let span = rect.width.saturating_sub(left_inset + right_inset);
        if span > 0 {
            cx.write_line(
                LocalRect::new(rect.x + i32::from(left_inset), bottom_y, span, 1),
                &bmux_tui::text::Line::from_spans(vec![bmux_tui::text::Span::styled(
                    "─".repeat(usize::from(span)),
                    edge_style(bottom.color),
                )]),
            );
        }
    }
    let y_start = i64::from(draw_top);
    let y_end = i64::from(rect.height.saturating_sub(u16::from(draw_bottom)));
    if draw_left && let Some(left) = border.left {
        let style = edge_style(left.color);
        for row in y_start..y_end {
            write_cell(cx, rect.x, rect.y + row, "│", style);
        }
    }
    if draw_right && let Some(right) = border.right {
        let style = edge_style(right.color);
        for row in y_start..y_end {
            write_cell(cx, right_x, rect.y + row, "│", style);
        }
    }

    if draw_top
        && draw_left
        && let Some(top) = border.top
    {
        let rounded = radius.top_left > 0;
        write_cell(
            cx,
            rect.x,
            rect.y,
            if rounded { "╭" } else { "┌" },
            corner_style(top.color, rounded),
        );
    }
    if draw_top
        && draw_right
        && let Some(top) = border.top
    {
        let rounded = radius.top_right > 0;
        write_cell(
            cx,
            right_x,
            rect.y,
            if rounded { "╮" } else { "┐" },
            corner_style(top.color, rounded),
        );
    }
    if draw_bottom
        && draw_left
        && let Some(bottom) = border.bottom
    {
        let rounded = radius.bottom_left > 0;
        write_cell(
            cx,
            rect.x,
            bottom_y,
            if rounded { "╰" } else { "└" },
            corner_style(bottom.color, rounded),
        );
    }
    if draw_bottom
        && draw_right
        && let Some(bottom) = border.bottom
    {
        let rounded = radius.bottom_right > 0;
        write_cell(
            cx,
            right_x,
            bottom_y,
            if rounded { "╯" } else { "┘" },
            corner_style(bottom.color, rounded),
        );
    }
}

#[cfg(test)]
mod writer_tests {
    use super::*;

    // Enable the production debug-only instrumentation without sleeps or a
    // wall-clock threshold. No other test in this crate installs a logger.
    fn enable_writer_metrics() {
        struct DebugLogger;
        impl log::Log for DebugLogger {
            fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
                metadata.level() <= log::Level::Debug
            }
            fn log(&self, _: &log::Record<'_>) {}
            fn flush(&self) {}
        }
        static LOGGER: DebugLogger = DebugLogger;
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            log::set_logger(&LOGGER).expect("writer test logger");
            log::set_max_level(log::LevelFilter::Debug);
        });
        assert!(log::log_enabled!(log::Level::Debug));
    }

    #[cfg(all(unix, feature = "images"))]
    #[tokio::test]
    async fn async_bmux_actual_path_defers_authority_and_keeps_exact_frame_under_slow_flush() {
        use bmux_tui::geometry::Rect;
        use hyperchad_renderer::View;
        use hyperchad_transformer::{Container, Number};
        use std::sync::atomic::{AtomicBool, Ordering};

        struct SlowOutput {
            started: Arc<AtomicBool>,
            released: Arc<AtomicBool>,
        }
        impl bmux_tui_runtime::CancellableOutput for SlowOutput {
            fn deliver(&mut self, _: &[u8], cancelled: &AtomicBool) -> io::Result<()> {
                self.started.store(true, Ordering::Release);
                while !self.released.load(Ordering::Acquire) && !cancelled.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if cancelled.load(Ordering::Acquire) {
                    Err(io::Error::other("cancelled"))
                } else {
                    Ok(())
                }
            }
        }
        let config = crate::renderer::BmuxConfig::default();
        let (action_tx, _action_rx) = flume::unbounded();
        let (resize_tx, _resize_rx) = flume::unbounded();
        let mut program = BmuxProgram::new(config.clone(), action_tx, resize_tx);
        program.resize(Size::new(20, 4));
        let view = |label: &str| {
            View::from(Container {
                str_id: Some(label.into()),
                width: Some(Number::Integer(160)),
                height: Some(Number::Integer(32)),
                ..Container::default()
            })
        };
        program.apply_view(view("submitted"), None).unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let mut presenter = AsyncBmuxPresenter::new(
            SlowOutput {
                started: Arc::clone(&started),
                released: Arc::clone(&released),
            },
            Rect::new(0, 0, 20, 4),
            &config,
        );
        assert!(presenter.start_present(&mut program).unwrap().is_none());
        while !started.load(Ordering::Acquire) {
            tokio::task::yield_now().await;
        }
        assert!(presenter.inner.terminal().retained_buffer().is_none());
        let prepared_sequence = program.performance_snapshot().sequence;
        // Updates and even newer candidate preparation happen before flush release.
        program.apply_view(view("newer"), None).unwrap();
        program.prepare().unwrap();
        assert!(program.performance_snapshot().sequence > prepared_sequence);
        assert!(presenter.inner.terminal().retained_buffer().is_none());
        released.store(true, Ordering::Release);
        tokio::time::timeout(
            Duration::from_secs(2),
            std::future::poll_fn(|cx| presenter.poll_present(cx, &mut program)),
        )
        .await
        .expect("bounded flush")
        .unwrap();
        assert!(presenter.inner.terminal().retained_buffer().is_some());
        // A second submission must perform exactly one fresh prepare, not replay queued frames.
        let before = program.performance_snapshot().sequence;
        assert!(presenter.start_present(&mut program).unwrap().is_none());
        assert_eq!(program.performance_snapshot().sequence, before + 1);
        std::future::poll_fn(|cx| presenter.poll_present(cx, &mut program))
            .await
            .unwrap();
        presenter.cleanup().await.unwrap();
    }

    #[derive(Default)]
    struct ContractWriter {
        recorded: Option<Vec<u8>>,
        accepted: usize,
        writes: usize,
        flushes: usize,
        fail_after_writes: Option<usize>,
        fail_flush: bool,
        virtual_write_time: Duration,
        virtual_flush_time: Duration,
    }

    impl Write for ContractWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            // Logical service costs model separate write/flush pressure. They
            // deliberately do not advance TimedWriter's real Instant clock.
            self.virtual_write_time += Duration::from_micros(7);
            if self
                .fail_after_writes
                .is_some_and(|limit| self.writes > limit)
            {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "contract write"));
            }
            let accepted = bytes.len().min(2);
            self.accepted += accepted;
            if let Some(recorded) = &mut self.recorded {
                recorded.extend_from_slice(&bytes[..accepted]);
            }
            Ok(accepted)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            self.virtual_flush_time += Duration::from_micros(13);
            if self.fail_flush {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "contract flush"));
            }
            Ok(())
        }
    }

    fn assert_writer_counts(timing: &TimingHandle, bytes: usize, writes: usize, flushes: usize) {
        let guard = timing.lock().unwrap();
        let timing = guard.as_ref().expect("active timing window");
        assert_eq!(timing.bytes, bytes);
        assert_eq!(timing.writes, writes);
        assert_eq!(timing.flushes, flushes);
        assert!(timing.max_write <= timing.write_time);
        if flushes == 0 {
            assert_eq!(timing.flush_time, Duration::ZERO);
        }
        drop(guard);
    }

    #[test]
    fn timed_writer_counting_and_recording_sinks_match_short_write_contract() {
        enable_writer_metrics();
        let payload = b"\x1b_Ga=t,m=0;AQID\x1b\\\x1b[2;3H";
        for recorded in [None, Some(Vec::new())] {
            let (mut writer, timing) = TimedWriter::new(ContractWriter {
                recorded,
                ..Default::default()
            });
            *timing.lock().unwrap() = Some(WriterTiming::default());
            writer.write_all(payload).unwrap();
            let expected_calls = payload.len().div_ceil(2);
            assert_eq!(writer.inner.accepted, payload.len());
            assert_eq!(writer.inner.writes, expected_calls);
            assert_eq!(writer.inner.flushes, 0);
            assert_writer_counts(&timing, payload.len(), expected_calls, 0);
            if let Some(recorded) = &writer.inner.recorded {
                assert_eq!(recorded, payload);
            }
            writer.flush().unwrap();
            assert_writer_counts(&timing, payload.len(), expected_calls, 1);
            assert_eq!(writer.inner.flushes, 1);
            assert_eq!(
                writer.inner.virtual_write_time,
                Duration::from_micros(7) * u32::try_from(expected_calls).unwrap()
            );
            assert_eq!(writer.inner.virtual_flush_time, Duration::from_micros(13));
        }
    }

    #[test]
    fn timed_writer_short_writes_preserve_flush_failure_and_metrics() {
        enable_writer_metrics();
        let (mut writer, timing) = TimedWriter::new(ContractWriter {
            recorded: Some(Vec::new()),
            fail_flush: true,
            ..Default::default()
        });
        *timing.lock().unwrap() = Some(WriterTiming::default());
        writer.write_all(b"abcde").unwrap();
        let error = writer.flush().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(error.to_string(), "contract flush");
        assert_eq!(writer.inner.recorded.as_deref(), Some(b"abcde".as_slice()));
        assert_eq!(writer.inner.accepted, 5);
        assert_eq!(writer.inner.writes, 3);
        assert_eq!(writer.inner.flushes, 1);
        assert_writer_counts(&timing, 5, 3, 1);
        assert_eq!(writer.inner.virtual_write_time, Duration::from_micros(21));
        assert_eq!(writer.inner.virtual_flush_time, Duration::from_micros(13));
    }

    #[test]
    fn timed_writer_write_error_preserves_accepted_prefix_and_metrics() {
        enable_writer_metrics();
        let (mut writer, timing) = TimedWriter::new(ContractWriter {
            recorded: Some(Vec::new()),
            fail_after_writes: Some(1),
            ..Default::default()
        });
        *timing.lock().unwrap() = Some(WriterTiming::default());
        let error = writer.write_all(b"abcde").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(error.to_string(), "contract write");
        assert_eq!(writer.inner.recorded.as_deref(), Some(b"ab".as_slice()));
        assert_eq!(writer.inner.accepted, 2);
        assert_eq!(writer.inner.writes, 2);
        assert_eq!(writer.inner.flushes, 0);
        assert_writer_counts(&timing, 2, 2, 0);
        assert_eq!(writer.inner.virtual_write_time, Duration::from_micros(14));
        assert_eq!(writer.inner.virtual_flush_time, Duration::ZERO);
        // A caller-owned flush is forwarded even after a write error; no
        // accepted prefix or failed suffix is retried by the wrapper.
        writer.flush().unwrap();
        assert_writer_counts(&timing, 2, 2, 1);
        assert_eq!(writer.inner.recorded.as_deref(), Some(b"ab".as_slice()));
        assert_eq!(writer.inner.writes, 2);
        assert_eq!(writer.inner.flushes, 1);
    }

    #[test]
    fn timed_writer_records_only_active_window_and_preserves_flush_boundaries() {
        enable_writer_metrics();
        let (mut writer, timing) = TimedWriter::new(ContractWriter {
            recorded: Some(Vec::new()),
            ..Default::default()
        });
        writer.write_all(b"pre").unwrap();
        writer.flush().unwrap();
        assert!(timing.lock().unwrap().is_none());
        *timing.lock().unwrap() = Some(WriterTiming::default());
        writer.write_all(b"frame").unwrap();
        assert_writer_counts(&timing, 5, 3, 0);
        writer.flush().unwrap();
        assert_writer_counts(&timing, 5, 3, 1);
        let report = timing.lock().unwrap().take().unwrap();
        writer.write_all(b"post").unwrap();
        writer.flush().unwrap();
        assert!(timing.lock().unwrap().is_none());
        assert_eq!((report.bytes, report.writes, report.flushes), (5, 3, 1));
        assert_eq!(
            writer.inner.recorded.as_deref(),
            Some(b"preframepost".as_slice())
        );
        assert_eq!(writer.inner.accepted, 12);
        assert_eq!(writer.inner.writes, 7);
        assert_eq!(writer.inner.flushes, 3);
        assert_eq!(writer.inner.virtual_write_time, Duration::from_micros(49));
        assert_eq!(writer.inner.virtual_flush_time, Duration::from_micros(39));
    }

    #[derive(Default)]
    struct PartialWriter {
        bytes: Vec<u8>,
        fail: bool,
        flushes: usize,
    }
    impl Write for PartialWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.fail {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "test write"));
            }
            let count = bytes.len().min(2);
            self.bytes.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.fail {
                return Err(io::Error::other("test flush"));
            }
            Ok(())
        }
    }
    #[test]
    fn timed_writer_preserves_partial_writes_and_write_all() {
        let (mut writer, _) = TimedWriter::new(PartialWriter::default());
        assert_eq!(writer.write(b"abcd").unwrap(), 2);
        writer.write_all(b"efghi").unwrap();
        writer.flush().unwrap();
        assert_eq!(writer.inner.bytes, b"abefghi");
        assert_eq!(writer.inner.flushes, 1);
    }
    #[test]
    fn timed_writer_preserves_write_and_flush_errors() {
        let (mut writer, _) = TimedWriter::new(PartialWriter {
            fail: true,
            ..Default::default()
        });
        let error = writer.write(b"payload").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(error.to_string(), "test write");
        let error = writer.flush().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert_eq!(error.to_string(), "test flush");
        assert_eq!(writer.inner.bytes.len(), 0);
        assert_eq!(writer.inner.flushes, 1);
    }
}

#[cfg(test)]
mod box_decoration_tests {
    use bmux_tui::{
        buffer::Buffer,
        frame::Frame,
        geometry::{Point, Rect},
        image::{ImageContribution, ImagePayload},
        paint::PaintCx,
        style::Color,
    };
    use hyperchad_renderer::View;
    use hyperchad_transformer::{Container, Element, Number};

    use crate::{
        graphics::{apply_corner_radii_mask, rasterize_rounded_box},
        program::BmuxProgram,
        renderer::BmuxConfig,
    };

    fn make_program() -> BmuxProgram {
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        BmuxProgram::new(BmuxConfig::default(), actions, resize)
    }

    #[test]
    fn rounded_and_sharp_borders_draw_per_corner_with_parent_bg() {
        let mut program = make_program();
        program.set_graphics_available(false);
        let parent_bg = hyperchad_color::Color::from_hex("#102030");
        let box_bg = hyperchad_color::Color::from_hex("#222222");
        let border = Some((
            hyperchad_color::Color::from_hex("#888888"),
            Number::Integer(2),
        ));
        let root = Container {
            element: Element::Div,
            width: Some(Number::Integer(160)),
            height: Some(Number::Integer(160)),
            background: Some(parent_bg),
            children: vec![Container {
                element: Element::Div,
                str_id: Some("card".into()),
                width: Some(Number::Integer(80)),
                height: Some(Number::Integer(48)),
                background: Some(box_bg),
                border_top: border.clone(),
                border_right: border.clone(),
                border_bottom: border.clone(),
                border_left: border,
                border_top_left_radius: Some(Number::Integer(8)),
                border_top_right_radius: Some(Number::Integer(8)),
                ..Default::default()
            }],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 10));
        let mut frame = Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));

        assert_eq!(buffer.get(Point::new(0, 0)).unwrap().symbol, "╭");
        assert_eq!(
            buffer.get(Point::new(0, 0)).unwrap().style.bg,
            Some(Color::Rgb(parent_bg.r, parent_bg.g, parent_bg.b))
        );
        assert_eq!(buffer.get(Point::new(11, 0)).unwrap().symbol, "╮");
        assert_eq!(buffer.get(Point::new(0, 4)).unwrap().symbol, "└");
        assert_eq!(buffer.get(Point::new(11, 4)).unwrap().symbol, "┘");
        assert_eq!(buffer.get(Point::new(1, 0)).unwrap().symbol, "─");
        assert_eq!(buffer.get(Point::new(0, 1)).unwrap().symbol, "│");
    }

    #[test]
    fn styled_button_renders_centered_label_without_brackets_and_unstyled_keeps_brackets() {
        let mut program = make_program();
        program.set_graphics_available(false);
        let root = Container {
            element: Element::Div,
            width: Some(Number::Integer(320)),
            height: Some(Number::Integer(160)),
            background: Some(hyperchad_color::Color::from_hex("#181a1b")),
            children: vec![
                Container {
                    element: Element::Button { r#type: None },
                    str_id: Some("styled".into()),
                    background: Some(hyperchad_color::Color::from_hex("#ffffff")),
                    border_top_left_radius: Some(Number::Integer(5)),
                    border_top_right_radius: Some(Number::Integer(5)),
                    border_bottom_left_radius: Some(Number::Integer(5)),
                    border_bottom_right_radius: Some(Number::Integer(5)),
                    children: vec![Container {
                        element: Element::Raw {
                            value: "Search".into(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Container {
                    element: Element::Button { r#type: None },
                    str_id: Some("plain".into()),
                    children: vec![Container {
                        element: Element::Raw {
                            value: "Save".into(),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 40, 10));
        let mut frame = Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));

        let row0: String = (0..40)
            .map(|x| buffer.get(Point::new(x, 0)).unwrap().symbol.as_str())
            .collect();
        let row1: String = (0..40)
            .map(|x| buffer.get(Point::new(x, 1)).unwrap().symbol.as_str())
            .collect();
        assert!(
            row0.contains("Search") && !row0.contains("[ Search ]"),
            "row0={row0:?}"
        );
        assert!(row1.contains("[ Save ]"), "row1={row1:?}");
    }

    #[test]
    fn rounded_text_container_emits_only_non_text_corner_tiles() {
        let mut program = make_program();
        program.set_graphics_available(true);
        program.set_kitty_graphics_available(true);
        let parent_bg = hyperchad_color::Color::from_hex("#181a1b");
        let root = Container {
            element: Element::Div,
            width: Some(Number::Integer(160)),
            height: Some(Number::Integer(160)),
            background: Some(parent_bg),
            children: vec![Container {
                element: Element::Button { r#type: None },
                str_id: Some("pill".into()),
                width: Some(Number::Integer(80)),
                height: Some(Number::Integer(32)),
                background: Some(hyperchad_color::Color::from_hex("#ffffff")),
                border_top_left_radius: Some(Number::Integer(8)),
                border_top_right_radius: Some(Number::Integer(8)),
                border_bottom_left_radius: Some(Number::Integer(8)),
                border_bottom_right_radius: Some(Number::Integer(8)),
                children: vec![Container {
                    element: Element::Raw {
                        value: "Play".into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        let mut buffer = Buffer::empty(Rect::new(0, 0, 20, 10));
        let mut frame = Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));

        let placements: Vec<_> = frame
            .images()
            .iter()
            .filter_map(|contribution| match contribution {
                ImageContribution::Present(placement) => Some(placement.clone()),
                ImageContribution::Remove(_) => None,
            })
            .collect();
        drop(frame);

        // Must emit corner tiles, and none of them may overlap the centered "Play" text.
        assert!(
            !placements.is_empty(),
            "expected Kitty anti-aliased corner tiles"
        );
        let row0: String = (0..10)
            .map(|x| buffer.get(Point::new(x, 0)).unwrap().symbol.as_str())
            .collect();
        let row1: String = (0..10)
            .map(|x| buffer.get(Point::new(x, 1)).unwrap().symbol.as_str())
            .collect();
        let (text_row, text_col) = row0.find("Play").map_or_else(
            || {
                (
                    1u16,
                    u16::try_from(row1.find("Play").expect("Play label must be painted")).unwrap(),
                )
            },
            |col| (0u16, u16::try_from(col).unwrap()),
        );
        let text_rect = Rect::new(text_col, text_row, 4, 1);
        for placement in &placements {
            let overlap = placement.destination.intersection(text_rect);
            assert!(
                overlap.width == 0 || overlap.height == 0,
                "corner tile {:?} overlapped text rect {:?}",
                placement.destination,
                text_rect
            );
            let ImagePayload::Pixels { bytes, .. } = &placement.payload else {
                panic!("expected RGBA pixel payload");
            };
            // Kitty corner tiles use true RGBA alpha so pixels outside the rounded
            // curve stay transparent over whatever cell/image lies behind.
            assert!(
                bytes.as_chunks::<4>().0.iter().any(|px| px[3] == 0)
                    && bytes.as_chunks::<4>().0.iter().any(|px| px[3] == 255),
                "corner tile should contain both transparent exterior and opaque interior pixels"
            );
            // Underlying corner cells must not be overwritten with the pill's fill color.
            assert_eq!(
                buffer
                    .get(Point::new(placement.destination.x, placement.destination.y))
                    .unwrap()
                    .style
                    .bg,
                Some(bmux_tui::style::Color::Rgb(
                    parent_bg.r,
                    parent_bg.g,
                    parent_bg.b
                ))
            );
        }
    }

    #[test]
    fn corner_radii_mask_and_rasterizer_clip_corners_and_preserve_center() {
        let mut rgba = vec![255u8; 32 * 32 * 4];
        apply_corner_radii_mask(&mut rgba, 32, 32, [16.0, 16.0, 16.0, 16.0]);
        assert_eq!(
            rgba[3], 0,
            "top-left corner of circle mask should be transparent"
        );
        assert_eq!(
            rgba[(16 * 32 + 16) * 4 + 3],
            255,
            "center of circle mask should stay opaque"
        );

        let boxed = rasterize_rounded_box(
            32,
            32,
            [255, 255, 255, 255],
            Some(([34, 34, 34, 255], 2.0)),
            [8.0, 8.0, 8.0, 8.0],
        );
        assert_eq!(boxed[3], 0);
        let center = (16 * 32 + 16) * 4;
        assert_eq!(&boxed[center..center + 4], &[255, 255, 255, 255]);
    }
}
