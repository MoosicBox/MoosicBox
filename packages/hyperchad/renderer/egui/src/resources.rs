//! UI-owned image lifecycle. Paint only selects/enqueues sources and draws textures.
//!
//! Backend integration: drain [`ResourceWorker::try_request`] outside paint, resolve
//! the selected source with an encoded-byte cap, call [`LoadRequest::decode`] on a
//! worker, and submit through [`ResourceWorker::complete`]. Every fetch failure must
//! use [`LoadRequest::fail`]. The UI calls [`ImageResources::install_completions`]
//! before traversal. No runtime, network client, or application asset registry is
//! owned here. Workers must enforce fetch timeouts and observe cancellation.
//!
//! Source policy: `srcset` supports uniform positive `w` or `x` descriptors (not
//! comma-containing/data URLs). Width candidates use authored `sizes`, resolved
//! against calculated content width and the viewport, otherwise content width.
//! Choose the smallest sufficient candidate, falling back to the largest. Source
//! strings are opaque to this module; the backend resolver decides allowed schemes.
//! SVG uses the existing egui extras rasterizer with external/embedded image
//! resolvers disabled. Raster decoders are restricted by dimensions/allocation.

use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

use eframe::egui::{self, Color32, ColorImage, Rect, TextureHandle, Vec2};
use hyperchad_transformer::{
    Container, Element,
    models::{ImageFit, ImageLoading},
};

use crate::{
    backend::NodeOutput,
    document::{Document, ElementKey, ElementStamp, MutationSummary},
    geometry::NodeGeometry,
    widgets::{
        WidgetAdapter,
        paint::{RoundedClip, clipped_image, clipped_rect},
    },
};

/// Hard resource admission budgets, including cancelled jobs not yet released.
#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    /// Maximum current-document image nodes; overflow invalidates readiness
    /// and paints no image at all.
    ///
    /// Entries are bookkeeping only (textures have their own budget), so
    /// this is generous: a real page easily holds hundreds of images (a
    /// `YouTube` search's 50 results with their action icons hold about 270).
    pub max_entries: usize,
    /// Maximum admitted jobs, including cancelled but unreleased jobs.
    pub max_inflight: usize,
    /// Maximum fetched body size (backend must enforce while streaming).
    pub max_encoded_bytes: usize,
    /// Maximum RGBA output bytes per job, plus decoder allocation limit.
    pub max_decoded_bytes: usize,
    /// Maximum sum of installed RGBA textures across live entries.
    pub max_texture_bytes: usize,
    /// Maximum raster dimension on either axis.
    pub max_dimension: u32,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_entries: 4096,
            max_inflight: 4,
            max_encoded_bytes: 8 * 1024 * 1024,
            max_decoded_bytes: 16 * 1024 * 1024,
            max_texture_bytes: 64 * 1024 * 1024,
            max_dimension: 4096,
        }
    }
}

/// Capture evidence: failed/deferred images are NOT successful readiness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceStatus {
    /// Not requested yet, including offscreen lazy images and admission waiters.
    Deferred,
    /// Fetch/decode or UI installation is outstanding.
    Queued,
    /// A validated texture is installed on the UI thread.
    Ready,
    /// Terminal failure; retry must be requested explicitly.
    Failed(String),
}

/// Exact image membership and status for the current reconciled document.
#[derive(Clone, Debug)]
pub struct ResourceSnapshot {
    /// Full stamps, selected sources, and statuses in stable key order.
    pub entries: Vec<(ElementStamp, Option<String>, ResourceStatus)>,
    /// Total bytes of currently installed RGBA textures.
    pub texture_bytes: usize,
    /// Admission failure invalidates the whole snapshot rather than appearing empty/ready.
    pub diagnostic: Option<String>,
}

impl ResourceSnapshot {
    /// True only if every image, including lazy ones, has an installed texture.
    #[must_use]
    pub fn all_ready(&self) -> bool {
        self.diagnostic.is_none()
            && self
                .entries
                .iter()
                .all(|(_, _, status)| *status == ResourceStatus::Ready)
    }
}

/// Resource evidence for exactly the host-supplied, post-frame image membership.
///
/// Omitted images remain in [`ResourceSnapshot`]. The host must derive required
/// stamps from current participating, clipped viewport-visible image geometry;
/// this type neither guesses visibility nor silently excludes failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneResourceReadiness {
    /// Current stamps and selected sources with installed textures.
    pub ready: Vec<(ElementStamp, String)>,
    /// Current stamps and selected sources awaiting admission or completion.
    pub pending: Vec<(ElementStamp, String)>,
    /// Required failures, including missing sources and inconsistent ready state.
    pub failed: Vec<(ElementStamp, Option<String>, String)>,
    /// Current images absent from reconciliation or not yet source-selected.
    pub unobserved: Vec<ElementStamp>,
    /// Stale document/entry generations or required nodes that are not images.
    pub stale: Vec<ElementStamp>,
    /// Global admission failure blocks even an otherwise empty required scene.
    pub diagnostic: Option<String>,
}

impl SceneResourceReadiness {
    /// True only when every supplied image has current installed resource evidence.
    /// An empty required scene is ready only when no global diagnostic exists.
    #[must_use]
    pub const fn is_ready(&self) -> bool {
        self.diagnostic.is_none()
            && self.pending.is_empty()
            && self.failed.is_empty()
            && self.unobserved.is_empty()
            && self.stale.is_empty()
    }
}

/// One admitted load. Keep this value alive through fetch/decode; it is the permit.
/// A resolver must cap streamed bytes at `max_encoded_bytes` and complete failures.
#[must_use = "an admitted image load must be completed or explicitly cancelled"]
pub struct LoadRequest {
    /// What the load is for, validated before texture installation.
    owner: LoadOwner,
    /// Selected opaque source for the backend resolver.
    pub source: String,
    /// Maximum body bytes; enforce while fetching, not only after buffering.
    pub max_encoded_bytes: usize,
    ticket: u64,
    target: [u32; 2],
    limits: ResourceLimits,
    cancelled: Arc<AtomicBool>,
}

/// What a load installs into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadOwner {
    /// The image node at this full document generation.
    Image(ElementStamp),
    /// The shared placeholder named by the request's source.
    Placeholder,
}

impl LoadRequest {
    /// The image node this load is for, or `None` for a shared placeholder,
    /// which belongs to every image naming it rather than to one node.
    #[allow(
        clippy::must_use_candidate,
        reason = "repository forbids function-level must_use on Option"
    )]
    pub const fn stamp(&self) -> Option<ElementStamp> {
        match self.owner {
            LoadOwner::Image(stamp) => Some(stamp),
            LoadOwner::Placeholder => None,
        }
    }

    /// Whether removal, replacement, retry, or source selection retired this job.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Decode fetched bytes away from the UI thread; never installs textures.
    #[must_use]
    pub fn decode(self, bytes: &[u8]) -> LoadCompletion {
        let result = if self.is_cancelled() {
            Err("image load cancelled".to_owned())
        } else {
            decode(bytes, self.target, self.limits)
        };
        LoadCompletion {
            request: self,
            result,
        }
    }

    /// Make a fetch/timeout/cancellation failure visible to capture and diagnostics.
    #[must_use]
    pub fn fail(self, message: impl Into<String>) -> LoadCompletion {
        LoadCompletion {
            request: self,
            result: Err(message.into()),
        }
    }
}

/// Decoded CPU data only; the private ticket cannot be forged by the resolver.
pub struct LoadCompletion {
    request: LoadRequest,
    result: Result<Decoded, String>,
}

/// A decoded image.
struct Decoded {
    image: ColorImage,
    /// Rasterized from a vector image (SVG) at the requested target size.
    vector: bool,
}

/// Backend-owned receiver/sender; clone for an existing async execution facility.
#[derive(Clone)]
pub struct ResourceWorker {
    requests: flume::Receiver<LoadRequest>,
    completions: flume::Sender<LoadCompletion>,
}

impl ResourceWorker {
    /// Nonblocking request admission; perform fetch/decode after returning to backend.
    #[allow(
        clippy::must_use_candidate,
        reason = "repository forbids function-level must_use on Option; LoadRequest itself is must_use"
    )]
    pub fn try_request(&self) -> Option<LoadRequest> {
        self.requests.try_recv().ok()
    }

    /// Submit a completion and wake the UI. Never waits for queue capacity.
    ///
    /// # Errors
    /// * Returns the completion if the UI is gone or its bounded queue is full.
    ///   Retain and retry on full; do not discard a live completion.
    pub fn complete(
        &self,
        completion: LoadCompletion,
        context: &egui::Context,
    ) -> Result<(), Box<LoadCompletion>> {
        self.completions
            .try_send(completion)
            .map_err(|error| Box::new(error.into_inner()))?;
        context.request_repaint();
        Ok(())
    }
}

/// One source's load and installed texture.
struct Load {
    status: ResourceStatus,
    ticket: u64,
    cancelled: Option<Arc<AtomicBool>>,
    texture: Option<TextureHandle>,
    bytes: usize,
    /// Natural size of the decoded image in logical pixels: its pixel size
    /// for a raster, its own width and height for an SVG.
    natural: Option<Vec2>,
    /// Raster size the texture was made for; a vector image is rasterized
    /// again when its box needs another.
    target: [u32; 2],
    /// Whether the texture is a rasterized vector image (SVG).
    vector: bool,
}

