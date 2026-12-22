//! Binary encoding of [`Frame`]s and [`Input`]s.
//!
//! Every message starts with the four bytes `HCNP`, the [`VERSION`](crate::VERSION)
//! as a little-endian `u16`, and a kind byte (1 for a frame, 2 for an input). Then:
//!
//! * unsigned integers are LEB128 varints, `f32`s are 4 little-endian bytes;
//! * booleans and enum tags are one byte; tags number variants in declaration order;
//! * strings and lists are a varint length followed by their items (UTF-8 bytes
//!   for strings);
//! * an option is a byte, 0 for none or 1 followed by the value;
//! * structs are their fields in declaration order.
//!
//! A decoder rejects trailing bytes, unknown tags, invalid UTF-8 and other versions.

use crate::{
    BorderSide, CanvasOp, Color, Content, Control, Frame, Image, ImageFit, Input, Lifecycle,
    Modifiers, Node, NodeData, NodeId, Patch, PointerButton, PointerPhase, Rect, Scroll,
    ScrollAxes, Style, Text, TextAlign, TextFieldKind, TextWrap, VERSION,
};

/// The bytes every message starts with.
pub const MAGIC: [u8; 4] = *b"HCNP";

const KIND_FRAME: u8 = 1;
const KIND_INPUT: u8 = 2;

