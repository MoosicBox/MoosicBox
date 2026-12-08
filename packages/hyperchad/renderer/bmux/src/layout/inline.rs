//! Inline formatting with grapheme-safe styling and original UTF-8 source maps.

use std::ops::Range;

use bmux_tui::text_width::display_width;
use unicode_segmentation::UnicodeSegmentation;

use super::{
    CellRect, Color, Container, Draft, Edges, Element, Engine, FontWeight, LayoutOptions,
    LeafMeasure, LogicalSize, MAX_EXTENT, Modifier, Number, OverflowWrap, Style, TerminalMetrics,
    TextAlign, TextDecorationLine, TextOverflow, Visibility, WhiteSpace, child_path, distributed,
    hidden, node_key, signed,
};

/// Resolved border stroke for one side of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderSide {
    pub width_px: u16,
    pub color: Color,
}

/// Resolved border edges for a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BorderEdges {
    pub top: Option<BorderSide>,
    pub right: Option<BorderSide>,
    pub bottom: Option<BorderSide>,
    pub left: Option<BorderSide>,
}

impl BorderEdges {
    #[must_use]
    pub const fn any(&self) -> bool {
        self.top.is_some() || self.right.is_some() || self.bottom.is_some() || self.left.is_some()
    }

    #[must_use]
    pub const fn first_color(&self) -> Option<Color> {
        if let Some(side) = self.top {
            Some(side.color)
        } else if let Some(side) = self.right {
            Some(side.color)
        } else if let Some(side) = self.bottom {
            Some(side.color)
        } else if let Some(side) = self.left {
            Some(side.color)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn max_width_px(&self) -> u16 {
        let mut max = 0u16;
        if let Some(side) = self.top
            && side.width_px > max
        {
            max = side.width_px;
        }
        if let Some(side) = self.right
            && side.width_px > max
        {
            max = side.width_px;
        }
        if let Some(side) = self.bottom
            && side.width_px > max
        {
            max = side.width_px;
        }
        if let Some(side) = self.left
            && side.width_px > max
        {
            max = side.width_px;
        }
        max
    }
}

/// Resolved per-corner radii in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CornerRadii {
    pub top_left: u16,
    pub top_right: u16,
    pub bottom_right: u16,
    pub bottom_left: u16,
}

impl CornerRadii {
    #[must_use]
    pub const fn any(&self) -> bool {
        self.top_left > 0 || self.top_right > 0 || self.bottom_right > 0 || self.bottom_left > 0
    }