impl Default for Load {
    fn default() -> Self {
        Self {
            status: ResourceStatus::Deferred,
            ticket: 0,
            cancelled: None,
            texture: None,
            bytes: 0,
            natural: None,
            target: [0, 0],
            vector: false,
        }
    }
}

impl Load {
    fn cancel(&mut self) {
        if let Some(cancelled) = self.cancelled.take() {
            cancelled.store(true, Ordering::Release);
        }
        self.texture = None;
        self.bytes = 0;
    }

    /// Records the outcome of offering this load's request to the worker.
    fn admitted(&mut self, admission: Admission) {
        match admission {
            Admission::Sent { ticket, cancelled } => {
                self.cancelled = Some(cancelled);
                self.ticket = ticket;
                self.status = ResourceStatus::Queued;
            }
            Admission::Full => {}
            Admission::Disconnected => {
                log::warn!("hyperchad egui: image worker disconnected");
                self.status = ResourceStatus::Failed("image worker disconnected".into());
            }
        }
    }

    /// Fails this load of `source` with `error`, logged at warn level so a
    /// missing image always says why.
    fn fail(&mut self, source: &str, error: impl Into<String>) {
        let error = error.into();
        log::warn!("hyperchad egui: image {source} failed: {error}");
        self.status = ResourceStatus::Failed(error);
    }

    /// Whether `request` is this load's current, live request.
    fn awaits(&self, request: &LoadRequest) -> bool {
        self.ticket == request.ticket
            && !request.is_cancelled()
            && self.status == ResourceStatus::Queued
    }

