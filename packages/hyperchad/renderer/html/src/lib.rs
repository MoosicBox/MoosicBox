//! HTML renderer for `HyperChad` UI framework.
//!
//! This crate provides HTML rendering capabilities for `HyperChad` applications,
//! converting `HyperChad` containers into HTML elements with CSS styling. It supports
//! responsive design through media queries and can integrate with various web frameworks.
//!
//! # Features
//!
//! * HTML rendering with CSS styling and responsive design
//! * Support for multiple backend integrations (Actix, Lambda, custom web servers)
//! * Static asset routing
//! * Extensible renderer with custom event handling
//! * Canvas rendering support
//!
//! # Example
//!
//! ```rust
//! use hyperchad_renderer_html::{DefaultHtmlTagRenderer, HtmlRenderer};
//! use hyperchad_renderer_html::stub::StubApp;
//!
//! let tag_renderer = DefaultHtmlTagRenderer::default();
//! let app = StubApp::new(tag_renderer);
//! let renderer = HtmlRenderer::new(app);
//! ```
//!
//! # Feature Flags
//!
//! * `actix` - Enables Actix web framework integration
//! * `lambda` - Enables AWS Lambda integration
//! * `web-server` - Enables custom web server support
//! * `assets` - Enables static asset routing
//! * `extend` - Enables renderer extension capabilities
//! * `sse` - Enables server-sent events support (requires `actix`)

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{collections::BTreeMap, io::Write};

use async_trait::async_trait;
use flume::Receiver;
use html::{
    color_to_css_string, css_for_style_element, element_classes_to_html, element_style_to_html,
    number_to_html_string, write_attr, write_css_attr_important,
};
use hyperchad_renderer::{
    Color, Handle, HtmlTagRenderer, RenderRunner, Renderer, ToRenderRunner, View,
    canvas::CanvasUpdate,
};
use hyperchad_router::Container;
use hyperchad_transformer::{
    OverrideCondition, OverrideItem, ResponsiveTrigger,
    models::{
        AlignItems, LayoutDirection, OverflowWrap, TextAlign, TextOverflow, UserSelect, Visibility,
        WhiteSpace,
    },
};
use maud::{DOCTYPE, PreEscaped, html};

#[cfg(feature = "actix")]
pub use actix::router_to_actix;

#[cfg(feature = "lambda")]
pub use lambda::router_to_lambda;

#[cfg(feature = "web-server")]
pub use web_server::router_to_web_server;

pub mod html;
pub mod stub;

#[cfg(feature = "actix")]
pub mod actix;

#[cfg(feature = "lambda")]
pub mod lambda;

#[cfg(feature = "web-server")]
pub mod web_server;

#[cfg(feature = "extend")]
pub mod extend;

/// Response header carrying a view's page title.
///
/// Clients that swap a response into the page, instead of loading a document
/// with its `<title>`, set the title from it. The value is
/// [`encode_title_header`]: `decodeURIComponent` reverses it.
pub const TITLE_HEADER: &str = "X-HyperChad-Title";

/// Percent-encodes a page title for [`TITLE_HEADER`], since header values
/// must be visible ASCII. Leaves exactly what `encodeURIComponent` leaves.
#[must_use]
pub fn encode_title_header(title: &str) -> String {
    use std::fmt::Write as _;

    let mut encoded = String::with_capacity(title.len());
    for byte in title.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// The root attribute that holds the UI state `key`: `data-hc-state-` and
/// the key, lowercase, with anything but letters and digits as `-`.
#[must_use]
pub fn ui_state_attr(key: &str) -> String {
    let key = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>();
    format!("data-hc-state-{key}")
}

/// The key an element without an id carries in `data-hc-o` so its override
/// rules can select it: unique within one render, which writes the element
/// and its rules from the same container.
fn override_key(container: &Container) -> String {
    format!("{:x}", core::ptr::from_ref(container).addr())
}

/// `value` with every character that `plain` doesn't accept as a CSS escape,
/// which is safe in a style element too.
fn css_escape(value: &str, plain: impl Fn(usize, char) -> bool) -> String {
    use std::fmt::Write as _;

    let mut escaped = String::with_capacity(value.len());
    for (i, c) in value.char_indices() {
        if plain(i, c) {
            escaped.push(c);
        } else {
            let _ = write!(escaped, "\\{:x} ", u32::from(c));
        }
    }
    escaped
}

/// `value` as a double-quoted CSS string.
fn css_string(value: &str) -> String {
    let value = css_escape(value, |_, c| {
        !matches!(c, '"' | '\\' | '<') && !c.is_ascii_control()
    });
    format!("\"{value}\"")
}

/// `value` as a CSS identifier, such as an ID in a selector.
fn css_ident(value: &str) -> String {
    // An identifier can't start with a digit, or a dash and a digit
    let start = usize::from(value.starts_with('-'));
    css_escape(value, |i, c| {
        !c.is_ascii()
            || c.is_ascii_alphabetic()
            || matches!(c, '-' | '_')
            || (i > start && c.is_ascii_digit())
    })
}

/// The CSS selector of `container`'s override rules: its id, or else its
/// `data-hc-o` key (see `override_key`).
fn override_selector(container: &Container) -> String {
    container.str_id.as_ref().map_or_else(
        || format!("[data-hc-o=\"{}\"]", override_key(container)),
        |id| format!("#{}", css_ident(id)),
    )
}

/// Default implementation of HTML tag rendering with responsive trigger support.
///
/// This renderer converts hyperchad containers into HTML elements with CSS styling
/// and supports responsive design through media queries.
#[derive(Debug, Default, Clone)]
pub struct DefaultHtmlTagRenderer {
    /// Map of responsive trigger names to their trigger conditions.
    pub responsive_triggers: BTreeMap<String, ResponsiveTrigger>,
    /// The app's element defaults, written into each page's base styles.
    pub element_defaults: hyperchad_renderer::ElementDefaults,
    /// The values the UI states start with, set on each page's root.
    pub ui_state: BTreeMap<String, String>,
}

impl DefaultHtmlTagRenderer {
    /// Splits `condition` into the breakpoints and UI states that all must
    /// hold. Returns `false` if it names a breakpoint that isn't registered,
    /// which never matches.
    fn condition_parts<'a>(
        &'a self,
        condition: &'a OverrideCondition,
        triggers: &mut Vec<&'a ResponsiveTrigger>,
        ui_states: &mut Vec<(&'a str, &'a str)>,
    ) -> bool {
        match condition {
            OverrideCondition::ResponsiveTarget { name } => {
                self.responsive_triggers.get(name).is_some_and(|trigger| {
                    triggers.push(trigger);
                    true
                })
            }
            OverrideCondition::UiState { key, value } => {
                ui_states.push((key, value));
                true
            }
            OverrideCondition::All(conditions) => conditions
                .iter()
                .all(|condition| self.condition_parts(condition, triggers, ui_states)),
        }
    }

    /// Adds a responsive trigger and returns the modified renderer.
    ///
    /// Responsive triggers define media query conditions that can be referenced
    /// by containers to apply responsive overrides.
    #[must_use]
    pub fn with_responsive_trigger(
        mut self,
        name: impl Into<String>,
        trigger: ResponsiveTrigger,
    ) -> Self {
        self.add_responsive_trigger(name.into(), trigger);
        self
    }
}

