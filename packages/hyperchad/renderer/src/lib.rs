//! `HyperChad` renderer abstractions and core types.
//!
//! This crate provides the core rendering infrastructure for `HyperChad` applications,
//! including traits for implementing custom renderers, view composition types for
//! building dynamic UIs, and utilities for asset management, canvas operations, and
//! viewport handling.
//!
//! # Features
//!
//! * `assets` - Static asset serving and routing support
//! * `canvas` - Canvas drawing operations and updates
//! * `html` - HTML tag rendering with hyperchad transformations
//! * `json` - JSON response content support
//! * `viewport` - Viewport visibility calculations
//! * `viewport-immediate` - Immediate mode viewport rendering
//! * `viewport-retained` - Retained mode viewport rendering
//!
//! # Core Types
//!
//! * [`Renderer`] - Async trait for implementing custom renderers
//! * [`View`] - Unified view structure for full pages and partial updates
//! * [`Content`] - Response content enum (HTML views, JSON, or raw data)
//! * [`RendererEvent`] - Events emitted by renderers
//!
//! # Examples
//!
//! Creating a view with primary content and fragments:
//!
//! ```rust
//! use hyperchad_renderer::{View, transformer::Container};
//!
//! # fn main() {
//! let view = View::builder()
//!     .with_primary(Container::default())
//!     .build();
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

#[cfg(feature = "assets")]
pub mod assets;
#[cfg(feature = "canvas")]
pub mod canvas;
#[cfg(feature = "viewport")]
pub mod viewport;

use async_trait::async_trait;
use bytes::Bytes;
pub use hyperchad_color::Color;
pub use hyperchad_transformer::element_defaults::{ElementDefaults, ElementKind};
use hyperchad_transformer::{Container, ResponsiveTrigger, html::ParseError, models::Selector};
pub use switchy_async::runtime::Handle;

pub use hyperchad_transformer as transformer;

/// The media type of a view serialized for a native client (`serde` JSON).
///
/// A native client of a remote server sends it in `Accept`; servers built with
/// native-view support then answer with the view itself instead of HTML.
pub const NATIVE_VIEW_MEDIA_TYPE: &str = "application/vnd.hyperchad.view+json";

/// The response header that names, for a native client, the cookie whose value it
/// echoes in [`CSRF_TOKEN_HEADER`] on shared-state requests (the web client reads
/// it from the page's meta tags instead).
pub const NATIVE_CSRF_COOKIE_HEADER: &str = "x-hyperchad-csrf-cookie";

/// The response header that carries an app's breakpoints (its responsive triggers,
/// by name, as JSON) to a native client, which evaluates them against its window.
pub const NATIVE_TRIGGERS_HEADER: &str = "x-hyperchad-responsive-triggers";

/// The request header that carries the CSRF cookie's value on shared-state requests.
pub const CSRF_TOKEN_HEADER: &str = "x-hyperchad-csrf-token";

/// Whether request `headers` ask for [`NATIVE_VIEW_MEDIA_TYPE`].
#[must_use]
pub fn accepts_native_view(headers: &std::collections::BTreeMap<String, String>) -> bool {
    headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("accept") && value.contains(NATIVE_VIEW_MEDIA_TYPE)
    })
}

/// Events that can be emitted by a renderer
#[derive(Debug, Clone)]
pub enum RendererEvent {
    /// Event delivered only to subscribers in a matching renderer-defined scope.
    Scoped {
        /// Opaque scope identifier interpreted by the renderer backend.
        scope: String,
        /// Scoped renderer event payload.
        event: Box<Self>,
    },
    /// View content to render
    View(Box<View>),
    /// Canvas update event
    #[cfg(feature = "canvas")]
    CanvasUpdate(canvas::CanvasUpdate),
    /// Generic event with optional value
    Event {
        /// Event name
        name: String,
        /// Optional event value
        value: Option<String>,
    },
}

/// Response content that can be returned to the client
#[derive(Debug, Clone)]
pub enum Content {
    /// HTML view content
    View(Box<View>),
    /// JSON response content
    #[cfg(feature = "json")]
    Json(serde_json::Value),
    /// Raw response with custom content type
    Raw {
        /// Response data
        data: Bytes,
        /// HTTP content type
        content_type: String,
    },
}

impl Content {
    /// Create a `ContentBuilder`
    #[must_use]
    pub fn builder() -> ContentBuilder {
        ContentBuilder::default()
    }

    /// Create a `Content::View` from any type that can be converted to a `View`.
    ///
    /// # Errors
    ///
    /// * If the `view` fails to convert to a `View`
    pub fn try_view<T: TryInto<View>>(view: T) -> Result<Self, T::Error> {
        Ok(Self::View(Box::new(view.try_into()?)))
    }
}

/// Container with selector for targeted DOM replacement
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplaceContainer {
    /// CSS selector to target DOM element for replacement
    pub selector: Selector,
    /// Container content to replace the target with
    pub container: Container,
}

impl From<Container> for ReplaceContainer {
    fn from(container: Container) -> Self {
        Self {
            selector: container
                .str_id
                .as_ref()
                .map_or(Selector::SelfTarget, |id| Selector::Id(id.clone())),
            container,
        }
    }
}

impl From<Vec<Container>> for ReplaceContainer {
    fn from(container: Vec<Container>) -> Self {
        Self {
            selector: Selector::SelfTarget,
            container: container.into(),
        }
    }
}