/// Why bytes could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The message does not start with [`MAGIC`].
    Magic,
    /// The message speaks another protocol version.
    Version(u16),
    /// The message is not the expected kind.
    Kind(u8),
    /// The message ended early.
    Truncated,
    /// The message continues after its end.
    Trailing,
    /// A field holds a value that is not allowed.
    Invalid(&'static str),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Magic => f.write_str("not a HyperChad native protocol message"),
            Self::Version(version) => write!(f, "unsupported protocol version {version}"),
            Self::Kind(kind) => write!(f, "unexpected message kind {kind}"),
            Self::Truncated => f.write_str("message ended early"),
            Self::Trailing => f.write_str("message continues after its end"),
            Self::Invalid(field) => write!(f, "invalid {field}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Encodes a frame.
#[must_use]
pub fn encode_frame(frame: &Frame) -> Vec<u8> {
    let mut writer = Writer::new(KIND_FRAME);
    writer.frame(frame);
    writer.0
}

/// Decodes a frame.
///
/// # Errors
///
/// * [`DecodeError`] if `bytes` is not exactly one valid frame message
pub fn decode_frame(bytes: &[u8]) -> Result<Frame, DecodeError> {
    let mut reader = Reader::new(bytes, KIND_FRAME)?;
    let frame = reader.frame()?;
    reader.finish()?;
    Ok(frame)
}

/// Encodes an input.
#[must_use]
pub fn encode_input(input: &Input) -> Vec<u8> {
    let mut writer = Writer::new(KIND_INPUT);
    writer.input(input);
    writer.0
}

/// Decodes an input.
///
/// # Errors
///
/// * [`DecodeError`] if `bytes` is not exactly one valid input message
pub fn decode_input(bytes: &[u8]) -> Result<Input, DecodeError> {
    let mut reader = Reader::new(bytes, KIND_INPUT)?;
    let input = reader.input()?;
    reader.finish()?;
    Ok(input)
}

struct Writer(Vec<u8>);

impl Writer {
    fn new(kind: u8) -> Self {
        let mut bytes = Vec::with_capacity(256);
        bytes.extend_from_slice(&MAGIC);
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.push(kind);
        Self(bytes)
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u64(&mut self, mut value: u64) {
        loop {
            #[allow(clippy::cast_possible_truncation)]
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                self.u8(byte);
                return;
            }
            self.u8(byte | 0x80);
        }
    }

    fn f32(&mut self, value: f32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn len(&mut self, len: usize) {
        self.u64(len as u64);
    }

    fn str(&mut self, value: &str) {
        self.len(value.len());
        self.0.extend_from_slice(value.as_bytes());
    }

    fn option<T>(&mut self, value: Option<&T>, write: impl FnOnce(&mut Self, &T)) {
        match value {
            None => self.u8(0),
            Some(value) => {
                self.u8(1);
                write(self, value);
            }
        }
    }

    fn id(&mut self, id: NodeId) {
        self.u64(id.0);
    }

    fn rect(&mut self, rect: Rect) {
        self.f32(rect.x);
        self.f32(rect.y);
        self.f32(rect.width);
        self.f32(rect.height);
    }

    fn color(&mut self, color: Color) {
        self.0
            .extend_from_slice(&[color.r, color.g, color.b, color.a]);
    }

    fn style(&mut self, style: &Style) {
        self.option(style.background.as_ref(), |w, c| w.color(*c));
        for side in style.borders {
            self.f32(side.width);
            self.color(side.color);
        }
        for radius in style.radii {
            self.f32(radius);
        }
        for padding in style.padding {
            self.f32(padding);
        }
        self.f32(style.opacity);
        self.bool(style.visible);
        self.bool(style.clip);
    }

    fn text(&mut self, text: &Text) {
        self.str(&text.content);
        self.len(text.families.len());
        for family in &text.families {
            self.str(family);
        }
        self.f32(text.size);
        self.u64(u64::from(text.weight));
        self.bool(text.italic);
        self.color(text.color);
        self.option(text.line_height.as_ref(), |w, h| w.f32(*h));
        self.u8(match text.align {
            TextAlign::Start => 0,
            TextAlign::Center => 1,
            TextAlign::End => 2,
            TextAlign::Justify => 3,
        });
        self.u8(match text.wrap {
            TextWrap::Wrap => 0,
            TextWrap::NoWrap => 1,
            TextWrap::Ellipsis => 2,
        });
        self.bool(text.underline);
        self.bool(text.strikethrough);
    }

    fn control(&mut self, control: &Control) {
        match control {
            Control::Button { enabled } => {
                self.u8(0);
                self.bool(*enabled);
            }
            Control::Link { href } => {
                self.u8(1);
                self.str(href);
            }
            Control::TextField {
                kind,
                value,
                placeholder,
                enabled,
                text,
            } => {
                self.u8(2);
                self.u8(match kind {
                    TextFieldKind::Text => 0,
                    TextFieldKind::Password => 1,
                    TextFieldKind::Email => 2,
                    TextFieldKind::Number => 3,
                    TextFieldKind::Tel => 4,
                    TextFieldKind::Url => 5,
                    TextFieldKind::Search => 6,
                    TextFieldKind::Multiline => 7,
                });
                self.str(value);
                self.option(placeholder.as_ref(), |w, p| w.str(p));
                self.bool(*enabled);
                self.text(text);
            }
            Control::Checkbox { checked, enabled } => {
                self.u8(3);
                self.bool(*checked);
                self.bool(*enabled);
            }
            Control::Select {
                options,
                selected,
                enabled,
                text,
            } => {
                self.u8(4);
                self.len(options.len());
                for option in options {
                    self.str(option);
                }
                self.option(selected.as_ref(), |w, s| w.u64(u64::from(*s)));
                self.bool(*enabled);
                self.text(text);
            }
        }
    }

    fn canvas_op(&mut self, op: &CanvasOp) {
        let points = |w: &mut Self, tag: u8, a: [f32; 2], b: [f32; 2]| {
            w.u8(tag);
            for value in [a[0], a[1], b[0], b[1]] {
                w.f32(value);
            }
        };
        match *op {
            CanvasOp::StrokeWidth(width) => {
                self.u8(0);
                self.f32(width);
            }
            CanvasOp::StrokeColor(color) => {
                self.u8(1);
                self.color(color);
            }
            CanvasOp::Line(a, b) => points(self, 2, a, b),
            CanvasOp::FillRect(a, b) => points(self, 3, a, b),
            CanvasOp::ClearRect(a, b) => points(self, 4, a, b),
        }
    }

    fn data(&mut self, data: &NodeData) {
        self.style(&data.style);
        match &data.content {
            Content::None => self.u8(0),
            Content::Text(text) => {
                self.u8(1);
                self.text(text);
            }
            Content::Image(image) => {
                self.u8(2);
                self.str(&image.source);
                self.u8(match image.fit {
                    ImageFit::Fill => 0,
                    ImageFit::Contain => 1,
                    ImageFit::Cover => 2,
                    ImageFit::None => 3,
                });
                self.option(image.alt.as_ref(), |w, a| w.str(a));
            }
            Content::Control(control) => {
                self.u8(3);
                self.control(control);
            }
            Content::Canvas(ops) => {
                self.u8(4);
                self.len(ops.len());
                for op in ops {
                    self.canvas_op(op);
                }
            }
        }
        self.option(data.scroll.as_ref(), |w, scroll| {
            w.bool(scroll.axes.x);
            w.bool(scroll.axes.y);
            w.f32(scroll.content_width);
            w.f32(scroll.content_height);
        });
        self.bool(data.interactive);
    }

    fn patch(&mut self, patch: &Patch) {
        match patch {
            Patch::Insert {
                id,
                parent,
                index,
                node,
            } => {
                self.u8(0);
                self.id(*id);
                self.option(parent.as_ref(), |w, p| w.id(*p));
                self.u64(u64::from(*index));
                self.rect(node.rect);
                self.data(&node.data);
            }
            Patch::Remove { id } => {
                self.u8(1);
                self.id(*id);
            }
            Patch::Move { id, parent, index } => {
                self.u8(2);
                self.id(*id);
                self.option(parent.as_ref(), |w, p| w.id(*p));
                self.u64(u64::from(*index));
            }
            Patch::Update { id, data } => {
                self.u8(3);
                self.id(*id);
                self.data(data);
            }
            Patch::SetRect { id, rect } => {
                self.u8(4);
                self.id(*id);
                self.rect(*rect);
            }
            Patch::SetScroll { id, x, y } => {
                self.u8(5);
                self.id(*id);
                self.f32(*x);
                self.f32(*y);
            }
            Patch::SetBackground { color } => {
                self.u8(6);
                self.option(color.as_ref(), |w, c| w.color(*c));
            }
            Patch::SetTitle { title } => {
                self.u8(7);
                self.option(title.as_ref(), |w, t| w.str(t));
            }
            Patch::Focus { id } => {
                self.u8(8);
                self.option(id.as_ref(), |w, id| w.id(*id));
            }
        }
    }

    fn frame(&mut self, frame: &Frame) {
        self.u64(frame.base);
        self.u64(frame.revision);
        self.bool(frame.reset);
        self.len(frame.patches.len());
        for patch in &frame.patches {
            self.patch(patch);
        }
    }

    fn modifiers(&mut self, modifiers: Modifiers) {
        self.u8(u8::from(modifiers.alt)
            | u8::from(modifiers.ctrl) << 1
            | u8::from(modifiers.shift) << 2
            | u8::from(modifiers.command) << 3);
    }

    fn pointer_phase(&mut self, phase: PointerPhase) {
        self.u8(match phase {
            PointerPhase::Down => 0,
            PointerPhase::Move => 1,
            PointerPhase::Up => 2,
            PointerPhase::Cancel => 3,
        });
    }

    fn pointer_button(&mut self, button: PointerButton) {
        self.u8(match button {
            PointerButton::Primary => 0,
            PointerButton::Secondary => 1,
            PointerButton::Middle => 2,
        });
    }

    fn input(&mut self, input: &Input) {
        match input {
            Input::Resize {
                width,
                height,
                scale,
            } => {
                self.u8(0);
                self.f32(*width);
                self.f32(*height);
                self.f32(*scale);
            }
            Input::Pointer {
                gesture,
                phase,
                x,
                y,
                button,
                touch,
                modifiers,
            } => {
                self.u8(1);
                self.u64(*gesture);
                self.pointer_phase(*phase);
                self.f32(*x);
                self.f32(*y);
                self.pointer_button(*button);
                self.bool(*touch);
                self.modifiers(*modifiers);
            }
            Input::Scroll { id, x, y } => {
                self.u8(2);
                self.id(*id);
                self.f32(*x);
                self.f32(*y);
            }
            Input::Key {
                key,
                code,
                pressed,
                repeat,
                modifiers,
            } => {
                self.u8(3);
                self.str(key);
                self.option(code.as_ref(), |w, c| w.str(c));
                self.bool(*pressed);
                self.bool(*repeat);
                self.modifiers(*modifiers);
            }
            Input::TextChanged { id, value } => {
                self.u8(4);
                self.id(*id);
                self.str(value);
            }
            Input::TextCommitted { id } => {
                self.u8(5);
                self.id(*id);
            }
            Input::Toggled { id, checked } => {
                self.u8(6);
                self.id(*id);
                self.bool(*checked);
            }
            Input::Selected { id, index } => {
                self.u8(7);
                self.id(*id);
                self.u64(u64::from(*index));
            }
            Input::Activated { id } => {
                self.u8(8);
                self.id(*id);
            }
            Input::Focused { id } => {
                self.u8(9);
                self.option(id.as_ref(), |w, id| w.id(*id));
            }
            Input::Back => self.u8(10),
            Input::Lifecycle(lifecycle) => {
                self.u8(11);
                self.u8(match lifecycle {
                    Lifecycle::Resumed => 0,
                    Lifecycle::Paused => 1,
                });
            }
            Input::ResetRequested => self.u8(12),
            Input::Submit { id } => {
                self.u8(13);
                self.id(*id);
            }
            Input::Open { url } => {
                self.u8(14);
                self.str(url);
            }
        }
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8], kind: u8) -> Result<Self, DecodeError> {
        let mut reader = Self { bytes };
        if reader.take(4)? != MAGIC {
            return Err(DecodeError::Magic);
        }
        let version = u16::from_le_bytes([reader.u8()?, reader.u8()?]);
        if version != VERSION {
            return Err(DecodeError::Version(version));
        }
        match reader.u8()? {
            found if found == kind => Ok(reader),
            found => Err(DecodeError::Kind(found)),
        }
    }

    const fn finish(&self) -> Result<(), DecodeError> {
        if self.bytes.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::Trailing)
        }
    }

    const fn take(&mut self, len: usize) -> Result<&'a [u8], DecodeError> {
        if self.bytes.len() < len {
            return Err(DecodeError::Truncated);
        }
        let (taken, rest) = self.bytes.split_at(len);
        self.bytes = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("boolean")),
        }
    }

    fn u64(&mut self) -> Result<u64, DecodeError> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            let bits = u64::from(byte & 0x7f);
            if shift == 63 && bits > 1 {
                return Err(DecodeError::Invalid("varint"));
            }
            value |= bits << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::Invalid("varint"))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        u32::try_from(self.u64()?).map_err(|_| DecodeError::Invalid("u32"))
    }

    fn f32(&mut self) -> Result<f32, DecodeError> {
        let bytes = self.take(4)?;
        Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn len(&mut self) -> Result<usize, DecodeError> {
        let len = usize::try_from(self.u64()?).map_err(|_| DecodeError::Invalid("length"))?;
        // Every item takes at least one byte, so a length beyond the remaining
        // bytes can only be a corrupt message; refuse it before allocating.
        if len > self.bytes.len() {
            return Err(DecodeError::Truncated);
        }
        Ok(len)
    }

    fn str(&mut self) -> Result<String, DecodeError> {
        let len = self.len()?;
        std::str::from_utf8(self.take(len)?)
            .map(str::to_owned)
            .map_err(|_| DecodeError::Invalid("UTF-8"))
    }

    fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Option<T>, DecodeError> {
        match self.u8()? {
            0 => Ok(None),
            1 => read(self).map(Some),
            _ => Err(DecodeError::Invalid("option")),
        }
    }

    fn id(&mut self) -> Result<NodeId, DecodeError> {
        self.u64().map(NodeId)
    }

    fn rect(&mut self) -> Result<Rect, DecodeError> {
        Ok(Rect {
            x: self.f32()?,
            y: self.f32()?,
            width: self.f32()?,
            height: self.f32()?,
        })
    }

    fn color(&mut self) -> Result<Color, DecodeError> {
        let bytes = self.take(4)?;
        Ok(Color {
            r: bytes[0],
            g: bytes[1],
            b: bytes[2],
            a: bytes[3],
        })
    }

    fn style(&mut self) -> Result<Style, DecodeError> {
        let background = self.option(Self::color)?;
        let mut borders = [BorderSide::default(); 4];
        for side in &mut borders {
            *side = BorderSide {
                width: self.f32()?,
                color: self.color()?,
            };
        }
        let mut radii = [0.0; 4];
        for radius in &mut radii {
            *radius = self.f32()?;
        }
        let mut padding = [0.0; 4];
        for side in &mut padding {
            *side = self.f32()?;
        }
        Ok(Style {
            background,
            borders,
            radii,
            padding,
            opacity: self.f32()?,
            visible: self.bool()?,
            clip: self.bool()?,
        })
    }

    fn text(&mut self) -> Result<Text, DecodeError> {
        let content = self.str()?;
        let families = (0..self.len()?)
            .map(|_| self.str())
            .collect::<Result<_, _>>()?;
        Ok(Text {
            content,
            families,
            size: self.f32()?,
            weight: u16::try_from(self.u64()?).map_err(|_| DecodeError::Invalid("weight"))?,
            italic: self.bool()?,
            color: self.color()?,
            line_height: self.option(Self::f32)?,
            align: match self.u8()? {
                0 => TextAlign::Start,
                1 => TextAlign::Center,
                2 => TextAlign::End,
                3 => TextAlign::Justify,
                _ => return Err(DecodeError::Invalid("text align")),
            },
            wrap: match self.u8()? {
                0 => TextWrap::Wrap,
                1 => TextWrap::NoWrap,
                2 => TextWrap::Ellipsis,
                _ => return Err(DecodeError::Invalid("text wrap")),
            },
            underline: self.bool()?,
            strikethrough: self.bool()?,
        })
    }

    fn control(&mut self) -> Result<Control, DecodeError> {
        Ok(match self.u8()? {
            0 => Control::Button {
                enabled: self.bool()?,
            },
            1 => Control::Link { href: self.str()? },
            2 => Control::TextField {
                kind: match self.u8()? {
                    0 => TextFieldKind::Text,
                    1 => TextFieldKind::Password,
                    2 => TextFieldKind::Email,
                    3 => TextFieldKind::Number,
                    4 => TextFieldKind::Tel,
                    5 => TextFieldKind::Url,
                    6 => TextFieldKind::Search,
                    7 => TextFieldKind::Multiline,
                    _ => return Err(DecodeError::Invalid("text field kind")),
                },
                value: self.str()?,
                placeholder: self.option(Self::str)?,
                enabled: self.bool()?,
                text: self.text()?,
            },
            3 => Control::Checkbox {
                checked: self.bool()?,
                enabled: self.bool()?,
            },
            4 => Control::Select {
                options: (0..self.len()?)
                    .map(|_| self.str())
                    .collect::<Result<_, _>>()?,
                selected: self.option(Self::u32)?,
                enabled: self.bool()?,
                text: self.text()?,
            },
            _ => return Err(DecodeError::Invalid("control")),
        })
    }

    fn canvas_op(&mut self) -> Result<CanvasOp, DecodeError> {
        let tag = self.u8()?;
        Ok(match tag {
            0 => CanvasOp::StrokeWidth(self.f32()?),
            1 => CanvasOp::StrokeColor(self.color()?),
            2..=4 => {
                let a = [self.f32()?, self.f32()?];
                let b = [self.f32()?, self.f32()?];
                match tag {
                    2 => CanvasOp::Line(a, b),
                    3 => CanvasOp::FillRect(a, b),
                    _ => CanvasOp::ClearRect(a, b),
                }
            }
            _ => return Err(DecodeError::Invalid("canvas op")),
        })
    }

    fn data(&mut self) -> Result<NodeData, DecodeError> {
        let style = self.style()?;
        let content = match self.u8()? {
            0 => Content::None,
            1 => Content::Text(self.text()?),
            2 => Content::Image(Image {
                source: self.str()?,
                fit: match self.u8()? {
                    0 => ImageFit::Fill,
                    1 => ImageFit::Contain,
                    2 => ImageFit::Cover,
                    3 => ImageFit::None,
                    _ => return Err(DecodeError::Invalid("image fit")),
                },
                alt: self.option(Self::str)?,
            }),
            3 => Content::Control(self.control()?),
            4 => {
                let count = self.len()?;
                let mut ops = Vec::with_capacity(count);
                for _ in 0..count {
                    ops.push(self.canvas_op()?);
                }
                Content::Canvas(ops)
            }
            _ => return Err(DecodeError::Invalid("content")),
        };
        let scroll = self.option(|r| {
            Ok(Scroll {
                axes: ScrollAxes {
                    x: r.bool()?,
                    y: r.bool()?,
                },
                content_width: r.f32()?,
                content_height: r.f32()?,
            })
        })?;
        Ok(NodeData {
            style,
            content,
            scroll,
            interactive: self.bool()?,
        })
    }

    fn patch(&mut self) -> Result<Patch, DecodeError> {
        Ok(match self.u8()? {
            0 => Patch::Insert {
                id: self.id()?,
                parent: self.option(Self::id)?,
                index: self.u32()?,
                node: Node {
                    rect: self.rect()?,
                    data: self.data()?,
                },
            },
            1 => Patch::Remove { id: self.id()? },
            2 => Patch::Move {
                id: self.id()?,
                parent: self.option(Self::id)?,
                index: self.u32()?,
            },
            3 => Patch::Update {
                id: self.id()?,
                data: self.data()?,
            },
            4 => Patch::SetRect {
                id: self.id()?,
                rect: self.rect()?,
            },
            5 => Patch::SetScroll {
                id: self.id()?,
                x: self.f32()?,
                y: self.f32()?,
            },
            6 => Patch::SetBackground {
                color: self.option(Self::color)?,
            },
            7 => Patch::SetTitle {
                title: self.option(Self::str)?,
            },
            8 => Patch::Focus {
                id: self.option(Self::id)?,
            },
            _ => return Err(DecodeError::Invalid("patch")),
        })
    }

    fn frame(&mut self) -> Result<Frame, DecodeError> {
        Ok(Frame {
            base: self.u64()?,
            revision: self.u64()?,
            reset: self.bool()?,
            patches: (0..self.len()?)
                .map(|_| self.patch())
                .collect::<Result<_, _>>()?,
        })
    }

    fn modifiers(&mut self) -> Result<Modifiers, DecodeError> {
        let bits = self.u8()?;
        if bits > 0b1111 {
            return Err(DecodeError::Invalid("modifiers"));
        }
        Ok(Modifiers {
            alt: bits & 1 != 0,
            ctrl: bits & 2 != 0,
            shift: bits & 4 != 0,
            command: bits & 8 != 0,
        })
    }

    fn input(&mut self) -> Result<Input, DecodeError> {
        Ok(match self.u8()? {
            0 => Input::Resize {
                width: self.f32()?,
                height: self.f32()?,
                scale: self.f32()?,
            },
            1 => Input::Pointer {
                gesture: self.u64()?,
                phase: match self.u8()? {
                    0 => PointerPhase::Down,
                    1 => PointerPhase::Move,
                    2 => PointerPhase::Up,
                    3 => PointerPhase::Cancel,
                    _ => return Err(DecodeError::Invalid("pointer phase")),
                },
                x: self.f32()?,
                y: self.f32()?,
                button: match self.u8()? {
                    0 => PointerButton::Primary,
                    1 => PointerButton::Secondary,
                    2 => PointerButton::Middle,
                    _ => return Err(DecodeError::Invalid("pointer button")),
                },
                touch: self.bool()?,
                modifiers: self.modifiers()?,
            },
            2 => Input::Scroll {
                id: self.id()?,
                x: self.f32()?,
                y: self.f32()?,
            },
            3 => Input::Key {
                key: self.str()?,
                code: self.option(Self::str)?,
                pressed: self.bool()?,
                repeat: self.bool()?,
                modifiers: self.modifiers()?,
            },
            4 => Input::TextChanged {
                id: self.id()?,
                value: self.str()?,
            },
            5 => Input::TextCommitted { id: self.id()? },
            6 => Input::Toggled {
                id: self.id()?,
                checked: self.bool()?,
            },
            7 => Input::Selected {
                id: self.id()?,
                index: self.u32()?,
            },
            8 => Input::Activated { id: self.id()? },
            9 => Input::Focused {
                id: self.option(Self::id)?,
            },
            10 => Input::Back,
            11 => Input::Lifecycle(match self.u8()? {
                0 => Lifecycle::Resumed,
                1 => Lifecycle::Paused,
                _ => return Err(DecodeError::Invalid("lifecycle")),
            }),
            12 => Input::ResetRequested,
            13 => Input::Submit { id: self.id()? },
            14 => Input::Open { url: self.str()? },
            _ => return Err(DecodeError::Invalid("input")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(content: &str) -> Text {
        Text {
            content: content.into(),
            families: vec!["Inter".into(), "sans-serif".into()],
            size: 14.5,
            weight: 600,
            italic: true,
            color: Color {
                r: 1,
                g: 2,
                b: 3,
                a: 255,
            },
            line_height: Some(20.0),
            align: TextAlign::Center,
            wrap: TextWrap::Ellipsis,
            underline: true,
            strikethrough: false,
        }
    }

    #[allow(clippy::too_many_lines, reason = "one fixture covering every variant")]
    fn every_patch() -> Frame {
        let data = |content| NodeData {
            style: Style {
                background: Some(Color {
                    r: 10,
                    g: 20,
                    b: 30,
                    a: 128,
                }),
                borders: [BorderSide {
                    width: 1.5,
                    color: Color::default(),
                }; 4],
                radii: [1.0, 2.0, 3.0, 4.0],
                padding: [5.0, 6.0, 7.0, 8.0],
                opacity: 0.5,
                visible: false,
                clip: true,
            },
            content,
            scroll: Some(Scroll {
                axes: ScrollAxes { x: false, y: true },
                content_width: 100.0,
                content_height: 900.0,
            }),
            interactive: true,
        };
        let contents = vec![
            Content::None,
            Content::Text(text("héllo")),
            Content::Image(Image {
                source: "/public/logo.png".into(),
                fit: ImageFit::Cover,
                alt: Some("logo".into()),
            }),
            Content::Control(Control::Button { enabled: false }),
            Content::Control(Control::Link {
                href: "https://example.com".into(),
            }),
            Content::Control(Control::TextField {
                kind: TextFieldKind::Password,
                value: "secret".into(),
                placeholder: None,
                enabled: true,
                text: text(""),
            }),
            Content::Control(Control::Checkbox {
                checked: true,
                enabled: true,
            }),
            Content::Control(Control::Select {
                options: vec!["a".into(), "b".into()],
                selected: Some(1),
                enabled: true,
                text: text("b"),
            }),
        ];
        let mut patches: Vec<Patch> = contents
            .into_iter()
            .enumerate()
            .map(|(index, content)| Patch::Insert {
                id: NodeId(index as u64 + 1),
                parent: (index > 0).then_some(NodeId(1)),
                index: u32::try_from(index).unwrap(),
                node: Node {
                    rect: Rect {
                        x: 1.0,
                        y: -2.0,
                        width: 300.25,
                        height: 0.0,
                    },
                    data: data(content),
                },
            })
            .collect();
        patches.extend([
            Patch::Remove {
                id: NodeId(u64::MAX),
            },
            Patch::Move {
                id: NodeId(2),
                parent: None,
                index: 0,
            },
            Patch::Update {
                id: NodeId(3),
                data: data(Content::None),
            },
            Patch::SetRect {
                id: NodeId(3),
                rect: Rect::default(),
            },
            Patch::SetScroll {
                id: NodeId(1),
                x: 0.0,
                y: 120.0,
            },
            Patch::SetBackground { color: None },
            Patch::SetTitle {
                title: Some("Words".into()),
            },
            Patch::Focus {
                id: Some(NodeId(6)),
            },
        ]);
        // Canvases came after the first version of the fixture: last, so the
        // patches before them keep their places.
        let canvases = vec![
            Content::Canvas(vec![
                CanvasOp::StrokeWidth(2.5),
                CanvasOp::StrokeColor(Color {
                    r: 1,
                    g: 2,
                    b: 3,
                    a: 4,
                }),
                CanvasOp::Line([0.0, 1.0], [2.0, 3.5]),
                CanvasOp::FillRect([4.0, 5.0], [6.0, 7.0]),
                CanvasOp::ClearRect([8.0, 9.0], [10.0, 11.0]),
            ]),
            Content::Canvas(Vec::new()),
        ];
        let first = patches.len() as u64 + 1;
        patches.extend(
            canvases
                .into_iter()
                .zip(first..)
                .map(|(content, id)| Patch::Insert {
                    id: NodeId(id),
                    parent: Some(NodeId(1)),
                    index: 0,
                    node: Node {
                        rect: Rect {
                            x: 0.0,
                            y: 0.0,
                            width: 20.0,
                            height: 10.0,
                        },
                        data: data(content),
                    },
                }),
        );
        Frame {
            base: 7,
            revision: 8,
            reset: true,
            patches,
        }
    }

    /// Every toolkit decodes `fixtures/frame-v1.bin` in its own tests, so the
    /// bytes this codec writes must never change within a version.
    /// `HYPERCHAD_PROTOCOL_BLESS=1` rewrites the fixture after a deliberate change.
    #[test]
    fn every_patch_encodes_to_the_shared_fixture() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/frame-v1.bin");
        let bytes = encode_frame(&every_patch());
        if std::env::var_os("HYPERCHAD_PROTOCOL_BLESS").is_some() {
            std::fs::write(path, &bytes).unwrap();
        }
        assert_eq!(
            std::fs::read(path).unwrap(),
            bytes,
            "re-bless {path} if this was deliberate"
        );
    }

    #[test]
    fn every_patch_round_trips() {
        let frame = every_patch();
        assert_eq!(decode_frame(&encode_frame(&frame)), Ok(frame));
    }

    #[test]
    fn every_input_round_trips() {
        let modifiers = Modifiers {
            alt: true,
            ctrl: false,
            shift: true,
            command: true,
        };
        for input in [
            Input::Resize {
                width: 411.0,
                height: 914.0,
                scale: 2.625,
            },
            Input::Pointer {
                gesture: 300,
                phase: PointerPhase::Cancel,
                x: 10.5,
                y: 20.25,
                button: PointerButton::Middle,
                touch: true,
                modifiers,
            },
            Input::Scroll {
                id: NodeId(4),
                x: 0.0,
                y: 512.0,
            },
            Input::Key {
                key: "ArrowLeft".into(),
                code: Some("ArrowLeft".into()),
                pressed: true,
                repeat: false,
                modifiers,
            },
            Input::TextChanged {
                id: NodeId(5),
                value: "wörd".into(),
            },
            Input::TextCommitted { id: NodeId(5) },
            Input::Toggled {
                id: NodeId(6),
                checked: false,
            },
            Input::Selected {
                id: NodeId(7),
                index: 3,
            },
            Input::Activated { id: NodeId(8) },
            Input::Focused { id: None },
            Input::Back,
            Input::Lifecycle(Lifecycle::Paused),
            Input::ResetRequested,
            Input::Submit { id: NodeId(9) },
            Input::Open {
                url: "/auth/callback?code=4%2F0&state=s".to_owned(),
            },
        ] {
            assert_eq!(decode_input(&encode_input(&input)), Ok(input));
        }
    }

    #[test]
    fn varints_round_trip_at_their_limits() {
        for value in [0, 1, 127, 128, 300, u64::from(u32::MAX), u64::MAX] {
            let frame = Frame {
                base: value,
                revision: value,
                ..Frame::default()
            };
            assert_eq!(decode_frame(&encode_frame(&frame)), Ok(frame));
        }
    }

    #[test]
    fn malformed_messages_are_rejected() {
        let bytes = encode_frame(&every_patch());
        assert_eq!(decode_frame(b"nope"), Err(DecodeError::Magic));
        let mut other_version = bytes.clone();
        other_version[4] = 99;
        assert_eq!(decode_frame(&other_version), Err(DecodeError::Version(99)));
        assert_eq!(
            decode_input(&bytes),
            Err(DecodeError::Kind(KIND_FRAME)),
            "a frame is not an input"
        );
        for len in 0..bytes.len() {
            assert!(
                decode_frame(&bytes[..len]).is_err(),
                "prefix of {len} bytes"
            );
        }
        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(decode_frame(&trailing), Err(DecodeError::Trailing));
    }

    #[test]
    fn a_huge_length_is_refused_without_allocating() {
        let mut bytes = Writer::new(KIND_FRAME);
        bytes.u64(0);
        bytes.u64(0);
        bytes.bool(false);
        bytes.u64(u64::MAX >> 1);
        assert_eq!(decode_frame(&bytes.0), Err(DecodeError::Truncated));
    }
}