    #[must_use]
    pub const fn as_array(&self) -> [u16; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }
}

/// Resolved box-level chrome (borders, corner radii, own background, parent background).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BoxDecoration {
    pub border: BorderEdges,
    pub radius: CornerRadii,
    pub has_own_background: bool,
    pub parent_bg: Option<Color>,
    pub styled_box: bool,
    /// Explicit `(width, height)` in logical pixels when both dimensions are
    /// fixed on the source container, used to preserve intended aspect ratio
    /// (e.g. 1:1 circles) inside quantized terminal cell bounds.
    pub aspect_ratio: Option<(u16, u16)>,
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resolve_radius_px(number: Option<&Number>, min_px: f32) -> u16 {
    let Some(number) = number else {
        return 0;
    };
    let value = match number {
        Number::Real(v)
        | Number::RealVw(v)
        | Number::RealVh(v)
        | Number::RealDvw(v)
        | Number::RealDvh(v) => *v,
        Number::Integer(v)
        | Number::IntegerVw(v)
        | Number::IntegerVh(v)
        | Number::IntegerDvw(v)
        | Number::IntegerDvh(v) => *v as f32,
        Number::RealPercent(p) => (*p / 100.0) * min_px,
        Number::IntegerPercent(p) => (*p as f32 / 100.0) * min_px,
        Number::Calc(_) => 0.0,
    };
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value.round().clamp(0.0, f32::from(u16::MAX)) as u16
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resolve_border_side(spec: Option<&(hyperchad_color::Color, Number)>) -> Option<BorderSide> {
    let (color, width) = spec?;
    let width_f = match width {
        Number::Real(v) => *v,
        Number::Integer(v) => *v as f32,
        _ => 1.0,
    };
    if !width_f.is_finite() || width_f <= 0.0 {
        return None;
    }
    let width_px = width_f.round().clamp(1.0, f32::from(u16::MAX)) as u16;
    Some(BorderSide {
        width_px,
        color: Color::Rgb(color.r, color.g, color.b),
    })
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn resolve_fixed_px(number: Option<&Number>) -> Option<u16> {
    let value = match number? {
        Number::Real(v) => *v,
        Number::Integer(v) => *v as f32,
        _ => return None,
    };
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some(value.round().clamp(1.0, f32::from(u16::MAX)) as u16)
}

fn resolve_nonneg_px(number: Option<&Number>) -> u16 {
    resolve_fixed_px(number).unwrap_or(0)
}

fn resolve_intended_aspect_ratio(node: &Container, border: BorderEdges) -> Option<(u16, u16)> {
    if let (Some(w), Some(h)) = (
        resolve_fixed_px(node.width.as_ref()),
        resolve_fixed_px(node.height.as_ref()),
    ) {
        return Some((w, h));
    }
    if node.children.len() == 1 {
        let child = &node.children[0];
        if let (Some(cw), Some(ch)) = (
            resolve_fixed_px(child.width.as_ref()),
            resolve_fixed_px(child.height.as_ref()),
        ) {
            let pad_h = resolve_nonneg_px(node.padding_left.as_ref())
                .saturating_add(resolve_nonneg_px(node.padding_right.as_ref()));
            let pad_v = resolve_nonneg_px(node.padding_top.as_ref())
                .saturating_add(resolve_nonneg_px(node.padding_bottom.as_ref()));
            let border_h = border
                .left
                .map_or(0, |b| b.width_px)
                .saturating_add(border.right.map_or(0, |b| b.width_px));
            let border_v = border
                .top
                .map_or(0, |b| b.width_px)
                .saturating_add(border.bottom.map_or(0, |b| b.width_px));
            let w = resolve_fixed_px(node.width.as_ref())
                .unwrap_or_else(|| cw.saturating_add(pad_h).saturating_add(border_h));
            let h = resolve_fixed_px(node.height.as_ref())
                .unwrap_or_else(|| ch.saturating_add(pad_v).saturating_add(border_v));
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
    }
    None
}

impl BoxDecoration {
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn from_source(
        node: &Container,
        bounds: CellRect,
        style: &TextStyle,
        metrics: TerminalMetrics,
    ) -> Self {
        let border = BorderEdges {
            top: resolve_border_side(node.border_top.as_ref()),
            right: resolve_border_side(node.border_right.as_ref()),
            bottom: resolve_border_side(node.border_bottom.as_ref()),
            left: resolve_border_side(node.border_left.as_ref()),
        };
        let width_px = (bounds.width as f32) * metrics.cell_width;
        let height_px = (bounds.height as f32) * metrics.cell_height;
        let min_px = width_px.min(height_px);
        let radius = CornerRadii {
            top_left: resolve_radius_px(node.border_top_left_radius.as_ref(), min_px),
            top_right: resolve_radius_px(node.border_top_right_radius.as_ref(), min_px),
            bottom_right: resolve_radius_px(node.border_bottom_right_radius.as_ref(), min_px),
            bottom_left: resolve_radius_px(node.border_bottom_left_radius.as_ref(), min_px),
        };
        let aspect_ratio = resolve_intended_aspect_ratio(node, border);
        let has_own_background = node.background.is_some();
        Self {
            border,
            radius,
            has_own_background,
            parent_bg: style.parent_bg,
            styled_box: has_own_background || border.any() || radius.any(),
            aspect_ratio,
        }
    }
}

/// How a node paints its own box background over previously painted cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackgroundFill {
    /// Fill the box with spaces using `style.bg` (default for opaque backgrounds).
    #[default]
    Opaque,
    /// Composite a translucent backdrop over existing cells, dimming their text
    /// and blending their background without erasing underlying symbols.
    Translucent,
    /// Do not paint a box fill (transparent background or descendant of a
    /// translucent backdrop without its own background).
    Transparent,
}

fn blend_channel(src: u8, dst: u8, alpha: u8) -> u8 {
    let a = u32::from(alpha);
    let inv = 255 - a;
    u8::try_from((u32::from(src) * a + u32::from(dst) * inv + 127) / 255).unwrap_or(src)
}

/// Inherited terminal text policy. Font size never changes cell advance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextStyle {
    pub style: Style,
    pub parent_bg: Option<Color>,
    pub background_fill: BackgroundFill,
    pub white_space: WhiteSpace,
    pub overflow_wrap: OverflowWrap,
    pub text_overflow: TextOverflow,
    pub text_align: TextAlign,
    pub visible: bool,
    /// Headings drop their native bold (see `ElementDefaults::plain`).
    pub plain_headings: bool,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            style: Style::default(),
            parent_bg: None,
            background_fill: BackgroundFill::Opaque,
            white_space: WhiteSpace::Normal,
            overflow_wrap: OverflowWrap::Normal,
            text_overflow: TextOverflow::Clip,
            text_align: TextAlign::Start,
            visible: true,
            plain_headings: false,
        }
    }
}