/// Browser cookie same-site policy expressed without depending on an HTTP renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    /// Send only for same-site requests.
    Strict,
    /// Permit top-level safe cross-site navigation.
    Lax,
    /// Permit cross-site requests; secure transport is required.
    None,
}

/// Renderer-neutral response cookie mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseCookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value. An empty value with `max_age_seconds = Some(0)` expires a cookie.
    pub value: String,
    /// Cookie path.
    pub path: String,
    /// Optional maximum age in seconds.
    pub max_age_seconds: Option<i64>,
    /// Prevent client-side script access.
    pub http_only: bool,
    /// Restrict transport to HTTPS.
    pub secure: bool,
    /// Same-site request policy.
    pub same_site: SameSite,
}

impl ResponseCookie {
    /// Creates a secure, HTTP-only, strict same-site cookie scoped to `/`.
    #[must_use]
    pub fn secure(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            path: "/".to_string(),
            max_age_seconds: None,
            http_only: true,
            secure: true,
            same_site: SameSite::Strict,
        }
    }

    /// Creates an expired secure cookie mutation.
    #[must_use]
    pub fn expired(name: impl Into<String>) -> Self {
        Self {
            max_age_seconds: Some(0),
            ..Self::secure(name, "")
        }
    }
}

/// Renderer-neutral navigation requested after applying a response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseNavigation {
    /// Navigate within the current application.
    Internal(String),
    /// Navigate to an absolute HTTP(S) URL outside the application.
    External(String),
}

impl ResponseNavigation {
    /// Creates navigation to an application-local absolute path.
    ///
    /// # Errors
    ///
    /// * Returns [`ResponseNavigationError::InvalidInternalPath`] unless `location` starts with one
    ///   `/`, contains no control characters, and is not a scheme-relative URL.
    pub fn internal(location: impl Into<String>) -> Result<Self, ResponseNavigationError> {
        let location = location.into();
        if !location.starts_with('/')
            || location.starts_with("//")
            || location.chars().any(char::is_control)
        {
            return Err(ResponseNavigationError::InvalidInternalPath);
        }
        Ok(Self::Internal(location))
    }

    /// Creates navigation to an absolute HTTP(S) URL.
    ///
    /// # Errors
    ///
    /// * Returns [`ResponseNavigationError::InvalidExternalUrl`] unless `location` is an absolute
    ///   HTTP(S) URL without user information or control characters.
    pub fn external(location: impl Into<String>) -> Result<Self, ResponseNavigationError> {
        let location = location.into();
        let url =
            url::Url::parse(&location).map_err(|_| ResponseNavigationError::InvalidExternalUrl)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || location.chars().any(char::is_control)
        {
            return Err(ResponseNavigationError::InvalidExternalUrl);
        }
        Ok(Self::External(location))
    }

    /// Returns the navigation location.
    #[must_use]
    pub fn location(&self) -> &str {
        match self {
            Self::Internal(location) | Self::External(location) => location,
        }
    }

    /// Returns whether this navigation leaves the current application.
    #[must_use]
    pub const fn is_external(&self) -> bool {
        matches!(self, Self::External(_))
    }
}

/// Invalid renderer-neutral response navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResponseNavigationError {
    /// Application-local navigation must use one safe absolute path.
    #[error("internal navigation must use a safe application-local absolute path")]
    InvalidInternalPath,
    /// External navigation must use an absolute HTTP(S) URL without credentials.
    #[error("external navigation must use a safe absolute HTTP(S) URL")]
    InvalidExternalUrl,
}

/// Renderer-neutral HTTP response effects attached to a view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseMetadata {
    /// Cookies to append to the response.
    pub cookies: Vec<ResponseCookie>,
    /// Client navigation requested after applying the response.
    pub navigation: Option<ResponseNavigation>,
}

/// Start order of a navigation, from a shared [`NavigationClock`].
///
/// A renderer that commits a full page from a navigation drops a later-arriving
/// full page whose navigation started earlier, so the newest navigation wins
/// whichever path delivered it. Views without a primary still apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NavigationSequence(pub u64);

/// Shared, monotonic source of [`NavigationSequence`]s. Clones share one clock.
#[derive(Debug, Clone, Default)]
pub struct NavigationClock(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl NavigationClock {
    /// Stamp a navigation that starts now: later calls return larger sequences.
    #[must_use]
    pub fn begin(&self) -> NavigationSequence {
        NavigationSequence(
            self.0
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                .saturating_add(1),
        )
    }
}

/// Unified view structure - handles full pages, partials, and composite responses
#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct View {
    /// Primary content (swaps to triggering element)
    /// None = fragments-only response
    pub primary: Option<Container>,
    /// The primary is a synthetic envelope for sibling nodes, not an explicit container.
    /// Renderers splice its children when applying a targeted response.
    pub primary_is_fragment: bool,

    /// Additional containers to swap by ID
    /// Each container MUST have an `id` attribute
    /// Client finds DOM elements with matching IDs and swaps them
    pub fragments: Vec<ReplaceContainer>,

    /// Element selectors to delete from the DOM
    /// Client finds DOM elements with matching selectors and removes them
    pub delete_selectors: Vec<Selector>,

    /// Renderer-neutral response effects for web renderers.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub response: ResponseMetadata,

    /// When the navigation that produced this view started, if it came from one.
    /// `None` always applies. See [`NavigationSequence`].
    #[cfg_attr(feature = "serde", serde(skip))]
    pub sequence: Option<NavigationSequence>,

    /// Page title to show once this view applies (the document or window
    /// title). `None` leaves the current title unchanged.
    pub title: Option<String>,
}

