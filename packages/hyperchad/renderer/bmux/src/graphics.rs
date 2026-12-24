//! Bounded, synchronous graphics resources and canvas rasterization.
//!
//! This module performs no network requests or terminal output. A runtime authorizes
//! sources, obtains bounded encoded bytes, and registers them here. Scene payloads
//! own their bytes: callers must also bound the number of outstanding frames.

// Integer casts below follow explicit dimension/byte checks or clamped bounds.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
    path::PathBuf,
    sync::Arc,
};

use bmux_tui::{
    geometry::Rect,
    image::{
        ImageBounds, ImageFit, ImageKey, ImageLifecycle, ImagePayload, ImagePixelFormat,
        ImagePlacement,
    },
};
use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};

use image::ImageEncoder as _;

mod svg;

/// Resource and work budgets. Zero budgets deliberately disable the operation.
#[derive(Debug, Clone, Copy)]
pub struct GraphicsLimits {
    /// Maximum width or height in pixels.
    pub max_dimension: u32,
    /// Maximum bytes per decoded resource, including optional native PNG cache.
    pub max_resource_bytes: usize,
    /// Maximum total resident decoded and native PNG bytes.
    pub max_total_bytes: usize,
    /// Maximum resident entries, including canvas state.
    pub max_entries: usize,
    /// Maximum encoded input length.
    pub max_encoded_bytes: usize,
    /// Maximum identity length in UTF-8 bytes.
    pub max_key_bytes: usize,
    /// Maximum actions in one atomic canvas update.
    pub max_actions: usize,
    /// Maximum pixel visits across one update (including clears).
    pub max_pixel_visits: u64,
}

impl Default for GraphicsLimits {
    fn default() -> Self {
        Self {
            max_dimension: 4096,
            max_resource_bytes: 16 * 1024 * 1024,
            max_total_bytes: 64 * 1024 * 1024,
            max_entries: 128,
            max_encoded_bytes: 8 * 1024 * 1024,
            max_key_bytes: 1024,
            max_actions: 4096,
            max_pixel_visits: 64 * 1024 * 1024,
        }
    }
}

/// Invalid input, policy rejection, or an exhausted explicit budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicsError {
    /// Zero/oversized dimensions, malformed RGBA length, or arithmetic overflow.
    InvalidSize,
    /// Empty or oversized identity.
    InvalidKey,
    /// An input, storage, allocation, or work budget was exceeded.
    Limit,
    /// Resource does not exist (possibly evicted).
    Missing,
    /// Resource is not a canvas.
    NotCanvas,
    /// Coordinates or stroke width are nonfinite, or stroke width is negative.
    InvalidAction,
    /// Source is not authorized.
    Unauthorized,
    /// Image decoding failed or the codec is unavailable.
    Decode(String),
}
impl std::fmt::Display for GraphicsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for GraphicsError {}

/// Explicit source capability. Registration of application-owned RGBA needs none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicsSource {
    /// Bytes already held by the application; not a data URL.
    Memory,
    /// Local file; authorization resolves symlinks before checking roots.
    File(PathBuf),
    /// An absolute HTTPS URL. Redirect targets must be authorized separately.
    Https(String),
}

/// Deny-by-default policy; never follows redirects or reads image files itself.
#[derive(Debug, Clone, Default)]
pub struct SourcePolicy {
    /// Allow encoded bytes supplied by the application.
    pub allow_memory: bool,
    /// Canonical existing directory roots. All components must be under a root.
    pub file_roots: BTreeSet<PathBuf>,
    /// Exact serialized HTTPS origins, e.g. `https://images.example`.
    pub https_origins: BTreeSet<String>,
}
impl SourcePolicy {
    /// Authorize a source, returning its normalized identity.
    ///
    /// # Errors
    /// Returns `Unauthorized` for invalid URLs, credentials, unlisted origins,
    /// nonexistent files/roots, nonabsolute paths, or paths outside allowed roots.
    /// A runtime must avoid file TOCTOU races and reauthorize every redirect.
    pub fn authorize(&self, source: &GraphicsSource) -> Result<String, GraphicsError> {
        match source {
            GraphicsSource::Memory if self.allow_memory => Ok("memory".to_owned()),
            GraphicsSource::File(path) if path.is_absolute() => {
                let path = path
                    .canonicalize()
                    .map_err(|_| GraphicsError::Unauthorized)?;
                if !path.is_file() {
                    return Err(GraphicsError::Unauthorized);
                }
                for root in &self.file_roots {
                    if let Ok(root) = root.canonicalize()
                        && root.is_dir()
                        && path.starts_with(root)
                    {
                        return path
                            .to_str()
                            .map(str::to_owned)
                            .ok_or(GraphicsError::Unauthorized);
                    }
                }
                Err(GraphicsError::Unauthorized)
            }
            GraphicsSource::Https(raw) => {
                if raw.len() > 8192 {
                    return Err(GraphicsError::Unauthorized);
                }
                let mut url = url::Url::parse(raw).map_err(|_| GraphicsError::Unauthorized)?;
                if url.scheme() != "https"
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || !self
                        .https_origins
                        .contains(&url.origin().ascii_serialization())
                {
                    return Err(GraphicsError::Unauthorized);
                }
                url.set_fragment(None);
                Ok(url.to_string())
            }
            _ => Err(GraphicsError::Unauthorized),
        }
    }
}

#[derive(Debug, Clone)]
struct CanvasState {
    color: [u8; 4],
    stroke: f32,
    /// Canvas pixels per unit of the coordinates actions are drawn in.
    scale: (f32, f32),
}
impl Default for CanvasState {
    fn default() -> Self {
        Self {
            color: [0, 0, 0, 255],
            stroke: 1.0,
            scale: (1.0, 1.0),
        }
    }
}

/// `action` with its coordinates and stroke multiplied by `scale`.
fn scaled(action: &CanvasAction, (x, y): (f32, f32)) -> CanvasAction {
    let pos = |Pos(px, py): &Pos| Pos(px * x, py * y);
    match action {
        CanvasAction::StrokeSize(size) => CanvasAction::StrokeSize(size * f32::midpoint(x, y)),
        CanvasAction::Line(a, b) => CanvasAction::Line(pos(a), pos(b)),
        CanvasAction::FillRect(a, b) => CanvasAction::FillRect(pos(a), pos(b)),
        CanvasAction::ClearRect(a, b) => CanvasAction::ClearRect(pos(a), pos(b)),
        CanvasAction::StrokeColor(_) | CanvasAction::Clear => action.clone(),
    }
}
#[derive(Debug, Clone)]
struct Resource {
    width: u32,
    height: u32,
    // Shared with outstanding scene placements: a frame clones the handle, not
    // the pixels. Canvas rasterization copies only while a placement holds it.
    rgba: Arc<[u8]>,
    png: Option<Arc<[u8]>>,
    canvas: Option<CanvasState>,
    touched: u64,
}

/// Image fitting. Cover crops a centered source rectangle before placement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GraphicsFit {
    /// Preserve aspect ratio, centered by the presenter using cell pixel metrics.
    #[default]
    Contain,
    /// Fill without preserving aspect ratio.
    Stretch,
    /// Preserve aspect ratio and crop centrally using explicit cell pixel metrics.
    Cover,
}

/// Placement result, including a deliberate non-graphics rendering path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicsPlacement {
    /// Submit to the bmux image scene; runtime selects Kitty/Sixel/iTerm2.
    Image(ImagePlacement),
    /// Missing resource or unavailable graphics. Paint text only inside this rect.
    Fallback {
        /// Visible destination.
        rect: Rect,
        /// Application-provided alt text.
        text: String,
    },
    /// Fully clipped or empty allocation; paint nothing.
    Hidden,
}

pub(crate) struct PreparedImage {
    width: u32,
    height: u32,
    rgba: Box<[u8]>,
    png: Option<Vec<u8>>,
    encoded_bytes: usize,
    action_limit: usize,
    pixel_visit_limit: u64,
}

struct ImagePreparation {
    limits: GraphicsLimits,
}

impl ImagePreparation {
    fn size(&self, width: u32, height: u32) -> Result<usize, GraphicsError> {
        GraphicsStore::validate_size(self.limits, width, height)
    }
}