impl TextStyle {
    #[must_use]
    pub fn inherit(&self, node: &Container) -> Self {
        let mut result = self.clone();
        result.parent_bg = self.style.bg;
        // Descendants of a translucent backdrop without their own background
        // must not overwrite the dimmed backdrop with blank spaces.
        if self.background_fill != BackgroundFill::Opaque {
            result.background_fill = BackgroundFill::Transparent;
        }
        if let Some(color) = node.color {
            result.style.fg = Some(Color::Rgb(color.r, color.g, color.b));
        }
        if let Some(color) = node.background {
            let alpha = color.a.unwrap_or(255);
            if alpha == 0 {
                result.background_fill = BackgroundFill::Transparent;
            } else if alpha < 255 {
                let (dr, dg, db) = match self.style.bg {
                    Some(Color::Rgb(r, g, b)) => (r, g, b),
                    _ => (0x18, 0x1a, 0x1b),
                };
                let r = blend_channel(color.r, dr, alpha);
                let g = blend_channel(color.g, dg, alpha);
                let b = blend_channel(color.b, db, alpha);
                result.style.bg = Some(Color::Rgb(r, g, b));
                result.background_fill = BackgroundFill::Translucent;
            } else {
                result.style.bg = Some(Color::Rgb(color.r, color.g, color.b));
                result.background_fill = BackgroundFill::Opaque;
            }
            // A native button's own background establishes its default content
            // foreground. Explicit author colors still win. Avoid inheriting
            // white page text into a white action button.
            if alpha > 0 && matches!(node.element, Element::Button { .. }) && node.color.is_none() {
                let luminance =
                    299 * u32::from(color.r) + 587 * u32::from(color.g) + 114 * u32::from(color.b);
                result.style.fg = Some(if luminance >= 128_000 {
                    Color::Black
                } else {
                    Color::White
                });
            }
        }
        if let Some(weight) = node.font_weight {
            let bold = matches!(
                weight,
                FontWeight::SemiBold
                    | FontWeight::Bold
                    | FontWeight::ExtraBold
                    | FontWeight::Black
                    | FontWeight::Bolder
                    | FontWeight::Weight600
                    | FontWeight::Weight700
                    | FontWeight::Weight800
                    | FontWeight::Weight900
            ) || (weight != FontWeight::Lighter
                && matches!(weight, FontWeight::Medium | FontWeight::Weight500)
                && self.style.modifiers.contains(Modifier::BOLD));
            result.style.modifiers = if bold {
                result.style.modifiers.union(Modifier::BOLD)
            } else {
                result.style.modifiers.difference(Modifier::BOLD)
            };
        } else if matches!(node.element, Element::TH { .. })
            || (!self.plain_headings && matches!(node.element, Element::Heading { .. }))
        {
            result.style.modifiers = result.style.modifiers.union(Modifier::BOLD);
        }
        if let Some(decoration) = &node.text_decoration {
            for line in &decoration.line {
                match line {
                    TextDecorationLine::None => {
                        result.style.modifiers = result
                            .style
                            .modifiers
                            .difference(Modifier::UNDERLINE | Modifier::CROSSED_OUT);
                    }
                    TextDecorationLine::Underline | TextDecorationLine::Overline => {
                        result.style.modifiers |= Modifier::UNDERLINE;
                    }
                    TextDecorationLine::LineThrough => {
                        result.style.modifiers |= Modifier::CROSSED_OUT;
                    }
                    TextDecorationLine::Inherit => {}
                }
            }
        }
        if let Some(value) = node.white_space {
            result.white_space = value;
        }
        if let Some(value) = node.overflow_wrap {
            result.overflow_wrap = value;
        }
        if let Some(value) = node.text_overflow {
            result.text_overflow = value;
        }
        if let Some(value) = node.text_align {
            result.text_align = value;
        }
        if let Some(value) = node.visibility {
            result.visible = value == Visibility::Visible;
        }
        result
    }
}