    /// Installs a decoded image as this load's texture, or fails the load
    /// when it doesn't fit. `used` is every installed texture's bytes,
    /// including this load's current one, which the new texture replaces.
    /// Returns whether the natural size changed.
    fn install(
        &mut self,
        request: &LoadRequest,
        result: Result<Decoded, String>,
        used: usize,
        limits: ResourceLimits,
        context: &egui::Context,
    ) -> bool {
        self.cancelled = None;
        let Decoded { image, vector } = match result {
            Ok(decoded) => decoded,
            Err(error) => {
                self.fail(&request.source, error);
                return false;
            }
        };
        let bytes = image.pixels.len().saturating_mul(4);
        let max_side = context.input(|input| input.max_texture_side);
        let available = limits
            .max_texture_bytes
            .saturating_sub(used.saturating_sub(self.bytes));
        if image.size.iter().any(|side| *side > max_side) {
            self.fail(&request.source, "image exceeds GPU texture dimensions");
            return false;
        }
        if bytes > available {
            self.fail(&request.source, "image texture budget exhausted");
            return false;
        }
        let natural = image.source_size;
        let changed = natural.x > 0.0 && natural.y > 0.0 && self.natural != Some(natural);
        if changed {
            self.natural = Some(natural);
        }
        self.vector = vector;
        self.target = request.target;
        self.texture = Some(context.load_texture(
            format!("hyperchad-image-{}", request.ticket),
            image,
            egui::TextureOptions::LINEAR,
        ));
        self.bytes = bytes;
        self.status = ResourceStatus::Ready;
        changed
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// The outcome of offering a request to the worker.
enum Admission {
    Sent {
        ticket: u64,
        cancelled: Arc<AtomicBool>,
    },
    /// Every permit is in use, or the request queue is full; try again later.
    Full,
    Disconnected,
}

/// An image node's selected source and its load.
struct Entry {
    stamp: ElementStamp,
    source: Option<String>,
    load: Load,
}

/// Persistent image adapter. It must be reconciled before painting a document.
/// No orphan texture cache: removal/replacement drops its texture handle at once.
///
/// An image naming a `placeholder` draws it while its own texture loads and
/// in its place when its load fails. Each placeholder loads once, into one
/// texture shared by every current image naming it, through the same permits
/// and texture budget as the images. It is dropped once no current image
/// names it.
pub struct ImageResources {
    limits: ResourceLimits,
    entries: BTreeMap<ElementKey, Entry>,
    /// Shared placeholder loads by source.
    placeholders: BTreeMap<String, Load>,
    requests: flume::Sender<LoadRequest>,
    completions: flume::Receiver<LoadCompletion>,
    permits: Vec<Weak<AtomicBool>>,
    next_ticket: u64,
    diagnostic: Option<String>,
    /// Ancestor rounded clips for the next paint of this image.
    clips: Option<(ElementStamp, Vec<RoundedClip>)>,
    /// A natural size changed since layout last asked.
    natural_changed: bool,
    /// Display density and viewport size of the last paint.
    density: f32,
    viewport: Vec2,
}

impl ImageResources {
    /// Create bounded queues. Zero budgets reject admission rather than unbounding.
    #[must_use]
    pub fn new(limits: ResourceLimits) -> (Self, ResourceWorker) {
        let (requests, receiver) = flume::bounded(limits.max_inflight.max(1));
        let (sender, completions) = flume::bounded(limits.max_inflight.max(1));
        (
            Self {
                limits,
                entries: BTreeMap::new(),
                placeholders: BTreeMap::new(),
                requests,
                completions,
                permits: Vec::new(),
                next_ticket: 0,
                diagnostic: None,
                clips: None,
                natural_changed: false,
                density: 1.0,
                viewport: Vec2::ZERO,
            },
            ResourceWorker {
                requests: receiver,
                completions: sender,
            },
        )
    }

    /// Capture exact membership, failures, and installed texture memory.
    ///
    /// Placeholders are not entries: an image is ready only once its own
    /// texture is installed. Their textures do count toward `texture_bytes`.
    #[must_use]
    pub fn snapshot(&self) -> ResourceSnapshot {
        ResourceSnapshot {
            entries: self
                .entries
                .values()
                .map(|entry| (entry.stamp, entry.source.clone(), entry.load.status.clone()))
                .collect(),
            texture_bytes: self.texture_bytes(),
            diagnostic: self.diagnostic.clone(),
        }
    }

    /// Bytes of every installed texture, images and placeholders alike.
    fn texture_bytes(&self) -> usize {
        self.entries
            .values()
            .map(|entry| entry.load.bytes)
            .chain(self.placeholders.values().map(|load| load.bytes))
            .sum()
    }

    /// Assess exactly the host's current post-frame required image stamps.
    ///
    /// This does not mutate loads or weaken global [`ResourceSnapshot::all_ready`].
    /// Unselected valid authored sources are unobserved, not ready. Missing sources
    /// are explicit failures, even if the node was never painted. Duplicate stamps
    /// are reported once, in their first supplied order. The caller must also keep
    /// document/geometry and required membership stable across capture frames.
    #[must_use]
    pub fn scene_readiness(
        &self,
        document: &Document,
        required: &[ElementStamp],
    ) -> SceneResourceReadiness {
        let mut result = SceneResourceReadiness {
            ready: Vec::new(),
            pending: Vec::new(),
            failed: Vec::new(),
            unobserved: Vec::new(),
            stale: Vec::new(),
            diagnostic: self.diagnostic.clone(),
        };
        for (index, &stamp) in required.iter().enumerate() {
            if required[..index].contains(&stamp) {
                continue;
            }
            if !document.is_current(stamp) {
                result.stale.push(stamp);
                continue;
            }
            let Some(Container {
                element:
                    Element::Image {
                        source, source_set, ..
                    },
                ..
            }) = document.get(stamp.key)
            else {
                result.stale.push(stamp);
                continue;
            };
            let entry = self.entries.get(&stamp.key);
            if entry.is_some_and(|entry| entry.stamp != stamp) {
                result.stale.push(stamp);
                continue;
            }
            if let Some(Entry {
                source,
                load:
                    Load {
                        status: ResourceStatus::Failed(error),
                        ..
                    },
                ..
            }) = entry
            {
                result.failed.push((stamp, source.clone(), error.clone()));
                continue;
            }
            let has_authored_source = source
                .as_deref()
                .is_some_and(|source| !source.trim().is_empty())
                || source_set
                    .as_deref()
                    .is_some_and(|set| !set.trim().is_empty());
            if !has_authored_source {
                result
                    .failed
                    .push((stamp, None, "image source missing".into()));
                continue;
            }
            let Some(entry) = entry else {
                result.unobserved.push(stamp);
                continue;
            };
            let Some(source) = entry
                .source
                .as_ref()
                .filter(|source| !source.trim().is_empty())
            else {
                result.unobserved.push(stamp);
                continue;
            };
            match &entry.load.status {
                ResourceStatus::Ready if entry.load.texture.is_some() => {
                    result.ready.push((stamp, source.clone()));
                }
                ResourceStatus::Ready => result.failed.push((
                    stamp,
                    Some(source.clone()),
                    "ready image texture missing".into(),
                )),
                ResourceStatus::Deferred | ResourceStatus::Queued => {
                    result.pending.push((stamp, source.clone()));
                }
                ResourceStatus::Failed(error) => {
                    result
                        .failed
                        .push((stamp, Some(source.clone()), error.clone()));
                }
            }
        }
        result
    }

    /// Explicit retry; no automatic infinite retry loop for broken artwork.
    /// Returns false if the key is not a current reconciled image.
    pub fn retry(&mut self, key: ElementKey) -> bool {
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        entry.load.cancel();
        entry.load.status = ResourceStatus::Deferred;
        true
    }

    /// UI-thread-only installation, before traversal. Validates both document
    /// generation and request ticket, including same-generation responsive changes.
    /// Returns number of accepted terminal completions (success OR failure).
    pub fn install_completions(&mut self, document: &Document, context: &egui::Context) -> usize {
        let mut accepted = 0;
        while let Ok(completion) = self.completions.try_recv() {
            let LoadCompletion { request, result } = completion;
            let used = self.texture_bytes();
            let load = match request.owner {
                LoadOwner::Image(stamp) => self
                    .entries
                    .get_mut(&stamp.key)
                    .filter(|entry| document.is_current(stamp) && entry.stamp == stamp)
                    .map(|entry| &mut entry.load),
                LoadOwner::Placeholder => self.placeholders.get_mut(&request.source),
            };
            let Some(load) = load.filter(|load| load.awaits(&request)) else {
                continue;
            };
            let natural_changed = load.install(&request, result, used, self.limits, context);
            // A placeholder's size never lays its images out.
            if natural_changed && matches!(request.owner, LoadOwner::Image(_)) {
                self.natural_changed = true;
            }
            accepted += 1;
        }
        self.permits.retain(|permit| permit.strong_count() > 0);
        accepted
    }

    /// Selects the responsive source for the box in `geometry` and queues
    /// its load, and its placeholder's while it has no texture, when the
    /// image is eager or `visible`.
    fn select_and_queue(
        &mut self,
        stamp: ElementStamp,
        element: &Element,
        geometry: &NodeGeometry<ElementKey>,
        visible: bool,
    ) -> Result<(), String> {
        let Element::Image {
            source,
            source_set,
            sizes,
            loading,
            placeholder,
            ..
        } = element
        else {
            return Err("image adapter received a non-image node".into());
        };
        let rect = geometry.content_box;
        let (density, viewport) = (self.density, self.viewport);
        let slot = sizes.as_ref().map_or_else(
            || rect.width(),
            |size| size.calc(rect.width(), viewport.x, viewport.y),
        );
        let selected = select_source(source.as_deref(), source_set.as_deref(), slot, density);
        let entry = self
            .entries
            .get_mut(&stamp.key)
            .ok_or("image adapter must reconcile before painting")?;
        if entry.stamp != stamp || geometry.key != stamp.key {
            return Err("image stamp/geometry mismatch".into());
        }
        match selected {
            Ok(source) => {
                if entry.source.as_deref() != Some(&source) {
                    entry.load.cancel();
                    entry.source = Some(source);
                    entry.load.natural = None;
                    entry.load.status = ResourceStatus::Deferred;
                }
            }
            Err(error) => {
                entry.load.cancel();
                entry.source = None;
                entry
                    .load
                    .fail(source.as_deref().unwrap_or("(no source)"), error);
            }
        }
        let lazy = *loading == Some(ImageLoading::Lazy);
        if !lazy || visible {
            let target = raster_target(rect.size(), density, self.limits.max_dimension);
            match target {
                Ok(target) => {
                    let entry = self
                        .entries
                        .get_mut(&stamp.key)
                        .ok_or("image state missing")?;
                    // A vector image rasterizes again for a new box size (say,
                    // once its natural size laid it out), keeping the old
                    // texture until the new one is installed.
                    if entry.load.vector
                        && entry.load.status == ResourceStatus::Ready
                        && entry.load.target != target
                    {
                        entry.load.status = ResourceStatus::Deferred;
                    }
                    let shows_placeholder = entry.load.texture.is_none();
                    // The placeholder goes first: it is shared, so it is
                    // usually one small load in front of many images.
                    if shows_placeholder && let Some(placeholder) = placeholder {
                        self.queue_placeholder(placeholder, target)?;
                    }
                    self.queue(stamp.key, target)?;
                }
                Err(error) => {
                    let entry = self
                        .entries
                        .get_mut(&stamp.key)
                        .ok_or("image state missing")?;
                    entry.load.cancel();
                    let source = entry.source.clone().unwrap_or_default();
                    entry.load.fail(&source, error);
                }
            }
        }
        Ok(())
    }

    fn queue(&mut self, key: ElementKey, target: [u32; 2]) -> Result<(), String> {
        let entry = self.entries.get(&key).ok_or("image was not reconciled")?;
        if entry.load.status != ResourceStatus::Deferred {
            return Ok(());
        }
        let Some(source) = entry.source.clone() else {
            return Ok(());
        };
        let admission = self.send(LoadOwner::Image(entry.stamp), source, target)?;
        self.entries
            .get_mut(&key)
            .ok_or("image was not reconciled")?
            .load
            .admitted(admission);
        Ok(())
    }

    /// Queues the shared placeholder `source` for a box rasterized at
    /// `target`. A vector placeholder rasterizes for the largest box that
    /// shows it, so it rasterizes again, keeping its texture until the new
    /// one is installed, when a larger box needs it.
    fn queue_placeholder(&mut self, source: &str, target: [u32; 2]) -> Result<(), String> {
        let Some(load) = self.placeholders.get_mut(source) else {
            return Ok(());
        };
        let installed = load.target;
        let target = [target[0].max(installed[0]), target[1].max(installed[1])];
        if load.vector && load.status == ResourceStatus::Ready && target != installed {
            load.status = ResourceStatus::Deferred;
        }
        if load.status != ResourceStatus::Deferred {
            return Ok(());
        }
        let admission = self.send(LoadOwner::Placeholder, source.to_owned(), target)?;
        if let Some(load) = self.placeholders.get_mut(source) {
            load.admitted(admission);
        }
        Ok(())
    }

    /// Offers a request to the worker when a permit is free.
    fn send(
        &mut self,
        owner: LoadOwner,
        source: String,
        target: [u32; 2],
    ) -> Result<Admission, String> {
        self.permits.retain(|permit| permit.strong_count() > 0);
        if self.permits.len() >= self.limits.max_inflight {
            return Ok(Admission::Full);
        }
        let ticket = self
            .next_ticket
            .checked_add(1)
            .ok_or("image ticket exhausted")?;
        self.next_ticket = ticket;
        let cancelled = Arc::new(AtomicBool::new(false));
        let request = LoadRequest {
            owner,
            source,
            max_encoded_bytes: self.limits.max_encoded_bytes,
            ticket,
            target,
            limits: self.limits,
            cancelled: cancelled.clone(),
        };
        Ok(match self.requests.try_send(request) {
            Ok(()) => {
                self.permits.push(Arc::downgrade(&cancelled));
                Admission::Sent { ticket, cancelled }
            }
            Err(flume::TrySendError::Full(_)) => Admission::Full,
            Err(flume::TrySendError::Disconnected(_)) => Admission::Disconnected,
        })
    }
}

/// The placeholder an image names, unless it names none or a blank one.
fn placeholder_of(container: &Container) -> Option<&str> {
    match &container.element {
        Element::Image {
            placeholder: Some(placeholder),
            ..
        } if !placeholder.trim().is_empty() => Some(placeholder),
        _ => None,
    }
}

impl WidgetAdapter for ImageResources {
    fn reconcile(
        &mut self,
        document: &Document,
        _mutations: &[MutationSummary],
    ) -> Result<(), String> {
        self.diagnostic = None;
        self.entries
            .retain(|_, entry| document.is_current(entry.stamp));
        let keys = document.keys();
        let count = keys
            .iter()
            .filter(|key| {
                document
                    .get(**key)
                    .is_some_and(|node| matches!(node.element, Element::Image { .. }))
            })
            .count();
        if count > self.limits.max_entries {
            // Refuse the entire snapshot: never claim partial image membership is ready.
            self.entries.clear();
            self.placeholders.clear();
            let diagnostic = format!(
                "image entry budget exceeded: {count} > {}",
                self.limits.max_entries
            );
            self.diagnostic = Some(diagnostic.clone());
            return Err(diagnostic);
        }
        let mut placeholders = BTreeMap::new();
        for key in keys {
            let Some(node) = document.get(key) else {
                continue;
            };
            if !matches!(node.element, Element::Image { .. }) {
                continue;
            }
            let stamp = document.stamp(key).ok_or("image stamp missing")?;
            self.entries.entry(key).or_insert_with(|| Entry {
                stamp,
                source: None,
                load: Load::default(),
            });
            if let Some(placeholder) = placeholder_of(node) {
                let load = self.placeholders.remove(placeholder).unwrap_or_default();
                placeholders.insert(placeholder.to_owned(), load);
            }
        }
        // Placeholders no current image names drop here, cancelling their loads.
        self.placeholders = placeholders;
        Ok(())
    }

    fn paint_node(
        &mut self,
        ui: &mut egui::Ui,
        stamp: ElementStamp,
        authored: &Container,
        calculated: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<NodeOutput, String> {
        let Element::Image { fit, alt, .. } = &authored.element else {
            return Err("image adapter received a non-image node".into());
        };
        let rect = geometry.content_box;
        let visible = geometry.visible_bounds().is_some() && rect.intersects(ui.clip_rect());
        self.density = ui.ctx().pixels_per_point();
        self.viewport = ui.ctx().content_rect().size();
        self.select_and_queue(stamp, &authored.element, geometry, visible)?;
        let entry = self.entries.get(&stamp.key).ok_or("image state missing")?;
        let response = ui.interact(
            rect,
            ui.scope_id().with(("image", stamp.key)),
            egui::Sense::hover(),
        );
        if visible {
            let painter = ui.painter().with_clip_rect(
                geometry
                    .paint_clip
                    .intersect(ui.clip_rect())
                    .intersect(rect),
            );
            // Ancestor rounded overflow clips, then the image's own corners.
            let mut clips = self
                .clips
                .take()
                .filter(|(source, _)| *source == stamp)
                .map(|(_, clips)| clips)
                .unwrap_or_default();
            clips.extend(RoundedClip::inner(
                calculated,
                geometry.border_box,
                geometry.transform.scale,
            ));
            let placeholder = placeholder_of(authored).and_then(|name| self.placeholders.get(name));
            paint_entry(
                &painter,
                entry,
                placeholder,
                rect,
                fit.unwrap_or_default(),
                alt.as_deref(),
                &clips,
            );
        }
        if let ResourceStatus::Failed(error) = &entry.load.status {
            // Surface failure through FramePainter as well as the exact capture snapshot.
            return Err(format!("image {:?}: {error}", entry.source));
        }
        Ok(NodeOutput {
            response,
            value: None,
        })
    }

    fn set_rounded_clips(&mut self, source: ElementStamp, clips: &[RoundedClip]) {
        self.clips = Some((source, clips.to_vec()));
    }

    /// An eager image loads whatever its box: one without an authored size
    /// is empty, so never painted, until its natural size lays it out.
    fn prepare_node(
        &mut self,
        stamp: ElementStamp,
        authored: &Container,
        geometry: &NodeGeometry<ElementKey>,
    ) -> Result<(), String> {
        if geometry.visible_bounds().is_some() || !self.entries.contains_key(&stamp.key) {
            return Ok(());
        }
        self.select_and_queue(stamp, &authored.element, geometry, false)
    }

    fn intrinsic_size(&self, key: ElementKey) -> Option<Vec2> {
        self.entries.get(&key).and_then(|entry| entry.load.natural)
    }

    fn take_layout_invalidation(&mut self) -> bool {
        std::mem::take(&mut self.natural_changed)
    }

    /// Images still loading, plus placeholders in flight, which change what
    /// their images show once installed.
    fn pending_resources(&self) -> usize {
        let images = self
            .entries
            .values()
            .filter(|entry| {
                matches!(
                    entry.load.status,
                    ResourceStatus::Queued | ResourceStatus::Deferred
                )
            })
            .count();
        let placeholders = self
            .placeholders
            .values()
            .filter(|load| load.status == ResourceStatus::Queued)
            .count();
        images + placeholders
    }
}

/// The texture an image shows and the load it belongs to: its own, else
/// its placeholder's while it loads or after it fails.
fn shown<'a>(
    entry: &'a Entry,
    placeholder: Option<&'a Load>,
) -> Option<(&'a TextureHandle, &'a Load)> {
    [Some(&entry.load), placeholder]
        .into_iter()
        .flatten()
        .find_map(|load| Some((load.texture.as_ref()?, load)))
}

/// Paints what [`shown`] picks, else a box with the alt text or failure,
/// clipped.
fn paint_entry(
    painter: &egui::Painter,
    entry: &Entry,
    placeholder: Option<&Load>,
    rect: Rect,
    fit: ImageFit,
    alt: Option<&str>,
    clips: &[RoundedClip],
) {
    if let Some((texture, load)) = shown(entry, placeholder) {
        let natural = load.natural.unwrap_or_else(|| texture.size_vec2());
        let (destination, uv) = fitted(rect, natural, fit);
        painter.add(clipped_image(
            texture.id(),
            destination,
            uv,
            Color32::WHITE,
            clips,
        ));
    } else {
        painter.add(clipped_rect(rect, Color32::from_gray(40), clips));
        let label = match &entry.load.status {
            ResourceStatus::Failed(error) => {
                format!("{}: {error}", alt.unwrap_or("Image failed"))
            }
            _ => alt.map_or_else(|| "Loading image…".into(), str::to_owned),
        };
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(12.0),
            Color32::LIGHT_GRAY,
        );
    }
}

/// Responsive selection without performing I/O or depending on a native loader.
///
/// # Errors
/// * Missing source, invalid dimensions, malformed/mixed/duplicate descriptors.
pub fn select_source(
    source: Option<&str>,
    source_set: Option<&str>,
    slot: f32,
    density: f32,
) -> Result<String, String> {
    if !slot.is_finite() || slot < 0.0 || !density.is_finite() || density <= 0.0 {
        return Err("invalid responsive image dimensions".into());
    }
    let Some(set) = source_set.filter(|set| !set.trim().is_empty()) else {
        return source
            .filter(|source| !source.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "image source missing".into());
    };
    let mut candidates = Vec::new();
    let mut kind = None;
    for candidate in set.split(',') {
        let mut parts = candidate.split_whitespace();
        let url = parts.next().ok_or("empty srcset candidate")?;
        let descriptor = parts.next().unwrap_or("1x");
        if parts.next().is_some() {
            return Err("invalid srcset candidate".into());
        }
        let unit = descriptor.chars().last().ok_or("empty srcset descriptor")?;
        if !matches!(unit, 'w' | 'x') || kind.is_some_and(|kind| kind != unit) {
            return Err("mixed or invalid srcset descriptors".into());
        }
        kind = Some(unit);
        let value: f32 = descriptor[..descriptor.len() - 1]
            .parse()
            .map_err(|_| "invalid srcset size")?;
        if !value.is_finite() || value <= 0.0 || (unit == 'w' && value.fract() != 0.0) {
            return Err("invalid srcset size".into());
        }
        if candidates
            .iter()
            .any(|(existing, _): &(f32, &str)| existing.total_cmp(&value).is_eq())
        {
            return Err("duplicate srcset size".into());
        }
        candidates.push((value, url));
    }
    if kind == Some('x')
        && !candidates
            .iter()
            .any(|(value, _)| value.total_cmp(&1.0).is_eq())
        && let Some(source) = source.filter(|source| !source.trim().is_empty())
    {
        candidates.push((1.0, source));
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let target = if kind == Some('w') {
        slot * density
    } else {
        density
    };
    candidates
        .iter()
        .find(|(size, _)| *size >= target)
        .or_else(|| candidates.last())
        .map(|(_, url)| (*url).to_owned())
        .ok_or_else(|| "empty srcset".into())
}

// Convert physical raster dimensions only after rejecting invalid layout input.
// Work in f64 so a finite f32 size/density product cannot overflow; clamp BEFORE
// integer conversion. Clipping the target limits work, not authored layout size.
fn raster_target(size: Vec2, density: f32, maximum: u32) -> Result<[u32; 2], String> {
    if maximum == 0 || !density.is_finite() || density <= 0.0 {
        return Err("invalid image raster density or dimension budget".into());
    }
    let dimension = |logical: f32| {
        if !logical.is_finite() || logical < 0.0 {
            return Err("invalid image raster dimensions".to_owned());
        }
        let bounded = (f64::from(logical) * f64::from(density))
            .ceil()
            .clamp(1.0, f64::from(maximum));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "finite ceiled value clamped to inclusive 1..=u32 maximum before conversion"
        )]
        let pixels = bounded as u32;
        Ok(pixels)
    };
    Ok([dimension(size.x)?, dimension(size.y)?])
}

