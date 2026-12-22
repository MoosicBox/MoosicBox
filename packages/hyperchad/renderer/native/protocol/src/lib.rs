//! The wire protocol between `HyperChad`'s native runtime and a platform UI toolkit.
//!
//! The runtime lays out the document in Rust and describes the result as a tree of
//! nodes. A toolkit (Android Views, Compose, `UIKit`, `SwiftUI`, Flutter, ...) mirrors
//! that tree with its own views and draws them; it never lays anything out itself.
//!
//! * The runtime sends [`Frame`]s: ordered [`Patch`]es that take the toolkit's tree
//!   from one revision to the next, or rebuild it from nothing when `reset` is set.
//! * The toolkit sends [`Input`]s: what the user did, in platform order.
//!
//! Rectangles are logical points relative to the parent node's border box, before
//! any scrolling. Scroll containers scroll natively and report their offsets back
//! with [`Input::Scroll`], so flinging needs no round trip through the runtime.
//!
//! [`codec`] encodes both directions in a compact binary form that every toolkit
//! language decodes with a few hundred lines. [`scene::Scene`] applies frames the
//! way a toolkit must, and is the reference every toolkit is tested against.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod codec;
pub mod scene;

/// The protocol version this crate speaks. A toolkit rejects any other version.
///
/// Fields are only ever added in a new version; existing fields and variants are
/// never reordered or repurposed.
pub const VERSION: u16 = 1;

/// A node's identity, stable for the node's whole life in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(pub u64);

/// A rectangle in logical points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left edge, relative to the parent's border box.
    pub x: f32,
    /// Top edge, relative to the parent's border box.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// A color with straight (not premultiplied) alpha.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha; 255 is opaque.
    pub a: u8,
}

/// One side of a border.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BorderSide {
    /// Width in logical points; zero draws nothing.
    pub width: f32,
    /// Color.
    pub color: Color,
}

/// How a node looks, apart from its content.
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    /// Fill behind the content, inside the border box.
    pub background: Option<Color>,
    /// Borders: top, right, bottom, left.
    pub borders: [BorderSide; 4],
    /// Corner radii: top-left, top-right, bottom-right, bottom-left.
    pub radii: [f32; 4],
    /// Padding inside the borders: top, right, bottom, left. A control's own
    /// content (a text field's value, say) sits inside it.
    pub padding: [f32; 4],
    /// Opacity of the node and its subtree, from 0 to 1.
    pub opacity: f32,
    /// Whether the node and its subtree are drawn. Hidden nodes keep their place.
    pub visible: bool,
    /// Whether children are clipped to the padding box.
    pub clip: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            background: None,
            borders: [BorderSide::default(); 4],
            radii: [0.0; 4],
            padding: [0.0; 4],
            opacity: 1.0,
            visible: true,
            clip: false,
        }
    }
}

/// Which axes a scroll container scrolls along.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScrollAxes {
    /// Scrolls horizontally.
    pub x: bool,
    /// Scrolls vertically.
    pub y: bool,
}

/// A scroll container: its children overflow and the toolkit scrolls them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    /// The axes the user can scroll.
    pub axes: ScrollAxes,
    /// Width of the scrolled content, which may exceed the node's own.
    pub content_width: f32,
    /// Height of the scrolled content.
    pub content_height: f32,
}

/// How text lines align within their box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextAlign {
    /// Start of the line.
    #[default]
    Start,
    /// Centered.
    Center,
    /// End of the line.
    End,
    /// Stretched to both edges.
    Justify,
}

/// What happens to text wider than its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextWrap {
    /// Wraps onto further lines at the box's width.
    #[default]
    Wrap,
    /// Stays on one line, clipped.
    NoWrap,
    /// Stays on one line, ending in an ellipsis.
    Ellipsis,
}

/// A run of text, laid out by the runtime and drawn by the toolkit.
///
/// The runtime measured this text with the toolkit's own text engine, so drawing
/// it in its node's rect with these properties wraps it the same way.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// The characters.
    pub content: String,
    /// Font family names, most preferred first; empty means the platform default.
    pub families: Vec<String>,
    /// Font size in logical points.
    pub size: f32,
    /// Font weight, 100 to 900.
    pub weight: u16,
    /// Italic.
    pub italic: bool,
    /// Color.
    pub color: Color,
    /// Line height in logical points; `None` uses the font's own.
    pub line_height: Option<f32>,
    /// Horizontal alignment.
    pub align: TextAlign,
    /// Wrapping.
    pub wrap: TextWrap,
    /// Underlined, as links usually are.
    pub underline: bool,
    /// Struck through.
    pub strikethrough: bool,
}