impl HtmlTagRenderer for DefaultHtmlTagRenderer {
    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
        self.responsive_triggers.insert(name, trigger);
    }

    fn responsive_triggers(&self) -> BTreeMap<String, ResponsiveTrigger> {
        self.responsive_triggers.clone()
    }

    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.element_defaults = defaults;
    }

    fn set_initial_ui_state(&mut self, key: String, value: String) {
        self.ui_state.insert(key, value);
    }

    /// Writes HTML element attributes for a container to the output.
    ///
    /// Generates HTML attributes including ID, styling, classes, and data attributes
    /// for the given container element.
    ///
    /// # Errors
    ///
    /// * If the `HtmlTagRenderer` fails to write the element attributes
    fn element_attrs_to_html(
        &self,
        f: &mut dyn Write,
        container: &Container,
        is_flex_child: bool,
    ) -> Result<(), std::io::Error> {
        if let Some(id) = &container.str_id {
            write_attr(f, b"id", id.as_bytes())?;
        } else if !container.overrides.is_empty() {
            // The handle its override rules select it by (see `override_key`)
            f.write_all(b" data-hc-o=\"")?;
            f.write_all(override_key(container).as_bytes())?;
            f.write_all(b"\"")?;
        }

        // What showing a hidden element restores: its style says only
        // `display:none`, which hides the flex or grid layout it has when shown
        if container.hidden == Some(true) {
            if crate::html::is_grid_container(container) {
                f.write_all(b" data-hc-display=\"grid\"")?;
            } else if container.is_flex_container() {
                f.write_all(b" data-hc-display=\"flex\"")?;
            }
        }

        element_style_to_html(f, container, is_flex_child)?;
        element_classes_to_html(f, container)?;

        for (key, value) in &container.data {
            write_attr(f, format!("data-{key}").as_bytes(), value.as_bytes())?;
        }

        Ok(())
    }

    /// Writes CSS media queries for responsive conditions to the output.
    ///
    /// Generates CSS `@media` rules based on responsive triggers configured in the
    /// renderer, applying responsive overrides to container styles.
    ///
    /// # Errors
    ///
    /// * If the `HtmlTagRenderer` fails to write the css media-queries
    #[allow(clippy::too_many_lines)]
    fn reactive_conditions_to_css(
        &self,
        f: &mut dyn Write,
        container: &Container,
    ) -> Result<(), std::io::Error> {
        f.write_all(b"<style>")?;

        for (container, config) in container.iter_overrides(true) {
            let mut triggers = Vec::new();
            let mut ui_states = Vec::new();
            if !self.condition_parts(&config.condition, &mut triggers, &mut ui_states) {
                continue;
            }

            if !triggers.is_empty() {
                f.write_all(b"@media")?;
                for (i, trigger) in triggers.iter().enumerate() {
                    if i > 0 {
                        f.write_all(b" and ")?;
                    }
                    let (feature, number) = match trigger {
                        ResponsiveTrigger::MaxWidth(number) => ("max-width", number),
                        ResponsiveTrigger::MaxHeight(number) => ("max-height", number),
                    };
                    f.write_all(b"(")?;
                    f.write_all(feature.as_bytes())?;
                    f.write_all(b":")?;
                    f.write_all(number_to_html_string(number, true).as_bytes())?;
                    f.write_all(b")")?;
                }
                f.write_all(b"{")?;
            }

            // A UI state is an attribute of the root, which the client keeps
            // set to the state's value
            for (key, value) in &ui_states {
                f.write_all(b"html[")?;
                f.write_all(ui_state_attr(key).as_bytes())?;
                f.write_all(b"=")?;
                f.write_all(css_string(value).as_bytes())?;
                f.write_all(b"] ")?;
            }
            f.write_all(override_selector(container).as_bytes())?;
            f.write_all(b"{")?;

            for o in &config.overrides {
                match o {
                    OverrideItem::Direction(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                LayoutDirection::Row => b"row",
                                LayoutDirection::Column => b"column",
                            },
                        )?;
                    }
                    OverrideItem::Visibility(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                Visibility::Visible => b"visible",
                                Visibility::Hidden => b"hidden",
                            },
                        )?;
                    }
                    OverrideItem::UserSelect(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                UserSelect::Auto => b"auto",
                                UserSelect::None => b"none",
                                UserSelect::Text => b"text",
                                UserSelect::All => b"all",
                            },
                        )?;
                    }
                    OverrideItem::OverflowWrap(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                OverflowWrap::Normal => b"normal",
                                OverflowWrap::BreakWord => b"break-word",
                                OverflowWrap::Anywhere => b"anywhere",
                            },
                        )?;
                    }
                    OverrideItem::TextOverflow(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                TextOverflow::Clip => b"clip",
                                TextOverflow::Ellipsis => b"ellipsis",
                            },
                        )?;
                    }
                    OverrideItem::Hidden(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            // Shown, it keeps the flex or grid layout it has
                            // (`initial` would make it inline)
                            if *x {
                                b"none"
                            } else if crate::html::is_grid_container(container) {
                                b"grid"
                            } else if container.is_flex_container() {
                                b"flex"
                            } else {
                                b"revert"
                            },
                        )?;
                    }
                    OverrideItem::AlignItems(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                AlignItems::Start => b"start",
                                AlignItems::Center => b"center",
                                AlignItems::End => b"end",
                            },
                        )?;
                    }
                    OverrideItem::TextAlign(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                TextAlign::Start => b"start",
                                TextAlign::Center => b"center",
                                TextAlign::End => b"end",
                                TextAlign::Justify => b"justify",
                            },
                        )?;
                    }
                    OverrideItem::WhiteSpace(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                WhiteSpace::Normal => b"normal",
                                WhiteSpace::Preserve => b"pre",
                                WhiteSpace::PreserveWrap => b"pre-wrap",
                            },
                        )?;
                    }
                    OverrideItem::MarginLeft(x)
                    | OverrideItem::MarginRight(x)
                    | OverrideItem::MarginTop(x)
                    | OverrideItem::MarginBottom(x)
                    | OverrideItem::Width(x)
                    | OverrideItem::MinWidth(x)
                    | OverrideItem::MaxWidth(x)
                    | OverrideItem::Height(x)
                    | OverrideItem::MinHeight(x)
                    | OverrideItem::MaxHeight(x)
                    | OverrideItem::Left(x)
                    | OverrideItem::Right(x)
                    | OverrideItem::Top(x)
                    | OverrideItem::Bottom(x)
                    | OverrideItem::ColumnGap(x)
                    | OverrideItem::RowGap(x)
                    | OverrideItem::BorderTopLeftRadius(x)
                    | OverrideItem::BorderTopRightRadius(x)
                    | OverrideItem::BorderBottomLeftRadius(x)
                    | OverrideItem::BorderBottomRightRadius(x)
                    | OverrideItem::PaddingLeft(x)
                    | OverrideItem::PaddingRight(x)
                    | OverrideItem::PaddingTop(x)
                    | OverrideItem::PaddingBottom(x)
                    | OverrideItem::Opacity(x)
                    | OverrideItem::TranslateX(x)
                    | OverrideItem::TranslateY(x)
                    | OverrideItem::FontSize(x)
                    | OverrideItem::GridCellSize(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            number_to_html_string(x, true).as_bytes(),
                        )?;
                    }
                    OverrideItem::JustifyContent(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            match x {
                                hyperchad_transformer::models::JustifyContent::Start => b"start",
                                hyperchad_transformer::models::JustifyContent::Center => b"center",
                                hyperchad_transformer::models::JustifyContent::End => b"end",
                                hyperchad_transformer::models::JustifyContent::SpaceBetween => {
                                    b"space-between"
                                }
                                hyperchad_transformer::models::JustifyContent::SpaceEvenly => {
                                    b"space-evenly"
                                }
                            },
                        )?;
                    }
                    OverrideItem::OverflowX(x) | OverrideItem::OverflowY(x) => {
                        let value = match x {
                            hyperchad_transformer::models::LayoutOverflow::Auto => {
                                Some(b"auto".as_slice())
                            }
                            hyperchad_transformer::models::LayoutOverflow::Scroll => {
                                Some(b"scroll".as_slice())
                            }
                            hyperchad_transformer::models::LayoutOverflow::Hidden => {
                                Some(b"hidden".as_slice())
                            }
                            hyperchad_transformer::models::LayoutOverflow::Expand
                            | hyperchad_transformer::models::LayoutOverflow::Squash
                            | hyperchad_transformer::models::LayoutOverflow::Wrap { .. } => None,
                        };

                        if let Some(value) = value {
                            write_css_attr_important(f, override_item_to_css_name(o), value)?;
                        }
                    }
                    OverrideItem::TextDecoration(x) => {
                        if let Some(color) = x.color {
                            write_css_attr_important(
                                f,
                                b"text-decoration-color",
                                color_to_css_string(color).as_bytes(),
                            )?;
                        }
                        if !x.line.is_empty() {
                            let line = x
                                .line
                                .iter()
                                .map(|line| match line {
                                    hyperchad_transformer::models::TextDecorationLine::Inherit => {
                                        "inherit"
                                    }
                                    hyperchad_transformer::models::TextDecorationLine::None => {
                                        "none"
                                    }
                                    hyperchad_transformer::models::TextDecorationLine::Underline => {
                                        "underline"
                                    }
                                    hyperchad_transformer::models::TextDecorationLine::Overline => {
                                        "overline"
                                    }
                                    hyperchad_transformer::models::TextDecorationLine::LineThrough => {
                                        "line-through"
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(" ");
                            write_css_attr_important(f, b"text-decoration-line", line.as_bytes())?;
                        }
                        if let Some(style) = x.style {
                            write_css_attr_important(
                                f,
                                b"text-decoration-style",
                                match style {
                                    hyperchad_transformer::models::TextDecorationStyle::Inherit => {
                                        b"inherit"
                                    }
                                    hyperchad_transformer::models::TextDecorationStyle::Solid => {
                                        b"solid"
                                    }
                                    hyperchad_transformer::models::TextDecorationStyle::Double => {
                                        b"double"
                                    }
                                    hyperchad_transformer::models::TextDecorationStyle::Dotted => {
                                        b"dotted"
                                    }
                                    hyperchad_transformer::models::TextDecorationStyle::Dashed => {
                                        b"dashed"
                                    }
                                    hyperchad_transformer::models::TextDecorationStyle::Wavy => {
                                        b"wavy"
                                    }
                                },
                            )?;
                        }

                        if let Some(thickness) = &x.thickness {
                            write_css_attr_important(
                                f,
                                b"text-decoration-thickness",
                                number_to_html_string(thickness, false).as_bytes(),
                            )?;
                        }
                    }
                    OverrideItem::FontFamily(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            css_for_style_element(&x.join(",")).as_bytes(),
                        )?;
                    }
                    OverrideItem::FontWeight(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            x.to_string().as_bytes(),
                        )?;
                    }
                    OverrideItem::Flex(x) => {
                        write_css_attr_important(
                            f,
                            b"flex-grow",
                            number_to_html_string(&x.grow, false).as_bytes(),
                        )?;
                        write_css_attr_important(
                            f,
                            b"flex-shrink",
                            number_to_html_string(&x.shrink, false).as_bytes(),
                        )?;
                        write_css_attr_important(
                            f,
                            b"flex-basis",
                            x.basis
                                .as_ref()
                                .map_or_else(
                                    || "auto".to_owned(),
                                    |basis| number_to_html_string(basis, true),
                                )
                                .as_bytes(),
                        )?;
                    }
                    OverrideItem::Cursor(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            x.to_string().as_bytes(),
                        )?;
                    }
                    OverrideItem::Position(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            x.to_string().as_bytes(),
                        )?;
                    }
                    OverrideItem::Background(x) | OverrideItem::Color(x) => {
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            color_to_css_string(*x).as_bytes(),
                        )?;
                    }
                    OverrideItem::BorderTop((color, size))
                    | OverrideItem::BorderRight((color, size))
                    | OverrideItem::BorderBottom((color, size))
                    | OverrideItem::BorderLeft((color, size)) => {
                        let value = format!(
                            "{} solid {}",
                            number_to_html_string(size, true),
                            color_to_css_string(*color)
                        );
                        write_css_attr_important(
                            f,
                            override_item_to_css_name(o),
                            value.as_bytes(),
                        )?;
                    }
                    OverrideItem::StrId(..) | OverrideItem::Classes(..) => {}
                }
            }

            f.write_all(b"}")?; // container id
            if !triggers.is_empty() {
                f.write_all(b"}")?; // media query
            }
        }

        f.write_all(b"</style>")?;

        Ok(())
    }

    /// Returns partial HTML content without the document structure.
    ///
    /// Used for rendering fragments or partial updates that will be inserted
    /// into an existing page.
    fn partial_html(
        &self,
        _headers: &BTreeMap<String, String>,
        _container: &Container,
        content: String,
        _viewport: Option<&str>,
        _background: Option<Color>,
    ) -> String {
        content
    }

    /// Returns complete HTML document with doctype, head, and body elements.
    ///
    /// Generates a full HTML page including meta tags, CSS links, inline styles,
    /// and the rendered content wrapped in proper HTML structure.
    ///
    /// # Panics
    ///
    /// * If writing responsive CSS to an in-memory buffer fails (should never happen)
    /// * If the generated CSS contains invalid UTF-8 (should never happen as CSS is ASCII)
    fn root_html(
        &self,
        headers: &BTreeMap<String, String>,
        container: &Container,
        content: String,
        viewport: Option<&str>,
        background: Option<Color>,
        title: Option<&str>,
        description: Option<&str>,
        css_urls: &[String],
        css_paths: &[String],
        inline_css: &[String],
    ) -> String {
        let background = background.map(|x| format!("background:rgb({},{},{})", x.r, x.g, x.b));
        let background = background.as_deref().unwrap_or("");

        let mut responsive_css = vec![];
        self.reactive_conditions_to_css(&mut responsive_css, container)
            .unwrap();
        let responsive_css = std::str::from_utf8(&responsive_css).unwrap();
        let element_defaults_css = crate::html::element_defaults_css(&self.element_defaults);
        let ui_state_script = crate::html::ui_state_script(&self.ui_state);

        html! {
            (DOCTYPE)
            html style="height:100%" lang="en" {
                head {
                    meta charset="utf-8";
                    (PreEscaped(&ui_state_script))
                    @if let Some(title) = title {
                        title { (title) }
                    }
                    @if let Some(description) = description {
                        meta name="description" content=(description);
                    }
                    @if let Some(csrf_token) = headers.get("hyperchad-shared-state-csrf") {
                        meta name="hyperchad-shared-state-csrf" content=(csrf_token);
                    }
                    @if let Some(csrf_cookie_name) = headers.get("hyperchad-shared-state-csrf-cookie") {
                        meta name="hyperchad-shared-state-csrf-cookie" content=(csrf_cookie_name);
                    }
                    @for url in css_urls {
                        link rel="stylesheet" href=(url);
                    }
                    @for path in css_paths {
                        link rel="stylesheet" href=(path);
                    }
                    style {(format!(r"
                        body {{
                            margin: 0;{background};
                            overflow: hidden;
                        }}
                        .remove-button-styles {{
                            background: none;
                            color: inherit;
                            border: none;
                            padding: 0;
                            font: inherit;
                            cursor: pointer;
                            outline: inherit;
                        }}
                        table.remove-table-styles {{
                            border-collapse: collapse;
                        }}
                        table.remove-table-styles td {{
                            padding: 0;
                        }}
                        * {{
                            box-sizing: border-box;
                        }}
                    "))}
                    (PreEscaped(responsive_css))
                    @if !element_defaults_css.is_empty() {
                        style {(PreEscaped(&element_defaults_css))}
                    }
                    @for css in inline_css {
                        style {(PreEscaped(css))}
                    }
                    @if let Some(content) = viewport {
                        meta name="viewport" content=(content);
                    }
                }
                body style="height:100%;overflow:auto;" {
                    (PreEscaped(content))
                }
            }
        }
        .into_string()
    }
}

const fn override_item_to_css_name(item: &OverrideItem) -> &'static [u8] {
    match item {
        OverrideItem::StrId(..) => b"id",
        OverrideItem::Classes(..) => b"classes",
        OverrideItem::Direction(..) => b"flex-direction",
        OverrideItem::OverflowX(..) => b"overflow-x",
        OverrideItem::OverflowY(..) => b"overflow-y",
        OverrideItem::GridCellSize(..) => b"grid-template-columns",
        OverrideItem::JustifyContent(..) => b"justify-content",
        OverrideItem::AlignItems(..) => b"align-items",
        OverrideItem::TextAlign(..) => b"text-align",
        OverrideItem::WhiteSpace(..) => b"white-space",
        OverrideItem::TextDecoration(..) => b"text-decoration",
        OverrideItem::FontFamily(..) => b"font-family",
        OverrideItem::FontWeight(..) => b"font-weight",
        OverrideItem::Width(..) => b"width",
        OverrideItem::MinWidth(..) => b"min-width",
        OverrideItem::MaxWidth(..) => b"max-width",
        OverrideItem::Height(..) => b"height",
        OverrideItem::MinHeight(..) => b"min-height",
        OverrideItem::MaxHeight(..) => b"max-height",
        OverrideItem::Flex(..) => b"flex",
        OverrideItem::ColumnGap(..) => b"column-gap",
        OverrideItem::RowGap(..) => b"row-gap",
        OverrideItem::Opacity(..) => b"opacity",
        OverrideItem::Left(..) => b"left",
        OverrideItem::Right(..) => b"right",
        OverrideItem::Top(..) => b"top",
        OverrideItem::Bottom(..) => b"bottom",
        OverrideItem::TranslateX(..) | OverrideItem::TranslateY(..) => b"transform",
        OverrideItem::Cursor(..) => b"cursor",
        OverrideItem::UserSelect(..) => b"user-select",
        OverrideItem::OverflowWrap(..) => b"overflow-wrap",
        OverrideItem::TextOverflow(..) => b"text-overflow",
        OverrideItem::Position(..) => b"position",
        OverrideItem::Background(..) => b"background",
        OverrideItem::BorderTop(..) => b"border-top",
        OverrideItem::BorderRight(..) => b"border-right",
        OverrideItem::BorderBottom(..) => b"border-bottom",
        OverrideItem::BorderLeft(..) => b"border-left",
        OverrideItem::BorderTopLeftRadius(..) => b"border-top-left-radius",
        OverrideItem::BorderTopRightRadius(..) => b"border-top-right-radius",
        OverrideItem::BorderBottomLeftRadius(..) => b"border-bottom-left-radius",
        OverrideItem::BorderBottomRightRadius(..) => b"border-bottom-right-radius",
        OverrideItem::MarginLeft(..) => b"margin-left",
        OverrideItem::MarginRight(..) => b"margin-right",
        OverrideItem::MarginTop(..) => b"margin-top",
        OverrideItem::MarginBottom(..) => b"margin-bottom",
        OverrideItem::PaddingLeft(..) => b"padding-left",
        OverrideItem::PaddingRight(..) => b"padding-right",
        OverrideItem::PaddingTop(..) => b"padding-top",
        OverrideItem::PaddingBottom(..) => b"padding-bottom",
        OverrideItem::FontSize(..) => b"font-size",
        OverrideItem::Color(..) => b"color",
        OverrideItem::Hidden(..) => b"display",
        OverrideItem::Visibility(..) => b"visibility",
    }
}

/// Trait for HTML application implementations that handle rendering and configuration.
///
/// Implementations provide access to tag rendering, responsive triggers, assets,
/// viewport settings, and page metadata like title and description.
pub trait HtmlApp {
    /// Returns a reference to the HTML tag renderer.
    #[must_use]
    fn tag_renderer(&self) -> &dyn HtmlTagRenderer;

    /// Adds a responsive trigger and returns the modified app.
    #[must_use]
    fn with_responsive_trigger(self, _name: String, _trigger: ResponsiveTrigger) -> Self;
    /// Adds a responsive trigger to the app.
    fn add_responsive_trigger(&mut self, _name: String, _trigger: ResponsiveTrigger);

    /// Gives elements the app's default styles.
    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults);

    /// Sets the value a UI state starts with.
    fn set_initial_ui_state(&mut self, key: String, value: String);

    /// Adds static asset routes and returns the modified app.
    #[cfg(feature = "assets")]
    #[must_use]
    fn with_static_asset_routes(
        self,
        paths: impl Into<Vec<hyperchad_renderer::assets::StaticAssetRoute>>,
    ) -> Self;

    /// Returns an iterator over the static asset routes.
    #[cfg(feature = "assets")]
    fn static_asset_routes(
        &self,
    ) -> impl Iterator<Item = &hyperchad_renderer::assets::StaticAssetRoute>;

    /// Sets the default behavior when a requested asset file is not found.
    #[cfg(feature = "assets")]
    #[must_use]
    fn with_asset_not_found_behavior(
        self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    ) -> Self;

    /// Sets the default behavior when a requested asset file is not found (in place).
    #[cfg(feature = "assets")]
    fn set_asset_not_found_behavior(
        &mut self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    );

    /// Sets the viewport meta tag and returns the modified app.
    #[must_use]
    fn with_viewport(self, viewport: Option<String>) -> Self;
    /// Sets the viewport meta tag.
    fn set_viewport(&mut self, viewport: Option<String>);

    /// Sets the page title and returns the modified app.
    #[must_use]
    fn with_title(self, title: Option<String>) -> Self;
    /// Sets the page title.
    fn set_title(&mut self, title: Option<String>);

    /// Sets the page description and returns the modified app.
    #[must_use]
    fn with_description(self, description: Option<String>) -> Self;
    /// Sets the page description.
    fn set_description(&mut self, description: Option<String>);

    /// Sets the background color and returns the modified app.
    #[must_use]
    fn with_background(self, background: Option<Color>) -> Self;
    /// Sets the background color.
    fn set_background(&mut self, background: Option<Color>);

    /// Sets the renderer event receiver and returns the modified app.
    #[cfg(feature = "extend")]
    #[must_use]
    fn with_html_renderer_event_rx(self, rx: Receiver<hyperchad_renderer::RendererEvent>) -> Self;
    /// Sets the renderer event receiver.
    #[cfg(feature = "extend")]
    fn set_html_renderer_event_rx(&mut self, rx: Receiver<hyperchad_renderer::RendererEvent>);

    /// Adds a CSS URL and returns the modified app.
    #[must_use]
    fn with_css_url(self, url: impl Into<String>) -> Self;
    /// Adds a CSS URL to the app.
    fn add_css_url(&mut self, url: impl Into<String>);

    /// Adds multiple CSS URLs and returns the modified app.
    #[must_use]
    fn with_css_urls(mut self, urls: impl IntoIterator<Item = impl Into<String>>) -> Self
    where
        Self: Sized,
    {
        for url in urls {
            self.add_css_url(url);
        }
        self
    }

    /// Adds a CSS path and returns the modified app.
    #[must_use]
    fn with_css_path(self, path: impl Into<String>) -> Self;
    /// Adds a CSS path to the app.
    fn add_css_path(&mut self, path: impl Into<String>);

    /// Adds multiple CSS paths and returns the modified app.
    #[must_use]
    fn with_css_paths(mut self, paths: impl IntoIterator<Item = impl Into<String>>) -> Self
    where
        Self: Sized,
    {
        for path in paths {
            self.add_css_path(path);
        }
        self
    }

    /// Adds inline CSS and returns the modified app.
    #[must_use]
    fn with_inline_css(self, css: impl Into<String>) -> Self;
    /// Adds inline CSS to the app.
    fn add_inline_css(&mut self, css: impl Into<String>);

    /// Adds multiple inline CSS blocks and returns the modified app.
    #[must_use]
    fn with_inline_css_blocks(
        mut self,
        css_blocks: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self
    where
        Self: Sized,
    {
        for css in css_blocks {
            self.add_inline_css(css);
        }
        self
    }

    /// Returns a slice of CSS URLs.
    #[must_use]
    fn css_urls(&self) -> &[String];
    /// Returns a slice of CSS paths.
    #[must_use]
    fn css_paths(&self) -> &[String];
    /// Returns a slice of inline CSS blocks.
    #[must_use]
    fn inline_css_blocks(&self) -> &[String];
}

/// HTML renderer that wraps an HTML application and manages rendering state.
///
/// This renderer handles dimensions, navigation events, and optional extensions
/// for custom rendering behavior.
#[derive(Clone)]
pub struct HtmlRenderer<T: HtmlApp + ToRenderRunner + Send + Sync> {
    width: Option<f32>,
    height: Option<f32>,
    x: Option<i32>,
    y: Option<i32>,
    /// The HTML application being rendered.
    pub app: T,
    receiver: Receiver<String>,
    #[cfg(feature = "extend")]
    extend: Option<std::sync::Arc<Box<dyn extend::ExtendHtmlRenderer + Send + Sync>>>,
    #[cfg(feature = "extend")]
    publisher: Option<extend::HtmlRendererEventPub>,
}

impl<T: HtmlApp + ToRenderRunner + Send + Sync> HtmlRenderer<T> {
    /// Creates a new HTML renderer with the given application.
    #[must_use]
    pub fn new(app: T) -> Self {
        let (_tx, rx) = flume::unbounded();

        Self {
            width: None,
            height: None,
            x: None,
            y: None,
            app,
            receiver: rx,
            #[cfg(feature = "extend")]
            extend: None,
            #[cfg(feature = "extend")]
            publisher: None,
        }
    }

    /// Sets the background color and returns the modified renderer.
    #[must_use]
    pub fn with_background(mut self, background: Option<Color>) -> Self {
        self.app = self.app.with_background(background);
        self
    }

    /// Sets the page title and returns the modified renderer.
    #[must_use]
    pub fn with_title(mut self, title: Option<String>) -> Self {
        self.app = self.app.with_title(title);
        self
    }

    /// Sets the page description and returns the modified renderer.
    #[must_use]
    pub fn with_description(mut self, description: Option<String>) -> Self {
        self.app = self.app.with_description(description);
        self
    }

    /// Waits for navigation events from the renderer.
    #[must_use]
    pub async fn wait_for_navigation(&self) -> Option<String> {
        self.receiver.recv_async().await.ok()
    }

    /// Adds a CSS URL and returns the modified renderer.
    #[must_use]
    pub fn with_css_url(mut self, url: impl Into<String>) -> Self {
        self.app = self.app.with_css_url(url);
        self
    }

    /// Adds multiple CSS URLs and returns the modified renderer.
    #[must_use]
    pub fn with_css_urls(mut self, urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.app = self.app.with_css_urls(urls);
        self
    }

    /// Adds a CSS path and returns the modified renderer.
    #[must_use]
    pub fn with_css_path(mut self, path: impl Into<String>) -> Self {
        self.app = self.app.with_css_path(path);
        self
    }

    /// Adds multiple CSS paths and returns the modified renderer.
    #[must_use]
    pub fn with_css_paths(mut self, paths: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.app = self.app.with_css_paths(paths);
        self
    }

    /// Adds inline CSS and returns the modified renderer.
    #[must_use]
    pub fn with_inline_css(mut self, css: impl Into<String>) -> Self {
        self.app = self.app.with_inline_css(css);
        self
    }

    /// Adds multiple inline CSS blocks and returns the modified renderer.
    #[must_use]
    pub fn with_inline_css_blocks(
        mut self,
        css_blocks: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.app = self.app.with_inline_css_blocks(css_blocks);
        self
    }

    /// Adds static asset routes and returns the modified renderer.
    #[cfg(feature = "assets")]
    #[must_use]
    pub fn with_static_asset_routes(
        mut self,
        paths: impl Into<Vec<hyperchad_renderer::assets::StaticAssetRoute>>,
    ) -> Self {
        self.app = self.app.with_static_asset_routes(paths);
        self
    }

    /// Returns an iterator over the static asset routes.
    #[cfg(feature = "assets")]
    pub fn static_asset_routes(
        &self,
    ) -> impl Iterator<Item = &hyperchad_renderer::assets::StaticAssetRoute> {
        self.app.static_asset_routes()
    }

    /// Sets the default behavior when a requested asset file is not found.
    #[cfg(feature = "assets")]
    #[must_use]
    pub fn with_asset_not_found_behavior(
        mut self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    ) -> Self {
        self.app = self.app.with_asset_not_found_behavior(behavior);
        self
    }

    /// Sets the default behavior when a requested asset file is not found (in place).
    #[cfg(feature = "assets")]
    pub fn set_asset_not_found_behavior(
        &mut self,
        behavior: hyperchad_renderer::assets::AssetNotFoundBehavior,
    ) {
        self.app.set_asset_not_found_behavior(behavior);
    }

    /// Sets a custom HTML renderer extension and returns the modified renderer.
    #[cfg(feature = "extend")]
    #[must_use]
    pub fn with_extend_html_renderer(
        mut self,
        renderer: impl extend::ExtendHtmlRenderer + Send + Sync + 'static,
    ) -> Self {
        self.extend = Some(std::sync::Arc::new(Box::new(renderer)));
        self
    }

    /// Sets the renderer event publisher and returns the modified renderer.
    #[cfg(feature = "extend")]
    #[must_use]
    pub fn with_html_renderer_event_pub(mut self, publisher: extend::HtmlRendererEventPub) -> Self {
        self.publisher = Some(publisher);
        self
    }
}

impl<T: HtmlApp + ToRenderRunner + Send + Sync> ToRenderRunner for HtmlRenderer<T> {
    /// Converts the renderer into a render runner that can execute the event loop.
    ///
    /// # Errors
    ///
    /// * If the HTML app fails to initialize the render runner
    fn to_runner(
        self,
        handle: Handle,
    ) -> Result<Box<dyn RenderRunner>, Box<dyn std::error::Error + Send>> {
        self.app.to_runner(handle)
    }
}

#[async_trait]
impl<T: HtmlApp + ToRenderRunner + Send + Sync> Renderer for HtmlRenderer<T> {
    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
        self.app.add_responsive_trigger(name, trigger);
    }

    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.app.set_element_defaults(defaults);
    }

    fn set_initial_ui_state(&mut self, key: String, value: String) {
        self.app.set_initial_ui_state(key, value);
    }

    /// Initializes the renderer with dimensions and page metadata.
    ///
    /// Sets up the renderer's initial state including viewport dimensions,
    /// positioning, background color, and page metadata like title and description.
    ///
    /// # Errors
    ///
    /// * If the HTML app fails to initialize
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
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        self.width = Some(width);
        self.height = Some(height);
        self.x = x;
        self.y = y;
        self.app.set_background(background);
        self.app.set_title(title.map(ToString::to_string));
        self.app
            .set_description(description.map(ToString::to_string));
        self.app.set_viewport(viewport.map(ToString::to_string));

        Ok(())
    }

    /// Emits a custom event to the renderer extension.
    ///
    /// Publishes events that can be handled by custom renderer extensions
    /// for server-sent events, WebSocket updates, or other custom behavior.
    ///
    /// # Errors
    ///
    /// * If the renderer extension fails to handle the event
    async fn emit_event(
        &self,
        event_name: String,
        event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        log::trace!("emit_event: event_name={event_name} event_value={event_value:?}");

        #[cfg(feature = "extend")]
        if let (Some(extend), Some(publisher)) = (self.extend.as_ref(), self.publisher.as_ref()) {
            extend
                .emit_event(publisher.clone(), event_name, event_value)
                .await?;
        }

        Ok(())
    }

    /// Renders a view containing the primary container and optional fragments.
    ///
    /// Processes the view through any configured renderer extensions to generate
    /// HTML output or trigger updates via server-sent events or `WebSockets`.
    ///
    /// # Errors
    ///
    /// * If the renderer extension fails to process the view
    async fn render(
        &self,
        elements: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        moosicbox_logging::debug_or_trace!(
            ("render: start"),
            ("render: start {:?}", elements.primary)
        );

        #[cfg(feature = "extend")]
        if let (Some(extend), Some(publisher)) = (self.extend.as_ref(), self.publisher.as_ref()) {
            extend.render(publisher.clone(), elements).await?;
        }

        log::debug!("render: finished");

        Ok(())
    }

    /// Renders a view update only to subscribers in a matching renderer-defined scope.
    ///
    /// # Errors
    ///
    /// * If the renderer extension fails to process the view
    async fn render_scoped(
        &self,
        _scope: String,
        _elements: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        #[cfg(feature = "extend")]
        if let (Some(extend), Some(publisher)) = (self.extend.as_ref(), self.publisher.as_ref()) {
            extend
                .render_scoped(publisher.clone(), _scope, _elements)
                .await?;
        }
        Ok(())
    }

    /// Renders canvas drawing updates to the HTML renderer.
    ///
    /// Processes canvas drawing operations through any configured renderer extensions
    /// to update canvas elements in the rendered output.
    ///
    /// # Errors
    ///
    /// * If the renderer extension fails to process the canvas update
    ///
    /// # Panics
    ///
    /// * If the elements `Mutex` is poisoned
    async fn render_canvas(
        &self,
        _update: CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        log::trace!("render_canvas");

        #[cfg(feature = "extend")]
        if let (Some(extend), Some(publisher)) = (self.extend.as_ref(), self.publisher.as_ref()) {
            extend.render_canvas(publisher.clone(), _update).await?;
        }

        log::debug!("render_canvas: finished");

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperchad_transformer::{
        ConfigOverride, Flex, Number, OverrideCondition, OverrideItem, TextDecoration,
        models::{
            Cursor, FontWeight, JustifyContent, LayoutDirection, LayoutOverflow, OverflowWrap,
            Position, TextAlign, TextDecorationLine, TextDecorationStyle, TextOverflow, UserSelect,
            Visibility, WhiteSpace,
        },
    };
    use std::collections::BTreeMap;

    #[test_log::test]
    fn css_values_cannot_leave_their_string_or_selector() {
        assert_eq!(css_string("dark é"), "\"dark é\"");
        assert_eq!(
            css_string("a\"b\\c</style>\n"),
            "\"a\\22 b\\5c c\\3c /style>\\a \""
        );
        assert_eq!(css_ident("home-1_é"), "home-1_é");
        assert_eq!(
            css_ident("1 a.b</style>"),
            "\\31 \\20 a\\2e b\\3c \\2f style\\3e "
        );
        assert_eq!(css_ident("-1"), "-\\31 ");
    }

    #[test_log::test]
    fn title_headers_encode_like_encode_uri_component() {
        assert_eq!(
            encode_title_header("Albums - MoosicBox"),
            "Albums%20-%20MoosicBox"
        );
        assert_eq!(
            encode_title_header("Café: \"Live\" (2024) – 100%"),
            "Caf%C3%A9%3A%20%22Live%22%20(2024)%20%E2%80%93%20100%25"
        );
    }

    #[test_log::test]
    fn root_html_renders_csrf_cookie_name() {
        let renderer = DefaultHtmlTagRenderer::default();
        let container = Container::default();
        let headers = BTreeMap::from([
            (
                "hyperchad-shared-state-csrf".to_string(),
                "csrf-token".to_string(),
            ),
            (
                "hyperchad-shared-state-csrf-cookie".to_string(),
                "custom-csrf".to_string(),
            ),
        ]);

        let html = renderer.root_html(
            &headers,
            &container,
            String::new(),
            None,
            None,
            None,
            None,
            &[],
            &[],
            &[],
        );

        assert!(html.contains("name=\"hyperchad-shared-state-csrf-cookie\""));
        assert!(html.contains("content=\"custom-csrf\""));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_max_width_trigger() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("test-element".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "mobile".to_string(),
                },
                overrides: vec![OverrideItem::Hidden(true)],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.starts_with("<style>"));
        assert!(css.ends_with("</style>"));
        assert!(css.contains("@media(max-width:768px)"));
        assert!(css.contains("#test-element{"));
        assert!(css.contains("display:none !important;"));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_max_height_trigger() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "short".to_string(),
            ResponsiveTrigger::MaxHeight(Number::Integer(480)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("compact-view".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "short".to_string(),
                },
                overrides: vec![OverrideItem::Direction(LayoutDirection::Row)],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.contains("@media(max-height:480px)"));
        assert!(css.contains("flex-direction:row !important;"));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_multiple_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "tablet".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(1024)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("responsive-box".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "tablet".to_string(),
                },
                overrides: vec![
                    OverrideItem::Width(Number::RealPercent(100.0)),
                    OverrideItem::MarginLeft(Number::Integer(0)),
                    OverrideItem::Visibility(Visibility::Hidden),
                ],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.contains("width:100% !important;"));
        assert!(css.contains("margin-left:0px !important;"));
        assert!(css.contains("visibility:hidden !important;"));
    }

    #[test_log::test]
    fn ui_state_conditions_select_the_root_attribute_holding_the_state() {
        let tag_renderer = DefaultHtmlTagRenderer::default()
            .with_responsive_trigger("narrow", ResponsiveTrigger::MaxWidth(Number::Integer(700)));
        let state = OverrideCondition::UiState {
            key: "sidebar".to_owned(),
            value: "collapsed".to_owned(),
        };
        let container = Container {
            str_id: Some("nav".to_owned()),
            overrides: vec![
                ConfigOverride {
                    condition: state.clone(),
                    overrides: vec![OverrideItem::Width(Number::Integer(60))],
                    default: None,
                },
                ConfigOverride {
                    condition: OverrideCondition::All(vec!["narrow".into(), state]),
                    overrides: vec![OverrideItem::Hidden(true)],
                    default: None,
                },
            ],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(
            css.contains("html[data-hc-state-sidebar=\"collapsed\"] #nav{width:60px !important;}"),
            "{css}"
        );
        assert!(
            css.contains(
                "@media(max-width:700px){html[data-hc-state-sidebar=\"collapsed\"] #nav{display:none !important;}}"
            ),
            "{css}"
        );
    }

    #[test_log::test]
    fn an_override_showing_a_flex_element_keeps_its_flex_layout() {
        let container = Container {
            str_id: Some("bar".to_owned()),
            direction: hyperchad_transformer::models::LayoutDirection::Row,
            hidden: Some(true),
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::UiState {
                    key: "k".to_owned(),
                    value: "v".to_owned(),
                },
                overrides: vec![OverrideItem::Hidden(false)],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        DefaultHtmlTagRenderer::default()
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.contains("#bar{display:flex !important;}"), "{css}");
    }

    #[test_log::test]
    fn the_root_starts_with_the_initial_ui_states() {
        let mut tag_renderer = DefaultHtmlTagRenderer::default();
        assert_eq!(crate::html::ui_state_script(&tag_renderer.ui_state), "");

        tag_renderer.set_initial_ui_state("Sidebar".to_owned(), "it's".to_owned());

        assert_eq!(
            crate::html::ui_state_script(&tag_renderer.ui_state),
            "<script>(d=>{d.setAttribute('data-hc-state-sidebar','it\\'s');})(document.documentElement)</script>"
        );
    }

    #[test_log::test]
    fn a_hidden_flex_element_notes_the_display_showing_it_restores() {
        let tag_renderer = DefaultHtmlTagRenderer::default();
        let attrs = |container: &Container| {
            let mut attrs = Vec::new();
            tag_renderer
                .element_attrs_to_html(&mut attrs, container, false)
                .unwrap();
            String::from_utf8(attrs).unwrap()
        };
        let flex = Container {
            hidden: Some(true),
            direction: hyperchad_transformer::models::LayoutDirection::Row,
            ..Default::default()
        };
        assert!(attrs(&flex).contains("data-hc-display=\"flex\""));
        let shown = Container {
            direction: hyperchad_transformer::models::LayoutDirection::Row,
            ..Default::default()
        };
        assert!(!attrs(&shown).contains("data-hc-display"));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_selects_elements_without_an_id() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        // A container without an id gets its rules too, by its key
        let container = Container {
            str_id: None,
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "mobile".to_string(),
                },
                overrides: vec![OverrideItem::Hidden(true)],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        let key = override_key(&container);
        assert!(css.contains(&format!("[data-hc-o=\"{key}\"]{{")), "{css}");
        let mut attrs = Vec::new();
        tag_renderer
            .element_attrs_to_html(&mut attrs, &container, false)
            .unwrap();
        assert!(
            std::str::from_utf8(&attrs)
                .unwrap()
                .contains(&format!("data-hc-o=\"{key}\"")),
        );
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_unknown_trigger_skipped() {
        let responsive_triggers = BTreeMap::new(); // Empty triggers

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("test-element".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "unknown_trigger".to_string(),
                },
                overrides: vec![OverrideItem::Hidden(true)],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        // Trigger not found, so nothing generated
        assert_eq!(css, "<style></style>");
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_empty_container() {
        let tag_renderer = DefaultHtmlTagRenderer::default();

        let container = Container::default();

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert_eq!(css, "<style></style>");
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_viewport_units() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "small".to_string(),
            ResponsiveTrigger::MaxWidth(Number::RealVw(50.0)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("vw-test".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "small".to_string(),
                },
                overrides: vec![OverrideItem::Height(Number::RealVh(50.0))],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.contains("max-width:50vw"));
        assert!(css.contains("height:50vh !important;"));
    }

    #[test_log::test]
    fn test_override_item_to_css_name_gap_properties() {
        assert_eq!(
            override_item_to_css_name(&OverrideItem::ColumnGap(Number::Integer(10))),
            b"column-gap"
        );
        assert_eq!(
            override_item_to_css_name(&OverrideItem::RowGap(Number::Integer(10))),
            b"row-gap"
        );
    }

    #[test_log::test]
    fn test_override_item_to_css_name_position_properties() {
        assert_eq!(
            override_item_to_css_name(&OverrideItem::Left(Number::Integer(0))),
            b"left"
        );
        assert_eq!(
            override_item_to_css_name(&OverrideItem::Right(Number::Integer(0))),
            b"right"
        );
        assert_eq!(
            override_item_to_css_name(&OverrideItem::Top(Number::Integer(0))),
            b"top"
        );
        assert_eq!(
            override_item_to_css_name(&OverrideItem::Bottom(Number::Integer(0))),
            b"bottom"
        );
    }

    #[test_log::test]
    fn test_override_item_to_css_name_opacity() {
        assert_eq!(
            override_item_to_css_name(&OverrideItem::Opacity(Number::Real(0.5))),
            b"opacity"
        );
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_with_responsive_trigger() {
        let renderer = DefaultHtmlTagRenderer::default()
            .with_responsive_trigger("mobile", ResponsiveTrigger::MaxWidth(Number::Integer(768)));

        assert!(renderer.responsive_triggers.contains_key("mobile"));
        assert!(matches!(
            renderer.responsive_triggers.get("mobile"),
            Some(ResponsiveTrigger::MaxWidth(_))
        ));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_add_responsive_trigger() {
        let mut renderer = DefaultHtmlTagRenderer::default();
        renderer.add_responsive_trigger(
            "tablet".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(1024)),
        );

        assert!(renderer.responsive_triggers.contains_key("tablet"));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_element_attrs_to_html_with_id() {
        let tag_renderer = DefaultHtmlTagRenderer::default();

        let container = Container {
            str_id: Some("my-element".to_string()),
            element: hyperchad_transformer::Element::Div,
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .element_attrs_to_html(&mut buffer, &container, false)
            .unwrap();
        let html = std::str::from_utf8(&buffer).unwrap();

        assert!(html.contains("id=\"my-element\""));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_element_attrs_to_html_with_data() {
        let tag_renderer = DefaultHtmlTagRenderer::default();

        let mut data = BTreeMap::new();
        data.insert("custom-attr".to_string(), "value123".to_string());
        data.insert("another".to_string(), "test".to_string());

        let container = Container {
            element: hyperchad_transformer::Element::Div,
            data,
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .element_attrs_to_html(&mut buffer, &container, false)
            .unwrap();
        let html = std::str::from_utf8(&buffer).unwrap();

        assert!(html.contains("data-custom-attr=\"value123\""));
        assert!(html.contains("data-another=\"test\""));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_element_attrs_html_escaping() {
        let tag_renderer = DefaultHtmlTagRenderer::default();

        let mut data = BTreeMap::new();
        // Test that special HTML characters are properly escaped
        data.insert(
            "test".to_string(),
            "value with \"quotes\" & <tags>".to_string(),
        );

        let container = Container {
            element: hyperchad_transformer::Element::Div,
            data,
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .element_attrs_to_html(&mut buffer, &container, false)
            .unwrap();
        let html = std::str::from_utf8(&buffer).unwrap();

        // Should not contain raw quotes or angle brackets
        assert!(!html.contains("\"quotes\""));
        assert!(!html.contains("<tags>"));
        // Should contain escaped versions
        assert!(html.contains("&quot;") || html.contains("&#34;"));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_partial_html() {
        let tag_renderer = DefaultHtmlTagRenderer::default();
        let headers = BTreeMap::new();
        let container = Container::default();

        let result = tag_renderer.partial_html(
            &headers,
            &container,
            "<div>content</div>".to_string(),
            Some("width=device-width"),
            Some(Color {
                r: 255,
                g: 0,
                b: 0,
                a: None,
            }),
        );

        // partial_html just returns the content unchanged
        assert_eq!(result, "<div>content</div>");
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_root_html_basic() {
        let tag_renderer = DefaultHtmlTagRenderer::default();
        let headers = BTreeMap::new();
        let container = Container::default();

        let result = tag_renderer.root_html(
            &headers,
            &container,
            "<div>content</div>".to_string(),
            Some("width=device-width"),
            None,
            Some("Page Title"),
            Some("Page description"),
            &["https://cdn.example.com/style.css".to_string()],
            &["/static/main.css".to_string()],
            &["body { margin: 0; }".to_string()],
        );

        assert!(result.contains("<!DOCTYPE html>"));
        assert!(result.contains("<title>Page Title</title>"));
        assert!(result.contains("Page description"));
        assert!(result.contains("href=\"https://cdn.example.com/style.css\""));
        assert!(result.contains("href=\"/static/main.css\""));
        assert!(result.contains("body { margin: 0; }"));
        assert!(result.contains("<div>content</div>"));
        assert!(result.contains("viewport"));
    }

    #[test_log::test]
    fn test_default_html_tag_renderer_root_html_with_background() {
        let tag_renderer = DefaultHtmlTagRenderer::default();
        let headers = BTreeMap::new();
        let container = Container::default();

        let result = tag_renderer.root_html(
            &headers,
            &container,
            String::new(),
            None,
            Some(Color {
                r: 255,
                g: 128,
                b: 64,
                a: None,
            }),
            None,
            None,
            &[],
            &[],
            &[],
        );

        assert!(result.contains("background:rgb(255,128,64)"));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_user_select_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (user_select, expected_css) in [
            (UserSelect::Auto, "user-select:auto !important;"),
            (UserSelect::None, "user-select:none !important;"),
            (UserSelect::Text, "user-select:text !important;"),
            (UserSelect::All, "user-select:all !important;"),
        ] {
            let container = Container {
                str_id: Some("test-element".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "mobile".to_string(),
                    },
                    overrides: vec![OverrideItem::UserSelect(user_select)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_overflow_wrap_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (overflow_wrap, expected_css) in [
            (OverflowWrap::Normal, "overflow-wrap:normal !important;"),
            (
                OverflowWrap::BreakWord,
                "overflow-wrap:break-word !important;",
            ),
            (OverflowWrap::Anywhere, "overflow-wrap:anywhere !important;"),
        ] {
            let container = Container {
                str_id: Some("text-container".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "mobile".to_string(),
                    },
                    overrides: vec![OverrideItem::OverflowWrap(overflow_wrap)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_text_overflow_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "narrow".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(600)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (text_overflow, expected_css) in [
            (TextOverflow::Clip, "text-overflow:clip !important;"),
            (TextOverflow::Ellipsis, "text-overflow:ellipsis !important;"),
        ] {
            let container = Container {
                str_id: Some("truncate-text".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "narrow".to_string(),
                    },
                    overrides: vec![OverrideItem::TextOverflow(text_overflow)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_align_items_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "tablet".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(1024)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (align_items, expected_css) in [
            (AlignItems::Start, "align-items:start !important;"),
            (AlignItems::Center, "align-items:center !important;"),
            (AlignItems::End, "align-items:end !important;"),
        ] {
            let container = Container {
                str_id: Some("flex-container".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "tablet".to_string(),
                    },
                    overrides: vec![OverrideItem::AlignItems(align_items)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_text_align_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (text_align, expected_css) in [
            (TextAlign::Start, "text-align:start !important;"),
            (TextAlign::Center, "text-align:center !important;"),
            (TextAlign::End, "text-align:end !important;"),
            (TextAlign::Justify, "text-align:justify !important;"),
        ] {
            let container = Container {
                str_id: Some("text-content".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "mobile".to_string(),
                    },
                    overrides: vec![OverrideItem::TextAlign(text_align)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_white_space_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "narrow".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(500)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        for (white_space, expected_css) in [
            (WhiteSpace::Normal, "white-space:normal !important;"),
            (WhiteSpace::Preserve, "white-space:pre !important;"),
            (WhiteSpace::PreserveWrap, "white-space:pre-wrap !important;"),
        ] {
            let container = Container {
                str_id: Some("preformatted".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "narrow".to_string(),
                    },
                    overrides: vec![OverrideItem::WhiteSpace(white_space)],
                    default: None,
                }],
                ..Default::default()
            };

            let mut buffer = Vec::new();
            tag_renderer
                .reactive_conditions_to_css(&mut buffer, &container)
                .unwrap();
            let css = std::str::from_utf8(&buffer).unwrap();

            assert!(
                css.contains(expected_css),
                "Expected CSS to contain '{expected_css}', got: {css}"
            );
        }
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_additional_override_variants() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "desktop".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(1280)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        let container = Container {
            str_id: Some("variant-test".to_string()),
            element: hyperchad_transformer::Element::Div,
            overrides: vec![ConfigOverride {
                condition: OverrideCondition::ResponsiveTarget {
                    name: "desktop".to_string(),
                },
                overrides: vec![
                    OverrideItem::JustifyContent(JustifyContent::SpaceBetween),
                    OverrideItem::OverflowX(LayoutOverflow::Scroll),
                    OverrideItem::OverflowY(LayoutOverflow::Hidden),
                    OverrideItem::Cursor(Cursor::Pointer),
                    OverrideItem::Position(Position::Fixed),
                    OverrideItem::Background(Color {
                        r: 10,
                        g: 20,
                        b: 30,
                        a: None,
                    }),
                    OverrideItem::Color(Color {
                        r: 200,
                        g: 100,
                        b: 50,
                        a: None,
                    }),
                    OverrideItem::FontFamily(vec![
                        "Fira Code".to_string(),
                        "monospace".to_string(),
                    ]),
                    OverrideItem::FontWeight(FontWeight::Weight700),
                    OverrideItem::Flex(Flex {
                        grow: Number::Integer(2),
                        shrink: Number::Integer(1),
                        basis: Some(Number::IntegerPercent(50)),
                    }),
                    OverrideItem::BorderTop((
                        Color {
                            r: 255,
                            g: 0,
                            b: 0,
                            a: None,
                        },
                        Number::Integer(2),
                    )),
                    OverrideItem::TextDecoration(TextDecoration {
                        color: Some(Color {
                            r: 0,
                            g: 128,
                            b: 255,
                            a: None,
                        }),
                        line: vec![TextDecorationLine::Underline],
                        style: Some(TextDecorationStyle::Dotted),
                        thickness: Some(Number::Integer(2)),
                    }),
                ],
                default: None,
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        assert!(css.contains("justify-content:space-between !important;"));
        assert!(css.contains("overflow-x:scroll !important;"));
        assert!(css.contains("overflow-y:hidden !important;"));
        assert!(css.contains("cursor:pointer !important;"));
        assert!(css.contains("position:fixed !important;"));
        assert!(css.contains("background:rgb(10,20,30) !important;"));
        assert!(css.contains("color:rgb(200,100,50) !important;"));
        assert!(css.contains("font-family:Fira Code,monospace !important;"));
        assert!(css.contains("font-weight:700 !important;"));
        assert!(css.contains("flex-grow:2 !important;"));
        assert!(css.contains("flex-shrink:1 !important;"));
        assert!(css.contains("flex-basis:50% !important;"));
        assert!(css.contains("border-top:2px solid rgb(255,0,0) !important;"));
        assert!(css.contains("text-decoration-color:rgb(0,128,255) !important;"));
        assert!(css.contains("text-decoration-line:underline !important;"));
        assert!(css.contains("text-decoration-style:dotted !important;"));
        assert!(css.contains("text-decoration-thickness:2 !important;"));
    }

    #[test_log::test]
    fn test_reactive_conditions_to_css_nested_children_with_overrides() {
        let mut responsive_triggers = BTreeMap::new();
        responsive_triggers.insert(
            "mobile".to_string(),
            ResponsiveTrigger::MaxWidth(Number::Integer(768)),
        );

        let tag_renderer = DefaultHtmlTagRenderer {
            responsive_triggers,
            ..Default::default()
        };

        // Test that overrides in nested children are also rendered
        let container = Container {
            str_id: Some("parent".to_string()),
            element: hyperchad_transformer::Element::Div,
            children: vec![Container {
                str_id: Some("child".to_string()),
                element: hyperchad_transformer::Element::Div,
                overrides: vec![ConfigOverride {
                    condition: OverrideCondition::ResponsiveTarget {
                        name: "mobile".to_string(),
                    },
                    overrides: vec![OverrideItem::Hidden(true)],
                    default: None,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let mut buffer = Vec::new();
        tag_renderer
            .reactive_conditions_to_css(&mut buffer, &container)
            .unwrap();
        let css = std::str::from_utf8(&buffer).unwrap();

        // Should contain the child's override
        assert!(css.contains("#child{"));
        assert!(css.contains("display:none !important;"));
    }
}