impl View {
    /// Create a `ViewBuilder` for constructing a `View` with primary content, fragments, and delete selectors
    #[must_use]
    pub fn builder() -> ViewBuilder {
        ViewBuilder::default()
    }

    /// Set the page title shown once this view applies.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

/// Builder for constructing `View` instances
#[derive(Debug, Default)]
pub struct ViewBuilder {
    primary: Option<Container>,
    primary_is_fragment: bool,
    fragments: Vec<ReplaceContainer>,
    delete_selectors: Vec<Selector>,
    response: ResponseMetadata,
    title: Option<String>,
}

impl ViewBuilder {
    /// Set the primary view
    #[must_use]
    pub fn with_primary(mut self, view: impl Into<Container>) -> Self {
        self.primary = Some(view.into());
        self.primary_is_fragment = false;
        self
    }

    /// Set sibling primary nodes without introducing an explicit layout container.
    #[must_use]
    pub fn with_primary_fragment(mut self, nodes: Vec<Container>) -> Self {
        self.primary = Some(nodes.into());
        self.primary_is_fragment = true;
        self
    }

    /// Set the primary view
    pub fn primary(&mut self, view: impl Into<Container>) -> &mut Self {
        self.primary = Some(view.into());
        self.primary_is_fragment = false;
        self
    }

    /// Add a fragment container (must have an ID)
    #[must_use]
    pub fn with_fragment(mut self, container: impl Into<ReplaceContainer>) -> Self {
        self.fragments.push(container.into());
        self
    }

    /// Add a fragment container (must have an ID)
    pub fn fragment(&mut self, container: impl Into<ReplaceContainer>) -> &mut Self {
        self.fragments.push(container.into());
        self
    }

    /// Add multiple fragment containers
    #[must_use]
    pub fn with_fragments(
        mut self,
        containers: impl IntoIterator<Item = impl Into<ReplaceContainer>>,
    ) -> Self {
        self.fragments
            .extend(containers.into_iter().map(Into::into));
        self
    }

    /// Add multiple fragment containers
    pub fn fragments(
        &mut self,
        containers: impl IntoIterator<Item = impl Into<ReplaceContainer>>,
    ) -> &mut Self {
        self.fragments
            .extend(containers.into_iter().map(Into::into));
        self
    }

    /// Add a delete selector
    #[must_use]
    pub fn with_delete_selector(mut self, selector: impl Into<Selector>) -> Self {
        self.delete_selectors.push(selector.into());
        self
    }

    /// Add a delete selector
    pub fn delete_selector(&mut self, selector: impl Into<Selector>) -> &mut Self {
        self.delete_selectors.push(selector.into());
        self
    }

    /// Add multiple delete selectors
    #[must_use]
    pub fn with_delete_selectors(
        mut self,
        selectors: impl IntoIterator<Item = impl Into<Selector>>,
    ) -> Self {
        self.delete_selectors
            .extend(selectors.into_iter().map(Into::into));
        self
    }

    /// Add multiple delete selectors
    pub fn delete_selectors(
        &mut self,
        selectors: impl IntoIterator<Item = impl Into<Selector>>,
    ) -> &mut Self {
        self.delete_selectors
            .extend(selectors.into_iter().map(Into::into));
        self
    }

    /// Attach renderer-neutral response metadata.
    #[must_use]
    pub fn with_response(mut self, response: ResponseMetadata) -> Self {
        self.response = response;
        self
    }

    /// Attach renderer-neutral response metadata in place.
    pub fn response(&mut self, response: ResponseMetadata) -> &mut Self {
        self.response = response;
        self
    }

    /// Set the page title shown once the view applies.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the page title shown once the view applies, in place.
    pub fn title(&mut self, title: impl Into<String>) -> &mut Self {
        self.title = Some(title.into());
        self
    }

    /// Build the View
    #[must_use]
    pub fn build(self) -> View {
        View {
            primary: self.primary,
            primary_is_fragment: self.primary_is_fragment,
            fragments: self.fragments,
            delete_selectors: self.delete_selectors,
            response: self.response,
            sequence: None,
            title: self.title,
        }
    }
}

/// Builder for constructing `Content` instances
///
/// Provides a fluent interface for building `Content::View` responses with
/// primary content, fragments, and delete selectors. Automatically wraps
/// the resulting `View` in a `Content` variant when built.
#[derive(Debug, Default)]
pub struct ContentBuilder {
    builder: ViewBuilder,
}

impl ContentBuilder {
    /// Set the primary view
    #[must_use]
    pub fn with_primary(mut self, view: impl Into<Container>) -> Self {
        self.builder = self.builder.with_primary(view);
        self
    }

    /// Set sibling primary nodes without an explicit layout container.
    #[must_use]
    pub fn with_primary_fragment(mut self, nodes: Vec<Container>) -> Self {
        self.builder = self.builder.with_primary_fragment(nodes);
        self
    }

    /// Set the primary view
    pub fn primary(&mut self, view: impl Into<Container>) -> &mut Self {
        self.builder.primary(view);
        self
    }