/// Original UTF-8 bytes contributing to a displayed grapheme.
/// A grapheme crossing a style boundary may have multiple source ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRange {
    pub key: String,
    pub path: Vec<usize>,
    pub bytes: Range<usize>,
}

/// A terminal-atomic styled grapheme (or an expanded tab/collapsed space).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineFragment {
    pub text: String,
    pub bounds: CellRect,
    pub style: Style,
    pub visible: bool,
    pub sources: Vec<SourceRange>,
}

pub(super) struct InlineSource<'a> {
    pub source: &'a Container,
    pub path: Vec<usize>,
    pub style: TextStyle,
}

pub(super) struct Formatted<'a> {
    pub size: LogicalSize,
    pub fragments: Vec<InlineFragment>,
    pub sources: Vec<InlineSource<'a>>,
}

#[derive(Clone)]
struct Glyph {
    text: String,
    width: u64,
    style: TextStyle,
    sources: Vec<SourceRange>,
}
impl Glyph {
    fn whitespace(&self) -> bool {
        self.text.chars().all(char::is_whitespace) && self.text != "\n"
    }
    fn collapsible(&self) -> bool {
        self.style.white_space == WhiteSpace::Normal && self.whitespace()
    }
    fn break_after(&self) -> bool {
        self.whitespace() || self.text == "-" || self.text == "\u{200b}"
    }
}

struct Character {
    bytes: Range<usize>,
    style: TextStyle,
    sources: Vec<SourceRange>,
}

