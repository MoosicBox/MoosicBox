//! Vanilla JavaScript renderer for the `HyperChad` framework.
//!
//! This crate provides an HTML renderer that generates interactive web applications using
//! vanilla JavaScript (no framework dependencies). It produces HTML with custom attributes
//! (e.g., `v-onclick`, `hx-get`) that are processed by the embedded `HyperChad` JavaScript
//! runtime to enable reactive behavior, DOM manipulation, and HTTP requests.
//!
//! # Main Components
//!
//! * [`VanillaJsTagRenderer`] - Converts `HyperChad` containers to HTML with JavaScript event handlers
//! * [`VanillaJsRenderer`] - Extends HTML rendering with server-sent events and canvas support
//! * `SCRIPT` - The embedded JavaScript runtime (available with `script` feature)
//! * [`SCRIPT_NAME`] - Filename for the JavaScript runtime file
//!
//! # Features
//!
//! * **Interactive elements** - Click, hover, resize, and keyboard event handlers
//! * **HTTP requests** - Support for GET, POST, PUT, DELETE, PATCH with htmx-style attributes
//! * **Server-sent events** - Real-time updates via SSE (requires `plugin-sse`)
//! * **Canvas rendering** - Dynamic canvas updates (requires `plugin-canvas`)
//! * **Content hashing** - Cache-busting filenames (requires `hash` feature)
//! * **Plugin system** - Modular features for routing, forms, UUID generation, etc.
//!
//! # Example
//!
//! ```rust
//! use hyperchad_renderer_vanilla_js::VanillaJsTagRenderer;
//! use hyperchad_renderer::HtmlTagRenderer;
//!
//! let renderer = VanillaJsTagRenderer::default();
//! // Use renderer to convert HyperChad containers to HTML
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{collections::BTreeMap, io::Write, sync::LazyLock};

use async_trait::async_trait;
use const_format::concatcp;
use hyperchad_renderer::{Color, HtmlTagRenderer, RendererEvent, View, canvas};
use hyperchad_renderer_html::{
    DefaultHtmlTagRenderer,
    extend::{ExtendHtmlRenderer, HtmlRendererEventPub},
    html::write_attr,
};
use hyperchad_transformer::{
    Container, ResponsiveTrigger,
    actions::{
        ActionEffect, ActionTrigger, ActionType, ElementTarget, InputActionType, LogLevel,
        StyleAction, Target,
        dsl::{BinaryOp, Block, Expression, Literal, MatchArm, Pattern, Statement, UnaryOp},
        logic::{Arithmetic, CalcValue, Condition, Value},
    },
    models::{LayoutDirection, Route, Visibility},
};
use maud::{DOCTYPE, PreEscaped, html};

static INSECURE_WARNING: LazyLock<()> = LazyLock::new(|| {
    #[cfg(all(not(debug_assertions), feature = "plugin-uuid-insecure"))]
    log::warn!(
        "The `plugin-uuid-insecure` feature is enabled. If this is a production service make sure to disable that feature and just use `plugin-uuid`"
    );
});

/// HTML tag renderer that generates vanilla JavaScript for hyperchad framework.
///
/// This renderer produces HTML with custom attributes (e.g., `v-onclick`, `hx-get`)
/// that are processed by the hyperchad JavaScript runtime to enable interactive behavior.
#[derive(Debug, Clone)]
pub struct VanillaJsTagRenderer {
    default: DefaultHtmlTagRenderer,
}

impl Default for VanillaJsTagRenderer {
    /// Creates a new vanilla JavaScript tag renderer with default settings.
    fn default() -> Self {
        Self {
            default: DefaultHtmlTagRenderer::default(),
        }
    }
}

const SCRIPT_NAME_STEM: &str = "hyperchad";
#[cfg(debug_assertions)]
const SCRIPT_NAME_EXTENSION: &str = "js";
#[cfg(not(debug_assertions))]
const SCRIPT_NAME_EXTENSION: &str = "min.js";

/// The filename of the hyperchad JavaScript runtime.
///
/// In debug builds, this is `"hyperchad.js"`. In release builds, this is `"hyperchad.min.js"`.
pub const SCRIPT_NAME: &str = concatcp!(SCRIPT_NAME_STEM, ".", SCRIPT_NAME_EXTENSION);

/// The request header that also carries a request's body, base64-encoded.
///
/// Android's `WebView` hands requests to an app's custom protocol over without
/// their body, so on Android the `plugin-tauri-event` script copies the body of
/// every request it sends to the app into this header. A Tauri protocol handler
/// reads the body from here when the request's own body is empty.
pub const TAURI_BODY_HEADER: &str = "x-hyperchad-body";

/// The embedded hyperchad JavaScript runtime source code.
///
/// This constant contains the full JavaScript source that implements the hyperchad
/// runtime for handling interactive elements, actions, and events. In debug builds,
/// this is the unminified source from `index.js`. In release builds, this is the
/// minified source from `index.min.js`.
///
/// Only available when the `script` feature is enabled.
#[cfg(all(debug_assertions, feature = "script"))]
pub const SCRIPT: &str = include_str!(concat!(
    env!("HYPERCHAD_VANILLA_JS_EMBED_SCRIPT_DIR"),
    "/index.js"
));

/// The embedded hyperchad JavaScript runtime source code.
///
/// This constant contains the full JavaScript source that implements the hyperchad
/// runtime for handling interactive elements, actions, and events. In debug builds,
/// this is the unminified source from `index.js`. In release builds, this is the
/// minified source from `index.min.js`.
///
/// Only available when the `script` feature is enabled.
#[cfg(all(not(debug_assertions), feature = "script"))]
pub const SCRIPT: &str = include_str!(concat!(
    env!("HYPERCHAD_VANILLA_JS_EMBED_SCRIPT_DIR"),
    "/index.min.js"
));

/// Content-hashed filename for the hyperchad JavaScript runtime.
///
/// This static computes an MD5 hash of the script content (including enabled plugin features)
/// and generates a filename like `"hyperchad-a1b2c3d4e5.js"` or `"hyperchad-a1b2c3d4e5.min.js"`.
/// The hash ensures browsers invalidate their cache when the script content changes.
///
/// Only available when both `hash` and `script` features are enabled.
#[cfg(all(feature = "hash", feature = "script"))]
pub static SCRIPT_NAME_HASHED: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    #[allow(unused_mut)]
    let mut bytes = SCRIPT.as_bytes().to_vec();

    #[cfg(feature = "plugin-nav")]
    bytes.extend(b"nav;");
    #[cfg(feature = "plugin-idiomorph")]
    bytes.extend(b"idiomorph;");
    #[cfg(feature = "plugin-sse")]
    bytes.extend(b"sse;");
    #[cfg(feature = "plugin-tauri-event")]
    bytes.extend(b"tauri-event;");
    #[cfg(all(not(feature = "plugin-uuid-insecure"), feature = "plugin-uuid"))]
    bytes.extend(b"uuid;");
    #[cfg(feature = "plugin-uuid-insecure")]
    bytes.extend(b"uuid-insecure;");
    #[cfg(feature = "plugin-routing")]
    bytes.extend(b"routing;");
    #[cfg(feature = "plugin-event")]
    bytes.extend(b"event;");
    #[cfg(feature = "plugin-canvas")]
    bytes.extend(b"canvas;");
    #[cfg(feature = "plugin-form")]
    bytes.extend(b"form;");
    #[cfg(feature = "plugin-actions-change")]
    bytes.extend(b"actions-change");
    #[cfg(feature = "plugin-actions-click")]
    bytes.extend(b"actions-click");
    #[cfg(feature = "plugin-actions-click-outside")]
    bytes.extend(b"actions-click-outside");
    #[cfg(feature = "plugin-actions-event")]
    bytes.extend(b"actions-event");
    #[cfg(feature = "plugin-actions-event-key-down")]
    bytes.extend(b"actions-event-key-down");
    #[cfg(feature = "plugin-actions-event-key-up")]
    bytes.extend(b"actions-event-key-up");
    #[cfg(feature = "plugin-actions-immediate")]
    bytes.extend(b"actions-immediate");
    #[cfg(feature = "plugin-actions-mouse-down")]
    bytes.extend(b"actions-mouse-down");
    #[cfg(feature = "plugin-actions-context-menu")]
    bytes.extend(b"actions-context-menu");
    #[cfg(feature = "plugin-actions-drop")]
    bytes.extend(b"actions-drop");
    #[cfg(feature = "plugin-actions-mouse-over")]
    bytes.extend(b"actions-mouse-over");
    #[cfg(feature = "plugin-actions-key-down")]
    bytes.extend(b"actions-key-down");
    #[cfg(feature = "plugin-actions-key-up")]
    bytes.extend(b"actions-key-up");
    #[cfg(feature = "plugin-actions-resize")]
    bytes.extend(b"actions-resize");
    #[cfg(feature = "plugin-http-events")]
    bytes.extend(b"http-events");

    let digest = md5::compute(&bytes);
    let digest = format!("{digest:x}");
    let hash = &digest[..10];
    format!("{SCRIPT_NAME_STEM}-{hash}.{SCRIPT_NAME_EXTENSION}")
});

/// Converts an arithmetic expression to JavaScript code.
///
/// Recursively translates hyperchad arithmetic operations (plus, minus, multiply, divide, min, max)
/// into their JavaScript equivalents, handling operator precedence with grouping parentheses.
fn arithmetic_to_js(value: &Arithmetic) -> String {
    let binary = |a, op, b| format!("{}{op}{}", operand_to_js(a), operand_to_js(b));

    match value {
        Arithmetic::Plus(a, b) => binary(a, '+', b),
        Arithmetic::Minus(a, b) => binary(a, '-', b),
        Arithmetic::Multiply(a, b) => binary(a, '*', b),
        Arithmetic::Divide(a, b) => binary(a, '/', b),
        Arithmetic::Min(a, b) => format!(
            "Math.min({},{})",
            value_to_js(a, false).0,
            value_to_js(b, false).0
        ),
        Arithmetic::Max(a, b) => format!(
            "Math.max({},{})",
            value_to_js(a, false).0,
            value_to_js(b, false).0
        ),
        Arithmetic::Grouping(x) => format!("({})", arithmetic_to_js(x)),
    }
}

/// An operand of an arithmetic operation, in parentheses if it would be read
/// another way without them.
fn operand_to_js(value: &Value) -> String {
    let js = value_to_js(value, false).0;
    let ambiguous = match value {
        Value::Arithmetic(x) => matches!(
            **x,
            Arithmetic::Plus(..)
                | Arithmetic::Minus(..)
                | Arithmetic::Multiply(..)
                | Arithmetic::Divide(..)
        ),
        Value::Real(x) => x.is_sign_negative(),
        _ => false,
    };
    if ambiguous { format!("({js})") } else { js }
}

/// A number as JS, which has other names than Rust for infinity.
fn number_to_js(value: &impl ToString) -> String {
    match value.to_string().as_str() {
        "inf" => "Infinity".to_string(),
        "-inf" => "-Infinity".to_string(),
        x => x.to_string(),
    }
}

/// Converts a calculated value to JavaScript code.
///
/// Translates hyperchad calculated values (event values, element dimensions, positions, etc.)
/// into JavaScript expressions that can be evaluated at runtime.
///
/// # Panics
///
/// Panics if `target` is `None` for value variants that have already been handled by early
/// returns (`EventValue`, `Key`, `MouseX`/`MouseY` without target). This is an internal logic
/// invariant that should never occur in practice.
fn calc_value_to_js(value: &CalcValue, serializable: bool) -> String {
    let target = match value {
        CalcValue::EventValue => {
            return if serializable {
                "{String:ctx.value}".to_string()
            } else {
                "ctx.value".to_string()
            };
        }
        CalcValue::Key { key } => return js_string(&key.to_string()),
        CalcValue::UiState { key } => {
            let value = format!("ctx.gus({})", js_string(key));
            return if serializable {
                format!("{{String:{value}}}")
            } else {
                value
            };
        }
        CalcValue::MouseX { target: None } => return "ctx.event.clientX".to_string(),
        CalcValue::MouseY { target: None } => return "ctx.event.clientY".to_string(),
        CalcValue::Visibility { target }
        | CalcValue::Display { target }
        | CalcValue::Id { target }
        | CalcValue::DataAttrValue { target, .. }
        | CalcValue::WidthPx { target }
        | CalcValue::HeightPx { target }
        | CalcValue::PositionX { target }
        | CalcValue::PositionY { target }
        | CalcValue::MouseX {
            target: Some(target),
        }
        | CalcValue::MouseY {
            target: Some(target),
        } => Some(element_target_to_js(target)),
    };

    target.map_or_else(
        || "null".to_string(),
        |target| match value {
            CalcValue::EventValue
            | CalcValue::Key { .. }
            | CalcValue::UiState { .. }
            | CalcValue::MouseX { target: None }
            | CalcValue::MouseY { target: None } => unreachable!(),
            CalcValue::Visibility { .. } => {
                format!("{target}[0]?.style.visibility")
            }
            CalcValue::Display { .. } => {
                format!("{target}[0]?.style.display")
            }
            CalcValue::Id { .. } => {
                format!("{target}[0]?.id")
            }
            CalcValue::DataAttrValue { attr, .. } => {
                use convert_case::{Case, Casing as _};
                let camel_case_attr = attr.to_case(Case::Camel);

                format!("{target}[0]?.dataset.{camel_case_attr}")
            }
            CalcValue::WidthPx { .. } => {
                format!("{target}[0]?.clientWidth")
            }
            CalcValue::HeightPx { .. } => {
                format!("{target}[0]?.clientHeight")
            }
            CalcValue::PositionX { .. } => {
                format!("{target}[0]?.getBoundingClientRect().left")
            }
            CalcValue::PositionY { .. } => {
                format!("{target}[0]?.getBoundingClientRect().top")
            }
            CalcValue::MouseX { .. } => {
                format!("(ctx.event.clientX-{target}[0]?.getBoundingClientRect().left)")
            }
            CalcValue::MouseY { .. } => {
                format!("(ctx.event.clientY-{target}[0]?.getBoundingClientRect().top)")
            }
        },
    )
}