/// Bounded LRU cache keyed by caller-owned stable resource identity.
///
/// Canvases participate in eviction. Keep live resources refreshed or handle
/// `Missing` by recreating/reloading; scene placement keys are independently stable.
///
/// # Examples
///
/// ```
/// use hyperchad_renderer_bmux::graphics::{GraphicsLimits, GraphicsStore};
/// use hyperchad_renderer::canvas::{CanvasAction, CanvasUpdate, Pos};
///
/// let mut graphics = GraphicsStore::new(GraphicsLimits::default());
/// graphics.create_canvas("plot", 64, 32)?;
/// graphics.update_canvas(&CanvasUpdate {
///     target: "plot".into(),
///     canvas_actions: vec![CanvasAction::Line(Pos(0.5, 0.5), Pos(63.5, 31.5))],
/// })?;
/// # Ok::<(), hyperchad_renderer_bmux::graphics::GraphicsError>(())
/// ```
type RoundedBoxKey = (u32, u32, [u8; 4], Option<([u8; 4], u16)>, [u16; 4]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RoundedCornerTileKey {
    box_width: u32,
    box_height: u32,
    shape_width: u32,
    shape_height: u32,
    offset_x: u32,
    offset_y: u32,
    tile_width: u32,
    tile_height: u32,
    fill: [u8; 4],
    parent: Option<[u8; 4]>,
    border: Option<([u8; 4], u16)>,
    radii_px: [u16; 4],
}

const MAX_ROUNDED_BOX_CACHE: usize = 128;
/// Supersampling scale for synthetic Kitty rounded-corner/border tiles so
/// small radii (e.g. `border-radius=5`) stay crisp on `HiDPI` terminals.
const ROUNDED_TILE_SCALE: u16 = 2;

#[derive(Debug)]
pub struct GraphicsStore {
    limits: GraphicsLimits,
    resources: BTreeMap<String, Resource>,
    rounded_boxes: BTreeMap<RoundedBoxKey, Arc<[u8]>>,
    rounded_corner_tiles: BTreeMap<RoundedCornerTileKey, Arc<[u8]>>,
    bytes: usize,
    clock: u64,
}
impl GraphicsStore {
    /// Create an empty cache with explicit budgets.
    #[must_use]
    pub const fn new(limits: GraphicsLimits) -> Self {
        Self {
            limits,
            resources: BTreeMap::new(),
            rounded_boxes: BTreeMap::new(),
            rounded_corner_tiles: BTreeMap::new(),
            bytes: 0,
            clock: 0,
        }
    }
    /// Resident decoded and native-PNG bytes (excludes caller-owned scene payloads).
    #[must_use]
    pub const fn resident_bytes(&self) -> usize {
        self.bytes
    }
    /// Number of resident resources.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.resources.len()
    }
    /// Whether the cache is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.resources.is_empty()
    }
    /// Borrow RGBA bytes and dimensions without allocating or refreshing LRU.
    // Option already carries must_use; follow the repository API convention.
    #[allow(clippy::must_use_candidate)]
    pub fn rgba(&self, key: &str) -> Option<(u32, u32, &[u8])> {
        self.resources
            .get(key)
            .map(|r| (r.width, r.height, r.rgba.as_ref()))
    }
    /// Remove a resource. Existing caller-owned placements remain valid.
    pub fn remove(&mut self, key: &str) -> bool {
        self.resources.remove(key).is_some_and(|r| {
            self.bytes -= r.rgba.len() + r.png.as_ref().map_or(0, |png| png.len());
            true
        })
    }
    const fn key(&self, key: &str) -> Result<(), GraphicsError> {
        if key.is_empty() || key.len() > self.limits.max_key_bytes {
            Err(GraphicsError::InvalidKey)
        } else {
            Ok(())
        }
    }
    fn size(&self, width: u32, height: u32) -> Result<usize, GraphicsError> {
        Self::validate_size(self.limits, width, height)
    }

    fn validate_size(
        limits: GraphicsLimits,
        width: u32,
        height: u32,
    ) -> Result<usize, GraphicsError> {
        if width == 0
            || height == 0
            || width > limits.max_dimension
            || height > limits.max_dimension
        {
            return Err(GraphicsError::InvalidSize);
        }
        let size = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|n| n.checked_mul(4))
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(GraphicsError::InvalidSize)?;
        if size > limits.max_resource_bytes
            || size > limits.max_total_bytes
            || limits.max_entries == 0
        {
            return Err(GraphicsError::Limit);
        }
        Ok(size)
    }
    fn tick(&mut self) -> u64 {
        if self.clock == u64::MAX {
            // Preserve relative ordering even after counter rollover.
            let mut order: Vec<_> = self
                .resources
                .iter()
                .map(|(k, r)| (r.touched, k.clone()))
                .collect();
            order.sort();
            for (i, (_, key)) in order.into_iter().enumerate() {
                self.resources.get_mut(&key).expect("existing key").touched = i as u64;
            }
            self.clock = self.resources.len() as u64;
        }
        self.clock += 1;
        self.clock
    }
    fn insert(&mut self, key: &str, mut resource: Resource) {
        self.remove(key);
        let resource_bytes = resource.rgba.len() + resource.png.as_ref().map_or(0, |png| png.len());
        while self.resources.len() >= self.limits.max_entries
            || self.bytes > self.limits.max_total_bytes - resource_bytes
        {
            let oldest = self
                .resources
                .iter()
                .min_by_key(|(_, r)| r.touched)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                log::debug!(
                    "bmux graphics LRU eviction resident_entries={} resident_bytes={} incoming_bytes={resource_bytes}",
                    self.resources.len(),
                    self.bytes
                );
                self.remove(&oldest);
            } else {
                break;
            }
        }
        resource.touched = self.tick();
        self.bytes += resource_bytes;
        self.resources.insert(key.to_owned(), resource);
    }
    /// Register tightly packed straight-alpha RGBA8, replacing an existing key.
    ///
    /// # Errors
    /// Returns `InvalidKey`, `InvalidSize`, or `Limit`; failure leaves cache unchanged.
    pub fn register_rgba(
        &mut self,
        key: &str,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> Result<(), GraphicsError> {
        self.key(key)?;
        if self.size(width, height)? != rgba.len() {
            return Err(GraphicsError::InvalidSize);
        }
        self.insert(
            key,
            Resource {
                width,
                height,
                rgba: rgba.into(),
                png: None,
                canvas: None,
                touched: 0,
            },
        );
        Ok(())
    }
    /// Copy a resident resource, preserving decoded pixels, native PNG and canvas state.
    /// The copy shares the source's pixel and PNG allocations (canvas updates copy
    /// on write), so placements of both keys carry one payload identity that the
    /// presenter can prepare once. Budgets still charge each key conservatively.
    /// Uses normal LRU admission; the source may be evicted to admit the copy.
    /// Copying onto the same key is a no-op. Failure leaves both entries unchanged.
    ///
    /// # Errors
    /// * Returns `InvalidKey` for an invalid destination or `Missing` for an absent source.
    pub fn clone_resource(&mut self, from: &str, to: &str) -> Result<(), GraphicsError> {
        self.key(to)?;
        let resource = self.resources.get(from).ok_or(GraphicsError::Missing)?;
        if from == to {
            return Ok(());
        }
        let copy = resource.clone();
        self.insert(to, copy);
        Ok(())
    }

    /// Authorize and decode bounded encoded bytes. Only the first frame is used.
    ///
    /// # Errors
    /// Returns policy, identity, input/dimension/allocation budget, or codec errors.
    /// Failure never replaces an existing resource. Dimensions and resulting RGBA
    /// bytes are strictly bounded; the image crate's scratch-allocation limit is
    /// best-effort for some codecs, not an isolation boundary. Untrusted decoding
    /// requiring a hard process-memory bound belongs in a sandboxed worker.
    pub fn decode(
        &mut self,
        key: &str,
        source: &GraphicsSource,
        policy: &SourcePolicy,
        encoded: &[u8],
    ) -> Result<(), GraphicsError> {
        self.decode_for_display(key, source, policy, encoded, None)
    }

    /// Decode an image, limiting SVG rasterization to its intended display size.
    /// Raster formats preserve their original resolution. SVGs never upscale.
    ///
    /// # Errors
    /// * Returns authorization, codec, dimension and allocation budget errors.
    pub fn decode_for_display(
        &mut self,
        key: &str,
        source: &GraphicsSource,
        policy: &SourcePolicy,
        encoded: &[u8],
        display_size: Option<(u32, u32)>,
    ) -> Result<(), GraphicsError> {
        let prepared =
            Self::prepare_for_display(self.limits, key, source, policy, encoded, display_size)?;
        self.install_prepared(key, source, policy, prepared)
    }

    pub(crate) fn prepare_for_display(
        limits: GraphicsLimits,
        key: &str,
        source: &GraphicsSource,
        policy: &SourcePolicy,
        encoded: &[u8],
        display_size: Option<(u32, u32)>,
    ) -> Result<PreparedImage, GraphicsError> {
        if key.is_empty() || key.len() > limits.max_key_bytes {
            return Err(GraphicsError::InvalidKey);
        }
        policy.authorize(source)?;
        if encoded.len() > limits.max_encoded_bytes {
            return Err(GraphicsError::Limit);
        }
        let preparation = ImagePreparation { limits };
        // Raster magic remains authoritative; unknown XML-like input goes
        // through the strict static SVG parser, never a resource resolver.
        if image::guess_format(encoded).is_err() {
            return preparation.prepare_svg(encoded, display_size);
        }
        let reader = || {
            let mut reader = image::ImageReader::new(Cursor::new(encoded))
                .with_guessed_format()
                .map_err(|e| GraphicsError::Decode(e.to_string()))?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(preparation.limits.max_dimension);
            limits.max_image_height = Some(preparation.limits.max_dimension);
            limits.max_alloc = Some(preparation.limits.max_resource_bytes as u64);
            reader.limits(limits);
            Ok::<_, GraphicsError>(reader)
        };
        let classify = |error: image::ImageError| match error {
            image::ImageError::Limits(_) => GraphicsError::Limit,
            other => GraphicsError::Decode(other.to_string()),
        };
        let (width, height) = reader()?.into_dimensions().map_err(classify)?;
        preparation.size(width, height)?;
        let decoded = reader()?.decode().map_err(classify)?;
        let rgba = decoded.into_rgba8().into_raw();
        // bmux's Kitty Contain path can retain and fit PNG natively. RGBA
        // Contain otherwise invokes CPU Lanczos3 and allocates a full cell canvas.
        // Keep the encoded copy inside the same resource and total byte budgets.
        let png = native_png(&rgba, width, height, preparation.limits);
        Ok(PreparedImage {
            width,
            height,
            rgba: rgba.into(),
            png,
            encoded_bytes: encoded.len(),
            action_limit: preparation.limits.max_actions,
            pixel_visit_limit: preparation.limits.max_pixel_visits,
        })
    }

    pub(crate) fn install_prepared(
        &mut self,
        key: &str,
        source: &GraphicsSource,
        policy: &SourcePolicy,
        prepared: PreparedImage,
    ) -> Result<(), GraphicsError> {
        self.key(key)?;
        policy.authorize(source)?;
        if prepared.encoded_bytes > self.limits.max_encoded_bytes
            || prepared.action_limit > self.limits.max_actions
            || prepared.pixel_visit_limit > self.limits.max_pixel_visits
            || self.size(prepared.width, prepared.height)? != prepared.rgba.len()
        {
            return Err(GraphicsError::Limit);
        }
        let bytes = prepared
            .rgba
            .len()
            .checked_add(prepared.png.as_ref().map_or(0, Vec::len))
            .ok_or(GraphicsError::Limit)?;
        if bytes > self.limits.max_resource_bytes || bytes > self.limits.max_total_bytes {
            return Err(GraphicsError::Limit);
        }
        self.insert(
            key,
            Resource {
                width: prepared.width,
                height: prepared.height,
                rgba: prepared.rgba.into(),
                png: prepared.png.map(Into::into),
                canvas: None,
                touched: 0,
            },
        );
        Ok(())
    }
    /// Resize resolved canvas surfaces as one allocation transaction. Unchanged
    /// surfaces retain pixels/style; resized surfaces reset like a new canvas.
    /// Allocation failure leaves every existing resource untouched.
    pub(crate) fn sync_canvases(
        &mut self,
        sizes: &[(String, u32, u32)],
    ) -> Result<(), GraphicsError> {
        let mut replacements = Vec::new();
        let mut total = 0_usize;
        if sizes.len() > self.limits.max_entries {
            return Err(GraphicsError::Limit);
        }
        for (key, width, height) in sizes {
            self.key(key)?;
            let size = self.size(*width, *height)?;
            total = total.checked_add(size).ok_or(GraphicsError::Limit)?;
            if total > self.limits.max_total_bytes {
                return Err(GraphicsError::Limit);
            }
            if self.resources.get(key).is_some_and(|resource| {
                resource.canvas.is_some() && resource.width == *width && resource.height == *height
            }) {
                continue;
            }
            let mut rgba = Vec::new();
            rgba.try_reserve_exact(size)
                .map_err(|_| GraphicsError::Limit)?;
            rgba.resize(size, 0);
            replacements.push((
                key,
                Resource {
                    width: *width,
                    height: *height,
                    rgba: rgba.into(),
                    png: None,
                    canvas: Some(CanvasState::default()),
                    touched: 0,
                },
            ));
        }
        // No insertion means no eviction can occur, so unchanged canvases need
        // no reservation scan (all requested canvas budgets were validated above).
        if replacements.is_empty() {
            return Ok(());
        }
        // Reserve the final canvas set against unrelated cache entries before
        // publishing replacements, including unchanged surfaces with old LRU ages.
        let targets: BTreeSet<_> = sizes.iter().map(|(key, _, _)| key.as_str()).collect();
        let others: Vec<_> = self
            .resources
            .iter()
            .filter(|(key, _)| !targets.contains(key.as_str()))
            .map(|(key, resource)| {
                (
                    key.clone(),
                    resource.rgba.len() + resource.png.as_ref().map_or(0, |png| png.len()),
                )
            })
            .collect();
        let mut retained: usize = others.iter().map(|(_, bytes)| bytes).sum();
        let mut retained_count = others.len();
        for (key, bytes) in others {
            if total.saturating_add(retained) <= self.limits.max_total_bytes
                && sizes.len() + retained_count <= self.limits.max_entries
            {
                break;
            }
            self.remove(&key);
            retained -= bytes;
            retained_count -= 1;
        }
        // Remove old versions before insertion so cache eviction cannot evict a
        // retained canvas while counting both its old and new backing buffers.
        for (key, _) in &replacements {
            self.remove(key);
        }
        for (key, resource) in replacements {
            self.insert(key, resource);
        }
        Ok(())
    }

    /// Create/reset a transparent canvas with default black, one-pixel stroke.
    ///
    /// # Errors
    /// * Returns identity, size, allocation, or resource budget errors without mutation.
    pub fn create_canvas(
        &mut self,
        key: &str,
        width: u32,
        height: u32,
    ) -> Result<(), GraphicsError> {
        self.key(key)?;
        let size = self.size(width, height)?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(size)
            .map_err(|_| GraphicsError::Limit)?;
        rgba.resize(size, 0);
        self.insert(
            key,
            Resource {
                width,
                height,
                rgba: rgba.into(),
                png: None,
                canvas: Some(CanvasState::default()),
                touched: 0,
            },
        );
        Ok(())
    }
    /// Whether `key` is a canvas.
    pub(crate) fn is_canvas(&self, key: &str) -> bool {
        self.resources
            .get(key)
            .is_some_and(|resource| resource.canvas.is_some())
    }
    /// Draw `key`'s later actions at `scale` canvas pixels per unit of their
    /// coordinates, so a canvas can have more pixels than the units it's drawn
    /// in. Does nothing to a resource that isn't a canvas.
    pub fn set_canvas_scale(&mut self, key: &str, scale: (f32, f32)) {
        if let Some(canvas) = self
            .resources
            .get_mut(key)
            .and_then(|resource| resource.canvas.as_mut())
        {
            canvas.scale = scale;
        }
    }
    /// Apply every existing `HyperChad` canvas action atomically, preserving style.
    /// Rectangles normalize reversed corners, use half-open pixel-center coverage;
    /// lines use round caps. Drawing uses straight-alpha source-over compositing.
    ///
    /// # Errors
    /// Returns `Missing`, `NotCanvas`, `InvalidAction`, or `Limit`. Invalid actions
    /// and work exhaustion leave both pixels and drawing state unchanged.
    pub fn update_canvas(&mut self, update: &CanvasUpdate) -> Result<(), GraphicsError> {
        if update.canvas_actions.len() > self.limits.max_actions {
            return Err(GraphicsError::Limit);
        }
        let original = self
            .resources
            .get(&update.target)
            .ok_or(GraphicsError::Missing)?;
        if original.canvas.is_none() {
            return Err(GraphicsError::NotCanvas);
        }
        // Preflight bounds/work before allocating or modifying the canvas.
        let mut state = original.canvas.clone().ok_or(GraphicsError::NotCanvas)?;
        let actions = if state.scale == (1.0, 1.0) {
            std::borrow::Cow::Borrowed(update.canvas_actions.as_slice())
        } else {
            std::borrow::Cow::Owned(
                update
                    .canvas_actions
                    .iter()
                    .map(|action| scaled(action, state.scale))
                    .collect(),
            )
        };
        let mut work = 0u64;
        for action in actions.iter() {
            let bounds = action_bounds(action, &mut state, original.width, original.height)?;
            let visits = u64::from(bounds.2 - bounds.0) * u64::from(bounds.3 - bounds.1);
            work = work.checked_add(visits).ok_or(GraphicsError::Limit)?;
            if work > self.limits.max_pixel_visits {
                return Err(GraphicsError::Limit);
            }
        }
        let touched = self.tick();
        let resource = self
            .resources
            .get_mut(&update.target)
            .ok_or(GraphicsError::Missing)?;
        for action in actions.iter() {
            raster(resource, action);
        }
        resource.touched = touched;
        Ok(())
    }
    /// Generate a scene placement from resolved geometry, never computing layout.
    /// `cell_pixels` is required for cover cropping (actual terminal cell aspect).
    /// Missing resources or disabled graphics return caller-supplied alt text.
    ///
    /// # Errors
    /// Returns `InvalidKey` for an invalid placement identity, `InvalidAction` for
    /// invalid cell metrics, or `Limit` on allocation or oversized alt text (bounded
    /// by `max_key_bytes`).
    /// Output payload bytes are bounded by `max_resource_bytes` per placement.
    #[allow(clippy::too_many_arguments)]
    pub fn placement(
        &mut self,
        resource: &str,
        placement_key: &str,
        rect: Rect,
        clip: Rect,
        fit: GraphicsFit,
        cell_pixels: (f64, f64),
        graphics: bool,
        alt: &str,
    ) -> Result<GraphicsPlacement, GraphicsError> {
        self.placement_with_radii(
            resource,
            placement_key,
            rect,
            clip,
            fit,
            cell_pixels,
            graphics,
            alt,
            [0; 4],
        )
    }

    /// Build a placement with optional per-corner logical pixel radii
    /// `[top_left, top_right, bottom_right, bottom_left]` for anti-aliased
    /// rounded-corner image clipping.
    ///
    /// # Errors
    /// Returns `InvalidKey` for an invalid placement identity, `InvalidAction` for
    /// invalid cell metrics, or `Limit` on allocation or oversized alt text.
    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn placement_with_radii(
        &mut self,
        resource: &str,
        placement_key: &str,
        rect: Rect,
        clip: Rect,
        fit: GraphicsFit,
        cell_pixels: (f64, f64),
        graphics: bool,
        alt: &str,
        radii_px: [u16; 4],
    ) -> Result<GraphicsPlacement, GraphicsError> {
        self.key(placement_key)?;
        let visible = intersect(rect, clip);
        if visible.width == 0 || visible.height == 0 {
            return Ok(GraphicsPlacement::Hidden);
        }
        if !graphics || !self.resources.contains_key(resource) {
            if alt.len() > self.limits.max_key_bytes {
                return Err(GraphicsError::Limit);
            }
            return Ok(GraphicsPlacement::Fallback {
                rect: visible,
                text: alt.to_owned(),
            });
        }
        if !cell_pixels.0.is_finite()
            || !cell_pixels.1.is_finite()
            || cell_pixels.0 <= 0.0
            || cell_pixels.1 <= 0.0
        {
            return Err(GraphicsError::InvalidAction);
        }
        let touched = self.tick();
        let source = self
            .resources
            .get_mut(resource)
            .ok_or(GraphicsError::Missing)?;
        source.touched = touched;
        let has_radii = radii_px.iter().any(|&r| r > 0);
        let payload = if !has_radii
            && let Some(png) = source.png.as_ref().filter(|_| fit == GraphicsFit::Contain)
        {
            ImagePayload::Png {
                bytes: Arc::clone(png),
                width: source.width,
                height: source.height,
            }
        } else if fit == GraphicsFit::Cover {
            let aspect =
                (f64::from(rect.width) / f64::from(rect.height)) * (cell_pixels.0 / cell_pixels.1);
            if !aspect.is_finite() || aspect <= 0.0 {
                return Err(GraphicsError::InvalidAction);
            }
            let mut width = source.width;
            let mut height = source.height;
            if f64::from(width) / f64::from(height) > aspect {
                width = (f64::from(height) * aspect)
                    .round()
                    .clamp(1.0, f64::from(width)) as u32;
            } else {
                height = (f64::from(width) / aspect)
                    .round()
                    .clamp(1.0, f64::from(height)) as u32;
            }
            let x = (source.width - width) / 2;
            let y = (source.height - height) / 2;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(width as usize * height as usize * 4)
                .map_err(|_| GraphicsError::Limit)?;
            for row in y..y + height {
                let start = (row as usize * source.width as usize + x as usize) * 4;
                bytes.extend_from_slice(&source.rgba[start..start + width as usize * 4]);
            }
            if has_radii {
                let scaled = scale_radii_to_image(radii_px, rect, cell_pixels, width, height);
                apply_corner_radii_mask(&mut bytes, width, height, scaled);
            }
            ImagePayload::Pixels {
                bytes: bytes.into(),
                width,
                height,
                format: ImagePixelFormat::Rgba8,
            }
        } else if has_radii {
            let mut bytes = source.rgba.to_vec();
            let scaled =
                scale_radii_to_image(radii_px, rect, cell_pixels, source.width, source.height);
            apply_corner_radii_mask(&mut bytes, source.width, source.height, scaled);
            ImagePayload::Pixels {
                bytes: bytes.into(),
                width: source.width,
                height: source.height,
                format: ImagePixelFormat::Rgba8,
            }
        } else {
            ImagePayload::Pixels {
                bytes: Arc::clone(&source.rgba),
                width: source.width,
                height: source.height,
                format: ImagePixelFormat::Rgba8,
            }
        };
        Ok(GraphicsPlacement::Image(ImagePlacement {
            key: ImageKey::new(placement_key),
            payload,
            destination: visible,
            allocation: Some(ImageBounds::from(rect)),
            clip: visible,
            fit: if fit == GraphicsFit::Contain {
                ImageFit::Contain
            } else {
                ImageFit::Stretch
            },
            lifecycle: ImageLifecycle::Frame,
            z: 0,
        }))
    }

    /// Build a Kitty `z < 0` anti-aliased rounded-rectangle background placement
    /// for a styled container with `border_*_radius`.
    ///
    /// # Errors
    /// Returns `InvalidKey` for an invalid placement identity or `Limit` if the
    /// requested box exceeds pixel budgets.
    #[allow(
        clippy::too_many_arguments,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn rounded_box_placement(
        &mut self,
        placement_key: &str,
        rect: Rect,
        clip: Rect,
        cell_pixels: (f64, f64),
        fill: [u8; 4],
        border: Option<([u8; 4], u16)>,
        radii_px: [u16; 4],
        z: i16,
    ) -> Result<Option<ImagePlacement>, GraphicsError> {
        self.key(placement_key)?;
        let visible = intersect(rect, clip);
        if visible.width == 0 || visible.height == 0 {
            return Ok(None);
        }
        let width_px = (f64::from(rect.width) * cell_pixels.0).round().max(1.0) as u32;
        let height_px = (f64::from(rect.height) * cell_pixels.1).round().max(1.0) as u32;
        // Keep synthetic background surfaces bounded so full-viewport boxes do
        // not allocate giant RGBA buffers.
        if width_px > 1024 || height_px > 1024 {
            return Ok(None);
        }
        let cache_key: RoundedBoxKey = (width_px, height_px, fill, border, radii_px);
        let bytes = if let Some(cached) = self.rounded_boxes.get(&cache_key) {
            Arc::clone(cached)
        } else {
            let radii_f = radii_px.map(f32::from);
            let border_f = border.map(|(color, w)| (color, f32::from(w)));
            let rasterized: Arc<[u8]> =
                rasterize_rounded_box(width_px, height_px, fill, border_f, radii_f).into();
            if self.rounded_boxes.len() >= MAX_ROUNDED_BOX_CACHE
                && let Some(first_key) = self.rounded_boxes.keys().next().copied()
            {
                self.rounded_boxes.remove(&first_key);
            }
            self.rounded_boxes
                .insert(cache_key, Arc::clone(&rasterized));
            rasterized
        };
        Ok(Some(ImagePlacement {
            key: ImageKey::new(placement_key),
            payload: ImagePayload::Pixels {
                bytes,
                width: width_px,
                height: height_px,
                format: ImagePixelFormat::Rgba8,
            },
            destination: visible,
            allocation: Some(ImageBounds::from(rect)),
            clip: visible,
            fit: ImageFit::Stretch,
            lifecycle: ImageLifecycle::Frame,
            z,
        }))
    }

    /// Build a Kitty placement for a single anti-aliased rounded corner/edge tile
    /// covering non-text perimeter cells.
    ///
    /// When `parent` is `None`, pixels outside the rounded shape are emitted with
    /// true RGBA transparency (`alpha = 0`) so underlying terminal cells/images show
    /// through directly; when `Some(color)`, pixels are pre-composited over `color`.
    ///
    /// When `inscribed_aspect` is `Some((target_aspect, max_h_inset_cells, max_v_inset_cells))`,
    /// the rounded shape is inscribed at `target_aspect` (`width / height`) centered
    /// inside `box_rect` up to the covered perimeter thickness along that axis.
    ///
    /// # Errors
    /// Returns `InvalidKey` for an invalid placement identity.
    #[allow(
        clippy::too_many_arguments,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    pub fn rounded_corner_tile_placement(
        &mut self,
        placement_key: &str,
        box_rect: Rect,
        tile_rect: Rect,
        clip: Rect,
        cell_pixels: (f64, f64),
        fill: [u8; 4],
        parent: Option<[u8; 4]>,
        border: Option<([u8; 4], u16)>,
        radii_px: [u16; 4],
        inscribed_aspect: Option<(f64, u16, u16)>,
    ) -> Result<Option<ImagePlacement>, GraphicsError> {
        self.key(placement_key)?;
        let visible = intersect(tile_rect, clip);
        if visible.width == 0 || visible.height == 0 {
            return Ok(None);
        }
        let scale = f64::from(ROUNDED_TILE_SCALE);
        let box_width = (f64::from(box_rect.width) * cell_pixels.0 * scale)
            .round()
            .max(1.0) as u32;
        let box_height = (f64::from(box_rect.height) * cell_pixels.1 * scale)
            .round()
            .max(1.0) as u32;
        let (shape_width, shape_height) = inscribed_shape_size(
            box_rect,
            box_width,
            box_height,
            cell_pixels,
            scale,
            inscribed_aspect,
        );
        let offset_x = (f64::from(tile_rect.x.saturating_sub(box_rect.x)) * cell_pixels.0 * scale)
            .round()
            .max(0.0) as u32;
        let offset_y = (f64::from(tile_rect.y.saturating_sub(box_rect.y)) * cell_pixels.1 * scale)
            .round()
            .max(0.0) as u32;
        let tile_width = (f64::from(tile_rect.width) * cell_pixels.0 * scale)
            .round()
            .max(1.0) as u32;
        let tile_height = (f64::from(tile_rect.height) * cell_pixels.1 * scale)
            .round()
            .max(1.0) as u32;
        if tile_width > 1024 || tile_height > 1024 {
            return Ok(None);
        }
        let cache_key = RoundedCornerTileKey {
            box_width,
            box_height,
            shape_width,
            shape_height,
            offset_x,
            offset_y,
            tile_width,
            tile_height,
            fill,
            parent,
            border,
            radii_px,
        };
        let bytes = if let Some(cached) = self.rounded_corner_tiles.get(&cache_key) {
            Arc::clone(cached)
        } else {
            let scale_f = f32::from(ROUNDED_TILE_SCALE);
            let radii_f = radii_px.map(|r| f32::from(r) * scale_f);
            let border_f = border.map(|(color, w)| (color, f32::from(w) * scale_f));
            let rasterized: Arc<[u8]> = rasterize_rounded_corner_tile_inscribed(
                box_width,
                box_height,
                shape_width,
                shape_height,
                offset_x,
                offset_y,
                tile_width,
                tile_height,
                fill,
                parent,
                border_f,
                radii_f,
            )
            .into();
            if self.rounded_corner_tiles.len() >= MAX_ROUNDED_BOX_CACHE
                && let Some(first_key) = self.rounded_corner_tiles.keys().next().copied()
            {
                self.rounded_corner_tiles.remove(&first_key);
            }
            self.rounded_corner_tiles
                .insert(cache_key, Arc::clone(&rasterized));
            rasterized
        };
        Ok(Some(ImagePlacement {
            key: ImageKey::new(placement_key),
            payload: ImagePayload::Pixels {
                bytes,
                width: tile_width,
                height: tile_height,
                format: ImagePixelFormat::Rgba8,
            },
            destination: visible,
            allocation: Some(ImageBounds::from(tile_rect)),
            clip: visible,
            fit: ImageFit::Stretch,
            lifecycle: ImageLifecycle::Frame,
            z: 0,
        }))
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn inscribed_shape_size(
    box_rect: Rect,
    box_width: u32,
    box_height: u32,
    cell_pixels: (f64, f64),
    scale: f64,
    inscribed_aspect: Option<(f64, u16, u16)>,
) -> (u32, u32) {
    let Some((target_aspect, max_cols, max_rows)) = inscribed_aspect else {
        return (box_width, box_height);
    };
    if !target_aspect.is_finite() || target_aspect <= 0.0 || box_width == 0 || box_height == 0 {
        return (box_width, box_height);
    }
    let bw = f64::from(box_width);
    let bh = f64::from(box_height);
    let current_aspect = bw / bh;
    if current_aspect > target_aspect {
        if max_cols == 0 {
            return (box_width, box_height);
        }
        let desired_w = bh * target_aspect;
        let max_inset_x = if max_cols.saturating_mul(2) >= box_rect.width {
            bw * 0.5
        } else {
            f64::from(max_cols) * cell_pixels.0 * scale
        };
        let inset_x = ((bw - desired_w) * 0.5).clamp(0.0, max_inset_x);
        let shape_w = 2.0_f64.mul_add(-inset_x, bw).round().max(1.0) as u32;
        (shape_w.min(box_width), box_height)
    } else if current_aspect < target_aspect {
        if max_rows == 0 {
            return (box_width, box_height);
        }
        let desired_h = bw / target_aspect;
        let max_inset_y = if max_rows.saturating_mul(2) >= box_rect.height {
            bh * 0.5
        } else {
            f64::from(max_rows) * cell_pixels.1 * scale
        };
        let inset_y = ((bh - desired_h) * 0.5).clamp(0.0, max_inset_y);
        let shape_h = 2.0_f64.mul_add(-inset_y, bh).round().max(1.0) as u32;
        (box_width, shape_h.min(box_height))
    } else {
        (box_width, box_height)
    }
}

#[allow(clippy::cast_possible_truncation)]
fn scale_radii_to_image(
    radii_px: [u16; 4],
    rect: Rect,
    cell_pixels: (f64, f64),
    img_width: u32,
    img_height: u32,
) -> [f32; 4] {
    let box_w = (f64::from(rect.width) * cell_pixels.0).max(1.0);
    let box_h = (f64::from(rect.height) * cell_pixels.1).max(1.0);
    let scale = (f64::from(img_width) / box_w).min(f64::from(img_height) / box_h) as f32;
    radii_px.map(|r| f32::from(r) * scale)
}

/// Signed distance to an axis-aligned rounded rectangle centered at the origin
/// with half-extents `(hx, hy)` and corner radii `[tl, tr, br, bl]`.
/// Negative inside, zero on the boundary, positive outside.
fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, radii: [f32; 4]) -> f32 {
    let r = if px < 0.0 {
        if py < 0.0 { radii[0] } else { radii[3] }
    } else if py < 0.0 {
        radii[1]
    } else {
        radii[2]
    };
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Apply an anti-aliased per-corner rounded-rectangle alpha mask in-place to
/// an RGBA8 image buffer (`radii_px = [top_left, top_right, bottom_right, bottom_left]`).
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn apply_corner_radii_mask(rgba: &mut [u8], width: u32, height: u32, radii_px: [f32; 4]) {
    if width == 0 || height == 0 {
        return;
    }
    let width_f = width as f32;
    let height_f = height as f32;
    let max_r = (width_f.min(height_f) * 0.5).max(0.0);
    let radii = radii_px.map(|radius| radius.clamp(0.0, max_r));
    if radii.iter().all(|&radius| radius <= 0.0) {
        return;
    }
    let half_w = width_f * 0.5;
    let half_h = height_f * 0.5;
    let width_usize = width as usize;

    // Only touch the 4 corner bounding boxes; interior pixels stay untouched.
    let corners = [
        (0u32, radii[0].ceil() as u32, 0u32, radii[0].ceil() as u32),
        (
            width.saturating_sub(radii[1].ceil() as u32),
            width,
            0u32,
            radii[1].ceil() as u32,
        ),
        (
            width.saturating_sub(radii[2].ceil() as u32),
            width,
            height.saturating_sub(radii[2].ceil() as u32),
            height,
        ),
        (
            0u32,
            radii[3].ceil() as u32,
            height.saturating_sub(radii[3].ceil() as u32),
            height,
        ),
    ];

    for (x0, x1, y0, y1) in corners {
        let x1 = x1.min(width);
        let y1 = y1.min(height);
        for y in y0..y1 {
            let py = (y as f32 + 0.5) - half_h;
            let row = y as usize * width_usize;
            for x in x0..x1 {
                let px = (x as f32 + 0.5) - half_w;
                let dist = sd_rounded_box(px, py, half_w, half_h, radii);
                let coverage = (0.5 - dist).clamp(0.0, 1.0);
                if coverage < 1.0 {
                    let idx = (row + x as usize) * 4 + 3;
                    if let Some(alpha) = rgba.get_mut(idx) {
                        *alpha = (f32::from(*alpha) * coverage).round() as u8;
                    }
                }
            }
        }
    }
}

/// Rasterize an anti-aliased RGBA8 rounded rectangle with optional border stroke.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn rasterize_rounded_box(
    width: u32,
    height: u32,
    fill: [u8; 4],
    border: Option<([u8; 4], f32)>,
    radii_px: [f32; 4],
) -> Vec<u8> {
    let mut out = vec![0u8; width as usize * height as usize * 4];
    if width == 0 || height == 0 {
        return out;
    }
    let width_f = width as f32;
    let height_f = height as f32;
    let max_r = (width_f.min(height_f) * 0.5).max(0.0);
    let radii = radii_px.map(|radius| radius.clamp(0.0, max_r));
    let half_w = width_f * 0.5;
    let half_h = height_f * 0.5;
    let border_w = border.map_or(0.0, |(_, bw)| bw.max(0.0));
    let border_color = border.map_or(fill, |(color, _)| color);

    for y in 0..height {
        let py = (y as f32 + 0.5) - half_h;
        let row = y as usize * width as usize;
        for x in 0..width {
            let px = (x as f32 + 0.5) - half_w;
            let dist = sd_rounded_box(px, py, half_w, half_h, radii);
            let outer_cov = (0.5 - dist).clamp(0.0, 1.0);
            if outer_cov <= 0.0 {
                continue;
            }
            let pixel = if border_w > 0.0 {
                let inner_cov = (0.5 - (dist + border_w)).clamp(0.0, 1.0);
                let mix = 1.0 - inner_cov;
                let blend = |inner: u8, outer: u8| {
                    f32::mul_add(f32::from(outer), mix, f32::from(inner) * inner_cov)
                };
                let red = blend(fill[0], border_color[0]).round() as u8;
                let green = blend(fill[1], border_color[1]).round() as u8;
                let blue = blend(fill[2], border_color[2]).round() as u8;
                let alpha = (blend(fill[3], border_color[3]) * outer_cov).round() as u8;
                [red, green, blue, alpha]
            } else {
                [
                    fill[0],
                    fill[1],
                    fill[2],
                    (f32::from(fill[3]) * outer_cov).round() as u8,
                ]
            };
            let idx = (row + x as usize) * 4;
            out[idx..idx + 4].copy_from_slice(&pixel);
        }
    }
    out
}

/// Rasterize a single corner/perimeter sub-tile of an anti-aliased rounded rectangle.
///
/// Supports an optional rounded border stroke and pre-composites over `parent`
/// so it needs no terminal alpha or `z < 0` behind-text compositing.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn rasterize_rounded_corner_tile(
    box_width: u32,
    box_height: u32,
    tile_x: u32,
    tile_y: u32,
    tile_width: u32,
    tile_height: u32,
    fill: [u8; 4],
    parent: [u8; 4],
    border: Option<([u8; 4], f32)>,
    radii_px: [f32; 4],
) -> Vec<u8> {
    rasterize_rounded_corner_tile_inscribed(
        box_width,
        box_height,
        box_width,
        box_height,
        tile_x,
        tile_y,
        tile_width,
        tile_height,
        fill,
        Some(parent),
        border,
        radii_px,
    )
}