fn collect<'a>(
    node: &'a Container,
    path: &[usize],
    inherited: &TextStyle,
    sources: &mut Vec<InlineSource<'a>>,
    raw: &mut String,
    characters: &mut Vec<Character>,
    previous_cr: &mut bool,
) {
    if hidden(node) {
        return;
    }
    let style = inherited.inherit(node);
    sources.push(InlineSource {
        source: node,
        path: path.into(),
        style: style.clone(),
    });
    if let Element::Text { value } | Element::Raw { value } = &node.element {
        for (index, character) in value.char_indices() {
            let source = SourceRange {
                key: node_key(node, path),
                path: path.into(),
                bytes: index..index + character.len_utf8(),
            };
            if character == '\n' && *previous_cr {
                if let Some(last) = characters.last_mut() {
                    last.sources.push(source);
                }
                *previous_cr = false;
                continue;
            }
            *previous_cr = character == '\r';
            let character = if character == '\r' {
                '\n'
            } else if character.is_control() && !matches!(character, '\n' | '\t') {
                '\u{fffd}'
            } else {
                character
            };
            let collapse = style.white_space == WhiteSpace::Normal
                && matches!(character, ' ' | '\t' | '\n' | '\u{000c}');
            if collapse
                && raw.ends_with(' ')
                && characters
                    .last()
                    .is_some_and(|last| last.style.white_space == WhiteSpace::Normal)
            {
                characters
                    .last_mut()
                    .expect("previous space")
                    .sources
                    .push(source);
                continue;
            }
            let start = raw.len();
            raw.push(if collapse { ' ' } else { character });
            characters.push(Character {
                bytes: start..raw.len(),
                style: style.clone(),
                sources: vec![source],
            });
        }
    }
    for (index, child) in node.children.iter().enumerate() {
        collect(
            child,
            &child_path(path, index),
            &style,
            sources,
            raw,
            characters,
            previous_cr,
        );
    }
}

fn glyphs(raw: &str, characters: &[Character]) -> Vec<Glyph> {
    let mut cursor = 0;
    raw.grapheme_indices(true)
        .map(|(start, text)| {
            let end = start + text.len();
            while cursor < characters.len() && characters[cursor].bytes.end <= start {
                cursor += 1;
            }
            let mut sources = Vec::new();
            let mut index = cursor;
            while index < characters.len() && characters[index].bytes.start < end {
                for source in &characters[index].sources {
                    if let Some(last) = sources.last_mut() {
                        let last: &mut SourceRange = last;
                        let previous_end = last.bytes.end;
                        let next_start = source.bytes.start;
                        if last.path == source.path && previous_end == next_start {
                            last.bytes.end = source.bytes.end;
                            continue;
                        }
                    }
                    sources.push(source.clone());
                }
                index += 1;
            }
            Glyph {
                text: text.into(),
                width: display_width(text) as u64,
                style: characters[cursor].style.clone(),
                sources,
            }
        })
        .collect()
}

fn trim_start(line: &mut Vec<Glyph>) {
    let count = line.iter().take_while(|glyph| glyph.collapsible()).count();
    line.drain(..count);
}
fn trim_end(line: &mut Vec<Glyph>) {
    while line.last().is_some_and(Glyph::collapsible) {
        line.pop();
    }
}
fn line_width(line: &[Glyph]) -> u64 {
    line.iter().map(|glyph| glyph.width).sum()
}

fn wrap(glyphs: Vec<Glyph>, width: u64, tab_width: u16) -> Vec<Vec<Glyph>> {
    let had_text = !glyphs.is_empty();
    let mut rows = Vec::new();
    let mut line = Vec::<Glyph>::new();
    let mut ended_newline = false;
    for mut glyph in glyphs {
        ended_newline = glyph.text == "\n";
        if ended_newline {
            trim_end(&mut line);
            rows.push(std::mem::take(&mut line));
            continue;
        }
        if line.is_empty() && glyph.collapsible() {
            continue;
        }
        if glyph.text == "\t" {
            glyph.width = u64::from(tab_width) - line_width(&line) % u64::from(tab_width);
            glyph.text = " ".repeat(usize::try_from(glyph.width).unwrap_or(usize::MAX));
        }
        if glyph.style.white_space != WhiteSpace::Preserve
            && line_width(&line).saturating_add(glyph.width) > width
            && !line.is_empty()
        {
            let break_at = line.iter().rposition(Glyph::break_after);
            if let Some(index) = break_at {
                let mut tail = line.split_off(index + 1);
                trim_end(&mut line);
                rows.push(std::mem::take(&mut line));
                trim_start(&mut tail);
                line = tail;
            }
            if line_width(&line).saturating_add(glyph.width) > width
                && !line.is_empty()
                && matches!(
                    glyph.style.overflow_wrap,
                    OverflowWrap::Anywhere | OverflowWrap::BreakWord
                )
            {
                trim_end(&mut line);
                rows.push(std::mem::take(&mut line));
            }
        }
        if line.is_empty() && glyph.collapsible() {
            continue;
        }
        line.push(glyph);
    }
    trim_end(&mut line);
    if !line.is_empty() || ended_newline || (had_text && rows.is_empty()) {
        rows.push(line);
    }
    rows
}