/// How an image fills its box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageFit {
    /// Stretched to the box.
    #[default]
    Fill,
    /// Scaled to fit inside, keeping its aspect ratio.
    Contain,
    /// Scaled to cover, keeping its aspect ratio, cropped.
    Cover,
    /// Its own size, unscaled.
    None,
}

/// An image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// Where the image comes from: an absolute `http(s)` URL the toolkit loads, or
    /// an app path the toolkit asks the runtime for.
    pub source: String,
    /// How it fills its box.
    pub fit: ImageFit,
    /// Text describing it, for accessibility.
    pub alt: Option<String>,
}

/// The kind of value a text field edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextFieldKind {
    /// Plain text.
    #[default]
    Text,
    /// Hidden characters.
    Password,
    /// An email address.
    Email,
    /// A number.
    Number,
    /// A telephone number.
    Tel,
    /// A URL.
    Url,
    /// A search query.
    Search,
    /// Several lines.
    Multiline,
}

/// A native control the toolkit provides, so editing, focus and accessibility are
/// the platform's own.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    /// A pressable button; its label is in its child nodes.
    Button {
        /// Whether it can be pressed.
        enabled: bool,
    },
    /// A link; its label is in its child nodes.
    Link {
        /// Where it leads.
        href: String,
    },
    /// An editable text field.
    TextField {
        /// What it edits.
        kind: TextFieldKind,
        /// The current value.
        value: String,
        /// Shown while empty.
        placeholder: Option<String>,
        /// Whether it can be edited.
        enabled: bool,
        /// The text style of the value.
        text: Text,
    },
    /// A checkbox.
    Checkbox {
        /// Whether it is checked.
        checked: bool,
        /// Whether it can be toggled.
        enabled: bool,
    },
    /// A choice from a list.
    Select {
        /// The labels of the choices.
        options: Vec<String>,
        /// The chosen one, if any.
        selected: Option<u32>,
        /// Whether it can be changed.
        enabled: bool,
        /// The text style of the chosen label.
        text: Text,
    },
}

/// One step of drawing on a canvas, in the canvas's own points from its
/// top-left corner. Toolkits replay a canvas's steps in order, onto a
/// transparent layer over the node's background.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CanvasOp {
    /// Lines from now on are this wide.
    StrokeWidth(f32),
    /// Lines and filled rectangles from now on are this color.
    StrokeColor(Color),
    /// A line from the first point to the second.
    Line([f32; 2], [f32; 2]),
    /// A rectangle between two corners, filled.
    FillRect([f32; 2], [f32; 2]),
    /// A rectangle between two corners, erased to transparent.
    ClearRect([f32; 2], [f32; 2]),
}

/// What a node shows inside its style.
#[derive(Clone, Debug, PartialEq)]
pub enum Content {
    /// Nothing but its style and children.
    None,
    /// Text.
    Text(Text),
    /// An image.
    Image(Image),
    /// A native control.
    Control(Control),
    /// A canvas: what the app drew on it.
    Canvas(Vec<CanvasOp>),
}

/// Everything about a node except where it is.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeData {
    /// How it looks.
    pub style: Style,
    /// What it shows.
    pub content: Content,
    /// Whether it scrolls its children.
    pub scroll: Option<Scroll>,
    /// Whether the runtime wants to hear when it is tapped or clicked.
    pub interactive: bool,
}

/// A node as inserted: its data and its rect.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// Where it is.
    pub rect: Rect,
    /// Everything else.
    pub data: NodeData,
}

/// One change to the toolkit's tree.
#[derive(Clone, Debug, PartialEq)]
pub enum Patch {
    /// Adds a new node as child `index` of `parent`, or as root `index`.
    Insert {
        /// The new node.
        id: NodeId,
        /// Its parent; `None` for a root.
        parent: Option<NodeId>,
        /// Its position among its siblings after insertion.
        index: u32,
        /// The node.
        node: Node,
    },
    /// Removes a node and its whole subtree.
    Remove {
        /// The node.
        id: NodeId,
    },
    /// Moves an existing node, keeping its subtree.
    Move {
        /// The node.
        id: NodeId,
        /// Its new parent; `None` for a root.
        parent: Option<NodeId>,
        /// Its position among its new siblings after the move.
        index: u32,
    },
    /// Replaces a node's data, keeping its rect and children.
    Update {
        /// The node.
        id: NodeId,
        /// The new data.
        data: NodeData,
    },
    /// Moves or resizes a node, keeping everything else.
    SetRect {
        /// The node.
        id: NodeId,
        /// The new rect.
        rect: Rect,
    },
    /// Scrolls a scroll container, as when the app reveals an element.
    SetScroll {
        /// The scroll container.
        id: NodeId,
        /// Horizontal offset.
        x: f32,
        /// Vertical offset.
        y: f32,
    },
    /// Sets what the window shows behind every node.
    SetBackground {
        /// The color, or the platform's default.
        color: Option<Color>,
    },
    /// Sets the window's title.
    SetTitle {
        /// The title.
        title: Option<String>,
    },
    /// Gives a text field the keyboard focus, or takes it away.
    Focus {
        /// The field, or `None` to clear focus.
        id: Option<NodeId>,
    },
}