/// Converts a hyperchad value to JavaScript code.
///
/// Translates various hyperchad value types (calculated values, arithmetic, strings, etc.)
/// into JavaScript expressions. Returns a tuple of (JavaScript code, equality flag) where
/// the equality flag indicates whether the value should use strict equality comparison.
fn value_to_js(value: &Value, serializable: bool) -> (String, bool) {
    match value {
        Value::Calc(calc_value) => (calc_value_to_js(calc_value, serializable), true),
        Value::Arithmetic(arithmetic) => (arithmetic_to_js(arithmetic), true),
        Value::Real(x) => (number_to_js(x), true),
        Value::Visibility(visibility) => (
            match visibility {
                Visibility::Visible => "'visible'".to_string(),
                Visibility::Hidden => "'hidden'".to_string(),
            },
            true,
        ),
        Value::Display(display) => ("'none'".to_string(), !*display),
        Value::LayoutDirection(layout_direction) => (
            match layout_direction {
                LayoutDirection::Row => "'row'".to_string(),
                LayoutDirection::Column => "'column'".to_string(),
            },
            true,
        ),
        Value::Key(key) => (js_string(&key.to_string()), true),
        Value::String(x) => (
            if serializable {
                format!("{{String:{}}}", js_string(x))
            } else {
                js_string(x)
            },
            true,
        ),
    }
}

/// Converts an action effect to JavaScript code.
///
/// Returns a tuple of (action code, optional reset code), as [`action_to_js`]
/// does. The reset waits for the effect's own delay, or else for `delay_off`,
/// the one of the effect around it.
fn action_effect_to_js(effect: &ActionEffect, delay_off: Option<u64>) -> (String, Option<String>) {
    let (action, reset) = action_to_js(&effect.action, true, effect.delay_off.or(delay_off));

    let action = if let Some(throttle) = effect.throttle {
        format!("ctx.throttle(()=>{{{action}}},{throttle});")
    } else {
        action
    };

    (action, reset)
}

/// Converts an action effect to a JavaScript attribute string.
///
/// The script runs the action, and its value is the script that undoes it. The
/// result is the script itself: `write_attr` escapes it, and only there.
fn action_effect_to_js_attr(effect: &ActionEffect) -> String {
    let (action, reset) = action_effect_to_js(effect, None);

    let reset = reset.map_or_else(String::new, |reset| {
        let reset = js_template(&reset);
        // What a branch adds is only known once it ran
        if action.contains(ADD_RESET) {
            format!("ctx.gr({reset})")
        } else {
            reset
        }
    });

    format!("{action}{reset}")
}

/// The call that adds the reset of a branch that is taken.
const ADD_RESET: &str = "ctx.ar(";

/// Converts actions that run one after another, given each with its code.
///
/// Returns a tuple of (action code, optional reset code), as [`action_to_js`]
/// does.
fn sequence_to_js<'a>(
    actions: impl Iterator<Item = (&'a ActionType, (String, Option<String>))>,
) -> (String, Option<String>) {
    let mut script = String::new();
    let mut all_resets = String::new();
    let mut has_reset = false;

    for (action, (js, reset)) in actions {
        if matches!(action, ActionType::Let { .. }) {
            // The reset runs by itself, so it needs its variables again
            all_resets.push_str(&js);
        } else if let Some(reset) = reset {
            has_reset = true;
            all_resets.push_str(&reset);
        }
        script.push_str(&js);
    }

    (script, has_reset.then_some(all_resets))
}

fn effects_to_js(effects: &[ActionEffect], delay_off: Option<u64>) -> (String, Option<String>) {
    sequence_to_js(
        effects
            .iter()
            .map(|x| (&x.action, action_effect_to_js(x, delay_off))),
    )
}

/// The actions of a branch, which add their reset when they run.
fn branch_to_js(effects: &[ActionEffect], delay_off: Option<u64>) -> (String, bool) {
    let (script, reset) = effects_to_js(effects, delay_off);
    let has_reset = reset.is_some();
    let add_reset = reset
        .filter(|reset| !reset.is_empty())
        .map_or_else(String::new, |reset| {
            format!("{ADD_RESET}{});", js_template(&reset))
        });

    (format!("{add_reset}{script}"), has_reset)
}

/// Converts an element target to JavaScript code.
///
/// Translates hyperchad element selectors (by ID, class, self, etc.) into JavaScript
/// expressions that return an array of matching DOM elements.
fn element_target_to_js(target: &ElementTarget) -> String {
    let class_selector = |class: &Target| match class {
        Target::Literal(class) => js_string(&format!(".{class}")),
        Target::Ref(name) => format!("'.'+{}", variable_to_js(name)),
    };

    match target {
        ElementTarget::ById(id) => format!("[document.getElementById({})]", target_to_js(id)),
        ElementTarget::Selector(selector) => format!(
            "Array.from(document.querySelectorAll({}))",
            target_to_js(selector)
        ),
        ElementTarget::Class(class) => format!(
            "Array.from(document.querySelectorAll({}))",
            class_selector(class)
        ),
        ElementTarget::ChildClass(class) => format!(
            "Array.from(ctx.element.querySelectorAll({}))",
            class_selector(class)
        ),
        ElementTarget::SelfTarget => "[ctx.element]".to_string(),
        ElementTarget::LastChild => {
            "(ctx.element.children.length>0?[ctx.element.children[ctx.element.children.length-1]]:[])"
                .to_string()
        }
        ElementTarget::Id(id) => {
            log::warn!("The numeric ID {id} of an action isn't in the HTML, so it has no effect");
            "[]".to_string()
        }
    }
}

fn target_to_js(target: &Target) -> String {
    match target {
        Target::Literal(value) => js_string(value),
        Target::Ref(name) => variable_to_js(name),
    }
}

/// Names that a variable can't have: those that JS reserves, and those that the
/// scripts themselves use.
const RESERVED_NAMES: &[&str] = &[
    "Array",
    "Infinity",
    "Math",
    "NaN",
    "arguments",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "console",
    "continue",
    "ctx",
    "debugger",
    "default",
    "delete",
    "do",
    "document",
    "else",
    "enum",
    "eval",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "navigate",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "triggerAction",
    "true",
    "try",
    "typeof",
    "undefined",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// The JS name of a variable.
fn variable_to_js(name: &str) -> String {
    let name = name.strip_prefix("r#").unwrap_or(name);
    if RESERVED_NAMES.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

/// Converts a binary operator to its JavaScript equivalent.
const fn binary_op_to_js(op: &BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Subtract => "-",
        BinaryOp::Multiply => "*",
        BinaryOp::Divide => "/",
        BinaryOp::Modulo => "%",
        BinaryOp::Equal => "==",
        BinaryOp::NotEqual => "!=",
        BinaryOp::Less => "<",
        BinaryOp::LessEqual => "<=",
        BinaryOp::Greater => ">",
        BinaryOp::GreaterEqual => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
    }
}

/// Converts a unary operator to its JavaScript equivalent.
const fn unary_op_to_js(op: &UnaryOp) -> &'static str {
    match op {
        UnaryOp::Not => "!",
        UnaryOp::Minus => "-",
        UnaryOp::Plus => "+",
        // JS has no references to values
        UnaryOp::Ref => "",
    }
}

/// Converts a hyperchad expression to a JavaScript expression.
///
/// Recursively translates hyperchad DSL expressions (literals, variables, function calls,
/// operators, etc.) into their JavaScript equivalents for runtime evaluation. `RawRust`
/// is taken to be JavaScript already.
fn expression_to_js(expr: &Expression) -> String {
    let list = |values: &[Expression]| {
        values
            .iter()
            .map(expression_to_js)
            .collect::<Vec<_>>()
            .join(",")
    };

    match expr {
        Expression::Literal(x) => literal_to_js(x),
        Expression::Variable(name) => match name.as_str() {
            "event_value" => "ctx.value".to_string(),
            "self" => "ctx.element".to_string(),
            name => name.rsplit_once("::").map_or_else(
                || variable_to_js(name),
                |(enum_name, variant)| variant_to_js(enum_name, variant),
            ),
        },
        Expression::ElementRef(selector) => {
            format!("document.querySelector({})", expression_to_js(selector))
        }
        Expression::ElementByIdRef(id) => {
            format!("document.getElementById({})", expression_to_js(id))
        }
        Expression::Call { function, args } => format!("{function}({})", list(args)),
        Expression::MethodCall {
            receiver,
            method,
            args,
        } => format!("{}.{method}({})", object_to_js(receiver), list(args)),
        Expression::Field { object, field } => format!("{}.{field}", object_to_js(object)),
        Expression::Binary { left, op, right } => format!(
            "({} {} {})",
            expression_to_js(left),
            binary_op_to_js(op),
            expression_to_js(right)
        ),
        Expression::Unary { op, expr } => {
            format!("({} {})", unary_op_to_js(op), expression_to_js(expr))
        }
        Expression::If {
            condition,
            then_branch,
            else_branch,
        } => format!(
            "({}?{}:{})",
            expression_to_js(condition),
            expression_to_js(then_branch),
            else_branch
                .as_ref()
                .map_or_else(|| "null".to_string(), |x| expression_to_js(x))
        ),
        Expression::Match { expr, arms } => match_to_js(expr, arms),
        Expression::Block(block) => {
            let mut statements = block.statements.iter().map(statement_to_js);
            // The last expression is the value of the block
            let value = if let Some(Statement::Expression(value)) = block.statements.last() {
                statements.next_back();
                expression_to_js(value)
            } else {
                "null".to_string()
            };
            let statements = statements.collect::<String>();
            format!("(()=>{{{statements}return {value};}})()")
        }
        Expression::Array(values) | Expression::Tuple(values) => format!("[{}]", list(values)),
        Expression::Range {
            start,
            end,
            inclusive,
        } => {
            let bound = |x: &Option<Box<Expression>>| {
                x.as_ref()
                    .map_or_else(|| "0".to_string(), |x| expression_to_js(x))
            };
            format!("ctx.range({},{},{inclusive})", bound(start), bound(end))
        }
        Expression::Closure { params, body } => {
            let params = params
                .iter()
                .map(|x| variable_to_js(x))
                .collect::<Vec<_>>()
                .join(",");
            format!("(({params})=>({}))", expression_to_js(body))
        }
        Expression::Grouping(x) => format!("({})", expression_to_js(x)),
        Expression::RawRust(code) => code.clone(),
    }
}

/// An expression to read a member of. `1.max` isn't one in JS.
fn object_to_js(object: &Expression) -> String {
    let js = expression_to_js(object);
    if matches!(
        object,
        Expression::Literal(Literal::Integer(_) | Literal::Float(_))
    ) {
        format!("({js})")
    } else {
        js
    }
}

fn literal_to_js(literal: &Literal) -> String {
    match literal {
        Literal::String(x) => js_string(x),
        Literal::Integer(x) => x.to_string(),
        Literal::Float(x) => number_to_js(x),
        Literal::Bool(x) => x.to_string(),
        Literal::Unit => "null".to_string(),
    }
}

/// The value of an enum variant: what the style has for a `Visibility`, and
/// what the variant is serialized as for any other.
fn variant_to_js(enum_name: &str, variant: &str) -> String {
    match (enum_name.rsplit("::").next(), variant) {
        (Some("Visibility"), "Visible") => "'visible'".to_string(),
        (Some("Visibility"), "Hidden") => "'hidden'".to_string(),
        _ => js_string(variant),
    }
}