fn ellipsize(row: &mut Vec<Glyph>, width: u64, policy: &TextStyle) {
    let mut used = 0;
    let mut count = 0;
    for glyph in row.iter() {
        if used + glyph.width > width - 1 {
            break;
        }
        used += glyph.width;
        count += 1;
    }
    let omitted = row[count..]
        .iter()
        .flat_map(|glyph| glyph.sources.clone())
        .collect();
    row.truncate(count);
    row.push(Glyph {
        text: "…".into(),
        width: 1,
        style: policy.clone(),
        sources: omitted,
    });
}

pub(super) fn format<'a>(
    group: &[(&'a Container, Vec<usize>)],
    width: u64,
    inherited: &TextStyle,
    options: &LayoutOptions,
) -> Formatted<'a> {
    let mut raw = String::new();
    let mut characters = Vec::new();
    let mut sources = Vec::new();
    let mut previous_cr = false;
    for (source, path) in group {
        collect(
            source,
            path,
            inherited,
            &mut sources,
            &mut raw,
            &mut characters,
            &mut previous_cr,
        );
    }
    let rows = wrap(glyphs(&raw, &characters), width, options.tab_width);
    let height = rows.len() as u64;
    let mut fragments = Vec::new();
    let mut measured_width = 0;
    for (row_index, mut row) in rows.into_iter().enumerate() {
        let natural = line_width(&row);
        measured_width = measured_width.max(natural);
        let policy = row.first().map_or(inherited, |glyph| &glyph.style).clone();
        if policy.text_overflow == TextOverflow::Ellipsis
            && natural > width
            && policy.white_space == WhiteSpace::Preserve
            && width > 0
        {
            ellipsize(&mut row, width, &policy);
        }
        let used = line_width(&row);
        let spare = width.saturating_sub(used);
        let mut x = if width == MAX_EXTENT {
            0
        } else {
            match policy.text_align {
                TextAlign::Center => spare / 2,
                TextAlign::End => spare,
                _ => 0,
            }
        };
        let spaces = row.iter().filter(|glyph| glyph.collapsible()).count();
        let justify = width != MAX_EXTENT
            && policy.text_align == TextAlign::Justify
            && u64::try_from(row_index + 1).unwrap_or(u64::MAX) < height
            && spaces > 0;
        let mut space_index = 0;
        for glyph in row {
            let extra = if justify && glyph.collapsible() {
                space_index += 1;
                distributed(spare, space_index, spaces)
                    - distributed(spare, space_index - 1, spaces)
            } else {
                0
            };
            let text = if extra > 0 {
                format!(
                    "{}{}",
                    glyph.text,
                    " ".repeat(usize::try_from(extra).unwrap_or(usize::MAX))
                )
            } else {
                glyph.text
            };
            fragments.push(InlineFragment {
                text,
                bounds: CellRect::new(
                    signed(x),
                    i64::try_from(row_index).unwrap_or(i64::MAX),
                    glyph.width + extra,
                    1,
                ),
                style: glyph.style.style,
                visible: glyph.style.visible,
                sources: glyph.sources,
            });
            x += glyph.width + extra;
        }
    }
    Formatted {
        size: LogicalSize::new(measured_width, height),
        fragments,
        sources,
    }
}