/// The patches from one revision to the next.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    /// The revision these patches start from. The toolkit applies them only to
    /// that revision, and asks for a reset otherwise.
    pub base: u64,
    /// The revision these patches produce.
    pub revision: u64,
    /// Whether the toolkit discards its whole tree before applying the patches.
    pub reset: bool,
    /// The changes, in order.
    pub patches: Vec<Patch>,
}

/// Modifier keys held during an input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "Independent modifier keys")]
pub struct Modifiers {
    /// Alt (Option on Apple platforms).
    pub alt: bool,
    /// Control.
    pub ctrl: bool,
    /// Shift.
    pub shift: bool,
    /// The platform's shortcut modifier (Cmd on Apple platforms, Ctrl elsewhere).
    pub command: bool,
}

/// What a pointer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerPhase {
    /// Pressed.
    Down,
    /// Moved while pressed, or hovering.
    Move,
    /// Released.
    Up,
    /// Taken by the platform, as when a press becomes a scroll: no click follows.
    Cancel,
}

/// A pointer button. Touches report `Primary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerButton {
    /// The main button, or a touch.
    Primary,
    /// The secondary button.
    Secondary,
    /// The middle button.
    Middle,
}

/// What the app is doing, as far as the platform is concerned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// On screen and interactive.
    Resumed,
    /// Off screen or covered; the runtime may stop producing frames.
    Paused,
}

/// Something the user or the platform did.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// The window's size or density changed. Always the first input.
    Resize {
        /// Width in logical points.
        width: f32,
        /// Height in logical points.
        height: f32,
        /// Physical pixels per logical point.
        scale: f32,
    },
    /// A pointer pressed, moved, released or was cancelled.
    Pointer {
        /// Correlates one press with its moves and release; never reused.
        gesture: u64,
        /// What happened.
        phase: PointerPhase,
        /// Position in window logical points.
        x: f32,
        /// Position in window logical points.
        y: f32,
        /// The button.
        button: PointerButton,
        /// A finger rather than a mouse.
        touch: bool,
        /// Modifier keys held.
        modifiers: Modifiers,
    },
    /// A scroll container scrolled natively.
    Scroll {
        /// The scroll container.
        id: NodeId,
        /// Horizontal offset.
        x: f32,
        /// Vertical offset.
        y: f32,
    },
    /// A key went down or up.
    Key {
        /// The logical key, as the web names it (`Enter`, `ArrowLeft`, `a`).
        key: String,
        /// The physical key code, when the platform knows it.
        code: Option<String>,
        /// Pressed rather than released.
        pressed: bool,
        /// A repeat while held.
        repeat: bool,
        /// Modifier keys held.
        modifiers: Modifiers,
    },
    /// A text field's value changed while editing.
    TextChanged {
        /// The field.
        id: NodeId,
        /// Its whole new value.
        value: String,
    },
    /// A text field's value was committed: it lost focus or the user pressed enter.
    TextCommitted {
        /// The field.
        id: NodeId,
    },
    /// A checkbox was toggled.
    Toggled {
        /// The checkbox.
        id: NodeId,
        /// Whether it is now checked.
        checked: bool,
    },
    /// A choice was made in a select.
    Selected {
        /// The select.
        id: NodeId,
        /// The chosen option.
        index: u32,
    },
    /// A control was activated without a pointer, as by accessibility services.
    Activated {
        /// The control.
        id: NodeId,
    },
    /// A text field gained or lost the keyboard focus.
    Focused {
        /// The field, or `None` when nothing has focus.
        id: Option<NodeId>,
    },
    /// The platform's back action (Android's back gesture or button).
    Back,
    /// The app moved on or off screen.
    Lifecycle(Lifecycle),
    /// The toolkit's tree is not at the frame's base revision; send a reset frame.
    ResetRequested,
    /// The keyboard's return (Go, Done) key in a text field: submits its form,
    /// as pressing Enter in a browser does (implicit submission).
    Submit {
        /// The field.
        id: NodeId,
    },
    /// Go to `url`, as following a link to it does: the platform handed the app
    /// a link to one of its pages (a deep link).
    Open {
        /// The page, as a link names it (`/auth/callback?code=…`).
        url: String,
    },
}