/// Rasterize a single corner/perimeter sub-tile of an anti-aliased rounded rectangle
/// whose shape (`shape_width × shape_height`) is centered inside `box_width × box_height`.
///
/// When `parent` is `None`, pixels outside the shape are emitted with true RGBA alpha
/// transparency (`alpha = 0`); when `Some(color)`, pixels are pre-composited over `color`.
#[must_use]
#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn rasterize_rounded_corner_tile_inscribed(
    box_width: u32,
    box_height: u32,
    shape_width: u32,
    shape_height: u32,
    tile_x: u32,
    tile_y: u32,
    tile_width: u32,
    tile_height: u32,
    fill: [u8; 4],
    parent: Option<[u8; 4]>,
    border: Option<([u8; 4], f32)>,
    radii_px: [f32; 4],
) -> Vec<u8> {
    let mut out = vec![0u8; tile_width as usize * tile_height as usize * 4];
    if box_width == 0
        || box_height == 0
        || shape_width == 0
        || shape_height == 0
        || tile_width == 0
        || tile_height == 0
    {
        return out;
    }
    let box_half_w = box_width as f32 * 0.5;
    let box_half_h = box_height as f32 * 0.5;
    let shape_w = shape_width.min(box_width) as f32;
    let shape_h = shape_height.min(box_height) as f32;
    let max_r = (shape_w.min(shape_h) * 0.5).max(0.0);
    let radii = radii_px.map(|radius| radius.clamp(0.0, max_r));
    let shape_half_w = shape_w * 0.5;
    let shape_half_h = shape_h * 0.5;
    let border_w = border.map_or(0.0, |(_, bw)| bw.max(0.0));
    let border_color = border.map_or(fill, |(color, _)| color);

    for y in 0..tile_height {
        let py = ((tile_y + y) as f32 + 0.5) - box_half_h;
        let row = y as usize * tile_width as usize;
        for x in 0..tile_width {
            let px = ((tile_x + x) as f32 + 0.5) - box_half_w;
            let dist = sd_rounded_box(px, py, shape_half_w, shape_half_h, radii);
            let outer_cov = (0.5 - dist).clamp(0.0, 1.0);
            if parent.is_none() && outer_cov <= 0.0 {
                continue;
            }
            let surface = if border_w > 0.0 && outer_cov > 0.0 {
                let inner_cov = (0.5 - (dist + border_w)).clamp(0.0, 1.0);
                let mix = 1.0 - inner_cov;
                let blend_stroke = |inner: u8, outer: u8| {
                    f32::mul_add(f32::from(outer), mix, f32::from(inner) * inner_cov)
                };
                [
                    blend_stroke(fill[0], border_color[0]),
                    blend_stroke(fill[1], border_color[1]),
                    blend_stroke(fill[2], border_color[2]),
                ]
            } else {
                [f32::from(fill[0]), f32::from(fill[1]), f32::from(fill[2])]
            };
            let pixel = parent.map_or_else(
                || {
                    [
                        surface[0].round() as u8,
                        surface[1].round() as u8,
                        surface[2].round() as u8,
                        (outer_cov * 255.0).round() as u8,
                    ]
                },
                |parent| {
                    let inv = 1.0 - outer_cov;
                    [
                        f32::mul_add(f32::from(parent[0]), inv, surface[0] * outer_cov).round()
                            as u8,
                        f32::mul_add(f32::from(parent[1]), inv, surface[1] * outer_cov).round()
                            as u8,
                        f32::mul_add(f32::from(parent[2]), inv, surface[2] * outer_cov).round()
                            as u8,
                        255,
                    ]
                },
            );
            let idx = (row + x as usize) * 4;
            out[idx..idx + 4].copy_from_slice(&pixel);
        }
    }
    out
}