/// Where an image with the natural size `intrinsic` (logical pixels) draws
/// in its content box `rect`, with which texture coordinates, like CSS
/// `object-fit`.
///
/// [`ImageFit::Default`] is what the HTML renderer emits as `object-fit:
/// unset`: the initial `fill`. An image keeps its aspect ratio through its
/// box instead: one with one or no authored dimension is laid out from its
/// natural size (`Container::intrinsic_size`).
fn fitted(rect: Rect, intrinsic: Vec2, fit: ImageFit) -> (Rect, Rect) {
    let uv = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
    if !intrinsic.x.is_finite() || !intrinsic.y.is_finite() || intrinsic.min_elem() <= 0.0 {
        return (rect, uv);
    }
    match fit {
        ImageFit::Default | ImageFit::Fill => (rect, uv),
        ImageFit::Cover => {
            let scale = (rect.size() / intrinsic).max_elem();
            let fraction = rect.size() / (intrinsic * scale);
            (rect, Rect::from_center_size(egui::pos2(0.5, 0.5), fraction))
        }
        ImageFit::None => (Rect::from_center_size(rect.center(), intrinsic), uv),
        ImageFit::Contain => {
            let scale = (rect.size() / intrinsic).min_elem();
            (Rect::from_center_size(rect.center(), intrinsic * scale), uv)
        }
    }
}

fn decode(bytes: &[u8], target: [u32; 2], limits: ResourceLimits) -> Result<Decoded, String> {
    if bytes.len() > limits.max_encoded_bytes {
        return Err("encoded image budget exceeded".into());
    }
    let svg = std::str::from_utf8(bytes).is_ok_and(|text| {
        text.trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
    });
    let image = if svg {
        // Resolve neither local files nor nested raster/data images from SVG.
        // The rasterizer caps the output regardless of authored SVG dimensions.
        let side = u32::try_from((limits.max_decoded_bytes / 4).isqrt())
            .unwrap_or(u32::MAX)
            .min(limits.max_dimension);
        if side == 0 {
            return Err("decoded image budget is zero".into());
        }
        let mut options = default_loader_options(egui_extras::image::load_svg_bytes_with_size);
        options.image_href_resolver.resolve_string = Box::new(|_, _| None);
        options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
        let target = target.map(|dimension| dimension.clamp(1, side));
        egui_extras::image::load_svg_bytes_with_size(
            bytes,
            egui::SizeHint::Size {
                width: target[0],
                height: target[1],
                maintain_aspect_ratio: true,
            },
            &options,
        )?
    } else {
        let mut reader = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|error| error.to_string())?;
        let mut decoder_limits = image::Limits::default();
        decoder_limits.max_image_width = Some(limits.max_dimension);
        decoder_limits.max_image_height = Some(limits.max_dimension);
        decoder_limits.max_alloc = Some(limits.max_decoded_bytes as u64);
        reader.limits(decoder_limits);
        let image = reader
            .decode()
            .map_err(|error| error.to_string())?
            .into_rgba8();
        let size = [image.width() as usize, image.height() as usize];
        if size[0].saturating_mul(size[1]).saturating_mul(4) > limits.max_decoded_bytes {
            return Err("decoded image budget exceeded".into());
        }
        ColorImage::from_rgba_unmultiplied(size, image.as_raw())
    };
    if image.pixels.len().saturating_mul(4) > limits.max_decoded_bytes {
        return Err("decoded image budget exceeded".into());
    }
    Ok(Decoded { image, vector: svg })
}