    /// Add a fragment container (must have an ID)
    #[must_use]
    pub fn with_fragment(mut self, container: impl Into<ReplaceContainer>) -> Self {
        self.builder = self.builder.with_fragment(container);
        self
    }

    /// Add a fragment container (must have an ID)
    pub fn fragment(&mut self, container: impl Into<ReplaceContainer>) -> &mut Self {
        self.builder.fragment(container);
        self
    }

    /// Add multiple fragment containers
    #[must_use]
    pub fn with_fragments(
        mut self,
        containers: impl IntoIterator<Item = impl Into<ReplaceContainer>>,
    ) -> Self {
        self.builder = self.builder.with_fragments(containers);
        self
    }

    /// Add multiple fragment containers
    pub fn fragments(
        &mut self,
        containers: impl IntoIterator<Item = impl Into<ReplaceContainer>>,
    ) -> &mut Self {
        self.builder.fragments(containers);
        self
    }

    /// Add a delete selector
    #[must_use]
    pub fn with_delete_selector(mut self, selector: impl Into<Selector>) -> Self {
        self.builder = self.builder.with_delete_selector(selector);
        self
    }

    /// Add a delete selector
    pub fn delete_selector(&mut self, selector: impl Into<Selector>) -> &mut Self {
        self.builder.delete_selector(selector);
        self
    }

    /// Add multiple delete selectors
    #[must_use]
    pub fn with_delete_selectors(
        mut self,
        selectors: impl IntoIterator<Item = impl Into<Selector>>,
    ) -> Self {
        self.builder = self.builder.with_delete_selectors(selectors);
        self
    }

    /// Add multiple delete selectors
    pub fn delete_selectors(
        &mut self,
        selectors: impl IntoIterator<Item = impl Into<Selector>>,
    ) -> &mut Self {
        self.builder.delete_selectors(selectors);
        self
    }

    /// Attach renderer-neutral response metadata.
    #[must_use]
    pub fn with_response(mut self, response: ResponseMetadata) -> Self {
        self.builder = self.builder.with_response(response);
        self
    }

    /// Attach renderer-neutral response metadata in place.
    pub fn response(&mut self, response: ResponseMetadata) -> &mut Self {
        self.builder.response(response);
        self
    }

    /// Set the page title shown once the view applies.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.builder = self.builder.with_title(title);
        self
    }

    /// Set the page title shown once the view applies, in place.
    pub fn title(&mut self, title: impl Into<String>) -> &mut Self {
        self.builder.title(title);
        self
    }

    /// Build the Content
    #[must_use]
    pub fn build(self) -> Content {
        Content::View(Box::new(self.builder.build()))
    }
}

#[cfg(feature = "json")]
impl TryFrom<serde_json::Value> for Content {
    type Error = serde_json::Error;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        Ok(Self::Json(value))
    }
}

impl core::str::FromStr for Content {
    type Err = ParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

impl<'a> TryFrom<&'a str> for Content {
    type Error = ParseError;

    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        Ok(Self::Raw {
            data: value.as_bytes().to_vec().into(),
            content_type: "text/html".to_string(),
        })
    }
}

impl TryFrom<String> for Content {
    type Error = ParseError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.as_str().try_into()
    }
}

impl From<Container> for Content {
    fn from(value: Container) -> Self {
        Self::View(Box::new(View {
            primary: Some(value),
            ..View::default()
        }))
    }
}

impl From<Vec<Container>> for Content {
    fn from(value: Vec<Container>) -> Self {
        View::from(value).into()
    }
}

impl From<View> for Content {
    fn from(value: View) -> Self {
        Self::View(Box::new(value))
    }
}

impl core::str::FromStr for View {
    type Err = ParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.try_into()
    }
}

impl<'a> TryFrom<&'a str> for View {
    type Error = ParseError;

    fn try_from(value: &'a str) -> Result<Self, Self::Error> {
        Ok(Self {
            primary: Some(value.try_into()?),
            ..Self::default()
        })
    }
}

impl TryFrom<String> for View {
    type Error = ParseError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Ok(Self {
            primary: Some(value.try_into()?),
            ..Self::default()
        })
    }
}

impl From<Container> for View {
    fn from(value: Container) -> Self {
        Self {
            primary: Some(value),
            ..Self::default()
        }
    }
}

impl From<Vec<Container>> for View {
    fn from(value: Vec<Container>) -> Self {
        Self {
            primary: Some(value.into()),
            primary_is_fragment: true,
            ..Self::default()
        }
    }
}

/// Trait for running a renderer in a blocking manner
pub trait RenderRunner: Send + Sync {
    /// # Errors
    ///
    /// * If the renderer fails to run
    fn run(&mut self) -> Result<(), Box<dyn std::error::Error + Send + 'static>>;
}

/// Trait for converting a value into a `RenderRunner`
pub trait ToRenderRunner {
    /// # Errors
    ///
    /// * If failed to convert the value to a `RenderRunner`
    fn to_runner(
        self,
        handle: Handle,
    ) -> Result<Box<dyn RenderRunner>, Box<dyn std::error::Error + Send>>;
}