pub(super) fn plain_size(
    text: &str,
    width: u64,
    white_space: WhiteSpace,
    overflow_wrap: OverflowWrap,
    tab_width: u16,
) -> LogicalSize {
    let container = Container {
        element: Element::Text { value: text.into() },
        white_space: Some(white_space),
        overflow_wrap: Some(overflow_wrap),
        ..Container::default()
    };
    let options = LayoutOptions {
        tab_width,
        ..LayoutOptions::default()
    };
    format(
        &[(&container, Vec::new())],
        width,
        &TextStyle::default(),
        &options,
    )
    .size
}

impl<M: LeafMeasure> Engine<'_, M> {
    pub(super) fn inline_nodes<'a>(
        sources: &[InlineSource<'a>],
        fragments: &mut Vec<InlineFragment>,
        skip: Option<&[usize]>,
    ) -> Vec<Draft<'a>> {
        fn build<'a>(
            index: usize,
            sources: &[InlineSource<'a>],
            fragments: &[InlineFragment],
            parent_origin: (i64, i64),
        ) -> Draft<'a> {
            let source = &sources[index];
            let regions: Vec<_> = fragments
                .iter()
                .filter(|fragment| {
                    fragment
                        .sources
                        .iter()
                        .any(|range| range.path.starts_with(&source.path))
                })
                .map(|fragment| fragment.bounds)
                .collect();
            let bounds = regions
                .iter()
                .copied()
                .reduce(CellRect::union)
                .unwrap_or_default();
            let children = sources
                .iter()
                .enumerate()
                .filter(|(_, child)| {
                    child.path.len() == source.path.len() + 1
                        && child.path.starts_with(&source.path)
                })
                .map(|(index, _)| build(index, sources, fragments, (bounds.x, bounds.y)))
                .collect();
            let text = if matches!(source.source.element, Element::Anchor { .. }) {
                fragments
                    .iter()
                    .filter(|fragment| {
                        inline_anchor_owner(sources, fragment) == Some(source.path.as_slice())
                    })
                    .cloned()
                    .map(|mut fragment| {
                        fragment.bounds = fragment.bounds.translated(-bounds.x, -bounds.y);
                        fragment
                    })
                    .collect()
            } else {
                Vec::new()
            };
            // Inline metadata shares the formatting context's background. Painting
            // it again after the context's glyphs erases links and styled spans.
            let mut style = source.style.clone();
            style.style.bg = source
                .source
                .background
                .map(|color| Color::Rgb(color.r, color.g, color.b));
            Draft {
                source: source.source,
                path: source.path.clone(),
                key: node_key(source.source, &source.path),
                rect: bounds.translated(-parent_origin.0, -parent_origin.1),
                content: CellRect::new(0, 0, bounds.width, bounds.height),
                extents: LogicalSize::new(bounds.width, bounds.height),
                margin: Edges::default(),
                children,
                text,
                regions: regions
                    .into_iter()
                    .map(|rect| rect.translated(-bounds.x, -bounds.y))
                    .collect(),
                style,
                build_context: None,
                inputs: None,
            }
        }
        let nodes = sources
            .iter()
            .enumerate()
            .filter(|(_, source)| {
                if skip == Some(source.path.as_slice()) {
                    return false;
                }
                let parent = &source.path[..source.path.len().saturating_sub(1)];
                skip == Some(parent) || !sources.iter().any(|other| other.path == parent)
            })
            .map(|(index, _)| build(index, sources, fragments, (0, 0)))
            .collect();
        fragments.retain(|fragment| {
            inline_anchor_owner(sources, fragment).is_none_or(|owner| skip == Some(owner))
        });
        nodes
    }
}

// The deepest anchor owns a glyph; its metadata descendants never repaint it.
fn inline_anchor_owner<'a>(
    sources: &'a [InlineSource<'_>],
    fragment: &InlineFragment,
) -> Option<&'a [usize]> {
    sources
        .iter()
        .filter(|source| {
            matches!(source.source.element, Element::Anchor { .. })
                && fragment
                    .sources
                    .iter()
                    .any(|range| range.path.starts_with(&source.path))
        })
        .max_by_key(|source| source.path.len())
        .map(|source| source.path.as_slice())
}