// Bounds retained encoder output before allocation. Codec-internal scratch is
// still image-crate-managed; dimensions and decoded bytes bound its input.
struct PngWriter {
    bytes: Vec<u8>,
    limit: usize,
}

impl std::io::Write for PngWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(std::io::Error::other("native PNG byte budget exceeded"));
        }
        self.bytes
            .try_reserve_exact(bytes.len())
            .map_err(std::io::Error::other)?;
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn native_png(rgba: &[u8], width: u32, height: u32, limits: GraphicsLimits) -> Option<Vec<u8>> {
    let limit = limits
        .max_encoded_bytes
        .min(limits.max_resource_bytes.saturating_sub(rgba.len()))
        .min(limits.max_total_bytes.saturating_sub(rgba.len()));
    // PNG signature/IHDR/IEND alone require 45 bytes, before IDAT overhead.
    // Avoid even starting the codec for tiny icons or an impossible budget.
    if width <= 16 || height <= 16 || limit < 57 {
        return None;
    }
    let mut writer = PngWriter {
        bytes: Vec::new(),
        limit,
    };
    image::codecs::png::PngEncoder::new_with_quality(
        &mut writer,
        image::codecs::png::CompressionType::Default,
        // Lossless prediction and Default compression reduce terminal wire bytes:
        // the measured 266px cover saved 28% versus Fast for ~4ms encoding work.
        image::codecs::png::FilterType::Adaptive,
    )
    .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
    .ok()?;
    Some(writer.bytes)
}