/// Trait for async renderer implementations
#[async_trait]
pub trait Renderer: ToRenderRunner + Send + Sync {
    /// Initialize the renderer with window dimensions and metadata.
    ///
    /// # Errors
    ///
    /// * If the `Renderer` implementation fails to start
    #[allow(clippy::too_many_arguments)]
    async fn init(
        &mut self,
        width: f32,
        height: f32,
        x: Option<i32>,
        y: Option<i32>,
        background: Option<Color>,
        title: Option<&str>,
        description: Option<&str>,
        viewport: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>>;

    /// Register a responsive trigger for media queries and breakpoint handling.
    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger);

    /// Give elements the app's default styles. Without any, the renderer keeps
    /// its target's native look (see [`ElementDefaults`]).
    fn set_element_defaults(&mut self, defaults: ElementDefaults);

    /// Sets the value the UI state `key` starts with (see
    /// `ActionType::UiState`), before any action changes it.
    fn set_initial_ui_state(&mut self, _key: String, _value: String) {}

    /// Emit a custom event to the renderer's event system.
    ///
    /// # Errors
    ///
    /// * If the `Renderer` implementation fails to emit the event
    async fn emit_event(
        &self,
        event_name: String,
        event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>>;

    /// Render a view to the output display.
    ///
    /// # Errors
    ///
    /// * If the `Renderer` implementation fails to render the view
    async fn render(&self, view: View) -> Result<(), Box<dyn std::error::Error + Send + 'static>>;

    /// Render a view only to subscribers in a renderer-defined scope.
    ///
    /// The default implementation ignores the scope and renders normally. Renderers with scoped
    /// transports should override this method.
    ///
    /// # Errors
    ///
    /// * If the `Renderer` implementation fails to render the view
    async fn render_scoped(
        &self,
        _scope: String,
        view: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.render(view).await
    }

    /// Render a canvas update with drawing operations.
    ///
    /// # Errors
    ///
    /// * If the `Renderer` implementation fails to render the canvas update
    ///
    /// # Panics
    ///
    /// * Always panics in the default implementation because canvas rendering is not implemented
    #[cfg(feature = "canvas")]
    async fn render_canvas(
        &self,
        update: canvas::CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        unimplemented!("Unable to render canvas update={update:?}")
    }
}

/// Trait for rendering HTML elements with hyperchad transformations
#[cfg(feature = "html")]
pub trait HtmlTagRenderer {
    /// Add a responsive trigger for media queries
    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger);

    /// The breakpoints registered with [`Self::add_responsive_trigger`], by name.
    fn responsive_triggers(&self) -> std::collections::BTreeMap<String, ResponsiveTrigger> {
        std::collections::BTreeMap::new()
    }

    /// Give elements the app's default styles (see [`Renderer::set_element_defaults`])
    fn set_element_defaults(&mut self, defaults: ElementDefaults);

    /// Sets the value a UI state starts with (see [`Renderer::set_initial_ui_state`])
    fn set_initial_ui_state(&mut self, _key: String, _value: String) {}

    /// Render element attributes to HTML output.
    ///
    /// # Errors
    ///
    /// * If the `HtmlTagRenderer` fails to write the element attributes
    fn element_attrs_to_html(
        &self,
        f: &mut dyn std::io::Write,
        container: &Container,
        is_flex_child: bool,
    ) -> Result<(), std::io::Error>;

    /// Render reactive media query conditions to CSS output.
    ///
    /// # Errors
    ///
    /// * If the `HtmlTagRenderer` fails to write the css media-queries
    fn reactive_conditions_to_css(
        &self,
        _f: &mut dyn std::io::Write,
        _container: &Container,
    ) -> Result<(), std::io::Error> {
        Ok(())
    }

    /// Generate partial HTML for a container without full page structure.
    fn partial_html(
        &self,
        headers: &std::collections::BTreeMap<String, String>,
        container: &Container,
        content: String,
        viewport: Option<&str>,
        background: Option<Color>,
    ) -> String;