// Infer the transitive SVG options type through its public loader signature.
fn default_loader_options<T: Default>(
    _loader: impl Fn(&[u8], egui::SizeHint, &T) -> Result<ColorImage, String>,
) -> T {
    T::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::ViewOrigin;
    use hyperchad_renderer::View;

    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="4"><rect width="8" height="4" fill="#ff0000"/></svg>"##;

    fn document() -> Document {
        let mut document = Document::new();
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        element: Element::Image {
                            source: Some("fixture.svg".into()),
                            alt: None,
                            fit: None,
                            source_set: None,
                            sizes: None,
                            loading: None,
                            placeholder: None,
                        },
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        document
    }

    fn fixture(limits: ResourceLimits) -> (Document, ElementKey, ImageResources, ResourceWorker) {
        let document = document();
        let key = document.keys()[0];
        let (mut resources, worker) = ImageResources::new(limits);
        resources.reconcile(&document, &[]).unwrap();
        resources.entries.get_mut(&key).unwrap().source = Some("fixture.svg".into());
        (document, key, resources, worker)
    }

    fn submit(worker: &ResourceWorker, completion: LoadCompletion, context: &egui::Context) {
        assert!(worker.complete(completion, context).is_ok());
    }

    #[test]
    fn successful_svg_raster_and_texture_reclamation() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits::default());
        let context = egui::Context::default();
        let baseline_textures = context.tex_manager().read().num_allocated();
        resources.queue(key, [8, 4]).unwrap();
        assert_eq!(resources.pending_resources(), 1);
        let completion = worker.try_request().unwrap().decode(SVG);
        assert!(completion.result.is_ok());
        submit(&worker, completion, &context);
        assert_eq!(resources.install_completions(&document, &context), 1);
        assert!(resources.snapshot().all_ready());
        assert_eq!(resources.snapshot().texture_bytes, 8 * 4 * 4);
        assert_eq!(
            context.tex_manager().read().num_allocated(),
            baseline_textures + 1
        );
        assert!(resources.retry(key));
        assert_eq!(
            context.tex_manager().read().num_allocated(),
            baseline_textures
        );
        assert_eq!(resources.snapshot().texture_bytes, 0);
        assert!(!resources.snapshot().all_ready());
        let mut png = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(2, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        resources.queue(key, [2, 1]).unwrap();
        submit(
            &worker,
            worker.try_request().unwrap().decode(png.get_ref()),
            &context,
        );
        assert_eq!(resources.install_completions(&document, &context), 1);
        assert_eq!(resources.snapshot().texture_bytes, 8);
        resources.reconcile(&Document::new(), &[]).unwrap();
        assert_eq!(resources.snapshot().texture_bytes, 0);
        assert!(resources.entries.is_empty());
    }

    /// The log lines this thread logged since the last call.
    fn take_logs() -> Vec<(log::Level, String)> {
        thread_local! {
            static LOGS: std::cell::RefCell<Vec<(log::Level, String)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        struct Capture;
        impl log::Log for Capture {
            fn enabled(&self, _: &log::Metadata<'_>) -> bool {
                true
            }
            fn log(&self, record: &log::Record<'_>) {
                LOGS.with(|logs| {
                    logs.borrow_mut()
                        .push((record.level(), record.args().to_string()));
                });
            }
            fn flush(&self) {}
        }
        static CAPTURE: Capture = Capture;
        static INSTALL: std::sync::Once = std::sync::Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&CAPTURE).expect("the only logger in these tests");
            log::set_max_level(log::LevelFilter::Trace);
        });
        LOGS.with(|logs| logs.borrow_mut().drain(..).collect())
    }

    #[test]
    fn every_failed_image_is_logged_at_warn_level_with_its_source() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits {
            max_texture_bytes: 4,
            ..ResourceLimits::default()
        });
        let context = egui::Context::default();
        take_logs();

        // A fetch that failed, bytes that aren't an image, and an image
        // too big for what's left of the texture budget.
        resources.queue(key, [8, 4]).unwrap();
        submit(
            &worker,
            worker.try_request().unwrap().fail("image HTTP status 404"),
            &context,
        );
        resources.install_completions(&document, &context);
        for bytes in [b"not an image".as_slice(), SVG] {
            resources.retry(key);
            resources.queue(key, [8, 4]).unwrap();
            submit(
                &worker,
                worker.try_request().unwrap().decode(bytes),
                &context,
            );
            resources.install_completions(&document, &context);
        }

        let warnings = take_logs()
            .into_iter()
            .filter(|(level, _)| *level == log::Level::Warn)
            .map(|(_, line)| line)
            .collect::<Vec<_>>();
        assert_eq!(warnings.len(), 3, "{warnings:?}");
        assert_eq!(
            warnings[0],
            "hyperchad egui: image fixture.svg failed: image HTTP status 404"
        );
        assert!(
            warnings[1].starts_with("hyperchad egui: image fixture.svg failed: "),
            "{warnings:?}"
        );
        assert_eq!(
            warnings[2],
            "hyperchad egui: image fixture.svg failed: image texture budget exhausted"
        );
    }

    #[test]
    fn a_page_with_hundreds_of_images_loads_them() {
        let image = Container {
            element: Element::Image {
                source: Some("fixture.svg".into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: None,
            },
            ..Container::default()
        };
        let mut document = Document::new();
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        children: vec![image; 300],
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let (mut resources, _worker) = ImageResources::new(ResourceLimits::default());

        resources.reconcile(&document, &[]).unwrap();
        assert_eq!(resources.entries.len(), 300);
    }

    #[test]
    fn failed_decode_fetch_and_retry_are_not_successful_readiness() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits::default());
        let context = egui::Context::default();
        for bytes in [b"not an image".as_slice(), b"<svg invalid".as_slice()] {
            resources.retry(key);
            resources.queue(key, [8, 4]).unwrap();
            submit(
                &worker,
                worker.try_request().unwrap().decode(bytes),
                &context,
            );
            assert_eq!(resources.install_completions(&document, &context), 1);
            assert!(matches!(
                resources.entries[&key].load.status,
                ResourceStatus::Failed(_)
            ));
            assert_eq!(resources.pending_resources(), 0);
            assert!(!resources.snapshot().all_ready());
        }
        resources.retry(key);
        resources.queue(key, [8, 4]).unwrap();
        submit(
            &worker,
            worker.try_request().unwrap().fail("HTTP 404"),
            &context,
        );
        resources.install_completions(&document, &context);
        assert_eq!(
            resources.entries[&key].load.status,
            ResourceStatus::Failed("HTTP 404".into())
        );
    }

    #[test]
    fn stale_generation_and_cancelled_same_generation_cannot_install() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits::default());
        let context = egui::Context::default();
        resources.queue(key, [8, 4]).unwrap();
        let old = worker.try_request().unwrap();
        resources.retry(key);
        assert!(old.is_cancelled());
        resources.queue(key, [8, 4]).unwrap();
        let current = worker.try_request().unwrap();
        submit(&worker, old.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 0);
        assert_eq!(resources.pending_resources(), 1);
        submit(&worker, current.decode(SVG), &context);
        // Even an otherwise current load is rejected against another document epoch.
        assert_eq!(resources.install_completions(&Document::new(), &context), 0);
        resources.reconcile(&Document::new(), &[]).unwrap();
        assert_eq!(resources.pending_resources(), 0);
        assert_eq!(resources.snapshot().texture_bytes, 0);
    }

    #[test]
    fn cancelled_jobs_retain_bounded_admission_until_worker_releases_them() {
        let limits = ResourceLimits {
            max_inflight: 1,
            ..ResourceLimits::default()
        };
        let (document, key, mut resources, worker) = fixture(limits);
        resources.queue(key, [8, 4]).unwrap();
        let old = worker.try_request().unwrap();
        resources.retry(key);
        resources.queue(key, [8, 4]).unwrap();
        assert!(worker.try_request().is_none());
        assert!(old.is_cancelled());
        drop(old);
        resources.queue(key, [8, 4]).unwrap();
        let current = worker.try_request().unwrap();
        let context = egui::Context::default();
        submit(&worker, current.decode(SVG), &context);
        resources.install_completions(&document, &context);
        assert!(resources.snapshot().all_ready());
    }

    #[test]
    fn memory_budgets_and_disconnected_worker_fail_explicitly() {
        let limits = ResourceLimits {
            max_texture_bytes: 1,
            ..ResourceLimits::default()
        };
        let (document, key, mut resources, worker) = fixture(limits);
        let context = egui::Context::default();
        resources.queue(key, [8, 4]).unwrap();
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        assert!(matches!(
            resources.entries[&key].load.status,
            ResourceStatus::Failed(_)
        ));
        assert_eq!(resources.snapshot().texture_bytes, 0);
        drop(worker);
        resources.retry(key);
        resources.queue(key, [8, 4]).unwrap();
        assert_eq!(
            resources.entries[&key].load.status,
            ResourceStatus::Failed("image worker disconnected".into())
        );
        assert!(
            decode(
                SVG,
                [8, 4],
                ResourceLimits {
                    max_encoded_bytes: 1,
                    ..limits
                }
            )
            .is_err()
        );
        assert!(
            decode(
                SVG,
                [8, 4],
                ResourceLimits {
                    max_decoded_bytes: 0,
                    ..limits
                }
            )
            .is_err()
        );
    }

    #[test]
    fn replaced_document_and_entry_budget_never_claim_readiness() {
        let (mut document, key, mut resources, worker) = fixture(ResourceLimits::default());
        resources.queue(key, [8, 4]).unwrap();
        let request = worker.try_request().unwrap();
        let stale_stamp = request.stamp().unwrap();
        document
            .apply_view(
                View {
                    primary: Some(Container::default()),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        assert!(!document.is_current(stale_stamp));
        resources.reconcile(&document, &[]).unwrap();
        assert!(request.is_cancelled());
        let context = egui::Context::default();
        submit(&worker, request.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 0);
        assert!(resources.entries.is_empty());
        let (mut resources, _worker) = ImageResources::new(ResourceLimits {
            max_entries: 0,
            ..ResourceLimits::default()
        });
        assert!(resources.reconcile(&super::tests::document(), &[]).is_err());
        assert!(!resources.snapshot().all_ready());
        assert!(resources.snapshot().diagnostic.is_some());
    }

    #[test]
    fn lazy_paint_only_enqueues_when_visible_and_never_installs_texture() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits::default());
        let mut authored = document.get(key).unwrap().clone();
        if let Element::Image { loading, .. } = &mut authored.element {
            *loading = Some(ImageLoading::Lazy);
        }
        let stamp = document.stamp(key).unwrap();
        let rect = Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(80.0, 40.0));
        let mut geometry = NodeGeometry {
            key,
            container_id: authored.id,
            parent: None,
            containing_block: None,
            margin_box: rect,
            padding_box: rect,
            content_box: rect,
            border_box: rect,
            scrollbar_gutter: eframe::egui::Vec2::ZERO,
            paint_clip: rect,
            descendant_clip: rect,
            transform: crate::geometry::GeometryTransform {
                origin: rect.min,
                scale: 1.0,
            },
            scroll_extent: rect,
            scroll_max: Vec2::ZERO,
            scroll_offset: Vec2::ZERO,
            visible: false,
            fixed: false,
        };
        let context = egui::Context::default();
        let _ = {
            let mut output = context.run_pass(egui::RawInput::default(), |context| {
                context.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        assert!(
                            resources
                                .paint_node(ui, stamp, &authored, &authored, &geometry)
                                .is_ok()
                        );
                    })
                });
            });
            output.textures_delta.clear();
            output
        };
        assert!(worker.try_request().is_none());
        assert_eq!(resources.snapshot().entries[0].2, ResourceStatus::Deferred);
        geometry.visible = true;
        let _ = {
            let mut output = context.run_pass(egui::RawInput::default(), |context| {
                context.root_ui(|ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        assert!(
                            resources
                                .paint_node(ui, stamp, &authored, &authored, &geometry)
                                .is_ok()
                        );
                    })
                });
            });
            output.textures_delta.clear();
            output
        };
        assert!(worker.try_request().is_some());
        assert_eq!(resources.snapshot().texture_bytes, 0);
        assert_eq!(resources.snapshot().entries[0].2, ResourceStatus::Queued);
    }

    fn scene_fixture(
        sources: &[(Option<&str>, Option<&str>)],
        limits: ResourceLimits,
    ) -> (Document, Vec<ElementStamp>, ImageResources, ResourceWorker) {
        let children = sources
            .iter()
            .map(|(source, source_set)| Container {
                element: Element::Image {
                    source: source.map(str::to_owned),
                    source_set: source_set.map(str::to_owned),
                    alt: None,
                    fit: None,
                    sizes: None,
                    loading: Some(ImageLoading::Lazy),
                    placeholder: None,
                },
                ..Container::default()
            })
            .collect();
        let mut document = Document::new();
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        children,
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let stamps = document
            .keys()
            .into_iter()
            .filter_map(|key| {
                document
                    .get(key)
                    .filter(|node| matches!(node.element, Element::Image { .. }))?;
                document.stamp(key)
            })
            .collect();
        let (mut resources, worker) = ImageResources::new(limits);
        resources.reconcile(&document, &[]).unwrap();
        (document, stamps, resources, worker)
    }

    fn select_and_queue(resources: &mut ImageResources, stamp: ElementStamp, source: &str) {
        resources.entries.get_mut(&stamp.key).unwrap().source = Some(source.into());
        resources.queue(stamp.key, [8, 4]).unwrap();
    }

    #[test]
    fn scene_membership_tracks_hidden_reveal_scroll_without_weakening_snapshot() {
        let (document, stamps, mut resources, worker) = scene_fixture(
            &[(Some("first.svg"), None), (Some("hidden.svg"), None)],
            ResourceLimits::default(),
        );
        let context = egui::Context::default();
        // Host omits both hidden/offscreen images; global accounting retains them.
        assert!(resources.scene_readiness(&document, &[]).is_ready());
        assert!(!resources.snapshot().all_ready());
        assert_eq!(resources.snapshot().entries.len(), 2);
        assert_eq!(
            resources
                .scene_readiness(&document, &stamps[..1])
                .unobserved,
            stamps[..1]
        );
        select_and_queue(&mut resources, stamps[0], "first.svg");
        let pending = resources.scene_readiness(&document, &stamps[..1]);
        assert!(!pending.is_ready());
        assert_eq!(pending.pending, [(stamps[0], "first.svg".into())]);
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        let first = resources.scene_readiness(&document, &stamps[..1]);
        assert!(first.is_ready());
        assert_eq!(first.ready, [(stamps[0], "first.svg".into())]);
        assert!(!resources.snapshot().all_ready());
        // Revealing/scrolling the second image into view blocks until its load finishes.
        assert!(!resources.scene_readiness(&document, &stamps).is_ready());
        assert_eq!(
            resources
                .scene_readiness(&document, &stamps[1..])
                .unobserved,
            stamps[1..]
        );
        select_and_queue(&mut resources, stamps[1], "hidden.svg");
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        assert!(
            resources
                .scene_readiness(&document, &stamps[1..])
                .is_ready()
        );
        assert!(resources.snapshot().all_ready());
        // Duplicate host membership must not duplicate evidence.
        assert_eq!(
            resources
                .scene_readiness(&document, &[stamps[0]; 2])
                .ready
                .len(),
            1
        );
    }

    #[test]
    fn scene_required_broken_and_missing_sources_are_explicit_failures() {
        let (document, stamps, mut resources, worker) = scene_fixture(
            &[
                (Some("broken.svg"), None),
                (None, None),
                (Some("  "), Some("  ")),
            ],
            ResourceLimits::default(),
        );
        let before = resources.scene_readiness(&document, &stamps);
        assert_eq!(before.unobserved, stamps[..1]);
        assert_eq!(before.failed.len(), 2);
        assert!(!before.is_ready());
        select_and_queue(&mut resources, stamps[0], "broken.svg");
        let context = egui::Context::default();
        submit(
            &worker,
            worker.try_request().unwrap().fail("HTTP 404"),
            &context,
        );
        resources.install_completions(&document, &context);
        let broken = resources.scene_readiness(&document, &stamps);
        assert_eq!(broken.failed.len(), 3);
        assert_eq!(
            broken.failed[0],
            (stamps[0], Some("broken.svg".into()), "HTTP 404".into())
        );
        assert!(!broken.is_ready());
        // Exclusion is supplied by actual host visibility, never inferred from failure.
        assert!(resources.scene_readiness(&document, &[]).is_ready());
        assert_eq!(
            resources.snapshot().entries[0].2,
            ResourceStatus::Failed("HTTP 404".into())
        );
    }

    #[test]
    fn scene_srcset_only_needs_selected_source_and_installed_texture() {
        let (document, stamps, mut resources, worker) = scene_fixture(
            &[(None, Some("small.svg 1x, retina.svg 2x"))],
            ResourceLimits::default(),
        );
        let stamp = stamps[0];
        assert_eq!(
            resources.scene_readiness(&document, &stamps).unobserved,
            stamps
        );
        let selected = select_source(None, Some("small.svg 1x, retina.svg 2x"), 8.0, 2.0).unwrap();
        select_and_queue(&mut resources, stamp, &selected);
        let context = egui::Context::default();
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        assert_eq!(
            resources.scene_readiness(&document, &stamps).ready,
            [(stamp, "retina.svg".into())]
        );
        assert!(resources.scene_readiness(&document, &stamps).is_ready());
        resources.entries.get_mut(&stamp.key).unwrap().load.texture = None;
        let inconsistent = resources.scene_readiness(&document, &stamps);
        assert!(!inconsistent.is_ready());
        assert_eq!(inconsistent.failed[0].2, "ready image texture missing");
    }

    #[test]
    fn scene_stale_missing_reconciliation_and_global_budgets_block() {
        let (mut document, stamps, mut resources, worker) =
            scene_fixture(&[(Some("old.svg"), None)], ResourceLimits::default());
        select_and_queue(&mut resources, stamps[0], "old.svg");
        let request = worker.try_request().unwrap();
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        element: Element::Image {
                            source: Some("new.svg".into()),
                            alt: None,
                            fit: None,
                            source_set: None,
                            sizes: None,
                            loading: None,
                            placeholder: None,
                        },
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let current = document.stamp(document.keys()[0]).unwrap();
        assert_eq!(resources.scene_readiness(&document, &stamps).stale, stamps);
        assert_eq!(
            resources.scene_readiness(&document, &[current]).unobserved,
            [current]
        );
        resources.reconcile(&document, &[]).unwrap();
        assert!(request.is_cancelled());
        let context = egui::Context::default();
        submit(&worker, request.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 0);
        assert!(!resources.scene_readiness(&document, &[current]).is_ready());
        let (mut limited, _worker) = ImageResources::new(ResourceLimits {
            max_entries: 0,
            ..ResourceLimits::default()
        });
        assert!(limited.reconcile(&document, &[]).is_err());
        assert!(limited.scene_readiness(&document, &[]).diagnostic.is_some());
        assert!(!limited.scene_readiness(&document, &[]).is_ready());
    }

    #[test]
    fn scene_texture_budget_failure_is_not_pending_or_ready() {
        let (document, stamps, mut resources, worker) = scene_fixture(
            &[(Some("large.svg"), None)],
            ResourceLimits {
                max_texture_bytes: 1,
                ..ResourceLimits::default()
            },
        );
        select_and_queue(&mut resources, stamps[0], "large.svg");
        let context = egui::Context::default();
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        let scene = resources.scene_readiness(&document, &stamps);
        assert!(!scene.is_ready());
        assert_eq!(scene.ready, [] as [(ElementStamp, String); 0]);
        assert_eq!(scene.pending, [] as [(ElementStamp, String); 0]);
        assert_eq!(scene.failed[0].2, "image texture budget exhausted");
    }

    #[test]
    fn raster_target_checks_invalid_inputs_rounding_and_hard_bounds() {
        assert_eq!(
            raster_target(egui::vec2(0.0, 0.25), 2.0, 4096).unwrap(),
            [1, 1]
        );
        assert_eq!(
            raster_target(egui::vec2(10.1, 20.5), 2.0, 4096).unwrap(),
            [21, 41]
        );
        assert_eq!(
            raster_target(Vec2::splat(f32::MAX), f32::MAX, 4096).unwrap(),
            [4096, 4096]
        );
        assert_eq!(
            raster_target(Vec2::splat(f32::MAX), f32::MAX, u32::MAX).unwrap(),
            [u32::MAX; 2]
        );
        assert_eq!(raster_target(Vec2::splat(10.0), 1.0, 1).unwrap(), [1; 2]);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            assert!(raster_target(egui::vec2(bad, 1.0), 1.0, 4096).is_err());
            assert!(raster_target(egui::vec2(1.0, bad), 1.0, 4096).is_err());
            assert!(raster_target(Vec2::splat(1.0), bad, 4096).is_err());
        }
        assert!(raster_target(Vec2::splat(1.0), 0.0, 4096).is_err());
        assert!(raster_target(Vec2::splat(1.0), 1.0, 0).is_err());
    }

    #[test]
    fn responsive_duplicates_use_exact_descriptor_values_not_epsilon() {
        assert!(select_source(None, Some("a 1x, b 1.0000000x"), 1.0, 1.0).is_err());
        assert_eq!(
            select_source(Some("base"), Some("a 1.000001x"), 1.0, 1.0).unwrap(),
            "base"
        );
        assert_eq!(
            select_source(None, Some("a 1x, b 1.000001x"), 1.0, 1.000_001).unwrap(),
            "b"
        );
        assert!(select_source(None, Some("a -0x"), 1.0, 1.0).is_err());
    }

    #[test]
    fn svg_side_budget_accepts_large_usize_without_truncation() {
        let limits = ResourceLimits {
            max_decoded_bytes: usize::MAX,
            max_dimension: 8,
            ..ResourceLimits::default()
        };
        assert_eq!(
            decode(SVG, [u32::MAX; 2], limits).unwrap().image.size,
            [8, 4]
        );
        assert!(
            decode(
                SVG,
                [8, 4],
                ResourceLimits {
                    max_dimension: 0,
                    ..limits
                }
            )
            .is_err()
        );
    }

    #[test]
    fn responsive_selection_and_fit() {
        assert_eq!(
            select_source(Some("base"), Some("small 100w, large 400w"), 150.0, 2.0).unwrap(),
            "large"
        );
        assert_eq!(
            select_source(Some("base"), Some("retina 2x"), 100.0, 1.0).unwrap(),
            "base"
        );
        assert_eq!(
            select_source(None, Some("a 1x, b 2x"), 100.0, 4.0).unwrap(),
            "b"
        );
        for invalid in [
            "a 0w",
            "a 1x,b 2w",
            "a NaNx",
            "a 1x,b 1x",
            "a 1.5w",
            "a 1x extra",
        ] {
            assert!(
                select_source(None, Some(invalid), 100.0, 1.0).is_err(),
                "{invalid}"
            );
        }
        let rect = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 100.0));
        let intrinsic = egui::vec2(200.0, 100.0);
        let (contained, _) = fitted(rect, intrinsic, ImageFit::Contain);
        assert_eq!(contained.size(), egui::vec2(100.0, 50.0));
        let (covered, uv) = fitted(rect, intrinsic, ImageFit::Cover);
        assert_eq!(covered, rect);
        assert_eq!(uv.size(), egui::vec2(0.5, 1.0));
        // `object-fit: unset` (Default) is the initial `fill`, like `fill`.
        for fit in [ImageFit::Default, ImageFit::Fill] {
            let (filled, uv) = fitted(rect, intrinsic, fit);
            assert_eq!(filled, rect);
            assert_eq!(
                uv,
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0))
            );
        }
        let (unscaled, _) = fitted(rect, intrinsic, ImageFit::None);
        assert_eq!(unscaled.size(), intrinsic);
    }

    #[test]
    fn decoded_natural_size_is_layout_input_and_invalidates_layout_once() {
        let (document, key, mut resources, worker) = fixture(ResourceLimits::default());
        let context = egui::Context::default();
        assert_eq!(resources.intrinsic_size(key), None);
        assert!(!resources.take_layout_invalidation());
        resources.queue(key, [16, 8]).unwrap();
        let request = worker.try_request().unwrap();
        submit(&worker, request.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 1);
        // The SVG's own width and height, whatever it was rasterized at.
        assert_eq!(resources.intrinsic_size(key), Some(egui::vec2(8.0, 4.0)));
        assert!(resources.take_layout_invalidation());
        assert!(!resources.take_layout_invalidation());
        assert!(resources.entries[&key].load.vector);
    }

    /// A document of eager images of `cover-N.svg`, each naming the given
    /// placeholder, reconciled.
    fn placeholder_fixture(
        placeholders: &[Option<&str>],
        limits: ResourceLimits,
    ) -> (Document, Vec<ElementStamp>, ImageResources, ResourceWorker) {
        let children = placeholders
            .iter()
            .enumerate()
            .map(|(index, placeholder)| image(&format!("cover-{index}.svg"), *placeholder))
            .collect();
        let mut document = Document::new();
        document
            .apply_view(
                View {
                    primary: Some(Container {
                        children,
                        ..Container::default()
                    }),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        let stamps = document
            .keys()
            .into_iter()
            .filter_map(|key| {
                document
                    .get(key)
                    .filter(|node| matches!(node.element, Element::Image { .. }))?;
                document.stamp(key)
            })
            .collect();
        let (mut resources, worker) = ImageResources::new(limits);
        resources.reconcile(&document, &[]).unwrap();
        (document, stamps, resources, worker)
    }

    fn image(source: &str, placeholder: Option<&str>) -> Container {
        Container {
            element: Element::Image {
                source: Some(source.into()),
                alt: None,
                fit: None,
                source_set: None,
                sizes: None,
                loading: None,
                placeholder: placeholder.map(str::to_owned),
            },
            ..Container::default()
        }
    }

    /// Navigates `document` to a page of just `image`, and reconciles.
    fn navigate(resources: &mut ImageResources, document: &mut Document, image: Container) {
        document
            .apply_view(
                View {
                    primary: Some(image),
                    ..View::default()
                },
                ViewOrigin::Navigation,
            )
            .unwrap();
        resources.reconcile(document, &[]).unwrap();
    }

    fn geometry(key: ElementKey, size: Vec2) -> NodeGeometry<ElementKey> {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, size);
        NodeGeometry {
            key,
            container_id: 0,
            parent: None,
            containing_block: None,
            margin_box: rect,
            padding_box: rect,
            content_box: rect,
            border_box: rect,
            scrollbar_gutter: Vec2::ZERO,
            paint_clip: rect,
            descendant_clip: rect,
            transform: crate::geometry::GeometryTransform {
                origin: rect.min,
                scale: 1.0,
            },
            scroll_extent: rect,
            scroll_max: Vec2::ZERO,
            scroll_offset: Vec2::ZERO,
            visible: true,
            fixed: false,
        }
    }

    /// Selects and queues each image's load in a `size` box, as painting does.
    fn paint_at(
        resources: &mut ImageResources,
        document: &Document,
        stamps: &[ElementStamp],
        size: Vec2,
    ) {
        for stamp in stamps {
            let element = &document.get(stamp.key).unwrap().element;
            resources
                .select_and_queue(*stamp, element, &geometry(stamp.key, size), true)
                .unwrap();
        }
    }

    fn paint(resources: &mut ImageResources, document: &Document, stamps: &[ElementStamp]) {
        paint_at(resources, document, stamps, egui::vec2(8.0, 4.0));
    }

    /// The source whose texture the image at `stamp` shows.
    fn shown_source<'a>(
        resources: &'a ImageResources,
        document: &'a Document,
        stamp: ElementStamp,
    ) -> Option<&'a str> {
        let entry = &resources.entries[&stamp.key];
        let placeholder = placeholder_of(document.get(stamp.key).unwrap());
        let (texture, _) = shown(
            entry,
            placeholder.and_then(|name| resources.placeholders.get(name)),
        )?;
        let own = entry.load.texture.as_ref();
        if own.is_some_and(|own| own.id() == texture.id()) {
            entry.source.as_deref()
        } else {
            placeholder
        }
    }

    #[test]
    fn images_share_one_placeholder_load_shown_until_their_own_textures_install() {
        let (document, stamps, mut resources, worker) = placeholder_fixture(
            &[Some("album.svg"), Some("album.svg")],
            ResourceLimits::default(),
        );
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        let mut requests: Vec<_> = std::iter::from_fn(|| worker.try_request()).collect();
        // The placeholder queues once, ahead of the images naming it.
        assert_eq!(
            requests
                .iter()
                .map(|request| (request.stamp(), request.source.as_str()))
                .collect::<Vec<_>>(),
            [
                (None, "album.svg"),
                (Some(stamps[0]), "cover-0.svg"),
                (Some(stamps[1]), "cover-1.svg"),
            ]
        );
        assert_eq!(resources.pending_resources(), 3);
        submit(&worker, requests.remove(0).decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 1);
        assert_eq!(
            resources.placeholders["album.svg"].status,
            ResourceStatus::Ready
        );
        // Its texture counts, but no image is ready on its placeholder alone.
        assert_eq!(resources.snapshot().texture_bytes, 8 * 4 * 4);
        assert!(!resources.snapshot().all_ready());
        assert!(!resources.scene_readiness(&document, &stamps).is_ready());
        assert_eq!(resources.pending_resources(), 2);
        // Its size never lays the images out.
        assert!(!resources.take_layout_invalidation());
        assert_eq!(resources.intrinsic_size(stamps[0].key), None);
        for stamp in &stamps {
            assert_eq!(
                shown_source(&resources, &document, *stamp),
                Some("album.svg")
            );
        }
        // Painting again doesn't load it again.
        paint(&mut resources, &document, &stamps);
        assert!(worker.try_request().is_none());

        submit(&worker, requests.remove(0).decode(SVG), &context);
        resources.install_completions(&document, &context);
        assert_eq!(
            shown_source(&resources, &document, stamps[0]),
            Some("cover-0.svg")
        );
        assert_eq!(
            shown_source(&resources, &document, stamps[1]),
            Some("album.svg")
        );
        submit(&worker, requests.remove(0).fail("HTTP 404"), &context);
        resources.install_completions(&document, &context);
        // A failed image shows its placeholder, yet is still a failure.
        assert_eq!(
            shown_source(&resources, &document, stamps[1]),
            Some("album.svg")
        );
        assert_eq!(
            resources.scene_readiness(&document, &stamps[1..]).failed,
            [(stamps[1], Some("cover-1.svg".into()), "HTTP 404".into())]
        );
        assert_eq!(resources.pending_resources(), 0);
    }

    #[test]
    fn placeholder_is_not_loaded_for_an_image_that_has_its_texture() {
        let (document, stamps, mut resources, worker) =
            placeholder_fixture(&[None, Some("album.svg")], ResourceLimits::default());
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps[..1]);
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        // Only images naming a placeholder have one.
        assert_eq!(resources.placeholders.len(), 1);
        assert_eq!(
            shown_source(&resources, &document, stamps[0]),
            Some("cover-0.svg")
        );
        select_and_queue(&mut resources, stamps[1], "cover-1.svg");
        submit(&worker, worker.try_request().unwrap().decode(SVG), &context);
        resources.install_completions(&document, &context);
        paint(&mut resources, &document, &stamps);
        assert!(worker.try_request().is_none());
        assert_eq!(
            resources.placeholders["album.svg"].status,
            ResourceStatus::Deferred
        );
    }

    #[test]
    fn placeholder_drops_with_the_last_image_naming_it() {
        let (mut document, stamps, mut resources, worker) =
            placeholder_fixture(&[Some("album.svg")], ResourceLimits::default());
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        let placeholder = worker.try_request().unwrap();
        let _image = worker.try_request().unwrap();
        // The same placeholder on the next page keeps its load.
        navigate(
            &mut resources,
            &mut document,
            image("next.svg", Some("album.svg")),
        );
        assert!(!placeholder.is_cancelled());
        submit(&worker, placeholder.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 1);
        assert_eq!(resources.snapshot().texture_bytes, 8 * 4 * 4);
        // A page without it drops it and frees its texture.
        navigate(&mut resources, &mut document, image("plain.svg", None));
        assert!(resources.placeholders.is_empty());
        assert_eq!(resources.snapshot().texture_bytes, 0);
    }

    #[test]
    fn dropped_placeholder_cancels_its_load_and_its_completion_is_ignored() {
        let (mut document, stamps, mut resources, worker) =
            placeholder_fixture(&[Some("album.svg")], ResourceLimits::default());
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        let placeholder = worker.try_request().unwrap();
        navigate(&mut resources, &mut document, image("plain.svg", None));
        assert!(placeholder.is_cancelled());
        // Back on a page naming it, the old load can't install.
        navigate(
            &mut resources,
            &mut document,
            image("cover.svg", Some("album.svg")),
        );
        submit(&worker, placeholder.decode(SVG), &context);
        assert_eq!(resources.install_completions(&document, &context), 0);
        assert_eq!(
            resources.placeholders["album.svg"].status,
            ResourceStatus::Deferred
        );
    }

    #[test]
    fn placeholders_share_the_permits_and_texture_budget() {
        let (document, stamps, mut resources, worker) = placeholder_fixture(
            &[Some("album.svg")],
            ResourceLimits {
                max_inflight: 1,
                max_texture_bytes: 8 * 4 * 4,
                ..ResourceLimits::default()
            },
        );
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        // One permit: the placeholder takes it and the image waits.
        let placeholder = worker.try_request().unwrap();
        assert!(worker.try_request().is_none());
        assert_eq!(
            resources.entries[&stamps[0].key].load.status,
            ResourceStatus::Deferred
        );
        submit(&worker, placeholder.decode(SVG), &context);
        resources.install_completions(&document, &context);
        paint(&mut resources, &document, &stamps);
        let image = worker.try_request().unwrap();
        submit(&worker, image.decode(SVG), &context);
        resources.install_completions(&document, &context);
        // The placeholder's texture used the whole budget.
        assert_eq!(
            resources.entries[&stamps[0].key].load.status,
            ResourceStatus::Failed("image texture budget exhausted".into())
        );
        assert_eq!(
            shown_source(&resources, &document, stamps[0]),
            Some("album.svg")
        );
        assert_eq!(resources.snapshot().texture_bytes, 8 * 4 * 4);
    }

    #[test]
    fn failed_placeholder_falls_back_to_the_loading_box() {
        let (document, stamps, mut resources, worker) =
            placeholder_fixture(&[Some("missing.svg")], ResourceLimits::default());
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        submit(
            &worker,
            worker.try_request().unwrap().fail("HTTP 404"),
            &context,
        );
        assert_eq!(resources.install_completions(&document, &context), 1);
        assert_eq!(
            resources.placeholders["missing.svg"].status,
            ResourceStatus::Failed("HTTP 404".into())
        );
        assert!(shown_source(&resources, &document, stamps[0]).is_none());
        // No retry loop: painting again doesn't load it again.
        let _image = worker.try_request().unwrap();
        paint(&mut resources, &document, &stamps);
        assert!(worker.try_request().is_none());
    }

    #[test]
    fn vector_placeholder_rasterizes_again_for_a_larger_box() {
        let (document, stamps, mut resources, worker) =
            placeholder_fixture(&[Some("album.svg")], ResourceLimits::default());
        let context = egui::Context::default();
        paint(&mut resources, &document, &stamps);
        let placeholder = worker.try_request().unwrap();
        let _image = worker.try_request().unwrap();
        submit(&worker, placeholder.decode(SVG), &context);
        resources.install_completions(&document, &context);
        // A smaller box reuses its texture.
        paint_at(&mut resources, &document, &stamps, egui::vec2(4.0, 2.0));
        assert!(worker.try_request().is_none());
        // A larger one rasterizes it again, showing the old texture meanwhile.
        paint_at(&mut resources, &document, &stamps, egui::vec2(16.0, 8.0));
        let larger = worker.try_request().unwrap();
        assert_eq!(larger.source, "album.svg");
        assert_eq!(larger.target, [16, 8]);
        assert_eq!(
            shown_source(&resources, &document, stamps[0]),
            Some("album.svg")
        );
        submit(&worker, larger.decode(SVG), &context);
        resources.install_completions(&document, &context);
        // The new texture replaces the old one within the budget.
        assert_eq!(resources.snapshot().texture_bytes, 16 * 8 * 4);
    }
}