fn intersect(a: Rect, b: Rect) -> Rect {
    let x = u32::from(a.x).max(u32::from(b.x));
    let y = u32::from(a.y).max(u32::from(b.y));
    let right = (u32::from(a.x) + u32::from(a.width))
        .min(u32::from(b.x) + u32::from(b.width))
        .min(u32::from(u16::MAX));
    let bottom = (u32::from(a.y) + u32::from(a.height))
        .min(u32::from(b.y) + u32::from(b.height))
        .min(u32::from(u16::MAX));
    Rect {
        x: x as u16,
        y: y as u16,
        width: right.saturating_sub(x) as u16,
        height: bottom.saturating_sub(y) as u16,
    }
}

type Bounds = (u32, u32, u32, u32);
fn action_bounds(
    action: &CanvasAction,
    state: &mut CanvasState,
    width: u32,
    height: u32,
) -> Result<Bounds, GraphicsError> {
    let empty = (0, 0, 0, 0);
    let (a, b, pad) = match action {
        CanvasAction::StrokeSize(size) => {
            if !size.is_finite() || *size < 0.0 {
                return Err(GraphicsError::InvalidAction);
            }
            state.stroke = *size;
            return Ok(empty);
        }
        CanvasAction::StrokeColor(c) => {
            state.color = [c.r, c.g, c.b, c.a.unwrap_or(255)];
            return Ok(empty);
        }
        CanvasAction::Clear => return Ok((0, 0, width, height)),
        CanvasAction::Line(a, b) => {
            if ![a.0, a.1, b.0, b.1].iter().all(|n| n.is_finite()) {
                return Err(GraphicsError::InvalidAction);
            }
            if state.stroke == 0.0 {
                return Ok(empty);
            }
            let aa_pad = if state.scale == (1.0, 1.0) { 0.0 } else { 0.5 };
            (*a, *b, f64::from(state.stroke) / 2.0 + aa_pad)
        }
        CanvasAction::FillRect(a, b) | CanvasAction::ClearRect(a, b) => (*a, *b, 0.0),
    };
    if ![a.0, a.1, b.0, b.1].iter().all(|n| n.is_finite()) {
        return Err(GraphicsError::InvalidAction);
    }
    let x0 = (f64::from(a.0.min(b.0)) - pad)
        .floor()
        .clamp(0.0, f64::from(width)) as u32;
    let y0 = (f64::from(a.1.min(b.1)) - pad)
        .floor()
        .clamp(0.0, f64::from(height)) as u32;
    let x1 = (f64::from(a.0.max(b.0)) + pad)
        .ceil()
        .clamp(0.0, f64::from(width)) as u32;
    let y1 = (f64::from(a.1.max(b.1)) + pad)
        .ceil()
        .clamp(0.0, f64::from(height)) as u32;
    Ok((x0, y0, x1, y1))
}
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn raster(resource: &mut Resource, action: &CanvasAction) {
    let state = resource.canvas.as_mut().expect("canvas checked");
    let pixels = Arc::make_mut(&mut resource.rgba);
    let (x0, y0, x1, y1) =
        action_bounds(action, state, resource.width, resource.height).expect("preflight checked");
    let antialias = state.scale != (1.0, 1.0);
    for y in y0..y1 {
        for x in x0..x1 {
            let px = f64::from(x) + 0.5;
            let py = f64::from(y) + 0.5;
            let coverage = match action {
                CanvasAction::Line(a, b) => {
                    if state.stroke == 0.0 {
                        0.0
                    } else {
                        let dx = f64::from(b.0) - f64::from(a.0);
                        let dy = f64::from(b.1) - f64::from(a.1);
                        let length = dx.hypot(dy);
                        let distance = if length == 0.0 {
                            (px - f64::from(a.0)).hypot(py - f64::from(a.1))
                        } else {
                            // Midpoint coordinates avoid losing small pixel offsets
                            // when a huge segment crosses the visible canvas.
                            let qx = px - f64::midpoint(f64::from(a.0), f64::from(b.0));
                            let qy = py - f64::midpoint(f64::from(a.1), f64::from(b.1));
                            let ux = dx / length;
                            let uy = dy / length;
                            let perpendicular = qy.mul_add(-ux, qx * uy);
                            let beyond_cap =
                                ((qy.mul_add(uy, qx * ux)).abs() - length / 2.0).max(0.0);
                            perpendicular.hypot(beyond_cap)
                        };
                        let half = f64::from(state.stroke) / 2.0;
                        if antialias {
                            (half + 0.5 - distance).clamp(0.0, 1.0)
                        } else if distance <= half {
                            1.0
                        } else {
                            0.0
                        }
                    }
                }
                CanvasAction::FillRect(Pos(ax, ay), Pos(bx, by)) => {
                    let rx0 = f64::from(ax.min(*bx));
                    let rx1 = f64::from(ax.max(*bx));
                    let ry0 = f64::from(ay.min(*by));
                    let ry1 = f64::from(ay.max(*by));
                    if antialias {
                        let cov_x = (f64::from(x + 1).min(rx1) - f64::from(x).max(rx0)).max(0.0);
                        let cov_y = (f64::from(y + 1).min(ry1) - f64::from(y).max(ry0)).max(0.0);
                        (cov_x * cov_y).clamp(0.0, 1.0)
                    } else if px >= rx0 && px < rx1 && py >= ry0 && py < ry1 {
                        1.0
                    } else {
                        0.0
                    }
                }
                CanvasAction::ClearRect(Pos(ax, ay), Pos(bx, by)) => {
                    let rx0 = f64::from(ax.min(*bx));
                    let rx1 = f64::from(ax.max(*bx));
                    let ry0 = f64::from(ay.min(*by));
                    let ry1 = f64::from(ay.max(*by));
                    if antialias {
                        let cov_x = (f64::from(x + 1).min(rx1) - f64::from(x).max(rx0)).max(0.0);
                        let cov_y = (f64::from(y + 1).min(ry1) - f64::from(y).max(ry0)).max(0.0);
                        if cov_x > 0.0 && cov_y > 0.0 { 1.0 } else { 0.0 }
                    } else if px >= rx0 && px < rx1 && py >= ry0 && py < ry1 {
                        1.0
                    } else {
                        0.0
                    }
                }
                CanvasAction::Clear => 1.0,
                _ => 0.0,
            };
            if coverage > 0.0 {
                let i = (y as usize * resource.width as usize + x as usize) * 4;
                let pixel = &mut pixels[i..i + 4];
                if matches!(action, CanvasAction::Clear | CanvasAction::ClearRect(..)) {
                    pixel.fill(0);
                } else {
                    let mut src = state.color;
                    if coverage < 1.0 {
                        src[3] = (f64::from(src[3]) * coverage).round() as u8;
                    }
                    if src[3] > 0 {
                        blend(pixel, src);
                    }
                }
            }
        }
    }
}
fn blend(dst: &mut [u8], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    let da = u32::from(dst[3]);
    let alpha = sa * 255 + da * (255 - sa);
    if alpha == 0 {
        dst.fill(0);
        return;
    }
    for c in 0..3 {
        let n = u32::from(src[c]) * sa * 255 + u32::from(dst[c]) * da * (255 - sa);
        dst[c] = ((n + alpha / 2) / alpha) as u8;
    }
    dst[3] = ((alpha + 127) / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperchad_renderer::Color;

    fn decoded_artwork_store() -> (GraphicsStore, Vec<u8>, Vec<u8>) {
        let rgba = vec![123; 64 * 64 * 4];
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(64, 64, rgba.clone()).unwrap())
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let mut s = store();
        s.decode(
            "art",
            &GraphicsSource::Memory,
            &SourcePolicy {
                allow_memory: true,
                ..Default::default()
            },
            encoded.get_ref(),
        )
        .unwrap();
        (s, rgba, encoded.into_inner())
    }

    #[test]
    fn prepared_artwork_retains_both_buffers_within_resource_budget() {
        let (s, _, encoded) = decoded_artwork_store();
        let prepared = GraphicsStore::prepare_for_display(
            s.limits,
            "pending",
            &GraphicsSource::Memory,
            &SourcePolicy {
                allow_memory: true,
                ..Default::default()
            },
            &encoded,
            None,
        )
        .unwrap();
        let held = prepared.rgba.len() + prepared.png.as_ref().map_or(0, Vec::len);
        assert!(held <= s.limits.max_resource_bytes);
        assert!(held <= s.limits.max_total_bytes);
        assert_eq!(prepared.encoded_bytes, encoded.len());
        assert!(s.rgba("pending").is_none());
        let before = s.resident_bytes();
        drop(prepared);
        assert_eq!(s.resident_bytes(), before);
        assert!(s.rgba("art").is_some());
    }

    #[test]
    fn prepared_artwork_rejects_encoded_budget_before_decode() {
        let limits = GraphicsLimits {
            max_encoded_bytes: 3,
            ..Default::default()
        };
        let result = GraphicsStore::prepare_for_display(
            limits,
            "pending",
            &GraphicsSource::Memory,
            &SourcePolicy {
                allow_memory: true,
                ..Default::default()
            },
            b"not an image",
            None,
        );
        assert!(matches!(result, Err(GraphicsError::Limit)));
    }

    #[test]
    fn prepared_artwork_rechecks_encoded_budget_without_replacing_duplicate_placements() {
        let (mut s, _, encoded) = decoded_artwork_store();
        s.clone_resource("art", "duplicate").unwrap();
        let policy = SourcePolicy {
            allow_memory: true,
            ..Default::default()
        };
        let prepared = GraphicsStore::prepare_for_display(
            s.limits,
            "art",
            &GraphicsSource::Memory,
            &policy,
            &encoded,
            None,
        )
        .unwrap();
        let before = s.resident_bytes();
        let original = s.rgba("art").unwrap().2.to_vec();
        s.limits.max_encoded_bytes = encoded.len() - 1;
        assert_eq!(
            s.install_prepared("art", &GraphicsSource::Memory, &policy, prepared),
            Err(GraphicsError::Limit),
        );
        assert_eq!(s.resident_bytes(), before);
        assert_eq!(s.rgba("art").unwrap().2, original);
        assert_eq!(s.rgba("duplicate").unwrap().2, original);
    }

    #[test]
    fn prepared_artwork_zero_entry_budget_cannot_evict_existing_artwork() {
        let (mut s, _, encoded) = decoded_artwork_store();
        let policy = SourcePolicy {
            allow_memory: true,
            ..Default::default()
        };
        let prepared = GraphicsStore::prepare_for_display(
            s.limits,
            "incoming",
            &GraphicsSource::Memory,
            &policy,
            &encoded,
            None,
        )
        .unwrap();
        let before = s.resident_bytes();
        s.limits.max_entries = 0;
        assert_eq!(
            s.install_prepared("incoming", &GraphicsSource::Memory, &policy, prepared),
            Err(GraphicsError::Limit),
        );
        assert_eq!(s.resident_bytes(), before);
        assert!(s.rgba("art").is_some());
        assert!(s.rgba("incoming").is_none());
    }

    #[test]
    fn prepared_decode_does_not_mutate_store_and_install_rechecks_limits_and_policy() {
        let (mut s, _, encoded) = decoded_artwork_store();
        let policy = SourcePolicy {
            allow_memory: true,
            ..Default::default()
        };
        let prepared = GraphicsStore::prepare_for_display(
            s.limits,
            "new",
            &GraphicsSource::Memory,
            &policy,
            &encoded,
            None,
        )
        .unwrap();
        assert!(s.rgba("new").is_none());
        let bytes = s.resident_bytes();
        let old = s.rgba("art").unwrap().2.to_vec();
        assert!(
            s.install_prepared(
                "new",
                &GraphicsSource::Memory,
                &SourcePolicy::default(),
                prepared
            )
            .is_err()
        );
        assert_eq!(s.resident_bytes(), bytes);
        assert_eq!(s.rgba("art").unwrap().2, old);
        let prepared = GraphicsStore::prepare_for_display(
            s.limits,
            "art",
            &GraphicsSource::Memory,
            &policy,
            &encoded,
            None,
        )
        .unwrap();
        s.limits.max_resource_bytes = 1;
        assert!(
            s.install_prepared("art", &GraphicsSource::Memory, &policy, prepared)
                .is_err()
        );
        assert_eq!(s.resident_bytes(), bytes);
        assert_eq!(s.rgba("art").unwrap().2, old);
    }

    #[test]
    fn prepared_svg_install_is_atomic_against_live_canvas_budget() {
        let mut s = store();
        let policy = SourcePolicy {
            allow_memory: true,
            ..Default::default()
        };
        s.create_canvas("canvas", 2, 2).unwrap();
        let prepared = GraphicsStore::prepare_for_display(
            s.limits, "svg", &GraphicsSource::Memory, &policy,
            br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#fff"/></svg>"##,
            None,
        ).unwrap();
        let before = s.resident_bytes();
        s.limits.max_total_bytes = 16;
        assert!(
            s.install_prepared("svg", &GraphicsSource::Memory, &policy, prepared)
                .is_err()
        );
        assert_eq!(s.resident_bytes(), before);
        assert!(s.rgba("canvas").is_some());
        assert!(s.rgba("svg").is_none());
    }

    #[test]
    fn decoded_artwork_uses_bounded_native_png_and_releases_both_buffers() {
        let (mut s, rgba, encoded) = decoded_artwork_store();
        let GraphicsPlacement::Image(placement) = s
            .placement(
                "art",
                "art-placement",
                rect(),
                rect(),
                GraphicsFit::Contain,
                (8.0, 16.0),
                true,
                "art",
            )
            .unwrap()
        else {
            panic!("expected native artwork");
        };
        let ImagePayload::Png {
            bytes,
            width,
            height,
        } = placement.payload
        else {
            panic!("native Kitty PNG fitting requires encoded payload");
        };
        assert_eq!((width, height), (64, 64));
        assert_eq!(
            image::load_from_memory(&bytes)
                .unwrap()
                .into_rgba8()
                .into_raw(),
            rgba
        );
        assert_eq!(s.resident_bytes(), rgba.len() + bytes.len());
        s.clone_resource("art", "alias").unwrap();
        let GraphicsPlacement::Image(alias) = s
            .placement(
                "alias",
                "alias-placement",
                rect(),
                rect(),
                GraphicsFit::Contain,
                (8.0, 16.0),
                true,
                "alias",
            )
            .unwrap()
        else {
            panic!("expected alias");
        };
        assert_eq!(
            alias.payload,
            ImagePayload::Png {
                bytes: bytes.clone(),
                width,
                height
            }
        );
        assert_eq!(s.resident_bytes(), 2 * (rgba.len() + bytes.len()));
        s.clone_resource("alias", "alias").unwrap();
        s.remove("alias");
        s.remove("art");
        assert_eq!(s.resident_bytes(), 0);
        let mut bounded = GraphicsStore::new(GraphicsLimits {
            max_resource_bytes: rgba.len(),
            max_total_bytes: rgba.len(),
            ..Default::default()
        });
        bounded
            .decode(
                "art",
                &GraphicsSource::Memory,
                &SourcePolicy {
                    allow_memory: true,
                    ..Default::default()
                },
                &encoded,
            )
            .unwrap();
        let GraphicsPlacement::Image(fallback) = bounded
            .placement(
                "art",
                "fallback",
                rect(),
                rect(),
                GraphicsFit::Contain,
                (8.0, 16.0),
                true,
                "art",
            )
            .unwrap()
        else {
            panic!("expected bounded fallback");
        };
        assert!(matches!(fallback.payload, ImagePayload::Pixels { .. }));
        assert_eq!(bounded.resident_bytes(), rgba.len());
    }

    #[test]
    fn photographic_cover_png_filter_is_lossless_and_reduces_wire_bytes() {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use std::time::Instant;
        // Cover-sized continuous-tone image with an opaque gradient, sharp
        // title-like bars and partial alpha. No resizing or quantization.
        let mut rgba = Vec::with_capacity(266 * 266 * 4);
        for y in 0_u32..266 {
            for x in 0_u32..266 {
                let title = (30..230).contains(&x) && (35..48).contains(&y);
                rgba.extend_from_slice(&[
                    if title {
                        240
                    } else {
                        u8::try_from(x * 255 / 265).unwrap()
                    },
                    if title {
                        240
                    } else {
                        u8::try_from(y * 255 / 265).unwrap()
                    },
                    u8::try_from((x + y) * 255 / 530).unwrap(),
                    if y < 8 { 128 } else { 255 },
                ]);
            }
        }
        let encode = |compression, filter| {
            let start = Instant::now();
            let mut bytes = Vec::new();
            PngEncoder::new_with_quality(&mut bytes, compression, filter)
                .write_image(&rgba, 266, 266, image::ExtendedColorType::Rgba8)
                .unwrap();
            (bytes, start.elapsed())
        };
        let (unfiltered, baseline_time) = encode(CompressionType::Fast, FilterType::NoFilter);
        let (adaptive, adaptive_time) = encode(CompressionType::Default, FilterType::Adaptive);
        assert!(
            adaptive.len() < unfiltered.len() / 2,
            "adaptive={} baseline={}",
            adaptive.len(),
            unfiltered.len()
        );
        assert_eq!(
            image::load_from_memory(&adaptive)
                .unwrap()
                .into_rgba8()
                .as_raw(),
            &rgba
        );
        let actual = native_png(&rgba, 266, 266, GraphicsLimits::default()).unwrap();
        assert_eq!(actual, adaptive);
        eprintln!(
            "cover PNG baseline_bytes={} adaptive_bytes={} baseline_us={} adaptive_us={}",
            unfiltered.len(),
            adaptive.len(),
            baseline_time.as_micros(),
            adaptive_time.as_micros()
        );
    }

    /// Run explicitly in release mode with `MOOSICBOX_PNG_BENCH_COVER` set
    /// to the downloaded cover used by the live acceptance run.
    #[test]
    #[ignore = "requires an actual cover fixture and release-mode timing"]
    fn native_png_actual_cover_compression_benchmark() {
        use image::codecs::png::{CompressionType, FilterType, PngEncoder};
        use std::time::Instant;

        let path = std::env::var_os("MOOSICBOX_PNG_BENCH_COVER")
            .expect("set MOOSICBOX_PNG_BENCH_COVER to the actual cover file");
        let source = std::fs::read(path).unwrap();
        let cover = image::load_from_memory(&source).unwrap().into_rgba8();
        let (width, height) = cover.dimensions();
        let rgba = cover.as_raw();
        let limits = GraphicsLimits::default();
        let limit = limits
            .max_encoded_bytes
            .min(limits.max_resource_bytes.saturating_sub(rgba.len()))
            .min(limits.max_total_bytes.saturating_sub(rgba.len()));
        let mut timings = [Vec::new(), Vec::new()];
        let mut sizes = [0; 2];
        // Alternate order to avoid consistently favoring one encoder's caches.
        // Decode validation is deliberately outside the timed encode region.
        for round in 0..13 {
            for slot in 0..2 {
                let index = (round + slot) % 2;
                let compression = if index == 0 {
                    CompressionType::Fast
                } else {
                    CompressionType::Default
                };
                let mut writer = PngWriter {
                    bytes: Vec::new(),
                    limit,
                };
                let start = Instant::now();
                PngEncoder::new_with_quality(&mut writer, compression, FilterType::Adaptive)
                    .write_image(rgba, width, height, image::ExtendedColorType::Rgba8)
                    .unwrap();
                let elapsed = start.elapsed().as_micros();
                if round > 0 {
                    timings[index].push(elapsed);
                }
                assert!(writer.bytes.len() <= limit);
                sizes[index] = writer.bytes.len();
                let decoded = image::load_from_memory(&writer.bytes).unwrap().into_rgba8();
                assert_eq!(decoded.dimensions(), (width, height));
                assert_eq!(decoded.as_raw(), rgba);
            }
        }
        for times in &mut timings {
            times.sort_unstable();
        }
        eprintln!(
            "actual cover {width}x{height} rgba_bytes={} FastAdaptive bytes={} median_us={} max_us={} DefaultAdaptive bytes={} median_us={} max_us={}",
            rgba.len(),
            sizes[0],
            timings[0][6],
            timings[0][11],
            sizes[1],
            timings[1][6],
            timings[1][11],
        );
    }

    #[test]
    fn native_png_output_is_bounded_before_append_and_tiny_images_skip_encoding() {
        use std::io::Write as _;
        let mut writer = PngWriter {
            bytes: Vec::new(),
            limit: 8,
        };
        writer.write_all(&[1; 8]).unwrap();
        assert!(writer.write_all(&[2]).is_err());
        assert_eq!(writer.bytes, [1; 8]);
        let rgba = vec![45; 64 * 64 * 4];
        assert!(
            native_png(
                &rgba,
                64,
                64,
                GraphicsLimits {
                    max_encoded_bytes: 57,
                    ..Default::default()
                }
            )
            .is_none()
        );
        assert!(native_png(&[0; 16 * 16 * 4], 16, 16, GraphicsLimits::default()).is_none());
        assert!(
            native_png(
                &rgba,
                64,
                64,
                GraphicsLimits {
                    max_resource_bytes: rgba.len(),
                    ..Default::default()
                }
            )
            .is_none()
        );
        let mut s = GraphicsStore::new(GraphicsLimits {
            max_entries: 1,
            ..Default::default()
        });
        s.register_rgba("a", 1, 1, vec![9; 4]).unwrap();
        s.clone_resource("a", "b").unwrap();
        assert!(s.rgba("a").is_none());
        assert_eq!(s.rgba("b").unwrap().2, &[9; 4]);
        assert_eq!(s.clone_resource("absent", "b"), Err(GraphicsError::Missing));
        assert_eq!(s.rgba("b").unwrap().2, &[9; 4]);
    }

    #[test]
    fn aliases_and_frames_share_payload_allocations_and_canvases_copy_on_write() {
        let mut s = store();
        s.register_rgba("art", 2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])
            .unwrap();
        s.clone_resource("art", "alias").unwrap();
        let mut payload = |resource: &str, key: &str| {
            let GraphicsPlacement::Image(image) = s
                .placement(
                    resource,
                    key,
                    rect(),
                    rect(),
                    GraphicsFit::Stretch,
                    (8.0, 16.0),
                    true,
                    "alt",
                )
                .unwrap()
            else {
                panic!("expected image");
            };
            let ImagePayload::Pixels { bytes, .. } = image.payload else {
                panic!("expected pixels");
            };
            bytes
        };
        let first = payload("art", "art-1");
        let repeated = payload("art", "art-2");
        let alias = payload("alias", "alias-1");
        assert!(Arc::ptr_eq(&first, &repeated), "frames share pixels");
        assert!(Arc::ptr_eq(&first, &alias), "aliases share pixels");

        s.create_canvas("canvas", 2, 2).unwrap();
        s.clone_resource("canvas", "snapshot").unwrap();
        let before = s.rgba("snapshot").unwrap().2.to_vec();
        update(&mut s, vec![red(255), CanvasAction::Clear]).unwrap();
        update(
            &mut s,
            vec![
                red(255),
                CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 2.0)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[255, 0, 0, 255]);
        assert_eq!(s.rgba("snapshot").unwrap().2, before.as_slice());
    }

    fn store() -> GraphicsStore {
        GraphicsStore::new(GraphicsLimits::default())
    }
    fn update(store: &mut GraphicsStore, actions: Vec<CanvasAction>) -> Result<(), GraphicsError> {
        store.update_canvas(&CanvasUpdate {
            target: "canvas".into(),
            canvas_actions: actions,
        })
    }
    fn pixel(store: &GraphicsStore, x: usize, y: usize) -> &[u8] {
        let (width, _, bytes) = store.rgba("canvas").unwrap();
        &bytes[(y * width as usize + x) * 4..(y * width as usize + x) * 4 + 4]
    }
    fn red(alpha: u8) -> CanvasAction {
        CanvasAction::StrokeColor(Color {
            r: 255,
            g: 0,
            b: 0,
            a: Some(alpha),
        })
    }
    fn rect() -> Rect {
        Rect {
            x: 2,
            y: 3,
            width: 4,
            height: 2,
        }
    }

    #[test]
    fn rejects_huge_zero_overflow_and_wrong_lengths_without_replacing() {
        let mut s = store();
        s.register_rgba("a", 1, 1, vec![1; 4]).unwrap();
        for (w, h) in [(0, 1), (1, 0), (u32::MAX, u32::MAX), (4097, 1)] {
            assert!(s.create_canvas("a", w, h).is_err());
        }
        assert_eq!(
            s.register_rgba("a", 1, 1, vec![0; 3]),
            Err(GraphicsError::InvalidSize)
        );
        assert_eq!(
            s.register_rgba("", 1, 1, vec![0; 4]),
            Err(GraphicsError::InvalidKey)
        );
        assert_eq!(s.rgba("a").unwrap().2, &[1; 4]);
        let mut s = GraphicsStore::new(GraphicsLimits {
            max_dimension: u32::MAX,
            max_resource_bytes: usize::MAX,
            max_total_bytes: usize::MAX,
            ..GraphicsLimits::default()
        });
        assert_eq!(
            s.create_canvas("huge", u32::MAX, u32::MAX),
            Err(GraphicsError::InvalidSize)
        );
    }

    #[test]
    fn cache_bounds_replacement_removal_and_lru() {
        let mut s = GraphicsStore::new(GraphicsLimits {
            max_total_bytes: 8,
            max_entries: 2,
            ..GraphicsLimits::default()
        });
        for key in ["a", "b"] {
            s.register_rgba(key, 1, 1, vec![0; 4]).unwrap();
        }
        s.placement(
            "a",
            "scene",
            rect(),
            rect(),
            GraphicsFit::Contain,
            (8.0, 16.0),
            true,
            "",
        )
        .unwrap();
        s.register_rgba("c", 1, 1, vec![0; 4]).unwrap();
        assert!(s.rgba("a").is_some());
        assert!(s.rgba("b").is_none());
        assert_eq!(s.resident_bytes(), 8);
        assert_eq!(s.len(), 2);
        s.register_rgba("a", 2, 1, vec![1; 8]).unwrap();
        assert_eq!(s.len(), 1);
        assert_eq!(s.resident_bytes(), 8);
        assert!(s.remove("a"));
        assert!(!s.remove("a"));
        assert!(s.is_empty());
        assert_eq!(s.resident_bytes(), 0);
    }

    #[test]
    fn disabled_cache_never_evicts_on_failure() {
        for limits in [
            GraphicsLimits {
                max_entries: 0,
                ..GraphicsLimits::default()
            },
            GraphicsLimits {
                max_total_bytes: 3,
                ..GraphicsLimits::default()
            },
        ] {
            let mut s = GraphicsStore::new(limits);
            assert_eq!(s.create_canvas("canvas", 1, 1), Err(GraphicsError::Limit));
            assert!(s.is_empty());
        }
    }

    #[test]
    fn canvas_surface_sync_is_atomic_and_retains_unchanged_pixels() {
        let mut store = GraphicsStore::new(GraphicsLimits::default());
        store.create_canvas("a", 2, 2).unwrap();
        store.create_canvas("b", 2, 2).unwrap();
        Arc::make_mut(&mut store.resources.get_mut("a").unwrap().rgba)[0] = 123;
        store.sync_canvases(&[("a".into(), 2, 2)]).unwrap();
        assert_eq!(store.rgba("a").unwrap().2[0], 123);
        assert!(
            store
                .sync_canvases(&[("a".into(), 4, 4), ("b".into(), 5000, 4)])
                .is_err()
        );
        assert_eq!(store.rgba("a").map(|(w, h, _)| (w, h)), Some((2, 2)));
        assert_eq!(store.rgba("a").unwrap().2[0], 123);
        store
            .sync_canvases(&[("a".into(), 4, 4), ("b".into(), 3, 3)])
            .unwrap();
        assert_eq!(store.rgba("a").map(|(w, h, _)| (w, h)), Some((4, 4)));
        assert!(store.rgba("a").unwrap().2.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn scaled_canvas_draws_actions_at_its_pixel_density() {
        let mut s = store();
        s.create_canvas("canvas", 8, 8).unwrap();
        s.set_canvas_scale("canvas", (2.0, 2.0));
        update(
            &mut s,
            vec![
                red(255),
                CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 1.0)),
            ],
        )
        .unwrap();
        // Two by one units cover four by two pixels
        assert_eq!(pixel(&s, 3, 1), &[255, 0, 0, 255]);
        assert_eq!(pixel(&s, 4, 1), &[0; 4]);
        assert_eq!(pixel(&s, 3, 2), &[0; 4]);
    }

    #[test]
    fn fractional_scaled_fill_rect_has_uniform_subpixel_coverage() {
        let mut s = store();
        s.create_canvas("canvas", 32, 4).unwrap();
        // Fractional Retina scale (2.25x): two 1-unit bars at x=0 and x=3 land on
        // different sub-pixel phases (0.0..2.25 and 6.75..9.0), yet must have the
        // same total horizontal alpha coverage (no 2px vs 3px moiré beating).
        s.set_canvas_scale("canvas", (2.25, 1.0));
        update(
            &mut s,
            vec![
                red(255),
                CanvasAction::FillRect(Pos(0.0, 0.0), Pos(1.0, 1.0)),
                CanvasAction::FillRect(Pos(3.0, 0.0), Pos(4.0, 1.0)),
            ],
        )
        .unwrap();
        let bar1_alpha: u32 = (0..4).map(|x| u32::from(pixel(&s, x, 0)[3])).sum();
        let bar2_alpha: u32 = (6..10).map(|x| u32::from(pixel(&s, x, 0)[3])).sum();
        assert_eq!(bar1_alpha, bar2_alpha);
        // Partial edge pixels are anti-aliased (neither 0 nor 255).
        assert!(pixel(&s, 2, 0)[3] > 0 && pixel(&s, 2, 0)[3] < 255);
        assert!(pixel(&s, 6, 0)[3] > 0 && pixel(&s, 6, 0)[3] < 255);
    }

    #[test]
    fn all_canvas_actions_and_style_persistence() {
        let mut s = store();
        s.create_canvas("canvas", 4, 4).unwrap();
        update(
            &mut s,
            vec![
                red(255),
                CanvasAction::FillRect(Pos(3.0, 3.0), Pos(0.0, 0.0)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[255, 0, 0, 255]);
        assert_eq!(pixel(&s, 3, 3), &[0; 4]);
        update(
            &mut s,
            vec![CanvasAction::ClearRect(Pos(1.0, 1.0), Pos(2.0, 2.0))],
        )
        .unwrap();
        assert_eq!(pixel(&s, 1, 1), &[0; 4]);
        update(
            &mut s,
            vec![
                CanvasAction::Clear,
                CanvasAction::StrokeSize(1.0),
                CanvasAction::Line(Pos(0.5, 0.5), Pos(3.5, 3.5)),
            ],
        )
        .unwrap();
        for i in 0..4 {
            assert_eq!(pixel(&s, i, i), &[255, 0, 0, 255]);
        }
        assert_eq!(pixel(&s, 3, 0), &[0; 4]);
        update(&mut s, vec![CanvasAction::Clear]).unwrap();
        assert!(s.rgba("canvas").unwrap().2.iter().all(|b| *b == 0));
        update(
            &mut s,
            vec![CanvasAction::Line(Pos(0.5, 0.5), Pos(0.5, 0.5))],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[255, 0, 0, 255]);
        s.create_canvas("canvas", 2, 2).unwrap();
        update(
            &mut s,
            vec![CanvasAction::FillRect(Pos(0.0, 0.0), Pos(1.0, 1.0))],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[0, 0, 0, 255]);
    }

    #[test]
    fn alpha_and_fractional_clipped_rectangles() {
        let mut s = store();
        s.create_canvas("canvas", 2, 2).unwrap();
        update(
            &mut s,
            vec![
                red(128),
                CanvasAction::FillRect(Pos(-1e30, -1e30), Pos(1.5, 1.5)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[255, 0, 0, 128]);
        assert_eq!(pixel(&s, 1, 0), &[0; 4]);
        update(
            &mut s,
            vec![
                CanvasAction::StrokeColor(Color {
                    r: 0,
                    g: 0,
                    b: 255,
                    a: Some(128),
                }),
                CanvasAction::FillRect(Pos(0.0, 0.0), Pos(1.0, 1.0)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[85, 0, 170, 192]);
        update(
            &mut s,
            vec![red(0), CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 2.0))],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[85, 0, 170, 192]);
    }

    #[test]
    fn invalid_actions_are_atomic_including_style() {
        let mut s = store();
        s.create_canvas("canvas", 2, 2).unwrap();
        for invalid in [
            CanvasAction::StrokeSize(f32::NAN),
            CanvasAction::StrokeSize(-1.0),
            CanvasAction::StrokeSize(f32::INFINITY),
            CanvasAction::Line(Pos(f32::NAN, 0.0), Pos(1.0, 1.0)),
            CanvasAction::FillRect(Pos(0.0, 0.0), Pos(f32::INFINITY, 1.0)),
            CanvasAction::ClearRect(Pos(0.0, f32::NEG_INFINITY), Pos(1.0, 1.0)),
        ] {
            assert_eq!(
                update(
                    &mut s,
                    vec![
                        red(255),
                        CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 2.0)),
                        invalid
                    ]
                ),
                Err(GraphicsError::InvalidAction)
            );
            assert!(s.rgba("canvas").unwrap().2.iter().all(|b| *b == 0));
        }
        update(
            &mut s,
            vec![CanvasAction::FillRect(Pos(0.0, 0.0), Pos(2.0, 2.0))],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[0, 0, 0, 255]);
    }

    #[test]
    fn bounded_work_and_action_count_are_atomic() {
        let mut s = GraphicsStore::new(GraphicsLimits {
            max_pixel_visits: 3,
            max_actions: 2,
            ..GraphicsLimits::default()
        });
        s.create_canvas("canvas", 2, 2).unwrap();
        assert_eq!(
            update(&mut s, vec![CanvasAction::Clear]),
            Err(GraphicsError::Limit)
        );
        assert_eq!(
            update(&mut s, vec![red(0), red(1), red(2)]),
            Err(GraphicsError::Limit)
        );
        assert!(s.rgba("canvas").unwrap().2.iter().all(|b| *b == 0));
        assert_eq!(
            s.update_canvas(&CanvasUpdate {
                target: "missing".into(),
                canvas_actions: vec![]
            }),
            Err(GraphicsError::Missing)
        );
        s.register_rgba("canvas", 1, 1, vec![0; 4]).unwrap();
        assert_eq!(update(&mut s, vec![]), Err(GraphicsError::NotCanvas));
    }

    #[test]
    fn huge_finite_lines_are_bounded_and_zero_stroke_is_noop() {
        let mut s = store();
        s.create_canvas("canvas", 2, 2).unwrap();
        update(
            &mut s,
            vec![
                CanvasAction::StrokeSize(f32::MAX),
                CanvasAction::Line(Pos(-f32::MAX, -f32::MAX), Pos(f32::MAX, f32::MAX)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[0, 0, 0, 255]);
        update(
            &mut s,
            vec![
                CanvasAction::Clear,
                CanvasAction::StrokeSize(1.0),
                CanvasAction::Line(Pos(-f32::MAX, -f32::MAX), Pos(f32::MAX, f32::MAX)),
            ],
        )
        .unwrap();
        assert_eq!(pixel(&s, 0, 0), &[0, 0, 0, 255]);
        assert_eq!(pixel(&s, 1, 0), &[0; 4]);
        update(
            &mut s,
            vec![
                CanvasAction::Clear,
                CanvasAction::StrokeSize(0.0),
                CanvasAction::Line(Pos(0.0, 0.0), Pos(2.0, 2.0)),
            ],
        )
        .unwrap();
        assert!(s.rgba("canvas").unwrap().2.iter().all(|b| *b == 0));
    }

    #[test]
    fn policy_is_exact_origin_default_deny_and_normalizes_fragments() {
        let mut policy = SourcePolicy::default();
        assert_eq!(
            policy.authorize(&GraphicsSource::Memory),
            Err(GraphicsError::Unauthorized)
        );
        policy.https_origins.insert("https://example.com".into());
        for url in [
            "http://example.com/a",
            "https://example.com.evil/a",
            "https://example.com:8443/a",
            "https://user@example.com/a",
            "https://example.com@evil/a",
            "file:///etc/passwd",
            "data:image/png;base64,a",
        ] {
            assert_eq!(
                policy.authorize(&GraphicsSource::Https(url.into())),
                Err(GraphicsError::Unauthorized)
            );
        }
        assert_eq!(
            policy
                .authorize(&GraphicsSource::Https("https://EXAMPLE.com:443/a#x".into()))
                .unwrap(),
            "https://example.com/a"
        );
        assert_eq!(
            policy.authorize(&GraphicsSource::File(PathBuf::from("relative"))),
            Err(GraphicsError::Unauthorized)
        );
        policy.allow_memory = true;
        assert!(policy.authorize(&GraphicsSource::Memory).is_ok());
    }

    #[test]
    fn file_policy_uses_canonical_component_roots() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .canonicalize()
            .unwrap();
        let file = root.join("src/graphics.rs");
        let mut policy = SourcePolicy::default();
        assert_eq!(
            policy.authorize(&GraphicsSource::File(file.clone())),
            Err(GraphicsError::Unauthorized)
        );
        policy.file_roots.insert(root.join("src"));
        assert!(policy.authorize(&GraphicsSource::File(file)).is_ok());
        assert_eq!(
            policy.authorize(&GraphicsSource::File(root.join("Cargo.toml"))),
            Err(GraphicsError::Unauthorized)
        );
        assert_eq!(
            policy.authorize(&GraphicsSource::File(root.join("src"))),
            Err(GraphicsError::Unauthorized)
        );
    }

    #[test]
    fn decode_png_and_reject_broken_and_oversized_encoded_data() {
        let mut s = store();
        let policy = SourcePolicy {
            allow_memory: true,
            ..SourcePolicy::default()
        };
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_raw(2, 1, vec![255; 8]).unwrap())
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        s.decode("png", &GraphicsSource::Memory, &policy, encoded.get_ref())
            .unwrap();
        assert_eq!(s.rgba("png").unwrap(), (2, 1, &[255; 8][..]));
        assert!(
            s.decode("png", &GraphicsSource::Memory, &policy, b"not an image")
                .is_err()
        );
        assert_eq!(s.rgba("png").unwrap().2, &[255; 8]);
        assert_eq!(
            s.decode(
                "png",
                &GraphicsSource::Memory,
                &SourcePolicy::default(),
                encoded.get_ref()
            ),
            Err(GraphicsError::Unauthorized)
        );
        let mut small = GraphicsStore::new(GraphicsLimits {
            max_encoded_bytes: 1,
            ..GraphicsLimits::default()
        });
        assert_eq!(
            small.decode("png", &GraphicsSource::Memory, &policy, encoded.get_ref()),
            Err(GraphicsError::Limit)
        );
        let mut small = GraphicsStore::new(GraphicsLimits {
            max_resource_bytes: 4,
            ..GraphicsLimits::default()
        });
        assert_eq!(
            small.decode("png", &GraphicsSource::Memory, &policy, encoded.get_ref()),
            Err(GraphicsError::Limit)
        );
    }

    #[test]
    fn scene_clipping_retains_allocation_and_stable_key() {
        let mut s = store();
        s.register_rgba("a", 1, 1, vec![255; 4]).unwrap();
        let clip = Rect {
            x: 3,
            y: 3,
            width: 1,
            height: 1,
        };
        let GraphicsPlacement::Image(p) = s
            .placement(
                "a",
                "stable",
                rect(),
                clip,
                GraphicsFit::Contain,
                (8.0, 16.0),
                true,
                "alt",
            )
            .unwrap()
        else {
            panic!("image expected");
        };
        assert_eq!(p.destination, clip);
        assert_eq!(p.clip, clip);
        assert_eq!(p.allocation, Some(ImageBounds::from(rect())));
        assert_eq!(p.key.as_str(), "stable");
        assert_eq!(p.fit, ImageFit::Contain);
        assert_eq!(p.lifecycle, ImageLifecycle::Frame);
        assert_eq!(
            s.placement(
                "a",
                "stable",
                rect(),
                Rect::default(),
                GraphicsFit::Contain,
                (8.0, 16.0),
                true,
                "alt"
            )
            .unwrap(),
            GraphicsPlacement::Hidden
        );
        assert_eq!(
            s.placement(
                "missing",
                "stable",
                rect(),
                clip,
                GraphicsFit::Stretch,
                (8.0, 16.0),
                true,
                "alt"
            )
            .unwrap(),
            GraphicsPlacement::Fallback {
                rect: clip,
                text: "alt".into()
            }
        );
        assert!(matches!(
            s.placement(
                "a",
                "stable",
                rect(),
                clip,
                GraphicsFit::Stretch,
                (8.0, 16.0),
                false,
                "alt"
            )
            .unwrap(),
            GraphicsPlacement::Fallback { .. }
        ));
    }

    #[test]
    fn cover_crop_uses_cell_aspect_and_clip_does_not_recrop() {
        let mut s = store();
        // Four distinguishable horizontal pixels; square destination in pixels
        // keeps the two center source columns.
        let bytes: Vec<_> = (0u8..4).flat_map(|i| [i, i, i, 255]).collect();
        s.register_rgba("a", 4, 1, bytes).unwrap();
        let clip = Rect {
            x: 3,
            y: 3,
            width: 1,
            height: 1,
        };
        let GraphicsPlacement::Image(p) = s
            .placement(
                "a",
                "stable",
                rect(),
                clip,
                GraphicsFit::Cover,
                (1.0, 1.0),
                true,
                "",
            )
            .unwrap()
        else {
            panic!("image expected");
        };
        assert_eq!(p.fit, ImageFit::Stretch);
        assert_eq!(p.allocation, Some(ImageBounds::from(rect())));
        let ImagePayload::Pixels {
            width,
            height,
            bytes,
            ..
        } = p.payload
        else {
            panic!("pixels expected");
        };
        assert_eq!((width, height), (2, 1));
        assert_eq!(&*bytes, [1, 1, 1, 255, 2, 2, 2, 255]);
        for metrics in [
            (f64::NAN, 1.0),
            (1.0, f64::INFINITY),
            (0.0, 1.0),
            (-1.0, 1.0),
            (f64::MAX, f64::MIN_POSITIVE),
        ] {
            assert_eq!(
                s.placement(
                    "a",
                    "stable",
                    rect(),
                    rect(),
                    GraphicsFit::Cover,
                    metrics,
                    true,
                    ""
                ),
                Err(GraphicsError::InvalidAction)
            );
        }
    }

    #[test]
    fn clipping_near_cell_coordinate_limit_does_not_overflow() {
        let a = Rect {
            x: 65530,
            y: 65530,
            width: 20,
            height: 20,
        };
        let b = Rect {
            x: 65532,
            y: 65532,
            width: 20,
            height: 20,
        };
        assert_eq!(
            intersect(a, b),
            Rect {
                x: 65532,
                y: 65532,
                width: 3,
                height: 3
            }
        );
        assert_eq!(intersect(rect(), Rect::default()).width, 0);
    }

    #[test]
    fn lru_rollover_preserves_order() {
        let mut s = GraphicsStore::new(GraphicsLimits {
            max_entries: 2,
            ..GraphicsLimits::default()
        });
        for key in ["a", "b"] {
            s.register_rgba(key, 1, 1, vec![0; 4]).unwrap();
        }
        s.clock = u64::MAX;
        s.placement(
            "a",
            "a",
            rect(),
            rect(),
            GraphicsFit::Contain,
            (1.0, 1.0),
            true,
            "",
        )
        .unwrap();
        s.register_rgba("c", 1, 1, vec![0; 4]).unwrap();
        assert!(s.rgba("a").is_some());
        assert!(s.rgba("b").is_none());
    }

    #[test]
    fn inscribed_circle_preserves_square_aspect_in_tall_cells() {
        let mut s = GraphicsStore::new(GraphicsLimits::default());
        // 5x3 cell box on a 1:2.25 terminal (8.0 x 18.0 logical cell pixels):
        // box is 40x54 logical px -> at ROUNDED_TILE_SCALE=2, 80x108 raster px.
        // An inscribed 1:1 circle should be 80x80 centered vertically (14px top/bottom margin).
        let box_rect = Rect {
            x: 0,
            y: 0,
            width: 5,
            height: 3,
        };
        let fill = [255, 255, 255, 255];
        let placement = s
            .rounded_corner_tile_placement(
                "circle-full",
                box_rect,
                box_rect,
                box_rect,
                (8.0, 18.0),
                fill,
                None,
                None,
                [100, 100, 100, 100],
                Some((1.0, 1, 1)),
            )
            .unwrap()
            .expect("circle tile");
        let ImagePayload::Pixels {
            bytes,
            width,
            height,
            ..
        } = placement.payload
        else {
            panic!("expected pixel payload");
        };
        assert_eq!((width, height), (80, 108));
        let alpha_at = |x: u32, y: u32| bytes[((y * width + x) * 4 + 3) as usize];
        // Center column (x = 40): top margin (y = 0..13) must be transparent (alpha = 0),
        // and the filled vertical span must equal the filled horizontal span (~80px).
        assert_eq!(alpha_at(40, 0), 0);
        assert_eq!(alpha_at(40, 10), 0);
        assert_eq!(alpha_at(40, 54), 255);
        let filled_h = (0..height).filter(|&y| alpha_at(40, y) > 127).count();
        let filled_w = (0..width).filter(|&x| alpha_at(x, 54) > 127).count();
        assert_eq!(filled_h, filled_w);

        // When vertical inset is disallowed (max_v_cells = 0), the shape fills the full vertical height.
        let uninset = s
            .rounded_corner_tile_placement(
                "circle-no-v-inset",
                box_rect,
                box_rect,
                box_rect,
                (8.0, 18.0),
                fill,
                None,
                None,
                [100, 100, 100, 100],
                Some((1.0, 1, 0)),
            )
            .unwrap()
            .expect("uninset tile");
        let ImagePayload::Pixels { bytes, .. } = uninset.payload else {
            panic!("expected pixel payload");
        };
        assert!(bytes[40 * 4 + 3] > 127);
    }
}