/// Converts a match to an expression, which is `null` if no arm matches.
fn match_to_js(expr: &Expression, arms: &[MatchArm]) -> String {
    use std::fmt::Write as _;

    let mut js = String::new();
    for MatchArm { pattern, body } in arms {
        let body = expression_to_js(body);
        let _ = match pattern {
            Pattern::Literal(literal) => {
                write!(js, "if($m==={}){{return {body};}}", literal_to_js(literal))
            }
            Pattern::Variable(name) => {
                write!(js, "return (({})=>{body})($m);", variable_to_js(name))
            }
            Pattern::Wildcard => write!(js, "return {body};"),
            Pattern::Variant {
                enum_name,
                variant,
                fields,
            } if fields.is_empty() => write!(
                js,
                "if($m==={}){{return {body};}}",
                variant_to_js(enum_name, variant)
            ),
            // No value in the browser has fields to match
            Pattern::Variant { .. } => Ok(()),
        };
    }
    format!("(($m)=>{{{js}return null;}})({})", expression_to_js(expr))
}

/// Converts a statement of a block to JavaScript code.
fn statement_to_js(statement: &Statement) -> String {
    let block = |block: &Block| {
        block
            .statements
            .iter()
            .map(statement_to_js)
            .collect::<String>()
    };

    match statement {
        Statement::Expression(expr) => format!("{};", expression_to_js(expr)),
        Statement::Let { name, value } => let_to_js(name, value),
        Statement::If {
            condition,
            then_block,
            else_block,
        } => format!(
            "if({}){{{}}}else{{{}}}",
            expression_to_js(condition),
            block(then_block),
            else_block.as_ref().map_or_else(String::new, block)
        ),
        Statement::Match { expr, arms } => format!("{};", match_to_js(expr, arms)),
        Statement::For {
            pattern,
            iter,
            body,
        } => format!(
            "for(var {} of {}){{{}}}",
            variable_to_js(pattern),
            expression_to_js(iter),
            block(body)
        ),
        Statement::While { condition, body } => {
            format!("while({}){{{}}}", expression_to_js(condition), block(body))
        }
        Statement::Block(x) => format!("{{{}}}", block(x)),
    }
}

/// Declares a variable. Unlike `let`, `var` allows to declare it again.
fn let_to_js(name: &str, value: &Expression) -> String {
    format!(
        "var {}={};",
        variable_to_js(name),
        bound_element_id(value).unwrap_or_else(|| expression_to_js(value))
    )
}

/// The ID a `let` binds for an element reference (`element_by_id("id")` or
/// `element("#id")`). Methods on the variable target it by reference
/// (`Target::Ref`), which looks the ID up, as the shared action handler does.
fn bound_element_id(value: &Expression) -> Option<String> {
    match value {
        Expression::ElementByIdRef(id) => Some(expression_to_js(id)),
        Expression::ElementRef(selector) => match &**selector {
            Expression::Literal(Literal::String(selector)) => {
                selector.strip_prefix('#').map(js_string)
            }
            _ => None,
        },
        _ => None,
    }
}

/// `value` as a single-quoted JS string literal.
fn js_string(value: &str) -> String {
    let mut literal = String::with_capacity(value.len() + 2);
    literal.push('\'');
    for c in value.chars() {
        match c {
            '\\' => literal.push_str("\\\\"),
            '\'' => literal.push_str("\\'"),
            '\n' => literal.push_str("\\n"),
            '\r' => literal.push_str("\\r"),
            '<' => literal.push_str("\\x3c"),
            '`' => literal.push_str("\\x60"),
            '$' => literal.push_str("\\x24"),
            // The HTML parser doesn't keep it
            '\0' => literal.push_str("\\x00"),
            c => literal.push(c),
        }
    }
    literal.push('\'');
    literal
}

/// `script` as a JS template literal, which holds it exactly.
fn js_template(script: &str) -> String {
    let script = script
        .replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace('$', "\\$");
    format!("`{script}`")
}

/// The JSON of an app's action. A bare name, as in `custom("Play")`, is text.
fn custom_action_to_js(action: &str) -> String {
    let is_name = action.starts_with(|c: char| c.is_ascii_alphabetic())
        && action
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !matches!(action, "true" | "false" | "null");
    if is_name {
        js_string(action)
    } else {
        action.to_string()
    }
}

/// Converts a hyperchad action to JavaScript code.
///
/// Translates action types (style changes, navigation, logging, etc.) into JavaScript code
/// that can be executed in response to user interactions. Returns a tuple of (action code,
/// optional reset code) where reset code can be used to undo the action, after `delay_off`
/// milliseconds if given. It's empty if only branches of the action have something to undo,
/// which they add themselves.
#[allow(clippy::too_many_lines)]
fn action_to_js(
    action: &ActionType,
    trigger_action: bool,
    delay_off: Option<u64>,
) -> (String, Option<String>) {
    match action {
        ActionType::NoOp => (String::new(), None),
        ActionType::UiState { key, action } => (
            match action {
                hyperchad_transformer::actions::UiStateAction::Set(value) => {
                    format!("ctx.us({},{});", js_string(key), js_string(value))
                }
                hyperchad_transformer::actions::UiStateAction::Toggle(first, second) => format!(
                    "ctx.ust({},{},{});",
                    js_string(key),
                    js_string(first),
                    js_string(second)
                ),
            },
            None,
        ),
        ActionType::Let { name, value } => (let_to_js(name, value), None),
        ActionType::Input(action) => match action {
            InputActionType::Select { target } => {
                let target = element_target_to_js(target);
                (format!("ctx.cf({target},'select');"), None)
            }
            InputActionType::ScrollIntoView { target } => {
                let target = element_target_to_js(target);
                (format!("ctx.cf({target},'scrollIntoView');"), None)
            }
        },
        ActionType::Style { target, action } => {
            let target = element_target_to_js(target);
            let reset = |name| {
                let reset = format!("ctx.rs({target},'{name}');");
                Some(match delay_off {
                    Some(delay) => format!("ctx.delay(()=>{{{reset}}},{delay});"),
                    None => reset,
                })
            };

            match action {
                StyleAction::SetVisibility(visibility) => (
                    format!(
                        "ctx.ss({target},'visibility',{});",
                        match visibility {
                            Visibility::Visible => "'visible'",
                            Visibility::Hidden => "'hidden'",
                        },
                    ),
                    reset("visibility"),
                ),
                StyleAction::SetFocus(focus) => (
                    format!(
                        "ctx.cf({target},'{}');",
                        if *focus { "focus" } else { "blur" }
                    ),
                    None,
                ),
                StyleAction::SetDisplay(display) => (
                    if *display {
                        format!("ctx.ss({target},'display',null);")
                    } else {
                        format!("ctx.ss({target},'display','none');")
                    },
                    reset("display"),
                ),
                StyleAction::SetBackground(background) => (
                    format!(
                        "ctx.ss({target},'background',{});",
                        background
                            .as_ref()
                            .map_or_else(|| "null".to_string(), |color| js_string(color))
                    ),
                    reset("background"),
                ),
            }
        }
        ActionType::Multi(actions) => sequence_to_js(
            actions
                .iter()
                .map(|x| (x, action_to_js(x, true, delay_off))),
        ),
        ActionType::MultiEffect(effects) => effects_to_js(effects, delay_off),
        ActionType::Event {
            name: _name,
            action,
        } => action_to_js(action, true, delay_off),
        ActionType::Logic(logic) => {
            let expr = match &logic.condition {
                Condition::Eq(a, b) => {
                    let (a, a_eq) = value_to_js(a, false);
                    let (b, b_eq) = value_to_js(b, false);
                    format!("{}{}{}", a, if a_eq == b_eq { "===" } else { "!==" }, b)
                }
                Condition::Bool(b) => format!("{b}"),
            };
            let (if_true, true_reset) = branch_to_js(&logic.actions, delay_off);
            let (if_false, false_reset) = branch_to_js(&logic.else_actions, delay_off);

            (
                format!("if({expr}){{{if_true}}}else{{{if_false}}}"),
                (true_reset || false_reset).then(String::new),
            )
        }
        ActionType::Parameterized { action, value } => {
            let (action, reset) = action_to_js(action, false, delay_off);

            let action = action
                .strip_prefix("{action:")
                .and_then(|x| x.strip_suffix("}"))
                .unwrap_or(action.as_str());

            let action = format!("{{action:{action},value:{}}}", value_to_js(value, true).0);

            let action = if trigger_action {
                format!("triggerAction({action});")
            } else {
                action
            };

            (action, reset)
        }
        ActionType::Custom { action } => {
            let action = format!("{{action:{}}}", custom_action_to_js(action));

            let action = if trigger_action {
                format!("triggerAction({action});")
            } else {
                action
            };

            (action, None)
        }
        ActionType::Log { message, level } => (
            format!(
                "console.{}({});",
                match level {
                    LogLevel::Error => "error",
                    LogLevel::Warn => "warn",
                    LogLevel::Info => "log",
                    LogLevel::Debug => "debug",
                    LogLevel::Trace => "trace",
                },
                js_string(message)
            ),
            None,
        ),
        ActionType::Navigate { url } => (format!("navigate({});", js_string(url)), None),
    }
}

impl HtmlTagRenderer for VanillaJsTagRenderer {
    /// Registers a responsive trigger for conditional CSS rendering.
    ///
    /// Adds a named responsive trigger (e.g., for media queries or container queries) that can
    /// be referenced by containers to apply conditional styling based on viewport or element size.
    fn add_responsive_trigger(&mut self, name: String, trigger: ResponsiveTrigger) {
        self.default.responsive_triggers.insert(name, trigger);
    }

    fn responsive_triggers(&self) -> std::collections::BTreeMap<String, ResponsiveTrigger> {
        self.default.responsive_triggers.clone()
    }

    fn set_element_defaults(&mut self, defaults: hyperchad_renderer::ElementDefaults) {
        self.default.element_defaults = defaults;
    }

    fn set_initial_ui_state(&mut self, key: String, value: String) {
        self.default.ui_state.insert(key, value);
    }