    /// Generate complete HTML document with full page structure and metadata.
    #[allow(clippy::too_many_arguments)]
    fn root_html(
        &self,
        headers: &std::collections::BTreeMap<String, String>,
        container: &Container,
        content: String,
        viewport: Option<&str>,
        background: Option<Color>,
        title: Option<&str>,
        description: Option<&str>,
        css_urls: &[String],
        css_paths: &[String],
        inline_css: &[String],
    ) -> String;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(feature = "serde", feature = "json"))]
    #[test]
    fn a_view_survives_serialization_for_a_remote_client() {
        use hyperchad_transformer::{ConfigOverride, OverrideCondition, OverrideItem};

        let mut primary: Container = r##"<div id="page" sx-padding="12" sx-background="#ff0000" hx-get="/next" hx-trigger="click"><span sx-color="#00ff00">hello</span></div>"##
            .parse()
            .unwrap();
        primary.children[0].overrides.push(ConfigOverride {
            condition: OverrideCondition::All(vec![
                OverrideCondition::ResponsiveTarget {
                    name: "narrow".into(),
                },
                OverrideCondition::UiState {
                    key: "drawer".into(),
                    value: "open".into(),
                },
            ]),
            overrides: vec![OverrideItem::Hidden(true)],
            default: Some(OverrideItem::Hidden(false)),
        });
        let view = View {
            primary: Some(primary),
            fragments: vec![ReplaceContainer {
                selector: Selector::Id("status".into()),
                container: Container {
                    str_id: Some("status".into()),
                    ..Container::default()
                },
            }],
            delete_selectors: vec![Selector::Id("old".into())],
            title: Some("Words".into()),
            ..View::default()
        };
        let json = serde_json::to_string(&view).unwrap();
        let decoded: View = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.primary, view.primary);
        assert_eq!(decoded.fragments.len(), 1);
        assert_eq!(decoded.fragments[0].selector, view.fragments[0].selector);
        assert_eq!(decoded.fragments[0].container, view.fragments[0].container);
        assert_eq!(decoded.delete_selectors, view.delete_selectors);
        assert_eq!(decoded.title, view.title);
    }

    #[test_log::test]
    fn views_carry_an_optional_title_through_every_builder() {
        assert_eq!(View::default().title, None);
        assert_eq!(View::from(Container::default()).title, None);
        assert_eq!(
            View::builder()
                .with_title("Albums")
                .build()
                .title
                .as_deref(),
            Some("Albums")
        );
        let mut builder = View::builder();
        builder.title("Artists");
        assert_eq!(builder.build().title.as_deref(), Some("Artists"));
        assert_eq!(
            View::from(Container::default())
                .with_title("Home")
                .title
                .as_deref(),
            Some("Home")
        );
        let Content::View(view) = Content::builder().with_title("Settings").build() else {
            panic!("expected a view");
        };
        assert_eq!(view.title.as_deref(), Some("Settings"));
    }

    #[test_log::test]
    fn navigation_clocks_order_navigations_across_clones() {
        let clock = NavigationClock::default();
        let shared = clock.clone();
        let first = clock.begin();
        let second = shared.begin();
        assert!(first < second);
        assert!(second < clock.begin());
        assert!(NavigationClock::default().begin() < second);
    }

    #[test_log::test]
    fn test_replace_container_from_container_with_id() {
        let container = Container {
            str_id: Some("test-id".to_string()),
            ..Default::default()
        };

        let replace = ReplaceContainer::from(container.clone());

        assert_eq!(replace.selector, Selector::Id("test-id".to_string()));
        assert_eq!(replace.container.str_id, container.str_id);
    }

    #[test_log::test]
    fn test_replace_container_from_container_without_id() {
        let container = Container {
            str_id: None,
            ..Default::default()
        };

        let replace = ReplaceContainer::from(container);

        assert_eq!(replace.selector, Selector::SelfTarget);
    }

    #[test_log::test]
    fn test_replace_container_from_vec_containers() {
        let containers = vec![
            Container {
                str_id: Some("first".to_string()),
                ..Default::default()
            },
            Container {
                str_id: Some("second".to_string()),
                ..Default::default()
            },
        ];

        let replace = ReplaceContainer::from(containers);

        assert_eq!(replace.selector, Selector::SelfTarget);
        assert_eq!(replace.container.children.len(), 2);
    }

    #[test]
    fn primary_fragment_provenance_survives_content_and_builder_conversions() {
        let nodes = vec![Container::default(), Container::default()];
        assert!(View::from(nodes.clone()).primary_is_fragment);
        let Content::View(view) = Content::from(nodes.clone()) else {
            panic!("expected view")
        };
        assert!(view.primary_is_fragment);
        assert_eq!(view.primary.unwrap().children, nodes);
        assert!(
            View::builder()
                .with_primary_fragment(nodes.clone())
                .build()
                .primary_is_fragment
        );
        assert!(
            !View::builder()
                .with_primary_fragment(nodes.clone())
                .with_primary(Container::from(nodes.clone()))
                .build()
                .primary_is_fragment
        );
        let mut builder = View::builder().with_primary_fragment(nodes.clone());
        builder.primary(Container::default());
        assert!(!builder.build().primary_is_fragment);
        let Content::View(view) = Content::builder()
            .with_primary_fragment(nodes.clone())
            .build()
        else {
            panic!("expected view")
        };
        assert!(view.primary_is_fragment);
        let Content::View(view) = Content::from(Container::from(nodes)) else {
            panic!("expected view")
        };
        assert!(!view.primary_is_fragment);
        assert!(!View::default().primary_is_fragment);
    }

    #[test]
    #[allow(clippy::similar_names)]
    fn awaited_vector_response_conversion_retains_fragment_provenance() {
        // Mirrors the router's await-then-TryInto<Content> conversion without a
        // runtime: this response is immediately ready and needs no I/O driver.
        let response = async { vec![Container::default(), Container::default()] };
        let mut response = std::pin::pin!(response);
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let std::task::Poll::Ready(nodes) =
            std::future::Future::poll(response.as_mut(), &mut context)
        else {
            panic!("immediate response must be ready")
        };
        let content: Content = nodes.into();
        let Content::View(view) = content else {
            panic!("expected view")
        };
        assert!(view.primary_is_fragment);
        assert_eq!(view.primary.unwrap().children.len(), 2);
    }

    #[test_log::test]
    fn test_view_builder_with_primary() {
        let container = Container::default();
        let view = View::builder().with_primary(container).build();

        assert!(view.primary.is_some());
        assert!(view.fragments.is_empty());
        assert_eq!(view.delete_selectors, [] as [Selector; 0]);
    }

    #[test_log::test]
    fn test_view_builder_with_fragments() {
        let fragment1 = Container {
            str_id: Some("frag1".to_string()),
            ..Default::default()
        };
        let fragment2 = Container {
            str_id: Some("frag2".to_string()),
            ..Default::default()
        };

        let view = View::builder()
            .with_fragment(fragment1)
            .with_fragment(fragment2)
            .build();

        assert!(view.primary.is_none());
        assert_eq!(view.fragments.len(), 2);
    }

    #[test_log::test]
    fn test_view_builder_with_delete_selectors() {
        let view = View::builder()
            .with_delete_selector(Selector::Id("remove-me".to_string()))
            .with_delete_selector(Selector::Class("hidden".to_string()))
            .build();

        assert_eq!(view.delete_selectors.len(), 2);
    }

    #[test_log::test]
    fn test_view_builder_mutable_methods() {
        let mut builder = View::builder();
        builder
            .primary(Container::default())
            .fragment(Container {
                str_id: Some("test".to_string()),
                ..Default::default()
            })
            .delete_selector(Selector::Id("del".to_string()));

        let view = builder.build();

        assert!(view.primary.is_some());
        assert_eq!(view.fragments.len(), 1);
        assert_eq!(view.delete_selectors.len(), 1);
    }

    #[test_log::test]
    fn test_content_builder_creates_view_content() {
        let container = Container::default();
        let content = Content::builder().with_primary(container).build();

        match content {
            Content::View(view) => {
                assert!(view.primary.is_some());
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_from_container() {
        let container = Container::default();
        let content: Content = container.into();

        match content {
            Content::View(view) => {
                assert!(view.primary.is_some());
                assert!(view.fragments.is_empty());
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_from_vec_containers() {
        let containers = vec![Container::default(), Container::default()];
        let content: Content = containers.into();

        match content {
            Content::View(view) => {
                assert!(view.primary.is_some());
                if let Some(primary) = &view.primary {
                    assert_eq!(primary.children.len(), 2);
                }
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_from_view() {
        let view = View::builder().with_primary(Container::default()).build();
        let content: Content = view.into();

        match content {
            Content::View(boxed_view) => {
                assert!(boxed_view.primary.is_some());
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_try_from_str() {
        let html = "<div>test</div>";
        let content = Content::try_from(html);

        assert!(content.is_ok());
        match content.unwrap() {
            Content::Raw { data, content_type } => {
                assert_eq!(data.as_ref(), html.as_bytes());
                assert_eq!(content_type, "text/html");
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected Raw, got Json"),
            Content::View(_) => panic!("Expected Raw, got View"),
        }
    }

    #[test_log::test]
    fn test_content_try_from_string() {
        let html = String::from("<div>test</div>");
        let content = Content::try_from(html);

        assert!(content.is_ok());
    }

    #[test_log::test]
    fn test_view_from_container() {
        let container = Container::default();
        let view: View = container.into();

        assert!(view.primary.is_some());
        assert!(view.fragments.is_empty());
        assert_eq!(view.delete_selectors, [] as [Selector; 0]);
    }

    #[test_log::test]
    fn test_view_from_vec_containers() {
        let containers = vec![Container::default(), Container::default()];
        let view: View = containers.into();

        assert!(view.primary.is_some());
        if let Some(primary) = &view.primary {
            assert_eq!(primary.children.len(), 2);
        }
    }

    #[test_log::test]
    fn test_view_builder_with_fragments_batch() {
        let fragments = vec![
            Container {
                str_id: Some("frag1".to_string()),
                ..Default::default()
            },
            Container {
                str_id: Some("frag2".to_string()),
                ..Default::default()
            },
            Container {
                str_id: Some("frag3".to_string()),
                ..Default::default()
            },
        ];

        let view = View::builder().with_fragments(fragments).build();

        assert_eq!(view.fragments.len(), 3);
    }

    #[test_log::test]
    fn test_view_builder_fragments_mutable_batch() {
        let fragments = vec![
            Container {
                str_id: Some("a".to_string()),
                ..Default::default()
            },
            Container {
                str_id: Some("b".to_string()),
                ..Default::default()
            },
        ];

        let mut builder = View::builder();
        builder.fragments(fragments);
        let view = builder.build();

        assert_eq!(view.fragments.len(), 2);
    }

    #[test_log::test]
    fn test_view_builder_with_delete_selectors_batch() {
        let selectors = vec![
            Selector::Id("del1".to_string()),
            Selector::Class("del2".to_string()),
            Selector::SelfTarget,
        ];

        let view = View::builder().with_delete_selectors(selectors).build();

        assert_eq!(view.delete_selectors.len(), 3);
    }

    #[test_log::test]
    fn test_view_builder_delete_selectors_mutable_batch() {
        let selectors = vec![Selector::Id("x".to_string()), Selector::Id("y".to_string())];

        let mut builder = View::builder();
        builder.delete_selectors(selectors);
        let view = builder.build();

        assert_eq!(view.delete_selectors.len(), 2);
    }

    #[test_log::test]
    fn test_content_builder_mutable_fragment() {
        let mut builder = Content::builder();
        builder.fragment(Container {
            str_id: Some("frag".to_string()),
            ..Default::default()
        });
        let content = builder.build();

        match content {
            Content::View(view) => {
                assert_eq!(view.fragments.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_builder_mutable_delete_selector() {
        let mut builder = Content::builder();
        builder.delete_selector(Selector::Id("remove".to_string()));
        let content = builder.build();

        match content {
            Content::View(view) => {
                assert_eq!(view.delete_selectors.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_builder_with_fragments_batch() {
        let fragments = vec![
            Container {
                str_id: Some("f1".to_string()),
                ..Default::default()
            },
            Container {
                str_id: Some("f2".to_string()),
                ..Default::default()
            },
        ];

        let content = Content::builder().with_fragments(fragments).build();

        match content {
            Content::View(view) => {
                assert_eq!(view.fragments.len(), 2);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_builder_fragments_mutable_batch() {
        let fragments = vec![Container {
            str_id: Some("test".to_string()),
            ..Default::default()
        }];

        let mut builder = Content::builder();
        builder.fragments(fragments);
        let content = builder.build();

        match content {
            Content::View(view) => {
                assert_eq!(view.fragments.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_builder_with_delete_selectors_batch() {
        let selectors = vec![
            Selector::Id("a".to_string()),
            Selector::Class("b".to_string()),
        ];

        let content = Content::builder().with_delete_selectors(selectors).build();

        match content {
            Content::View(view) => {
                assert_eq!(view.delete_selectors.len(), 2);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_builder_delete_selectors_mutable_batch() {
        let selectors = vec![Selector::SelfTarget];

        let mut builder = Content::builder();
        builder.delete_selectors(selectors);
        let content = builder.build();

        match content {
            Content::View(view) => {
                assert_eq!(view.delete_selectors.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_try_view_with_container() {
        let container = Container::default();
        let content = Content::try_view(container);

        assert!(content.is_ok());
        match content.unwrap() {
            Content::View(view) => {
                assert!(view.primary.is_some());
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_content_try_view_with_view() {
        let view = View::builder()
            .with_primary(Container::default())
            .with_fragment(Container {
                str_id: Some("frag".to_string()),
                ..Default::default()
            })
            .build();

        let content = Content::try_view(view);

        assert!(content.is_ok());
        match content.unwrap() {
            Content::View(boxed_view) => {
                assert!(boxed_view.primary.is_some());
                assert_eq!(boxed_view.fragments.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn test_view_try_from_valid_html_str() {
        let html = "<div>Hello</div>";
        let view = View::try_from(html);

        assert!(view.is_ok());
        let view = view.unwrap();
        assert!(view.primary.is_some());
        assert!(view.fragments.is_empty());
        assert_eq!(view.delete_selectors, [] as [Selector; 0]);
    }

    #[test_log::test]
    fn test_view_try_from_valid_html_string() {
        let html = String::from("<span>World</span>");
        let view = View::try_from(html);

        assert!(view.is_ok());
        let view = view.unwrap();
        assert!(view.primary.is_some());
    }

    #[test_log::test]
    fn test_view_builder_combined_operations() {
        let view = View::builder()
            .with_primary(Container::default())
            .with_fragment(Container {
                str_id: Some("frag1".to_string()),
                ..Default::default()
            })
            .with_fragments(vec![Container {
                str_id: Some("frag2".to_string()),
                ..Default::default()
            }])
            .with_delete_selector(Selector::Id("del1".to_string()))
            .with_delete_selectors(vec![Selector::Class("del2".to_string())])
            .build();

        assert!(view.primary.is_some());
        assert_eq!(view.fragments.len(), 2);
        assert_eq!(view.delete_selectors.len(), 2);
    }

    #[test_log::test]
    fn test_content_builder_combined_operations() {
        let content = Content::builder()
            .with_primary(Container::default())
            .with_fragment(Container {
                str_id: Some("f1".to_string()),
                ..Default::default()
            })
            .with_delete_selector(Selector::Id("d1".to_string()))
            .build();

        match content {
            Content::View(view) => {
                assert!(view.primary.is_some());
                assert_eq!(view.fragments.len(), 1);
                assert_eq!(view.delete_selectors.len(), 1);
            }
            #[cfg(feature = "json")]
            Content::Json(_) => panic!("Expected View, got Json"),
            Content::Raw { .. } => panic!("Expected View, got Raw"),
        }
    }

    #[test_log::test]
    fn response_navigation_validates_internal_and_external_targets() {
        let internal = ResponseNavigation::internal("/games/one?tab=history")
            .expect("safe application path is accepted");
        assert_eq!(internal.location(), "/games/one?tab=history");
        assert!(!internal.is_external());
        assert!(ResponseNavigation::internal("//attacker.example").is_err());
        assert!(ResponseNavigation::internal("relative").is_err());

        let external = ResponseNavigation::external(
            "https://accounts.google.com/o/oauth2/v2/auth?client_id=test",
        )
        .expect("safe HTTPS URL is accepted");
        assert!(external.is_external());
        assert!(ResponseNavigation::external("javascript:alert(1)").is_err());
        assert!(ResponseNavigation::external("https://user:secret@example.com").is_err());
    }

    #[test_log::test]
    fn test_replace_container_selector_types() {
        // Test with various selector types via ReplaceContainer
        let container_with_id = Container {
            str_id: Some("my-id".to_string()),
            ..Default::default()
        };
        let replace = ReplaceContainer::from(container_with_id);
        assert!(matches!(replace.selector, Selector::Id(_)));

        let container_no_id = Container {
            str_id: None,
            ..Default::default()
        };
        let replace = ReplaceContainer::from(container_no_id);
        assert!(matches!(replace.selector, Selector::SelfTarget));
    }
}
