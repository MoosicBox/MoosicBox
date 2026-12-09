//! Serialized document, action, control and resource state driven by bmux scheduling.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::Instant,
};

use bmux_tui::{
    component::{Constraints, LogicalSize},
    event::{Event, MouseEventKind},
    geometry::Size,
    image::ImageContribution,
    paint::PaintCx,
};
use bmux_tui_runtime::{Command, Program, RuntimeEvent, Update};
use hyperchad_renderer::{Color, View, canvas::CanvasUpdate};
use hyperchad_transformer::{Container, Element, ResponsiveTrigger};

use crate::{
    actions::{ActionEngine, ActionLimits, Effect, EventContext, EventKind, Source},
    controls::{ControlEvent, Controls},
    graphics::{GraphicsFit, GraphicsPlacement, GraphicsStore},
    layout::{self, LayoutOptions, LayoutTree, LeafMeasure, TerminalMetrics},
    renderer::{BmuxConfig, Error, HostRequest, HostResponse, Shared},
    state::{SourceSnapshot, ViewState},
};

// The permit crosses the blocking boundary and comes back with the prepared
// value. Aborting the awaiting command cannot release a still-running job;
// completed-but-uninstalled values remain charged to the same four slots.
async fn prepare_blocking<T, F>(
    permit: tokio::sync::OwnedSemaphorePermit,
    prepare: F,
) -> Result<(tokio::sync::OwnedSemaphorePermit, T), Error>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let runtime = tokio::runtime::Handle::try_current()
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    runtime
        .spawn_blocking(move || {
            let result = prepare();
            (permit, result)
        })
        .await
        .map_err(|error| std::io::Error::other(error.to_string()).into())
}

#[path = "revealed.rs"]
mod revealed;

#[cfg(test)]
thread_local! {
    static ACTION_GEOMETRY_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CONTROL_GEOMETRY_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    // (image-index node visits, lifecycle set checks), local to each test.
    static LIFECYCLE_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    // Layouts done to run immediate actions, local to each test.
    static IMMEDIATE_LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn count_action_geometry() {
    ACTION_GEOMETRY_WORK.with(|work| work.set(work.get() + 1));
}

// Debug-only phase stopwatch: no clock reads when diagnostics are disabled.
struct PhaseClock(Option<Instant>);

impl PhaseClock {
    fn start() -> Self {
        Self(log::log_enabled!(log::Level::Debug).then(Instant::now))
    }

    fn record(&mut self, phase: &'static str, generation: u64) {
        if let Some(started) = self.0.as_mut() {
            let now = Instant::now();
            // Segments are independent within a scope. schedule_resources is
            // inclusive of the separately reported resource subphase scope.
            let scope = if phase.starts_with("resource_") {
                "resource"
            } else {
                "apply"
            };
            log::debug!(
                "bmux apply_phase scope={scope} phase={phase} generation={generation} elapsed_us={}",
                now.duration_since(*started).as_micros()
            );
            *started = Instant::now();
        }
    }
}

struct ResourceTiming {
    permit_wait_us: u64,
    fetch_us: u64,
    blocking_wait_us: u64,
    decode_us: u64,
    ready: Instant,
}

/// Internal worker result; fields are private and installation is state-owned.
#[doc(hidden)]
pub struct ResourcePreparation {
    key: String,
    source: String,
    generation: u64,
    context: Option<u64>,
    encoded_bytes: usize,
    timing: Option<ResourceTiming>,
    result: Result<crate::graphics::PreparedImage, Error>,
    // Erase the guard type at the message boundary: consumers can only retain
    // or drop this lease, never release/forget permits independently of pixels.
    _permit: Box<dyn Send>,
}

/// Ordered renderer messages. Producers must use the bounded facade admission path.
// Keep the public producer contract stable; admission bounds message count and payload bytes.
#[allow(clippy::large_enum_variant)]
pub enum Message {
    View(View, Option<String>),
    /// Correlated router result; checked again on the sole state owner.
    NavigationComplete {
        id: u64,
        url: String,
        view: Option<View>,
    },
    Canvas(CanvasUpdate),
    Emit(String, Option<String>),
    Responsive(String, ResponsiveTrigger),
    /// The value a UI state starts with (see `Renderer::set_initial_ui_state`).
    UiState(String, String),
    ElementDefaults(hyperchad_renderer::ElementDefaults),
    Background(Option<Color>),
    Shutdown,
    /// Immediate user quit, independent of network work.
    Quit,
    /// Cancel a correlated active or queued HTTP request.
    AbortRequest(String),
    /// Retry an image after an authorization, fetch, or decode failure.
    RetryResource(String),
    InputFailed(String),
    /// One serialized asynchronous effect completed; generations reject stale responses.
    Completed {
        generation: u64,
        work: Completion,
        result: Result<HostResponse, Error>,
    },
    /// Internal immutable image preparation completion.
    #[doc(hidden)]
    ResourcePrepared(Box<ResourcePreparation>),
    /// Wake resource invalidation after an opaque authorization epoch changes.
    ResourceContextChanged,
    /// Advance debounced/delayed action state using the program's monotonic clock.
    Advance,
}

/// Correlation metadata; contains no resource bytes or file authorization grants.
#[derive(Debug, Clone)]
pub enum Completion {
    Resource {
        key: String,
        source: String,
    },
    File {
        key: String,
    },
    Request(crate::actions::RequestEffect),
    /// Read-only load effects use a separate bounded lane from user mutations.
    Read(crate::actions::RequestEffect),
    Other,
}

struct ReadInFlight {
    key: String,
    epoch: u64,
    request_id: Option<String>,
    cancel: tokio::sync::watch::Sender<bool>,
}

enum Work {
    Resource {
        key: String,
        source: String,
        generation: u64,
    },
    Host {
        request: Box<HostRequest>,
        completion: Completion,
        generation: u64,
    },
    Custom(String, Option<hyperchad_actions::logic::Value>),
    Navigate(String),
}

#[derive(Default)]
struct ImageSources {
    nodes: Vec<(String, String, bool)>,
    by_key: BTreeMap<String, usize>,
    keys: BTreeSet<String>,
    unique_sources: usize,
    /// The placeholder of each image naming one, by image key, as its
    /// resource key and source.
    placeholders: BTreeMap<String, (String, String)>,
    /// Every placeholder's resource key.
    placeholder_keys: BTreeSet<String>,
}

impl ImageSources {
    /// Whether `key` is the resource of a current image or placeholder.
    fn contains(&self, key: &str) -> bool {
        self.keys.contains(key) || self.placeholder_keys.contains(key)
    }
}

/// The resource key of the placeholder image `source`.
///
/// A placeholder loads once into its own graphics entry, shared by every
/// image naming it. The space keeps these keys apart from node keys, which
/// are element IDs, numbers or structural paths and never contain one.
fn placeholder_key(source: &str) -> String {
    format!("placeholder {source}")
}

/// The placeholder `element` names, unless it names none or a blank one.
fn image_placeholder(element: &Element) -> Option<&str> {
    match element {
        Element::Image {
            placeholder: Some(placeholder),
            ..
        } if !placeholder.trim().is_empty() => Some(placeholder),
        _ => None,
    }
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Diagnostic work and wall-clock timing for the most recent preparation attempt.
/// Failed candidates are not committed-frame evidence. Times are microseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct PerformanceSnapshot {
    /// Full layout attempts during this preparation, including failed attempts.
    pub full_layouts: usize,
    /// Layouts that laid out again only what changed; see [`layout::relayout`].
    pub incremental_layouts: usize,
    /// Whether this candidate uses retained viewport projection.
    pub projection_used: bool,
    /// Observed sequence for this attempt.
    pub sequence: u64,
    /// Successful preparation wall time, including admission, geometry, controls,
    /// reveal and resource scheduling; excludes paint, output and commit. Not CPU
    /// time or frame authority. Zero on failure (or sub-microsecond success).
    pub prepare_us: u64,
    /// Input-authority snapshot wall time, outside legacy `prepare_us`.
    pub authority_us: u64,
    /// Wall time inside `commit_prepared`, normally called only after successful
    /// output flush. Excludes prepare, paint and output; not CPU time. Zero until
    /// called for this attempt; a duration alone does not prove frame authority.
    pub commit_us: u64,
    /// Observed project us for this attempt.
    pub project_us: u64,
    /// Observed controls us for this attempt.
    pub controls_us: u64,
    /// Observed reveal us for this attempt.
    pub reveal_us: u64,
    /// Observed resource us for this attempt.
    pub resource_us: u64,
    /// Observed paint us for this attempt.
    pub paint_us: u64,
    /// Observed project visited for this attempt.
    pub project_visited: usize,
    /// Observed retained nodes for this attempt.
    pub retained_nodes: usize,
    /// Observed controls visited for this attempt.
    pub controls_visited: usize,
    /// Observed reveal visited for this attempt.
    pub reveal_visited: usize,
    /// Observed resource visited for this attempt.
    pub resource_visited: usize,
    /// Observed paint visited for this attempt.
    pub paint_visited: usize,
}

// Parent links come from the committed layout, never from a fresh DOM walk.
// A shared ancestor is recorded once even when many visible hits bubble to it.
#[derive(Default)]
struct CommittedInputs {
    select_revisions: BTreeMap<String, u64>,
    context: Option<u64>,
    nodes: BTreeMap<String, (Option<u64>, Option<String>)>,
    #[cfg(test)]
    visited: usize,
}

impl CommittedInputs {
    fn collect(
        tree: &LayoutTree,
        visible: &[layout::ResolvedNode],
        epochs: &BTreeMap<String, u64>,
        context: Option<u64>,
    ) -> Self {
        let mut snapshot = Self {
            context,
            ..Self::default()
        };
        for seed in visible {
            #[cfg(test)]
            {
                snapshot.visited += 1;
            }
            let mut node = Some(seed);
            while let Some(current) = node {
                if snapshot.nodes.contains_key(&current.key) {
                    break;
                }
                #[cfg(test)]
                {
                    snapshot.visited += 1;
                }
                snapshot.nodes.insert(
                    current.key.clone(),
                    (
                        epochs.get(&current.key).copied(),
                        current.parent_key.clone(),
                    ),
                );
                node = current.parent_key.as_deref().and_then(|key| tree.get(key));
            }
        }
        snapshot
    }

    fn continuous(&self, key: &str, epochs: &BTreeMap<String, u64>, context: Option<u64>) -> bool {
        if self.context != context {
            return false;
        }
        let mut key = Some(key);
        while let Some(current) = key {
            let Some((Some(epoch), parent)) = self.nodes.get(current) else {
                return false;
            };
            if epochs.get(current) != Some(epoch) {
                return false;
            }
            key = parent.as_deref();
        }
        true
    }
}

/// Owned evidence for one submitted scene. Dropping it publishes no input authority.
pub struct PreparedCandidate {
    owner: Arc<()>,
    serial: u64,
    tree: Arc<LayoutTree>,
    projection: Option<layout::ViewportProjection>,
    retained: Option<layout::RetainedLayout>,
    authority: PreparedAuthority,
    graphics_available: bool,
    presentation_started: Option<Instant>,
}

struct PreparedAuthority {
    generation: u64,
    source: SourceSnapshot,
    inputs: CommittedInputs,
    graphics_enabled: bool,
}

/// Sole owner of mutable renderer state. Presentation candidates are not input authority.
// Scheduler lane occupancy, lifecycle and terminal capability are independent flags.
#[allow(clippy::struct_excessive_bools)]
pub struct BmuxProgram {
    performance: PerformanceSnapshot,
    shared: Arc<Shared>,
    pub state: ViewState,
    pub controls: Controls,
    pub graphics: GraphicsStore,
    actions: ActionEngine,
    options: LayoutOptions,
    candidate_owner: Arc<()>,
    candidate_serial: u64,
    committed_serial: u64,
    committed_graphics_available: bool,
    committed_graphics_enabled: bool,
    prepared_authority: Option<PreparedAuthority>,
    prepared_graphics_available: bool,
    candidate_controls_dirty: bool,
    candidate: Option<Arc<LayoutTree>>,
    candidate_projection: Option<layout::ViewportProjection>,
    retained_layout: Option<layout::RetainedLayout>,
    committed_retained: Option<layout::RetainedLayout>,
    baseline_pending: bool,
    committed_projection: Option<layout::ViewportProjection>,
    committed_resource_context: Option<u64>,
    effective: Option<Container>,
    prepared_source: Option<SourceSnapshot>,
    image_sources_cache: Option<(SourceSnapshot, Arc<ImageSources>)>,
    artwork_motion: Option<(String, (i8, i8))>,
    scroll_reuse: bool,
    committed: Option<(u64, Arc<LayoutTree>)>,
    committed_inputs: CommittedInputs,
    pending: VecDeque<Work>,
    active: bool,
    resource_active: usize,
    decode_permits: Arc<tokio::sync::Semaphore>,
    quitting: bool,
    stopping: bool,
    active_local_mutation: Option<(String, u64)>,
    read_active: usize,
    read_aborts: Vec<ReadInFlight>,
    active_abort: Option<(Option<String>, tokio::sync::watch::Sender<bool>)>,
    resources: BTreeMap<String, String>,
    resource_epochs: BTreeMap<String, u64>,
    // Successful admissions are distinct from failures: only successes may reload
    // after eviction, once per reveal (never continuously under cache pressure).
    resource_loaded: BTreeSet<String>,
    resource_visible: BTreeSet<String>,
    // Only resident decoded entries are indexed; the graphics store owns the budget.
    resource_sources: BTreeMap<String, String>,
    resource_serial: u64,
    resource_context: Option<u64>,
    resource_scan_counts: Option<(usize, usize)>,
    resource_observer: Option<bmux_tui_runtime::SubscriptionKey>,
    node_epochs: BTreeMap<String, u64>,
    key_chord: Vec<hyperchad_actions::Key>,
    pointer: Option<(f32, f32)>,
    http_headers: Option<BTreeMap<String, String>>,
    responsive: BTreeMap<String, ResponsiveTrigger>,
    element_defaults: hyperchad_renderer::ElementDefaults,
    background: Option<Color>,
    styles_changed: bool,
    revealed_routes: revealed::RevealedRoutes,
    /// Elements actions scrolled into view, scrolled into view again once
    /// they're laid out: they may be new, or have moved.
    scroll_reveals: BTreeSet<String>,
    /// Whether scrolling those elements into view after the last commit
    /// moved anything, so the page is presented again.
    scroll_revealed: bool,
    loaded_routes: BTreeMap<String, hyperchad_transformer_models::Route>,
    resource_paint_only: bool,
    fixed_image_geometry: bool,
    geometry_dirty: bool,
    /// A native control changed only how it looks, such as its hover state, so
    /// the committed layout can be painted again as it is.
    paint_dirty: bool,
    presentation_started: Option<Instant>,
    clock: Instant,
    location: String,
    navigation_serial: u64,
    navigation_pending: Option<(u64, String, Option<u64>)>,
    /// Start order of the navigation that produced the shown page, if stamped.
    navigation_shown: Option<hyperchad_renderer::NavigationSequence>,
    history_back: crate::history::DocumentHistory,
    history_forward: crate::history::DocumentHistory,
    restoring_history: bool,
    history_document_valid: bool,
    restored_immediate: BTreeSet<String>,
    completed_loads: BTreeSet<String>,
    resumed_loads: BTreeSet<(String, u64)>,
    hover: Option<String>,
    pressed: Option<String>,
    namespace: String,
    graphics_available: bool,
    kitty_graphics_available: bool,
    cell_pixels: (f64, f64),
    /// The terminal's actual cell size in pixels, which canvases are drawn at.
    device_cell_pixels: (u16, u16),
    /// The last layout, of `effective`, which the next can lay out again only
    /// what changed from.
    layout_base: Option<Arc<layout::LayoutTree>>,
    /// What `layout_base` was laid out with besides the document. `None` once
    /// something else that measurements depend on changed.
    layout_base_inputs: Option<LayoutInputs>,
    /// The pixel sizes, by key, of the images and canvases `layout_base`
    /// sized by their pixels.
    layout_base_pixels: Vec<(String, Option<(u32, u32)>)>,
}

/// What a layout depends on besides the document and the state of its
/// controls and images.
#[derive(Clone, PartialEq)]
struct LayoutInputs {
    options: layout::LayoutOptions,
    graphics: (bool, bool, bool),
    device_cell_pixels: (u16, u16),
}

impl BmuxProgram {
    /// Construct a directly driven program without terminal ownership.
    #[must_use]
    pub fn new(
        config: BmuxConfig,
        request_action: flume::Sender<(String, Option<hyperchad_actions::logic::Value>)>,
        on_resize: flume::Sender<(f32, f32)>,
    ) -> Self {
        let renderer = crate::renderer::BmuxRenderer::new(config, request_action, on_resize);
        Self::from_shared(Arc::clone(&renderer.shared))
    }

    pub(crate) fn from_shared(shared: Arc<Shared>) -> Self {
        let options = LayoutOptions {
            viewport: Size::new(shared.config.width, shared.config.height),
            metrics: TerminalMetrics::default(),
            max_nodes: shared.config.max_nodes,
            max_depth: shared.config.max_depth,
            ..Default::default()
        };
        let graphics = GraphicsStore::new(shared.config.graphics);
        Self {
            // Before `shared` moves in
            actions: ActionEngine::new(0, action_limits(&shared.config)),
            shared,
            state: ViewState::new(),
            controls: Controls::new(),
            performance: PerformanceSnapshot::default(),
            graphics,
            options,
            candidate_owner: Arc::new(()),
            candidate_serial: 0,
            committed_serial: 0,
            committed_graphics_available: false,
            committed_graphics_enabled: false,
            prepared_authority: None,
            prepared_graphics_available: false,
            candidate_controls_dirty: false,
            candidate: None,
            candidate_projection: None,
            retained_layout: None,
            committed_retained: None,
            baseline_pending: false,
            committed_projection: None,
            committed_resource_context: None,
            effective: None,
            prepared_source: None,
            image_sources_cache: None,
            artwork_motion: None,
            scroll_reuse: false,
            committed: None,
            committed_inputs: CommittedInputs::default(),
            pending: VecDeque::new(),
            active: false,
            resource_active: 0,
            decode_permits: Arc::new(tokio::sync::Semaphore::new(4)),
            quitting: false,
            stopping: false,
            active_local_mutation: None,
            read_active: 0,
            read_aborts: Vec::new(),
            active_abort: None,
            resources: BTreeMap::new(),
            resource_epochs: BTreeMap::new(),
            resource_loaded: BTreeSet::new(),
            resource_visible: BTreeSet::new(),
            resource_sources: BTreeMap::new(),
            resource_serial: 0,
            resource_context: None,
            resource_scan_counts: None,
            resource_observer: None,
            node_epochs: BTreeMap::new(),
            key_chord: Vec::new(),
            pointer: None,
            http_headers: None,
            responsive: BTreeMap::new(),
            element_defaults: hyperchad_renderer::ElementDefaults::new(),
            background: None,
            styles_changed: false,
            revealed_routes: revealed::RevealedRoutes::default(),
            scroll_reveals: BTreeSet::new(),
            scroll_revealed: false,
            loaded_routes: BTreeMap::new(),
            resource_paint_only: false,
            fixed_image_geometry: false,
            geometry_dirty: true,
            paint_dirty: false,
            presentation_started: None,
            clock: Instant::now(),
            location: String::new(),
            navigation_serial: 0,
            navigation_pending: None,
            navigation_shown: None,
            history_back: crate::history::DocumentHistory::default(),
            history_forward: crate::history::DocumentHistory::default(),
            restoring_history: false,
            history_document_valid: true,
            restored_immediate: BTreeSet::new(),
            completed_loads: BTreeSet::new(),
            resumed_loads: BTreeSet::new(),
            hover: None,
            pressed: None,
            graphics_available: cfg!(feature = "images"),
            kitty_graphics_available: false,
            cell_pixels: (8.0, 16.0),
            device_cell_pixels: (8, 16),
            layout_base: None,
            layout_base_inputs: None,
            layout_base_pixels: Vec::new(),
            namespace: format!(
                "hyperchad-{}",
                NEXT_SURFACE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ),
        }
    }

    /// Return diagnostics for the most recent prepare/paint attempt.
    #[must_use]
    pub const fn performance_snapshot(&self) -> PerformanceSnapshot {
        self.performance
    }

    #[must_use]
    pub fn config(&self) -> &BmuxConfig {
        &self.shared.config
    }

    /// Host/presenter-negotiated graphics availability, independent of decoded resources.
    pub const fn set_graphics_available(&mut self, available: bool) {
        self.graphics_available = available;
    }

    /// Host/presenter-negotiated Kitty graphics availability (enables `z < 0`
    /// anti-aliased rounded box surfaces behind terminal text).
    pub const fn set_kitty_graphics_available(&mut self, available: bool) {
        self.kitty_graphics_available = available;
    }

    /// Host/presenter-measured terminal cell pixel size `(width, height)`.
    ///
    /// Normalized to 8 logical pixels per column so corner radii and tile sizes
    /// stay in logical CSS pixel space while preserving the terminal's true
    /// physical cell aspect ratio (`height / width`) on both 1x and `HiDPI` displays.
    pub fn set_cell_pixels(&mut self, cell_pixels: (u16, u16)) {
        if cell_pixels.0 > 0 && cell_pixels.1 > 0 {
            self.device_cell_pixels = cell_pixels;
            let aspect = f64::from(cell_pixels.1) / f64::from(cell_pixels.0);
            let logical_h = (8.0 * aspect).clamp(8.0, 32.0);
            self.cell_pixels = (8.0, logical_h);
        }
    }

    /// The pixel size of a canvas `columns` by `rows` cells, and the scale
    /// from the units it's drawn in (8 by 16 per cell) to its pixels. Canvases
    /// have the terminal's own cell pixels, so painting one into its cells
    /// needs no resampling.
    fn canvas_surface(&self, columns: u64, rows: u64) -> Result<(u32, u32, (f32, f32)), Error> {
        let (width, height) = self.device_cell_pixels;
        Ok((
            u32::try_from(columns.saturating_mul(u64::from(width)))?,
            u32::try_from(rows.saturating_mul(u64::from(height)))?,
            (f32::from(width) / 8.0, f32::from(height) / 16.0),
        ))
    }

    fn prepared_source_is_current(&self) -> bool {
        self.prepared_source
            .as_ref()
            .is_some_and(|source| self.state.matches_source(source))
    }

    /// Set host-provided cell geometry without assuming ownership of its terminal.
    pub const fn resize(&mut self, size: Size) {
        self.geometry_dirty = true;
        self.scroll_reuse = false;
        self.options.viewport = size;
    }

    /// Prepare authoritative geometry and admit newly revealed route requests.
    /// No output or committed input changes occur.
    ///
    /// # Errors
    /// * Returns layout limit, invalid geometry or canvas resource errors.
    pub fn prepare(&mut self) -> Result<(), Error> {
        self.candidate_serial = self
            .candidate_serial
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("presentation serial exhausted"))?;
        self.candidate_controls_dirty = false;
        self.prepared_authority = None;
        self.prepare_inner()?;
        let authority_started = Instant::now();
        if let Some(tree) = &self.candidate {
            let projection = self.candidate_projection.clone().or_else(|| {
                self.retained_layout
                    .as_ref()
                    .and_then(|retained| retained.project(&self.options.scroll_offsets))
            });
            let mut inputs = projection.as_ref().map_or_else(
                || {
                    CommittedInputs::collect(
                        tree,
                        &tree
                            .nodes
                            .iter()
                            .filter(|node| {
                                node.visible
                                    && node.bounds.intersection(node.clip).width > 0
                                    && node.bounds.intersection(node.clip).height > 0
                            })
                            .cloned()
                            .collect::<Vec<_>>(),
                        &self.node_epochs,
                        self.resource_context,
                    )
                },
                |projection| {
                    CommittedInputs::collect(
                        tree,
                        projection.visible_nodes(),
                        &self.node_epochs,
                        self.resource_context,
                    )
                },
            );
            inputs.select_revisions = self.controls.select_revisions(inputs.nodes.keys());
            self.prepared_authority = Some(PreparedAuthority {
                generation: self.state.generation(),
                source: self.state.source_snapshot(),
                inputs,
                graphics_enabled: self.shared.config.graphics_enabled,
            });
            self.prepared_graphics_available = self.graphics_available;
        }
        self.performance.authority_us = elapsed_us(authority_started);
        log::debug!(
            "bmux authority sequence={} authority_us={}",
            self.performance.sequence,
            self.performance.authority_us
        );
        Ok(())
    }

    /// What a layout now would depend on besides the document.
    fn layout_inputs(&self) -> LayoutInputs {
        LayoutInputs {
            options: self.options.clone(),
            graphics: (
                self.graphics_available,
                self.kitty_graphics_available,
                self.shared.config.graphics_enabled,
            ),
            device_cell_pixels: self.device_cell_pixels,
        }
    }

    /// Whether something changed that the terminal should show.
    const fn needs_presentation(&self) -> bool {
        self.geometry_dirty || self.paint_dirty
    }

    #[expect(
        clippy::too_many_lines,
        reason = "prepare admission and full baseline publication share transactional state"
    )]
    fn prepare_inner(&mut self) -> Result<(), Error> {
        let paint_only = std::mem::take(&mut self.paint_dirty);
        self.performance = PerformanceSnapshot {
            sequence: self.performance.sequence.wrapping_add(1),
            ..PerformanceSnapshot::default()
        };
        let started = Instant::now();
        self.revalidate_resource_context()?;
        let scroll_reuse = self.log_scroll_admission();
        let mut projection_work = layout::ProjectionWork::default();
        if scroll_reuse
            && !self.baseline_pending
            && self.fixed_image_geometry
            && self.prepared_source_is_current()
            && self.options.open_details == self.controls.details_open()
            && let Some((generation, tree)) = &self.committed
            && *generation == self.state.generation()
            && tree.viewport == self.options.viewport
            && self.effective.is_some()
            && let Some(retained) = &self.committed_retained
            && let Some(projection) = {
                let (candidate, work) = self.committed_projection.as_ref().map_or_else(
                    || retained.project_counted(&self.options.scroll_offsets),
                    |projection| projection.reproject_counted(&self.options.scroll_offsets),
                );
                projection_work = work;
                candidate
            }
        {
            self.performance.projection_used = true;
            self.performance.project_us = elapsed_us(started);
            self.performance.project_visited = projection_work.spatial_entries
                + projection_work.scrollports
                + projection_work.geometry_nodes;
            self.performance.retained_nodes = projection.visible_nodes().len();
            let controls_started = Instant::now();
            #[cfg(test)]
            CONTROL_GEOMETRY_WORK.with(|work| {
                let (calls, visited) = work.get();
                work.set((calls + 1, visited + projection.visible_nodes().len()));
            });
            self.controls.prepare_projection(&projection);
            self.performance.controls_us += elapsed_us(controls_started);
            self.performance.controls_visited += projection.visible_nodes().len();
            self.candidate = Some(Arc::clone(tree));
            self.candidate_projection = Some(projection);
            self.retained_layout = self.committed_retained.clone();
            self.geometry_dirty = false;
            self.schedule_revealed();
            self.schedule_resources()?;
            let prepare_elapsed_us = started.elapsed().as_micros();
            log::debug!("bmux prepare scroll-reuse elapsed_us={prepare_elapsed_us} full_layouts=0");
            self.performance.prepare_us = elapsed_us(started);
            return Ok(());
        }
        self.performance.project_visited += projection_work.spatial_entries
            + projection_work.scrollports
            + projection_work.geometry_nodes;
        // A bounded image completion cannot alter explicitly sized image boxes.
        // Reuse only committed geometry of this exact document; input/view/context
        // changes reset this permission before any presentation is prepared.
        if std::mem::take(&mut self.resource_paint_only)
            && !self.baseline_pending
            && self.fixed_image_geometry
            && self.prepared_source_is_current()
            && !self.geometry_dirty
            && let Some((generation, tree)) = &self.committed
            && *generation == self.state.generation()
            && tree.viewport == self.options.viewport
        {
            self.candidate = Some(Arc::clone(tree));
            self.candidate_projection = self.committed_projection.clone();
            self.performance.retained_nodes = self
                .candidate_projection
                .as_ref()
                .map_or(tree.nodes.len(), |projection| {
                    projection.visible_nodes().len()
                });
            self.performance.projection_used = self.candidate_projection.is_some();
            self.retained_layout = self.committed_retained.clone();
            self.schedule_revealed();
            self.schedule_resources()?;
            log::debug!(
                "bmux prepare resource-only elapsed_us={}",
                started.elapsed().as_micros()
            );
            self.performance.prepare_us = elapsed_us(started);
            return Ok(());
        }
        // Only a native control's look changed: paint the committed layout again
        if paint_only
            && !self.baseline_pending
            && self.prepared_source_is_current()
            && !self.geometry_dirty
            && self.options.open_details == self.controls.details_open()
            && let Some((generation, tree)) = &self.committed
            && *generation == self.state.generation()
            && tree.viewport == self.options.viewport
        {
            self.candidate = Some(Arc::clone(tree));
            self.candidate_projection = self.committed_projection.clone();
            self.performance.retained_nodes = self
                .candidate_projection
                .as_ref()
                .map_or(tree.nodes.len(), |projection| {
                    projection.visible_nodes().len()
                });
            self.performance.projection_used = self.candidate_projection.is_some();
            self.retained_layout = self.committed_retained.clone();
            self.schedule_revealed();
            self.schedule_resources()?;
            log::debug!(
                "bmux prepare paint-only elapsed_us={}",
                started.elapsed().as_micros()
            );
            self.performance.prepare_us = elapsed_us(started);
            return Ok(());
        }
        self.baseline_pending = true;
        self.artwork_motion = None;
        self.options.open_details = self.controls.details_open();
        let mut effective = self.state.root().clone();
        resolve_overrides(
            &mut effective,
            &self.responsive,
            self.actions.ui_state(),
            self.options.viewport,
        );
        self.element_defaults.apply(&mut effective);
        self.actions.apply_styles(&mut effective);
        let inputs = self.layout_inputs();
        let changes = match (&self.layout_base_inputs, self.effective.as_mut()) {
            (Some(base), Some(old)) if *base == inputs => {
                Some(layout::changes(old, &mut effective))
            }
            _ => None,
        };
        let root = &effective;
        let controls = self.controls.measurer(root);
        // Only images and canvases are measured by their pixels
        let mut keys = BTreeMap::new();
        let mut fixed_image_geometry = true;
        let mut sized_by_pixels = Vec::new();
        visit(root, &mut Vec::new(), &mut |node, path| {
            if !matches!(node.element, Element::Image { .. } | Element::Canvas) {
                return;
            }
            let key = layout::node_key(node, path);
            let fixed = matches!(node.width, Some(hyperchad_transformer::Number::Integer(_)))
                && matches!(node.height, Some(hyperchad_transformer::Number::Integer(_)));
            if !fixed {
                sized_by_pixels.push(key.clone());
            }
            if matches!(node.element, Element::Image { .. }) {
                fixed_image_geometry &= fixed;
            }
            keys.insert(std::ptr::from_ref(node) as usize, key);
        });
        // What images sized by their pixels measure; layouts with different
        // ones can't be reused
        let pixel_sizes: Vec<_> = sized_by_pixels
            .into_iter()
            .map(|key| {
                let size = self
                    .graphics
                    .rgba(&key)
                    .map(|(width, height, _)| (width, height));
                (key, size)
            })
            .collect();
        let measure = |node: &Container, constraints: Constraints| {
            self.measure_image(keys.get(&(std::ptr::from_ref(node) as usize)))
                .unwrap_or_else(|| controls.measure(node, constraints))
        };
        let layout_started = Instant::now();
        // Lay out only what changed when the images sized by their pixels
        // measure the same too
        let incremental = match (&changes, &self.layout_base, &self.effective) {
            (Some(changes), Some(base), Some(old)) if pixel_sizes == self.layout_base_pixels => {
                layout::relayout(base, old, root, changes, &self.options, &measure)?
            }
            _ => None,
        };
        let full = incremental.is_none();
        if full {
            log::debug!(
                "bmux layout in full: base={} same_inputs={} same_pixels={}",
                self.layout_base.is_some(),
                changes.is_some(),
                pixel_sizes == self.layout_base_pixels,
            );
        }
        let result = incremental.map_or_else(|| layout::layout(root, &self.options, &measure), Ok);
        if full {
            self.performance.full_layouts += 1;
        } else {
            self.performance.incremental_layouts += 1;
        }
        let tree = result?;
        let layout_us = layout_started.elapsed().as_micros();
        drop(controls);
        let mut canvases = Vec::new();
        for node in &tree.nodes {
            if matches!(
                at_path(self.state.root(), &node.path).map(|node| &node.element),
                Some(Element::Canvas)
            ) {
                let (width, height, scale) =
                    self.canvas_surface(node.content_bounds.width, node.content_bounds.height)?;
                if width > 0 && height > 0 {
                    canvases.push((node.key.clone(), width, height, scale));
                }
            }
        }
        let sizes: Vec<_> = canvases
            .iter()
            .map(|(key, width, height, _)| (key.clone(), *width, *height))
            .collect();
        if let Err(error) = self.graphics.sync_canvases(&sizes) {
            self.discard_prepared();
            return Err(error.into());
        }
        for (key, _, _, scale) in &canvases {
            self.graphics.set_canvas_scale(key, *scale);
        }
        self.performance.project_us = elapsed_us(layout_started);
        self.performance.project_visited += tree.nodes.len();
        self.performance.retained_nodes = tree.nodes.len();
        let controls_started = Instant::now();
        #[cfg(test)]
        CONTROL_GEOMETRY_WORK.with(|work| {
            let (calls, visited) = work.get();
            work.set((calls + 1, visited + tree.nodes.len()));
        });
        self.controls.prepare(&tree);
        self.performance.controls_us += elapsed_us(controls_started);
        self.performance.controls_visited += tree.nodes.len();
        self.fixed_image_geometry = fixed_image_geometry;
        self.prepared_source = Some(self.state.source_snapshot());
        self.geometry_dirty = false;
        self.revealed_routes.refresh_candidates(&effective);
        self.effective = Some(effective);
        let tree = Arc::new(tree);
        self.layout_base = Some(Arc::clone(&tree));
        self.layout_base_inputs = Some(inputs);
        self.layout_base_pixels = pixel_sizes;
        let artwork_keys: Vec<_> = self
            .image_sources()
            .nodes
            .iter()
            .map(|(key, _, _)| key.clone())
            .collect();
        self.retained_layout = Some(layout::RetainedLayout::with_artwork(
            Arc::clone(&tree),
            &artwork_keys,
        ));
        self.candidate_projection = None;
        self.candidate = Some(tree);
        let resources_started = Instant::now();
        self.schedule_revealed();
        self.schedule_resources()?;
        log::debug!(
            "bmux prepare elapsed_us={} layout_us={layout_us} resources_us={} incremental={}",
            started.elapsed().as_micros(),
            resources_started.elapsed().as_micros(),
            !full,
        );
        self.performance.prepare_us = elapsed_us(started);
        Ok(())
    }

    /// Paint only a previously prepared layout into a local, host-clipped context.
    pub fn paint(&mut self, cx: &mut PaintCx<'_, '_>) {
        let started = Instant::now();
        self.paint_inner(cx);
        self.performance.paint_us += elapsed_us(started);
    }

    fn paint_inner(&mut self, cx: &mut PaintCx<'_, '_>) {
        if self.candidate_controls_dirty {
            #[cfg(test)]
            CONTROL_GEOMETRY_WORK.with(|work| {
                let nodes = self.candidate_projection.as_ref().map_or_else(
                    || self.candidate.as_ref().map_or(0, |tree| tree.nodes.len()),
                    |projection| projection.visible_nodes().len(),
                );
                let (calls, visited) = work.get();
                work.set((calls + 1, visited + nodes));
            });
            if let Some(projection) = &self.candidate_projection {
                self.controls.prepare_projection(projection);
            } else if let Some(tree) = &self.candidate {
                self.controls.prepare(tree);
            }
            self.candidate_controls_dirty = false;
        }
        self.presentation_started = Some(Instant::now());
        let base_style = self
            .background
            .map_or_else(bmux_tui::style::Style::new, |color| {
                bmux_tui::style::Style::new()
                    .bg(bmux_tui::style::Color::Rgb(color.r, color.g, color.b))
            });
        // A fill alone is insufficient: subsequent glyph/control writes otherwise
        // replace cells with a default (terminal-transparent) background.
        cx.with_style(base_style, |cx| self.paint_document(cx));
    }

    #[allow(clippy::too_many_lines)]
    fn paint_document(&mut self, cx: &mut PaintCx<'_, '_>) {
        let Some(tree) = &self.candidate else {
            return;
        };
        let nodes = self.candidate_projection.as_ref().map_or(
            tree.nodes.as_slice(),
            layout::ViewportProjection::visible_nodes,
        );
        self.performance.paint_visited += nodes.len();
        if let Some(color) = self.background {
            cx.fill(
                bmux_tui::paint::LocalRect::new(0, 0, tree.viewport.width, tree.viewport.height),
                " ",
                bmux_tui::style::Style::new()
                    .bg(bmux_tui::style::Color::Rgb(color.r, color.g, color.b)),
            );
        }
        // Index only on-screen opaque backgrounds once per frame. Images must
        // respect later layers, but need not scan every off-screen document node.
        let occluders: Vec<_> = nodes
            .iter()
            .filter(|node| node.visible && node.style.style.bg.is_some())
            .filter_map(|node| {
                let bounds = node.bounds.intersection(node.clip);
                (bounds.width > 0 && bounds.height > 0).then_some((
                    node.paint_order,
                    node.path.as_slice(),
                    bounds,
                ))
            })
            .collect();
        let default_bg = self
            .background
            .map_or([0, 0, 0, 255], |color| [color.r, color.g, color.b, 255]);
        let root_ref = self.effective.as_ref().unwrap_or_else(|| self.state.root());
        let occupied: Vec<(usize, layout::CellRect)> =
            if self.shared.config.graphics_enabled && self.kitty_graphics_available {
                collect_occupied_content_rects(nodes, root_ref)
            } else {
                Vec::new()
            };
        let mut deferred_corner_tiles: Vec<bmux_tui::image::ImagePlacement> = Vec::new();
        for node in nodes {
            if !node.visible {
                continue;
            }
            let source = at_path(root_ref, &node.path);
            let is_media = source
                .is_some_and(|s| matches!(s.element, Element::Image { .. } | Element::Canvas));
            let kitty_covered_tiles = if self.shared.config.graphics_enabled
                && self.kitty_graphics_available
                && !is_media
                && node.decoration.has_own_background
                && node.style.background_fill == crate::layout::BackgroundFill::Opaque
                && node.decoration.radius.any()
            {
                collect_rounded_corner_tiles(
                    &mut self.graphics,
                    &self.namespace,
                    default_bg,
                    self.cell_pixels,
                    node,
                    &occluders,
                    &occupied,
                    &mut deferred_corner_tiles,
                )
            } else {
                Vec::new()
            };
            // Paint each node completely before advancing to the next layer.
            // A later overlay must cover earlier controls and image fallbacks,
            // not just the text/background pass.
            crate::presentation::paint_node_text_with_options(
                node,
                &self.controls,
                cx,
                &kitty_covered_tiles,
            );
            cx.with_style(node.style.style, |cx| {
                self.controls.paint(&node.key, cx);
            });
            let Some(source) = source else {
                continue;
            };
            let alt = match &source.element {
                Element::Image { alt, .. } => alt.as_deref().unwrap_or("[image]"),
                Element::Canvas => "[canvas]",
                _ => continue,
            };
            let placement_key = format!("{}:{}", self.namespace, node.key);
            let resource = self.shown_resource(&node.key, &source.element);
            match self.graphics.placement_with_radii(
                &resource,
                &placement_key,
                node.content_bounds.terminal(),
                node.clip.terminal(),
                GraphicsFit::Contain,
                self.cell_pixels,
                self.shared.config.graphics_enabled && self.graphics_available,
                alt,
                node.decoration.radius.as_array(),
            ) {
                Ok(GraphicsPlacement::Image(mut image)) => {
                    // Terminal Rect clips negative coordinates. Keep the original
                    // allocation for fitting; only destination/clip may be cropped.
                    let Some(allocation) = image_allocation(node.content_bounds) else {
                        continue;
                    };
                    image.allocation = Some(allocation);
                    // Native terminal images are composited separately from cells.
                    // Paint order alone cannot put a cell background above them.
                    let regions = image_visible_regions(&occluders, node);
                    for (fragment, region) in regions.into_iter().enumerate() {
                        let mut part = image.clone();
                        let visible = region.terminal();
                        // Content identity must survive movement and changing clips.
                        // Extra occlusion fragments need distinct placement identities,
                        // not identities derived from transient screen coordinates.
                        if fragment != 0 {
                            part.key = bmux_tui::image::ImageKey::new(format!(
                                "{placement_key}:fragment:{fragment}"
                            ));
                        }
                        part.destination = visible;
                        part.clip = visible;
                        cx.push_image(ImageContribution::Present(part));
                    }
                }
                Ok(GraphicsPlacement::Fallback { rect, text }) => {
                    cx.with_child(
                        0,
                        0,
                        bmux_tui::paint::LocalRect::new(
                            i32::from(rect.x),
                            i64::from(rect.y),
                            rect.width,
                            rect.height,
                        ),
                        |cx| {
                            cx.write_line(
                                bmux_tui::paint::LocalRect::new(
                                    i32::from(rect.x),
                                    i64::from(rect.y),
                                    rect.width,
                                    1,
                                ),
                                &bmux_tui::text::Line::from(text),
                            );
                        },
                    );
                }
                Ok(GraphicsPlacement::Hidden) => {}
                Err(error) => log::warn!("graphics placement rejected for {}: {error}", node.key),
            }
        }
        // Push synthetic rounded-corner tiles after real media placements so
        // icons, album art, and canvases always get priority in pane budgets.
        for placement in deferred_corner_tiles {
            cx.push_image(ImageContribution::Present(placement));
        }
    }

    /// The graphics resource the media node `key` paints: its own pixels,
    /// else, while those load or after they fail, its placeholder's.
    fn shown_resource<'a>(&self, key: &'a str, element: &Element) -> std::borrow::Cow<'a, str> {
        if self.graphics.rgba(key).is_none()
            && let Some(placeholder) = image_placeholder(element).map(placeholder_key)
            && self.graphics.rgba(&placeholder).is_some()
        {
            return std::borrow::Cow::Owned(placeholder);
        }
        std::borrow::Cow::Borrowed(key)
    }

    /// Detach the exact prepared scene before submitting its output.
    pub fn take_prepared_candidate(&mut self) -> Option<PreparedCandidate> {
        let authority = self.prepared_authority.take()?;
        let tree = self.candidate.take()?;
        Some(PreparedCandidate {
            owner: Arc::clone(&self.candidate_owner),
            serial: self.candidate_serial,
            tree,
            projection: self.candidate_projection.take(),
            retained: self.retained_layout.clone(),
            authority,
            graphics_available: self.prepared_graphics_available,
            presentation_started: self.presentation_started.take(),
        })
    }

    /// Publish only the submitted scene whose output has successfully flushed.
    /// Foreign and older-than-committed tokens grant no authority.
    pub fn commit_candidate(&mut self, token: PreparedCandidate) {
        if !Arc::ptr_eq(&token.owner, &self.candidate_owner)
            || token.serial <= self.committed_serial
        {
            return;
        }
        let started = Instant::now();
        if let Some(started) = token.presentation_started {
            log::debug!(
                "bmux presentation paint-through-flush elapsed_us={}",
                started.elapsed().as_micros()
            );
        }
        if self.pressed.as_deref().is_some_and(|key| {
            !self
                .committed_inputs
                .continuous(key, &self.node_epochs, self.resource_context)
        }) {
            self.pressed = None;
        }
        if self.hover.as_deref().is_some_and(|key| {
            !self
                .committed_inputs
                .continuous(key, &self.node_epochs, self.resource_context)
        }) {
            self.hover = None;
        }
        if self.committed.is_some() {
            self.controls.retain_input_owners(|key| {
                Self::input_admitted(
                    &self.committed_inputs,
                    self.committed.as_ref(),
                    &self.node_epochs,
                    self.resource_context,
                    key,
                )
            });
        }
        let current = self.state.matches_source(&token.authority.source)
            && self.resource_context == token.authority.inputs.context;
        let mut inputs = token.authority.inputs;
        // Only seed missing epochs if the original source/context still exists.
        // Never relabel a replaced key with the generation of a delayed ack.
        if current {
            for (key, (epoch, _)) in &mut inputs.nodes {
                if epoch.is_none() && !self.node_epochs.contains_key(key) {
                    self.node_epochs
                        .insert(key.clone(), token.authority.generation);
                    *epoch = Some(token.authority.generation);
                }
            }
        }
        self.committed_inputs = inputs;
        self.committed = Some((token.authority.generation, token.tree));
        self.committed_projection = token.projection;
        self.committed_resource_context = self.committed_inputs.context;
        self.committed_retained = token.retained;
        self.committed_serial = token.serial;
        // Capability belongs to this presentation, never to mutable live state.
        self.committed_graphics_available = token.graphics_available;
        self.committed_graphics_enabled = token.authority.graphics_enabled;
        if self.candidate.is_none() && token.serial == self.candidate_serial && current {
            self.baseline_pending = false;
        }
        let exact_controls =
            token.serial == self.candidate_serial && !self.candidate_controls_dirty && current;
        if !exact_controls {
            self.restore_committed_controls();
        }
        self.candidate_controls_dirty = self.candidate.is_some();
        self.reveal_scrolled();
        self.performance.commit_us = elapsed_us(started);
    }

    /// Scrolls the elements actions scrolled into view into view again, now
    /// that the committed layout has them where they are.
    fn reveal_scrolled(&mut self) {
        if self.scroll_reveals.is_empty() {
            return;
        }
        let before = self.options.scroll_offsets.clone();
        for key in std::mem::take(&mut self.scroll_reveals) {
            self.reveal(&key, RevealAlign::Start);
        }
        if self.options.scroll_offsets != before {
            self.geometry_dirty = true;
            self.scroll_revealed = true;
        }
    }

    /// Publish geometry only after the enclosing host output flush succeeds.
    /// Synchronous compatibility wrapper; asynchronous output must retain a token.
    pub fn commit_prepared(&mut self) {
        if let Some(token) = self.take_prepared_candidate() {
            self.commit_candidate(token);
        }
    }

    /// Discard failed preparation and restore committed control event geometry.
    pub fn discard_prepared(&mut self) {
        self.prepared_authority = None;
        self.presentation_started = None;
        if let Some(candidate) = &self.candidate
            && let Some((_, committed)) = &self.committed
            && !Arc::ptr_eq(candidate, committed)
        {
            // A failed baseline replacement may have rebuilt Tab eligibility;
            // restore that baseline before applying its committed projection.
            #[cfg(test)]
            CONTROL_GEOMETRY_WORK.with(|work| {
                let (calls, visited) = work.get();
                work.set((calls + 1, visited + committed.nodes.len()));
            });
            self.controls.prepare(committed);
        }
        self.candidate = None;
        self.candidate_projection = None;
        self.retained_layout = self.committed_retained.clone();
        self.restore_committed_controls();
    }

    // Deferred/offscreen native focus uses the committed tree's indexed chain.
    // Birth epochs no newer than that presentation prove continuity without
    // eagerly snapshotting every offscreen control on each viewport commit.
    fn input_admitted(
        inputs: &CommittedInputs,
        tree: Option<&(u64, Arc<LayoutTree>)>,
        epochs: &BTreeMap<String, u64>,
        context: Option<u64>,
        key: &str,
    ) -> bool {
        if inputs.nodes.contains_key(key) {
            return inputs.continuous(key, epochs, context);
        }
        if inputs.context != context {
            return false;
        }
        let Some((generation, tree)) = tree else {
            return false;
        };
        let mut node = tree.get(key);
        if node.is_none() {
            return false;
        }
        while let Some(current) = node {
            if epochs
                .get(&current.key)
                .is_none_or(|epoch| epoch > generation)
            {
                return false;
            }
            node = match current.parent_key.as_deref() {
                Some(parent) => {
                    let Some(parent) = tree.get(parent) else {
                        return false;
                    };
                    Some(parent)
                }
                None => None,
            };
        }
        true
    }

    fn input_continuous(&self, key: &str) -> bool {
        Self::input_admitted(
            &self.committed_inputs,
            self.committed.as_ref(),
            &self.node_epochs,
            self.resource_context,
            key,
        ) && self.committed_node(key).is_some_and(|node| {
            at_path(self.state.root(), &node.path)
                .is_some_and(|source| layout::node_key(source, &node.path) == key)
        })
    }

    /// Runs the user's input on `key`, answering whether its actions ran. A
    /// broken handler on what the user touched is logged rather than ending
    /// the program.
    fn dispatch_input(&mut self, key: &str, kind: EventKind, value: Option<String>) -> bool {
        if !self.input_continuous(key) {
            return true;
        }
        match self.dispatch(key, kind, value) {
            Ok(()) => true,
            Err(error) => {
                log::error!("bmux: action on {key} failed: {error}");
                false
            }
        }
    }

    fn restore_committed_controls(&mut self) {
        #[cfg(test)]
        CONTROL_GEOMETRY_WORK.with(|work| {
            let nodes = self.committed_projection.as_ref().map_or_else(
                || {
                    self.committed
                        .as_ref()
                        .map_or(0, |(_, tree)| tree.nodes.len())
                },
                |projection| projection.visible_nodes().len(),
            );
            if self.committed.is_some() {
                let (calls, visited) = work.get();
                work.set((calls + 1, visited + nodes));
            }
        });
        if let Some(projection) = &self.committed_projection {
            self.controls.prepare_projection(projection);
        } else if let Some((_, tree)) = &self.committed {
            self.controls.prepare(tree);
        }
    }

    fn committed_node(&self, key: &str) -> Option<std::borrow::Cow<'_, layout::ResolvedNode>> {
        if let Some(projection) = &self.committed_projection {
            projection.geometry_node(key).map(std::borrow::Cow::Owned)
        } else {
            self.committed
                .as_ref()?
                .1
                .get(key)
                .map(std::borrow::Cow::Borrowed)
        }
    }

    fn current_node(&self, key: &str) -> Option<std::borrow::Cow<'_, layout::ResolvedNode>> {
        if self.candidate.is_some() {
            if let Some(projection) = &self.candidate_projection {
                projection.geometry_node(key).map(std::borrow::Cow::Owned)
            } else {
                self.candidate
                    .as_ref()?
                    .get(key)
                    .map(std::borrow::Cow::Borrowed)
            }
        } else {
            self.committed_node(key)
        }
    }

    fn committed_hit(&self, x: i64, y: i64) -> Option<&layout::ResolvedNode> {
        if let Some(projection) = &self.committed_projection {
            projection.hit_test(x, y)
        } else {
            self.committed.as_ref()?.1.hit_test(x, y)
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn enqueue(&mut self, work: Work) -> Result<(), Error> {
        if self.pending.len() >= self.shared.config.runtime.max_queued_commands.max(1) {
            return Err(std::io::Error::other("bmux pending effect limit exceeded").into());
        }
        self.pending.push_back(work);
        Ok(())
    }

    // Resource identity is independent of document generations: context changes and
    // explicit retries can occur without any document mutation.
    fn schedule_resource(&mut self, key: String, source: String) -> Result<(), Error> {
        let serial = self
            .resource_serial
            .checked_add(1)
            .ok_or_else(|| std::io::Error::other("resource serial exhausted"))?;
        self.pending.retain(|work| {
            !matches!(work,
            Work::Resource { key: queued, .. } if queued == &key)
        });
        self.enqueue(Work::Resource {
            key: key.clone(),
            source: source.clone(),
            generation: serial,
        })?;
        self.resource_serial = serial;
        self.resource_loaded.remove(&key);
        self.resource_sources.remove(&key);
        self.graphics.remove(&key);
        self.resources.insert(key.clone(), source);
        self.resource_epochs.insert(key, serial);
        Ok(())
    }

    fn image_sources(&mut self) -> Arc<ImageSources> {
        if let Some((snapshot, images)) = &self.image_sources_cache
            && self.state.matches_source(snapshot)
        {
            return Arc::clone(images);
        }
        let snapshot = self.state.source_snapshot();
        let mut images = Vec::new();
        let mut placeholders = BTreeMap::new();
        visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
            if let Element::Image {
                source: Some(source),
                loading,
                ..
            } = &node.element
            {
                let key = layout::node_key(node, path);
                if let Some(placeholder) = image_placeholder(&node.element) {
                    placeholders.insert(
                        key.clone(),
                        (placeholder_key(placeholder), placeholder.to_owned()),
                    );
                }
                images.push((
                    key,
                    source.clone(),
                    *loading == Some(hyperchad_transformer_models::ImageLoading::Lazy),
                ));
            }
        });
        let images = Arc::new(ImageSources {
            by_key: images
                .iter()
                .enumerate()
                .map(|(index, (key, _, _))| (key.clone(), index))
                .collect(),
            keys: images.iter().map(|(key, _, _)| key.clone()).collect(),
            unique_sources: images
                .iter()
                .map(|(_, source, _)| source)
                .collect::<BTreeSet<_>>()
                .len(),
            nodes: images,
            placeholder_keys: placeholders.values().map(|(key, _)| key.clone()).collect(),
            placeholders,
        });
        self.image_sources_cache = Some((snapshot, Arc::clone(&images)));
        images
    }

    fn schedule_resources(&mut self) -> Result<(), Error> {
        #[cfg(test)]
        count_resource_scan(1, 0);
        let started = Instant::now();
        let result = self.schedule_resources_inner();
        self.performance.resource_us += elapsed_us(started);
        result
    }

    // A committed projection remains resource geometry after its candidate is
    // consumed by commit. Never apply it to a changed source/viewport/context or
    // to an uncommitted full baseline replacement.
    fn resource_projection(&self) -> Option<&layout::ViewportProjection> {
        if self.candidate.is_some() {
            return self.candidate_projection.as_ref();
        }
        if self.baseline_pending
            || !self.prepared_source_is_current()
            || self.committed_resource_context != self.resource_context
            || self.options.open_details != self.controls.details_open()
            || !self.committed.as_ref().is_some_and(|(generation, tree)| {
                *generation == self.state.generation() && tree.viewport == self.options.viewport
            })
        {
            return None;
        }
        self.committed_projection.as_ref()
    }

    #[expect(
        clippy::too_many_lines,
        reason = "debug phase boundaries remain beside the unchanged admission transaction"
    )]
    fn schedule_resources_inner(&mut self) -> Result<(), Error> {
        let mut phase = PhaseClock::start();
        let images = self.image_sources();
        phase.record("resource_image_snapshot", self.state.generation());
        let counts = (images.nodes.len(), images.unique_sources);
        if self.resource_scan_counts != Some(counts) {
            log::debug!(
                "bmux resource scan images={} unique_sources={}",
                counts.0,
                counts.1
            );
            self.resource_scan_counts = Some(counts);
        }
        let projection = self.resource_projection().cloned();
        if projection.is_none() {
            self.resources.retain(|key, _| images.contains(key));
            self.resource_epochs.retain(|key, _| images.contains(key));
            self.resource_loaded.retain(|key| images.contains(key));
        }
        // Resident aliases are checked against graphics at lookup time. One final
        // sweep also catches entries evicted by alias insertion below.
        let visible: BTreeSet<_> = if let Some(projection) = &projection {
            self.performance.resource_visited += projection.visible_nodes().len();
            projection
                .visible_nodes()
                .iter()
                .filter(|node| {
                    images.keys.contains(&node.key)
                        && node.visible
                        && node.bounds.intersection(node.clip).width > 0
                        && node.bounds.intersection(node.clip).height > 0
                })
                .map(|node| node.key.clone())
                .collect()
        } else {
            self.performance.resource_visited += images.nodes.len();
            images
                .nodes
                .iter()
                .filter(|(key, _, _)| {
                    self.current_node(key).is_some_and(|node| {
                        node.visible
                            && node.bounds.intersection(node.clip).width > 0
                            && node.bounds.intersection(node.clip).height > 0
                    })
                })
                .map(|(key, _, _)| key.clone())
                .collect()
        };
        phase.record("resource_visibility", self.state.generation());
        let mut wanted: Vec<String> = visible.iter().cloned().collect();
        if let Some((scrollport, direction)) = &self.artwork_motion {
            let speculative_projection = projection.or_else(|| {
                self.retained_layout
                    .as_ref()
                    .and_then(|retained| retained.project(&self.options.scroll_offsets))
            });
            if let Some(candidates) = speculative_projection.as_ref().and_then(|projection| {
                projection.artwork_candidates(
                    Some(scrollport),
                    *direction,
                    256,
                    visible.len().saturating_add(32),
                )
            }) {
                wanted.extend(
                    candidates
                        .candidates
                        .into_iter()
                        .filter(|candidate| !candidate.visible && !visible.contains(&candidate.key))
                        .map(|candidate| candidate.key)
                        .take(32),
                );
            }
        }
        // An image without pixels yet (or whose load failed) shows its
        // placeholder, which loads just ahead of the first image needing it.
        // Placeholders of visible images count as visible.
        let mut loads = Vec::with_capacity(wanted.len());
        let mut placeholders = BTreeSet::new();
        let mut visible_loads = visible.clone();
        for key in &wanted {
            if let Some((placeholder, source)) = images.placeholders.get(key)
                && self.graphics.rgba(key).is_none()
            {
                if placeholders.insert(placeholder) {
                    loads.push((placeholder.clone(), source.clone()));
                }
                if visible.contains(key) {
                    visible_loads.insert(placeholder.clone());
                }
            }
            if let Some(&index) = images.by_key.get(key) {
                let (key, source, _) = &images.nodes[index];
                loads.push((key.clone(), source.clone()));
            }
        }
        let interested: BTreeSet<_> = loads.iter().map(|(key, _)| key.clone()).collect();
        self.prune_resource_queue(&interested);
        phase.record("resource_queue_prune", self.state.generation());
        for (key, source) in loads {
            let admitted = self.resources.get(&key) == Some(&source);
            // Explicit host registration is already-authorized resident artwork.
            // Bind it on first visible admission rather than scheduling a fetch
            // that removes the registered pixels before the initial paint.
            if !admitted
                && !self.resources.contains_key(&key)
                && !self.resource_sources.contains_key(&key)
                && self.graphics.rgba(&key).is_some()
            {
                self.resource_loaded.insert(key.clone());
                self.resource_sources.insert(key.clone(), source.clone());
                self.resources.insert(key, source);
                continue;
            }
            let evicted = admitted
                && self.resource_loaded.contains(&key)
                && self.graphics.rgba(&key).is_none();
            // Retry eviction only on a genuine visibility transition. Retrying
            // resident eager aliases every completion can cycle the entire LRU.
            let evicted_reveal = evicted && !self.resource_visible.contains(&key);
            if !admitted || evicted_reveal {
                let cached = self
                    .resource_sources
                    .iter()
                    .chain(self.resources.iter())
                    .find_map(|(other, cached)| {
                        (cached == &source && self.graphics.rgba(other).is_some())
                            .then(|| other.clone())
                    });
                if let Some(cached) = cached {
                    self.resource_sources.remove(&key);
                    self.graphics.clone_resource(&cached, &key)?;
                    self.resource_loaded.insert(key.clone());
                    self.resource_sources.insert(key.clone(), source.clone());
                    self.resources.insert(key, source);
                } else if (!admitted || evicted_reveal)
                    && !self.resources.iter().any(|(other, scheduled)| {
                        scheduled == &source && !self.resource_loaded.contains(other)
                    })
                {
                    self.schedule_resource(key, source)?;
                }
            }
        }
        phase.record("resource_alias_admission", self.state.generation());
        // Only reorder decorative work: stable sorting preserves semantic FIFO
        // and order within both visible and speculative resource classes.
        self.pending
            .make_contiguous()
            .sort_by_key(|work| match work {
                Work::Resource { key, .. } if visible_loads.contains(key) => 1,
                Work::Resource { .. } => 2,
                _ => 0,
            });
        self.resource_visible = visible_loads;
        self.resource_sources.retain(|key, _| {
            #[cfg(test)]
            count_resource_scan(0, 1);
            self.graphics.rgba(key).is_some()
        });
        phase.record("resource_resident_prune", self.state.generation());
        Ok(())
    }

    // Queued lazy loads must not sit ahead of newly revealed artwork. Active
    // requests keep their identities and the same four-request concurrency cap.
    fn prune_resource_queue(&mut self, visible: &BTreeSet<String>) {
        let obsolete: BTreeSet<_> = self
            .pending
            .iter()
            .filter_map(|work| {
                if let Work::Resource { key, .. } = work {
                    (!visible.contains(key)).then(|| key.clone())
                } else {
                    None
                }
            })
            .collect();
        for key in obsolete {
            self.resources.remove(&key);
            self.resource_epochs.remove(&key);
        }
        self.pending.retain(|work| match work {
            Work::Resource {
                key,
                source,
                generation,
            } => {
                self.resources.get(key) == Some(source)
                    && self.resource_epochs.get(key) == Some(generation)
            }
            _ => true,
        });
    }

    fn revalidate_resource_context(&mut self) -> Result<(), Error> {
        let context = self
            .shared
            .config
            .resource_context
            .as_ref()
            .map(|context| context());
        // History may have been populated independently of artwork. Purge before
        // any pending-navigation or document-validity checks, on every observation.
        self.history_back.set_context(context);
        self.history_forward.set_context(context);
        if context != self.resource_context {
            self.artwork_motion = None;
            self.resource_paint_only = false;
            self.geometry_dirty = true;
            log::debug!(
                "bmux resource context changed cached_nodes={} queued_resources={}",
                self.resources.len(),
                self.pending
                    .iter()
                    .filter(|work| matches!(work, Work::Resource { .. }))
                    .count()
            );
            self.history_document_valid = false;
            self.history_back.set_context(context);
            self.history_forward.set_context(context);
            self.navigation_pending = None;
            let retained_mutation = self
                .active_local_mutation
                .as_ref()
                .filter(|(key, epoch)| self.node_epochs.get(key) == Some(epoch))
                .cloned();
            self.node_epochs.clear();
            self.revealed_routes.clear();
            if let Some((key, epoch)) = retained_mutation {
                self.node_epochs.insert(key, epoch);
            }
            self.pending
                .retain(|work| matches!(work, Work::Resource { .. }));
            if self.active_local_mutation.is_none()
                && let Some((_, cancel)) = &self.active_abort
            {
                let _ = cancel.send(true);
            }
            self.restored_immediate.clear();
            self.resource_scan_counts = None;
            // Purge successes and failures together; neither may cross authorization
            // contexts even when the source string is unchanged. In-flight work keeps
            // running, but its unique serial can no longer install a completion.
            for key in self.resources.keys().chain(self.resource_sources.keys()) {
                self.graphics.remove(key);
            }
            self.resources.clear();
            self.resource_epochs.clear();
            self.resource_loaded.clear();
            self.resource_visible.clear();
            self.resource_sources.clear();
            self.pending
                .retain(|work| !matches!(work, Work::Resource { .. }));
            self.resource_context = context;
            return self.schedule_resources();
        }
        Ok(())
    }

    #[cfg(test)]
    fn next_work(&mut self) -> Option<Work> {
        // Ordered semantic effects must not wait behind decorative asset loads.
        // Preserve FIFO within both classes and never preempt in-flight work.
        let next = self
            .pending
            .iter()
            .position(|work| !matches!(work, Work::Resource { .. }))
            .unwrap_or(0);
        self.pending.remove(next)
    }

    fn observe_resources(&mut self, update: &mut Update<Message>) {
        let resource_key = bmux_tui_runtime::SubscriptionKey::new("hyperchad-resource-context");
        if self.stopping || self.shared.config.resource_context.is_none() {
            if let Some(registered) = self.resource_observer.take() {
                update.cancelled_subscriptions.push(registered);
            } else {
                update.cancelled_subscriptions.push(resource_key);
            }
        } else if self.resource_observer.is_none()
            && let Some(context) = self.shared.config.resource_context.clone()
        {
            let observed = self.resource_context.unwrap_or_else(|| context());
            update.subscriptions.push(bmux_tui_runtime::Subscription::new(
                resource_key.clone(),
                move |sender| observe_resource_context(
                    context,
                    observed,
                    || tokio::time::sleep(std::time::Duration::from_millis(250)),
                    move || {
                        let sender = sender.clone();
                        async move { sender.send(Message::ResourceContextChanged).await.is_ok() }
                    },
                ),
            ));
            // Runtime replaces, rather than deduplicates, repeated keys. Register
            // once so unrelated redraws cannot keep restarting the poll interval.
            self.resource_observer = Some(resource_key);
        }
    }

    fn abort_reads(&self, id: &str) {
        for read in &self.read_aborts {
            if read.request_id.as_deref() == Some(id) {
                let _ = read.cancel.send(true);
            }
        }
    }

    /// Whether the request sends a control's latest value from an `input` or
    /// `change` route, so that a newer value makes it obsolete.
    fn sends_latest_value(&self, request: &crate::actions::RequestEffect) -> bool {
        !request.navigation
            && self
                .state
                .find_node(&request.source.key)
                .and_then(|node| node.route.as_ref())
                .and_then(hyperchad_transformer_models::Route::trigger_event)
                .is_some_and(|event| matches!(event, "input" | "change"))
    }

    /// Withdraw the earlier requests a control's newer value supersedes, like
    /// a search typed over before its results came back.
    ///
    /// Queued requests from the control are dropped and in-flight reads are
    /// aborted, so a slow response for an old value cannot land over the newer
    /// one. An ordered mutation already in flight is left to finish: the newer
    /// request is queued behind it, so its response still lands last.
    fn supersede_value_requests(&mut self, key: &str) -> Result<(), Error> {
        for read in &self.read_aborts {
            if read.key == key {
                let _ = read.cancel.send(true);
            }
        }
        let mut superseded = Vec::new();
        self.pending.retain(|work| {
            if let Work::Host {
                completion: Completion::Request(request) | Completion::Read(request),
                ..
            } = work
                && request.source.key == key
            {
                superseded.push(request.clone());
                return false;
            }
            true
        });
        for request in superseded {
            self.http_event(&request, crate::actions::HttpPhase::Abort, None)?;
            self.http_event(&request, crate::actions::HttpPhase::After, None)?;
        }
        Ok(())
    }

    fn cancel_stale_reads(&mut self) {
        // Discard read-only requests whose source was replaced or invalidated.
        // Their cooperative abort frees bounded read capacity without cancelling
        // an ordered mutation or accepting stale response content.
        self.read_aborts.retain(|read| {
            if self.stopping || self.node_epochs.get(&read.key) != Some(&read.epoch) {
                let _ = read.cancel.send(true);
                false
            } else {
                read.cancel.receiver_count() > 0
            }
        });
    }

    #[allow(clippy::too_many_lines)]
    fn drive(&mut self, mut update: Update<Message>) -> Update<Message> {
        self.cancel_stale_reads();
        if self.quitting {
            update.lifecycle = bmux_tui_runtime::Lifecycle::Exit;
            return update;
        }
        self.observe_resources(&mut update);
        let timer_key = bmux_tui_runtime::SubscriptionKey::new("hyperchad-actions");
        if let Some(deadline) = self.actions.next_deadline() {
            let delay = std::time::Duration::from_millis(deadline.saturating_sub(self.now_ms()));
            update
                .subscriptions
                .push(bmux_tui_runtime::Subscription::new(
                    timer_key,
                    move |sender| async move {
                        tokio::time::sleep(delay).await;
                        let _ = sender.send(Message::Advance).await;
                    },
                ));
        } else {
            update.cancelled_subscriptions.push(timer_key);
        }
        if self.stopping
            && !self.active
            && self.read_active == 0
            && self.resource_active == 0
            && self.pending.is_empty()
        {
            update.lifecycle = bmux_tui_runtime::Lifecycle::Exit;
        }
        // Navigation hands intent to the application's independent router. Do not
        // serialize it behind in-flight HTTP requests or decorative asset loads.
        // Its completion must not release the ordered host-effect lane.
        let mut navigations = Vec::new();
        while let Some(index) = self
            .pending
            .iter()
            .position(|work| matches!(work, Work::Navigate(_)))
        {
            let Some(Work::Navigate(url)) = self.pending.remove(index) else {
                unreachable!()
            };
            let Some(id) = self.navigation_serial.checked_add(1) else {
                log::error!("navigation serial exhausted");
                continue;
            };
            self.navigation_serial = id;
            self.navigation_pending = Some((id, url.clone(), self.resource_context));
            navigations.push(crate::renderer::NavigationRequest { id, url });
        }
        if !navigations.is_empty() {
            let navigation = self.shared.navigation_tx.clone();
            update.commands.push(Command::concurrent(async move {
                for url in navigations {
                    if navigation.send_async(url).await.is_err() {
                        log::warn!("application navigation bridge closed");
                        break;
                    }
                }
                Some(Message::Advance)
            }));
        }
        while self.navigation_pending.is_none()
            && self.resource_active < 4
            && let Some(index) = self
                .pending
                .iter()
                .position(|work| matches!(work, Work::Resource { .. }))
            && let Some(work) = self.pending.remove(index)
        {
            update.commands.push(self.start_work(work));
        }
        if let Some(index) = self.pending.iter().position(|work| {
            matches!(
                work,
                Work::Host {
                    completion: Completion::Read(_),
                    ..
                }
            )
        }) && self.read_active < 4
            && let Some(work) = self.pending.remove(index)
        {
            update.commands.push(self.start_work(work));
        }
        if self.active {
            return update;
        }
        let Some(index) = self.pending.iter().position(|work| {
            !matches!(
                work,
                Work::Resource { .. }
                    | Work::Host {
                        completion: Completion::Read(_),
                        ..
                    }
            )
        }) else {
            return update;
        };
        let Some(work) = self.pending.remove(index) else {
            unreachable!()
        };
        update.commands.push(self.start_work(work));
        update
    }

    fn track_work(
        &mut self,
        work: &Work,
        completion: &Completion,
        generation: u64,
        resource: bool,
        abort_tx: tokio::sync::watch::Sender<bool>,
    ) {
        let read = matches!(
            work,
            Work::Host {
                completion: Completion::Read(_),
                ..
            }
        );
        if resource {
            self.resource_active += 1;
        } else if read {
            self.read_active += 1;
        } else {
            self.active = true;
        }
        let request_id = match completion {
            Completion::Request(request) => request.request_id.clone(),
            _ => None,
        };
        if let Completion::Read(request) = completion {
            self.read_aborts.push(ReadInFlight {
                key: request.source.key.clone(),
                epoch: generation,
                request_id: request.request_id.clone(),
                cancel: abort_tx,
            });
        } else if !resource {
            // Saving the connection advances its own resource epoch. Do not cancel
            // that local mutation halfway through persistence/activation.
            self.active_local_mutation = match work {
                Work::Host {
                    completion: Completion::Request(request),
                    generation,
                    ..
                } if request.method != "GET"
                    && request.url.starts_with('/')
                    && !request.url.starts_with("//") =>
                {
                    Some((request.source.key.clone(), *generation))
                }
                _ => None,
            };
            self.active_abort = Some((request_id, abort_tx));
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "effect correlation, deadline and resource permit lifetime form one command transaction"
    )]
    fn start_work(&mut self, work: Work) -> Command<Message> {
        let resource = matches!(&work, Work::Resource { .. });
        let host = self.shared.config.host.clone();
        let custom = self.shared.request_action.clone();
        let max_bytes = self.shared.config.graphics.max_encoded_bytes;
        let limits = self.shared.config.graphics;
        let decode_permits = Arc::clone(&self.decode_permits);
        let context = self.resource_context;
        let display_size = match &work {
            Work::Resource { key, .. } => self.resource_display_size(key),
            _ => None,
        };
        let current_generation = self.state.generation();
        let timeout = self.shared.config.effect_timeout;
        let (timeout_generation, timeout_completion) = work_correlation(&work, current_generation);
        let class = work_class(&work);
        log::debug!(
            "bmux work start class={class} generation={timeout_generation} pending={}",
            self.pending.len()
        );
        let (abort_tx, mut abort_rx) = tokio::sync::watch::channel(false);
        self.track_work(
            &work,
            &timeout_completion,
            timeout_generation,
            resource,
            abort_tx,
        );
        Command::concurrent(async move {
            let operation = async move {
                let (generation, completion, result) = match work {
                    Work::Resource {
                        key,
                        source,
                        generation,
                    } => {
                        // Acquire before fetching: encoded bytes waiting for a
                        // blocking slot and prepared results share this bound.
                        let permit_started =
                            log::log_enabled!(log::Level::Debug).then(Instant::now);
                        let permit = match decode_permits.acquire_owned().await {
                            Ok(permit) => permit,
                            Err(error) => {
                                return Message::Completed {
                                    generation,
                                    work: Completion::Resource { key, source },
                                    result: Err(std::io::Error::other(error.to_string()).into()),
                                };
                            }
                        };
                        let permit_wait_us = permit_started.map(elapsed_us);
                        let fetch_started = permit_started.map(|_| Instant::now());
                        let result = match host.request {
                            Some(host) => {
                                host(HostRequest::Resource {
                                    source: source.clone(),
                                    max_bytes,
                                })
                                .await
                            }
                            None => Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "resource loading requires a host callback",
                            )
                            .into()),
                        };
                        let fetch_us = fetch_started.map(elapsed_us);
                        if let Ok(HostResponse::Bytes(bytes)) = result {
                            let encoded_bytes = bytes.len();
                            if encoded_bytes > max_bytes {
                                return Message::Completed {
                                    generation,
                                    work: Completion::Resource { key, source },
                                    result: Err(std::io::Error::other(
                                        "resource exceeds encoded byte limit",
                                    )
                                    .into()),
                                };
                            }
                            let prepare_key = key.clone();
                            let submitted = permit_started.map(|_| Instant::now());
                            let prepared = prepare_blocking(permit, move || {
                                let blocking_wait_us = submitted.map(elapsed_us);
                                let started = submitted.map(|_| {
                                    log::debug!("bmux resource decode start encoded_bytes={encoded_bytes}");
                                    Instant::now()
                                });
                                let result = GraphicsStore::prepare_for_display(
                                    limits, &prepare_key,
                                    &crate::graphics::GraphicsSource::Memory,
                                    &crate::graphics::SourcePolicy { allow_memory: true, ..Default::default() },
                                    &bytes, display_size,
                                ).map_err(|error| -> Error { Box::new(error) });
                                if let Some(started) = started {
                                    log::debug!("bmux resource decode end elapsed_us={} encoded_bytes={encoded_bytes} success={}", elapsed_us(started), result.is_ok());
                                }
                                let timing = started.map(|started| ResourceTiming {
                                    permit_wait_us: permit_wait_us.unwrap_or(0),
                                    fetch_us: fetch_us.unwrap_or(0),
                                    blocking_wait_us: blocking_wait_us.unwrap_or(0),
                                    decode_us: elapsed_us(started),
                                    ready: Instant::now(),
                                });
                                (result, timing)
                            }).await;
                            return match prepared {
                                Ok((permit, (result, timing))) => {
                                    Message::ResourcePrepared(Box::new(ResourcePreparation {
                                        key,
                                        source,
                                        generation,
                                        context,
                                        encoded_bytes,
                                        timing,
                                        result,
                                        _permit: Box::new(permit),
                                    }))
                                }
                                Err(error) => Message::Completed {
                                    generation,
                                    work: Completion::Resource { key, source },
                                    result: Err(error),
                                },
                            };
                        }
                        drop(permit);
                        (generation, Completion::Resource { key, source }, result)
                    }
                    Work::Host {
                        request,
                        completion,
                        generation,
                    } => {
                        let result = match host.request {
                            Some(host) => host(*request).await,
                            None => Err(std::io::Error::new(
                                std::io::ErrorKind::PermissionDenied,
                                "host operation not authorized",
                            )
                            .into()),
                        };
                        (generation, completion, result)
                    }
                    Work::Custom(action, value) => (
                        current_generation,
                        Completion::Other,
                        custom
                            .send_async((action, value))
                            .await
                            .map(|()| HostResponse::Complete)
                            .map_err(|_| -> Error {
                                std::io::Error::other("application action bridge closed").into()
                            }),
                    ),
                    Work::Navigate(_) => {
                        unreachable!("navigation uses the independent router lane")
                    }
                };
                Message::Completed {
                    generation,
                    work: completion,
                    result,
                }
            };
            let failure = tokio::select! {
                result = tokio::time::timeout(timeout, operation) => match result { Ok(message) => return Some(message), Err(_) => std::io::Error::new(std::io::ErrorKind::TimedOut, "bmux effect deadline exceeded") },
                _ = abort_rx.changed(), if !resource => std::io::Error::new(std::io::ErrorKind::Interrupted, "bmux request aborted"),
            };
            Some(Message::Completed {
                generation: timeout_generation,
                work: timeout_completion,
                result: Err(failure.into()),
            })
        })
    }

    /// Apply a bounded document transaction.
    ///
    /// # Errors
    /// * Rejects invalid selectors, identities, resource budgets or closed effect admission.
    pub fn apply_view(&mut self, view: View, target: Option<&str>) -> Result<(), Error> {
        self.resource_paint_only = false;
        self.apply_response(
            view,
            target,
            hyperchad_transformer_models::SwapStrategy::This,
        )
    }

    /// Apply a complete authorized response using its exact swap strategy.
    ///
    /// # Errors
    /// * Rejects invalid targets, duplicate identities, resource limits or effect admission.
    // Matches Renderer ownership: callers transfer a complete response transaction.
    #[allow(clippy::needless_pass_by_value)]
    pub fn apply_response(
        &mut self,
        view: View,
        target: Option<&str>,
        strategy: hyperchad_transformer_models::SwapStrategy,
    ) -> Result<(), Error> {
        self.apply_targets(&view, vec![target.map(str::to_owned)], &strategy)
    }

    fn image_source_index(&self) -> (BTreeMap<String, String>, BTreeSet<String>) {
        let mut sources = BTreeMap::new();
        let mut live_keys = BTreeSet::new();
        visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
            #[cfg(test)]
            LIFECYCLE_WORK.with(|work| work.set((work.get().0 + 1, work.get().1)));
            let key = layout::node_key(node, path);
            live_keys.insert(key.clone());
            if let Element::Image {
                source: Some(source),
                ..
            } = &node.element
            {
                sources.insert(key, source.clone());
            }
        });
        (sources, live_keys)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "debug phase boundaries remain beside the unchanged reconciliation transaction"
    )]
    fn apply_targets(
        &mut self,
        view: &View,
        targets: Vec<Option<String>>,
        strategy: &hyperchad_transformer_models::SwapStrategy,
    ) -> Result<(), Error> {
        #[cfg(test)]
        HISTORY_APPLY_WORK.with(|work| work.set(work.get() + 1));
        let mut phase = PhaseClock::start();
        validate_view(view, &self.shared.config)?;
        phase.record("validate_view", self.state.generation());
        let mut next = self.state.clone();
        phase.record("state_clone", self.state.generation());
        let mut report = None;
        for target in targets {
            let current = next.apply_response(view.clone(), target.as_deref(), strategy.clone())?;
            if let Some(report) = &mut report {
                let report: &mut crate::state::ApplyReport = report;
                report.removed.extend(current.removed);
                report.lifecycle_removed.extend(current.lifecycle_removed);
                report.inserted.extend(current.inserted);
                report.retained.extend(current.retained);
                report.controls = current.controls;
                report.generation = current.generation;
            } else {
                report = Some(current);
            }
        }
        phase.record("apply_response", self.state.generation());
        let Some(mut report) = report else {
            return Ok(());
        };
        crate::admission::validate_tree(next.root(), &self.shared.config)?;
        phase.record("validate_tree", report.generation);
        // Content identical to what's shown changes nothing when none of it has
        // a lifecycle to restart: a playing track's progress text arrives
        // several times for each second it shows. A press in progress must
        // still be cancelled by replacing what it's on.
        if next.root() == self.state.root()
            && self.pressed.is_none()
            && view.response.navigation.is_none()
            && view.response.cookies.is_empty()
            && self
                .state
                .all_nodes(&report.lifecycle_removed, has_no_lifecycle)
        {
            return Ok(());
        }
        // Canonical keyed no-op transactions preserve their state generation.
        // A renderer replacement still starts new source lifetimes; give those
        // sources a fresh epoch so prior request completions cannot target them.
        if report.generation == self.state.generation() && !report.lifecycle_removed.is_empty() {
            report.generation = next.mark_changed()?;
        }
        self.state = next;
        self.geometry_dirty = true;
        let (image_sources, live_keys) = self.image_source_index();
        phase.record("image_source_index", report.generation);
        for key in &report.lifecycle_removed {
            self.restored_immediate.remove(key);
            self.revealed_routes.remove(key);
            self.completed_loads.remove(key);
            self.loaded_routes.remove(key);
            // Document lifetimes reset event/request ownership, not immutable image
            // bytes. Authorization context changes are purged independently below.
            let unchanged_image = self.graphics.rgba(key).is_some()
                && self
                    .resources
                    .get(key)
                    .is_some_and(|source| image_sources.get(key) == Some(source));
            if !unchanged_image {
                // A reused identity now belonging to another element is not a
                // detached image cache entry (it may become a mutable canvas).
                if !image_sources.contains_key(key) && {
                    #[cfg(test)]
                    LIFECYCLE_WORK.with(|work| work.set((work.get().0, work.get().1 + 1)));
                    live_keys.contains(key)
                } {
                    self.resource_sources.remove(key);
                }
                // Decoded sources may outlive their DOM placement, but remain in
                // the same bounded graphics LRU and authorization context.
                if !self.resource_sources.contains_key(key) {
                    self.graphics.remove(key);
                }
                self.resources.remove(key);
                self.resource_epochs.remove(key);
                self.resource_loaded.remove(key);
                self.resource_visible.remove(key);
            }
        }
        phase.record("lifecycle_cleanup", report.generation);
        self.controls.reconcile_report(self.state.root(), &report);
        phase.record("controls_reconcile", report.generation);
        self.actions.reconcile_removed(
            self.state.root(),
            report.generation,
            &report.lifecycle_removed,
        )?;
        phase.record("actions_reconcile", report.generation);
        for key in &report.lifecycle_removed {
            self.node_epochs.remove(key);
        }
        visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
            self.revealed_routes.register_chain(node, path);
            self.node_epochs
                .entry(layout::node_key(node, path))
                .or_insert(report.generation);
        });
        phase.record("epoch_chain_registration", report.generation);
        // Changed document content needs admission even in the same context.
        self.revalidate_resource_context()?;
        phase.record("context_revalidate", report.generation);
        self.schedule_resources()?;
        phase.record("schedule_resources", report.generation);
        if !report.response.cookies.is_empty() {
            self.enqueue(Work::Host {
                request: Box::new(HostRequest::Cookies(report.response.cookies.clone())),
                completion: Completion::Other,
                generation: self.state.generation(),
            })?;
        }
        if let Some(navigation) = report.response.navigation {
            match navigation {
                hyperchad_renderer::ResponseNavigation::Internal(url) => {
                    hyperchad_renderer::ResponseNavigation::internal(url.clone())?;
                    self.enqueue(Work::Navigate(url))?;
                }
                hyperchad_renderer::ResponseNavigation::External(url) => {
                    hyperchad_renderer::ResponseNavigation::external(url.clone())?;
                    self.enqueue(Work::Host {
                        request: Box::new(HostRequest::ExternalLink { url }),
                        completion: Completion::Other,
                        generation: self.state.generation(),
                    })?;
                }
            }
        }
        phase.record("response_effects", report.generation);
        if !self.restoring_history {
            self.broadcast(&EventKind::Immediate, None)?;
        }
        phase.record("immediate_actions", report.generation);
        Ok(())
    }

    fn broadcast(&mut self, kind: &EventKind, value: Option<&str>) -> Result<(), Error> {
        let immediate = matches!(kind, EventKind::Immediate);
        let mut keys = Vec::new();
        {
            // Immediate actions and loads run once per node, so after every
            // update only new nodes have any left to run
            let ran = if immediate {
                self.actions.ran_immediate()
            } else {
                BTreeSet::new()
            };
            visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
                if !accepts_event(node, kind) {
                    return;
                }
                let key = layout::node_key(node, path);
                if immediate {
                    let actions_left = node.actions.iter().enumerate().any(|(index, action)| {
                        matches!(action.trigger, hyperchad_actions::ActionTrigger::Immediate)
                            && !ran.contains(&(key.as_str(), index))
                    });
                    let load_left = crate::actions::has_load_route(node)
                        && node
                            .route
                            .as_ref()
                            .is_some_and(|route| self.loaded_routes.get(&key) != Some(route));
                    if self.restored_immediate.contains(&key) || !(actions_left || load_left) {
                        return;
                    }
                }
                keys.push(key);
            });
        }
        // Lifecycle actions run before presentation, but still require current
        // document geometry. This layout is not published for pointer hit testing.
        if keys.is_empty() {
            return Ok(());
        }
        let lifecycle_tree = if immediate || matches!(kind, EventKind::Resize) {
            #[cfg(test)]
            IMMEDIATE_LAYOUTS.with(|count| count.set(count.get() + 1));
            let mut options = self.options.clone();
            options.open_details = self.controls.details_open();
            let mut effective = self.state.root().clone();
            resolve_overrides(
                &mut effective,
                &self.responsive,
                self.actions.ui_state(),
                self.options.viewport,
            );
            self.element_defaults.apply(&mut effective);
            self.actions.apply_styles(&mut effective);
            Some(layout::layout(
                &effective,
                &options,
                &self.controls.measurer(&effective),
            )?)
        } else {
            None
        };
        for key in keys {
            self.dispatch_with_geometry(
                &key,
                kind.clone(),
                value.map(str::to_owned),
                lifecycle_tree.as_ref(),
            )?;
        }
        Ok(())
    }

    fn measure_image(&self, key: Option<&String>) -> Option<LogicalSize> {
        #[cfg(test)]
        LEAF_MEASUREMENTS.with(|count| count.set(count.get() + 1));
        if !self.graphics_available || !self.shared.config.graphics_enabled {
            return None;
        }
        let key = key?;
        let (width, height, _) = self.graphics.rgba(key)?;
        // Canvases have the terminal's own cell pixels; see `canvas_surface`
        let (cell_width, cell_height) = if self.graphics.is_canvas(key) {
            self.device_cell_pixels
        } else {
            (8, 16)
        };
        Some(LogicalSize::new(
            u64::from(width.div_ceil(u32::from(cell_width))),
            u64::from(height.div_ceil(u32::from(cell_height))),
        ))
    }

    fn complete_paint_event(
        &mut self,
        event: RuntimeEvent<Message>,
        pending: bool,
    ) -> Result<(), Error> {
        // Restore only current bounded completions after context revalidation and
        // successful decode. Normal prepare/reprojection guards remain authoritative.
        let retain = pending && self.pending_scroll_resource(&event);
        let key = match &event {
            RuntimeEvent::Message(Message::Completed {
                work: Completion::Resource { key, .. },
                ..
            }) => Some(key.clone()),
            RuntimeEvent::Message(Message::ResourcePrepared(prepared)) => {
                Some(prepared.key.clone())
            }
            _ => None,
        };
        if let RuntimeEvent::Message(message) = event {
            self.message(message)?;
        }
        self.scroll_reuse = retain
            && self.resource_paint_only
            && key.is_some_and(|key| {
                self.resource_loaded.contains(&key) && self.graphics.rgba(&key).is_some()
            });
        Ok(())
    }

    fn pending_scroll_resource(&self, event: &RuntimeEvent<Message>) -> bool {
        let current = match event {
            RuntimeEvent::Message(Message::Completed {
                generation,
                work: Completion::Resource { key, source },
                result: Ok(HostResponse::Bytes(_)),
            }) => {
                self.resources.get(key) == Some(source)
                    && self.resource_epochs.get(key) == Some(generation)
            }
            RuntimeEvent::Message(Message::ResourcePrepared(prepared)) => {
                prepared.result.is_ok()
                    && prepared.context == self.resource_context
                    && self.resources.get(&prepared.key) == Some(&prepared.source)
                    && self.resource_epochs.get(&prepared.key) == Some(&prepared.generation)
            }
            _ => false,
        };
        current
            && !self.stopping
            && self.fixed_image_geometry
            && self.prepared_source_is_current()
            && self.options.open_details == self.controls.details_open()
            && self.effective.is_some()
            && self.committed.as_ref().is_some_and(|(generation, tree)| {
                *generation == self.state.generation() && tree.viewport == self.options.viewport
            })
    }

    fn log_scroll_admission(&mut self) -> bool {
        let requested = std::mem::take(&mut self.scroll_reuse);
        if !requested {
            return false;
        }
        let committed = self.committed.as_ref();
        log::debug!(
            "bmux scroll admission fixed_images={} source_equal={} details_equal={} committed={} generation_equal={} viewport_equal={} effective={}",
            self.fixed_image_geometry,
            self.prepared_source_is_current(),
            self.options.open_details == self.controls.details_open(),
            committed.is_some(),
            committed.is_some_and(|(generation, _)| *generation == self.state.generation()),
            committed.is_some_and(|(_, tree)| tree.viewport == self.options.viewport),
            self.effective.is_some()
        );
        true
    }

    // Return dispatch/index-pass counts for focused regression instrumentation.
    fn emit_named(&mut self, name: &str, value: Option<&str>) -> Result<(usize, usize), Error> {
        let mut keys = Vec::new();
        let mut paths = BTreeMap::new();
        visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
            let key = layout::node_key(node, path);
            keys.push(key.clone());
            paths.insert(key, path.to_vec());
        });
        let mut generation = self.state.generation();
        let mut index_passes = 1;
        let mut dispatched = 0;
        for key in keys {
            if generation != self.state.generation() {
                paths.clear();
                visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
                    paths.insert(layout::node_key(node, path), path.to_vec());
                });
                generation = self.state.generation();
                index_passes += 1;
            }
            let Some(node) = paths
                .get(&key)
                .and_then(|path| at_path(self.state.root(), path))
            else {
                continue;
            };
            // The first original dispatch retains transaction validation (payload
            // limits, tree indexing and clock), even for an entirely inert tree.
            if dispatched != 0
                && !self
                    .actions
                    .named_maintenance_due(self.state.root(), self.now_ms())
                && !self.actions.accepts_named(&key, node, name)
            {
                continue;
            }
            // A handler that needs something that isn't there yet, such as the
            // size of an element the committed layout doesn't have, mustn't stop
            // the event's other handlers or the renderer, as an exception in one
            // listener doesn't in a browser. Invalid events still fail.
            match self.dispatch(
                &key,
                EventKind::Named(name.to_owned()),
                value.map(str::to_owned),
            ) {
                Err(error)
                    if matches!(
                        error.downcast_ref::<crate::actions::ActionError>(),
                        Some(crate::actions::ActionError::Missing(_))
                    ) =>
                {
                    log::warn!("bmux: the {name:?} event's handler on {key} couldn't run: {error}");
                }
                result => result?,
            }
            dispatched += 1;
        }
        log::debug!("bmux named admission dispatched={dispatched} index_passes={index_passes}");
        Ok((dispatched, index_passes))
    }

    fn dispatch(&mut self, key: &str, kind: EventKind, value: Option<String>) -> Result<(), Error> {
        self.dispatch_with_geometry(key, kind, value, None)
    }

    fn dispatch_with_geometry(
        &mut self,
        key: &str,
        kind: EventKind,
        value: Option<String>,
        geometry: Option<&LayoutTree>,
    ) -> Result<(), Error> {
        // An action on a document too big or too deep to index is refused,
        // but only that action: a refused dispatch commits nothing, and the
        // renderer keeps running, as a browser keeps a page running when one
        // of its handlers fails. Oversized input is still an error.
        match self.try_dispatch(key, kind, value, geometry) {
            Err(error)
                if matches!(
                    error.downcast_ref::<crate::actions::ActionError>(),
                    Some(crate::actions::ActionError::Limit(
                        "document nodes/depth" | "document children" | "node key"
                    ))
                ) =>
            {
                log::warn!("bmux: an action on {key} was refused: {error}");
                Ok(())
            }
            result => result,
        }
    }

    fn try_dispatch(
        &mut self,
        key: &str,
        kind: EventKind,
        value: Option<String>,
        geometry: Option<&LayoutTree>,
    ) -> Result<(), Error> {
        log_action_dispatch(key, &kind);
        // Presented paths are valid only for the exact document generation.
        // Lifecycle geometry is freshly built from the current document.
        let indexed = geometry
            .or_else(|| {
                self.committed.as_ref().and_then(|(generation, tree)| {
                    (*generation == self.state.generation() || self.input_continuous(key))
                        .then_some(tree.as_ref())
                })
            })
            .and_then(|tree| tree.get(key))
            .map(|node| node.path.clone());
        let path = if let Some(path) = indexed {
            path
        } else {
            let mut found = None;
            visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
                if layout::node_key(node, path) == key {
                    found = Some(path.to_vec());
                }
            });
            let Some(path) = found else {
                return Ok(());
            };
            path
        };
        let Some(path) = event_target_path(self.state.root(), &path, &kind) else {
            return Ok(());
        };
        let Some(node) = at_path(self.state.root(), &path) else {
            return Ok(());
        };
        let kind = if matches!(kind, EventKind::Click)
            && matches!(node.route.as_ref(), Some(hyperchad_transformer_models::Route::Get { trigger, .. }) if trigger.as_deref() == Some("revealed"))
        {
            self.revealed_routes.reset_burst(key);
            EventKind::Named("revealed".into())
        } else {
            kind
        };
        // Reject no-op events before building full geometry/form/selector maps.
        if !accepts_event(node, &kind) {
            return Ok(());
        }
        let automatic_route = matches!(kind, EventKind::Immediate)
            .then(|| node.route.clone())
            .flatten();
        let source = Source::at(self.state.root(), path, self.state.generation())?;
        let mut context = EventContext::new(source, kind, self.now_ms());
        context.value = value;
        context.keys.clone_from(&self.key_chord);
        context.pointer = self.pointer;
        context.location.clone_from(&self.location);
        if geometry.is_none() {
            context.scene_geometry =
                self.committed
                    .as_ref()
                    .map(|(_, tree)| crate::actions::SceneGeometry {
                        tree: Arc::clone(tree),
                        projection: self.committed_projection.clone(),
                    });
        } else if geometry.is_some_and(|tree| {
            self.candidate
                .as_ref()
                .is_some_and(|candidate| std::ptr::eq(tree, candidate.as_ref()))
        }) {
            context.scene_geometry =
                self.candidate
                    .as_ref()
                    .map(|tree| crate::actions::SceneGeometry {
                        tree: Arc::clone(tree),
                        projection: self.candidate_projection.clone(),
                    });
        } else if let Some(tree) = geometry {
            // Explicit lifecycle geometry remains a one-shot borrowed snapshot.
            context.geometry = tree
                .nodes
                .iter()
                .map(|node| {
                    #[cfg(test)]
                    count_action_geometry();
                    (
                        node.key.clone(),
                        crate::actions::Geometry::from_bounds(node.bounds),
                    )
                })
                .collect();
        }
        self.dispatch_context(key, &context)?;
        if let Some(route) = automatic_route {
            self.loaded_routes.insert(key.to_owned(), route);
        }
        Ok(())
    }

    fn dispatch_context(&mut self, key: &str, context: &EventContext) -> Result<(), Error> {
        let effects = match self.actions.dispatch_readonly(
            self.state.root(),
            context,
            &self.controls.action_values(),
        ) {
            Ok(effects) => effects,
            Err(error) if matches!(&context.kind, EventKind::Named(name) if name == "revealed") => {
                self.revealed_routes.finish(key, false);
                log::warn!("revealed route dispatch failed: {error}");
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        self.effects(effects)
    }

    fn http_event(
        &mut self,
        request: &crate::actions::RequestEffect,
        phase: crate::actions::HttpPhase,
        status: Option<u16>,
    ) -> Result<(), Error> {
        let mut source = request.source.clone();
        let Some(node) = self.state.find_node(&source.key) else {
            return Ok(());
        };
        let mut path = None;
        visit(
            self.state.root(),
            &mut Vec::new(),
            &mut |candidate, candidate_path| {
                if std::ptr::eq(candidate, node) {
                    path = Some(candidate_path.to_vec());
                }
            },
        );
        source.path = path.unwrap_or_default();
        source.generation = self.state.generation();
        let mut context = EventContext::new(source, EventKind::Http(phase), self.now_ms());
        context.request_id.clone_from(&request.request_id);
        context.http = Some(hyperchad_actions::HttpEventContext {
            url: request.url.clone(),
            method: request.method.clone(),
            status,
            headers: self.http_headers.clone(),
            duration_ms: None,
            error: None,
        });
        let effects = self.actions.dispatch_readonly(
            self.state.root(),
            &context,
            &self.controls.action_values(),
        )?;
        self.effects(effects)
    }

    fn effects(&mut self, effects: Vec<Effect>) -> Result<(), Error> {
        if effects
            .iter()
            .any(|effect| matches!(effect, Effect::StylesChanged { .. }))
        {
            self.actions.publish_styles(self.state.root_mut());
        }
        for effect in effects {
            match effect {
                Effect::Custom { action, value, .. } => {
                    self.enqueue(Work::Custom(action, value))?;
                }
                Effect::Navigate { url, target, .. } => {
                    if url.starts_with('/')
                        && !url.starts_with("//")
                        && !matches!(
                            target,
                            Some(hyperchad_transformer_models::LinkTarget::Blank)
                        )
                    {
                        self.enqueue(Work::Navigate(url))?;
                    } else {
                        self.enqueue(Work::Host {
                            request: Box::new(HostRequest::ExternalLink { url }),
                            completion: Completion::Other,
                            generation: self.state.generation(),
                        })?;
                    }
                }
                Effect::Request(mut request) => {
                    if !self.admit_revealed(&mut request) {
                        continue;
                    }
                    log::debug!(
                        "bmux request effect method={} source={:?}",
                        request.method,
                        request.source.key
                    );
                    let revealed = revealed::RevealedRoutes::owns(&request);
                    let key = request.source.key.clone();
                    if self.sends_latest_value(&request) {
                        self.supersede_value_requests(&key)?;
                    }
                    let admission = (|| {
                        self.http_event(&request, crate::actions::HttpPhase::Before, None)?;
                        self.enqueue(Work::Host {
                            generation: self
                                .node_epochs
                                .get(&request.source.key)
                                .copied()
                                .unwrap_or(request.source.generation),
                            completion: if request.method == "GET" {
                                Completion::Read(request.clone())
                            } else {
                                Completion::Request(request.clone())
                            },
                            request: Box::new(HostRequest::Http(Box::new(request))),
                        })
                    })();
                    if let Err(error) = admission {
                        if !revealed {
                            return Err(error);
                        }
                        self.revealed_routes.finish(&key, false);
                        log::warn!("revealed route admission failed: {error}");
                    }
                }
                Effect::Log { level, message } => log::info!("HyperChad {level:?}: {message}"),
                Effect::Focus { source, focused } => {
                    self.layout_base_inputs = None;
                    self.controls
                        .focus(if focused { Some(&source.key) } else { None });
                }
                Effect::Select { source } => {
                    self.layout_base_inputs = None;
                    self.controls.select_all(&source.key);
                }
                Effect::Reveal { source } => {
                    // Where the element was last laid out, and again once
                    // it's laid out where it is now
                    self.reveal(&source.key, RevealAlign::Start);
                    self.scroll_reveals.insert(source.key);
                    self.geometry_dirty = true;
                }
                Effect::Reset { source, .. } => {
                    self.layout_base_inputs = None;
                    self.controls.reset(&source.key);
                }
                Effect::StylesChanged { .. } => {
                    self.styles_changed = true;
                    self.resource_paint_only = false;
                    self.geometry_dirty = true;
                }
                Effect::UiStateChanged => self.ui_state_changed(),
            }
        }
        Ok(())
    }

    fn dispatch_control(
        &mut self,
        key: &str,
        kind: EventKind,
        value: Option<String>,
        terminal: bool,
    ) -> Result<(), Error> {
        if terminal {
            self.dispatch_input(key, kind, value);
            Ok(())
        } else {
            self.dispatch(key, kind, value)
        }
    }

    fn control_events(&mut self, events: Vec<ControlEvent>) -> Result<(), Error> {
        self.control_events_admitted(events, false)
    }

    fn control_event_continuous(&self, event: &ControlEvent) -> bool {
        match event {
            ControlEvent::Activate { key }
            | ControlEvent::Navigate { key, .. }
            | ControlEvent::Change { key, .. }
            | ControlEvent::FileRequest { key, .. }
            | ControlEvent::Toggle { key, .. }
            | ControlEvent::Reveal { key }
            | ControlEvent::Scroll { key, .. }
            | ControlEvent::Popup { key, .. } => self.input_continuous(key),
            ControlEvent::Focus { key } => {
                key.as_deref().is_none_or(|key| self.input_continuous(key))
            }
            ControlEvent::Reset { form } => self.input_continuous(form),
            ControlEvent::Submit { form, submitter } => {
                self.input_continuous(form)
                    && submitter
                        .as_deref()
                        .is_none_or(|key| self.input_continuous(key))
            }
        }
    }

    fn control_events_admitted(
        &mut self,
        events: Vec<ControlEvent>,
        terminal: bool,
    ) -> Result<(), Error> {
        let activated: BTreeSet<_> = events
            .iter()
            .filter_map(|event| match event {
                ControlEvent::Activate { key } => Some(key.clone()),
                _ => None,
            })
            .collect();
        for event in events {
            if terminal && !self.control_event_continuous(&event) {
                continue;
            }
            match event {
                ControlEvent::Activate { key } => {
                    self.dispatch_control(&key, EventKind::Click, None, terminal)?;
                }
                ControlEvent::Navigate { key, .. } if !activated.contains(&key) => {
                    self.dispatch_control(&key, EventKind::Click, None, terminal)?;
                }
                ControlEvent::Change { key, value } => self.dispatch_control(
                    &key,
                    EventKind::Change,
                    Some(match value {
                        crate::controls::ControlValue::Text(text) => text,
                        crate::controls::ControlValue::Checked(value) => value.to_string(),
                        other => format!("{other:?}"),
                    }),
                    terminal,
                )?,
                ControlEvent::Submit { form, submitter } => {
                    let key = submitter.as_deref().unwrap_or(&form);
                    if !activated.contains(key) {
                        self.dispatch_control(key, EventKind::Submit, None, terminal)?;
                    }
                }
                ControlEvent::FileRequest { key, .. } => self.enqueue(Work::Host {
                    generation: self
                        .node_epochs
                        .get(&key)
                        .copied()
                        .unwrap_or_else(|| self.state.generation()),
                    completion: Completion::File { key: key.clone() },
                    request: Box::new(HostRequest::ChooseFile { node: key }),
                })?,
                ControlEvent::Scroll { key, edge } => {
                    let scroll = self.options.scroll_offsets.entry(key).or_default();
                    scroll.y = scroll.y.saturating_add_signed(i64::from(edge));
                }
                ControlEvent::Reveal { key } => self.reveal(&key, RevealAlign::Nearest),
                ControlEvent::Navigate { .. }
                | ControlEvent::Toggle { .. }
                | ControlEvent::Reset { .. }
                | ControlEvent::Focus { .. }
                | ControlEvent::Popup { .. } => {}
            }
        }
        Ok(())
    }

    /// Scrolls the element `key`'s scrolling ancestors to bring it into view,
    /// aligned vertically as `align` says.
    fn reveal(&mut self, key: &str, align: RevealAlign) {
        if self.committed.is_none() {
            return;
        }
        let Some(target) = self.committed_node(key) else {
            return;
        };
        let mut bounds = target.bounds;
        let mut parent = target.parent_key.clone();
        while let Some(key) = parent.as_ref() {
            let Some(node) = self.committed_node(key).map(std::borrow::Cow::into_owned) else {
                break;
            };
            let Some(source) = at_path(self.state.root(), &node.path) else {
                break;
            };
            let scrollable = |overflow| {
                matches!(
                    overflow,
                    hyperchad_transformer_models::LayoutOverflow::Auto
                        | hyperchad_transformer_models::LayoutOverflow::Scroll
                )
            };
            let viewport = node.content_bounds;
            let reveal_axis = |(start, end): (i64, i64),
                               (visible_start, visible_end): (i64, i64),
                               current: u64,
                               (extent, visible): (u64, u64),
                               enabled: bool,
                               align: RevealAlign| {
                if !enabled {
                    return (0, 0);
                }
                let delta = if start < visible_start || align == RevealAlign::Start {
                    start - visible_start
                } else {
                    (end - visible_end).max(0)
                };
                let next = current
                    .saturating_add_signed(delta)
                    .min(extent.saturating_sub(visible));
                let applied = i64::try_from(next).unwrap_or(i64::MAX)
                    - i64::try_from(current).unwrap_or(i64::MAX);
                (next, applied)
            };
            let (x, dx) = reveal_axis(
                (bounds.x, bounds.right()),
                (viewport.x, viewport.right()),
                node.scroll_offset.x,
                (node.content_extents.width, viewport.width),
                scrollable(source.overflow_x),
                RevealAlign::Nearest,
            );
            let (y, dy) = reveal_axis(
                (bounds.y, bounds.bottom()),
                (viewport.y, viewport.bottom()),
                node.scroll_offset.y,
                (node.content_extents.height, viewport.height),
                scrollable(source.overflow_y),
                align,
            );
            if scrollable(source.overflow_x) || scrollable(source.overflow_y) {
                self.options
                    .scroll_offsets
                    .insert(key.clone(), layout::ScrollOffset { x, y });
            }
            bounds = bounds.translated(-dx, -dy);
            parent.clone_from(&node.parent_key);
        }
    }

    fn complete_http_lifecycle(
        &mut self,
        work: &Completion,
        result: &Result<HostResponse, Error>,
    ) -> Result<(), Error> {
        self.http_headers = match result {
            Ok(HostResponse::Route { headers, .. }) => Some(headers.clone()),
            _ => None,
        };
        if let Completion::Request(request) | Completion::Read(request) = work {
            let (phase, status) = match result {
                Ok(HostResponse::Http { status, .. } | HostResponse::Route { status, .. }) => (
                    if *status < 400 {
                        crate::actions::HttpPhase::Success
                    } else {
                        crate::actions::HttpPhase::Error
                    },
                    Some(*status),
                ),
                Ok(_) => (crate::actions::HttpPhase::Success, None),
                Err(error) => (
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::TimedOut)
                    {
                        crate::actions::HttpPhase::Timeout
                    } else if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::Interrupted)
                    {
                        crate::actions::HttpPhase::Abort
                    } else {
                        crate::actions::HttpPhase::Error
                    },
                    None,
                ),
            };
            self.http_event(request, phase, status)?;
            self.http_event(request, crate::actions::HttpPhase::After, status)?;
        }
        self.http_headers = None;

        Ok(())
    }

    fn apply_request_view(
        &mut self,
        request: &crate::actions::RequestEffect,
        view: &View,
    ) -> Result<(), Error> {
        let mut targets = Vec::new();
        if request.navigation {
            targets.push(None);
        } else {
            let mut source_path = request.source.path.clone();
            visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
                if layout::node_key(node, path) == request.source.key {
                    source_path = path.to_vec();
                }
            });
            visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
                let key = layout::node_key(node, path);
                let matches = match &request.target {
                    hyperchad_transformer_models::Selector::Id(id) => {
                        node.str_id.as_ref() == Some(id) || key == *id
                    }
                    hyperchad_transformer_models::Selector::SelfTarget => key == request.source.key,
                    hyperchad_transformer_models::Selector::Class(class) => {
                        node.classes.contains(class)
                    }
                    hyperchad_transformer_models::Selector::ChildClass(class) => {
                        node.classes.contains(class)
                            && path.len() == source_path.len() + 1
                            && path.starts_with(&source_path)
                    }
                };
                if matches {
                    targets.push(Some(key));
                }
            });
        }
        self.apply_targets(view, targets, &request.strategy)
    }

    fn complete_request_view(
        &mut self,
        request: &crate::actions::RequestEffect,
        mut view: View,
        resumed: bool,
    ) {
        if resumed {
            view.response = hyperchad_renderer::ResponseMetadata::default();
        }
        let completed_route = self.completed_load_route(request);
        // Like navigations and pushed views: the response applies to a copy of
        // the document, so a rejected one leaves the page as it was, and the
        // app keeps running rather than exiting
        if let Err(e) = self.apply_request_view(request, &view) {
            log::error!(
                "bmux: failed to apply the response to {} {}: {e:?}",
                request.method,
                request.url
            );
            return;
        }
        if let Some(route) = completed_route
            && self
                .state
                .find_node(&request.source.key)
                .is_some_and(|node| node.route.as_ref() == Some(&route))
        {
            self.completed_loads.insert(request.source.key.clone());
        }
    }

    fn normalize_route_result(
        &self,
        work: &Completion,
        result: Result<HostResponse, Error>,
    ) -> Result<HostResponse, Error> {
        match result {
            Ok(HostResponse::Route { status, .. } | HostResponse::Http { status, .. })
                if !(200..400).contains(&status)
                    && matches!(work, Completion::Read(request) if revealed::RevealedRoutes::owns(request)) =>
            {
                Err(std::io::Error::other(format!("revealed route HTTP status {status}")).into())
            }
            Ok(HostResponse::Route { view, body, .. }) => {
                if body.len() > self.shared.config.max_text_bytes {
                    return Err(std::io::Error::other("host response exceeds byte limit").into());
                }
                Ok(view.map_or(HostResponse::Complete, HostResponse::View))
            }
            other => other,
        }
    }

    fn complete(
        &mut self,
        generation: u64,
        work: Completion,
        mut result: Result<HostResponse, Error>,
    ) -> Result<(), Error> {
        if matches!(&work, Completion::Resource { .. }) {
            self.resource_active = self.resource_active.saturating_sub(1);
        } else if matches!(&work, Completion::Read(_)) {
            self.read_active = self.read_active.saturating_sub(1);
        } else {
            self.active = false;
            self.active_local_mutation = None;
            self.active_abort = None;
        }
        self.revalidate_resource_context()?;
        let current = match &work {
            Completion::Resource { key, source } => {
                self.resources.get(key) == Some(source)
                    && self.resource_epochs.get(key) == Some(&generation)
            }
            Completion::File { key } => self.node_epochs.get(key) == Some(&generation),
            Completion::Request(request) | Completion::Read(request) => {
                self.node_epochs.get(&request.source.key) == Some(&generation)
                    && self.revealed_current(request)
            }
            Completion::Other => generation == self.state.generation(),
        };
        let class = match &work {
            Completion::Resource { .. } => "resource",
            Completion::File { .. } => "file",
            Completion::Request(_) | Completion::Read(_) => "http",
            Completion::Other => "other",
        };
        log::debug!(
            "bmux work complete class={class} generation={generation} current={current} success={} pending={}",
            result.is_ok(),
            self.pending.len()
        );
        if current {
            let resumed = if let Completion::Request(request) | Completion::Read(request) = &work {
                self.resumed_loads
                    .remove(&(request.source.key.clone(), request.source.generation))
            } else {
                false
            };
            if !resumed && let Err(error) = self.complete_http_lifecycle(&work, &result) {
                if let Completion::Read(request) = &work
                    && revealed::RevealedRoutes::owns(request)
                {
                    self.complete_revealed(request, Err(error));
                    return Ok(());
                }
                return Err(error);
            }
            if let Completion::Read(request) = &work
                && !self.revealed_current(request)
            {
                return Ok(());
            }
            result = self.normalize_route_result(&work, result);
            if let Completion::Read(request) = &work
                && revealed::RevealedRoutes::owns(request)
            {
                self.complete_revealed(request, result);
                return Ok(());
            }
            match (work, result) {
                (Completion::Resource { key, source }, Ok(HostResponse::Bytes(bytes)))
                    if self.resources.get(&key) == Some(&source) =>
                {
                    self.complete_resource(key, source, &bytes);
                }
                (Completion::File { key }, Ok(HostResponse::Files(files))) => {
                    let outcome = self.controls.set_files(&key, files);
                    self.control_events(outcome.events)?;
                }
                (
                    Completion::Request(request) | Completion::Read(request),
                    Ok(HostResponse::View(view)),
                ) => {
                    self.complete_request_view(&request, view, resumed);
                }
                (
                    Completion::Request(request) | Completion::Read(request),
                    Ok(HostResponse::Complete),
                ) => {
                    if self.completed_load_route(&request).is_some() {
                        self.completed_loads.insert(request.source.key);
                    }
                }
                (Completion::Resource { .. }, Err(error)) => {
                    // View refreshes must not retry denied resources automatically.
                    log::warn!("image resource load failed: {error}");
                }
                (_, Err(error)) => {
                    log::warn!("authorized bmux host operation failed: {error}");
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The pixel size to decode the resource `key` for: its node's box, or
    /// for a placeholder the largest box of the images naming it.
    fn resource_display_size(&self, key: &str) -> Option<(u32, u32)> {
        let node_size = |key: &str| {
            self.current_node(key)
                .filter(|node| node.content_bounds.width > 0 && node.content_bounds.height > 0)
                .map(|node| {
                    (
                        u32::try_from(node.content_bounds.width.saturating_mul(8))
                            .unwrap_or(u32::MAX),
                        u32::try_from(node.content_bounds.height.saturating_mul(16))
                            .unwrap_or(u32::MAX),
                    )
                })
        };
        let size = match &self.image_sources_cache {
            Some((_, images)) if images.placeholder_keys.contains(key) => images
                .placeholders
                .iter()
                .filter(|(_, (placeholder, _))| placeholder == key)
                .filter_map(|(image, _)| node_size(image))
                .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1))),
            _ => node_size(key),
        };
        // A completion can precede geometry after navigation. Do not rasterize
        // a small UI icon at an 800/1707px intrinsic size in that window.
        size.or(Some((64, 64)))
    }

    fn install_resource(&mut self, prepared: ResourcePreparation) -> Result<(), Error> {
        self.resource_active = self.resource_active.saturating_sub(1);
        self.revalidate_resource_context()?;
        if let Some(timing) = &prepared.timing {
            log::debug!(
                "bmux resource_pipeline serial={} permit_wait_us={} fetch_us={} blocking_wait_us={} decode_us={} delivery_wait_us={}",
                prepared.generation,
                timing.permit_wait_us,
                timing.fetch_us,
                timing.blocking_wait_us,
                timing.decode_us,
                elapsed_us(timing.ready)
            );
        }
        if prepared.context != self.resource_context
            || self.resources.get(&prepared.key) != Some(&prepared.source)
            || self.resource_epochs.get(&prepared.key) != Some(&prepared.generation)
        {
            log::debug!(
                "bmux prepared resource stale generation={}",
                prepared.generation
            );
            return Ok(());
        }
        let ResourcePreparation {
            key,
            source,
            encoded_bytes,
            result,
            _permit,
            ..
        } = prepared;
        let installed = result.and_then(|image| {
            self.graphics
                .install_prepared(
                    &key,
                    &crate::graphics::GraphicsSource::Memory,
                    &crate::graphics::SourcePolicy {
                        allow_memory: true,
                        ..Default::default()
                    },
                    image,
                )
                .map_err(|error| -> Error { Box::new(error) })
        });
        self.resource_installed(key, source, encoded_bytes, installed);
        Ok(())
    }

    // Synchronous compatibility path for callers/tests; runtime fetch commands
    // use immutable preparation and the stale-checked installer above.
    fn complete_resource(&mut self, key: String, source: String, bytes: &[u8]) {
        let display_size = self.resource_display_size(&key);
        // Synchronous wall time only: excludes fetch, input latency and presentation.
        // Do not read the clock or format diagnostics when debug logging is disabled.
        let decode_started = log::log_enabled!(log::Level::Debug).then(|| {
            log::debug!("bmux resource decode start encoded_bytes={}", bytes.len());
            Instant::now()
        });
        let decoded = self.graphics.decode_for_display(
            &key,
            &crate::graphics::GraphicsSource::Memory,
            &crate::graphics::SourcePolicy {
                allow_memory: true,
                ..Default::default()
            },
            bytes,
            display_size,
        );
        if let Some(started) = decode_started {
            log::debug!(
                "bmux resource decode end elapsed_us={} encoded_bytes={} success={}",
                elapsed_us(started),
                bytes.len(),
                decoded.is_ok()
            );
        }
        self.resource_installed(
            key,
            source,
            bytes.len(),
            decoded.map_err(|error| -> Error { Box::new(error) }),
        );
    }

    fn resource_installed(
        &mut self,
        key: String,
        source: String,
        encoded_bytes: usize,
        decoded: Result<(), Error>,
    ) {
        if let Err(error) = decoded {
            // Preserve negative admission until explicit retry or source change.
            // A rejected decode is not a successful paint-only completion.
            self.resource_paint_only = false;
            log::warn!("image decode rejected: {error}");
        } else {
            if let Some((width, height, _)) = self.graphics.rgba(&key) {
                log::debug!(
                    "bmux resource installed key={key:?} width={width} height={height} encoded_bytes={} resident_bytes={}",
                    encoded_bytes,
                    self.graphics.resident_bytes()
                );
            }
            self.resource_loaded.insert(key.clone());
            self.resource_sources.insert(key, source);
            self.resource_sources
                .retain(|key, _| self.graphics.rgba(key).is_some());
        }
    }

    fn completed_load_route(
        &self,
        request: &crate::actions::RequestEffect,
    ) -> Option<hyperchad_transformer_models::Route> {
        let route = self.state.find_node(&request.source.key)?.route.as_ref()?;
        if request.method == "GET"
            && matches!(route, hyperchad_transformer_models::Route::Get { route, trigger, .. } if route == &request.url && trigger.as_deref() == Some("load"))
        {
            Some(route.clone())
        } else {
            None
        }
    }

    fn scroll_pointer(&mut self, mouse: bmux_tui::event::MouseEvent) {
        self.artwork_motion = None;
        if self.committed.is_some() {
            let mut node = self
                .committed_hit(i64::from(mouse.position.x), i64::from(mouse.position.y))
                .map(|node| node.key.clone())
                .and_then(|key| self.committed_node(&key).map(std::borrow::Cow::into_owned));
            while let Some(current) = node {
                let vertical = matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                );
                let extent = if vertical {
                    current.content_extents.height
                } else {
                    current.content_extents.width
                };
                let visible = if vertical {
                    current.content_bounds.height
                } else {
                    current.content_bounds.width
                };
                if extent > visible {
                    let offset = self
                        .options
                        .scroll_offsets
                        .entry(current.key.clone())
                        .or_insert(current.scroll_offset);
                    let value = if vertical {
                        &mut offset.y
                    } else {
                        &mut offset.x
                    };
                    let delta = if matches!(
                        mouse.kind,
                        MouseEventKind::ScrollUp | MouseEventKind::ScrollLeft
                    ) {
                        -3
                    } else {
                        3
                    };
                    let previous = *value;
                    *value = value.saturating_add_signed(delta).min(extent - visible);
                    self.artwork_motion = (*value != previous).then(|| {
                        let direction = if *value > previous { 1 } else { -1 };
                        (
                            current.key.clone(),
                            if vertical {
                                (0, direction)
                            } else {
                                (direction, 0)
                            },
                        )
                    });
                    break;
                }
                node = current
                    .parent_key
                    .as_ref()
                    .and_then(|key| self.committed_node(key))
                    .map(std::borrow::Cow::into_owned);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn pointer(&mut self, mouse: bmux_tui::event::MouseEvent) -> Result<(), Error> {
        if matches!(
            mouse.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ) {
            if self
                .committed_hit(i64::from(mouse.position.x), i64::from(mouse.position.y))
                .is_some_and(|node| self.input_continuous(&node.key))
            {
                self.scroll_pointer(mouse);
            }
            return Ok(());
        }
        let hit = self
            .committed_hit(i64::from(mouse.position.x), i64::from(mouse.position.y))
            .filter(|node| self.input_continuous(&node.key))
            .and_then(|node| {
                if mouse.kind == MouseEventKind::Move {
                    // Hover belongs to the actionable ancestor, not whichever
                    // artwork/text descendant happens to be under the pointer.
                    // Enter and release must use the same action owner.
                    (0..=node.path.len()).rev().find_map(|len| {
                        let path = &node.path[..len];
                        let source = at_path(self.state.root(), path)?;
                        accepts_event(source, &EventKind::Hover)
                            .then(|| layout::node_key(source, path))
                    })
                } else {
                    Some(node.key.clone())
                }
            });
        if log::log_enabled!(log::Level::Debug) {
            log::debug!(
                "bmux pointer route kind={:?} hit={hit:?} pressed={:?} release_matches={}",
                mouse.kind,
                self.pressed,
                hit == self.pressed
            );
        }
        match mouse.kind {
            MouseEventKind::Down(_) => {
                self.pressed.clone_from(&hit);
                if let Some(key) = hit {
                    let success = self.dispatch_input(&key, EventKind::MouseDown, None);
                    log::debug!(
                        "bmux pointer dispatch event=mouse-down key={key:?} success={success}"
                    );
                }
            }
            MouseEventKind::Drag(_) => {
                if let Some(key) = self.pressed.clone()
                    && self.input_continuous(&key)
                {
                    let success = self.dispatch_input(&key, EventKind::MouseDown, None);
                    log::debug!(
                        "bmux pointer dispatch event=drag-mouse-down key={key:?} success={success}"
                    );
                }
            }
            MouseEventKind::Up(_) => {
                let pressed = self.pressed.take();
                let click_key = if hit == pressed {
                    hit
                } else if let (Some(hit_key), Some(pressed_key)) = (&hit, &pressed) {
                    let resolve = |key: &str| {
                        let node = self.committed_node(key)?;
                        let target =
                            event_target_path(self.state.root(), &node.path, &EventKind::Click)?;
                        let source = at_path(self.state.root(), &target)?;
                        Some(layout::node_key(source, &target))
                    };
                    match (resolve(hit_key), resolve(pressed_key)) {
                        (Some(hit_target), Some(pressed_target))
                            if hit_target == pressed_target =>
                        {
                            Some(hit_target)
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(key) = click_key {
                    let success = self.dispatch_input(&key, EventKind::Click, None);
                    log::debug!("bmux pointer dispatch event=click key={key:?} success={success}");
                }
            }
            MouseEventKind::Move if hit != self.hover => {
                if let Some(previous) = self.hover.take()
                    && self.input_continuous(&previous)
                    && let Some(node) = self.committed_node(&previous)
                {
                    let source = Source::at(
                        self.state.root(),
                        node.path.clone(),
                        self.state.generation(),
                    )?;
                    let context = EventContext::new(source, EventKind::Hover, self.now_ms());
                    let effects = self.actions.release_readonly(self.state.root(), &context)?;
                    self.effects(effects)?;
                }
                self.hover.clone_from(&hit);
                if let Some(key) = hit {
                    self.dispatch_input(&key, EventKind::Hover, None);
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn trim_history(&mut self, prefer_back: bool) {
        while self.history_back.len() + self.history_forward.len() > 8
            || self.history_back.charged_bytes() + self.history_forward.charged_bytes()
                > 32 * 1024 * 1024
        {
            if prefer_back && !self.history_forward.is_empty() || self.history_back.is_empty() {
                self.history_forward.discard_oldest();
            } else {
                self.history_back.discard_oldest();
            }
        }
    }

    fn cache_current(&mut self, forward: bool) {
        if self.location.is_empty() || !self.history_document_valid {
            log::debug!("bmux history snapshot skipped reason=missing-location-or-stale-context");
            return;
        }
        let cache = if forward {
            &mut self.history_forward
        } else {
            &mut self.history_back
        };
        cache.push_with_completed(
            self.resource_context,
            &self.location,
            self.state.root(),
            &self.options.scroll_offsets,
            &self.options.open_details,
            &self.completed_loads,
        );
        self.trim_history(!forward);
    }

    fn invalidate_document_work(&mut self) {
        self.navigation_pending = None;
        self.node_epochs.clear();
        self.pending
            .retain(|work| matches!(work, Work::Resource { .. }));
        if let Some((_, cancel)) = &self.active_abort {
            let _ = cancel.send(true);
        }
        self.restored_immediate.clear();
        self.completed_loads.clear();
        self.resumed_loads.clear();
        self.loaded_routes.clear();
        self.revealed_routes.reset_document();
        self.controls = Controls::new();
        // UI states last for the session, not the page
        let ui_state = self.actions.take_ui_state();
        self.actions =
            ActionEngine::new(self.state.generation(), action_limits(&self.shared.config))
                .with_ui_state(ui_state);
        self.hover = None;
        self.pressed = None;
        self.key_chord.clear();
        self.candidate = None;
        self.committed = None;
        self.committed_projection = None;
        self.candidate_projection = None;
        self.retained_layout = None;
        self.geometry_dirty = true;
    }

    fn restore_history(&mut self, forward: bool) -> Result<(), Error> {
        fn restore_details(
            node: &mut Container,
            path: &mut Vec<usize>,
            details: &BTreeMap<String, bool>,
        ) {
            let key = layout::node_key(node, path);
            if let Element::Details { open } = &mut node.element
                && let Some(value) = details.get(&key)
            {
                *open = Some(*value);
            }
            for (index, child) in node.children.iter_mut().enumerate() {
                path.push(index);
                restore_details(child, path, details);
                path.pop();
            }
        }
        let started = log::log_enabled!(log::Level::Debug).then(Instant::now);
        self.revalidate_resource_context()?;
        let snapshot = if forward {
            self.history_forward.pop(self.resource_context)
        } else {
            self.history_back.pop(self.resource_context)
        };
        let Some(snapshot) = snapshot else {
            log::debug!("bmux history restore miss forward={forward}");
            return Ok(());
        };
        self.cache_current(!forward);
        let snapshot_us = started.map(elapsed_us);
        let crate::history::DocumentSnapshotParts {
            url,
            mut root,
            scroll,
            details,
            completed_loads,
        } = snapshot.into_parts();
        restore_details(&mut root, &mut Vec::new(), &details);
        let details_us = started.map(elapsed_us);
        self.invalidate_document_work();
        // Clear first so even repeated explicit IDs acquire fresh generations.
        // Neither intermediate nor restored trees replay load/immediate effects.
        self.restoring_history = true;
        let result = (|| {
            self.apply_view(View::from(Container::default()), None)?;
            self.options.scroll_offsets = scroll;
            self.options.open_details = details;
            self.apply_view(View::from(root), None)
        })();
        self.restoring_history = false;
        result?;
        let apply_us = started.map(elapsed_us);
        self.location = url;
        self.history_document_valid = true;
        self.completed_loads = completed_loads;
        let result = self.resume_history_loads();
        if let Some(started) = started {
            log::debug!(
                "bmux history restore cumulative snapshot_us={} details_us={} apply_us={} resume_us={} success={}",
                snapshot_us.unwrap_or(0),
                details_us.unwrap_or(0),
                apply_us.unwrap_or(0),
                elapsed_us(started),
                result.is_ok()
            );
        }
        result
    }

    fn resume_history_loads(&mut self) -> Result<(), Error> {
        let mut unfinished = Vec::new();
        visit(self.state.root(), &mut Vec::new(), &mut |node, path| {
            let key = layout::node_key(node, path);
            if !self.completed_loads.contains(&key)
                && matches!(&node.route, Some(hyperchad_transformer_models::Route::Get { trigger, .. }) if trigger.as_deref() == Some("load"))
            {
                unfinished.push(key.clone());
            }
            self.restored_immediate.insert(key);
        });
        for key in unfinished {
            // Dispatch only the unfinished GET route. Immediate actions and HTTP
            // lifecycle actions are not replayed as part of history restoration.
            self.resumed_loads
                .insert((key.clone(), self.state.generation()));
            let actions = self
                .state
                .find_node_mut(&key)
                .map(|node| std::mem::take(&mut node.actions));
            let result = self.dispatch(&key, EventKind::Immediate, None);
            if let (Some(node), Some(actions)) = (self.state.find_node_mut(&key), actions) {
                node.actions = actions;
            }
            result?;
        }
        Ok(())
    }

    fn complete_navigation(
        &mut self,
        id: u64,
        url: String,
        view: Option<View>,
    ) -> Result<(), Error> {
        self.revalidate_resource_context()?;
        if !self
            .navigation_pending
            .as_ref()
            .is_some_and(|(current, expected, epoch)| {
                *current == id && *expected == url && *epoch == self.resource_context
            })
        {
            return Ok(());
        }
        self.navigation_pending = None;
        let Some(view) = view else {
            return Ok(());
        };
        if !self.navigation_is_current(&view) {
            log::debug!("bmux: dropped the page of a superseded navigation to {url}");
            return Ok(());
        }
        // Validate a candidate before caching or replacing the current document.
        validate_view(&view, &self.shared.config)?;
        let mut candidate = self.state.clone();
        candidate.apply_view(view.clone(), None)?;
        self.cache_current(false);
        self.history_forward.clear();
        self.invalidate_document_work();
        self.options.scroll_offsets.clear();
        self.options.open_details.clear();
        self.restoring_history = true;
        let cleared = self.apply_view(View::from(Container::default()), None);
        self.restoring_history = false;
        cleared?;
        self.location = url;
        let shown = view.sequence;
        self.apply_view(view, None)?;
        self.navigation_shown = shown.or(self.navigation_shown);
        self.history_document_valid = true;
        Ok(())
    }

    /// Whether a page may replace the shown one: a page from a navigation that
    /// started before the shown page's did is stale. Unstamped views and views
    /// without a primary always apply.
    fn navigation_is_current(&self, view: &View) -> bool {
        view.primary.is_none()
            || view
                .sequence
                .is_none_or(|sequence| self.navigation_shown.is_none_or(|shown| sequence >= shown))
    }

    fn apply_unsolicited(&mut self, mut view: View, target: Option<&str>) -> Result<(), Error> {
        if target.is_none() && !self.navigation_is_current(&view) {
            log::debug!("bmux: dropped the page of a superseded navigation");
            return Ok(());
        }
        let shown = view
            .sequence
            .filter(|_| target.is_none() && view.primary.is_some());
        // Pushed updates are asynchronous, like canvas updates: the document
        // can change before they arrive, or they can arrive before the page
        // that holds their targets. Parts aimed at nothing are dropped.
        if target.is_none() && view.primary.is_none() {
            let root = self.state.root();
            view.fragments.retain(|fragment| {
                let found = crate::state::selects(root, &fragment.selector);
                if !found {
                    log::debug!(
                        "apply_unsolicited: no target for {:?}, skipping",
                        fragment.selector
                    );
                }
                found
            });
            view.delete_selectors
                .retain(|selector| crate::state::selects(root, selector));
        }
        self.apply_view(view, target)?;
        if target.is_none() {
            self.history_document_valid = true;
        }
        self.navigation_shown = shown.or(self.navigation_shown);
        Ok(())
    }

    fn update_canvas(&mut self, update: &CanvasUpdate) -> Result<(), Error> {
        // Canvas messages are asynchronous. A connection update can remove the
        // old canvas (or evict its pixels) before a queued visualization arrives.
        // Only the current document may authorize recreating its backing resource.
        if !self
            .state
            .find_node(&update.target)
            .is_some_and(|node| matches!(node.element, Element::Canvas))
        {
            return Ok(());
        }
        if self.geometry_dirty || self.graphics.rgba(&update.target).is_none() {
            self.prepare()?;
            let size = self
                .candidate
                .as_ref()
                .and_then(|tree| tree.get(&update.target))
                .map(|node| (node.content_bounds.width, node.content_bounds.height));
            self.discard_prepared();
            let Some((width, height)) = size.filter(|(width, height)| *width > 0 && *height > 0)
            else {
                // No drawable surface yet; the next resize/visualization refresh
                // will populate it. This is not a malformed graphics operation.
                return Ok(());
            };
            if self.graphics.rgba(&update.target).is_none() {
                let (width, height, scale) = self.canvas_surface(width, height)?;
                self.graphics.create_canvas(&update.target, width, height)?;
                self.graphics.set_canvas_scale(&update.target, scale);
            }
        }
        self.graphics.update_canvas(update)?;
        Ok(())
    }

    /// Restyles and lays out the document again on the next prepare, since
    /// any element's overrides may depend on the UI state that changed.
    /// The document itself is unchanged, so this forgets which source the
    /// committed layout was prepared from to keep prepare from reusing it.
    fn ui_state_changed(&mut self) {
        self.prepared_source = None;
        self.resource_paint_only = false;
        self.geometry_dirty = true;
    }

    /// Sets the value the app starts the UI state `key` with.
    fn set_initial_ui_state(&mut self, key: String, value: String) {
        match self.actions.set_ui_state(key, value) {
            Ok(true) => self.ui_state_changed(),
            Ok(false) => {}
            Err(error) => log::error!("bmux: unable to set a UI state: {error:?}"),
        }
    }

    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.options.plain_headings = defaults.is_plain(hyperchad_renderer::ElementKind::Heading);
        self.element_defaults = defaults;
    }

    fn message(&mut self, message: Message) -> Result<(), Error> {
        // New canvas pixels are painted into the committed layout, like a
        // resource; see `update_canvas`
        if !matches!(
            &message,
            Message::Completed {
                work: Completion::Resource { .. },
                ..
            } | Message::ResourcePrepared(_)
                | Message::Canvas(_)
        ) {
            self.resource_paint_only = false;
            self.geometry_dirty = true;
        }
        match message {
            Message::ResourcePrepared(prepared) => self.install_resource(*prepared)?,
            Message::RetryResource(key) => {
                if let Some(Container {
                    element:
                        Element::Image {
                            source: Some(source),
                            ..
                        },
                    ..
                }) = self.state.find_node(&key)
                {
                    self.schedule_resource(key, source.clone())?;
                }
            }
            Message::AbortRequest(id) => {
                self.abort_reads(&id);
                if let Some((active, cancel)) = &self.active_abort
                    && active.as_ref() == Some(&id)
                {
                    let _ = cancel.send(true);
                }
                let mut cancelled = Vec::new();
                self.pending.retain(|work| {
                    if let Work::Host {
                        completion: Completion::Request(request) | Completion::Read(request),
                        ..
                    } = work
                        && request.request_id.as_ref() == Some(&id)
                    {
                        cancelled.push(request.clone());
                        return false;
                    }
                    true
                });
                for request in cancelled {
                    self.http_event(&request, crate::actions::HttpPhase::Abort, None)?;
                    self.http_event(&request, crate::actions::HttpPhase::After, None)?;
                }
            }
            Message::ResourceContextChanged => {}
            Message::Shutdown => self.stopping = true,
            Message::Quit => {
                self.stopping = true;
                self.quitting = true;
                self.pending.clear();
                if let Some((_, cancel)) = &self.active_abort {
                    let _ = cancel.send(true);
                }
            }
            Message::InputFailed(error) => return Err(std::io::Error::other(error).into()),
            // Views apply to a copy of the document, so a rejected one leaves
            // the page as it was; the app keeps running rather than exiting
            Message::NavigationComplete { id, url, view } => {
                if let Err(e) = self.complete_navigation(id, url.clone(), view) {
                    log::error!("bmux: failed to show {url}: {e:?}");
                }
            }
            Message::View(view, target) => {
                if let Err(e) = self.apply_unsolicited(view, target.as_deref()) {
                    log::error!("bmux: failed to apply a pushed view: {e:?}");
                }
            }
            Message::Canvas(update) => {
                self.update_canvas(&update)?;
                self.paint_dirty = true;
            }
            Message::Emit(name, value) => {
                self.emit_named(&name, value.as_deref())?;
            }
            Message::Responsive(name, trigger) => {
                self.responsive.insert(name, trigger);
            }
            Message::UiState(key, value) => self.set_initial_ui_state(key, value),
            Message::ElementDefaults(defaults) => self.set_element_defaults(defaults),
            Message::Background(color) => self.background = color,
            Message::Advance => {
                let now = self.now_ms();
                let effects = self.actions.advance_readonly(self.state.root(), now)?;
                self.effects(effects)?;
            }
            Message::Completed {
                generation,
                work,
                result,
            } => {
                self.complete(generation, work, result)?;
            }
        }
        Ok(())
    }

    fn log_pointer_event(&self, mouse: bmux_tui::event::MouseEvent, phase: &str, success: bool) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let hit = self
            .committed_hit(i64::from(mouse.position.x), i64::from(mouse.position.y))
            .map(|node| node.key.as_str());
        log::debug!(
            "bmux pointer phase={phase} kind={:?} x={} y={} committed_generation={:?} current_generation={} hit={hit:?} pressed={:?} native_capture=unavailable success={success}",
            mouse.kind,
            mouse.position.x,
            mouse.position.y,
            self.committed.as_ref().map(|(generation, _)| *generation),
            self.state.generation(),
            self.pressed
        );
    }

    fn terminal(&mut self, event: &Event) -> Result<(), Error> {
        if let Event::Mouse(mouse) = event {
            self.log_pointer_event(*mouse, "before-controls", true);
        }
        let result = self.terminal_inner(event);
        if let Event::Mouse(mouse) = event {
            self.log_pointer_event(*mouse, "after-dispatch", result.is_ok());
        }
        result
    }

    fn admitted_control_event(&mut self, event: &Event) -> crate::controls::ControlOutcome {
        let inputs = &self.committed_inputs;
        let epochs = &self.node_epochs;
        let context = self.resource_context;
        let committed = self.committed.as_ref();
        let root = self.state.root();
        let rejected_selects: BTreeSet<_> = inputs
            .select_revisions
            .keys()
            .filter(|key| {
                !self
                    .controls
                    .select_revision_matches(key, &inputs.select_revisions)
            })
            .cloned()
            .collect();
        self.controls.event_admitted(event, |key| {
            !rejected_selects.contains(key)
                && Self::input_admitted(inputs, committed, epochs, context, key)
                && committed
                    .and_then(|(_, tree)| tree.get(key))
                    .is_some_and(|node| {
                        at_path(root, &node.path)
                            .is_some_and(|source| layout::node_key(source, &node.path) == key)
                    })
        })
    }

    #[allow(clippy::too_many_lines)]
    fn terminal_inner(&mut self, event: &Event) -> Result<(), Error> {
        self.resource_paint_only = false;
        if !matches!(event, Event::Mouse(mouse) if mouse.kind == MouseEventKind::Move) {
            self.geometry_dirty = true;
        }
        if !matches!(event, Event::Key(_)) {
            self.key_chord.clear();
        }
        self.pointer = match event {
            Event::Mouse(mouse) => Some((
                (f32::from(mouse.position.x) + 0.5) * 8.0,
                (f32::from(mouse.position.y) + 0.5) * 16.0,
            )),
            _ => None,
        };
        if let Event::Resize(size) = event {
            self.resize(*size);
            self.broadcast(&EventKind::Resize, None)?;
            // Resize is latest-only state: a full app callback queue must not block input.
            let _ = self
                .shared
                .on_resize
                .try_send((f32::from(size.width) * 8.0, f32::from(size.height) * 16.0));
        }
        self.revalidate_resource_context()?;
        if self
            .pressed
            .as_deref()
            .is_some_and(|key| !self.input_continuous(key))
        {
            self.pressed = None;
        }
        self.restore_committed_controls();
        if let Event::Key(key) = event {
            if key.modifiers.alt
                && !key.modifiers.ctrl
                && !key.modifiers.shift
                && !key.modifiers.super_key
                && !key.modifiers.meta
                && matches!(
                    key.key,
                    bmux_keyboard::KeyCode::Left | bmux_keyboard::KeyCode::Right
                )
            {
                // History is not part of source-target continuity. Preserve
                // its previous admission while a new document is unpresented.
                if self
                    .committed
                    .as_ref()
                    .is_some_and(|(generation, _)| *generation != self.state.generation())
                {
                    return Ok(());
                }
                log::debug!(
                    "bmux history chord forward={}",
                    key.key == bmux_keyboard::KeyCode::Right
                );
                return self.restore_history(key.key == bmux_keyboard::KeyCode::Right);
            }
            self.key_chord.clone_from(&key_chord(key));
            if let Some(focused) = self.controls.focused().map(str::to_owned) {
                self.dispatch_input(&focused, EventKind::KeyDown, Some(format!("{:?}", key.key)));
            }
        }
        if let Event::Mouse(mouse) = event
            && matches!(mouse.kind, MouseEventKind::Down(_))
        {
            let outside: Vec<_> = self
                .committed_inputs
                .nodes
                .keys()
                .filter(|key| self.input_continuous(key))
                .filter_map(|key| self.committed_node(key))
                .filter(|node| {
                    at_path(self.state.root(), &node.path)
                        .is_some_and(|source| accepts_event(source, &EventKind::ClickOutside))
                        && !node
                            .bounds
                            .contains(i64::from(mouse.position.x), i64::from(mouse.position.y))
                })
                .map(|node| node.key.clone())
                .collect();
            for key in outside {
                self.dispatch_input(&key, EventKind::ClickOutside, None);
            }
        }
        let result = self.admitted_control_event(event);
        if matches!(event, Event::Mouse(_)) && log::log_enabled!(log::Level::Debug) {
            log::debug!(
                "bmux pointer controls consumed={} redraw={} relayout={} control_events={}",
                result.consumed,
                result.redraw,
                result.relayout,
                result.events.len()
            );
        }
        // A repaint alone (hover) keeps the committed layout; see `prepare_inner`
        self.geometry_dirty |= result.relayout || !result.events.is_empty();
        self.paint_dirty |= result.redraw;
        // Revalidate each native outcome immediately before dispatch; earlier
        // outcomes may have changed the source/owner of subsequent events.
        self.control_events_admitted(result.events, true)?;
        if result.consumed {
            return Ok(());
        }
        if let Event::Mouse(mouse) = event {
            self.pointer(*mouse)?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_rounded_corner_tiles(
    graphics: &mut GraphicsStore,
    namespace: &str,
    default_bg: [u8; 4],
    cell_pixels: (f64, f64),
    node: &layout::ResolvedNode,
    occluders: &[(usize, &[usize], layout::CellRect)],
    occupied: &[(usize, layout::CellRect)],
    out: &mut Vec<bmux_tui::image::ImagePlacement>,
) -> Vec<layout::CellRect> {
    if node.bounds.width < 2 || node.bounds.height == 0 {
        return Vec::new();
    }
    let Some(fill) = node.style.style.bg.and_then(color_to_rgba) else {
        return Vec::new();
    };
    let parent = node
        .decoration
        .parent_bg
        .and_then(color_to_rgba)
        .unwrap_or(default_bg);
    let border = node
        .decoration
        .border
        .first_color()
        .and_then(color_to_rgba)
        .map(|color| (color, node.decoration.border.max_width_px()));
    if fill == parent && border.is_none() {
        return Vec::new();
    }
    let radii = node.decoration.radius.as_array();
    let tiles = rounded_perimeter_tile_rects(
        node.bounds,
        radii,
        border.is_some(),
        node.paint_order,
        occupied,
    );
    if tiles.is_empty() {
        return Vec::new();
    }
    let (max_cols, max_rows) = perimeter_inset_limits(node.bounds, &tiles);
    let inscribed_aspect = node
        .decoration
        .aspect_ratio
        .map(|(w, h)| (f64::from(w) / f64::from(h), max_cols, max_rows));
    let placement_key = format!("{namespace}:z-rounded:{}", node.key);
    let box_rect = node.bounds.terminal();
    let clip_rect = node.clip.terminal();
    let mut covered = Vec::new();
    for tile in tiles {
        let visible_regions =
            subtract_non_descendant_occluders(tile.intersection(node.clip), node, occluders);
        for region in visible_regions {
            let tile_rect = tile.terminal();
            let region_rect = region.terminal();
            let fragment_index = covered.len();
            let key = if fragment_index == 0 {
                placement_key.clone()
            } else {
                format!("{placement_key}:fragment:{fragment_index}")
            };
            if let Ok(Some(mut placement)) = graphics.rounded_corner_tile_placement(
                &key,
                box_rect,
                tile_rect,
                clip_rect,
                cell_pixels,
                fill,
                None,
                border,
                radii,
                inscribed_aspect,
            ) {
                placement.destination = region_rect;
                placement.clip = region_rect;
                out.push(placement);
                covered.push(region);
            }
        }
    }
    covered
}

fn cell_covered_by_any(x: i64, y: i64, tiles: &[layout::CellRect]) -> bool {
    tiles
        .iter()
        .any(|tile| x >= tile.x && x < tile.right() && y >= tile.y && y < tile.bottom())
}

/// Returns `(max_h_inset_cells, max_v_inset_cells)` — how many full columns on
/// BOTH left and right edges, and how many full rows on BOTH top and bottom
/// edges, are completely covered by emitted Kitty tiles.
///
/// Insetting a rounded shape along an axis is seamless up to this thickness
/// without ever exposing uncovered interior cells filled to the outer boundary.
fn perimeter_inset_limits(bounds: layout::CellRect, tiles: &[layout::CellRect]) -> (u16, u16) {
    if bounds.width == 0 || bounds.height == 0 {
        return (0, 0);
    }
    let max_cols = usize::try_from(bounds.width.div_ceil(2)).unwrap_or(0);
    let mut h_cells = 0u16;
    for offset in 0..max_cols {
        let dx = i64::try_from(offset).unwrap_or(0);
        let left_x = bounds.x + dx;
        let right_x = bounds.right() - 1 - dx;
        let ok = (bounds.y..bounds.bottom()).all(|y| {
            cell_covered_by_any(left_x, y, tiles) && cell_covered_by_any(right_x, y, tiles)
        });
        if ok {
            h_cells = h_cells.saturating_add(1);
        } else {
            break;
        }
    }
    let max_rows = usize::try_from(bounds.height.div_ceil(2)).unwrap_or(0);
    let mut v_cells = 0u16;
    for offset in 0..max_rows {
        let dy = i64::try_from(offset).unwrap_or(0);
        let top_y = bounds.y + dy;
        let bottom_y = bounds.bottom() - 1 - dy;
        let ok = (bounds.x..bounds.right()).all(|x| {
            cell_covered_by_any(x, top_y, tiles) && cell_covered_by_any(x, bottom_y, tiles)
        });
        if ok {
            v_cells = v_cells.saturating_add(1);
        } else {
            break;
        }
    }
    (h_cells, v_cells)
}

const fn color_to_rgba(color: bmux_tui::style::Color) -> Option<[u8; 4]> {
    match color {
        bmux_tui::style::Color::Rgb(r, g, b) => Some([r, g, b, 255]),
        bmux_tui::style::Color::Black => Some([0, 0, 0, 255]),
        bmux_tui::style::Color::White => Some([255, 255, 255, 255]),
        _ => None,
    }
}

fn plain_button_text(node: &Container) -> String {
    let mut out = match &node.element {
        Element::Text { value } | Element::Raw { value } => value.clone(),
        _ => String::new(),
    };
    for child in &node.children {
        out.push_str(&plain_button_text(child));
    }
    out
}

fn collect_occupied_content_rects(
    nodes: &[layout::ResolvedNode],
    root: &Container,
) -> Vec<(usize, layout::CellRect)> {
    let mut occupied = Vec::new();
    let mut push_clipped = |paint_order: usize, rect: layout::CellRect, clip: layout::CellRect| {
        let visible = rect.intersection(clip);
        if visible.width > 0 && visible.height > 0 {
            occupied.push((paint_order, visible));
        }
    };
    for node in nodes {
        if !node.visible {
            continue;
        }
        for fragment in &node.text {
            if fragment.visible {
                push_clipped(node.paint_order, fragment.bounds, node.clip);
            }
        }
        let Some(source) = at_path(root, &node.path) else {
            continue;
        };
        match &source.element {
            Element::Image { .. }
            | Element::Canvas
            | Element::Input { .. }
            | Element::Textarea { .. }
            | Element::Select { .. } => {
                push_clipped(node.paint_order, node.content_bounds, node.clip);
            }
            Element::Button { .. } if !layout::composite_button(source) => {
                if layout::styled_box(source) {
                    let label = plain_button_text(source);
                    let label_w =
                        u64::try_from(unicode_width::UnicodeWidthStr::width(label.as_str()))
                            .unwrap_or(node.content_bounds.width)
                            .min(node.content_bounds.width);
                    if label_w > 0 && node.content_bounds.height > 0 {
                        let offset_x = node.content_bounds.width.saturating_sub(label_w) / 2;
                        let offset_y = node.content_bounds.height / 2;
                        push_clipped(
                            node.paint_order,
                            layout::CellRect::new(
                                node.content_bounds.x + i64::try_from(offset_x).unwrap_or(0),
                                node.content_bounds.y + i64::try_from(offset_y).unwrap_or(0),
                                label_w,
                                1,
                            ),
                            node.clip,
                        );
                    }
                } else {
                    push_clipped(node.paint_order, node.content_bounds, node.clip);
                }
            }
            _ => {}
        }
    }
    occupied
}

fn rect_overlaps_any(
    rect: layout::CellRect,
    node_paint_order: usize,
    occupied: &[(usize, layout::CellRect)],
) -> bool {
    occupied.iter().any(|(order, other)| {
        if *order < node_paint_order {
            return false;
        }
        let overlap = rect.intersection(*other);
        overlap.width > 0 && overlap.height > 0
    })
}

fn expand_perimeter_strips(
    bounds: layout::CellRect,
    node_paint_order: usize,
    occupied: &[(usize, layout::CellRect)],
    tiles: &mut Vec<layout::CellRect>,
) {
    let expand = bounds.width <= 32 && bounds.height <= 16;
    let max_rows = if expand { bounds.height } else { 1 };
    let max_cols = if expand { bounds.width } else { 1 };
    let mut top_h = 0u64;
    while top_h < max_rows {
        let row = layout::CellRect::new(
            bounds.x,
            bounds.y + i64::try_from(top_h).unwrap_or(0),
            bounds.width,
            1,
        );
        if rect_overlaps_any(row, node_paint_order, occupied) {
            break;
        }
        top_h += 1;
    }
    let mut bot_h = 0u64;
    while bot_h < max_rows && top_h + bot_h < bounds.height {
        let row = layout::CellRect::new(
            bounds.x,
            bounds.bottom() - 1 - i64::try_from(bot_h).unwrap_or(0),
            bounds.width,
            1,
        );
        if rect_overlaps_any(row, node_paint_order, occupied) {
            break;
        }
        bot_h += 1;
    }
    if top_h > 0 {
        tiles.push(layout::CellRect::new(
            bounds.x,
            bounds.y,
            bounds.width,
            top_h,
        ));
    }
    if bot_h > 0 {
        tiles.push(layout::CellRect::new(
            bounds.x,
            bounds.bottom() - i64::try_from(bot_h).unwrap_or(0),
            bounds.width,
            bot_h,
        ));
    }
    let mid_h = bounds.height.saturating_sub(top_h + bot_h);
    if mid_h == 0 {
        return;
    }
    let mid_y = bounds.y + i64::try_from(top_h).unwrap_or(0);
    let mut left_w = 0u64;
    while left_w < max_cols {
        let col = layout::CellRect::new(
            bounds.x + i64::try_from(left_w).unwrap_or(0),
            mid_y,
            1,
            mid_h,
        );
        if rect_overlaps_any(col, node_paint_order, occupied) {
            break;
        }
        left_w += 1;
    }
    let mut right_w = 0u64;
    while right_w < max_cols && left_w + right_w < bounds.width {
        let col = layout::CellRect::new(
            bounds.right() - 1 - i64::try_from(right_w).unwrap_or(0),
            mid_y,
            1,
            mid_h,
        );
        if rect_overlaps_any(col, node_paint_order, occupied) {
            break;
        }
        right_w += 1;
    }
    if left_w > 0 {
        tiles.push(layout::CellRect::new(bounds.x, mid_y, left_w, mid_h));
    }
    if right_w > 0 {
        tiles.push(layout::CellRect::new(
            bounds.right() - i64::try_from(right_w).unwrap_or(0),
            mid_y,
            right_w,
            mid_h,
        ));
    }
}

fn rounded_perimeter_tile_rects(
    bounds: layout::CellRect,
    radii: [u16; 4],
    has_border: bool,
    node_paint_order: usize,
    occupied: &[(usize, layout::CellRect)],
) -> Vec<layout::CellRect> {
    let mut tiles = Vec::new();
    if bounds.width < 2 || bounds.height == 0 {
        return tiles;
    }
    if bounds.height == 1 {
        if radii[0] > 0 || radii[3] > 0 || has_border {
            let left = layout::CellRect::new(bounds.x, bounds.y, 1, 1);
            if !rect_overlaps_any(left, node_paint_order, occupied) {
                tiles.push(left);
            }
        }
        if radii[1] > 0 || radii[2] > 0 || has_border {
            let right = layout::CellRect::new(bounds.right() - 1, bounds.y, 1, 1);
            if !rect_overlaps_any(right, node_paint_order, occupied) {
                tiles.push(right);
            }
        }
        return tiles;
    }
    let max_radius = radii.iter().copied().max().unwrap_or(0);
    // Bordered boxes and large-radius circles/pills (e.g. `border-radius=100%`)
    // need full perimeter strips (top, bottom, left, right) so the curve and
    // stroke stay continuous around the entire box without covering interior text.
    if has_border || max_radius > 16 {
        expand_perimeter_strips(bounds, node_paint_order, occupied, &mut tiles);
        if !tiles.is_empty() {
            return tiles;
        }
    }
    let max_cols = (bounds.width / 2).min(2);
    let max_rows = (bounds.height / 2).min(2);
    let corner_specs = [
        (radii[0], false, false),
        (radii[1], true, false),
        (radii[2], true, true),
        (radii[3], false, true),
    ];
    for (radius, is_right, is_bottom) in corner_specs {
        if radius == 0 {
            continue;
        }
        let desired_w = u64::from(radius.div_ceil(8)).clamp(1, max_cols);
        let desired_h = u64::from(radius.div_ceil(16)).clamp(1, max_rows);
        let make_rect = |cw: u64, ch: u64| {
            let x = if is_right {
                bounds.right() - i64::try_from(cw).unwrap_or(1)
            } else {
                bounds.x
            };
            let y = if is_bottom {
                bounds.bottom() - i64::try_from(ch).unwrap_or(1)
            } else {
                bounds.y
            };
            layout::CellRect::new(x, y, cw, ch)
        };
        let primary = make_rect(desired_w, desired_h);
        if !rect_overlaps_any(primary, node_paint_order, occupied) {
            tiles.push(primary);
        } else if desired_w > 1 || desired_h > 1 {
            let fallback = make_rect(1, 1);
            if !rect_overlaps_any(fallback, node_paint_order, occupied) {
                tiles.push(fallback);
            }
        }
    }
    tiles
}

fn subtract_non_descendant_occluders(
    initial: layout::CellRect,
    node: &layout::ResolvedNode,
    occluders: &[(usize, &[usize], layout::CellRect)],
) -> Vec<layout::CellRect> {
    let mut regions = vec![initial];
    for &(order, path, cover) in occluders {
        if order <= node.paint_order || path.starts_with(&node.path) {
            continue;
        }
        let mut next = Vec::new();
        for region in regions {
            let overlap = region.intersection(cover);
            if overlap.width == 0 || overlap.height == 0 {
                next.push(region);
                continue;
            }
            for piece in [
                layout::CellRect::new(
                    region.x,
                    region.y,
                    region.width,
                    overlap.y.abs_diff(region.y),
                ),
                layout::CellRect::new(
                    region.x,
                    overlap.bottom(),
                    region.width,
                    region.bottom().abs_diff(overlap.bottom()),
                ),
                layout::CellRect::new(
                    region.x,
                    overlap.y,
                    overlap.x.abs_diff(region.x),
                    overlap.height,
                ),
                layout::CellRect::new(
                    overlap.right(),
                    overlap.y,
                    region.right().abs_diff(overlap.right()),
                    overlap.height,
                ),
            ] {
                if piece.width > 0 && piece.height > 0 {
                    next.push(piece);
                }
            }
            if next.len() > 64 {
                return Vec::new();
            }
        }
        regions = next;
        if regions.is_empty() {
            break;
        }
    }
    regions
}

// Unrepresentable allocations must not be refitted from a truncated rectangle.
// Subtract later cell backgrounds from native image placements. Retain the full
// allocation on every piece so clipping never rescales or shifts the artwork.
fn image_visible_regions(
    occluders: &[(usize, &[usize], layout::CellRect)],
    image: &layout::ResolvedNode,
) -> Vec<layout::CellRect> {
    let mut regions = vec![image.content_bounds.intersection(image.clip)];
    for &(order, _, cover) in occluders {
        if order <= image.paint_order {
            continue;
        }
        let mut next = Vec::new();
        for region in regions {
            let overlap = region.intersection(cover);
            if overlap.width == 0 || overlap.height == 0 {
                next.push(region);
                continue;
            }
            for piece in [
                layout::CellRect::new(
                    region.x,
                    region.y,
                    region.width,
                    overlap.y.abs_diff(region.y),
                ),
                layout::CellRect::new(
                    region.x,
                    overlap.bottom(),
                    region.width,
                    region.bottom().abs_diff(overlap.bottom()),
                ),
                layout::CellRect::new(
                    region.x,
                    overlap.y,
                    overlap.x.abs_diff(region.x),
                    overlap.height,
                ),
                layout::CellRect::new(
                    overlap.right(),
                    overlap.y,
                    region.right().abs_diff(overlap.right()),
                    overlap.height,
                ),
            ] {
                if piece.width > 0 && piece.height > 0 {
                    next.push(piece);
                }
            }
            // Bound pathological overlay fragmentation; hide rather than leak
            // artwork through an opaque foreground when the budget is exhausted.
            if next.len() > 64 {
                return Vec::new();
            }
        }
        regions = next;
        if regions.is_empty() {
            break;
        }
    }
    regions
}

fn image_allocation(bounds: layout::CellRect) -> Option<bmux_tui::image::ImageBounds> {
    Some(bmux_tui::image::ImageBounds {
        x: i32::try_from(bounds.x).ok()?,
        y: i32::try_from(bounds.y).ok()?,
        width: u16::try_from(bounds.width).ok()?,
        height: u16::try_from(bounds.height).ok()?,
    })
}

#[cfg(test)]
thread_local! {
    static LEAF_MEASUREMENTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    // Scheduling calls and resident-source retain predicates, across update/prepare.
    static RESOURCE_SCAN_WORK: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
    static HISTORY_APPLY_WORK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_resource_scan(calls: usize, predicates: usize) {
    RESOURCE_SCAN_WORK.with(|work| {
        let previous = work.get();
        work.set((previous.0 + calls, previous.1 + predicates));
    });
}

/// Whether replacing `node` with an identical copy has no effect: it has no
/// actions or route, and is plain content, holding no state of its own.
/// Anything else, including elements added later, restarts its lifecycle.
const fn has_no_lifecycle(node: &Container) -> bool {
    node.actions.is_empty()
        && node.route.is_none()
        && matches!(
            node.element,
            Element::Div
                | Element::Raw { .. }
                | Element::Text { .. }
                | Element::Span
                | Element::Heading { .. }
                | Element::Aside
                | Element::Main
                | Element::Header
                | Element::Footer
                | Element::Section
                | Element::UnorderedList
                | Element::OrderedList
                | Element::ListItem
                | Element::Table
                | Element::THead
                | Element::TBody
                | Element::TR
                | Element::TD { .. }
                | Element::TH { .. }
        )
}

impl BmuxProgram {
    /// Notes what `event` means for reusing earlier work: whether the
    /// committed geometry can scroll, and whether the last layout's
    /// measurements still hold. Returns whether a scroll's resource is pending.
    fn observe_event(&mut self, event: &RuntimeEvent<Message>) -> bool {
        if !keeps_measurements(event) {
            self.layout_base_inputs = None;
        }
        let pending_scroll_resource = self.scroll_reuse && self.pending_scroll_resource(event);
        let scroll = matches!(
            event,
            RuntimeEvent::Terminal(Event::Mouse(mouse)) if matches!(
                mouse.kind,
                MouseEventKind::ScrollUp
                    | MouseEventKind::ScrollDown
                    | MouseEventKind::ScrollLeft
                    | MouseEventKind::ScrollRight
            )
        );
        self.scroll_reuse = !self.geometry_dirty && scroll;
        if scroll {
            log::debug!(
                "bmux scroll intent reuse={} geometry_dirty={}",
                self.scroll_reuse,
                self.geometry_dirty
            );
        }
        pending_scroll_resource
    }
}

/// Whether `event` leaves everything layout measures, apart from the
/// document, as it was: control values and focus, and images. Changes to the
/// document are found by comparing it with the last one laid out.
const fn keeps_measurements(event: &RuntimeEvent<Message>) -> bool {
    match event {
        RuntimeEvent::Terminal(Event::Mouse(mouse)) => matches!(
            mouse.kind,
            MouseEventKind::Move
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        RuntimeEvent::Terminal(_) => false,
        RuntimeEvent::Timer(_) => true,
        RuntimeEvent::Message(message) => matches!(
            message,
            Message::View(..)
                | Message::NavigationComplete { .. }
                | Message::Canvas(_)
                | Message::Emit(..)
                | Message::Responsive(..)
                | Message::UiState(..)
                | Message::ElementDefaults(_)
                | Message::Background(_)
                | Message::Advance
                | Message::AbortRequest(_)
                | Message::Completed {
                    work: Completion::Request(_) | Completion::Read(_) | Completion::Other,
                    ..
                }
        ),
    }
}

/// Whether `event` can change the page's geometry. Merely crossing a hit
/// region is not a document mutation: hover actions and native controls mark
/// geometry dirty when they actually change it. New canvas pixels only need
/// painting.
fn may_change_geometry(event: &RuntimeEvent<Message>) -> bool {
    !matches!(
        event,
        RuntimeEvent::Terminal(Event::Mouse(mouse)) if mouse.kind == MouseEventKind::Move
    ) && !matches!(event, RuntimeEvent::Message(Message::Canvas(_)))
}

/// Where an element scrolled into view ends up in its scrolling ancestors.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RevealAlign {
    /// As little scrolling as shows it: focus moving through a page.
    Nearest,
    /// Its top at their top, as far as they scroll: an action scrolling it
    /// into view, like a browser's `scrollIntoView()`.
    Start,
}

impl Program for BmuxProgram {
    type Message = Message;
    type Error = Error;

    fn update(&mut self, event: RuntimeEvent<Message>) -> Result<Update<Message>, Error> {
        let pending_scroll_resource = self.observe_event(&event);
        self.resource_paint_only = false;
        let context_wake = matches!(
            &event,
            RuntimeEvent::Message(Message::ResourceContextChanged)
        );
        if context_wake && self.stopping {
            return Ok(self.drive(Update::none()));
        }
        let previous_context = self.resource_context;
        self.revalidate_resource_context()?;
        if self.geometry_dirty {
            self.scroll_reuse = false;
        }
        if context_wake {
            // A normal update may have already observed the epoch before this
            // queued wake arrived. Do not repaint redundantly in that case.
            return Ok(self.drive(if previous_context == self.resource_context {
                Update::none()
            } else {
                Update::redraw()
            }));
        }
        if matches!(&event, RuntimeEvent::Message(Message::Quit)) {
            self.message(Message::Quit)?;
            return Ok(self.drive(Update::none()));
        }
        if matches!(
            &event,
            RuntimeEvent::Message(
                Message::Completed {
                    work: Completion::Resource { .. },
                    ..
                } | Message::ResourcePrepared(_)
                    | Message::Advance
            )
        ) {
            self.resource_paint_only = matches!(
                &event,
                RuntimeEvent::Message(
                    Message::Completed {
                        work: Completion::Resource { .. },
                        ..
                    } | Message::ResourcePrepared(_)
                )
            );
            self.complete_paint_event(
                event,
                pending_scroll_resource && previous_context == self.resource_context,
            )?;
            return Ok(self.drive(Update::redraw()));
        }
        let pointer_move = matches!(
            &event,
            RuntimeEvent::Terminal(Event::Mouse(mouse)) if mouse.kind == MouseEventKind::Move
        );
        self.geometry_dirty |= may_change_geometry(&event);
        self.styles_changed = false;
        let generation_before = self.state.generation();
        match event {
            RuntimeEvent::Terminal(event) => self.terminal(&event)?,
            RuntimeEvent::Timer(_) => {
                let now = self.now_ms();
                let effects = self.actions.advance_readonly(self.state.root(), now)?;
                self.effects(effects)?;
            }
            RuntimeEvent::Message(message) => self.message(message)?,
        }
        if generation_before == self.state.generation() && self.styles_changed {
            self.state.mark_changed()?;
            self.actions.reconcile_removed(
                self.state.root(),
                self.state.generation(),
                &BTreeSet::new(),
            )?;
        }
        Ok(self.drive(if pointer_move && !self.needs_presentation() {
            Update::none()
        } else {
            Update::redraw()
        }))
    }

    fn presentation_committed(
        &mut self,
        _report: bmux_tui_runtime::PresentReport,
    ) -> Update<Message> {
        // Scrolling an element into view moved the page it was laid out in
        let update = if std::mem::take(&mut self.scroll_revealed) {
            Update::redraw()
        } else {
            Update::none()
        };
        self.drive(update)
    }
}

// Generic clock/notification boundaries make the observer deterministic in tests
// without adding a timer-testing feature or exposing credentials to the worker.
async fn observe_resource_context<Wait, Tick, Notify, Sent>(
    context: Arc<dyn Fn() -> u64 + Send + Sync>,
    mut observed: u64,
    mut wait: Wait,
    mut notify: Notify,
) where
    Wait: FnMut() -> Tick,
    Tick: std::future::Future<Output = ()>,
    Notify: FnMut() -> Sent,
    Sent: std::future::Future<Output = bool>,
{
    loop {
        wait().await;
        let current = context();
        if current != observed {
            if !notify().await {
                return;
            }
            observed = current;
        }
    }
}

const fn work_class(work: &Work) -> &'static str {
    match work {
        Work::Resource { .. } => "resource",
        Work::Host {
            completion: Completion::Request(_) | Completion::Read(_),
            ..
        } => "http",
        Work::Host {
            completion: Completion::File { .. },
            ..
        } => "file",
        Work::Host { .. } => "host-other",
        Work::Custom(..) => "custom",
        Work::Navigate(_) => "navigation",
    }
}

fn work_correlation(work: &Work, current_generation: u64) -> (u64, Completion) {
    match work {
        Work::Resource {
            key,
            source,
            generation,
        } => (
            *generation,
            Completion::Resource {
                key: key.clone(),
                source: source.clone(),
            },
        ),
        Work::Host {
            completion,
            generation,
            ..
        } => (*generation, completion.clone()),
        _ => (current_generation, Completion::Other),
    }
}

fn character_key(character: char) -> Option<hyperchad_actions::Key> {
    use hyperchad_actions::Key as K;

    let letter = character.to_ascii_uppercase();
    let names = [
        K::A,
        K::B,
        K::C,
        K::D,
        K::E,
        K::F,
        K::G,
        K::H,
        K::I,
        K::J,
        K::K,
        K::L,
        K::M,
        K::N,
        K::O,
        K::P,
        K::Q,
        K::R,
        K::S,
        K::T,
        K::U,
        K::V,
        K::W,
        K::X,
        K::Y,
        K::Z,
    ];
    if letter.is_ascii_uppercase() {
        names.get((letter as u8 - b'A') as usize).cloned()
    } else if letter.is_ascii_digit() {
        [
            K::Key0,
            K::Key1,
            K::Key2,
            K::Key3,
            K::Key4,
            K::Key5,
            K::Key6,
            K::Key7,
            K::Key8,
            K::Key9,
        ]
        .get((letter as u8 - b'0') as usize)
        .cloned()
    } else {
        None
    }
}

fn key_chord(stroke: &bmux_keyboard::KeyStroke) -> Vec<hyperchad_actions::Key> {
    use bmux_keyboard::KeyCode as C;
    use hyperchad_actions::Key as K;
    let mut keys = Vec::new();
    if stroke.modifiers.ctrl {
        keys.push(K::Control);
    }
    if stroke.modifiers.alt {
        keys.push(K::Alt);
    }
    if stroke.modifiers.shift {
        keys.push(K::Shift);
    }
    if stroke.modifiers.super_key || stroke.modifiers.meta {
        keys.push(K::Meta);
    }
    let key = match stroke.key {
        C::Escape => Some(K::Escape),
        C::Enter => Some(K::Enter),
        C::Tab => Some(K::Tab),
        C::Backspace => Some(K::Backspace),
        C::Delete => Some(K::Delete),
        C::Insert => Some(K::Insert),
        C::Up => Some(K::ArrowUp),
        C::Down => Some(K::ArrowDown),
        C::Left => Some(K::ArrowLeft),
        C::Right => Some(K::ArrowRight),
        C::Home => Some(K::Home),
        C::End => Some(K::End),
        C::PageUp => Some(K::PageUp),
        C::PageDown => Some(K::PageDown),
        C::Char(character) => character_key(character),
        C::F(number) => [
            K::F1,
            K::F2,
            K::F3,
            K::F4,
            K::F5,
            K::F6,
            K::F7,
            K::F8,
            K::F9,
            K::F10,
            K::F11,
            K::F12,
        ]
        .get(usize::from(number.saturating_sub(1)))
        .cloned(),
        C::Space => None,
    };
    if let Some(key) = key {
        keys.push(key);
    }
    keys
}

// Keep the action engine authoritative for defaults, named registrations and
// HTTP phases. Only prune built-in events whose handler/default admission can
// be decided without constructing a transactional action context.
// Pointer hit-testing returns the deepest painted node, not necessarily an interactive
// element. Resolve clicks to their nearest owner, without letting a nested playback
// button also activate the enclosing album link.
fn event_target_path(root: &Container, path: &[usize], kind: &EventKind) -> Option<Vec<usize>> {
    if !matches!(kind, EventKind::Click) {
        return Some(path.to_vec());
    }
    (0..=path.len()).rev().find_map(|len| {
        let candidate = &path[..len];
        let node = at_path(root, candidate)?;
        (node.route.is_some()
            || node.actions.iter().any(|action| {
                !matches!(action.trigger, hyperchad_actions::ActionTrigger::Event(_))
                    && hyperchad_actions::handler::should_trigger_action(&action.trigger, "click")
            })
            || matches!(
                node.element,
                Element::Anchor { href: Some(_), .. }
                    | Element::Button { .. }
                    | Element::Input { .. }
                    | Element::Textarea { .. }
            ))
        .then(|| candidate.to_vec())
    })
}

fn log_action_dispatch(key: &str, kind: &EventKind) {
    // Never format event payloads: named events may contain application data.
    let name = match kind {
        EventKind::Click => "Click",
        EventKind::ClickOutside => "ClickOutside",
        EventKind::MouseDown => "MouseDown",
        EventKind::KeyDown => "KeyDown",
        EventKind::Hover => "Hover",
        EventKind::Change => "Change",
        EventKind::Resize => "Resize",
        EventKind::Immediate => "Immediate",
        EventKind::Named(_) => "Named",
        EventKind::Http(_) => "Http",
        EventKind::Submit => "Submit",
        EventKind::Reset => "Reset",
    };
    log::debug!("bmux action dispatch key={key:?} kind={name}");
}

fn accepts_event(node: &Container, kind: &EventKind) -> bool {
    use hyperchad_actions::{ActionTrigger, handler::should_trigger_action};
    let name = match kind {
        EventKind::ClickOutside => "click_outside",
        EventKind::Immediate => "immediate",
        EventKind::Resize => "resize",
        EventKind::Hover => "hover",
        EventKind::MouseDown => "mouse_down",
        EventKind::KeyDown => "key_down",
        _ => return true,
    };
    if node.actions.iter().any(|action| {
        !matches!(action.trigger, ActionTrigger::Event(_))
            && should_trigger_action(&action.trigger, name)
    }) {
        return true;
    }
    if matches!(kind, EventKind::Immediate) {
        return crate::actions::has_load_route(node);
    }
    if matches!(kind, EventKind::Resize) {
        return node.route.as_ref().is_some_and(|route| {
            use hyperchad_transformer_models::Route;
            let trigger = match route {
                Route::Get { trigger, .. }
                | Route::Post { trigger, .. }
                | Route::Put { trigger, .. }
                | Route::Delete { trigger, .. }
                | Route::Patch { trigger, .. } => trigger,
            };
            trigger.as_deref() == Some("resize")
        });
    }
    false
}

/// Resolves the document's breakpoint and UI-state overrides for a viewport
/// of `viewport` cells, each 8 by 16 CSS pixels.
fn resolve_overrides(
    root: &mut Container,
    triggers: &BTreeMap<String, ResponsiveTrigger>,
    ui_state: &BTreeMap<String, String>,
    viewport: Size,
) {
    root.resolve_overrides(&hyperchad_transformer::OverrideEnv {
        triggers,
        width: f32::from(viewport.width) * 8.0,
        height: f32::from(viewport.height) * 16.0,
        ui_state,
    });
}

static NEXT_SURFACE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn at_path<'a>(mut root: &'a Container, path: &[usize]) -> Option<&'a Container> {
    for &index in path {
        root = root.children.get(index)?;
    }
    Some(root)
}

fn visit(root: &Container, path: &mut Vec<usize>, callback: &mut impl FnMut(&Container, &[usize])) {
    callback(root, path);
    for (index, child) in root.children.iter().enumerate() {
        path.push(index);
        visit(child, path, callback);
        path.pop();
    }
}

/// The action engine's limits for documents `config` admits: every document
/// the renderer shows, the engine can index, so its actions can run.
fn action_limits(config: &BmuxConfig) -> ActionLimits {
    let defaults = ActionLimits::default();
    ActionLimits {
        max_nodes: defaults.max_nodes.max(config.max_nodes),
        max_depth: defaults.max_depth.max(config.max_depth),
        ..defaults
    }
}

/// Validate document admission before queueing a potentially large transaction.
///
/// # Errors
/// * Returns an error for excessive node count, nesting or text/source bytes.
pub fn validate_view(view: &View, config: &BmuxConfig) -> Result<(), Error> {
    crate::admission::validate_view(view, config)
}

#[cfg(test)]
mod placeholder_tests;

#[cfg(test)]
mod runtime_regressions {
    use super::*;

    #[test]
    fn nested_album_cover_click_navigates_but_playback_button_does_not() {
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    element: Element::Anchor {
                        href: Some("/albums?albumId=42".into()),
                        target: None,
                    },
                    children: vec![Container {
                        children: vec![
                            Container {
                                str_id: Some("cover".into()),
                                element: Element::Image {
                                    source: Some("/cover.png".into()),
                                    alt: None,
                                    fit: None,
                                    source_set: None,
                                    sizes: None,
                                    loading: None,
                                    placeholder: None,
                                },
                                ..Default::default()
                            },
                            Container {
                                element: Element::Button {
                                    r#type: Some("button".into()),
                                },
                                children: vec![Container {
                                    str_id: Some("play-icon".into()),
                                    ..Default::default()
                                }],
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program
            .dispatch("play-icon", EventKind::Click, None)
            .unwrap();
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Navigate(_)))
        );
        program.dispatch("cover", EventKind::Click, None).unwrap();
        assert!(
            program
                .pending
                .iter()
                .any(|work| { matches!(work, Work::Navigate(url) if url == "/albums?albumId=42") })
        );
    }

    #[test]
    fn canvas_updates_repaint_without_layout() {
        use hyperchad_renderer::canvas::CanvasAction;
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![Container {
                        str_id: Some("visualization".into()),
                        element: Element::Canvas,
                        width: Some(hyperchad_transformer::Number::Integer(80)),
                        height: Some(hyperchad_transformer::Number::Integer(32)),
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        let update = || {
            Message::Canvas(CanvasUpdate {
                target: "visualization".into(),
                canvas_actions: vec![CanvasAction::Clear],
            })
        };
        // The first update creates the canvas's surface
        program.message(update()).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();

        for _ in 0..3 {
            program.update(RuntimeEvent::Message(update())).unwrap();
            assert!(!program.geometry_dirty);
            program.prepare().unwrap();
            assert_eq!(program.performance.full_layouts, 0);
            program.commit_prepared();
        }
    }

    #[test]
    fn late_visualization_after_removal_or_zero_size_does_not_crash() {
        use hyperchad_renderer::canvas::CanvasAction;
        let mut program = program();
        let update = || {
            Message::Canvas(CanvasUpdate {
                target: "visualization".into(),
                canvas_actions: vec![CanvasAction::Clear],
            })
        };
        // A live connection can deliver a clear before the corresponding view.
        program.message(update()).unwrap();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("visualization".into()),
                    element: Element::Canvas,
                    width: Some(hyperchad_transformer::Number::Integer(0)),
                    height: Some(hyperchad_transformer::Number::Integer(0)),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.message(update()).unwrap();
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        program.message(update()).unwrap();
    }

    #[test]
    fn canvas_resize_surface_matches_resolved_dimensions_and_preserves_failed_prepare() {
        use hyperchad_renderer::canvas::CanvasAction;
        use hyperchad_transformer::Number;
        let mut program = program();
        program.resize(Size::new(40, 20));
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("plot".into()),
                    element: Element::Canvas,
                    width: Some(Number::IntegerPercent(100)),
                    height: Some(Number::Integer(35)),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        assert_eq!(
            program.graphics.rgba("plot").map(|(w, h, _)| (w, h)),
            Some((320, 32))
        );
        program.resize(Size::new(80, 20));
        program
            .update_canvas(&CanvasUpdate {
                target: "plot".into(),
                canvas_actions: vec![CanvasAction::Clear],
            })
            .unwrap();
        assert_eq!(
            program.graphics.rgba("plot").map(|(w, h, _)| (w, h)),
            Some((640, 32))
        );
        program.prepare().unwrap();
        program.commit_prepared();
        let pixels = program.graphics.rgba("plot").unwrap().2.to_vec();
        let committed = program
            .committed
            .as_ref()
            .unwrap()
            .1
            .get("plot")
            .unwrap()
            .bounds;
        program.resize(Size::new(600, 20)); // 4800px exceeds the resource dimension limit.
        assert!(program.prepare().is_err());
        assert_eq!(
            program.graphics.rgba("plot").map(|(w, h, _)| (w, h)),
            Some((640, 32))
        );
        assert_eq!(program.graphics.rgba("plot").unwrap().2, pixels);
        assert_eq!(
            program
                .committed
                .as_ref()
                .unwrap()
                .1
                .get("plot")
                .unwrap()
                .bounds,
            committed
        );
        assert!(program.candidate.is_none());
        program.resize(Size::new(20, 20));
        program.prepare().unwrap();
        assert_eq!(
            program.graphics.rgba("plot").map(|(w, h, _)| (w, h)),
            Some((160, 32))
        );
    }

    #[test]
    fn evicted_live_canvas_is_recreated_before_update() {
        use hyperchad_renderer::canvas::CanvasAction;
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("visualization".into()),
                    element: Element::Canvas,
                    width: Some(hyperchad_transformer::Number::Integer(80)),
                    height: Some(hyperchad_transformer::Number::Integer(16)),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.discard_prepared();
        program.graphics.remove("visualization");
        program
            .message(Message::Canvas(CanvasUpdate {
                target: "visualization".into(),
                canvas_actions: vec![CanvasAction::Clear],
            }))
            .unwrap();
        assert!(program.graphics.rgba("visualization").is_some());
    }

    fn program() -> BmuxProgram {
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        BmuxProgram::new(BmuxConfig::default(), actions, resize)
    }

    #[test]
    fn a_failing_click_handler_leaves_the_program_running() {
        use hyperchad_actions::{
            Action, ActionTrigger, ActionType, ElementTarget, StyleAction, Target,
        };

        let mut program = program();
        let button = Container {
            str_id: Some("button".into()),
            element: Element::Button { r#type: None },
            // Refers to a variable nothing declared, like the old modal guard
            actions: vec![Action {
                trigger: ActionTrigger::Click,
                effect: ActionType::Style {
                    target: ElementTarget::ById(Target::Ref("missing".into())),
                    action: StyleAction::SetVisibility(
                        hyperchad_transformer_models::Visibility::Hidden,
                    ),
                }
                .into(),
            }],
            width: Some(hyperchad_transformer::Number::Integer(10)),
            height: Some(hyperchad_transformer::Number::Integer(1)),
            ..Container::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: vec![button],
                    ..Container::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();

        assert!(!program.dispatch_input("button", EventKind::Click, None));
        assert!(!program.stopping);
    }

    #[test]
    fn a_view_that_cannot_apply_leaves_the_program_running() {
        let mut program = program();
        let document = Container {
            str_id: Some("page".into()),
            ..Container::default()
        };
        program.apply_view(View::from(document), None).unwrap();
        let generation = program.state.generation();

        // Targeted at an element the page doesn't have, so it can't apply
        program
            .message(Message::View(
                View::from(Container::default()),
                Some("nowhere".into()),
            ))
            .expect("a failed view is logged, not fatal");

        assert!(!program.stopping);
        assert_eq!(program.state.generation(), generation);
        assert!(program.state.find_node("page").is_some());
    }

    #[test]
    fn a_request_response_that_cannot_apply_leaves_the_program_running() {
        let mut program = program();
        let document = Container {
            str_id: Some("page".into()),
            children: vec![Container {
                str_id: Some("slot".into()),
                ..Container::default()
            }],
            ..Container::default()
        };
        program.apply_view(View::from(document), None).unwrap();
        let generation = program.state.generation();
        let slot = program.state.find_node("slot").unwrap().clone();
        let request = crate::actions::RequestEffect {
            source: Source::at(program.state.root(), vec![0], generation).unwrap(),
            url: "/section".into(),
            base_url: "/".into(),
            method: "GET".into(),
            body: crate::actions::RequestBody::Empty,
            headers: BTreeMap::new(),
            target: hyperchad_transformer_models::Selector::SelfTarget,
            strategy: hyperchad_transformer_models::SwapStrategy::This,
            request_id: None,
            navigation: false,
        };
        // Two elements with one ID, so the response can't apply
        let duplicate = || Container {
            str_id: Some("twice".into()),
            ..Container::default()
        };
        let response = View::from(Container {
            children: vec![duplicate(), duplicate()],
            ..Container::default()
        });

        let epoch = program.node_epochs["slot"];
        program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: epoch,
                work: Completion::Request(request),
                result: Ok(crate::renderer::HostResponse::View(response)),
            }))
            .expect("a rejected response is logged, not fatal");

        assert!(!program.stopping);
        assert_eq!(program.state.generation(), generation);
        assert_eq!(program.state.find_node("slot"), Some(&slot));
        assert!(program.state.find_node("twice").is_none());
    }

    #[test]
    fn pushed_fragments_without_targets_are_skipped() {
        use hyperchad_renderer::ReplaceContainer;
        use hyperchad_transformer_models::Selector;

        fn with_id(id: &str, text: &str) -> Container {
            Container {
                str_id: Some(id.into()),
                children: vec![Container {
                    element: Element::Text { value: text.into() },
                    ..Container::default()
                }],
                ..Container::default()
            }
        }

        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![with_id("present", "old")],
                    ..Container::default()
                }),
                None,
            )
            .unwrap();

        // Like a status update that arrives before the page holding it
        let mut pushed = View::builder().build();
        pushed.fragments = vec![
            ReplaceContainer {
                selector: Selector::Id("missing".into()),
                container: with_id("missing", "new"),
            },
            ReplaceContainer {
                selector: Selector::Id("present".into()),
                container: with_id("present", "new"),
            },
        ];
        program.apply_unsolicited(pushed, None).unwrap();

        let present = program.state.find_node("present").expect("present target");
        assert!(matches!(
            &present.children[0].element,
            Element::Text { value } if value == "new"
        ));
        assert!(program.state.find_node("missing").is_none());
    }

    #[test]
    fn candidate_token_acknowledges_exact_scene_without_consuming_new_candidate() {
        let mut program = artwork_lookahead_program(30, 32);
        program.prepare().unwrap();
        let generation = program.state.generation();
        let token = program.take_prepared_candidate().unwrap();
        let old_tree = Arc::clone(&token.tree);
        let root = program.state.root().clone();
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        let next = Arc::clone(program.candidate.as_ref().unwrap());
        program.commit_candidate(token);
        assert_eq!(program.committed.as_ref().unwrap().0, generation);
        assert!(Arc::ptr_eq(
            &program.committed.as_ref().unwrap().1,
            &old_tree
        ));
        assert!(Arc::ptr_eq(program.candidate.as_ref().unwrap(), &next));
        assert!(program.baseline_pending);
        assert!(!program.input_continuous("art-000"));
        program.commit_prepared();
        assert!(program.input_continuous("art-000"));
    }

    #[test]
    fn candidate_token_keeps_original_context_and_graphics_capability() {
        let mut program = artwork_lookahead_program(30, 32);
        program.resource_context = Some(1);
        Arc::get_mut(&mut program.shared)
            .unwrap()
            .config
            .resource_context = Some(Arc::new(|| 1));
        program.prepare().unwrap();
        let token = program.take_prepared_candidate().unwrap();
        assert!(token.graphics_available);
        program.resource_context = Some(2);
        program.set_graphics_available(false);
        program.commit_candidate(token);
        assert_eq!(program.committed_resource_context, Some(1));
        assert_eq!(program.committed_inputs.context, Some(1));
        assert!(!program.input_continuous("art-000"));
        assert!(
            !program.graphics_available,
            "ack cannot overwrite live capability"
        );
    }

    #[test]
    fn candidate_token_drop_and_foreign_ack_never_grant_authority() {
        let mut first = program();
        first
            .apply_view(View::from(artwork_image("a", "/a", true)), None)
            .unwrap();
        first.prepare().unwrap();
        let failed = first.take_prepared_candidate().unwrap();
        drop(failed);
        assert!(first.committed.is_none());
        assert!(!first.input_continuous("a"));
        first.prepare().unwrap();
        let foreign = first.take_prepared_candidate().unwrap();
        let mut second = program();
        second.commit_candidate(foreign);
        assert!(second.committed.is_none());
        assert!(first.committed.is_none());
    }

    #[test]
    fn candidate_token_changed_select_options_reject_old_frame_interaction() {
        let mut program = program();
        let select = Container {
            str_id: Some("select".into()),
            width: Some(hyperchad_transformer::Number::Integer(160)),
            height: Some(hyperchad_transformer::Number::Integer(48)),
            element: Element::Select {
                name: None,
                selected: Some("old-0".into()),
                multiple: None,
                disabled: None,
                autofocus: None,
            },
            children: (0..2)
                .map(|index| Container {
                    str_id: Some(format!("option-{index}")),
                    element: Element::Option {
                        value: Some(format!("old-{index}")),
                        disabled: None,
                    },
                    children: vec![Container {
                        element: Element::Text {
                            value: format!("Old {index}"),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        program.apply_view(View::from(select), None).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program.controls.focus(Some("select"));
        program.prepare().unwrap();
        let first = program.take_prepared_candidate().unwrap();
        let mut option = program.state.root().children[1].clone();
        option.element = Element::Option {
            value: Some("replacement".into()),
            disabled: None,
        };
        program
            .apply_view(View::from(option), Some("option-1"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_candidate(first);
        let before = program.controls.value("select");
        let outcome = program.admitted_control_event(&Event::Key(
            bmux_keyboard::KeyStroke::simple(bmux_keyboard::KeyCode::Enter),
        ));
        assert_eq!(
            program.controls.value("select"),
            before,
            "old displayed options must not select a new live value"
        );
        assert_eq!(outcome.events, []);
        program.commit_prepared();
        program.controls.focus(Some("select"));
        let outcome = program.admitted_control_event(&Event::Key(
            bmux_keyboard::KeyStroke::simple(bmux_keyboard::KeyCode::Enter),
        ));
        assert!(
            !outcome.events.is_empty(),
            "fresh frame restores interaction"
        );
    }

    #[test]
    fn dispatch_geometry_work_is_local_and_offscreen_calc_preserves_projected_value() {
        use hyperchad_actions::{
            Action, ActionTrigger, ActionType,
            logic::{CalcValue, Value},
        };
        let mut counts = Vec::new();
        for (rows, target) in [
            (
                100,
                hyperchad_transformer_models::ElementTarget::by_id("art-090"),
            ),
            (
                1000,
                hyperchad_transformer_models::ElementTarget::by_id("art-090"),
            ),
            (
                100,
                hyperchad_transformer_models::ElementTarget::selector("#art-090"),
            ),
            (
                1000,
                hyperchad_transformer_models::ElementTarget::selector("#art-090"),
            ),
            (
                100,
                hyperchad_transformer_models::ElementTarget::Selector(
                    hyperchad_transformer_models::Target::Ref("chosen".into()),
                ),
            ),
            (
                1000,
                hyperchad_transformer_models::ElementTarget::Selector(
                    hyperchad_transformer_models::Target::Ref("chosen".into()),
                ),
            ),
        ] {
            let mut program = artwork_lookahead_program(rows, 32);
            let mut root = program.state.root().clone();
            root.children[2].actions = vec![Action {
                trigger: ActionTrigger::Click,
                effect: ActionType::Multi(vec![
                    ActionType::Let {
                        name: "chosen".into(),
                        value: hyperchad_actions::dsl::Expression::Literal(
                            hyperchad_actions::dsl::Literal::String("#art-090".into()),
                        ),
                    },
                    ActionType::Parameterized {
                        action: Box::new(ActionType::Custom {
                            action: "position".into(),
                        }),
                        value: Value::Calc(CalcValue::PositionY {
                            target: target.clone(),
                        }),
                    },
                ])
                .into(),
            }];
            program.apply_view(View::from(root), None).unwrap();
            program.prepare().unwrap();
            program.commit_prepared();
            artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
            let expected = program
                .committed_projection
                .as_ref()
                .unwrap()
                .geometry_node("art-090")
                .unwrap()
                .bounds
                .y;
            program.pending.clear();
            ACTION_GEOMETRY_WORK.with(|work| work.set(0));
            assert!(program.dispatch_input("art-002", EventKind::Click, None));
            let Some(Work::Custom(name, Some(Value::Real(position)))) = program.pending.back()
            else {
                panic!("calc action must dispatch");
            };
            assert_eq!(name, "position");
            assert_eq!(
                *position,
                f32::from(i16::try_from(expected).unwrap()) * 16.0
            );
            let count = ACTION_GEOMETRY_WORK.with(std::cell::Cell::get);
            assert_eq!(count, 1, "resolve only requested offscreen geometry");
            counts.push(count);
        }
        assert_eq!(counts[0], counts[1]);
    }

    #[test]
    fn control_geometry_exact_ack_does_not_repeat_viewport_preparation() {
        for pages in [1, 3, 10] {
            let mut program = pending_wheel_program_pages(pages);
            CONTROL_GEOMETRY_WORK.with(|work| work.set((0, 0)));
            program.prepare().unwrap();
            let prepared = CONTROL_GEOMETRY_WORK.with(std::cell::Cell::get);
            assert_eq!(prepared.0, 1);
            assert!(prepared.1 > 0);
            let token = program.take_prepared_candidate().unwrap();
            program.commit_candidate(token);
            assert_eq!(
                CONTROL_GEOMETRY_WORK.with(std::cell::Cell::get),
                prepared,
                "exact ack must not repeat the prepared viewport geometry"
            );
        }
    }

    #[test]
    fn control_geometry_delayed_ack_restores_old_then_new_paint_and_discard() {
        let mut program = pending_wheel_program();
        program.prepare().unwrap();
        let first = program.take_prepared_candidate().unwrap();
        program.scroll_pointer(bmux_tui::event::MouseEvent::new(
            MouseEventKind::ScrollDown,
            bmux_tui::geometry::Point::new(10, 5),
        ));
        program.scroll_reuse = true;
        program.prepare().unwrap();
        CONTROL_GEOMETRY_WORK.with(|work| work.set((0, 0)));
        program.commit_candidate(first);
        assert_eq!(
            CONTROL_GEOMETRY_WORK.with(|work| work.get().0),
            1,
            "delayed ack restores submitted A, not staged B"
        );
        let mut buffer =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));
        assert_eq!(
            CONTROL_GEOMETRY_WORK.with(|work| work.get().0),
            2,
            "painting B must restore its own geometry after ack A"
        );
        program.discard_prepared();
        assert_eq!(
            CONTROL_GEOMETRY_WORK.with(|work| work.get().0),
            3,
            "failed B returns controls to successfully committed A"
        );
    }

    #[test]
    fn candidate_token_older_ack_keeps_newer_extracted_baseline_pending() {
        let mut program = artwork_lookahead_program(30, 32);
        program.geometry_dirty = true;
        program.scroll_reuse = false;
        program.prepare().unwrap();
        let first = program.take_prepared_candidate().unwrap();
        program.geometry_dirty = true;
        program.prepare().unwrap();
        let second = program.take_prepared_candidate().unwrap();
        assert!(program.baseline_pending);
        program.commit_candidate(first);
        assert!(
            program.baseline_pending,
            "detached B is still pending after ack A"
        );
        program.commit_candidate(second);
        assert!(!program.baseline_pending);
    }

    #[test]
    fn candidate_token_delayed_ack_does_not_transfer_press_to_replacement_or_damage_new_paint() {
        let mut program = program();
        commit_input_scene(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        program.prepare().unwrap();
        let first = program.take_prepared_candidate().unwrap();
        let replacement = program.state.root().children[0].children[0].clone();
        program
            .apply_view(View::from(replacement), Some("@0/0"))
            .unwrap();
        program.prepare().unwrap();
        let next = Arc::clone(program.candidate.as_ref().unwrap());
        program.commit_candidate(first);
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 0);
        assert!(program.pressed.is_none());
        assert!(Arc::ptr_eq(program.candidate.as_ref().unwrap(), &next));
        let mut buffer =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(
            painted_navigation_count(&program),
            0,
            "B cannot inherit A press"
        );
        painted_click(&mut program);
        assert_eq!(
            painted_navigation_count(&program),
            1,
            "new painted B accepts a fresh click"
        );
    }

    #[test]
    fn candidate_token_out_of_order_ack_cannot_roll_back_presentation() {
        let mut program = artwork_lookahead_program(30, 32);
        program.prepare().unwrap();
        let first = program.take_prepared_candidate().unwrap();
        program.prepare().unwrap();
        let second = program.take_prepared_candidate().unwrap();
        let latest = second.serial;
        program.commit_candidate(second);
        program.commit_candidate(first);
        assert_eq!(program.committed_serial, latest);
    }

    #[test]
    fn performance_totals_follow_attempt_and_commit_scopes() {
        let mut program = program();
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        let sequence = program.performance.sequence;
        program.prepare().unwrap();
        let first = program.performance_snapshot();
        assert_eq!(first.sequence, sequence.wrapping_add(1));
        assert!(first.prepare_us >= first.project_us);
        assert_eq!(first.commit_us, 0); // No commit callback yet.
        assert!(program.committed.is_none());
        program.commit_prepared();
        assert!(program.committed.is_some());
        assert_eq!(program.performance.sequence, first.sequence);
        assert_eq!(program.performance.prepare_us, first.prepare_us);

        // Exercise the resource-only success return without authorizing a new
        // frame; discard must not publish candidate geometry or commit timing.
        program.resource_paint_only = true;
        program.prepare().unwrap();
        assert_eq!(program.performance.full_layouts, 0);
        assert!(program.performance.prepare_us >= program.performance.resource_us);
        assert_eq!(program.performance.commit_us, 0);
        let committed = Arc::clone(&program.committed.as_ref().unwrap().1);
        program.discard_prepared();
        assert!(Arc::ptr_eq(
            &committed,
            &program.committed.as_ref().unwrap().1
        ));
        assert_eq!(program.performance.commit_us, 0);

        // A failed full prepare resets totals; no elapsed-time threshold or
        // requirement that a successful microsecond duration be nonzero.
        program.resource_paint_only = false;
        program.options.max_nodes = 0;
        let sequence = program.performance.sequence;
        assert!(program.prepare().is_err());
        assert_eq!(program.performance.sequence, sequence.wrapping_add(1));
        assert_eq!(program.performance.prepare_us, 0);
        assert_eq!(program.performance.commit_us, 0);
        assert!(Arc::ptr_eq(
            &committed,
            &program.committed.as_ref().unwrap().1
        ));

        let mut warm = pending_wheel_program_pages(1);
        warm.prepare().unwrap();
        let prepared = warm.performance_snapshot();
        assert!(prepared.projection_used);
        assert!(prepared.prepare_us >= prepared.project_us);
        assert_eq!(prepared.commit_us, 0);
        warm.commit_prepared();
        assert_eq!(warm.performance.prepare_us, prepared.prepare_us);
        assert_eq!(warm.performance.sequence, prepared.sequence);
    }

    #[test]
    fn lifecycle_cleanup_indexes_live_tree_once() {
        let mut program = program();
        // The second document differs, so it isn't skipped as identical
        let document = |hidden| Container {
            hidden,
            children: (0..64)
                .map(|index| Container {
                    str_id: Some(format!("live-{index}")),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        program
            .apply_view(View::from(document(None)), None)
            .unwrap();
        LIFECYCLE_WORK.with(|work| work.set((0, 0)));
        program
            .apply_view(View::from(document(Some(false))), None)
            .unwrap();
        let (visits, memberships) = LIFECYCLE_WORK.with(std::cell::Cell::get);
        assert_eq!(visits, 65, "one visit per live node including root");
        assert_eq!(
            memberships, 65,
            "one set lookup per removed non-image identity"
        );
        // Retain an executable reference to the old lookup behavior. Its full
        // index rebuild per key is the work removed from the cleanup loop.
        let (_, live) = program.image_source_index();
        let mut old_calls = 0;
        for key in &live {
            old_calls += 1;
            assert!(program.state.find_node(key).is_some());
        }
        assert_eq!(old_calls, 65);
        assert_eq!(old_calls * visits, 4225);
    }

    #[test]
    fn lifecycle_cleanup_preserves_alias_artwork_and_canvas_transitions() {
        let mut program = program();
        let image = |id: &str| Container {
            str_id: Some(id.into()),
            element: Element::Image {
                source: Some("/shared.png".into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: None,
            },
            ..Default::default()
        };
        let document = || Container {
            children: vec![
                image("alias-a"),
                image("alias-b"),
                image("detached"),
                image("canvas"),
            ],
            ..Default::default()
        };
        program.apply_view(View::from(document()), None).unwrap();
        let (sources, _) = program.image_source_index();
        for (key, source) in &sources {
            program
                .graphics
                .register_rgba(key, 1, 1, vec![255; 4])
                .unwrap();
            program.resources.insert(key.clone(), source.clone());
            program.resource_sources.insert(key.clone(), source.clone());
            program.resource_loaded.insert(key.clone());
        }
        let key_for = |id: &str| {
            sources
                .keys()
                .find(|key| key.ends_with(id))
                .unwrap()
                .clone()
        };
        let alias_a = key_for("alias-a");
        let alias_b = key_for("alias-b");
        let detached = key_for("detached");
        let canvas = key_for("canvas");
        for _ in 0..2 {
            program
                .apply_view(
                    View::from(Container {
                        children: vec![
                            image("alias-a"),
                            image("alias-b"),
                            Container {
                                str_id: Some("canvas".into()),
                                element: Element::Canvas,
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }),
                    None,
                )
                .unwrap();
            for key in [&alias_a, &alias_b, &detached] {
                assert!(program.graphics.rgba(key).is_some(), "retain {key}");
                assert_eq!(program.resource_sources[key], "/shared.png");
            }
            assert!(program.graphics.rgba(&canvas).is_none());
            assert!(!program.resource_sources.contains_key(&canvas));
            assert!(!program.resources.contains_key(&detached));
            assert!(!program.resource_loaded.contains(&detached));
        }
        program.apply_view(View::from(document()), None).unwrap();
        let (sources, live) = program.image_source_index();
        assert_eq!(sources.len(), 4);
        for key in sources.keys() {
            assert!(live.contains(key));
            assert!(program.state.find_node(key).is_some());
        }
        assert!(!live.contains("absent"));
    }

    // Input continuity regressions intentionally exercise terminal admission, not
    // direct dispatch: direct dispatch would bypass the stale-scene guard.
    fn painted_input_owner() -> Container {
        Container {
            str_id: Some("painted-owner".into()),
            actions: vec![hyperchad_actions::Action {
                trigger: hyperchad_actions::ActionTrigger::Click,
                effect: hyperchad_actions::ActionType::Navigate {
                    url: "/painted".into(),
                }
                .into(),
            }],
            width: Some(hyperchad_transformer::Number::Integer(160)),
            height: Some(hyperchad_transformer::Number::Integer(160)),
            children: vec![Container {
                width: Some(hyperchad_transformer::Number::Integer(80)),
                height: Some(hyperchad_transformer::Number::Integer(80)),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn commit_input_scene(program: &mut BmuxProgram) {
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        painted_input_owner(),
                        Container {
                            str_id: Some("unrelated".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        assert_eq!(program.committed_hit(0, 0).unwrap().key, "@0/0");
    }

    fn painted_pointer(program: &mut BmuxProgram, kind: MouseEventKind) {
        program
            .terminal(&Event::Mouse(bmux_tui::event::MouseEvent::new(
                kind,
                bmux_tui::geometry::Point::new(0, 0),
            )))
            .unwrap();
    }

    fn painted_click(program: &mut BmuxProgram) {
        painted_pointer(
            program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        painted_pointer(
            program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
    }

    fn painted_navigation_count(program: &BmuxProgram) -> usize {
        program
            .pending
            .iter()
            .filter(|work| matches!(work, Work::Navigate(url) if url == "/painted"))
            .count()
    }

    fn replace_unrelated_input_sibling(program: &mut BmuxProgram) {
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("unrelated".into()),
                    children: vec![Container::default()],
                    ..Default::default()
                }),
                Some("unrelated"),
            )
            .unwrap();
    }

    #[test]
    fn prepared_resource_stale_epoch_and_context_do_not_install_or_clear_new_retry() {
        let mut program = program();
        program.resources.insert("art".into(), "/art".into());
        program.resource_epochs.insert("art".into(), 2);
        let policy = crate::graphics::SourcePolicy {
            allow_memory: true,
            ..Default::default()
        };
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#fff"/></svg>"##;
        for (generation, context) in [(1, None), (2, Some(999))] {
            let image = GraphicsStore::prepare_for_display(
                program.shared.config.graphics,
                "art",
                &crate::graphics::GraphicsSource::Memory,
                &policy,
                svg,
                None,
            )
            .unwrap();
            let permit = Arc::clone(&program.decode_permits)
                .try_acquire_owned()
                .unwrap();
            program.resource_active = 1;
            program
                .install_resource(ResourcePreparation {
                    key: "art".into(),
                    source: "/art".into(),
                    generation,
                    context,
                    encoded_bytes: svg.len(),
                    timing: None,
                    result: Ok(image),
                    _permit: Box::new(permit),
                })
                .unwrap();
            assert!(program.graphics.rgba("art").is_none());
            assert!(!program.resource_loaded.contains("art"));
            assert_eq!(program.resource_epochs["art"], 2);
            assert_eq!(program.decode_permits.available_permits(), 4);
        }
    }

    #[test]
    fn prepared_resource_failure_stays_negative_until_explicit_retry() {
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("art".into()),
                    element: Element::Image {
                        source: Some("/art".into()),
                        alt: None,
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let generation = program.resource_epochs["art"];
        program.pending.clear();
        let permit = Arc::clone(&program.decode_permits)
            .try_acquire_owned()
            .unwrap();
        program
            .install_resource(ResourcePreparation {
                key: "art".into(),
                source: "/art".into(),
                generation,
                context: program.resource_context,
                encoded_bytes: 1,
                timing: None,
                result: Err(std::io::Error::other("rejected decode").into()),
                _permit: Box::new(permit),
            })
            .unwrap();
        program.prepare().unwrap();
        assert!(
            program
                .pending
                .iter()
                .all(|work| !matches!(work, Work::Resource { .. }))
        );
        assert!(!program.resource_loaded.contains("art"));
        program
            .message(Message::RetryResource("art".into()))
            .unwrap();
        assert!(
            program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Resource { key, .. } if key == "art"))
        );
        assert!(program.resource_epochs["art"] > generation);
    }

    #[test]
    fn blocking_prepare_timeout_keeps_closure_permit_and_current_thread_progress() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let permits = Arc::new(tokio::sync::Semaphore::new(4));
            let (started_tx, started_rx) = flume::bounded(1);
            let (release_tx, release_rx) = flume::bounded::<()>(1);
            let job = tokio::spawn(prepare_blocking(
                Arc::clone(&permits).acquire_owned().await.unwrap(),
                move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                },
            ));
            started_rx.recv_async().await.unwrap();
            // The current-thread executor processes independent work while the
            // blocking closure waits. No elapsed-time assertion is involved.
            assert_eq!(tokio::spawn(async { 7 }).await.unwrap(), 7);
            let mut job = job;
            assert!(
                tokio::time::timeout(std::time::Duration::ZERO, &mut job)
                    .await
                    .is_err()
            );
            // The command's effect timeout drops the awaiting wrapper, not the
            // actual closure. Abort that wrapper after the deadline fires.
            job.abort();
            assert!(job.await.unwrap_err().is_cancelled());
            assert_eq!(permits.available_permits(), 3);
            release_tx.send(()).unwrap();
            let all = Arc::clone(&permits).acquire_many_owned(4).await.unwrap();
            drop(all);
        });
    }

    #[test]
    fn blocking_prepare_cancellation_keeps_actual_closure_and_result_bounded() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let permits = Arc::new(tokio::sync::Semaphore::new(4));
            let (started_tx, started_rx) = flume::bounded(4);
            let (release_tx, release_rx) = flume::bounded::<()>(4);
            let mut tasks = Vec::new();
            for _ in 0..4 {
                let permit = Arc::clone(&permits).acquire_owned().await.unwrap();
                let started = started_tx.clone();
                let release = release_rx.clone();
                tasks.push(tokio::spawn(prepare_blocking(permit, move || {
                    started.send(()).unwrap();
                    release.recv().unwrap();
                })));
            }
            for _ in 0..4 {
                started_rx.recv_async().await.unwrap();
            }
            for task in tasks {
                task.abort();
                assert!(task.await.unwrap_err().is_cancelled());
            }
            assert_eq!(permits.available_permits(), 0);
            assert!(Arc::clone(&permits).try_acquire_owned().is_err());
            for _ in 0..4 {
                release_tx.send(()).unwrap();
            }
            // Awaiting all capacity proves actual blocking closures have exited;
            // no sleeps or wall-clock performance thresholds are involved.
            let all = Arc::clone(&permits).acquire_many_owned(4).await.unwrap();
            drop(all);
            let completed =
                prepare_blocking(Arc::clone(&permits).acquire_owned().await.unwrap(), || 42)
                    .await
                    .unwrap();
            assert_eq!(completed.1, 42);
            assert_eq!(permits.available_permits(), 3);
            drop(completed);
            assert_eq!(permits.available_permits(), 4);
        });
    }

    #[test]
    fn painted_anonymous_hit_keeps_action_owner_across_unrelated_generation() {
        let mut program = program();
        commit_input_scene(&mut program);
        let hit_epoch = program.node_epochs["@0/0"];
        let owner_epoch = program.node_epochs["painted-owner"];
        replace_unrelated_input_sibling(&mut program);
        assert_eq!(program.node_epochs["@0/0"], hit_epoch);
        assert_eq!(program.node_epochs["painted-owner"], owner_epoch);
        assert_ne!(
            program.committed.as_ref().unwrap().0,
            program.state.generation()
        );
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn painted_press_survives_unrelated_mutation_before_release() {
        let mut program = program();
        commit_input_scene(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(program.pressed.as_deref(), Some("@0/0"));
        replace_unrelated_input_sibling(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 1);
        assert!(program.pressed.is_none());
    }

    #[test]
    fn identical_anonymous_replacement_cannot_inherit_painted_press() {
        let mut program = program();
        commit_input_scene(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        let hit_epoch = program.node_epochs["@0/0"];
        let owner_epoch = program.node_epochs["painted-owner"];
        let replacement = program.state.root().children[0].children[0].clone();
        program
            .apply_view(View::from(replacement), Some("@0/0"))
            .unwrap();
        assert_ne!(program.node_epochs["@0/0"], hit_epoch);
        assert_eq!(program.node_epochs["painted-owner"], owner_epoch);
        // Publishing the same path again must not revive the old Down binding.
        program.prepare().unwrap();
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 0);
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn replaced_action_ancestor_cannot_inherit_painted_press() {
        let mut program = program();
        commit_input_scene(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        let owner_epoch = program.node_epochs["painted-owner"];
        program
            .apply_view(View::from(painted_input_owner()), Some("painted-owner"))
            .unwrap();
        assert_ne!(program.node_epochs["painted-owner"], owner_epoch);
        program.prepare().unwrap();
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 0);
    }

    #[test]
    fn removed_painted_target_cannot_dispatch_to_old_geometry() {
        let mut program = program();
        commit_input_scene(&mut program);
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("painted-owner".into()),
                    ..Default::default()
                }),
                Some("painted-owner"),
            )
            .unwrap();
        assert!(!program.node_epochs.contains_key("@0/0"));
        assert_eq!(program.committed_hit(0, 0).unwrap().key, "@0/0");
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 0);
    }

    #[test]
    fn discarded_candidate_does_not_publish_input_geometry_or_disable_continuous_hit() {
        let mut program = program();
        commit_input_scene(&mut program);
        let committed = Arc::clone(&program.committed.as_ref().unwrap().1);
        replace_unrelated_input_sibling(&mut program);
        program.prepare().unwrap();
        program.discard_prepared();
        assert!(Arc::ptr_eq(
            &program.committed.as_ref().unwrap().1,
            &committed
        ));
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn painted_input_context_change_requires_fresh_presentation() {
        use std::sync::atomic::{AtomicU64, Ordering};

        let epoch = Arc::new(AtomicU64::new(1));
        let callback_epoch = Arc::clone(&epoch);
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        let mut program = BmuxProgram::new(
            BmuxConfig {
                resource_context: Some(Arc::new(move || callback_epoch.load(Ordering::SeqCst))),
                ..BmuxConfig::default()
            },
            actions,
            resize,
        );
        commit_input_scene(&mut program);
        let generation = program.state.generation();
        epoch.store(2, Ordering::SeqCst);
        program.revalidate_resource_context().unwrap();
        assert_eq!(program.state.generation(), generation);
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 0);
        program.prepare().unwrap();
        program.commit_prepared();
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn committed_input_chain_checks_ancestor_epoch_context_and_missing_epoch() {
        let mut program = program();
        commit_input_scene(&mut program);
        let tree = &program.committed.as_ref().unwrap().1;
        let visible = [tree.get("@0/0").unwrap().clone()];
        let snapshot = CommittedInputs::collect(
            tree,
            &visible,
            &program.node_epochs,
            program.resource_context,
        );
        assert!(snapshot.continuous("@0/0", &program.node_epochs, program.resource_context));
        let mut epochs = program.node_epochs.clone();
        *epochs.get_mut("painted-owner").unwrap() += 1;
        assert!(!snapshot.continuous("@0/0", &epochs, program.resource_context));
        epochs.remove("painted-owner");
        assert!(!snapshot.continuous("@0/0", &epochs, program.resource_context));
        assert!(!snapshot.continuous("@0/0", &program.node_epochs, Some(987)));
        assert!(!snapshot.continuous("unrelated", &program.node_epochs, program.resource_context));
    }

    #[test]
    fn committed_input_snapshot_work_is_visible_seeds_plus_unique_parent_chains() {
        let mut program = program();
        commit_input_scene(&mut program);
        let tree = &program.committed.as_ref().unwrap().1;
        let visible = [tree.get("@0/0").unwrap().clone()];
        let epochs = program.node_epochs.clone();
        let small = CommittedInputs::collect(tree, &visible, &epochs, None);
        let mut large_tree = tree.as_ref().clone();
        // Unvisited retained rows must not add snapshot work. No new tree index
        // is needed: these rows must never be looked up by the input builder.
        for _ in 0..4096 {
            large_tree
                .nodes
                .push(tree.get("unrelated").unwrap().clone());
        }
        let mut large_epochs = epochs;
        for index in 0..4096 {
            large_epochs.insert(format!("offscreen-{index}"), 1);
        }
        let large = CommittedInputs::collect(&large_tree, &visible, &large_epochs, None);
        assert_eq!(large.nodes, small.nodes);
        assert_eq!(large.visited, small.visited);
        assert_eq!(large.visited, visible.len() + large.nodes.len());
        assert!(!large.nodes.contains_key("unrelated"));
    }

    #[test]
    fn painted_native_control_replacement_cannot_inherit_capture_after_commit() {
        let mut program = program();
        commit_input_scene(&mut program);
        let mut native = painted_input_owner();
        native.element = Element::Anchor {
            href: Some("/painted".into()),
            target: None,
        };
        native.actions.clear();
        program
            .apply_view(View::from(native.clone()), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        program
            .apply_view(View::from(native), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 0);
        painted_click(&mut program);
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn painted_native_control_keeps_its_own_chain_across_unrelated_mutation() {
        let mut program = program();
        commit_input_scene(&mut program);
        let mut native = painted_input_owner();
        native.element = Element::Anchor {
            href: Some("/painted".into()),
            target: None,
        };
        native.actions.clear();
        program
            .apply_view(View::from(native), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        replace_unrelated_input_sibling(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn painted_focus_paste_requires_its_own_chain_not_continuous_pointer_hit() {
        let mut program = program();
        commit_input_scene(&mut program);
        let input = Container {
            str_id: Some("unrelated".into()),
            element: Element::Input {
                input: hyperchad_transformer::Input::Text {
                    value: Some("before".into()),
                    placeholder: None,
                },
                name: None,
                autofocus: None,
            },
            ..Default::default()
        };
        program
            .apply_view(View::from(input.clone()), Some("unrelated"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program.controls.focus(Some("unrelated"));
        let tree = &program.committed.as_ref().unwrap().1;
        let snapshot = CommittedInputs::collect(
            tree,
            &[
                tree.get("@0/0").unwrap().clone(),
                tree.get("unrelated").unwrap().clone(),
            ],
            &program.node_epochs,
            program.resource_context,
        );
        program
            .apply_view(View::from(input), Some("unrelated"))
            .unwrap();
        program.controls.focus(Some("unrelated"));
        assert!(snapshot.continuous("@0/0", &program.node_epochs, program.resource_context));
        assert!(!snapshot.continuous("unrelated", &program.node_epochs, program.resource_context));
        let before = format!("{:?}", program.controls.value("unrelated"));
        program.terminal(&Event::Paste("unsafe".into())).unwrap();
        assert_eq!(format!("{:?}", program.controls.value("unrelated")), before);
    }

    #[test]
    fn painted_focus_paste_survives_unrelated_generation() {
        let mut program = program();
        commit_input_scene(&mut program);
        let mut input = painted_input_owner();
        input.element = Element::Input {
            input: hyperchad_transformer::Input::Text {
                value: Some("before".into()),
                placeholder: None,
            },
            name: None,
            autofocus: None,
        };
        input.actions.clear();
        input.children.clear();
        program
            .apply_view(View::from(input), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program.controls.focus(Some("painted-owner"));
        assert_eq!(
            program.controls.value("painted-owner"),
            Some(crate::controls::ControlValue::Text("before".into()))
        );
        replace_unrelated_input_sibling(&mut program);
        program.terminal(&Event::Paste("safe".into())).unwrap();
        let Some(crate::controls::ControlValue::Text(value)) =
            program.controls.value("painted-owner")
        else {
            panic!("text control missing");
        };
        assert!(value.contains("safe"));
    }

    #[test]
    fn painted_offscreen_focus_tab_and_paste_keep_continuity_but_reject_replacement() {
        let mut program = program();
        let input = |key: &str| Container {
            str_id: Some(key.into()),
            element: Element::Input {
                input: hyperchad_transformer::Input::Text {
                    value: Some("before".into()),
                    placeholder: None,
                },
                name: None,
                autofocus: None,
            },
            height: Some(hyperchad_transformer::Number::Integer(32)),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    overflow_y: hyperchad_transformer::models::LayoutOverflow::Auto,
                    children: vec![
                        input("first"),
                        Container {
                            str_id: Some("spacer".into()),
                            height: Some(hyperchad_transformer::Number::Integer(1600)),
                            ..Default::default()
                        },
                        input("last"),
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        assert!(!program.committed_inputs.nodes.contains_key("last"));
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("spacer".into()),
                    height: Some(hyperchad_transformer::Number::Integer(1600)),
                    ..Default::default()
                }),
                Some("spacer"),
            )
            .unwrap();
        assert!(program.input_continuous("last"));
        let tab = Event::Key(bmux_keyboard::KeyStroke::simple(
            bmux_keyboard::KeyCode::Tab,
        ));
        program.controls.focus(Some("first"));
        program.terminal(&tab).unwrap();
        assert_eq!(program.controls.focused(), Some("last"));
        assert_eq!(
            program.controls.value("last"),
            Some(crate::controls::ControlValue::Text("before".into()))
        );
        program.terminal(&Event::Paste("safe".into())).unwrap();
        assert!(
            matches!(program.controls.value("last"), Some(crate::controls::ControlValue::Text(value)) if value.contains("safe"))
        );
        let epochs = program.node_epochs.clone();
        let root_key = program.committed.as_ref().unwrap().1.root_key.clone();
        program.node_epochs.remove(&root_key);
        assert!(!program.input_continuous("last"));
        program.node_epochs = epochs;
        let context = program.resource_context;
        program.resource_context = Some(999);
        assert!(!program.input_continuous("last"));
        program.resource_context = context;
        program
            .apply_view(View::from(input("last")), Some("last"))
            .unwrap();
        assert!(!program.input_continuous("last"));
        program.controls.focus(Some("first"));
        program.terminal(&tab).unwrap();
        assert_ne!(program.controls.focused(), Some("last"));
    }

    #[test]
    fn painted_input_snapshot_commit_work_does_not_visit_offscreen_document() {
        let mut counts = Vec::new();
        for rows in [128, 4096] {
            let mut program = program();
            program
                .apply_view(
                    View::from(Container {
                        overflow_y: hyperchad_transformer::models::LayoutOverflow::Auto,
                        children: (0..rows)
                            .map(|index| Container {
                                str_id: Some(format!("row-{index}")),
                                height: Some(hyperchad_transformer::Number::Integer(32)),
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    }),
                    None,
                )
                .unwrap();
            program.prepare().unwrap();
            program.commit_prepared();
            counts.push((
                program.committed_inputs.visited,
                program.committed_inputs.nodes.len(),
            ));
        }
        assert_eq!(counts[0], counts[1]);
        assert!(counts[1].0 > 0 && counts[1].0 < 128);
    }

    #[test]
    fn painted_click_outside_revalidates_each_owner_after_unrelated_update() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        let mut program = program();
        commit_input_scene(&mut program);
        let outside = Container {
            str_id: Some("unrelated".into()),
            width: Some(hyperchad_transformer::Number::Integer(80)),
            height: Some(hyperchad_transformer::Number::Integer(80)),
            actions: vec![Action {
                trigger: ActionTrigger::ClickOutside,
                effect: ActionType::Navigate {
                    url: "/outside".into(),
                }
                .into(),
            }],
            ..Default::default()
        };
        program
            .apply_view(View::from(outside.clone()), Some("unrelated"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        // Keep the painted outside owner but advance the unrelated hit lifetime.
        program
            .apply_view(View::from(painted_input_owner()), Some("painted-owner"))
            .unwrap();
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(
            program
                .pending
                .iter()
                .filter(|work| matches!(work, Work::Navigate(url) if url == "/outside"))
                .count(),
            1
        );
        program.pending.clear();
        // Replacing the outside owner must revoke it even though the hit itself
        // can be made current by a later presentation.
        program
            .apply_view(View::from(outside), Some("unrelated"))
            .unwrap();
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Navigate(_)))
        );
    }

    #[test]
    fn painted_hover_owner_survives_unrelated_update_but_not_replacement() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType, ElementTarget, StyleAction};
        let mut program = program();
        commit_input_scene(&mut program);
        let mut owner = painted_input_owner();
        owner.actions = vec![Action {
            trigger: ActionTrigger::Hover,
            effect: ActionType::Style {
                target: ElementTarget::SelfTarget,
                action: StyleAction::SetBackground(Some("#abcdef".into())),
            }
            .into(),
        }];
        program
            .apply_view(View::from(owner.clone()), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        replace_unrelated_input_sibling(&mut program);
        painted_pointer(&mut program, MouseEventKind::Move);
        assert_eq!(program.hover.as_deref(), Some("painted-owner"));
        assert!(program.state.root().children[0].background.is_some());
        program
            .apply_view(View::from(owner), Some("painted-owner"))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        // Old hover state cannot suppress entry on the newly painted owner.
        painted_pointer(&mut program, MouseEventKind::Move);
        assert!(program.state.root().children[0].background.is_some());
    }

    #[test]
    fn painted_press_resize_uses_committed_geometry_until_next_commit() {
        let mut program = program();
        commit_input_scene(&mut program);
        painted_pointer(
            &mut program,
            MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
        );
        let committed = Arc::clone(&program.committed.as_ref().unwrap().1);
        program
            .terminal(&Event::Resize(Size::new(100, 40)))
            .unwrap();
        assert!(Arc::ptr_eq(
            &program.committed.as_ref().unwrap().1,
            &committed
        ));
        painted_pointer(
            &mut program,
            MouseEventKind::Up(bmux_tui::event::MouseButton::Left),
        );
        assert_eq!(painted_navigation_count(&program), 1);
    }

    #[test]
    fn unchanged_context_scroll_counts_global_resident_scans_outside_visible_work() {
        use bmux_tui::{event::MouseEvent, geometry::Point};

        let mut program = program();
        program.prepare().unwrap();
        program.commit_prepared();
        // Detached artwork is intentionally retained by the existing bounded LRU.
        // No document images, requests, decodes or presentation timing are involved.
        for index in 0..128 {
            let key = format!("resident-{index}");
            program
                .graphics
                .register_rgba(&key, 1, 1, vec![0, 0, 0, 255])
                .unwrap();
            program
                .resource_sources
                .insert(key, format!("/resident-{index}.png"));
        }
        assert_eq!(program.graphics.len(), 128);
        assert_eq!(program.resource_sources.len(), 128);
        let context = program.resource_context;
        RESOURCE_SCAN_WORK.with(|work| work.set((0, 0)));

        let update = program
            .update(RuntimeEvent::Terminal(Event::Mouse(MouseEvent::new(
                MouseEventKind::ScrollDown,
                Point::new(0, 0),
            ))))
            .unwrap();
        assert_eq!(update.invalidation, bmux_tui_runtime::Invalidation::Redraw);
        assert_eq!(program.resource_context, context);
        RESOURCE_SCAN_WORK.with(|work| assert_eq!(work.get(), (0, 0)));

        program.prepare().unwrap();
        // Warm unchanged context must not schedule before candidate preparation.
        // A single final sweep still observes public graphics-store mutations.
        RESOURCE_SCAN_WORK.with(|work| assert_eq!(work.get(), (1, 128)));
        assert_eq!(program.image_sources().nodes, []);
        assert_eq!(program.resource_sources.len(), 128);
        assert!(program.pending.is_empty());

        // Public graphics mutation must still be observed by the remaining sweep.
        assert!(program.graphics.remove("resident-0"));
        RESOURCE_SCAN_WORK.with(|work| work.set((0, 0)));
        program.prepare().unwrap();
        RESOURCE_SCAN_WORK.with(|work| assert_eq!(work.get(), (1, 128)));
        assert_eq!(program.resource_sources.len(), 127);
        assert!(!program.resource_sources.contains_key("resident-0"));
    }

    #[test]
    fn a_named_handler_that_cant_measure_doesnt_stop_the_others() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType, logic::get_width_px_self};

        let on_ping = |action: ActionType| Action {
            trigger: ActionTrigger::Event("ping".into()),
            effect: action.into(),
        };
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        Container {
                            str_id: Some("canvas".into()),
                            actions: vec![on_ping(ActionType::Parameterized {
                                action: Box::new(ActionType::Custom {
                                    action: "measured".into(),
                                }),
                                value: get_width_px_self().into(),
                            })],
                            ..Default::default()
                        },
                        Container {
                            str_id: Some("other".into()),
                            actions: vec![on_ping(ActionType::Custom {
                                action: "other".into(),
                            })],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();

        // Nothing is laid out yet, so the canvas has no size to report
        program.emit_named("ping", None).unwrap();

        assert!(
            program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Custom(name, _) if name == "other"))
        );
    }

    #[test]
    fn named_admission_large_stale_document_avoids_inert_dispatch_and_indexing() {
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("shell".into()),
                    children: (0..1508)
                        .map(|index| Container {
                            str_id: Some(format!("inert-{index}")),
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.committed = Some((
            program.state.generation().wrapping_sub(1),
            program.candidate.take().unwrap(),
        ));
        crate::actions::NAMED_WORK_COUNTS.with(|counts| counts.set((0, 0)));
        assert_eq!(
            program.emit_named("play-track", Some("payload")).unwrap(),
            (1, 1)
        );
        crate::actions::NAMED_WORK_COUNTS.with(|counts| assert_eq!(counts.get(), (1, 1)));
        let oversized = "x".repeat(ActionLimits::default().max_value_bytes + 1);
        assert!(program.emit_named("play-track", Some(&oversized)).is_err());
    }

    #[test]
    fn documents_deeper_than_the_default_action_limit_still_run_actions() {
        // Laying out a document this deep recurses past a test thread's stack
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                // The renderer admits documents up to its configured depth; the action
                // engine must index all of them, or applying one fails
                let mut program = program();
                let depth = ActionLimits::default().max_depth + 4;
                assert!(depth < program.shared.config.max_depth);
                let mut root = Container {
                    str_id: Some("leaf".into()),
                    actions: vec![hyperchad_actions::Action {
                        trigger: hyperchad_actions::ActionTrigger::Event("play-track".into()),
                        effect: hyperchad_actions::ActionType::NoOp.into(),
                    }],
                    ..Default::default()
                };
                for _ in 0..depth {
                    root = Container {
                        children: vec![root],
                        ..Default::default()
                    };
                }
                program.apply_view(View::from(root), None).unwrap();
                program.prepare().unwrap();

                program.emit_named("play-track", Some("payload")).unwrap();
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn targeted_playlist_fragments_preserve_shell_and_album_scroll() {
        let mut program = program();
        let node = |id: &str| Container {
            str_id: Some(id.into()),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("shell".into()),
                    children: vec![
                        node("sidebar"),
                        node("main"),
                        node("footer"),
                        node("playback-sessions-content"),
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        let offset = layout::ScrollOffset { x: 0, y: 24 };
        program.options.scroll_offsets.insert("main".into(), offset);
        let containers = vec![Container {
            str_id: Some("playback-sessions-content".into()),
            children: vec![node("fixture-session")],
            ..Default::default()
        }];
        program
            .apply_view(View::builder().with_fragments(containers).build(), None)
            .unwrap();
        assert_eq!(program.state.root().str_id.as_deref(), Some("shell"));
        for id in ["sidebar", "main", "footer", "fixture-session"] {
            let mut found = false;
            visit(program.state.root(), &mut Vec::new(), &mut |node, _| {
                found |= node.str_id.as_deref() == Some(id);
            });
            assert!(found, "missing {id}");
        }
        assert_eq!(program.options.scroll_offsets["main"], offset);
    }

    #[test]
    fn named_fragment_updates_preserve_sibling_domains() {
        let ids = [
            "audio-zones-content",
            "albums",
            "search-results-local",
            "settings-download-settings-section",
            "settings-scan-settings-section",
        ];
        let node = |id: &str| Container {
            str_id: Some(id.into()),
            ..Default::default()
        };
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("shell".into()),
                    children: ids.iter().map(|id| node(id)).collect(),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        for (index, id) in ids.iter().enumerate() {
            let before = program.state.root().clone();
            let update = Container {
                children: vec![node(&format!("updated-{index}"))],
                ..node(id)
            };
            program
                .apply_view(
                    View::builder().with_fragments(vec![update.clone()]).build(),
                    None,
                )
                .unwrap();
            let mut expected = before;
            expected.children[index] = update;
            assert_eq!(*program.state.root(), expected, "target={id}");
        }
    }

    #[test]
    fn explicit_fragment_envelope_retains_self_target_replacement_semantics() {
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("shell".into()),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        let view = View::builder()
            .with_fragment(vec![Container {
                str_id: Some("replacement".into()),
                ..Default::default()
            }])
            .build();
        assert!(matches!(
            view.fragments[0].selector,
            hyperchad_transformer_models::Selector::SelfTarget
        ));
        program.apply_view(view, None).unwrap();
        assert_eq!(program.state.root().str_id, None);
        assert_eq!(program.state.root().children.len(), 1);
        assert_eq!(
            program.state.root().children[0].str_id.as_deref(),
            Some("replacement")
        );
    }

    #[test]
    fn fragment_updates_lay_out_only_what_changed() {
        let text = |value: &str| Container {
            element: Element::Raw {
                value: value.into(),
            },
            ..Default::default()
        };
        let progress = |value: &str| Container {
            str_id: Some("progress".into()),
            children: vec![text(value)],
            ..Default::default()
        };
        let document = |value: &str| Container {
            children: vec![
                Container {
                    str_id: Some("title".into()),
                    children: vec![text("Albums")],
                    ..Default::default()
                },
                progress(value),
            ],
            ..Default::default()
        };
        let fragment = |value: &str| {
            View::builder()
                .with_fragments(vec![progress(value)])
                .build()
        };
        let mut fresh = program();
        let mut program = program();
        program
            .apply_view(View::from(document("0:01")), None)
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();

        program.apply_view(fragment("0:02"), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(program.performance.incremental_layouts, 1);
        assert_eq!(program.performance.full_layouts, 0);
        program.commit_prepared();
        fresh
            .apply_view(View::from(document("0:02")), None)
            .unwrap();
        fresh.prepare().unwrap();
        assert_eq!(
            format!("{:?}", program.committed.as_ref().unwrap().1),
            format!("{:?}", fresh.candidate.as_ref().unwrap()),
        );

        // Typing can change what controls measure
        program
            .update(RuntimeEvent::Terminal(Event::Key(
                bmux_keyboard::KeyStroke::simple(bmux_keyboard::KeyCode::Char('a')),
            )))
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program.apply_view(fragment("0:03"), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(program.performance.incremental_layouts, 1);
    }

    #[test]
    fn identical_content_without_a_lifecycle_changes_nothing() {
        let text = |value: &str| Container {
            element: Element::Raw {
                value: value.into(),
            },
            ..Default::default()
        };
        let progress = |value: &str| Container {
            str_id: Some("progress".into()),
            children: vec![text(value)],
            ..Default::default()
        };
        let play = |label: &str| Container {
            str_id: Some("play".into()),
            children: vec![Container {
                element: Element::Button { r#type: None },
                children: vec![text(label)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![progress("0:01 / 0:03"), play("Play")],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        let fragment = |container| View::builder().with_fragments(vec![container]).build();
        let generation = program.state.generation();

        program
            .apply_view(fragment(progress("0:01 / 0:03")), None)
            .unwrap();
        assert_eq!(program.state.generation(), generation);
        assert!(!program.geometry_dirty);

        program.apply_view(fragment(play("Play")), None).unwrap();
        assert_ne!(program.state.generation(), generation, "controls restart");

        let generation = program.state.generation();
        program
            .apply_view(fragment(progress("0:02 / 0:03")), None)
            .unwrap();
        assert_ne!(program.state.generation(), generation, "new text shows");
    }

    #[test]
    fn updates_after_immediate_actions_ran_skip_their_layout() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType};

        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        Container {
                            str_id: Some("visualization".into()),
                            actions: vec![Action {
                                trigger: ActionTrigger::Immediate,
                                effect: ActionType::Custom {
                                    action: "refresh".into(),
                                }
                                .into(),
                            }],
                            ..Default::default()
                        },
                        Container {
                            str_id: Some("position".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert_eq!(IMMEDIATE_LAYOUTS.with(std::cell::Cell::get), 1);

        for second in 0..3 {
            program
                .apply_view(
                    View::builder()
                        .with_fragments(vec![Container {
                            str_id: Some("position".into()),
                            children: vec![Container {
                                element: Element::Raw {
                                    value: format!("0:0{second}"),
                                },
                                ..Default::default()
                            }],
                            ..Default::default()
                        }])
                        .build(),
                    None,
                )
                .unwrap();
        }

        assert_eq!(IMMEDIATE_LAYOUTS.with(std::cell::Cell::get), 1);
    }

    #[test]
    fn native_control_hover_repaints_without_layout() {
        use bmux_tui::{event::MouseEvent, geometry::Point};
        use bmux_tui_runtime::Invalidation;

        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![Container {
                        str_id: Some("play".into()),
                        element: Element::Button { r#type: None },
                        width: Some(hyperchad_transformer::Number::Integer(80)),
                        height: Some(hyperchad_transformer::Number::Integer(32)),
                        children: vec![Container {
                            element: Element::Raw {
                                value: "Play".into(),
                            },
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        let bounds = program
            .committed
            .as_ref()
            .unwrap()
            .1
            .get("play")
            .unwrap()
            .bounds;
        let inside = Point::new(
            u16::try_from(bounds.x).unwrap(),
            u16::try_from(bounds.y).unwrap(),
        );

        let update = program
            .update(RuntimeEvent::Terminal(Event::Mouse(MouseEvent::new(
                MouseEventKind::Move,
                inside,
            ))))
            .unwrap();

        assert_ne!(update.invalidation, Invalidation::None, "hover repaints");
        assert!(!program.geometry_dirty);
        program.prepare().unwrap();
        assert_eq!(program.performance.full_layouts, 0);
        program.commit_prepared();
        assert!(!program.paint_dirty);
    }

    #[test]
    fn inert_pointer_motion_does_not_relayout_or_request_presentation() {
        use bmux_tui::{event::MouseEvent, geometry::Point};
        use bmux_tui_runtime::Invalidation;

        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("album".into()),
                    width: Some(hyperchad_transformer::Number::Integer(160)),
                    height: Some(hyperchad_transformer::Number::Integer(160)),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        let generation = program.state.generation();
        let bounds = program
            .committed
            .as_ref()
            .unwrap()
            .1
            .get("album")
            .unwrap()
            .bounds;
        for position in [Point::new(0, 0), Point::new(1, 1), Point::new(50, 30)] {
            let update = program
                .update(RuntimeEvent::Terminal(Event::Mouse(MouseEvent::new(
                    MouseEventKind::Move,
                    position,
                ))))
                .unwrap();
            assert_eq!(update.invalidation, Invalidation::None);
            assert!(!program.geometry_dirty);
            assert_eq!(program.state.generation(), generation);
            assert_eq!(
                program
                    .committed
                    .as_ref()
                    .unwrap()
                    .1
                    .get("album")
                    .unwrap()
                    .bounds,
                bounds
            );
        }
    }

    #[test]
    fn hover_on_descendant_uses_and_releases_ancestor_style_owner() {
        use bmux_tui::{event::MouseEvent, geometry::Point};
        use hyperchad_actions::{Action, ActionTrigger, ActionType, ElementTarget, StyleAction};

        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![Container {
                        str_id: Some("album".into()),
                        width: Some(hyperchad_transformer::Number::Integer(160)),
                        height: Some(hyperchad_transformer::Number::Integer(160)),
                        actions: vec![Action {
                            trigger: ActionTrigger::Hover,
                            effect: ActionType::Style {
                                target: ElementTarget::SelfTarget,
                                action: StyleAction::SetBackground(Some("#abcdef".into())),
                            }
                            .into(),
                        }],
                        children: vec![Container {
                            str_id: Some("cover".into()),
                            width: Some(hyperchad_transformer::Number::Integer(80)),
                            height: Some(hyperchad_transformer::Number::Integer(80)),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program
            .update(RuntimeEvent::Terminal(Event::Mouse(MouseEvent::new(
                MouseEventKind::Move,
                Point::new(0, 0),
            ))))
            .unwrap();
        assert_eq!(program.hover.as_deref(), Some("album"));
        assert!(program.state.root().children[0].background.is_some());
        assert!(program.geometry_dirty);
        program.prepare().unwrap();
        program.commit_prepared();
        program
            .update(RuntimeEvent::Terminal(Event::Mouse(MouseEvent::new(
                MouseEventKind::Move,
                Point::new(50, 30),
            ))))
            .unwrap();
        assert_eq!(program.hover, None);
        assert_eq!(program.state.root().children[0].background, None);
    }

    #[test]
    fn large_actionable_library_skips_unmatched_broadcast_and_outside_transactions() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        let mut program = program();
        let children = (0..193)
            .map(|index| Container {
                str_id: Some(format!("album-{index}")),
                actions: vec![Action {
                    trigger: ActionTrigger::Click,
                    effect: ActionType::Custom {
                        action: "open".into(),
                    }
                    .into(),
                }],
                ..Default::default()
            })
            .collect();
        program
            .apply_view(
                View::from(Container {
                    children,
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        // Any accidental transaction indexes all 194 nodes and fails this limit.
        // This is structural regression coverage, not a wall-clock assertion.
        program.actions = ActionEngine::new(
            program.state.generation(),
            ActionLimits {
                max_nodes: 1,
                ..Default::default()
            },
        );
        program.broadcast(&EventKind::Immediate, None).unwrap();
        for index in 0..193 {
            program
                .dispatch(&format!("album-{index}"), EventKind::ClickOutside, None)
                .unwrap();
        }
        assert!(program.pending.is_empty());
        assert!(!program.styles_changed);
    }

    #[test]
    fn event_admission_preserves_explicit_handlers_and_named_namespace() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        let handler = |trigger| Container {
            actions: vec![Action {
                trigger,
                effect: ActionType::Custom {
                    action: "handled".into(),
                }
                .into(),
            }],
            ..Default::default()
        };
        assert!(accepts_event(
            &handler(ActionTrigger::ClickOutside),
            &EventKind::ClickOutside
        ));
        assert!(accepts_event(
            &handler(ActionTrigger::Immediate),
            &EventKind::Immediate
        ));
        assert!(accepts_event(
            &handler(ActionTrigger::Resize),
            &EventKind::Resize
        ));
        assert!(!accepts_event(
            &handler(ActionTrigger::Event("click_outside".into())),
            &EventKind::ClickOutside
        ));
        assert!(accepts_event(
            &Container::default(),
            &EventKind::Named("registered".into())
        ));
        assert!(accepts_event(&Container::default(), &EventKind::Click));
    }

    #[test]
    fn completed_resource_reuses_fixed_geometry_but_not_pending_resize() {
        let mut program = program();
        program
            .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        // A real layout would reject this test-only bound. A resource-only
        // presentation must instead retain already committed fixed geometry.
        program.options.max_nodes = 0;
        program.resource_paint_only = true;
        program.prepare().unwrap();
        program.commit_prepared();
        program.resize(Size::new(100, 30));
        program.resource_paint_only = true;
        assert!(program.prepare().is_err());
    }

    #[test]
    fn retained_load_routes_skip_transactions_but_replacement_restarts_them() {
        use hyperchad_transformer_models::{Route, Selector, SwapStrategy};
        let mut program = program();
        let section = || Container {
            str_id: Some("load".into()),
            route: Some(Route::Get {
                route: "/load".into(),
                trigger: Some("load".into()),
                target: Selector::SelfTarget,
                strategy: SwapStrategy::This,
            }),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: vec![section()],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.pending.clear();
        program.actions = ActionEngine::new(
            program.state.generation(),
            ActionLimits {
                max_nodes: 1,
                ..Default::default()
            },
        );
        program.broadcast(&EventKind::Immediate, None).unwrap();
        assert!(program.pending.is_empty());
        program.actions = ActionEngine::new(program.state.generation(), ActionLimits::default());
        program
            .apply_view(View::from(section()), Some("load"))
            .unwrap();
        assert!(program.pending.iter().any(|work| matches!(
            work,
            Work::Host {
                completion: Completion::Request(_) | Completion::Read(_),
                ..
            }
        )));
    }

    fn artwork_image(key: &str, source: &str, lazy: bool) -> Container {
        Container {
            str_id: Some(key.into()),
            width: Some(hyperchad_transformer::Number::Integer(200)),
            height: Some(hyperchad_transformer::Number::Integer(200)),
            element: Element::Image {
                source: Some(source.into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: lazy.then_some(hyperchad_transformer_models::ImageLoading::Lazy),
                placeholder: None,
            },
            ..Default::default()
        }
    }

    fn complete_artwork(program: &mut BmuxProgram, key: &str, source: &str) {
        program.prepare().unwrap();
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            200,
            200,
            image::Rgba([91, 113, 157, 255]),
        ))
        .write_to(&mut encoded, image::ImageFormat::WebP)
        .unwrap();
        let generation = program.resource_epochs[key];
        program
            .pending
            .retain(|work| !matches!(work, Work::Resource { key: queued, .. } if queued == key));
        program
            .complete(
                generation,
                Completion::Resource {
                    key: key.into(),
                    source: source.into(),
                },
                Ok(HostResponse::Bytes(encoded.into_inner())),
            )
            .unwrap();
    }

    fn pending_wheel_program() -> BmuxProgram {
        pending_wheel_program_pages(1)
    }

    fn pending_wheel_program_pages(pages: usize) -> BmuxProgram {
        use hyperchad_transformer::Number;
        use hyperchad_transformer_models::{LayoutDirection, LayoutOverflow};
        let mut program = program();
        program.resize(Size::new(80, 24));
        program.set_graphics_available(true);
        let root = Container {
            direction: LayoutDirection::Column,
            children: vec![
                Container {
                    str_id: Some("scroll".into()),
                    width: Some(Number::Integer(640)),
                    height: Some(Number::Integer(320)),
                    overflow_y: LayoutOverflow::Scroll,
                    children: (0..pages * 100)
                        .map(|index| Container {
                            width: Some(Number::Integer(640)),
                            height: Some(Number::Integer(32)),
                            children: vec![Container {
                                element: Element::Text {
                                    value: format!("Album {index}"),
                                },
                                ..Default::default()
                            }],
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(640)),
                    height: Some(Number::Integer(48)),
                    children: vec![Container {
                        width: Some(Number::Integer(32)),
                        height: Some(Number::Integer(32)),
                        ..artwork_image("footer-cover", "/footer.webp", false)
                    }],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program.pending.clear();
        program
            .update(RuntimeEvent::Terminal(Event::Mouse(
                bmux_tui::event::MouseEvent::new(
                    MouseEventKind::ScrollDown,
                    bmux_tui::geometry::Point::new(10, 5),
                ),
            )))
            .unwrap();
        assert!(program.scroll_reuse);
        program
    }

    // Exercise admission through real layout/scroll/resource state, without
    // dispatching asynchronous commands (which would consume the queue under test).
    fn artwork_lookahead_program(rows: usize, row_height: i64) -> BmuxProgram {
        use hyperchad_transformer::Number;
        let mut program = program();
        program.resize(Size::new(80, 24));
        program.set_graphics_available(true);
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("scroll".into()),
                    width: Some(Number::Integer(640)),
                    height: Some(Number::Integer(320)),
                    overflow_y: hyperchad_transformer_models::LayoutOverflow::Scroll,
                    children: (0..rows)
                        .map(|index| Container {
                            width: Some(Number::Integer(640)),
                            height: Some(Number::Integer(row_height)),
                            ..artwork_image(
                                &format!("art-{index:03}"),
                                &format!("/art-{index:03}.webp"),
                                true,
                            )
                        })
                        .collect(),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        program
    }

    fn artwork_lookahead_scroll(program: &mut BmuxProgram, kind: MouseEventKind) {
        program.scroll_pointer(bmux_tui::event::MouseEvent::new(
            kind,
            bmux_tui::geometry::Point::new(10, 5),
        ));
        program.scroll_reuse = true;
        program.prepare().unwrap();
        program.commit_prepared();
    }

    fn queued_artwork(program: &BmuxProgram) -> Vec<String> {
        program
            .pending
            .iter()
            .filter_map(|work| match work {
                Work::Resource { key, .. } => Some(key.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn artwork_lookahead_scroll_admits_only_one_forward_viewport_and_keeps_partial_visible() {
        let mut program = artwork_lookahead_program(100, 32);
        assert!(
            !program.resources.contains_key("art-012"),
            "stationary is visible-only"
        );
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert_eq!(program.options.scroll_offsets["scroll"].y, 3);
        assert!(
            program.resource_visible.contains("art-001"),
            "partially clipped artwork is visible"
        );
        assert!(program.resource_visible.contains("art-011"));
        assert!(!program.resource_visible.contains("art-012"));
        assert!(
            program.resources.contains_key("art-012"),
            "one-viewport forward artwork must be admitted"
        );
        assert!(
            !program.resources.contains_key("art-022"),
            "never speculate beyond one viewport"
        );
        assert!(
            !program.resources.contains_key("art-000"),
            "do not retain queued artwork behind motion"
        );
    }

    #[test]
    fn artwork_lookahead_visible_precedes_speculation_and_semantic_fifo_is_unchanged() {
        let mut program = artwork_lookahead_program(100, 32);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert!(
            queued_artwork(&program)
                .iter()
                .any(|key| !program.resource_visible.contains(key))
        );
        program
            .pending
            .push_back(Work::Custom("first".into(), None));
        program
            .pending
            .push_back(Work::Custom("second".into(), None));
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert!(matches!(program.next_work(), Some(Work::Custom(name, _)) if name == "first"));
        assert!(matches!(program.next_work(), Some(Work::Custom(name, _)) if name == "second"));
        let mut speculative_seen = false;
        while let Some(Work::Resource { key, .. }) = program.next_work() {
            if program.resource_visible.contains(&key) {
                assert!(
                    !speculative_seen,
                    "newly visible artwork cannot wait behind speculation"
                );
            } else {
                speculative_seen = true;
            }
        }
        assert!(speculative_seen);
    }

    #[test]
    fn artwork_lookahead_direction_survives_resource_redraw_but_reversal_prunes_queue() {
        let mut program = artwork_lookahead_program(100, 32);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert!(program.resources.contains_key("art-012"));
        let epoch = program.resource_epochs["art-012"];
        program.resource_paint_only = true;
        program.prepare().unwrap();
        program.commit_prepared();
        assert_eq!(program.resource_epochs["art-012"], epoch);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollUp);
        assert_eq!(program.options.scroll_offsets["scroll"].y, 0);
        assert!(!program.resources.contains_key("art-012"));
        assert!(!queued_artwork(&program).contains(&"art-012".to_owned()));
        // Late completion of pruned speculative work cannot resurrect it.
        program
            .complete(
                epoch,
                Completion::Resource {
                    key: "art-012".into(),
                    source: "/art-012.webp".into(),
                },
                Ok(HostResponse::Bytes(footer_bytes())),
            )
            .unwrap();
        assert!(program.graphics.rgba("art-012").is_none());
        assert!(!program.resource_loaded.contains("art-012"));
    }

    #[test]
    fn artwork_lookahead_wheel_without_eligible_port_clears_motion() {
        let mut program = artwork_lookahead_program(100, 32);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert!(program.artwork_motion.is_some());
        program.scroll_pointer(bmux_tui::event::MouseEvent::new(
            MouseEventKind::ScrollDown,
            bmux_tui::geometry::Point::new(79, 23),
        ));
        assert!(program.artwork_motion.is_none());
    }

    #[test]
    fn artwork_lookahead_boundary_wheel_does_not_invent_motion() {
        let mut program = artwork_lookahead_program(100, 32);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollUp);
        assert_eq!(program.options.scroll_offsets["scroll"].y, 0);
        assert!(
            queued_artwork(&program)
                .iter()
                .all(|key| program.resource_visible.contains(key))
        );
        assert!(!program.resources.contains_key("art-012"));
    }

    #[test]
    fn artwork_lookahead_speculative_cap_never_caps_visible_admission() {
        let mut program = artwork_lookahead_program(500, 16);
        let mut root = program.state.root().clone();
        root.height = Some(hyperchad_transformer::Number::Integer(1600));
        program.resize(Size::new(80, 120));
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        assert!(program.resource_visible.len() > 32);
        assert!(
            program
                .resource_visible
                .iter()
                .all(|key| program.resources.contains_key(key))
        );
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        let queued = queued_artwork(&program);
        let speculative = queued
            .iter()
            .filter(|key| !program.resource_visible.contains(*key))
            .count();
        // A dense visible viewport may exhaust the 256-visit query budget;
        // zero speculative results are acceptable only with explicit truncation.
        let (scrollport, direction) = program.artwork_motion.as_ref().unwrap();
        let query = program
            .committed_projection
            .as_ref()
            .unwrap()
            .artwork_candidates(
                Some(scrollport),
                *direction,
                256,
                program.resource_visible.len().saturating_add(32),
            )
            .unwrap();
        assert!(query.visited <= 256);
        if speculative == 0 {
            assert!(
                query.truncated,
                "untruncated query must not silently omit forward work"
            );
        }
        assert!(speculative <= 32);
        assert!(program.resource_visible.len() > 32);
        assert!(
            program
                .resource_visible
                .iter()
                .all(|key| program.resources.contains_key(key))
        );
    }

    #[test]
    fn artwork_lookahead_context_reset_and_program_instances_are_independent() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let mut first = artwork_lookahead_program(100, 32);
        let second = artwork_lookahead_program(100, 32);
        let context = Arc::new(AtomicU64::new(1));
        let observed = Arc::clone(&context);
        Arc::get_mut(&mut first.shared)
            .unwrap()
            .config
            .resource_context = Some(Arc::new(move || observed.load(Ordering::SeqCst)));
        first.revalidate_resource_context().unwrap();
        first.prepare().unwrap();
        first.commit_prepared();
        artwork_lookahead_scroll(&mut first, MouseEventKind::ScrollDown);
        assert!(first.resources.contains_key("art-012"));
        assert!(!second.resources.contains_key("art-012"));
        let epoch = first.resource_epochs["art-012"];
        context.store(2, Ordering::SeqCst);
        first.revalidate_resource_context().unwrap();
        first.prepare().unwrap();
        first.commit_prepared();
        assert!(
            !first.resources.contains_key("art-012"),
            "context reset clears remembered direction"
        );
        first
            .complete(
                epoch,
                Completion::Resource {
                    key: "art-012".into(),
                    source: "/art-012.webp".into(),
                },
                Ok(HostResponse::Bytes(footer_bytes())),
            )
            .unwrap();
        assert!(first.graphics.rgba("art-012").is_none());
        assert_eq!(second.resource_context, None);
        assert_eq!(second.decode_permits.available_permits(), 4);
    }

    #[test]
    fn artwork_lookahead_source_alias_failure_is_not_retried_by_repeated_admission() {
        let mut program = artwork_lookahead_program(100, 32);
        let mut root = program.state.root().clone();
        if let Element::Image { source, .. } = &mut root.children[13].element {
            *source = Some("/art-012.webp".into());
        }
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        let aliases: Vec<_> = program
            .pending
            .iter()
            .filter_map(|work| match work {
                Work::Resource {
                    key,
                    source,
                    generation,
                } if source == "/art-012.webp" => Some((key.clone(), *generation)),
                _ => None,
            })
            .collect();
        assert_eq!(
            aliases.len(),
            1,
            "duplicate placements share one source request"
        );
        let (key, epoch) = &aliases[0];
        program
            .pending
            .retain(|work| !matches!(work, Work::Resource { key: queued, .. } if queued == key));
        program
            .complete(
                *epoch,
                Completion::Resource {
                    key: key.clone(),
                    source: "/art-012.webp".into(),
                },
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied").into()),
            )
            .unwrap();
        for _ in 0..3 {
            program.schedule_resources().unwrap();
            assert!(!program.pending.iter().any(|work| matches!(work,
                Work::Resource { source, .. } if source == "/art-012.webp")));
        }
        assert_eq!(program.resource_epochs[key], *epoch);
        assert!(program.graphics.rgba(key).is_none());
    }

    #[test]
    fn artwork_lookahead_baseline_replacement_clears_direction() {
        let mut program = artwork_lookahead_program(100, 32);
        artwork_lookahead_scroll(&mut program, MouseEventKind::ScrollDown);
        assert!(program.resources.contains_key("art-012"));
        let root = program.state.root().clone();
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        assert!(
            queued_artwork(&program)
                .iter()
                .all(|key| program.resource_visible.contains(key))
        );
    }

    #[test]
    fn warm_projection_program_path_is_viewport_bound_and_transactional() {
        let mut work = Vec::new();
        for pages in [1, 3, 10] {
            let mut program = pending_wheel_program_pages(pages);
            let baseline = Arc::clone(&program.committed.as_ref().unwrap().1);
            program.prepare().unwrap();
            assert!(program.candidate_projection.is_some());
            assert!(Arc::ptr_eq(&baseline, program.candidate.as_ref().unwrap()));
            let first = program.candidate_projection.as_ref().unwrap().clone();
            let mut buffer =
                bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
            program.paint(&mut PaintCx::new(&mut bmux_tui::frame::Frame::new(
                &mut buffer,
            )));
            let snapshot = program.performance_snapshot();
            eprintln!("warm program pages={pages} work={snapshot:?}");
            work.push(snapshot);
            program.commit_prepared();
            let committed = format!("{:?}", program.committed_node("scroll"));
            program
                .options
                .scroll_offsets
                .insert("scroll".into(), layout::ScrollOffset { x: 0, y: 6 });
            program.scroll_reuse = true;
            program.prepare().unwrap();
            assert_ne!(
                program
                    .candidate_projection
                    .as_ref()
                    .unwrap()
                    .geometry_node("scroll")
                    .unwrap()
                    .scroll_offset,
                first.geometry_node("scroll").unwrap().scroll_offset
            );
            program.discard_prepared();
            assert_eq!(committed, format!("{:?}", program.committed_node("scroll")));
            assert!(program.candidate_projection.is_none());
            assert!(Arc::ptr_eq(
                &baseline,
                &program.committed.as_ref().unwrap().1
            ));
        }
        assert_eq!(work[0].paint_visited, work[2].paint_visited);
        assert_eq!(work[0].controls_visited, work[2].controls_visited);
        assert_eq!(work[0].resource_visited, work[2].resource_visited);
        assert!(work[2].project_visited < work[0].project_visited * 3);
    }

    #[test]
    fn failed_full_baseline_then_wheel_retries_same_generation_without_reuse() {
        let mut program = pending_wheel_program();
        program.prepare().unwrap();
        program.commit_prepared();
        let baseline = Arc::clone(&program.committed.as_ref().unwrap().1);
        let generation = program.state.generation();
        let old_scene = format!("{:?}", program.committed_node("scroll"));
        // Model a same-generation intrinsic/metrics replacement, without changing
        // viewport or source identity (which would independently reject reuse).
        program.options.metrics.cell_width = 16.0;
        program.scroll_reuse = false;
        program.resource_paint_only = false;
        program.prepare().unwrap();
        assert!(program.baseline_pending);
        assert!(!Arc::ptr_eq(&baseline, program.candidate.as_ref().unwrap()));
        let desired = format!("{:?}", program.candidate.as_ref().unwrap().get("scroll"));
        program.discard_prepared();
        assert_eq!(program.state.generation(), generation);
        assert_eq!(old_scene, format!("{:?}", program.committed_node("scroll")));
        program.scroll_reuse = true;
        program.prepare().unwrap();
        assert!(
            program.candidate_projection.is_none(),
            "failed replacement must not authorize warm reuse"
        );
        assert_eq!(
            desired,
            format!("{:?}", program.candidate.as_ref().unwrap().get("scroll"))
        );
        assert!(Arc::ptr_eq(
            &baseline,
            &program.committed.as_ref().unwrap().1
        ));
        program.commit_prepared();
        assert!(!program.baseline_pending);
        assert!(!Arc::ptr_eq(
            &baseline,
            &program.committed.as_ref().unwrap().1
        ));
    }

    fn footer_bytes() -> Vec<u8> {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2,
            2,
            image::Rgba([91, 113, 157, 255]),
        ))
        .write_to(&mut encoded, image::ImageFormat::WebP)
        .unwrap();
        encoded.into_inner()
    }

    fn complete_pending_footer(program: &mut BmuxProgram, epoch: u64, bytes: Vec<u8>) {
        program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: epoch,
                work: Completion::Resource {
                    key: "footer-cover".into(),
                    source: "/footer.webp".into(),
                },
                result: Ok(HostResponse::Bytes(bytes)),
            }))
            .unwrap();
    }

    #[test]
    fn pending_wheel_resource_matches_full_layout_without_measurement() {
        let mut program = pending_wheel_program();
        let epoch = program.resource_epochs["footer-cover"];
        complete_pending_footer(&mut program, epoch, footer_bytes());
        assert!(
            program.scroll_reuse,
            "current bounded completion must retain wheel intent"
        );
        LEAF_MEASUREMENTS.with(|count| count.set(0));
        program.prepare().unwrap();
        assert_eq!(LEAF_MEASUREMENTS.with(std::cell::Cell::get), 0);
        let projected_tree = program.candidate_projection.as_ref().unwrap().clone();
        let mut buffer =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));
        assert_eq!(frame.images().len(), 1);
        let images = format!("{:?}", frame.images());
        let cells = format!("{buffer:?}");
        program.commit_prepared();
        // Force the ordinary full baseline, not another reprojection.
        program.geometry_dirty = true;
        program.scroll_reuse = false;
        program.resource_paint_only = false;
        LEAF_MEASUREMENTS.with(|count| count.set(0));
        program.prepare().unwrap();
        assert!(LEAF_MEASUREMENTS.with(std::cell::Cell::get) > 0);
        for node in &program.candidate.as_ref().unwrap().nodes {
            assert_eq!(
                format!("{:?}", projected_tree.node(&node.key).unwrap()),
                format!("{node:?}")
            );
        }
        for y in 0..24 {
            for x in 0..80 {
                assert_eq!(
                    projected_tree.hit_test(x, y).map(|node| &node.key),
                    program
                        .candidate
                        .as_ref()
                        .unwrap()
                        .hit_test(x, y)
                        .map(|node| &node.key)
                );
            }
        }
        let mut baseline =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut baseline);
        program.paint(&mut PaintCx::new(&mut frame));
        assert_eq!(format!("{:?}", frame.images()), images);
        assert_eq!(format!("{baseline:?}"), cells);
        assert_eq!(program.resource_epochs["footer-cover"], epoch);
        assert!(program.graphics.rgba("footer-cover").is_some());
    }

    #[test]
    fn pending_wheel_resource_rejects_invalidating_changes() {
        for case in 0..12 {
            let mut program = pending_wheel_program();
            let mut epoch = program.resource_epochs["footer-cover"];
            match case {
                0 => program.resize(Size::new(120, 40)),
                1 => {
                    program
                        .apply_view(View::from(Container::default()), None)
                        .unwrap();
                }
                2 => {
                    program
                        .update(RuntimeEvent::Terminal(Event::Mouse(
                            bmux_tui::event::MouseEvent::new(
                                MouseEventKind::Move,
                                bmux_tui::geometry::Point::new(1, 1),
                            ),
                        )))
                        .unwrap();
                }
                3 => epoch = epoch.wrapping_add(1),
                4 => {
                    program.state.mark_changed().unwrap();
                }
                5 => program.fixed_image_geometry = false,
                6 => program.resource_context = Some(123),
                8 => {
                    program.options.open_details.insert("changed".into(), true);
                }
                9 => {
                    program
                        .resources
                        .insert("footer-cover".into(), "/changed.webp".into());
                }
                10 => {
                    program
                        .update(RuntimeEvent::Terminal(Event::Mouse(
                            bmux_tui::event::MouseEvent::new(
                                MouseEventKind::Down(bmux_tui::event::MouseButton::Left),
                                bmux_tui::geometry::Point::new(1, 1),
                            ),
                        )))
                        .unwrap();
                }
                11 => program.stopping = true,
                _ => {}
            }
            complete_pending_footer(
                &mut program,
                epoch,
                if case == 7 { vec![0] } else { footer_bytes() },
            );
            assert!(
                !program.scroll_reuse,
                "case {case} must invalidate pending intent"
            );
        }
        let mut program = pending_wheel_program();
        program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: program.resource_epochs["footer-cover"],
                work: Completion::Resource {
                    key: "footer-cover".into(),
                    source: "/footer.webp".into(),
                },
                result: Err(std::io::Error::other("failed").into()),
            }))
            .unwrap();
        assert!(!program.scroll_reuse);
    }

    fn assert_visible_source_pixels(image: &bmux_tui::image::ImagePlacement, x: i64, y: i64) {
        let bmux_tui::image::ImagePayload::Pixels {
            bytes,
            width,
            height,
            ..
        } = &image.payload
        else {
            panic!("expected patterned source pixels");
        };
        let fit = image.pixel_rect(11.0, 23.0);
        // Unclipped reference: 128-square source fitted to 12x6 host cells.
        // Source crop coordinates must agree for every displayed pixel, not
        // merely the destination's bounding rectangle.
        for py in u32::from(image.destination.y) * 23..u32::from(image.destination.bottom()) * 23 {
            for px in u32::from(image.destination.x) * 11..u32::from(image.destination.right()) * 11
            {
                let actual = (
                    (f64::from(px) - fit.x) * f64::from(*width) / fit.width,
                    (f64::from(py) - fit.y) * f64::from(*height) / fit.height,
                );
                let expected = (
                    f64::from(i32::try_from(x).unwrap()).mul_add(-11.0, f64::from(px)) * 128.0
                        / 132.0,
                    (f64::from(py) - f64::from(i32::try_from(y).unwrap()).mul_add(23.0, 3.0))
                        * 128.0
                        / 132.0,
                );
                assert_eq!(actual, expected);
                if (0.0..128.0).contains(&actual.0) && (0.0..128.0).contains(&actual.1) {
                    let sample = |point: (f64, f64)| {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let index = (point.1.floor() as usize * 128 + point.0.floor() as usize) * 4;
                        &bytes[index..index + 4]
                    };
                    assert_eq!(sample(actual), sample(expected));
                }
            }
        }
    }

    #[test]
    fn resource_source_index_is_retained_until_source_identity_changes() {
        let mut program = program();
        program
            .apply_view(
                View::from(artwork_image("cover", "/first.webp", false)),
                None,
            )
            .unwrap();
        let first = program.image_sources();
        assert!(Arc::ptr_eq(&first, &program.image_sources()));
        let generation = program.state.generation();
        let Element::Image { source, .. } = &mut program.state.root_mut().element else {
            panic!("expected image");
        };
        *source = Some("/changed.webp".into());
        let changed = program.image_sources();
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(changed.nodes[0].1, "/changed.webp");
        assert_eq!(program.state.generation(), generation);
        assert!(Arc::ptr_eq(&changed, &program.image_sources()));
        program.state =
            ViewState::from_root(artwork_image("replacement", "/new.webp", false)).unwrap();
        let replaced = program.image_sources();
        assert!(!Arc::ptr_eq(&changed, &replaced));
        assert_eq!(replaced.nodes[0].0, "replacement");
    }

    #[test]
    fn native_artwork_is_clipped_around_overlay_and_restored_when_closed() {
        let mut program = program();
        program.set_graphics_available(true);
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        artwork_image("cover", "/cover.webp", false),
                        Container {
                            str_id: Some("overlay".into()),
                            background: Some(hyperchad_color::Color::from_hex("#222222")),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        complete_artwork(&mut program, "cover", "/cover.webp");
        program.prepare().unwrap();
        let tree = Arc::make_mut(program.candidate.as_mut().unwrap());
        let image = tree
            .nodes
            .iter_mut()
            .find(|node| node.key == "cover")
            .unwrap();
        image.content_bounds = layout::CellRect::new(2, 2, 12, 6);
        image.clip = layout::CellRect::new(0, 0, 80, 24);
        let panel = tree
            .nodes
            .iter_mut()
            .find(|node| node.key == "overlay")
            .unwrap();
        panel.bounds = layout::CellRect::new(6, 3, 4, 3);
        panel.clip = layout::CellRect::new(0, 0, 80, 24);
        for (visible, full_cover) in [(true, false), (true, true), (false, true)] {
            let tree = Arc::make_mut(program.candidate.as_mut().unwrap());
            let overlay = tree.nodes.last_mut().unwrap();
            overlay.visible = visible;
            if full_cover {
                overlay.bounds = layout::CellRect::new(0, 0, 80, 24);
            }
            let cover = overlay.bounds;
            let mut buffer =
                bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
            let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
            program.paint(&mut PaintCx::new(&mut frame));
            assert_eq!(
                frame.images().len(),
                if !visible {
                    1
                } else if full_cover {
                    0
                } else {
                    4
                }
            );
            let mut keys = BTreeSet::new();
            let mut area = 0_u32;
            for contribution in frame.images() {
                let ImageContribution::Present(image) = contribution else {
                    panic!("expected present")
                };
                assert!(keys.insert(image.key.as_str()));
                let rect = image.destination;
                area += u32::from(rect.width) * u32::from(rect.height);
                assert_eq!(
                    image.allocation,
                    image_allocation(layout::CellRect::new(2, 2, 12, 6))
                );
                if visible {
                    let intersection = layout::CellRect::new(
                        i64::from(rect.x),
                        i64::from(rect.y),
                        u64::from(rect.width),
                        u64::from(rect.height),
                    )
                    .intersection(cover);
                    assert!(intersection.width == 0 || intersection.height == 0);
                }
            }
            assert_eq!(
                area,
                if !visible {
                    72
                } else if full_cover {
                    0
                } else {
                    60
                }
            );
        }
    }

    #[test]
    fn signed_image_allocation_survives_terminal_and_header_clipping() {
        let mut program = program();
        program.set_graphics_available(true);
        program
            .apply_view(
                View::from(artwork_image("cover", "/cover.webp", false)),
                None,
            )
            .unwrap();
        complete_artwork(&mut program, "cover", "/cover.webp");
        let pixels: Vec<u8> = (0_u8..128)
            .flat_map(|row| (0_u8..128).flat_map(move |col| [row, col, row ^ col, 255]))
            .collect();
        program
            .graphics
            .register_rgba("cover", 128, 128, pixels)
            .unwrap();
        program.prepare().unwrap();
        let mut placement_identity = None;
        for (x, y, clip_y) in [(20, 2, 0), (20, -1, 0), (-2, 2, 0), (-2, -1, 3), (20, 0, 3)] {
            let tree = Arc::make_mut(program.candidate.as_mut().unwrap());
            let node = tree
                .nodes
                .iter_mut()
                .find(|node| node.key == "cover")
                .unwrap();
            node.content_bounds = layout::CellRect::new(x, y, 12, 6);
            node.clip = layout::CellRect::new(0, clip_y, 80, 24);
            let before = format!("{tree:?}");
            let hits: Vec<_> = (0..24)
                .flat_map(|cy| (0..80).map(move |cx| (cx, cy)))
                .map(|(cx, cy)| tree.hit_test(cx, cy).map(|node| node.key.clone()))
                .collect();
            let mut buffer =
                bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
            let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
            program.paint(&mut PaintCx::new(&mut frame));
            let ImageContribution::Present(image) = &frame.images()[0] else {
                panic!("expected image");
            };
            let identity = (image.key.clone(), image.payload.clone());
            if let Some(expected) = &placement_identity {
                assert_eq!(
                    &identity, expected,
                    "scrolling/clipping must preserve the retained image identity and content"
                );
            } else {
                placement_identity = Some(identity);
            }
            let allocation = image.allocation.unwrap();
            assert_eq!(
                (
                    i64::from(allocation.x),
                    i64::from(allocation.y),
                    allocation.width,
                    allocation.height
                ),
                (x, y, 12, 6)
            );
            let fit = image.pixel_rect(11.0, 23.0);
            assert_eq!(
                (fit.width, fit.height),
                (132.0, 132.0),
                "clipping must never refit the source"
            );
            assert!(allocation.covers(image.destination));
            assert_visible_source_pixels(image, x, y);
            let tree = program.candidate.as_ref().unwrap();
            assert_eq!(
                format!("{tree:?}"),
                before,
                "paint must not move text or geometry"
            );
            let after: Vec<_> = (0..24)
                .flat_map(|cy| (0..80).map(move |cx| (cx, cy)))
                .map(|(cx, cy)| tree.hit_test(cx, cy).map(|node| node.key.clone()))
                .collect();
            assert_eq!(after, hits);
        }
    }

    #[test]
    fn image_allocation_rejects_overflow_and_offscreen_is_not_painted() {
        for bounds in [
            layout::CellRect::new(i64::MIN, 0, 12, 6),
            layout::CellRect::new(i64::MAX, 0, 12, 6),
            layout::CellRect::new(0, i64::MIN, 12, 6),
            layout::CellRect::new(0, i64::MAX, 12, 6),
            layout::CellRect::new(0, 0, u64::MAX, 6),
            layout::CellRect::new(0, 0, 12, u64::MAX),
        ] {
            assert!(image_allocation(bounds).is_none());
        }
        assert_eq!(
            image_allocation(layout::CellRect::new(0, 0, 12, 6))
                .unwrap()
                .x,
            0
        );
        let mut program = program();
        program.set_graphics_available(true);
        program
            .apply_view(
                View::from(artwork_image("cover", "/cover.webp", false)),
                None,
            )
            .unwrap();
        complete_artwork(&mut program, "cover", "/cover.webp");
        for bounds in [
            layout::CellRect::new(-12, 0, 12, 6),
            layout::CellRect::new(0, -6, 12, 6),
            layout::CellRect::new(80, 0, 12, 6),
            layout::CellRect::new(0, 24, 12, 6),
            layout::CellRect::new(0, 0, 0, 6),
            layout::CellRect::new(0, 0, 12, 0),
        ] {
            program.prepare().unwrap();
            let node = program
                .candidate
                .as_mut()
                .map(Arc::make_mut)
                .unwrap()
                .nodes
                .iter_mut()
                .find(|node| node.key == "cover")
                .unwrap();
            node.content_bounds = bounds;
            node.clip = layout::CellRect::new(0, 0, 80, 24);
            let mut buffer =
                bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
            let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
            program.paint(&mut PaintCx::new(&mut frame));
            assert!(frame.images().is_empty(), "offscreen/empty {bounds:?}");
        }
    }

    #[test]
    fn footer_completion_is_present_on_next_paint_and_retained_with_same_key() {
        use hyperchad_transformer::Number;
        use hyperchad_transformer_models::Position;

        for (width, height) in [(80, 24), (120, 40), (140, 60)] {
            let mut program = program();
            program.set_graphics_available(true);
            program.options.viewport = Size::new(width, height);
            let mut cover = artwork_image("footer-cover", "/footer.webp", false);
            cover.width = Some(Number::Integer(32));
            cover.height = Some(Number::Integer(32));
            program
                .apply_view(
                    View::from(Container {
                        children: vec![Container {
                            str_id: Some("footer".into()),
                            position: Some(Position::Fixed),
                            bottom: Some(Number::Integer(0)),
                            width: Some(Number::Integer(640)),
                            height: Some(Number::Integer(48)),
                            children: vec![cover],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    None,
                )
                .unwrap();
            program.prepare().unwrap();
            assert!(program.graphics.rgba("footer-cover").is_none());
            assert!(
                program.pending.iter().any(
                    |work| matches!(work, Work::Resource { key, .. } if key == "footer-cover")
                )
            );
            let mut buffer =
                bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, width, height));
            let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
            program.paint(&mut PaintCx::new(&mut frame));
            assert!(
                frame.images().is_empty(),
                "pending is not a ready placement"
            );
            program.commit_prepared();
            let geometry = format!("{:?}", program.committed);
            let epoch = program.resource_epochs["footer-cover"];
            let mut encoded = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                2,
                2,
                image::Rgba([91, 113, 157, 255]),
            ))
            .write_to(&mut encoded, image::ImageFormat::WebP)
            .unwrap();
            program.pending.clear();
            program
                .update(RuntimeEvent::Message(Message::Completed {
                    generation: epoch,
                    work: Completion::Resource {
                        key: "footer-cover".into(),
                        source: "/footer.webp".into(),
                    },
                    result: Ok(HostResponse::Bytes(encoded.into_inner())),
                }))
                .unwrap();
            let pixels = program.graphics.rgba("footer-cover").unwrap().2.to_vec();
            let mut previous = None;
            for _ in 0..2 {
                program.prepare().unwrap();
                let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
                program.paint(&mut PaintCx::new(&mut frame));
                assert_eq!(
                    frame.images().len(),
                    1,
                    "ready footer must paint immediately"
                );
                let placement = format!("{:?}", frame.images());
                if let Some(previous) = &previous {
                    assert_eq!(
                        &placement, previous,
                        "same-key next paint must retain placement"
                    );
                }
                previous = Some(placement);
                program.commit_prepared();
                assert_eq!(format!("{:?}", program.committed), geometry);
                assert_eq!(program.resource_epochs["footer-cover"], epoch);
                assert_eq!(program.graphics.rgba("footer-cover").unwrap().2, pixels);
                assert!(
                    program.pending.is_empty(),
                    "ready resource must not refetch"
                );
            }
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercise committed-scene resource selection through one complete visibility/invalidation lifecycle"
    )]
    fn committed_projection_resource_revalidation_stays_local_and_preserves_transitions() {
        use hyperchad_transformer::Number;
        use hyperchad_transformer_models::LayoutOverflow;
        let mut program = program();
        let root = Container {
            str_id: Some("scroll".into()),
            width: Some(Number::Integer(640)),
            height: Some(Number::Integer(320)),
            overflow_y: LayoutOverflow::Scroll,
            children: (0..100)
                .map(|index| Container {
                    width: Some(Number::Integer(640)),
                    height: Some(Number::Integer(160)),
                    children: vec![Container {
                        width: Some(Number::Integer(64)),
                        height: Some(Number::Integer(64)),
                        ..artwork_image(
                            &format!("art-{index}"),
                            &format!("/cover-{index}.webp"),
                            true,
                        )
                    }],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        complete_artwork(&mut program, "art-0", "/cover-0.webp");
        let serial = program.resource_epochs["art-0"];
        program.commit_prepared();
        program
            .options
            .scroll_offsets
            .insert("scroll".into(), layout::ScrollOffset { x: 0, y: 3 });
        program.scroll_reuse = true;
        program.prepare().unwrap();
        program.commit_prepared();
        assert!(program.candidate_projection.is_none());
        let committed_count = program
            .committed_projection
            .as_ref()
            .unwrap()
            .visible_nodes()
            .len();
        assert!(program.resource_projection().is_some());
        // Revalidation runs before next candidate exists: it must not scan 100
        // images or cancel/re-admit the committed viewport's queued artwork.
        let visible = program.resource_visible.clone();
        program.scroll_reuse = true;
        program.prepare().unwrap();
        let next_count = program
            .candidate_projection
            .as_ref()
            .unwrap()
            .visible_nodes()
            .len();
        assert!(committed_count > 0);
        assert_eq!(program.performance.resource_visited, next_count);
        assert_eq!(program.performance.retained_nodes, next_count);
        assert_eq!(program.resource_visible, visible);
        program.commit_prepared();
        program.graphics.remove("art-0");
        program
            .options
            .scroll_offsets
            .insert("scroll".into(), layout::ScrollOffset { x: 0, y: 200 });
        program.scroll_reuse = true;
        program.prepare().unwrap();
        assert!(!program.resource_visible.contains("art-0"));
        let departed = program.resource_visible.clone();
        assert!(
            program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Resource { key, .. } if departed.contains(key)))
        );
        program.commit_prepared();
        program
            .options
            .scroll_offsets
            .insert("scroll".into(), layout::ScrollOffset { x: 0, y: 3 });
        program.scroll_reuse = true;
        program.prepare().unwrap();
        assert!(program.resource_visible.contains("art-0"));
        assert!(
            program.resource_epochs["art-0"] > serial,
            "evicted artwork must reload on reentry"
        );
        assert!(
            program
                .pending
                .iter()
                .all(|work| !matches!(work, Work::Resource { key, .. } if departed.contains(key)))
        );
        program.commit_prepared();
        // Changed context/viewport/source cannot borrow the old projection.
        program.resource_context = Some(77);
        assert!(program.resource_projection().is_none());
        program.resource_context = None;
        program.options.viewport.width += 1;
        assert!(program.resource_projection().is_none());
        program.options.viewport.width -= 1;
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        assert!(program.resource_projection().is_none());
        program.prepare().unwrap();
        assert!(program.resources.is_empty());
        assert!(program.resource_epochs.is_empty());
        assert!(program.resource_visible.is_empty());
        assert!(
            program
                .pending
                .iter()
                .all(|work| !matches!(work, Work::Resource { .. }))
        );
    }

    #[test]
    fn evicted_artwork_reloads_once_on_reveal_without_pressure_retry_loop() {
        let mut program = program();
        program.graphics = GraphicsStore::new(crate::graphics::GraphicsLimits {
            max_entries: 1,
            ..Default::default()
        });
        program
            .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
            .unwrap();
        program.prepare().unwrap();
        complete_artwork(&mut program, "art", "/cover.webp");
        let serial = program.resource_epochs["art"];
        program
            .graphics
            .register_rgba("pressure", 200, 200, vec![255; 200 * 200 * 4])
            .unwrap();
        assert!(program.graphics.rgba("art").is_none());
        for _ in 0..3 {
            program.prepare().unwrap();
            assert!(
                program.pending.is_empty(),
                "cache pressure must not spin fetches"
            );
        }
        // Fully clipped viewport, then reveal the same node/source again.
        program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
        program.prepare().unwrap();
        program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
        program.prepare().unwrap();
        assert!(program.resource_epochs["art"] > serial);
        assert_eq!(program.pending.len(), 1);
        program.prepare().unwrap();
        assert_eq!(program.pending.len(), 1, "one reload admission only");
        complete_artwork(&mut program, "art", "/cover.webp");
        assert!(program.graphics.rgba("art").is_some());
    }

    #[test]
    fn recreated_artwork_nodes_reuse_bounded_context_scoped_source_cache() {
        let mut program = program();
        program
            .apply_view(View::from(artwork_image("old", "/cover.webp", false)), None)
            .unwrap();
        complete_artwork(&mut program, "old", "/cover.webp");
        let serial = program.resource_serial;
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        assert!(program.resources.is_empty());
        assert!(program.graphics.rgba("old").is_some());
        program
            .apply_view(View::from(artwork_image("new", "/cover.webp", false)), None)
            .unwrap();
        program.prepare().unwrap();
        assert!(program.graphics.rgba("new").is_some());
        assert_eq!(
            program.resource_serial, serial,
            "no network admission on cached return"
        );
        assert!(program.pending.is_empty());
        // A context change must purge cached resources even without live DOM nodes.
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        program.resource_context = Some(123);
        program.revalidate_resource_context().unwrap();
        assert!(program.graphics.rgba("old").is_none());
        assert!(program.graphics.rgba("new").is_none());
        assert!(program.resource_sources.is_empty());
        program
            .apply_view(View::from(artwork_image("new", "/cover.webp", false)), None)
            .unwrap();
        program.prepare().unwrap();
        assert!(program.resource_serial > serial);
    }

    #[test]
    fn offscreen_queued_lazy_artwork_releases_admission_for_next_reveal() {
        let mut program = program();
        program
            .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
            .unwrap();
        program.prepare().unwrap();
        assert_eq!(program.pending.len(), 1);
        let serial = program.resource_epochs["art"];
        program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
        program.prepare().unwrap();
        assert!(program.pending.is_empty());
        assert!(!program.resources.contains_key("art"));
        program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
        program.prepare().unwrap();
        assert_eq!(program.pending.len(), 1);
        assert!(program.resource_epochs["art"] > serial);
    }

    #[test]
    fn failed_artwork_is_not_retried_on_reveal_or_unrelated_cache_eviction() {
        for response in [
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied").into()),
            Ok(HostResponse::Bytes(b"invalid raster".to_vec())),
        ] {
            let mut program = program();
            program
                .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
                .unwrap();
            program.prepare().unwrap();
            let serial = program.resource_epochs["art"];
            program.pending.clear();
            program
                .complete(
                    serial,
                    Completion::Resource {
                        key: "art".into(),
                        source: "/cover.webp".into(),
                    },
                    response,
                )
                .unwrap();
            program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
            program.prepare().unwrap();
            program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
            program.prepare().unwrap();
            assert_eq!(program.resource_epochs["art"], serial);
            assert!(program.pending.is_empty());
            assert!(!program.resource_loaded.contains("art"));
        }
    }

    #[test]
    fn active_lazy_artwork_keeps_identity_when_scrolled_offscreen() {
        let mut program = program();
        program
            .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
            .unwrap();
        program.prepare().unwrap();
        let serial = program.resource_epochs["art"];
        // Removing from the pending queue models dispatch into an active lane.
        program.pending.clear();
        program.resource_active = 1;
        program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
        program.prepare().unwrap();
        assert_eq!(program.resource_active, 1);
        assert_eq!(program.resource_epochs["art"], serial);
        complete_artwork(&mut program, "art", "/cover.webp");
        assert_eq!(program.resource_active, 0);
        assert!(program.graphics.rgba("art").is_some());
        program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
        program.prepare().unwrap();
        assert!(program.pending.is_empty());
    }

    #[test]
    fn detached_source_index_stays_within_graphics_lru_budget() {
        let mut program = program();
        program.graphics = GraphicsStore::new(crate::graphics::GraphicsLimits {
            max_entries: 2,
            max_total_bytes: 2 * 200 * 200 * 4,
            ..Default::default()
        });
        for index in 0..6 {
            let key = format!("art-{index}");
            let source = format!("/cover-{index}.webp");
            program
                .apply_view(View::from(artwork_image(&key, &source, false)), None)
                .unwrap();
            complete_artwork(&mut program, &key, &source);
            program
                .apply_view(View::from(Container::default()), None)
                .unwrap();
            assert!(program.resource_sources.len() <= 2);
            assert!(
                program
                    .resource_sources
                    .keys()
                    .all(|key| program.graphics.rgba(key).is_some())
            );
        }
        assert!(program.graphics.rgba("art-0").is_none());
        assert!(program.graphics.rgba("art-5").is_some());
        assert!(program.resources.is_empty());
        assert!(program.resource_loaded.is_empty());
    }

    #[test]
    fn failed_eviction_reload_becomes_negative_admission_not_reveal_retry() {
        let mut program = program();
        program
            .apply_view(View::from(artwork_image("art", "/cover.webp", true)), None)
            .unwrap();
        program.prepare().unwrap();
        complete_artwork(&mut program, "art", "/cover.webp");
        program.graphics.remove("art");
        program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
        program.prepare().unwrap();
        program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
        program.prepare().unwrap();
        let serial = program.resource_epochs["art"];
        program.pending.clear();
        program
            .complete(
                serial,
                Completion::Resource {
                    key: "art".into(),
                    source: "/cover.webp".into(),
                },
                Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied").into()),
            )
            .unwrap();
        for _ in 0..3 {
            program.options.viewport = bmux_tui::geometry::Size::new(0, 0);
            program.prepare().unwrap();
            program.options.viewport = bmux_tui::geometry::Size::new(80, 24);
            program.prepare().unwrap();
            assert!(program.pending.is_empty());
            assert_eq!(program.resource_epochs["art"], serial);
        }
    }

    #[test]
    fn cached_back_replacement_counts_two_document_applications() {
        let mut program = program();
        program.location = "/before".into();
        let root = Container {
            str_id: Some("shared".into()),
            children: vec![Container {
                str_id: Some("child".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        program.apply_view(View::from(root.clone()), None).unwrap();
        program.cache_current(false);
        program.location = "/after".into();
        let generation = program.state.generation();
        HISTORY_APPLY_WORK.with(|work| work.set(0));
        program.restore_history(false).unwrap();
        assert_eq!(program.state.root(), &root);
        assert!(program.state.generation() > generation);
        assert_eq!(program.node_epochs["shared"], program.state.generation());
        HISTORY_APPLY_WORK.with(|work| assert_eq!(work.get(), 2));
    }

    #[test]
    fn correlated_navigation_and_history_restore_exact_document_without_load_replay() {
        let mut program = program();
        program.location = "/albums?sort=name".into();
        program
            .apply_view(
                View::from(artwork_image("cover", "/cover.webp", false)),
                None,
            )
            .unwrap();
        program
            .options
            .scroll_offsets
            .insert("main".into(), layout::ScrollOffset { x: 0, y: 42 });
        let albums = program.state.root().clone();
        program.navigation_pending =
            Some((7, "/album?albumId=2250".into(), program.resource_context));
        program
            .complete_navigation(
                6,
                "/album?albumId=2250".into(),
                Some(View::from(Container::default())),
            )
            .unwrap();
        assert_eq!(program.state.root(), &albums);
        program
            .complete_navigation(7, "/wrong".into(), Some(View::from(Container::default())))
            .unwrap();
        assert_eq!(program.state.root(), &albums);
        program
            .complete_navigation(
                7,
                "/album?albumId=2250".into(),
                Some(View::from(Container {
                    str_id: Some("detail".into()),
                    ..Default::default()
                })),
            )
            .unwrap();
        let generation = program.state.generation();
        assert_eq!(program.history_back.len(), 1);
        program.restore_history(false).unwrap();
        assert_eq!(program.location, "/albums?sort=name");
        assert_eq!(program.state.root(), &albums);
        assert_eq!(program.options.scroll_offsets["main"].y, 42);
        assert!(program.state.generation() > generation);
        assert!(program.navigation_pending.is_none());
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Navigate(_)))
        );
        program.restore_history(true).unwrap();
        assert_eq!(program.location, "/album?albumId=2250");
        assert_eq!(program.state.root().str_id.as_deref(), Some("detail"));
    }

    #[test]
    fn page_titles_are_accepted_and_leave_the_terminal_alone() {
        // The presenter owns terminal output, so a title is a documented no-op.
        let mut program = program();
        program
            .apply_unsolicited(
                View::from(Container {
                    str_id: Some("albums".into()),
                    ..Default::default()
                })
                .with_title("Albums - MoosicBox"),
                None,
            )
            .unwrap();
        assert_eq!(program.state.root().str_id.as_deref(), Some("albums"));
    }

    #[test]
    fn the_newest_navigation_wins_across_app_pages_and_link_navigations() {
        use hyperchad_renderer::NavigationSequence;

        fn page(id: &str, sequence: Option<u64>) -> View {
            View {
                sequence: sequence.map(NavigationSequence),
                ..View::from(Container {
                    str_id: Some(id.into()),
                    ..Default::default()
                })
            }
        }
        let shown = |program: &BmuxProgram| program.state.root().str_id.clone();
        let mut program = program();
        // A link started at 2 shows its page; the App's page from 1 is late.
        program.navigation_pending = Some((1, "/albums".into(), program.resource_context));
        program
            .complete_navigation(1, "/albums".into(), Some(page("albums", Some(2))))
            .unwrap();
        program
            .apply_unsolicited(page("app", Some(1)), None)
            .unwrap();
        assert_eq!(shown(&program).as_deref(), Some("albums"));
        // Partial updates still apply, whatever their stamp.
        program
            .apply_unsolicited(
                View {
                    sequence: Some(NavigationSequence(1)),
                    fragments: vec![
                        Container {
                            str_id: Some("albums".into()),
                            children: vec![Container {
                                str_id: Some("status".into()),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }
                        .into(),
                    ],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        assert!(program.state.find_node("status").is_some());
        // An App page from 4 beats a link started at 3 that completes later.
        program.navigation_pending = Some((2, "/slow".into(), program.resource_context));
        program
            .apply_unsolicited(page("app", Some(4)), None)
            .unwrap();
        assert_eq!(shown(&program).as_deref(), Some("app"));
        program
            .complete_navigation(2, "/slow".into(), Some(page("slow", Some(3))))
            .unwrap();
        assert_eq!(shown(&program).as_deref(), Some("app"));
        assert_eq!(program.location, "/albums");
        // Unstamped pages always apply.
        program
            .apply_unsolicited(page("plain", None), None)
            .unwrap();
        assert_eq!(shown(&program).as_deref(), Some("plain"));
    }

    #[test]
    fn navigation_failure_and_context_change_never_commit_or_restore_stale_document() {
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(1));
        let observed = Arc::clone(&epoch);
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        let mut program = BmuxProgram::new(
            BmuxConfig {
                resource_context: Some(Arc::new(move || {
                    observed.load(std::sync::atomic::Ordering::SeqCst)
                })),
                ..Default::default()
            },
            actions,
            resize,
        );
        program.revalidate_resource_context().unwrap();
        program.location = "/albums".into();
        program.history_document_valid = true;
        program.cache_current(false);
        assert_eq!(program.history_back.len(), 1);
        program.navigation_pending = Some((1, "/detail".into(), program.resource_context));
        program
            .complete_navigation(1, "/detail".into(), None)
            .unwrap();
        assert_eq!(program.location, "/albums");
        assert_eq!(
            program.history_back.len(),
            1,
            "failed navigation preserves legitimate history"
        );
        program.navigation_pending = Some((2, "/detail".into(), program.resource_context));
        epoch.store(2, std::sync::atomic::Ordering::SeqCst);
        // A completion is itself an observation boundary: no explicit wake needed.
        program
            .complete_navigation(2, "/detail".into(), Some(View::from(Container::default())))
            .unwrap();
        assert!(program.history_back.is_empty());
        assert!(program.history_forward.is_empty());
        assert!(program.navigation_pending.is_none());
        assert_eq!(program.location, "/albums");
        program.restore_history(false).unwrap();
        assert_eq!(program.location, "/albums");
    }

    #[test]
    fn history_restoration_does_not_replay_immediate_routes_on_later_partial() {
        let mut program = program();
        program.location = "/albums".into();
        let root = Container {
            str_id: Some("albums".into()),
            route: Some(hyperchad_transformer_models::Route::Get {
                route: "/populate".into(),
                trigger: Some("load".into()),
                target: hyperchad_transformer_models::Selector::SelfTarget,
                strategy: hyperchad_transformer_models::SwapStrategy::Children,
            }),
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.pending.clear();
        program.completed_loads.insert("albums".into());
        program.cache_current(false);
        program.location = "/detail".into();
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        program.restore_history(false).unwrap();
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Host { .. }))
        );
        program.broadcast(&EventKind::Immediate, None).unwrap();
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Host { .. }))
        );
    }

    #[test]
    fn history_restores_unfinished_load_get_once_under_fresh_ownership() {
        let mut program = program();
        program.location = "/albums".into();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("pending-albums".into()),
                    route: Some(hyperchad_transformer_models::Route::Get {
                        route: "/populate".into(),
                        trigger: Some("load".into()),
                        target: hyperchad_transformer_models::Selector::SelfTarget,
                        strategy: hyperchad_transformer_models::SwapStrategy::Children,
                    }),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        let old = program
            .pending
            .iter()
            .find_map(|work| {
                if let Work::Host {
                    completion: Completion::Request(request) | Completion::Read(request),
                    ..
                } = work
                {
                    Some(request.clone())
                } else {
                    None
                }
            })
            .unwrap();
        program.cache_current(false);
        program.invalidate_document_work();
        program.location = "/detail".into();
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        program.restore_history(false).unwrap();
        let requests: Vec<_> = program
            .pending
            .iter()
            .filter_map(|work| {
                if let Work::Host {
                    completion: Completion::Request(request) | Completion::Read(request),
                    ..
                } = work
                {
                    Some(request.clone())
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(requests.len(), 1);
        let request = requests.into_iter().next().unwrap();
        assert_ne!(request.source.generation, old.source.generation);
        assert_eq!(request.method, "GET");
        program.pending.clear();
        program
            .complete(
                request.source.generation,
                Completion::Request(request),
                Ok(HostResponse::View(View::from(Container {
                    str_id: Some("loaded".into()),
                    ..Default::default()
                }))),
            )
            .unwrap();
        assert!(program.state.find_node("loaded").is_some());
        assert!(program.completed_loads.contains("pending-albums"));
        program.broadcast(&EventKind::Immediate, None).unwrap();
        assert!(
            !program
                .pending
                .iter()
                .any(|work| matches!(work, Work::Host { .. }))
        );
    }

    #[test]
    fn explicitly_registered_artwork_survives_first_visible_admission() {
        let mut program = program();
        program
            .apply_view(
                View::from(artwork_image("registered", "/cover.webp", false)),
                None,
            )
            .unwrap();
        program
            .graphics
            .register_rgba("registered", 1, 1, vec![91, 113, 157, 255])
            .unwrap();
        program.prepare().unwrap();
        assert_eq!(
            program.graphics.rgba("registered").unwrap().2,
            &[91, 113, 157, 255]
        );
        assert!(
            program.pending.is_empty(),
            "registered pixels must not schedule a destructive fetch"
        );
        assert!(program.resource_loaded.contains("registered"));
        program
            .apply_view(
                View::from(artwork_image("registered", "/different.webp", false)),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        assert!(
            program.graphics.rgba("registered").is_none(),
            "changed source must not inherit registered pixels"
        );
        assert!(program.pending.iter().any(
            |work| matches!(work, Work::Resource { source, .. } if source == "/different.webp")
        ));
    }

    #[test]
    fn eager_offscreen_aliases_do_not_fill_or_cycle_the_graphics_cache() {
        let mut program = program();
        let image = |index| Container {
            str_id: Some(format!("eager-{index}")),
            element: Element::Image {
                source: Some("/public/img/no-image-available.svg".into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: None,
            },
            width: Some(hyperchad_transformer::Number::Integer(200)),
            height: Some(hyperchad_transformer::Number::Integer(200)),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: (0..100).map(image).collect(),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert!(
            program.resources.is_empty(),
            "all images wait for actual geometry"
        );
        program.prepare().unwrap();
        let visible = program.resource_visible.len();
        assert!(visible > 0 && visible < 100);
        let key = program.resources.keys().next().unwrap().clone();
        let source = program.resources[&key].clone();
        program.complete_resource(
            key,
            source,
            include_bytes!("../../../../app/native/public/img/no-image-available.svg"),
        );
        program.pending.clear();
        program.schedule_resources().unwrap();
        let bytes = program.graphics.resident_bytes();
        assert!(
            bytes < 4 * 1024 * 1024,
            "visible aliases must use display-sized rasters"
        );
        for _ in 0..10 {
            program.schedule_resources().unwrap();
        }
        assert_eq!(program.graphics.resident_bytes(), bytes);
        assert!(
            program.pending.is_empty(),
            "idle scans must not refetch or churn aliases"
        );
        assert!(program.graphics.len() <= visible);
    }

    #[test]
    fn navigation_dispatches_while_ordered_host_work_is_busy() {
        let mut program = program();
        program.active = true;
        program.pending.push_back(Work::Navigate("/albums".into()));
        program
            .pending
            .push_back(Work::Navigate("/settings".into()));
        let update = program.drive(Update::none());
        assert_eq!(update.commands.len(), 1);
        assert!(
            program.active,
            "navigation must not release the ordered effect lane"
        );
        assert!(program.pending.is_empty());
    }

    #[test]
    fn lazy_placeholder_grid_only_loads_visible_unique_sources() {
        let mut program = program();
        let image = |index| Container {
            str_id: Some(format!("placeholder-{index}")),
            width: Some(hyperchad_transformer::Number::Integer(32)),
            height: Some(hyperchad_transformer::Number::Integer(32)),
            element: Element::Image {
                source: Some("/album.svg".into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: Some(hyperchad_transformer_models::ImageLoading::Lazy),
                placeholder: None,
            },
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: (0..100).map(image).collect(),
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert!(
            program.resources.is_empty(),
            "lazy images wait for viewport geometry"
        );
        program.prepare().unwrap();
        assert_eq!(
            program
                .pending
                .iter()
                .filter(|work| matches!(work, Work::Resource { .. }))
                .count(),
            1
        );
        let key = program.resources.keys().next().unwrap().clone();
        program
            .graphics
            .register_rgba(&key, 1, 1, vec![255; 4])
            .unwrap();
        program.pending.clear();
        program.schedule_resources().unwrap();
        assert!(
            program.pending.is_empty(),
            "same-source placeholders reuse decoded bytes"
        );
        assert!(
            program.resources.len() < 100,
            "offscreen placeholders are not loaded"
        );
    }

    #[test]
    fn image_requests_have_bounded_parallelism() {
        let mut program = program();
        for index in 0..10 {
            program.pending.push_back(Work::Resource {
                key: index.to_string(),
                source: format!("/{index}.png"),
                generation: index,
            });
        }
        let update = program.drive(Update::none());
        assert_eq!(update.commands.len(), 4);
        assert_eq!(program.resource_active, 4);
        assert_eq!(program.pending.len(), 6);
        assert!(program.drive(Update::none()).commands.is_empty());
    }

    #[test]
    fn user_quit_exits_without_draining_stalled_work() {
        let mut program = program();
        program.active = true;
        program.resource_active = 1;
        let (cancel, receiver) = tokio::sync::watch::channel(false);
        program.active_abort = Some((None, cancel));
        program
            .pending
            .push_back(Work::Navigate("/downloads".into()));
        let update = program
            .update(RuntimeEvent::Message(Message::Quit))
            .unwrap();
        assert_eq!(update.lifecycle, bmux_tui_runtime::Lifecycle::Exit);
        assert!(*receiver.borrow());
        assert!(program.pending.is_empty());
        assert!(update.commands.is_empty());
    }

    #[test]
    fn image_loads_do_not_wait_for_stalled_http_or_release_its_lane() {
        let mut program = program();
        program.active = true;
        program.pending.push_back(Work::Resource {
            key: "logo".into(),
            source: "/logo".into(),
            generation: 1,
        });
        let update = program.drive(Update::none());
        assert_eq!(update.commands.len(), 1);
        assert_eq!(program.resource_active, 1);
        assert!(program.active);
        program
            .complete(
                1,
                Completion::Resource {
                    key: "logo".into(),
                    source: "/logo".into(),
                },
                Err(std::io::Error::other("denied").into()),
            )
            .unwrap();
        assert_eq!(program.resource_active, 0);
        assert!(program.active);
    }

    #[test]
    fn shutdown_waits_for_prior_cookie_effect_completion() {
        let mut program = program();
        program.pending.push_back(Work::Host {
            request: Box::new(HostRequest::Cookies(Vec::new())),
            completion: Completion::Other,
            generation: program.state.generation(),
        });
        let update = program
            .update(RuntimeEvent::Message(Message::Shutdown))
            .unwrap();
        assert_eq!(update.lifecycle, bmux_tui_runtime::Lifecycle::Continue);
        assert_eq!(update.commands.len(), 1);
        let update = program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: program.state.generation(),
                work: Completion::Other,
                result: Ok(HostResponse::Complete),
            }))
            .unwrap();
        assert_eq!(update.lifecycle, bmux_tui_runtime::Lifecycle::Exit);
    }

    #[test]
    fn correlated_timeout_dispatches_timeout_and_after() {
        let mut program = program();
        let action = |trigger, name: &str| hyperchad_actions::Action {
            trigger,
            effect: hyperchad_actions::ActionEffect {
                action: hyperchad_actions::ActionType::Custom {
                    action: name.into(),
                },
                ..Default::default()
            },
        };
        let root = Container {
            str_id: Some("request".into()),
            actions: vec![
                action(
                    hyperchad_actions::ActionTrigger::HttpRequestTimeout,
                    "timeout",
                ),
                action(hyperchad_actions::ActionTrigger::HttpAfterRequest, "after"),
            ],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        let request = crate::actions::RequestEffect {
            source: Source::at(program.state.root(), vec![], program.state.generation()).unwrap(),
            url: "/test".into(),
            base_url: "/".into(),
            method: "GET".into(),
            body: crate::actions::RequestBody::Empty,
            headers: BTreeMap::new(),
            target: hyperchad_transformer_models::Selector::SelfTarget,
            strategy: hyperchad_transformer_models::SwapStrategy::None,
            request_id: Some("one".into()),
            navigation: false,
        };
        let epoch = program.node_epochs["request"];
        let update = program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: epoch,
                work: Completion::Request(request),
                result: Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "deadline").into()),
            }))
            .unwrap();
        assert_eq!(update.commands.len(), 1);
        assert!(matches!(program.pending.front(), Some(Work::Custom(name, _)) if name == "after"));
    }

    /// A search box whose route sends each value it settles on, and the
    /// request it makes for `query`
    fn search_box(
        method: &str,
    ) -> (
        BmuxProgram,
        impl Fn(&BmuxProgram, &str) -> crate::actions::RequestEffect,
    ) {
        use hyperchad_transformer::Input;
        use hyperchad_transformer_models::{Route, Selector, SwapStrategy};

        let mut program = program();
        let route = "/search".to_string();
        let trigger = Some("input delay:300ms".to_string());
        let target = Selector::SelfTarget;
        let strategy = SwapStrategy::None;
        let route = if method == "GET" {
            Route::Get {
                route,
                trigger,
                target,
                strategy,
            }
        } else {
            Route::Post {
                route,
                trigger,
                target,
                strategy,
            }
        };
        let root = Container {
            children: vec![Container {
                str_id: Some("search".into()),
                element: Element::Input {
                    input: Input::Text {
                        value: None,
                        placeholder: None,
                    },
                    name: Some("query".into()),
                    autofocus: None,
                },
                route: Some(route),
                ..Default::default()
            }],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.pending.clear();
        let method = method.to_string();
        let request = move |program: &BmuxProgram, query: &str| crate::actions::RequestEffect {
            source: Source::at(program.state.root(), vec![0], program.state.generation()).unwrap(),
            url: format!("/search?query={query}"),
            base_url: "/".into(),
            method: method.clone(),
            body: crate::actions::RequestBody::Empty,
            headers: BTreeMap::new(),
            target: hyperchad_transformer_models::Selector::SelfTarget,
            strategy: hyperchad_transformer_models::SwapStrategy::None,
            request_id: None,
            navigation: false,
        };
        (program, request)
    }

    fn queued_urls(program: &BmuxProgram) -> Vec<String> {
        program
            .pending
            .iter()
            .filter_map(|work| match work {
                Work::Host {
                    completion: Completion::Request(request) | Completion::Read(request),
                    ..
                } => Some(request.url.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_newer_search_aborts_the_read_it_supersedes() {
        let (mut program, request) = search_box("GET");
        let first = request(&program, "a");
        program.effects(vec![Effect::Request(first)]).unwrap();
        let in_flight = program.drive(Update::none());
        assert_eq!(in_flight.commands.len(), 1);
        assert_eq!(program.read_aborts.len(), 1);
        assert!(!*program.read_aborts[0].cancel.borrow());

        let second = request(&program, "ab");
        let third = request(&program, "abc");
        program
            .effects(vec![Effect::Request(second), Effect::Request(third)])
            .unwrap();

        assert!(
            *program.read_aborts[0].cancel.borrow(),
            "the read for the old value is aborted"
        );
        assert_eq!(
            queued_urls(&program),
            ["/search?query=abc"],
            "a queued value that was typed over never goes out"
        );
    }

    #[test]
    fn a_newer_search_drops_the_queued_request_it_supersedes() {
        let (mut program, request) = search_box("POST");
        // Another ordered request holds the lane, so the searches queue
        program.active = true;
        let first = request(&program, "a");
        let second = request(&program, "ab");
        program
            .effects(vec![Effect::Request(first), Effect::Request(second)])
            .unwrap();
        assert_eq!(queued_urls(&program), ["/search?query=ab"]);
    }

    #[test]
    fn requests_from_other_routes_are_not_superseded() {
        let (mut program, request) = search_box("POST");
        program.active = true;
        let mut click = request(&program, "a");
        click.source =
            Source::at(program.state.root(), vec![], program.state.generation()).unwrap();
        let search = request(&program, "ab");
        program
            .effects(vec![Effect::Request(click), Effect::Request(search)])
            .unwrap();
        assert_eq!(
            queued_urls(&program),
            ["/search?query=a", "/search?query=ab"]
        );
    }

    #[test]
    fn decoded_image_without_protocol_has_visible_alt_text() {
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("art".into()),
                    element: Element::Image {
                        source: None,
                        alt: Some("visible cover".into()),
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program
            .graphics
            .register_rgba("art", 1, 1, vec![255, 0, 0, 255])
            .unwrap();
        program.set_graphics_available(false);
        program.prepare().unwrap();
        let mut terminal = bmux_tui::terminal::Terminal::new(
            Vec::new(),
            bmux_tui::geometry::Rect::new(0, 0, 80, 24),
        );
        terminal.draw(|cx| program.paint(cx)).unwrap();
        let output = String::from_utf8_lossy(terminal.writer());
        assert!(output.contains("visible cover"));
    }

    #[test]
    fn response_cookies_are_forwarded_to_explicit_host_operation() {
        let mut program = program();
        let mut view = View::from(Container::default());
        view.response
            .cookies
            .push(hyperchad_renderer::ResponseCookie::secure(
                "session", "opaque",
            ));
        program.apply_view(view, None).unwrap();
        assert!(
            matches!(program.pending.front(), Some(Work::Host { request, .. }) if matches!(request.as_ref(), HostRequest::Cookies(cookies) if cookies.len() == 1))
        );
    }

    #[test]
    fn chord_metadata_contains_modifiers_and_character() {
        let chord = key_chord(&bmux_keyboard::KeyStroke::with_modifiers(
            bmux_keyboard::KeyCode::Char('a'),
            bmux_keyboard::Modifiers {
                ctrl: true,
                shift: true,
                ..bmux_keyboard::Modifiers::NONE
            },
        ));
        assert!(chord.contains(&hyperchad_actions::Key::Control));
        assert!(chord.contains(&hyperchad_actions::Key::Shift));
        assert!(chord.contains(&hyperchad_actions::Key::A));
    }

    #[test]
    fn unrelated_response_preserves_file_incarnation() {
        let mut program = program();
        program.node_epochs.insert("file".into(), 4);
        program.state.mark_changed().unwrap();
        assert_eq!(program.node_epochs.get("file"), Some(&4));
    }

    #[test]
    fn resource_failure_requires_explicit_retry_or_source_change() {
        for result in [
            Err(std::io::Error::other("host denied resource").into()),
            Ok(HostResponse::Bytes(vec![0, 1, 2])),
        ] {
            let mut program = program();
            let image = |source: &str| {
                View::from(Container {
                    str_id: Some("image".into()),
                    element: Element::Image {
                        source: Some(source.into()),
                        alt: Some("fallback".into()),
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                })
            };
            let source = "https://example.test/a";
            program
                .apply_view(
                    View::from(Container {
                        children: vec![
                            image(source).primary.unwrap(),
                            Container {
                                str_id: Some("sibling".into()),
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }),
                    None,
                )
                .unwrap();
            program.prepare().unwrap();
            program.pending.clear();
            let generation = program.resource_epochs["image"];
            program
                .update(RuntimeEvent::Message(Message::Completed {
                    generation,
                    work: Completion::Resource {
                        key: "image".into(),
                        source: source.into(),
                    },
                    result,
                }))
                .unwrap();
            assert_eq!(
                program.resources.get("image").map(String::as_str),
                Some(source)
            );
            assert!(program.graphics.rgba("image").is_none());
            for index in 0..10 {
                program
                    .apply_response(
                        View::from(Container {
                            children: vec![Container {
                                str_id: Some(format!("refresh-{index}")),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }),
                        Some("sibling"),
                        hyperchad_transformer_models::SwapStrategy::Children,
                    )
                    .unwrap();
                program.prepare().unwrap();
                assert!(program.pending.is_empty());
                assert_eq!(program.resource_epochs["image"], generation);
            }
            assert_failed_resource_replacement(&mut program, image(source), source, generation);
            let update = program
                .update(RuntimeEvent::Message(Message::RetryResource(
                    "image".into(),
                )))
                .unwrap();
            assert_eq!(update.commands.len(), 1);
            program
                .apply_view(image("https://example.test/b"), None)
                .unwrap();
            program.prepare().unwrap();
            assert!(
                matches!(program.pending.back(), Some(Work::Resource { source, .. }) if source.ends_with("/b"))
            );
        }
    }

    fn assert_failed_resource_replacement(
        program: &mut BmuxProgram,
        image: View,
        source: &str,
        previous_generation: u64,
    ) {
        // Replacement creates a new incarnation even with an identical source.
        program.apply_view(image, Some("image")).unwrap();
        program.prepare().unwrap();
        let generation = program.resource_epochs["image"];
        assert_ne!(generation, previous_generation);
        assert_eq!(program.pending.len(), 1);
        assert!(
            matches!(program.pending.pop_front(), Some(Work::Resource { source: queued, generation: epoch, .. }) if queued == source && epoch == generation)
        );
        program
            .complete(
                generation,
                Completion::Resource {
                    key: "image".into(),
                    source: source.into(),
                },
                Err(std::io::Error::other("replacement denied").into()),
            )
            .unwrap();
        program.schedule_resources().unwrap();
        assert!(program.pending.is_empty());
    }

    #[test]
    fn multiple_targets_apply_atomically_with_cloned_strategy() {
        let mut program = program();
        let child = |id: &str| Container {
            str_id: Some(id.into()),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: vec![child("a"), child("b")],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program
            .apply_targets(
                &View::from(Container {
                    element: Element::Text {
                        value: "inserted".into(),
                    },
                    ..Default::default()
                }),
                vec![Some("a".into()), Some("b".into())],
                &hyperchad_transformer_models::SwapStrategy::Children,
            )
            .unwrap();
        assert_eq!(program.state.find_node("a").unwrap().children.len(), 1);
        assert_eq!(program.state.find_node("b").unwrap().children.len(), 1);
    }

    #[test]
    fn focus_reveal_scrolls_main_not_sidebar_or_non_scrollable_wrappers() {
        use hyperchad_transformer::Number;
        use hyperchad_transformer_models::{LayoutDirection, LayoutOverflow};
        for width in [80, 140] {
            let mut program = program();
            program.resize(Size::new(width, 60));
            let sized = |key: &str, width: i64, height: i64| Container {
                str_id: Some(key.into()),
                width: Some(Number::Integer(width * 8)),
                height: Some(Number::Integer(height * 16)),
                ..Default::default()
            };
            let mut sidebar = sized("sidebar", 30, 55);
            sidebar.children.push(Container {
                str_id: Some("home".into()),
                element: Element::Anchor {
                    href: Some("/".into()),
                    target: None,
                },
                children: vec![Container {
                    element: Element::Text {
                        value: "Home".into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            });
            let mut form = sized("form", 40, 90);
            form.children = vec![
                sized("spacer", 1, 80),
                Container {
                    element: Element::Input {
                        name: Some("url".into()),
                        input: hyperchad_transformer::Input::Text {
                            value: None,
                            placeholder: None,
                        },
                        autofocus: None,
                    },
                    ..sized("url", 40, 2)
                },
            ];
            let mut main = sized("main", i64::from(width) - 30, 55);
            main.overflow_y = LayoutOverflow::Auto;
            main.children.push(form);
            let mut row = sized("row", i64::from(width), 55);
            row.direction = LayoutDirection::Row;
            row.children = vec![sidebar, main];
            let mut root = sized("root", i64::from(width), 60);
            root.children.push(row);
            program.apply_view(View::from(root), None).unwrap();
            program.prepare().unwrap();
            program.commit_prepared();
            let home = program
                .committed
                .as_ref()
                .unwrap()
                .1
                .get("home")
                .unwrap()
                .bounds;
            program.reveal("url", RevealAlign::Nearest);
            assert!(program.options.scroll_offsets["main"].y > 0);
            for key in ["root", "row", "sidebar", "form"] {
                assert!(
                    !program.options.scroll_offsets.contains_key(key),
                    "non-scrollable {key}"
                );
            }
            program.prepare().unwrap();
            program.commit_prepared();
            let tree = &program.committed.as_ref().unwrap().1;
            assert_eq!(tree.get("home").unwrap().bounds, home);
            let input = tree.get("url").unwrap();
            assert!(input.bounds.y >= tree.get("main").unwrap().content_bounds.y);
            assert!(input.bounds.bottom() <= tree.get("main").unwrap().content_bounds.bottom());
            program.reveal("home", RevealAlign::Nearest);
            program.prepare().unwrap();
            program.commit_prepared();
            assert_eq!(
                program
                    .committed
                    .as_ref()
                    .unwrap()
                    .1
                    .get("home")
                    .unwrap()
                    .bounds,
                home
            );
        }
    }

    /// A scrolling list whose line `current` scrolls itself into view when
    /// it's shown, as the lines of synced lyrics do.
    fn lines_following(current: usize) -> Container {
        use hyperchad_actions::{Action, ActionTrigger, ActionType, Target};
        use hyperchad_transformer::Number;
        use hyperchad_transformer_models::LayoutOverflow;

        let line = |index: usize| Container {
            str_id: Some(format!("line-{index}")),
            height: Some(Number::Integer(16)),
            actions: if index == current {
                vec![Action {
                    trigger: ActionTrigger::Immediate,
                    effect: ActionType::scroll_into_view_by_id(Target::literal(format!(
                        "line-{index}"
                    )))
                    .into(),
                }]
            } else {
                vec![]
            },
            ..Default::default()
        };
        Container {
            str_id: Some("lines".into()),
            height: Some(Number::Integer(5 * 16)),
            overflow_y: LayoutOverflow::Auto,
            children: (0..40).map(line).collect(),
            ..Default::default()
        }
    }

    fn present(program: &mut BmuxProgram) {
        program.prepare().unwrap();
        program.commit_prepared();
    }

    fn top_of(program: &BmuxProgram, key: &str) -> (i64, i64) {
        let tree = &program.committed.as_ref().unwrap().1;
        (
            tree.get(key).unwrap().bounds.y,
            tree.get("lines").unwrap().content_bounds.y,
        )
    }

    #[test]
    fn scroll_into_view_brings_a_new_element_to_the_top_of_its_scroller() {
        let mut program = program();
        program.resize(Size::new(80, 24));
        program
            .apply_view(View::from(lines_following(20)), None)
            .unwrap();
        present(&mut program);
        assert!(
            std::mem::take(&mut program.scroll_revealed),
            "laid out where it is, it's scrolled to"
        );
        present(&mut program);

        let (line, top) = top_of(&program, "line-20");
        assert_eq!(line, top);
    }

    #[test]
    fn scroll_into_view_follows_an_element_through_updates() {
        let mut program = program();
        program.resize(Size::new(80, 24));
        program
            .apply_view(View::from(lines_following(5)), None)
            .unwrap();
        present(&mut program);
        present(&mut program);

        program
            .apply_view(
                View::builder()
                    .with_fragments(vec![lines_following(30)])
                    .build(),
                None,
            )
            .unwrap();
        present(&mut program);
        present(&mut program);

        let (line, top) = top_of(&program, "line-30");
        assert_eq!(line, top);

        // Near the end, it scrolls as far as the list goes
        program
            .apply_view(
                View::builder()
                    .with_fragments(vec![lines_following(39)])
                    .build(),
                None,
            )
            .unwrap();
        present(&mut program);
        present(&mut program);

        let tree = &program.committed.as_ref().unwrap().1;
        let lines = tree.get("lines").unwrap();
        let last = tree.get("line-39").unwrap().bounds;
        assert_eq!(last.bottom(), lines.content_bounds.bottom());
    }

    #[test]
    fn sidebar_list_anchor_glyphs_survive_inherited_background_painting() {
        let mut program = program();
        let link = |label: &str| Container {
            element: Element::ListItem,
            children: vec![Container {
                str_id: Some(label.into()),
                element: Element::Anchor {
                    href: Some(format!("/{label}")),
                    target: None,
                },
                children: vec![Container {
                    element: Element::Text {
                        value: label.into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    background: Some(Color::try_from_hex("#111111").unwrap()),
                    children: vec![Container {
                        element: Element::Aside,
                        children: vec![Container {
                            element: Element::UnorderedList,
                            children: vec![link("Home"), link("Albums")],
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        for label in ["Home", "Albums"] {
            let node = program.candidate.as_ref().unwrap().get(label).unwrap();
            assert_eq!(
                node.text
                    .iter()
                    .map(|fragment| fragment.text.as_str())
                    .collect::<String>(),
                label
            );
            assert_ne!(node.hit_regions, [] as [layout::CellRect; 0]);
            assert!(node.style.style.bg.is_none());
        }
        let mut terminal = bmux_tui::terminal::Terminal::new(
            Vec::new(),
            bmux_tui::geometry::Rect::new(0, 0, 80, 24),
        );
        terminal.draw(|cx| program.paint(cx)).unwrap();
        let output = String::from_utf8_lossy(terminal.writer());
        assert!(
            output.contains("Home"),
            "sidebar Home glyphs must be painted"
        );
        assert!(
            output.contains("Albums"),
            "sidebar Albums glyphs must be painted"
        );
    }

    #[test]
    fn image_only_anchor_keeps_image_alt_and_interaction_geometry() {
        let mut program = program();
        program.set_graphics_available(false);
        program
            .apply_view(
                View::from(Container {
                    background: Some(Color::try_from_hex("#111111").unwrap()),
                    children: vec![Container {
                        str_id: Some("image-link".into()),
                        element: Element::Anchor {
                            href: Some("/settings".into()),
                            target: None,
                        },
                        children: vec![Container {
                            str_id: Some("icon".into()),
                            element: Element::Image {
                                source: None,
                                alt: Some("Settings icon".into()),
                                fit: None,
                                source_set: None,
                                sizes: None,
                                loading: None,
                                placeholder: None,
                            },
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let tree = program.candidate.as_ref().unwrap();
        assert!(tree.get("image-link").unwrap().bounds.width > 0);
        assert!(tree.get("icon").unwrap().bounds.width > 0);
        let mut terminal = bmux_tui::terminal::Terminal::new(
            Vec::new(),
            bmux_tui::geometry::Rect::new(0, 0, 80, 24),
        );
        terminal.draw(|cx| program.paint(cx)).unwrap();
        assert!(String::from_utf8_lossy(terminal.writer()).contains("Settings icon"));
    }

    #[test]
    fn resize_actions_use_new_geometry_without_publishing_hit_test_layout() {
        use hyperchad_actions::{
            Action, ActionTrigger, ActionType,
            logic::{CalcValue, Value},
        };
        let mut program = program();
        program.resize(Size::new(40, 20));
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("visualization".into()),
                    width: Some(hyperchad_transformer::Number::IntegerPercent(100)),
                    actions: vec![Action {
                        trigger: ActionTrigger::Resize,
                        effect: ActionType::Parameterized {
                            action: Box::new(ActionType::Custom {
                                action: "width".into(),
                            }),
                            value: Value::Calc(CalcValue::WidthPx {
                                target: hyperchad_transformer_models::ElementTarget::SelfTarget,
                            }),
                        }
                        .into(),
                    }],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.commit_prepared();
        let committed_width = program.committed.as_ref().unwrap().1.nodes[0].bounds.width;
        assert_eq!(committed_width, 40);
        program.terminal(&Event::Resize(Size::new(80, 20))).unwrap();
        let Some(Work::Custom(name, Some(Value::Real(width)))) = program.pending.front() else {
            panic!("resize must enqueue the width action");
        };
        assert_eq!(name, "width");
        assert!(
            (*width - 640.0).abs() < f32::EPSILON,
            "resize width: {width}"
        );
        assert_eq!(
            program.committed.as_ref().unwrap().1.nodes[0].bounds.width,
            committed_width
        );
    }

    #[test]
    fn settings_load_routes_survive_repeated_sibling_responses_without_refetch() {
        use hyperchad_transformer_models::Route;
        let mut program = program();
        let section = |id: &str, url: &str| Container {
            str_id: Some(id.into()),
            hidden: Some(true),
            route: Some(Route::Get {
                route: url.into(),
                trigger: Some("load".into()),
                target: hyperchad_transformer_models::Selector::SelfTarget,
                strategy: hyperchad_transformer_models::SwapStrategy::This,
            }),
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        section("scan", "/settings/scan-settings"),
                        section("music", "https://example.test/settings/music-api-settings"),
                        Container {
                            str_id: Some("sibling".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert_eq!(program.pending.len(), 2);
        program.pending.clear();
        for _ in 0..3 {
            program
                .apply_response(
                    View::from(Container::default()),
                    Some("sibling"),
                    hyperchad_transformer_models::SwapStrategy::Children,
                )
                .unwrap();
            assert!(program.pending.is_empty());
        }
        program
            .apply_view(
                View::from(section("scan", "/settings/scan-settings")),
                Some("scan"),
            )
            .unwrap();
        assert_eq!(program.pending.len(), 1);
        assert!(
            matches!(program.pending.front(), Some(Work::Host { completion: Completion::Request(request) | Completion::Read(request), .. })
            if request.url == "/settings/scan-settings")
        );
        program.pending.clear();
        program
            .apply_response(
                View::from(section("new", "/settings/new")),
                Some("sibling"),
                hyperchad_transformer_models::SwapStrategy::Children,
            )
            .unwrap();
        assert_eq!(program.pending.len(), 1);
        assert!(
            matches!(program.pending.front(), Some(Work::Host { completion: Completion::Request(request) | Completion::Read(request), .. })
            if request.url == "/settings/new")
        );
        program.pending.clear();
        program
            .apply_response(
                View::from(Container::default()),
                Some("sibling"),
                hyperchad_transformer_models::SwapStrategy::BeforeEnd,
            )
            .unwrap();
        assert!(program.pending.is_empty());
    }

    fn anonymous_settings_program() -> BmuxProgram {
        use hyperchad_transformer_models::{Route, Selector, SwapStrategy};
        let load = |name: &str| Container {
            route: Some(Route::Get {
                route: format!("/settings/{name}"),
                trigger: Some("load".into()),
                target: Selector::SelfTarget,
                strategy: SwapStrategy::This,
            }),
            ..Default::default()
        };
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        Container {
                            str_id: Some("settings-connections".into()),
                            children: vec![Container {
                                element: Element::Button { r#type: None },
                                route: Some(Route::Post {
                                    route: "/settings/new-connection".into(),
                                    trigger: None,
                                    target: Selector::Id("settings-connections".into()),
                                    strategy: SwapStrategy::This,
                                }),
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                        load("download-settings"),
                        load("scan-settings"),
                        load("music-api-settings"),
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert_eq!(program.pending.len(), 3);
        program
    }

    #[test]
    fn anonymous_settings_loads_and_queued_post_survive_sibling_responses() {
        let mut program = anonymous_settings_program();
        let music_source = program.state.find_node("@3").unwrap().clone();
        program.dispatch("@0/0", EventKind::Click, None).unwrap();
        assert_eq!(program.pending.len(), 4);
        let mut requests = Vec::new();
        while let Some(Work::Host {
            generation,
            completion: Completion::Request(request) | Completion::Read(request),
            ..
        }) = program.pending.pop_front()
        {
            requests.push((generation, request));
        }
        assert_eq!(requests.len(), 4);
        let source_epochs = program.node_epochs.clone();
        for (index, (generation, request)) in requests.iter().enumerate() {
            assert_eq!(
                program.node_epochs[&request.source.key], *generation,
                "queued request must remain current after preceding sibling responses"
            );
            let response = if index < 3 {
                Container {
                    children: vec![Container {
                        element: Element::Text {
                            value: format!("loaded-{index}"),
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                }
            } else {
                Container {
                    str_id: Some("settings-connections".into()),
                    children: vec![Container {
                        str_id: Some("created-form".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }
            };
            program
                .complete(
                    *generation,
                    Completion::Request(request.clone()),
                    Ok(HostResponse::View(View::from(response))),
                )
                .unwrap();
            assert!(
                program.pending.is_empty(),
                "completed sibling must not restart other anonymous loads"
            );
            for (_, queued) in &requests[index + 1..] {
                assert_eq!(
                    program.node_epochs[&queued.source.key],
                    source_epochs[&queued.source.key]
                );
            }
        }
        assert!(program.state.find_node("created-form").is_some());
        // A genuine replacement restarts this source, but the previous request
        // incarnation can no longer replace the new source's content.
        let (old_epoch, old_request) = &requests[2];
        program
            .apply_view(View::from(music_source), Some("@3"))
            .unwrap();
        assert_eq!(program.pending.len(), 1);
        assert_ne!(program.node_epochs["@3"], *old_epoch);
        program.pending.clear();
        program
            .complete(
                *old_epoch,
                Completion::Request(old_request.clone()),
                Ok(HostResponse::View(View::from(Container {
                    str_id: Some("stale-response".into()),
                    ..Default::default()
                }))),
            )
            .unwrap();
        assert!(program.state.find_node("stale-response").is_none());
        assert!(program.pending.is_empty());
    }

    #[test]
    fn navigation_preserves_unchanged_image_bytes_and_epoch() {
        let mut program = program();
        let page = |label: &str, source: &str| Container {
            str_id: Some("page".into()),
            children: vec![
                Container {
                    str_id: Some("logo".into()),
                    width: Some(hyperchad_transformer::Number::Integer(24)),
                    height: Some(hyperchad_transformer::Number::Integer(24)),
                    element: Element::Image {
                        source: Some(source.into()),
                        alt: None,
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                },
                Container {
                    element: Element::Raw {
                        value: label.into(),
                    },
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        program
            .apply_view(View::from(page("Home", "/logo.svg")), None)
            .unwrap();
        program.prepare().unwrap();
        let epoch = program.resource_epochs["logo"];
        program
            .graphics
            .register_rgba("logo", 1, 1, vec![255; 4])
            .unwrap();
        program.pending.clear();
        for label in ["Settings", "Home", "Settings"] {
            program
                .apply_view(View::from(page(label, "/logo.svg")), None)
                .unwrap();
            program.prepare().unwrap();
            assert_eq!(program.resource_epochs["logo"], epoch);
            assert!(program.graphics.rgba("logo").is_some());
            assert!(
                !program
                    .pending
                    .iter()
                    .any(|work| matches!(work, Work::Resource { .. }))
            );
        }
        program
            .apply_view(View::from(page("Home", "/different.svg")), None)
            .unwrap();
        assert_ne!(program.resource_epochs["logo"], epoch);
        assert!(program.graphics.rgba("logo").is_none());
    }

    #[test]
    fn opaque_overlay_occludes_underlying_controls_and_image_fallbacks() {
        use hyperchad_transformer::{Number, models::Position};

        let mut program = program();
        program.set_graphics_available(false);
        let overlay_color = hyperchad_color::Color::from_hex("#223344");
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        Container {
                            element: Element::Input {
                                autofocus: None,
                                name: None,
                                input: hyperchad_transformer::Input::Text {
                                    value: Some("UNDERLYING".into()),
                                    placeholder: None,
                                },
                            },
                            ..Default::default()
                        },
                        Container {
                            element: Element::Image {
                                source: Some("/missing.svg".into()),
                                alt: Some("UNDERLYING".into()),
                                fit: None,
                                source_set: None,
                                sizes: None,
                                loading: None,
                                placeholder: None,
                            },
                            ..Default::default()
                        },
                        Container {
                            position: Some(Position::Fixed),
                            left: Some(Number::Integer(0)),
                            top: Some(Number::Integer(0)),
                            width: Some(Number::IntegerPercent(100)),
                            height: Some(Number::IntegerPercent(100)),
                            background: Some(overlay_color),
                            padding_left: Some(Number::Integer(16)),
                            padding_top: Some(Number::Integer(16)),
                            overflow_y: hyperchad_transformer_models::LayoutOverflow::Auto,
                            children: vec![Container {
                                element: Element::Raw {
                                    value: "Modal".into(),
                                },
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let mut buffer =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));
        assert!(buffer.cells().iter().any(|cell| cell.symbol == "M"));
        assert!(
            buffer.cells().iter().all(|cell| cell.symbol != "U"),
            "underlying controls and fallback images must not paint over the modal"
        );
        assert!(
            buffer.cells().iter().all(|cell| {
                cell.style.bg == Some(bmux_tui::style::Color::Rgb(0x22, 0x33, 0x44))
            })
        );
    }

    #[test]
    fn text_controls_and_fallbacks_keep_application_background() {
        let mut program = program();
        program.background = Some(hyperchad_color::Color::from_hex("#181a1b"));
        program.set_graphics_available(false);
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        Container {
                            element: Element::Raw {
                                value: "Settings".into(),
                            },
                            ..Default::default()
                        },
                        Container {
                            element: Element::Button { r#type: None },
                            children: vec![Container {
                                element: Element::Raw {
                                    value: "Save".into(),
                                },
                                ..Default::default()
                            }],
                            ..Default::default()
                        },
                        Container {
                            element: Element::Image {
                                source: Some("/missing.svg".into()),
                                alt: Some("Missing icon".into()),
                                fit: None,
                                source_set: None,
                                sizes: None,
                                loading: None,
                                placeholder: None,
                            },
                            ..Default::default()
                        },
                        Container {
                            element: Element::Input {
                                autofocus: None,
                                name: Some("name".into()),
                                input: hyperchad_transformer::Input::Text {
                                    value: Some("Desktop".into()),
                                    placeholder: None,
                                },
                            },
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let mut buffer =
            bmux_tui::buffer::Buffer::empty(bmux_tui::geometry::Rect::new(0, 0, 80, 24));
        let mut frame = bmux_tui::frame::Frame::new(&mut buffer);
        program.paint(&mut PaintCx::new(&mut frame));
        assert!(buffer.cells().iter().any(|cell| cell.symbol == "S"));
        assert!(
            buffer
                .cells()
                .iter()
                .any(|cell| { cell.style.bg == Some(bmux_tui::style::Color::Rgb(40, 40, 40)) }),
            "native inputs must contrast with the application background"
        );
        for cell in buffer.cells() {
            assert!(
                matches!(
                    cell.style.bg,
                    Some(
                        bmux_tui::style::Color::Rgb(24, 26, 27)
                            | bmux_tui::style::Color::Rgb(40, 40, 40)
                    )
                ),
                "unexpected transparent or unrelated background for {}",
                cell.symbol
            );
        }
    }

    #[test]
    fn anonymous_image_sibling_partials_preserve_rgba_and_single_queued_resource() {
        let mut program = program();
        let image = Container {
            width: Some(hyperchad_transformer::Number::Integer(24)),
            height: Some(hyperchad_transformer::Number::Integer(24)),
            element: Element::Image {
                source: Some("/art".into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: None,
            },
            ..Default::default()
        };
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        image,
                        Container {
                            str_id: Some("sibling".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let epoch = program.resource_epochs["@0"];
        program
            .graphics
            .register_rgba("@0", 1, 1, vec![1, 2, 3, 255])
            .unwrap();
        // Keep an actual HTTP request behind the image while siblings change.
        program
            .apply_view(
                View::from(Container {
                    route: Some(hyperchad_transformer_models::Route::Get {
                        route: "/load".into(),
                        trigger: Some("load".into()),
                        target: hyperchad_transformer_models::Selector::SelfTarget,
                        strategy: hyperchad_transformer_models::SwapStrategy::This,
                    }),
                    str_id: Some("sibling".into()),
                    ..Default::default()
                }),
                Some("sibling"),
            )
            .unwrap();
        for index in 0..5 {
            program
                .apply_response(
                    View::from(Container {
                        children: vec![Container {
                            str_id: Some(format!("fragment-{index}")),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }),
                    Some("sibling"),
                    hyperchad_transformer_models::SwapStrategy::Children,
                )
                .unwrap();
            assert_eq!(program.resource_epochs["@0"], epoch);
            assert_eq!(
                program.graphics.rgba("@0"),
                Some((1, 1, &[1, 2, 3, 255][..]))
            );
            assert_eq!(
                program
                    .pending
                    .iter()
                    .filter(|work| matches!(work, Work::Resource { .. }))
                    .count(),
                1
            );
        }
        assert!(program.pending.iter().any(|work| matches!(
            work,
            Work::Host {
                completion: Completion::Request(_) | Completion::Read(_),
                ..
            }
        )));
        program.pending.clear();
        program.schedule_resources().unwrap();
        assert!(program.pending.is_empty());
        assert_eq!(
            program.graphics.rgba("@0"),
            Some((1, 1, &[1, 2, 3, 255][..]))
        );
    }

    #[test]
    fn semantic_effects_bypass_image_backlog_preserving_each_fifo() {
        let mut program = program();
        program
            .schedule_resource("first".into(), "/one".into())
            .unwrap();
        program.pending.push_back(Work::Navigate("/first".into()));
        program
            .schedule_resource("second".into(), "/two".into())
            .unwrap();
        program.pending.push_back(Work::Navigate("/second".into()));
        assert!(matches!(program.next_work(), Some(Work::Navigate(url)) if url == "/first"));
        assert!(matches!(program.next_work(), Some(Work::Navigate(url)) if url == "/second"));
        assert!(matches!(program.next_work(), Some(Work::Resource { key, .. }) if key == "first"));
        assert!(matches!(program.next_work(), Some(Work::Resource { key, .. }) if key == "second"));
        assert!(program.next_work().is_none());
    }

    #[test]
    fn stale_queued_resources_are_coalesced_and_removed() {
        let mut program = program();
        program
            .schedule_resource("obsolete".into(), "/first".into())
            .unwrap();
        program
            .schedule_resource("obsolete".into(), "/second".into())
            .unwrap();
        assert_eq!(program.pending.len(), 1);
        program.schedule_resources().unwrap();
        assert!(program.pending.is_empty());
    }

    #[test]
    fn identical_keyed_immediate_replacement_starts_a_new_lifecycle() {
        use hyperchad_actions::{Action, ActionTrigger, ActionType};
        let source = || Container {
            str_id: Some("immediate".into()),
            actions: vec![Action {
                trigger: ActionTrigger::Immediate,
                effect: ActionType::Custom {
                    action: "mounted".into(),
                }
                .into(),
            }],
            ..Default::default()
        };
        let mut program = program();
        program
            .apply_view(
                View::from(Container {
                    children: vec![
                        source(),
                        Container {
                            str_id: Some("sibling".into()),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        assert!(
            matches!(program.pending.pop_front(), Some(Work::Custom(name, _)) if name == "mounted")
        );
        let previous_epoch = program.node_epochs["immediate"];
        program
            .apply_view(View::from(source()), Some("immediate"))
            .unwrap();
        assert!(program.node_epochs["immediate"] > previous_epoch);
        assert!(
            matches!(program.pending.pop_front(), Some(Work::Custom(name, _)) if name == "mounted")
        );
        program
            .apply_response(
                View::from(Container::default()),
                Some("sibling"),
                hyperchad_transformer_models::SwapStrategy::Children,
            )
            .unwrap();
        assert!(program.pending.is_empty());
    }

    #[test]
    fn unrelated_dispatch_does_not_invalidate_resource_epoch() {
        let mut program = program();
        program
            .apply_view(View::from(Container::default()), None)
            .unwrap();
        let generation = program.state.generation();
        program
            .update(RuntimeEvent::Message(Message::Emit(
                "unregistered".into(),
                None,
            )))
            .unwrap();
        program
            .update(RuntimeEvent::Message(Message::Advance))
            .unwrap();
        assert_eq!(program.state.generation(), generation);
    }

    #[test]
    fn canonical_limit_rejection_is_atomic() {
        let mut program = program();
        program.shared = Arc::new(Shared {
            stopping: std::sync::atomic::AtomicBool::new(false),
            config: BmuxConfig {
                max_nodes: 1,
                ..Default::default()
            },
            receiver: std::sync::Mutex::new(None),
            navigation_tx: program.shared.navigation_tx.clone(),
            request_action: program.shared.request_action.clone(),
            on_resize: program.shared.on_resize.clone(),
        });
        let before = program.state.root().clone();
        let generation = program.state.generation();
        let root = Container {
            children: vec![Container::default()],
            ..Default::default()
        };
        assert!(program.apply_view(View::from(root), None).is_err());
        assert_eq!(*program.state.root(), before);
        assert_eq!(program.state.generation(), generation);
    }

    #[tokio::test]
    async fn idle_resource_observer_wakes_only_on_epoch_change_and_cancels_on_shutdown() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let epoch = Arc::new(AtomicU64::new(1));
        let callback_epoch = Arc::clone(&epoch);
        let callback: Arc<dyn Fn() -> u64 + Send + Sync> =
            Arc::new(move || callback_epoch.load(Ordering::SeqCst));
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        let mut program = BmuxProgram::new(
            BmuxConfig {
                resource_context: Some(Arc::clone(&callback)),
                ..BmuxConfig::default()
            },
            actions,
            resize,
        );
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("art".into()),
                    width: Some(hyperchad_transformer::Number::Integer(24)),
                    height: Some(hyperchad_transformer::Number::Integer(24)),
                    element: Element::Image {
                        source: Some("/same".into()),
                        alt: None,
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        program.pending.clear();
        program
            .graphics
            .register_rgba("art", 1, 1, vec![255, 0, 0, 255])
            .unwrap();
        let old_serial = program.resource_epochs["art"];
        let update = program.drive(Update::none());
        assert_eq!(update.subscriptions.len(), 1);
        assert_eq!(update.invalidation, bmux_tui_runtime::Invalidation::None);
        // A redraw/presentation must not replace the running observer task.
        assert!(program.drive(Update::none()).subscriptions.is_empty());
        let ticks = AtomicU64::new(0);
        let mut notifications = 0;
        observe_resource_context(
            callback,
            1,
            || {
                let tick = ticks.fetch_add(1, Ordering::SeqCst) + 1;
                assert!(
                    tick <= 3,
                    "observer must exit when notification admission closes"
                );
                if tick == 3 {
                    epoch.store(2, Ordering::SeqCst);
                }
                std::future::ready(())
            },
            || {
                notifications += 1;
                let update = program
                    .update(RuntimeEvent::Message(Message::ResourceContextChanged))
                    .unwrap();
                assert_eq!(update.invalidation, bmux_tui_runtime::Invalidation::Redraw);
                assert_eq!(update.commands.len(), 1, "idle wake must drive the reload");
                assert!(update.subscriptions.is_empty());
                assert!(program.graphics.rgba("art").is_none());
                assert!(program.resource_epochs["art"] > old_serial);
                // Simulate a duplicate queued wake: no redundant frame.
                let unchanged = program
                    .update(RuntimeEvent::Message(Message::ResourceContextChanged))
                    .unwrap();
                assert_eq!(unchanged.invalidation, bmux_tui_runtime::Invalidation::None);
                std::future::ready(false)
            },
        )
        .await;
        assert_eq!(ticks.load(Ordering::SeqCst), 3);
        assert_eq!(notifications, 1, "unchanged polls must not notify/redraw");
        let update = program
            .update(RuntimeEvent::Message(Message::Shutdown))
            .unwrap();
        let key = bmux_tui_runtime::SubscriptionKey::new("hyperchad-resource-context");
        assert!(update.cancelled_subscriptions.contains(&key));
        assert!(update.subscriptions.is_empty());
        assert!(program.resource_observer.is_none());
        epoch.store(3, Ordering::SeqCst);
        let serial = program.resource_epochs["art"];
        let late = program
            .update(RuntimeEvent::Message(Message::ResourceContextChanged))
            .unwrap();
        assert_eq!(late.invalidation, bmux_tui_runtime::Invalidation::None);
        assert_eq!(program.resource_epochs["art"], serial);
        let mut no_callback = super::runtime_regressions::program();
        let disabled = no_callback.drive(Update::none());
        assert!(disabled.subscriptions.is_empty());
        assert!(disabled.cancelled_subscriptions.contains(&key));
    }

    #[test]
    fn resource_context_change_invalidates_decoded_pending_and_inflight_identity() {
        use std::sync::atomic::{AtomicU64, Ordering};
        let epoch = Arc::new(AtomicU64::new(1));
        let callback_epoch = Arc::clone(&epoch);
        let (actions, _) = flume::bounded(8);
        let (resize, _) = flume::bounded(8);
        let mut program = BmuxProgram::new(
            BmuxConfig {
                resource_context: Some(Arc::new(move || callback_epoch.load(Ordering::SeqCst))),
                ..BmuxConfig::default()
            },
            actions,
            resize,
        );
        program
            .apply_view(
                View::from(Container {
                    str_id: Some("art".into()),
                    width: Some(hyperchad_transformer::Number::Integer(24)),
                    height: Some(hyperchad_transformer::Number::Integer(24)),
                    element: Element::Image {
                        source: Some("/same?moosicboxProfile=master".into()),
                        alt: None,
                        fit: None,
                        source_set: None,
                        sizes: None,
                        loading: None,
                        placeholder: None,
                    },
                    ..Default::default()
                }),
                None,
            )
            .unwrap();
        program.prepare().unwrap();
        let old_serial = program.resource_epochs["art"];
        let document_generation = program.state.generation();
        program
            .graphics
            .register_rgba("art", 1, 1, vec![255, 0, 0, 255])
            .unwrap();
        epoch.store(2, Ordering::SeqCst);
        program.prepare().unwrap();
        assert!(program.graphics.rgba("art").is_none());
        assert_eq!(program.pending.len(), 1);
        let new_serial = program.resource_epochs["art"];
        assert!(new_serial > old_serial);
        assert_eq!(program.state.generation(), document_generation);
        program
            .complete(
                old_serial,
                Completion::Resource {
                    key: "art".into(),
                    source: "/same?moosicboxProfile=master".into(),
                },
                Ok(HostResponse::Bytes(vec![0])),
            )
            .unwrap();
        assert!(program.graphics.rgba("art").is_none());
        assert_eq!(program.resource_epochs["art"], new_serial);
        // Failed/successful attempts are stable within the context, but a fresh
        // context must retry even the identical source after an earlier failure.
        program.pending.clear();
        program
            .complete(
                new_serial,
                Completion::Resource {
                    key: "art".into(),
                    source: "/same?moosicboxProfile=master".into(),
                },
                Err(std::io::Error::other("denied").into()),
            )
            .unwrap();
        program.prepare().unwrap();
        assert!(program.pending.is_empty());
        epoch.store(3, Ordering::SeqCst);
        program
            .update(RuntimeEvent::Message(Message::Advance))
            .unwrap();
        assert!(program.resource_epochs["art"] > new_serial);
    }

    #[test]
    fn stale_resource_recreation_does_not_install_bytes() {
        let mut program = program();
        program.resources.insert("image".into(), "same".into());
        program.resource_epochs.insert("image".into(), 2);
        program
            .update(RuntimeEvent::Message(Message::Completed {
                generation: 1,
                work: Completion::Resource {
                    key: "image".into(),
                    source: "same".into(),
                },
                result: Ok(HostResponse::Bytes(vec![0])),
            }))
            .unwrap();
        assert!(program.graphics.rgba("image").is_none());
    }

    #[test]
    fn view_response_navigation_reaches_ordered_effect_queue() {
        let mut program = program();
        let mut view = View::from(Container::default());
        view.response.navigation =
            Some(hyperchad_renderer::ResponseNavigation::internal("/next").unwrap());
        program.apply_view(view, None).unwrap();
        assert!(matches!(program.pending.front(), Some(Work::Navigate(url)) if url == "/next"));
    }

    #[test]
    fn an_action_style_outranks_a_responsive_override() {
        let mut program = program();
        program.responsive.insert(
            "small".into(),
            ResponsiveTrigger::MaxWidth(hyperchad_transformer::Number::from(800)),
        );
        let panel = Container {
            str_id: Some("panel".into()),
            overrides: vec![hyperchad_transformer::ConfigOverride {
                condition: "small".into(),
                overrides: vec![hyperchad_transformer::OverrideItem::Hidden(true)],
                default: None,
            }],
            ..Default::default()
        };
        let root = Container {
            str_id: Some("shell".into()),
            actions: vec![hyperchad_actions::Action {
                trigger: hyperchad_actions::ActionTrigger::Event("show".into()),
                effect: hyperchad_actions::ActionType::Style {
                    target: hyperchad_transformer::models::ElementTarget::ById(
                        hyperchad_transformer::models::Target::Literal("panel".into()),
                    ),
                    action: hyperchad_actions::StyleAction::SetDisplay(true),
                }
                .into(),
            }],
            children: vec![panel],
            ..Default::default()
        };
        program.apply_view(View::from(root), None).unwrap();
        program.prepare().unwrap();
        let hidden = |program: &BmuxProgram| program.effective.as_ref().unwrap().children[0].hidden;
        assert_eq!(hidden(&program), Some(true), "the breakpoint hides it");

        program.emit_named("show", None).unwrap();
        program.prepare().unwrap();
        assert_eq!(hidden(&program), Some(false), "the action shows it anyway");
    }

    fn on_event(
        name: &str,
        effect: impl Into<hyperchad_actions::ActionEffect>,
    ) -> hyperchad_actions::Action {
        hyperchad_actions::Action {
            trigger: hyperchad_actions::ActionTrigger::Event(name.into()),
            effect: effect.into(),
        }
    }

    /// Shows (`false`) or hides (`true`) the element when `condition` holds.
    fn hide_when(
        condition: hyperchad_transformer::OverrideCondition,
        hidden: bool,
    ) -> hyperchad_transformer::ConfigOverride {
        hyperchad_transformer::ConfigOverride {
            condition,
            overrides: vec![hyperchad_transformer::OverrideItem::Hidden(hidden)],
            default: None,
        }
    }

    fn when_ui_state(key: &str, value: &str) -> hyperchad_transformer::OverrideCondition {
        hyperchad_transformer::OverrideCondition::UiState {
            key: key.into(),
            value: value.into(),
        }
    }

    /// A shell with these actions around a `panel` with these overrides.
    fn ui_state_page(
        panel_hidden: Option<bool>,
        overrides: Vec<hyperchad_transformer::ConfigOverride>,
        actions: Vec<hyperchad_actions::Action>,
    ) -> Container {
        Container {
            str_id: Some("shell".into()),
            actions,
            children: vec![Container {
                str_id: Some("panel".into()),
                hidden: panel_hidden,
                overrides,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn panel_hidden(program: &BmuxProgram) -> Option<bool> {
        program.effective.as_ref().unwrap().children[0].hidden
    }

    #[test]
    fn a_ui_state_action_restyles_what_depends_on_it() {
        let mut program = program();
        let page = ui_state_page(
            Some(true),
            vec![hide_when(when_ui_state("drawer", "open"), false)],
            vec![on_event(
                "toggle",
                hyperchad_actions::ActionType::toggle_ui_state("drawer", "open", "closed"),
            )],
        );
        program.apply_view(View::from(page), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(panel_hidden(&program), Some(true), "no state yet");

        program.emit_named("toggle", None).unwrap();
        program.prepare().unwrap();
        assert_eq!(program.actions.ui_state()["drawer"], "open");
        assert_eq!(panel_hidden(&program), Some(false), "the state shows it");
        program.commit_prepared();

        program
            .update(RuntimeEvent::Message(Message::Emit("toggle".into(), None)))
            .unwrap();
        // As after a scroll whose handler changed the state, which would
        // otherwise only move the committed layout
        program.scroll_reuse = true;
        program.prepare().unwrap();
        assert_eq!(program.actions.ui_state()["drawer"], "closed");
        assert_eq!(panel_hidden(&program), Some(true), "toggled back");
    }

    #[test]
    fn a_ui_state_outranks_a_breakpoint_and_an_action_style_outranks_both() {
        let mut program = program();
        program.responsive.insert(
            "small".into(),
            ResponsiveTrigger::MaxWidth(hyperchad_transformer::Number::from(800)),
        );
        let page = ui_state_page(
            None,
            // Declared first, the UI state still wins
            vec![
                hide_when(when_ui_state("drawer", "open"), false),
                hide_when("small".into(), true),
            ],
            vec![
                on_event(
                    "open",
                    hyperchad_actions::ActionType::set_ui_state("drawer", "open"),
                ),
                on_event(
                    "hide",
                    hyperchad_actions::ActionType::Style {
                        target: hyperchad_transformer::models::ElementTarget::ById(
                            hyperchad_transformer::models::Target::Literal("panel".into()),
                        ),
                        action: hyperchad_actions::StyleAction::SetDisplay(false),
                    },
                ),
            ],
        );
        program.apply_view(View::from(page), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(
            panel_hidden(&program),
            Some(true),
            "the breakpoint hides it"
        );

        program.emit_named("open", None).unwrap();
        program.prepare().unwrap();
        assert_eq!(panel_hidden(&program), Some(false), "the UI state shows it");

        program.emit_named("hide", None).unwrap();
        program.prepare().unwrap();
        assert_eq!(panel_hidden(&program), Some(true), "the action hides it");
    }

    #[test]
    fn a_ui_state_lasts_across_pages() {
        let mut program = program();
        let page = || {
            ui_state_page(
                Some(true),
                vec![hide_when(when_ui_state("drawer", "open"), false)],
                vec![on_event(
                    "open",
                    hyperchad_actions::ActionType::set_ui_state("drawer", "open"),
                )],
            )
        };
        program.apply_view(View::from(page()), None).unwrap();
        program.prepare().unwrap();
        program.emit_named("open", None).unwrap();

        // What navigating does, then the next page
        program.invalidate_document_work();
        program.apply_view(View::from(page()), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(program.actions.ui_state()["drawer"], "open");
        assert_eq!(panel_hidden(&program), Some(false), "the new page has it");
    }

    #[test]
    fn an_initial_ui_state_applies_and_actions_can_read_it() {
        use hyperchad_actions::{ActionType, logic::get_ui_state};

        let mut program = program();
        program
            .update(RuntimeEvent::Message(Message::UiState(
                "drawer".into(),
                "open".into(),
            )))
            .unwrap();
        let page = ui_state_page(
            Some(true),
            vec![hide_when(when_ui_state("drawer", "open"), false)],
            vec![on_event(
                "check",
                ActionType::Logic(
                    get_ui_state("drawer")
                        .eq(hyperchad_actions::logic::Value::String("open".into()))
                        .then(ActionType::set_ui_state("seen", "open drawer")),
                ),
            )],
        );
        program.apply_view(View::from(page), None).unwrap();
        program.prepare().unwrap();
        assert_eq!(panel_hidden(&program), Some(false), "it starts open");

        program.emit_named("check", None).unwrap();
        assert_eq!(program.actions.ui_state()["seen"], "open drawer");
    }

    #[test]
    fn responsive_projection_does_not_mutate_canonical_root() {
        let mut root = Container::default();
        root.overrides.push(hyperchad_transformer::ConfigOverride {
            condition: "small".into(),
            overrides: vec![hyperchad_transformer::OverrideItem::Hidden(true)],
            default: None,
        });
        let mut triggers = BTreeMap::new();
        triggers.insert(
            "small".into(),
            ResponsiveTrigger::MaxWidth(hyperchad_transformer::Number::from(800)),
        );
        let original = root.clone();
        resolve_overrides(&mut root, &triggers, &BTreeMap::new(), Size::new(80, 24));
        assert_eq!(root.hidden, Some(true));
        assert_eq!(original.hidden, None);
    }
}