    /// Renders HTML attributes for a container element.
    ///
    /// Generates HTML attributes including standard styling, interactive event handlers
    /// (e.g., `v-onclick`, `v-onmouseover`), and htmx HTTP attributes (e.g., `hx-get`,
    /// `hx-post`). This method extends the default HTML renderer with vanilla JavaScript
    /// interactivity features.
    ///
    /// # Errors
    ///
    /// Returns an error if writing to the output stream fails.
    #[allow(clippy::too_many_lines)]
    fn element_attrs_to_html(
        &self,
        f: &mut dyn Write,
        container: &Container,
        is_flex_child: bool,
    ) -> Result<(), std::io::Error> {
        self.default
            .element_attrs_to_html(f, container, is_flex_child)?;

        if let Some(route) = &container.route {
            match route {
                Route::Get {
                    route: path,
                    trigger,
                    target,
                    strategy,
                }
                | Route::Post {
                    route: path,
                    trigger,
                    target,
                    strategy,
                }
                | Route::Put {
                    route: path,
                    trigger,
                    target,
                    strategy,
                }
                | Route::Delete {
                    route: path,
                    trigger,
                    target,
                    strategy,
                }
                | Route::Patch {
                    route: path,
                    trigger,
                    target,
                    strategy,
                } => {
                    // Output hx-target (WHERE) if not SelfTarget
                    match target {
                        hyperchad_transformer::models::Selector::SelfTarget => {
                            // No hx-target attribute needed
                        }
                        target => {
                            write_attr(f, b"hx-target", target.to_string().as_bytes())?;
                        }
                    }

                    // Always output hx-swap (HOW)
                    write_attr(f, b"hx-swap", strategy.to_string().as_bytes())?;

                    // Output HTTP method
                    match route {
                        Route::Get { .. } => {
                            write_attr(f, b"hx-get", path.as_bytes())?;
                        }
                        Route::Post { .. } => {
                            write_attr(f, b"hx-post", path.as_bytes())?;
                        }
                        Route::Put { .. } => {
                            write_attr(f, b"hx-put", path.as_bytes())?;
                        }
                        Route::Delete { .. } => {
                            write_attr(f, b"hx-delete", path.as_bytes())?;
                        }
                        Route::Patch { .. } => {
                            write_attr(f, b"hx-patch", path.as_bytes())?;
                        }
                    }
                    if let Some(trigger) = trigger {
                        write_attr(f, b"hx-trigger", trigger.as_bytes())?;
                    }
                }
            }
        }

        for action in &container.actions {
            match &action.trigger {
                ActionTrigger::Click => {
                    write_attr(
                        f,
                        b"v-onclick",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::ClickOutside => {
                    write_attr(
                        f,
                        b"v-onclickoutside",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::MouseDown => {
                    write_attr(
                        f,
                        b"v-onmousedown",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::ContextMenu => {
                    write_attr(
                        f,
                        b"v-oncontextmenu",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Drop => {
                    write_attr(
                        f,
                        b"v-ondrop",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Hover => {
                    write_attr(
                        f,
                        b"v-onmouseover",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Change => {
                    write_attr(
                        f,
                        b"v-onchange",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Resize => {
                    write_attr(
                        f,
                        b"v-onresize",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Event(name) => {
                    write_attr(
                        f,
                        b"v-onevent",
                        format!("{name}:{}", action_effect_to_js_attr(&action.effect)).as_bytes(),
                    )?;
                }
                ActionTrigger::KeyDown => {
                    write_attr(
                        f,
                        b"v-onkeydown",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::Immediate => {
                    write_attr(
                        f,
                        b"v-onload",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpBeforeRequest => {
                    write_attr(
                        f,
                        b"v-http-before-request",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpAfterRequest => {
                    write_attr(
                        f,
                        b"v-http-after-request",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpRequestSuccess => {
                    write_attr(
                        f,
                        b"v-http-success",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpRequestError => {
                    write_attr(
                        f,
                        b"v-http-error",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpRequestAbort => {
                    write_attr(
                        f,
                        b"v-http-abort",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
                ActionTrigger::HttpRequestTimeout => {
                    write_attr(
                        f,
                        b"v-http-timeout",
                        action_effect_to_js_attr(&action.effect).as_bytes(),
                    )?;
                }
            }
        }

        Ok(())
    }

    /// Generates partial HTML for a container with responsive CSS.
    ///
    /// Converts the container's reactive conditions to CSS and prepends them to the content.
    /// This is typically used for AJAX/htmx responses that update part of the page.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// * Converting reactive conditions to CSS fails (should never occur with valid containers)
    /// * The generated CSS bytes are not valid UTF-8 (should never occur as CSS is ASCII)
    fn partial_html(
        &self,
        _headers: &BTreeMap<String, String>,
        container: &Container,
        content: String,
        _viewport: Option<&str>,
        _background: Option<Color>,
    ) -> String {
        let mut responsive_css = vec![];
        self.default
            .reactive_conditions_to_css(&mut responsive_css, container)
            .unwrap();
        let responsive_css = std::str::from_utf8(&responsive_css).unwrap();

        format!("{responsive_css}\n\n{content}")
    }

    /// Generates complete HTML document with head, body, and hyperchad JavaScript runtime.
    ///
    /// Creates a full HTML page including the document structure, metadata (title, description),
    /// stylesheets, the hyperchad JavaScript runtime, and responsive CSS. This is used for
    /// initial page loads or standalone HTML responses.
    ///
    /// # Panics
    ///
    /// Panics if:
    /// * Converting reactive conditions to CSS fails (should never occur with valid containers)
    /// * The generated CSS bytes are not valid UTF-8 (should never occur as CSS is ASCII)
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
        let mut responsive_css = vec![];
        self.default
            .reactive_conditions_to_css(&mut responsive_css, container)
            .unwrap();
        let responsive_css = std::str::from_utf8(&responsive_css).unwrap();
        let element_defaults_css =
            hyperchad_renderer_html::html::element_defaults_css(&self.default.element_defaults);
        let ui_state_script =
            hyperchad_renderer_html::html::ui_state_script(&self.default.ui_state);

        let background = background.map(|x| format!("background:rgb({},{},{})", x.r, x.g, x.b));
        let background = background.as_deref().unwrap_or("");

        #[cfg(all(feature = "hash", feature = "script"))]
        let script = html! { script src={"/js/"(SCRIPT_NAME_HASHED.as_str())} {} };
        #[cfg(not(all(feature = "hash", feature = "script")))]
        let script = html! { script src={"/js/"(SCRIPT_NAME)} {} };

        html! {
            (DOCTYPE)
            html style="height:100%" lang="en" {
                head {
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
                    (script)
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

/// Renderer implementation that extends HTML rendering with vanilla JavaScript capabilities.
///
/// This renderer implements the `ExtendHtmlRenderer` trait to enable server-sent events,
/// view updates, and canvas rendering in hyperchad applications using vanilla JavaScript.
#[derive(Debug, Clone, Copy)]
pub struct VanillaJsRenderer {}

impl Default for VanillaJsRenderer {
    /// Creates a new vanilla JavaScript renderer.
    fn default() -> Self {
        Self {}
    }
}

#[async_trait]
impl ExtendHtmlRenderer for VanillaJsRenderer {
    /// Emits a custom event through the renderer's event publisher.
    ///
    /// Publishes a [`RendererEvent::Event`] with the specified event name and optional value
    /// to all subscribed listeners via server-sent events or other transport mechanisms.
    ///
    /// # Errors
    ///
    /// Returns an error if publishing the event fails (e.g., channel closed or disconnected).
    async fn emit_event(
        &self,
        publisher: HtmlRendererEventPub,
        event_name: String,
        event_value: Option<String>,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        let () = *INSECURE_WARNING;

        publisher
            .publish(RendererEvent::Event {
                name: event_name,
                value: event_value,
            })
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
        Ok(())
    }

    /// Renders and publishes a view update through the renderer's event publisher.
    ///
    /// Converts the provided [`View`] into a [`RendererEvent::View`] and publishes it to all
    /// subscribed clients, enabling dynamic UI updates without full page reloads.
    ///
    /// # Errors
    ///
    /// Returns an error if publishing the view fails (e.g., channel closed or disconnected).
    async fn render(
        &self,
        publisher: HtmlRendererEventPub,
        view: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        let () = *INSECURE_WARNING;

        publisher
            .publish(RendererEvent::View(Box::new(view)))
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
        Ok(())
    }

    /// Renders and publishes a scoped view update through the renderer's event publisher.
    ///
    /// # Errors
    ///
    /// Returns an error if publishing the view fails.
    async fn render_scoped(
        &self,
        publisher: HtmlRendererEventPub,
        scope: String,
        view: View,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        let () = *INSECURE_WARNING;

        publisher
            .publish(RendererEvent::Scoped {
                scope,
                event: Box::new(RendererEvent::View(Box::new(view))),
            })
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
        Ok(())
    }

    /// Renders and publishes a canvas update through the renderer's event publisher.
    ///
    /// Converts the provided [`canvas::CanvasUpdate`] into a [`RendererEvent::CanvasUpdate`]
    /// and publishes it to subscribed clients, enabling real-time canvas rendering updates.
    ///
    /// # Errors
    ///
    /// Returns an error if publishing the canvas update fails (e.g., channel closed or disconnected).
    async fn render_canvas(
        &self,
        publisher: HtmlRendererEventPub,
        update: canvas::CanvasUpdate,
    ) -> Result<(), Box<dyn std::error::Error + Send + 'static>> {
        let () = *INSECURE_WARNING;

        publisher
            .publish(RendererEvent::CanvasUpdate(update))
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperchad_transformer::{
        actions::{
            ActionEffect, ActionType, ElementTarget, InputActionType, Key, LogLevel, StyleAction,
            Target,
            dsl::{BinaryOp, Expression, Literal, UnaryOp},
            logic::{Arithmetic, CalcValue, Condition, If, Value},
        },
        models::Visibility,
    };

    #[cfg(test)]
    mod arithmetic_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_arithmetic_plus() {
            let arithmetic = Arithmetic::Plus(Value::Real(10.0), Value::Real(20.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "10+20");
        }

        #[test_log::test]
        fn test_arithmetic_minus() {
            let arithmetic = Arithmetic::Minus(Value::Real(100.0), Value::Real(50.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "100-50");
        }

        #[test_log::test]
        fn test_arithmetic_multiply() {
            let arithmetic = Arithmetic::Multiply(Value::Real(5.0), Value::Real(3.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "5*3");
        }

        #[test_log::test]
        fn test_arithmetic_divide() {
            let arithmetic = Arithmetic::Divide(Value::Real(10.0), Value::Real(2.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "10/2");
        }

        #[test_log::test]
        fn test_arithmetic_min() {
            let arithmetic = Arithmetic::Min(Value::Real(10.0), Value::Real(20.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "Math.min(10,20)");
        }

        #[test_log::test]
        fn test_arithmetic_max() {
            let arithmetic = Arithmetic::Max(Value::Real(10.0), Value::Real(20.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "Math.max(10,20)");
        }

        #[test_log::test]
        fn test_arithmetic_grouping() {
            let inner = Arithmetic::Plus(Value::Real(1.0), Value::Real(2.0));
            let arithmetic = Arithmetic::Grouping(Box::new(inner));
            assert_eq!(arithmetic_to_js(&arithmetic), "(1+2)");
        }

        #[test_log::test]
        fn test_nested_arithmetic() {
            let inner = Arithmetic::Plus(Value::Real(1.0), Value::Real(2.0));
            let arithmetic =
                Arithmetic::Multiply(Value::Arithmetic(Box::new(inner)), Value::Real(3.0));
            assert_eq!(arithmetic_to_js(&arithmetic), "(1+2)*3");
        }

        #[test_log::test]
        fn test_arithmetic_deeply_nested_grouping() {
            // ((1 + 2) * 3)
            let plus = Arithmetic::Plus(Value::Real(1.0), Value::Real(2.0));
            let grouped_plus = Arithmetic::Grouping(Box::new(plus));
            let mult =
                Arithmetic::Multiply(Value::Arithmetic(Box::new(grouped_plus)), Value::Real(3.0));
            let outer_group = Arithmetic::Grouping(Box::new(mult));
            assert_eq!(arithmetic_to_js(&outer_group), "((1+2)*3)");
        }

        #[test_log::test]
        fn test_arithmetic_with_calc_value() {
            let calc = CalcValue::WidthPx {
                target: ElementTarget::SelfTarget,
            };
            let arithmetic = Arithmetic::Plus(Value::Calc(calc), Value::Real(10.0));
            let result = arithmetic_to_js(&arithmetic);
            assert!(result.contains("clientWidth"));
            assert!(result.contains("+10"));
        }

        #[test_log::test]
        fn test_arithmetic_min_max_nested() {
            // Math.min(Math.max(1, 2), 3)
            let inner_max = Arithmetic::Max(Value::Real(1.0), Value::Real(2.0));
            let outer_min =
                Arithmetic::Min(Value::Arithmetic(Box::new(inner_max)), Value::Real(3.0));
            assert_eq!(arithmetic_to_js(&outer_min), "Math.min(Math.max(1,2),3)");
        }
    }

    #[cfg(test)]
    mod calc_value_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_calc_value_event_value_serializable() {
            let calc = CalcValue::EventValue;
            assert_eq!(calc_value_to_js(&calc, true), "{String:ctx.value}");
        }

        #[test_log::test]
        fn test_calc_value_event_value_non_serializable() {
            let calc = CalcValue::EventValue;
            assert_eq!(calc_value_to_js(&calc, false), "ctx.value");
        }

        #[test_log::test]
        fn test_calc_value_key() {
            let calc = CalcValue::Key { key: Key::Enter };
            assert_eq!(calc_value_to_js(&calc, false), "'Enter'");
        }

        #[test_log::test]
        fn test_calc_value_mouse_x_no_target() {
            let calc = CalcValue::MouseX { target: None };
            assert_eq!(calc_value_to_js(&calc, false), "ctx.event.clientX");
        }

        #[test_log::test]
        fn test_calc_value_mouse_y_no_target() {
            let calc = CalcValue::MouseY { target: None };
            assert_eq!(calc_value_to_js(&calc, false), "ctx.event.clientY");
        }

        #[test_log::test]
        fn test_calc_value_id_with_literal_target() {
            let calc = CalcValue::Id {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.id"
            );
        }

        #[test_log::test]
        fn test_calc_value_width_px() {
            let calc = CalcValue::WidthPx {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.clientWidth"
            );
        }

        #[test_log::test]
        fn test_calc_value_height_px() {
            let calc = CalcValue::HeightPx {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.clientHeight"
            );
        }

        #[test_log::test]
        fn test_calc_value_position_x() {
            let calc = CalcValue::PositionX {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.getBoundingClientRect().left"
            );
        }

        #[test_log::test]
        fn test_calc_value_position_y() {
            let calc = CalcValue::PositionY {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.getBoundingClientRect().top"
            );
        }

        #[test_log::test]
        fn test_calc_value_mouse_x_with_target() {
            let calc = CalcValue::MouseX {
                target: Some(ElementTarget::ById(Target::Literal("myId".to_string()))),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "(ctx.event.clientX-[document.getElementById('myId')][0]?.getBoundingClientRect().left)"
            );
        }

        #[test_log::test]
        fn test_calc_value_mouse_y_with_target() {
            let calc = CalcValue::MouseY {
                target: Some(ElementTarget::ById(Target::Literal("myId".to_string()))),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "(ctx.event.clientY-[document.getElementById('myId')][0]?.getBoundingClientRect().top)"
            );
        }

        #[test_log::test]
        fn test_calc_value_data_attr_value() {
            let calc = CalcValue::DataAttrValue {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
                attr: "my-custom-attr".to_string(),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.dataset.myCustomAttr"
            );
        }

        #[test_log::test]
        fn test_calc_value_visibility() {
            let calc = CalcValue::Visibility {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.style.visibility"
            );
        }

        #[test_log::test]
        fn test_calc_value_display() {
            let calc = CalcValue::Display {
                target: ElementTarget::ById(Target::Literal("myId".to_string())),
            };
            assert_eq!(
                calc_value_to_js(&calc, false),
                "[document.getElementById('myId')][0]?.style.display"
            );
        }
    }

    #[cfg(test)]
    mod value_to_js_tests {
        use super::*;
        use hyperchad_transformer::models::LayoutDirection;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_value_real() {
            let value = Value::Real(42.5);
            assert_eq!(value_to_js(&value, false), ("42.5".to_string(), true));
        }

        #[test_log::test]
        fn test_value_string_serializable() {
            let value = Value::String("test".to_string());
            assert_eq!(
                value_to_js(&value, true),
                ("{String:'test'}".to_string(), true)
            );
        }

        #[test_log::test]
        fn test_value_string_non_serializable() {
            let value = Value::String("test".to_string());
            assert_eq!(value_to_js(&value, false), ("'test'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_key() {
            let value = Value::Key(Key::Escape);
            assert_eq!(value_to_js(&value, false), ("'Escape'".to_string(), true));
        }

        /// The browser compares `event.key` against the same string the shared
        /// handler compares a native key event value against.
        #[test_log::test]
        fn test_value_key_matches_shared_handler_string_form() {
            for key in [Key::Escape, Key::Space, Key::Slash, Key::Enter] {
                assert_eq!(
                    value_to_js(&Value::Key(key.clone()), false),
                    (format!("'{}'", key.as_str()), true)
                );
            }
            assert_eq!(value_to_js(&Value::Key(Key::Space), false).0, "' '");
            assert_eq!(value_to_js(&Value::Key(Key::Slash), false).0, "'/'");
        }

        #[test_log::test]
        fn test_value_visibility_visible() {
            let value = Value::Visibility(Visibility::Visible);
            assert_eq!(value_to_js(&value, false), ("'visible'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_visibility_hidden() {
            let value = Value::Visibility(Visibility::Hidden);
            assert_eq!(value_to_js(&value, false), ("'hidden'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_display_true() {
            let value = Value::Display(true);
            assert_eq!(value_to_js(&value, false), ("'none'".to_string(), false));
        }

        #[test_log::test]
        fn test_value_display_false() {
            let value = Value::Display(false);
            assert_eq!(value_to_js(&value, false), ("'none'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_layout_direction_row() {
            let value = Value::LayoutDirection(LayoutDirection::Row);
            assert_eq!(value_to_js(&value, false), ("'row'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_layout_direction_column() {
            let value = Value::LayoutDirection(LayoutDirection::Column);
            assert_eq!(value_to_js(&value, false), ("'column'".to_string(), true));
        }

        #[test_log::test]
        fn test_value_calc() {
            let value = Value::Calc(CalcValue::EventValue);
            assert_eq!(value_to_js(&value, false), ("ctx.value".to_string(), true));
        }

        #[test_log::test]
        fn test_value_arithmetic() {
            let arithmetic = Arithmetic::Plus(Value::Real(1.0), Value::Real(2.0));
            let value = Value::Arithmetic(Box::new(arithmetic));
            assert_eq!(value_to_js(&value, false), ("1+2".to_string(), true));
        }
    }

    #[cfg(test)]
    mod element_target_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_element_target_by_id_literal() {
            let target = ElementTarget::ById(Target::Literal("myElement".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "[document.getElementById('myElement')]"
            );
        }

        #[test_log::test]
        fn test_element_target_by_id_ref() {
            let target = ElementTarget::ById(Target::Ref("myRef".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "[document.getElementById(myRef)]"
            );
        }

        #[test_log::test]
        fn test_element_target_class_literal() {
            let target = ElementTarget::Class(Target::Literal("myClass".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(document.querySelectorAll('.myClass'))"
            );
        }

        #[test_log::test]
        fn test_element_target_class_ref() {
            let target = ElementTarget::Class(Target::Ref("myRef".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(document.querySelectorAll('.'+myRef))"
            );
        }

        #[test_log::test]
        fn test_element_target_child_class_literal() {
            let target = ElementTarget::ChildClass(Target::Literal("childClass".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(ctx.element.querySelectorAll('.childClass'))"
            );
        }

        #[test_log::test]
        fn test_element_target_child_class_ref() {
            let target = ElementTarget::ChildClass(Target::Ref("childRef".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(ctx.element.querySelectorAll('.'+childRef))"
            );
        }

        #[test_log::test]
        fn test_element_target_selector_literal() {
            let target = ElementTarget::Selector(Target::Literal(".my-class".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(document.querySelectorAll('.my-class'))"
            );
        }

        #[test_log::test]
        fn test_element_target_selector_ref() {
            let target = ElementTarget::Selector(Target::Ref("myVar".to_string()));
            assert_eq!(
                element_target_to_js(&target),
                "Array.from(document.querySelectorAll(myVar))"
            );
        }

        #[test_log::test]
        fn test_element_target_self() {
            let target = ElementTarget::SelfTarget;
            assert_eq!(element_target_to_js(&target), "[ctx.element]");
        }

        #[test_log::test]
        fn test_element_target_last_child() {
            let target = ElementTarget::LastChild;
            assert_eq!(
                element_target_to_js(&target),
                "(ctx.element.children.length>0?[ctx.element.children[ctx.element.children.length-1]]:[])"
            );
        }
    }

    #[cfg(test)]
    mod binary_op_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_binary_op_add() {
            assert_eq!(binary_op_to_js(&BinaryOp::Add), "+");
        }

        #[test_log::test]
        fn test_binary_op_subtract() {
            assert_eq!(binary_op_to_js(&BinaryOp::Subtract), "-");
        }

        #[test_log::test]
        fn test_binary_op_multiply() {
            assert_eq!(binary_op_to_js(&BinaryOp::Multiply), "*");
        }

        #[test_log::test]
        fn test_binary_op_divide() {
            assert_eq!(binary_op_to_js(&BinaryOp::Divide), "/");
        }

        #[test_log::test]
        fn test_binary_op_modulo() {
            assert_eq!(binary_op_to_js(&BinaryOp::Modulo), "%");
        }

        #[test_log::test]
        fn test_binary_op_equal() {
            assert_eq!(binary_op_to_js(&BinaryOp::Equal), "==");
        }

        #[test_log::test]
        fn test_binary_op_not_equal() {
            assert_eq!(binary_op_to_js(&BinaryOp::NotEqual), "!=");
        }

        #[test_log::test]
        fn test_binary_op_less() {
            assert_eq!(binary_op_to_js(&BinaryOp::Less), "<");
        }

        #[test_log::test]
        fn test_binary_op_less_equal() {
            assert_eq!(binary_op_to_js(&BinaryOp::LessEqual), "<=");
        }

        #[test_log::test]
        fn test_binary_op_greater() {
            assert_eq!(binary_op_to_js(&BinaryOp::Greater), ">");
        }

        #[test_log::test]
        fn test_binary_op_greater_equal() {
            assert_eq!(binary_op_to_js(&BinaryOp::GreaterEqual), ">=");
        }

        #[test_log::test]
        fn test_binary_op_and() {
            assert_eq!(binary_op_to_js(&BinaryOp::And), "&&");
        }

        #[test_log::test]
        fn test_binary_op_or() {
            assert_eq!(binary_op_to_js(&BinaryOp::Or), "||");
        }

        #[test_log::test]
        fn test_binary_op_bit_and() {
            assert_eq!(binary_op_to_js(&BinaryOp::BitAnd), "&");
        }

        #[test_log::test]
        fn test_binary_op_bit_or() {
            assert_eq!(binary_op_to_js(&BinaryOp::BitOr), "|");
        }

        #[test_log::test]
        fn test_binary_op_bit_xor() {
            assert_eq!(binary_op_to_js(&BinaryOp::BitXor), "^");
        }
    }

    #[cfg(test)]
    mod unary_op_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_unary_op_not() {
            assert_eq!(unary_op_to_js(&UnaryOp::Not), "!");
        }

        #[test_log::test]
        fn test_unary_op_minus() {
            assert_eq!(unary_op_to_js(&UnaryOp::Minus), "-");
        }

        #[test_log::test]
        fn test_unary_op_plus() {
            assert_eq!(unary_op_to_js(&UnaryOp::Plus), "+");
        }

        #[test_log::test]
        fn test_unary_op_ref() {
            assert_eq!(unary_op_to_js(&UnaryOp::Ref), "");
        }
    }

    #[cfg(test)]
    mod expression_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_expression_literal_string() {
            let expr = Expression::Literal(Literal::String("hello".to_string()));
            assert_eq!(expression_to_js(&expr), "'hello'");
        }

        #[test_log::test]
        fn test_expression_literal_integer() {
            let expr = Expression::Literal(Literal::Integer(42));
            assert_eq!(expression_to_js(&expr), "42");
        }

        #[test_log::test]
        fn test_expression_literal_float() {
            let expr = Expression::Literal(Literal::Float(3.15));
            assert_eq!(expression_to_js(&expr), "3.15");
        }

        #[test_log::test]
        fn test_expression_literal_bool_true() {
            let expr = Expression::Literal(Literal::Bool(true));
            assert_eq!(expression_to_js(&expr), "true");
        }

        #[test_log::test]
        fn test_expression_literal_bool_false() {
            let expr = Expression::Literal(Literal::Bool(false));
            assert_eq!(expression_to_js(&expr), "false");
        }

        #[test_log::test]
        fn test_expression_literal_unit() {
            let expr = Expression::Literal(Literal::Unit);
            assert_eq!(expression_to_js(&expr), "null");
        }

        #[test_log::test]
        fn test_expression_variable() {
            let expr = Expression::Variable("myVar".to_string());
            assert_eq!(expression_to_js(&expr), "myVar");
        }

        #[test_log::test]
        fn test_expression_element_ref_literal() {
            let expr = Expression::ElementRef(Box::new(Expression::Literal(Literal::String(
                "#myElement".to_string(),
            ))));
            assert_eq!(
                expression_to_js(&expr),
                "document.querySelector('#myElement')"
            );
        }

        #[test_log::test]
        fn test_expression_element_ref_variable() {
            let expr =
                Expression::ElementRef(Box::new(Expression::Variable("selector".to_string())));
            assert_eq!(expression_to_js(&expr), "document.querySelector(selector)");
        }

        #[test_log::test]
        fn test_expression_call() {
            let expr = Expression::Call {
                function: "console.log".to_string(),
                args: vec![Expression::Literal(Literal::String("test".to_string()))],
            };
            assert_eq!(expression_to_js(&expr), "console.log('test')");
        }

        #[test_log::test]
        fn test_expression_call_multiple_args() {
            let expr = Expression::Call {
                function: "sum".to_string(),
                args: vec![
                    Expression::Literal(Literal::Integer(1)),
                    Expression::Literal(Literal::Integer(2)),
                    Expression::Literal(Literal::Integer(3)),
                ],
            };
            assert_eq!(expression_to_js(&expr), "sum(1,2,3)");
        }

        #[test_log::test]
        fn test_expression_method_call() {
            let expr = Expression::MethodCall {
                receiver: Box::new(Expression::Variable("arr".to_string())),
                method: "push".to_string(),
                args: vec![Expression::Literal(Literal::Integer(5))],
            };
            assert_eq!(expression_to_js(&expr), "arr.push(5)");
        }

        #[test_log::test]
        fn test_expression_field() {
            let expr = Expression::Field {
                object: Box::new(Expression::Variable("obj".to_string())),
                field: "name".to_string(),
            };
            assert_eq!(expression_to_js(&expr), "obj.name");
        }

        #[test_log::test]
        fn test_expression_binary() {
            let expr = Expression::Binary {
                left: Box::new(Expression::Literal(Literal::Integer(5))),
                op: BinaryOp::Add,
                right: Box::new(Expression::Literal(Literal::Integer(3))),
            };
            assert_eq!(expression_to_js(&expr), "(5 + 3)");
        }

        #[test_log::test]
        fn test_expression_unary() {
            let expr = Expression::Unary {
                op: UnaryOp::Not,
                expr: Box::new(Expression::Variable("flag".to_string())),
            };
            assert_eq!(expression_to_js(&expr), "(! flag)");
        }

        #[test_log::test]
        fn test_expression_if_with_else() {
            let expr = Expression::If {
                condition: Box::new(Expression::Variable("condition".to_string())),
                then_branch: Box::new(Expression::Literal(Literal::Integer(1))),
                else_branch: Some(Box::new(Expression::Literal(Literal::Integer(0)))),
            };
            assert_eq!(expression_to_js(&expr), "(condition?1:0)");
        }

        #[test_log::test]
        fn test_expression_if_without_else() {
            let expr = Expression::If {
                condition: Box::new(Expression::Variable("condition".to_string())),
                then_branch: Box::new(Expression::Literal(Literal::Integer(1))),
                else_branch: None,
            };
            assert_eq!(expression_to_js(&expr), "(condition?1:null)");
        }

        #[test_log::test]
        fn test_expression_range_inclusive() {
            let expr = Expression::Range {
                start: Some(Box::new(Expression::Literal(Literal::Integer(1)))),
                end: Some(Box::new(Expression::Literal(Literal::Integer(10)))),
                inclusive: true,
            };
            assert_eq!(expression_to_js(&expr), "ctx.range(1,10,true)");
        }

        #[test_log::test]
        fn test_expression_range_exclusive() {
            let expr = Expression::Range {
                start: Some(Box::new(Expression::Literal(Literal::Integer(0)))),
                end: Some(Box::new(Expression::Literal(Literal::Integer(5)))),
                inclusive: false,
            };
            assert_eq!(expression_to_js(&expr), "ctx.range(0,5,false)");
        }

        #[test_log::test]
        fn test_expression_range_no_start() {
            let expr = Expression::Range {
                start: None,
                end: Some(Box::new(Expression::Literal(Literal::Integer(10)))),
                inclusive: false,
            };
            assert_eq!(expression_to_js(&expr), "ctx.range(0,10,false)");
        }

        #[test_log::test]
        fn test_expression_grouping() {
            let expr = Expression::Grouping(Box::new(Expression::Binary {
                left: Box::new(Expression::Literal(Literal::Integer(1))),
                op: BinaryOp::Add,
                right: Box::new(Expression::Literal(Literal::Integer(2))),
            }));
            assert_eq!(expression_to_js(&expr), "((1 + 2))");
        }

        #[test_log::test]
        fn test_expression_raw_rust() {
            let expr = Expression::RawRust("alert('custom');".to_string());
            assert_eq!(expression_to_js(&expr), "alert('custom');");
        }

        #[test_log::test]
        fn test_expression_range_no_end() {
            let expr = Expression::Range {
                start: Some(Box::new(Expression::Literal(Literal::Integer(5)))),
                end: None,
                inclusive: false,
            };
            assert_eq!(expression_to_js(&expr), "ctx.range(5,0,false)");
        }

        #[test_log::test]
        fn test_expression_call_no_args() {
            let expr = Expression::Call {
                function: "alert".to_string(),
                args: vec![],
            };
            assert_eq!(expression_to_js(&expr), "alert()");
        }

        #[test_log::test]
        fn test_expression_method_call_no_args() {
            let expr = Expression::MethodCall {
                receiver: Box::new(Expression::Variable("dialog".to_string())),
                method: "close".to_string(),
                args: vec![],
            };
            assert_eq!(expression_to_js(&expr), "dialog.close()");
        }

        #[test_log::test]
        fn test_expression_nested_field_access() {
            let expr = Expression::Field {
                object: Box::new(Expression::Field {
                    object: Box::new(Expression::Variable("a".to_string())),
                    field: "b".to_string(),
                }),
                field: "c".to_string(),
            };
            assert_eq!(expression_to_js(&expr), "a.b.c");
        }

        #[test_log::test]
        fn test_expression_complex_binary_chain() {
            // Test (1 + 2) * (3 - 4)
            let left = Expression::Binary {
                left: Box::new(Expression::Literal(Literal::Integer(1))),
                op: BinaryOp::Add,
                right: Box::new(Expression::Literal(Literal::Integer(2))),
            };
            let right = Expression::Binary {
                left: Box::new(Expression::Literal(Literal::Integer(3))),
                op: BinaryOp::Subtract,
                right: Box::new(Expression::Literal(Literal::Integer(4))),
            };
            let expr = Expression::Binary {
                left: Box::new(left),
                op: BinaryOp::Multiply,
                right: Box::new(right),
            };
            assert_eq!(expression_to_js(&expr), "((1 + 2) * (3 - 4))");
        }

        #[test_log::test]
        fn test_expression_unary_minus() {
            let expr = Expression::Unary {
                op: UnaryOp::Minus,
                expr: Box::new(Expression::Literal(Literal::Integer(42))),
            };
            assert_eq!(expression_to_js(&expr), "(- 42)");
        }
    }

    #[cfg(test)]
    mod action_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_action_noop() {
            let action = ActionType::NoOp;
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_let() {
            let action = ActionType::Let {
                name: "x".to_string(),
                value: Expression::Literal(Literal::Integer(42)),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "var x=42;");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_let_element_reference_binds_its_id() {
            for value in [
                Expression::ElementByIdRef(Box::new(Expression::Literal(Literal::String(
                    "dialog".to_string(),
                )))),
                Expression::ElementRef(Box::new(Expression::Literal(Literal::String(
                    "#dialog".to_string(),
                )))),
            ] {
                let action = ActionType::Let {
                    name: "dialog".to_string(),
                    value,
                };
                let (result, _) = action_to_js(&action, true, None);
                assert_eq!(result, "var dialog='dialog';");
            }
        }

        #[test_log::test]
        fn test_action_input_scroll_into_view() {
            let action = ActionType::scroll_into_view_by_id(Target::Literal("now".to_string()));
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.cf([document.getElementById('now')],'scrollIntoView');"
            );
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_input_select() {
            let action = ActionType::Input(InputActionType::Select {
                target: ElementTarget::ById(Target::Literal("myInput".to_string())),
            });
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.cf([document.getElementById('myInput')],'select');"
            );
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_style_set_visibility_visible() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetVisibility(Visibility::Visible),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'visibility','visible');"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'visibility');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_style_set_visibility_hidden() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetVisibility(Visibility::Hidden),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'visibility','hidden');"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'visibility');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_style_set_focus() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetFocus(true),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "ctx.cf([document.getElementById('elem')],'focus');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_style_set_blur() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetFocus(false),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "ctx.cf([document.getElementById('elem')],'blur');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn ui_state_actions_and_reads_call_the_page_store() {
            let (set, reset) =
                action_to_js(&ActionType::set_ui_state("sidebar", "it's"), true, None);
            assert_eq!(set, "ctx.us('sidebar','it\\'s');");
            assert_eq!(reset, None);

            let (toggle, _) = action_to_js(
                &ActionType::toggle_ui_state("sidebar", "expanded", "collapsed"),
                true,
                None,
            );
            assert_eq!(toggle, "ctx.ust('sidebar','expanded','collapsed');");

            let read = hyperchad_transformer::actions::logic::get_ui_state("sidebar");
            assert_eq!(calc_value_to_js(&read, false), "ctx.gus('sidebar')");
        }

        #[test_log::test]
        fn test_action_style_set_display_true() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetDisplay(true),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'display',null);"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'display');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_style_set_display_false() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetDisplay(false),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'display','none');"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'display');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_style_set_background_color() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetBackground(Some("red".to_string())),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'background','red');"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'background');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_style_set_background_none() {
            let action = ActionType::Style {
                target: ElementTarget::ById(Target::Literal("elem".to_string())),
                action: StyleAction::SetBackground(None),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "ctx.ss([document.getElementById('elem')],'background',null);"
            );
            assert_eq!(
                reset,
                Some("ctx.rs([document.getElementById('elem')],'background');".to_string())
            );
        }

        #[test_log::test]
        fn test_action_log_error() {
            let action = ActionType::Log {
                message: "Error occurred".to_string(),
                level: LogLevel::Error,
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.error('Error occurred');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_log_warn() {
            let action = ActionType::Log {
                message: "Warning".to_string(),
                level: LogLevel::Warn,
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.warn('Warning');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_log_info() {
            let action = ActionType::Log {
                message: "Info".to_string(),
                level: LogLevel::Info,
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('Info');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_log_debug() {
            let action = ActionType::Log {
                message: "Debug".to_string(),
                level: LogLevel::Debug,
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.debug('Debug');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_log_trace() {
            let action = ActionType::Log {
                message: "Trace".to_string(),
                level: LogLevel::Trace,
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.trace('Trace');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_log_escapes_quotes() {
            let action = ActionType::Log {
                message: "Message with \"quotes\"".to_string(),
                level: LogLevel::Info,
            };
            let (result, _) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('Message with \"quotes\"');");
        }

        #[test_log::test]
        fn test_action_navigate() {
            let action = ActionType::Navigate {
                url: "/home".to_string(),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "navigate('/home');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_empty() {
            let action = ActionType::Multi(vec![]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_single() {
            let action = ActionType::Multi(vec![ActionType::Log {
                message: "test".to_string(),
                level: LogLevel::Info,
            }]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('test');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_multiple() {
            let action = ActionType::Multi(vec![
                ActionType::Log {
                    message: "first".to_string(),
                    level: LogLevel::Info,
                },
                ActionType::Log {
                    message: "second".to_string(),
                    level: LogLevel::Info,
                },
            ]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('first');console.log('second');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_logic_eq_true() {
            let action = ActionType::Logic(If {
                condition: Condition::Eq(Value::Real(5.0), Value::Real(5.0)),
                actions: vec![ActionEffect {
                    action: ActionType::Log {
                        message: "equal".to_string(),
                        level: LogLevel::Info,
                    },
                    throttle: None,
                    delay_off: None,
                    unique: None,
                }],
                else_actions: vec![],
            });
            let (result, _) = action_to_js(&action, true, None);
            assert!(result.contains("if(5===5)"));
            assert!(result.contains("console.log('equal');"));
        }

        #[test_log::test]
        fn test_action_logic_bool() {
            let action = ActionType::Logic(If {
                condition: Condition::Bool(true),
                actions: vec![ActionEffect {
                    action: ActionType::Log {
                        message: "true".to_string(),
                        level: LogLevel::Info,
                    },
                    throttle: None,
                    delay_off: None,
                    unique: None,
                }],
                else_actions: vec![ActionEffect {
                    action: ActionType::Log {
                        message: "false".to_string(),
                        level: LogLevel::Info,
                    },
                    throttle: None,
                    delay_off: None,
                    unique: None,
                }],
            });
            let (result, _) = action_to_js(&action, true, None);
            assert!(result.contains("if(true)"));
            assert!(result.contains("console.log('true');"));
            assert!(result.contains("else"));
            assert!(result.contains("console.log('false');"));
        }

        #[test_log::test]
        fn test_action_custom() {
            let action = ActionType::Custom {
                action: "customAction()".to_string(),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "triggerAction({action:customAction()});");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_custom_trigger_false() {
            let action = ActionType::Custom {
                action: "customAction()".to_string(),
            };
            let (result, reset) = action_to_js(&action, false, None);
            assert_eq!(result, "{action:customAction()}");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_custom_string_literal() {
            let action = ActionType::Custom {
                action: "'increment'".to_string(),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "triggerAction({action:'increment'});");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_event_wraps_inner_action() {
            let inner_action = ActionType::Log {
                message: "event triggered".to_string(),
                level: LogLevel::Info,
            };
            let action = ActionType::Event {
                name: "myEvent".to_string(),
                action: Box::new(inner_action),
            };
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('event triggered');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_effect_empty() {
            let action = ActionType::MultiEffect(vec![]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_effect_single() {
            let action = ActionType::MultiEffect(vec![ActionEffect {
                action: ActionType::Log {
                    message: "test".to_string(),
                    level: LogLevel::Info,
                },
                throttle: None,
                delay_off: None,
                unique: None,
            }]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "console.log('test');");
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_multi_effect_with_reset() {
            let action = ActionType::MultiEffect(vec![ActionEffect {
                action: ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetVisibility(Visibility::Hidden),
                },
                throttle: None,
                delay_off: None,
                unique: None,
            }]);
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(result, "ctx.ss([ctx.element],'visibility','hidden');");
            assert!(reset.is_some());
            assert!(
                reset
                    .unwrap()
                    .contains("ctx.rs([ctx.element],'visibility');")
            );
        }

        #[test_log::test]
        fn test_action_multi_with_reset() {
            let action = ActionType::Multi(vec![
                ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetVisibility(Visibility::Hidden),
                },
                ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetDisplay(false),
                },
            ]);
            let (result, reset) = action_to_js(&action, true, None);
            assert!(result.contains("visibility"));
            assert!(result.contains("display"));
            assert!(reset.is_some());
            let reset_str = reset.unwrap();
            assert!(reset_str.contains("visibility"));
            assert!(reset_str.contains("display"));
        }

        #[test_log::test]
        fn test_action_parameterized_trigger_false() {
            let action = ActionType::Parameterized {
                action: Box::new(ActionType::Custom {
                    action: "someAction".to_string(),
                }),
                value: Value::Real(42.0),
            };
            let (result, reset) = action_to_js(&action, false, None);
            // When trigger_action is false, it should not wrap with triggerAction()
            assert!(!result.starts_with("triggerAction("));
            assert!(result.contains("someAction"));
            assert!(result.contains("42"));
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_logic_eq_mixed_equality_flags() {
            // Test the case where equality flags differ, producing !== instead of ===
            // Display(true) returns eq=false, Display(false) returns eq=true
            let action = ActionType::Logic(If {
                condition: Condition::Eq(Value::Display(true), Value::Display(false)),
                actions: vec![ActionEffect {
                    action: ActionType::NoOp,
                    throttle: None,
                    delay_off: None,
                    unique: None,
                }],
                else_actions: vec![],
            });
            let (result, _) = action_to_js(&action, true, None);
            // a_eq=false, b_eq=true, so a_eq != b_eq produces !==
            assert!(result.contains("!=="), "Expected !== but got: {result}");
        }

        #[test_log::test]
        fn test_action_logic_with_reset_produces_empty_reset_string() {
            // Test that when any branch has actions with reset, we get Some("")
            let action = ActionType::Logic(If {
                condition: Condition::Bool(true),
                actions: vec![ActionEffect {
                    action: ActionType::Style {
                        target: ElementTarget::SelfTarget,
                        action: StyleAction::SetVisibility(Visibility::Visible),
                    },
                    throttle: None,
                    delay_off: None,
                    unique: None,
                }],
                else_actions: vec![],
            });
            let (result, reset) = action_to_js(&action, true, None);
            assert_eq!(
                result,
                "if(true){ctx.ar(`ctx.rs([ctx.element],'visibility');`);ctx.ss([ctx.element],'visibility','visible');}else{}"
            );
            // Logic actions return Some("") when there are resets
            assert_eq!(reset, Some(String::new()));
        }
    }

    #[cfg(test)]
    mod action_effect_to_js_attr_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_action_effect_basic() {
            let effect = ActionEffect {
                action: ActionType::Log {
                    message: "test".to_string(),
                    level: LogLevel::Info,
                },
                throttle: None,
                delay_off: None,
                unique: None,
            };
            let result = action_effect_to_js_attr(&effect);
            assert_eq!(result, "console.log('test');");
        }

        #[test_log::test]
        fn test_action_effect_with_throttle() {
            let effect = ActionEffect {
                action: ActionType::Log {
                    message: "test".to_string(),
                    level: LogLevel::Info,
                },
                throttle: Some(100),
                delay_off: None,
                unique: None,
            };
            let result = action_effect_to_js_attr(&effect);
            assert_eq!(result, "ctx.throttle(()=>{console.log('test');},100);");
        }

        #[test_log::test]
        fn test_action_effect_with_delay_off() {
            let effect = ActionEffect {
                action: ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetVisibility(Visibility::Visible),
                },
                throttle: None,
                delay_off: Some(500),
                unique: None,
            };
            let result = action_effect_to_js_attr(&effect);
            assert!(result.contains("ctx.delay("));
            assert!(result.contains(",500);"));
        }

        #[test_log::test]
        fn test_action_effect_with_both_throttle_and_delay() {
            let effect = ActionEffect {
                action: ActionType::Style {
                    target: ElementTarget::SelfTarget,
                    action: StyleAction::SetVisibility(Visibility::Visible),
                },
                throttle: Some(100),
                delay_off: Some(500),
                unique: None,
            };
            let result = action_effect_to_js_attr(&effect);
            assert!(result.contains("ctx.throttle("));
            assert!(result.contains("ctx.delay("));
        }
    }

    #[cfg(test)]
    mod integration_tests {
        use super::*;
        use hyperchad_transformer::{Number, ResponsiveTrigger};
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_script_name_debug() {
            #[cfg(debug_assertions)]
            assert_eq!(SCRIPT_NAME, "hyperchad.js");
        }

        #[test_log::test]
        fn test_script_name_release() {
            #[cfg(not(debug_assertions))]
            assert_eq!(SCRIPT_NAME, "hyperchad.min.js");
        }

        #[test_log::test]
        fn test_vanilla_js_tag_renderer_default() {
            let renderer = VanillaJsTagRenderer::default();
            assert!(renderer.default.responsive_triggers.is_empty());
        }

        #[test_log::test]
        fn test_add_responsive_trigger() {
            let mut renderer = VanillaJsTagRenderer::default();
            let trigger = ResponsiveTrigger::MaxWidth(Number::from(768));
            renderer.add_responsive_trigger("mobile".to_string(), trigger);
            assert!(renderer.default.responsive_triggers.contains_key("mobile"));
        }
    }

    #[cfg(test)]
    mod element_attrs_to_html_tests {
        use super::*;
        use hyperchad_renderer::HtmlTagRenderer;
        use hyperchad_transformer::models::{Route, Selector, SwapStrategy};
        use hyperchad_transformer::{
            Container,
            actions::{Action, ActionEffect, ActionTrigger, ActionType, LogLevel},
        };

        fn render_attrs(container: &Container) -> String {
            let renderer = VanillaJsTagRenderer::default();
            let mut buf = Vec::new();
            renderer
                .element_attrs_to_html(&mut buf, container, false)
                .expect("render failed");
            String::from_utf8(buf).expect("invalid utf8")
        }

        /// The value a browser reads for `attr`.
        fn attr_value(html: &str, attr: &str) -> String {
            let (_, value) = html.split_once(&format!(" {attr}=\"")).unwrap();
            let (value, _) = value.split_once('"').unwrap();
            html_escape::decode_html_entities(value).into_owned()
        }

        fn click(effect: impl Into<ActionEffect>) -> String {
            let html = render_attrs(&Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Click,
                    effect: effect.into(),
                }],
                ..Default::default()
            });
            assert!(!html.contains(['<', '>']), "{html}");
            attr_value(&html, "v-onclick")
        }

        #[test_log::test]
        fn routes_read_back_as_they_were() {
            let route = "/search?q=\"'<é>&page=1%27";
            let html = render_attrs(&Container {
                route: Some(Route::Post {
                    route: route.to_string(),
                    trigger: Some("\"><b>".to_string()),
                    target: Selector::Id("a\"b".to_string()),
                    strategy: SwapStrategy::This,
                }),
                ..Default::default()
            });

            assert_eq!(attr_value(&html, "hx-post"), route);
            assert_eq!(attr_value(&html, "hx-trigger"), "\"><b>");
            assert_eq!(attr_value(&html, "hx-target"), "#a\"b");
        }

        #[test_log::test]
        fn text_in_an_action_stays_text() {
            let text = "'\"&\\%27`${a}<b>é\n";
            let js = r#"'\'"&\\%27\x60\x24{a}\x3cb>é\n'"#;

            assert_eq!(
                click(ActionType::Navigate {
                    url: text.to_string()
                }),
                format!("navigate({js});")
            );
            assert_eq!(
                click(ActionType::Log {
                    message: text.to_string(),
                    level: LogLevel::Info
                }),
                format!("console.log({js});")
            );
            // What undoes it is a script in a template literal
            assert_eq!(
                click(ActionType::hide_by_id("a'\\b")),
                r"ctx.ss([document.getElementById('a\'\\b')],'visibility','hidden');".to_string()
                    + r"`ctx.rs([document.getElementById('a\\'\\\\b')],'visibility');`"
            );
        }

        #[test_log::test]
        fn custom_actions_stay_as_they_are() {
            let action = r#"{"name":"a\"&<%27\\%","n":7 % 2}"#;
            assert_eq!(
                click(ActionType::Custom {
                    action: action.to_string()
                }),
                r#"triggerAction({action:{"name":"a\"&<%27\\%","n":7 % 2}});"#
            );
        }

        #[test_log::test]
        fn test_route_get_with_self_target() {
            let container = Container {
                route: Some(Route::Get {
                    route: "/api/data".to_string(),
                    trigger: None,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::This,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-swap="this""#));
            assert!(result.contains(r#"hx-get="/api/data""#));
            // SelfTarget should NOT generate hx-target
            assert!(!result.contains("hx-target"));
        }

        #[test_log::test]
        fn test_route_get_with_id_target() {
            let container = Container {
                route: Some(Route::Get {
                    route: "/api/data".to_string(),
                    trigger: None,
                    target: Selector::Id("myTarget".to_string()),
                    strategy: SwapStrategy::Children,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("hx-target=\"#myTarget\""));
            assert!(result.contains("hx-swap=\"children\""));
            assert!(result.contains("hx-get=\"/api/data\""));
        }

        #[test_log::test]
        fn test_route_get_with_trigger() {
            let container = Container {
                route: Some(Route::Get {
                    route: "/api/data".to_string(),
                    trigger: Some("click".to_string()),
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::This,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-trigger="click""#));
        }

        #[test_log::test]
        fn test_route_post() {
            let container = Container {
                route: Some(Route::Post {
                    route: "/api/submit".to_string(),
                    trigger: None,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::BeforeEnd,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-post="/api/submit""#));
            assert!(result.contains(r#"hx-swap="beforeend""#));
        }

        #[test_log::test]
        fn test_route_put() {
            let container = Container {
                route: Some(Route::Put {
                    route: "/api/update".to_string(),
                    trigger: None,
                    target: Selector::Class("target-class".to_string()),
                    strategy: SwapStrategy::AfterBegin,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-put="/api/update""#));
            assert!(result.contains(r#"hx-target=".target-class""#));
            assert!(result.contains(r#"hx-swap="afterbegin""#));
        }

        #[test_log::test]
        fn test_route_delete() {
            let container = Container {
                route: Some(Route::Delete {
                    route: "/api/remove".to_string(),
                    trigger: None,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::Delete,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-delete="/api/remove""#));
            assert!(result.contains(r#"hx-swap="delete""#));
        }

        #[test_log::test]
        fn test_route_patch() {
            let container = Container {
                route: Some(Route::Patch {
                    route: "/api/patch".to_string(),
                    trigger: Some("change".to_string()),
                    target: Selector::ChildClass("child".to_string()),
                    strategy: SwapStrategy::None,
                }),
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains(r#"hx-patch="/api/patch""#));
            assert!(result.contains(r#"hx-target="&gt; .child""#));
            assert!(result.contains(r#"hx-swap="none""#));
            assert!(result.contains(r#"hx-trigger="change""#));
        }

        #[test_log::test]
        fn test_action_click_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Click,
                    effect: ActionEffect {
                        action: ActionType::Log {
                            message: "clicked".to_string(),
                            level: LogLevel::Info,
                        },
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onclick="));
            assert!(result.contains("console.log"));
        }

        #[test_log::test]
        fn test_action_click_outside_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::ClickOutside,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onclickoutside="));
        }

        #[test_log::test]
        fn test_action_context_menu_and_drop_triggers() {
            let action = |trigger| Action {
                trigger,
                effect: ActionEffect {
                    action: ActionType::NoOp,
                    throttle: None,
                    delay_off: None,
                    unique: None,
                },
            };
            let container = Container {
                actions: vec![
                    action(ActionTrigger::ContextMenu),
                    action(ActionTrigger::Drop),
                ],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-oncontextmenu="));
            assert!(result.contains("v-ondrop="));
        }

        #[test_log::test]
        fn test_action_mousedown_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::MouseDown,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onmousedown="));
        }

        #[test_log::test]
        fn test_action_hover_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Hover,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onmouseover="));
        }

        #[test_log::test]
        fn test_action_change_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Change,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onchange="));
        }

        #[test_log::test]
        fn test_action_resize_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Resize,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onresize="));
        }

        #[test_log::test]
        fn test_action_event_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Event("customEvent".to_string()),
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onevent="));
            assert!(result.contains("customEvent:"));
        }

        #[test_log::test]
        fn test_action_keydown_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::KeyDown,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onkeydown="));
        }

        #[test_log::test]
        fn test_action_immediate_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::Immediate,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onload="));
        }

        #[test_log::test]
        fn test_action_http_before_request_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpBeforeRequest,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-before-request="));
        }

        #[test_log::test]
        fn test_action_http_after_request_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpAfterRequest,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-after-request="));
        }

        #[test_log::test]
        fn test_action_http_success_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpRequestSuccess,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-success="));
        }

        #[test_log::test]
        fn test_action_http_error_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpRequestError,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-error="));
        }

        #[test_log::test]
        fn test_action_http_abort_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpRequestAbort,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-abort="));
        }

        #[test_log::test]
        fn test_action_http_timeout_trigger() {
            let container = Container {
                actions: vec![Action {
                    trigger: ActionTrigger::HttpRequestTimeout,
                    effect: ActionEffect {
                        action: ActionType::NoOp,
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-http-timeout="));
        }

        #[test_log::test]
        fn test_multiple_actions() {
            let container = Container {
                actions: vec![
                    Action {
                        trigger: ActionTrigger::Click,
                        effect: ActionEffect {
                            action: ActionType::Log {
                                message: "clicked".to_string(),
                                level: LogLevel::Info,
                            },
                            throttle: None,
                            delay_off: None,
                            unique: None,
                        },
                    },
                    Action {
                        trigger: ActionTrigger::Hover,
                        effect: ActionEffect {
                            action: ActionType::Log {
                                message: "hovered".to_string(),
                                level: LogLevel::Debug,
                            },
                            throttle: None,
                            delay_off: None,
                            unique: None,
                        },
                    },
                ],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("v-onclick="));
            assert!(result.contains("v-onmouseover="));
        }

        #[test_log::test]
        fn test_route_and_actions_combined() {
            let container = Container {
                route: Some(Route::Get {
                    route: "/api/data".to_string(),
                    trigger: None,
                    target: Selector::SelfTarget,
                    strategy: SwapStrategy::This,
                }),
                actions: vec![Action {
                    trigger: ActionTrigger::Click,
                    effect: ActionEffect {
                        action: ActionType::Log {
                            message: "before fetch".to_string(),
                            level: LogLevel::Info,
                        },
                        throttle: None,
                        delay_off: None,
                        unique: None,
                    },
                }],
                ..Default::default()
            };
            let result = render_attrs(&container);
            assert!(result.contains("hx-get="));
            assert!(result.contains("v-onclick="));
        }
    }

    #[cfg(test)]
    mod additional_action_to_js_tests {
        use super::*;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_action_parameterized_trigger_true() {
            let action = ActionType::Parameterized {
                action: Box::new(ActionType::Custom {
                    action: "myAction".to_string(),
                }),
                value: Value::Real(100.0),
            };
            let (result, reset) = action_to_js(&action, true, None);
            // When trigger_action is true, it should wrap with triggerAction()
            assert!(
                result.starts_with("triggerAction("),
                "Expected triggerAction wrapper, got: {result}"
            );
            assert!(result.contains("myAction"));
            assert!(result.contains("100"));
            assert_eq!(reset, None);
        }

        #[test_log::test]
        fn test_action_parameterized_with_string_value() {
            let action = ActionType::Parameterized {
                action: Box::new(ActionType::Custom {
                    action: "sendMessage".to_string(),
                }),
                value: Value::String("hello".to_string()),
            };
            let (result, _) = action_to_js(&action, true, None);
            assert!(result.contains("sendMessage"));
            assert!(result.contains("{String:'hello'}"));
        }

        #[test_log::test]
        fn test_action_custom_escapes_special_chars() {
            let action = ActionType::Custom {
                action: "action<with>special\"chars\"".to_string(),
            };
            let (result, _) = action_to_js(&action, true, None);
            // Only writing it as an attribute encodes it
            assert_eq!(
                result,
                "triggerAction({action:action<with>special\"chars\"});"
            );
        }
    }

    #[cfg(test)]
    mod additional_calc_value_tests {
        use super::*;
        use hyperchad_transformer::actions::Key;
        use pretty_assertions::assert_eq;

        #[test_log::test]
        fn test_calc_value_key_variants() {
            // Test various key values
            assert_eq!(
                calc_value_to_js(&CalcValue::Key { key: Key::Enter }, false),
                "'Enter'"
            );
            assert_eq!(
                calc_value_to_js(&CalcValue::Key { key: Key::Escape }, false),
                "'Escape'"
            );
            assert_eq!(
                calc_value_to_js(&CalcValue::Key { key: Key::ArrowUp }, false),
                "'ArrowUp'"
            );
            assert_eq!(
                calc_value_to_js(
                    &CalcValue::Key {
                        key: Key::ArrowDown
                    },
                    false
                ),
                "'ArrowDown'"
            );
            assert_eq!(
                calc_value_to_js(
                    &CalcValue::Key {
                        key: Key::ArrowLeft
                    },
                    false
                ),
                "'ArrowLeft'"
            );
            assert_eq!(
                calc_value_to_js(
                    &CalcValue::Key {
                        key: Key::ArrowRight
                    },
                    false
                ),
                "'ArrowRight'"
            );
        }

        #[test_log::test]
        fn test_calc_value_data_attr_various_casing() {
            // Test that data attribute names are properly converted to camelCase
            let calc = CalcValue::DataAttrValue {
                target: ElementTarget::SelfTarget,
                attr: "my-custom-data".to_string(),
            };
            let result = calc_value_to_js(&calc, false);
            assert!(
                result.contains(".dataset.myCustomData"),
                "Expected camelCase conversion, got: {result}"
            );
        }

        #[test_log::test]
        fn test_calc_value_data_attr_already_camel() {
            let calc = CalcValue::DataAttrValue {
                target: ElementTarget::SelfTarget,
                attr: "alreadyCamel".to_string(),
            };
            let result = calc_value_to_js(&calc, false);
            assert!(result.contains(".dataset.alreadyCamel"));
        }

        #[test_log::test]
        fn test_calc_value_with_class_target() {
            let calc = CalcValue::WidthPx {
                target: ElementTarget::Class(Target::Literal("myClass".to_string())),
            };
            let result = calc_value_to_js(&calc, false);
            assert!(result.contains("querySelectorAll('.myClass')"));
            assert!(result.contains("clientWidth"));
        }

        #[test_log::test]
        fn test_calc_value_with_child_class_target() {
            let calc = CalcValue::HeightPx {
                target: ElementTarget::ChildClass(Target::Literal("childClass".to_string())),
            };
            let result = calc_value_to_js(&calc, false);
            assert!(result.contains("ctx.element.querySelectorAll('.childClass')"));
            assert!(result.contains("clientHeight"));
        }

        #[test_log::test]
        fn test_calc_value_with_ref_target() {
            let calc = CalcValue::PositionX {
                target: ElementTarget::ById(Target::Ref("myRef".to_string())),
            };
            let result = calc_value_to_js(&calc, false);
            assert!(result.contains("[document.getElementById(myRef)]"));
            assert!(result.contains("getBoundingClientRect().left"));
        }
    }

    #[cfg(test)]
    mod html_generation_tests {
        use super::*;
        use hyperchad_renderer::{Color, HtmlTagRenderer};
        use hyperchad_transformer::Container;
        use std::collections::BTreeMap;

        #[test_log::test]
        fn test_partial_html_basic() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let content = "<div>Test content</div>".to_string();
            let headers = BTreeMap::new();

            let result = renderer.partial_html(&headers, &container, content.clone(), None, None);

            // Should contain the content
            assert!(result.contains(&content));
            // Should have the newline separator between css and content
            assert!(result.contains("\n\n"));
        }

        #[test_log::test]
        fn test_partial_html_preserves_content() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let content = "<p>Special chars: &amp; &lt; &gt;</p>".to_string();
            let headers = BTreeMap::new();

            let result = renderer.partial_html(&headers, &container, content.clone(), None, None);

            // Content should be preserved exactly
            assert!(result.ends_with(&content));
        }

        #[test_log::test]
        fn test_root_html_basic_structure() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let content = "<div>Body content</div>".to_string();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
                &headers,
                &container,
                content.clone(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                &[],
            );

            // Should have DOCTYPE
            assert!(result.contains("<!DOCTYPE html>"));
            // Should have html tag with height style and lang attribute
            assert!(result.contains("<html"));
            assert!(result.contains("lang=\"en\""));
            // Should have head section
            assert!(result.contains("<head>"));
            assert!(result.contains("</head>"));
            // Should have body section
            assert!(result.contains("<body"));
            assert!(result.contains("</body>"));
            // Should contain the content
            assert!(result.contains(&content));
            // Should have the script tag for hyperchad.js
            assert!(result.contains("hyperchad"));
            assert!(result.contains(".js"));
        }

        #[test_log::test]
        fn test_root_html_with_title() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                None,
                None,
                Some("My Page Title"),
                None,
                &[],
                &[],
                &[],
            );

            assert!(result.contains("<title>My Page Title</title>"));
        }

        #[test_log::test]
        fn test_root_html_with_description() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                None,
                None,
                None,
                Some("This is a page description"),
                &[],
                &[],
                &[],
            );

            assert!(result.contains("meta"));
            assert!(result.contains("name=\"description\""));
            assert!(result.contains("content=\"This is a page description\""));
        }

        #[test_log::test]
        fn test_root_html_with_viewport() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                Some("width=device-width, initial-scale=1"),
                None,
                None,
                None,
                &[],
                &[],
                &[],
            );

            assert!(result.contains("meta"));
            assert!(result.contains("name=\"viewport\""));
            assert!(result.contains("content=\"width=device-width, initial-scale=1\""));
        }

        #[test_log::test]
        fn test_root_html_with_background_color() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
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

            // Should include background color in body style
            assert!(result.contains("background:rgb(255,128,64)"));
        }

        #[test_log::test]
        fn test_root_html_with_css_urls() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let css_urls = vec![
                "https://example.com/styles.css".to_string(),
                "https://cdn.example.com/other.css".to_string(),
            ];

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                None,
                None,
                None,
                None,
                &css_urls,
                &[],
                &[],
            );

            assert!(result.contains("link"));
            assert!(result.contains("rel=\"stylesheet\""));
            assert!(result.contains("href=\"https://example.com/styles.css\""));
            assert!(result.contains("href=\"https://cdn.example.com/other.css\""));
        }

        #[test_log::test]
        fn test_root_html_with_css_paths() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let css_paths = vec!["/css/main.css".to_string(), "/css/theme.css".to_string()];

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                None,
                None,
                None,
                None,
                &[],
                &css_paths,
                &[],
            );

            assert!(result.contains("href=\"/css/main.css\""));
            assert!(result.contains("href=\"/css/theme.css\""));
        }

        #[test_log::test]
        fn test_root_html_with_inline_css() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let inline_css = vec![
                ".custom { color: red; }".to_string(),
                ".another { font-size: 16px; }".to_string(),
            ];

            let result = renderer.root_html(
                &headers,
                &container,
                String::new(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                &inline_css,
            );

            assert!(result.contains("<style>.custom { color: red; }</style>"));
            assert!(result.contains("<style>.another { font-size: 16px; }</style>"));
        }

        #[test_log::test]
        fn test_root_html_with_all_options() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
                &headers,
                &container,
                "<main>Content</main>".to_string(),
                Some("width=device-width"),
                Some(Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: None,
                }),
                Some("Full Test"),
                Some("Testing all options"),
                &["https://example.com/external.css".to_string()],
                &["/local.css".to_string()],
                &[".inline { display: block; }".to_string()],
            );

            // Verify all options are included
            assert!(result.contains("<!DOCTYPE html>"));
            assert!(result.contains("<title>Full Test</title>"));
            assert!(result.contains("content=\"Testing all options\""));
            assert!(result.contains("content=\"width=device-width\""));
            assert!(result.contains("background:rgb(0,0,0)"));
            assert!(result.contains("href=\"https://example.com/external.css\""));
            assert!(result.contains("href=\"/local.css\""));
            assert!(result.contains(".inline { display: block; }"));
            assert!(result.contains("<main>Content</main>"));
        }

        #[test_log::test]
        fn test_root_html_default_body_styles() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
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

            // Should include default body margin reset
            assert!(result.contains("margin: 0"));
            // Should include overflow: hidden for body in default styles
            assert!(result.contains("overflow: hidden"));
            // Body should have height:100% and overflow:auto
            assert!(result.contains("height:100%"));
        }

        #[test_log::test]
        fn test_root_html_includes_remove_button_styles() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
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

            // Should include the .remove-button-styles class
            assert!(result.contains(".remove-button-styles"));
            assert!(result.contains("background: none"));
            assert!(result.contains("border: none"));
            assert!(result.contains("cursor: pointer"));
        }

        #[test_log::test]
        fn test_root_html_includes_remove_table_styles() {
            let renderer = VanillaJsTagRenderer::default();
            let container = Container::default();
            let headers = BTreeMap::new();

            let result = renderer.root_html(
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

            // Should include the table.remove-table-styles rules
            assert!(result.contains("table.remove-table-styles"));
            assert!(result.contains("border-collapse: collapse"));
        }
    }
}
