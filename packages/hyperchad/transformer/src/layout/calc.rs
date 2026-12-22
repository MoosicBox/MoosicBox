//! Layout calculation implementation for containers.
//!
//! This module provides the [`Calculator`](crate::layout::calc::Calculator) type for performing layout calculations
//! on container trees, including width/height calculation, flexbox layout, margin/padding,
//! and element positioning.

use bumpalo::Bump;
use paste::paste;

use crate::Container;

use super::font::{
    FontMetricsBounds, TextFontFamily, TextFontWeight, TextMeasureError, TextMeasureRequest,
};
use super::{Calc, LayoutError, LayoutErrorKind, TableSpanAxis, font::FontMetrics};

fn reset_text_wrap_metadata(root: &mut Container) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        node.calculated_text_wrap_width = None;
        stack.extend(node.children.iter_mut());
    }
}

#[derive(Clone)]
struct TextStyle {
    family: Option<alloc::rc::Rc<Vec<String>>>,
    weight: TextFontWeight,
    whitespace: Option<hyperchad_transformer_models::WhiteSpace>,
    overflow_wrap: Option<hyperchad_transformer_models::OverflowWrap>,
    size: f32,
    /// The parent's address and this node's index in it, from which
    /// [`TextMeasurements::path`] rebuilds the node's path for errors.
    parent: Option<(usize, usize)>,
}

/// A measurement's node address, its text's byte range in the node's text
/// and the wrap width's bits.
type MeasurementKey = (usize, usize, usize, u32);

// One style index per calculation; no Container cloning and no mutation of
// authored styles. Node addresses are stable throughout these layout passes,
// and so is each node's text, so measurements of it are reused across passes.
struct TextMeasurements<'a, F: FontMetrics> {
    metrics: &'a F,
    styles: alloc::collections::BTreeMap<usize, TextStyle>,
    measured: core::cell::RefCell<alloc::collections::BTreeMap<MeasurementKey, FontMetricsBounds>>,
    failure: core::cell::RefCell<Option<LayoutError>>,
}

/// Whether the HTML renderer emits this element as a block (or inline)
/// container rather than a flex container. Line boxes keep that.
pub(crate) fn authored_block_flow(node: &Container) -> bool {
    node.calculated_line_boxes || !node.is_flex_container()
}

/// Whether the HTML renderer emits this element as an inline-level box: an
/// inline element that it doesn't make a flex or grid container.
pub(crate) fn inline_level(node: &Container) -> bool {
    // (The calculator's line boxes don't make the element a flex container.)
    use crate::Element;
    let inline = matches!(
        node.element,
        Element::Anchor { .. }
            | Element::Span
            | Element::Button { .. }
            | Element::Input { .. }
            | Element::Textarea { .. }
            | Element::Select { .. }
            | Element::Image { .. }
    );
    #[cfg(feature = "canvas")]
    let inline = inline || matches!(node.element, Element::Canvas);
    inline
        && authored_block_flow(node)
        && !matches!(
            node.overflow_x,
            crate::models::LayoutOverflow::Wrap { grid: true }
        )
}

// Inline formatting contexts (CSS 2 §9.4.2). A block container holding only
// inline-level content (text and inline-level boxes) lays it out in line
// boxes: side by side, wrapping onto the next line when the line is full.
// The calculator expresses that as a wrapping, centered row; the HTML renderer
// emits the same markup as a plain block, so the browser does the same.
mod inline_formatting {
    use hyperchad_transformer_models::{AlignItems, LayoutDirection, LayoutOverflow, WhiteSpace};

    use crate::{Container, Element};

    fn inline_content(node: &Container) -> bool {
        matches!(node.element, Element::Raw { .. } | Element::Text { .. })
            || super::inline_level(node)
    }

    fn block_of_inline_content(node: &Container) -> bool {
        !node.is_flex_container()
            && !super::table_layout::structural(node)
            && node.relative_positioned_elements().count() > 1
            && node.relative_positioned_elements().all(inline_content)
    }

    fn expands(node: &Container) -> bool {
        node.overflow_x == LayoutOverflow::Expand && node.overflow_y == LayoutOverflow::Expand
    }

    pub(super) fn line_boxes(root: &mut Container) {
        let mut stack = vec![(root, WhiteSpace::Normal)];
        while let Some((node, inherited)) = stack.pop() {
            let white_space = node.white_space.unwrap_or(inherited);
            if block_of_inline_content(node) {
                if expands(node) {
                    node.direction = LayoutDirection::Row;
                    node.overflow_x = LayoutOverflow::Wrap { grid: false };
                    node.align_items = Some(AlignItems::Center);
                    node.calculated_line_boxes = true;
                } else if white_space == WhiteSpace::Preserve {
                    // Its one line never wraps, so it keeps its own
                    // overflow: a clipped line stays clipped.
                    node.direction = LayoutDirection::Row;
                    node.align_items = Some(AlignItems::Center);
                    node.calculated_line_boxes = true;
                }
            }
            stack.extend(node.children.iter_mut().map(|child| (child, white_space)));
        }
    }
}

/// A browser text field's default horizontal padding (`padding: 1px 2px`).
const TEXT_FIELD_PADDING_X: f32 = 2.0;
/// A browser text field's default vertical padding.
const TEXT_FIELD_PADDING_Y: f32 = 1.0;
/// A browser text field's default border width.
const TEXT_FIELD_BORDER: f32 = 2.0;
/// The width of a dropdown's arrow, inside its right edge.
const SELECT_ARROW_WIDTH: f32 = 16.0;

impl<'a, F: FontMetrics> TextMeasurements<'a, F> {
    fn new(
        metrics: &'a F,
        root: &Container,
        defaults: CalculatorDefaults,
    ) -> Result<Self, LayoutError> {
        let mut styles = alloc::collections::BTreeMap::new();
        let initial = TextStyle {
            family: None,
            weight: TextFontWeight::CompatibilityDefault,
            whitespace: None,
            overflow_wrap: None,
            size: defaults.font_size,
            parent: None,
        };
        let vw = root.calculated_width.unwrap_or_default();
        let vh = root.calculated_height.unwrap_or_default();
        let mut stack = vec![(root, initial)];
        while let Some((node, mut style)) = stack.pop() {
            let addr = core::ptr::from_ref(node).addr();
            if let Some(family) = &node.font_family {
                style.family = Some(alloc::rc::Rc::new(family.clone()));
            }
            if let Some(weight) = node.font_weight {
                style.weight = super::font::resolve_text_weight(
                    weight,
                    style.weight,
                    metrics.compatibility_weight(),
                )
                .map_err(|source| LayoutError {
                    path: Self::path_in(&styles, style.parent),
                    kind: LayoutErrorKind::TextMeasurement(source),
                })?;
            }
            if let Some(whitespace) = node.white_space {
                style.whitespace = Some(whitespace);
            }
            if let Some(overflow_wrap) = node.overflow_wrap {
                style.overflow_wrap = Some(overflow_wrap);
            }
            if let Some(size) = &node.font_size {
                style.size = size.calc(style.size, vw, vh);
            } else if !defaults.plain_headings
                && let crate::Element::Heading { size } = node.element
            {
                style.size = match size {
                    crate::HeaderSize::H1 => defaults.h1_font_size,
                    crate::HeaderSize::H2 => defaults.h2_font_size,
                    crate::HeaderSize::H3 => defaults.h3_font_size,
                    crate::HeaderSize::H4 => defaults.h4_font_size,
                    crate::HeaderSize::H5 => defaults.h5_font_size,
                    crate::HeaderSize::H6 => defaults.h6_font_size,
                };
            }
            for (index, child) in node.children.iter().enumerate().rev() {
                let mut inherited = style.clone();
                inherited.parent = Some((addr, index));
                stack.push((child, inherited));
            }
            styles.insert(addr, style);
        }
        Ok(Self {
            metrics,
            styles,
            measured: core::cell::RefCell::default(),
            failure: core::cell::RefCell::new(None),
        })
    }

    /// The child-index path of the node whose style has `parent`.
    fn path_in(
        styles: &alloc::collections::BTreeMap<usize, TextStyle>,
        mut parent: Option<(usize, usize)>,
    ) -> Vec<usize> {
        let mut path = Vec::new();
        while let Some((addr, index)) = parent {
            path.push(index);
            parent = styles.get(&addr).and_then(|style| style.parent);
        }
        path.reverse();
        path
    }

    fn path(&self, style: &TextStyle) -> Vec<usize> {
        Self::path_in(&self.styles, style.parent)
    }

    /// The cache key of measuring `text` when it is part of `node`'s own text.
    fn key(node: &Container, text: &str, width: f32) -> Option<MeasurementKey> {
        let (crate::Element::Raw { value } | crate::Element::Text { value }) = &node.element else {
            return None;
        };
        let start = text.as_ptr().addr().checked_sub(value.as_ptr().addr())?;
        (start + text.len() <= value.len()).then(|| {
            (
                core::ptr::from_ref(node).addr(),
                start,
                text.len(),
                width.to_bits(),
            )
        })
    }

    fn measure(
        &self,
        node: &Container,
        text: &str,
        width: f32,
    ) -> Result<FontMetricsBounds, LayoutError> {
        let style = &self.styles[&core::ptr::from_ref(node).addr()];
        let request = TextMeasureRequest {
            text,
            family: style
                .family
                .as_ref()
                .map_or(TextFontFamily::CompatibilityDefault, |names| {
                    TextFontFamily::Authored(names)
                }),
            weight: style.weight,
            size: style.size,
            wrap_width: width,
            whitespace: style.whitespace,
            overflow_wrap: style.overflow_wrap,
        };
        let fail = |source| LayoutError {
            path: self.path(style),
            kind: LayoutErrorKind::TextMeasurement(source),
        };
        if !request.size.is_finite()
            || request.size <= 0.0
            || request.wrap_width.is_nan()
            || request.wrap_width < 0.0
        {
            return Err(fail(TextMeasureError::InvalidRequest {
                message: "text size must be positive and finite; wrap width must be nonnegative"
                    .into(),
            }));
        }
        let key = Self::key(node, text, width);
        if let Some(bounds) = key.and_then(|key| self.measured.borrow().get(&key).cloned()) {
            return Ok(bounds);
        }
        let bounds = self.metrics.measure_text(&request).map_err(fail)?;
        if bounds.rows.iter().any(|row| {
            !row.width.is_finite() || !row.height.is_finite() || row.width < 0.0 || row.height < 0.0
        }) || !bounds.height().is_finite()
        {
            return Err(fail(TextMeasureError::Backend {
                message: "non-finite or negative logical text bounds".into(),
            }));
        }
        if let Some(key) = key {
            self.measured.borrow_mut().insert(key, bounds.clone());
        }
        Ok(bounds)
    }

    // Shared control policy: text rows/columns in logical font units plus
    // the browser's default text-field chrome, not backend widget minimums.
    // Native chrome must fit the allocated box.
    fn control_size(&self, node: &Container) -> Result<Option<(f32, f32)>, LayoutError> {
        use crate::{Element, Input, Number};
        if !matches!(
            node.element,
            Element::Input { .. } | Element::Textarea { .. } | Element::Select { .. }
        ) {
            return Ok(None);
        }
        let style = &self.styles[&core::ptr::from_ref(node).addr()];
        let count = |value: Option<&Number>, default: f32| -> Result<f32, LayoutError> {
            let value = match value {
                None => default,
                Some(value @ (Number::Integer(_) | Number::Real(_))) => value.calc(0.0, 0.0, 0.0),
                _ => {
                    return Err(LayoutError {
                        path: self.path(style),
                        kind: LayoutErrorKind::TextMeasurement(TextMeasureError::InvalidRequest {
                            message:
                                "control rows/columns must be positive integral unitless counts"
                                    .into(),
                        }),
                    });
                }
            };
            if !value.is_finite() || value <= 0.0 || value.fract() != 0.0 {
                return Err(LayoutError {
                    path: self.path(style),
                    kind: LayoutErrorKind::TextMeasurement(TextMeasureError::InvalidRequest {
                        message: "control rows/columns must be positive integral unitless counts"
                            .into(),
                    }),
                });
            }
            Ok(value)
        };
        let (columns, rows) = match &node.element {
            Element::Input {
                input: Input::Hidden { .. },
                ..
            } => return Ok(Some((0.0, 0.0))),
            Element::Input {
                input: Input::Checkbox { .. },
                ..
            } => return Ok(Some((style.size, style.size))),
            Element::Input {
                input: Input::Text { .. } | Input::Password { .. },
                ..
            } => (20.0, 1.0),
            Element::Textarea { rows, cols, .. } => {
                (count(cols.as_ref(), 20.0)?, count(rows.as_ref(), 2.0)?)
            }
            // A dropdown is as wide as its widest option, with an arrow, and
            // one line tall: its options open in a popup, outside the page.
            Element::Select { multiple, .. } if *multiple != Some(true) => {
                return self.dropdown_size(node);
            }
            // List box and file chrome have no approved shared policy. Do not
            // pretend these controls are text editors; authored sizes remain.
            _ => return Ok(None),
        };
        if node.width.is_some() && node.height.is_some() {
            return Ok(None);
        }
        let bounds = self.measure(node, "0", f32::INFINITY)?;
        // A browser's text field keeps its default chrome (`padding: 1px 2px`
        // and a 2px border) unless the author styles the box; it is part of
        // the control's intrinsic size here, inside the native editor.
        let authored_box = [
            &node.padding_left,
            &node.padding_right,
            &node.padding_top,
            &node.padding_bottom,
        ]
        .iter()
        .any(|x| x.is_some())
            || [
                &node.border_left,
                &node.border_right,
                &node.border_top,
                &node.border_bottom,
            ]
            .iter()
            .any(|x| x.is_some());
        let (chrome_x, chrome_y) = if authored_box {
            (0.0, 0.0)
        } else {
            (
                2.0f32.mul_add(TEXT_FIELD_PADDING_X, 2.0 * TEXT_FIELD_BORDER),
                2.0f32.mul_add(TEXT_FIELD_PADDING_Y, 2.0 * TEXT_FIELD_BORDER),
            )
        };
        let width = bounds.width().mul_add(columns, chrome_x);
        let height = bounds.height().mul_add(rows, chrome_y);
        if !width.is_finite() || !height.is_finite() {
            return Err(LayoutError {
                path: self.path(style),
                kind: LayoutErrorKind::InvalidGeometry,
            });
        }
        Ok(Some((width, height)))
    }

    /// A dropdown's size: its widest option label and its arrow, one line
    /// tall, inside the same default chrome as a text field.
    fn dropdown_size(&self, node: &Container) -> Result<Option<(f32, f32)>, LayoutError> {
        fn label(node: &Container) -> String {
            match &node.element {
                crate::Element::Text { value } | crate::Element::Raw { value } => value.clone(),
                _ => node.children.iter().map(label).collect(),
            }
        }
        if node.width.is_some() && node.height.is_some() {
            return Ok(None);
        }
        let mut width = 0.0f32;
        for option in &node.children {
            if matches!(option.element, crate::Element::Option { .. }) {
                width = width.max(self.measure(node, &label(option), f32::INFINITY)?.width());
            }
        }
        let height = self.measure(node, "0", f32::INFINITY)?.height();
        let (chrome_x, chrome_y) = if Self::authored_box(node) {
            (0.0, 0.0)
        } else {
            (
                2.0f32.mul_add(TEXT_FIELD_PADDING_X, 2.0 * TEXT_FIELD_BORDER),
                2.0f32.mul_add(TEXT_FIELD_PADDING_Y, 2.0 * TEXT_FIELD_BORDER),
            )
        };
        Ok(Some((
            width + chrome_x + SELECT_ARROW_WIDTH,
            height + chrome_y,
        )))
    }

    /// Whether the author styled a control's box, replacing its default
    /// padding and border.
    fn authored_box(node: &Container) -> bool {
        [
            &node.padding_left,
            &node.padding_right,
            &node.padding_top,
            &node.padding_bottom,
        ]
        .iter()
        .any(|x| x.is_some())
            || [
                &node.border_left,
                &node.border_right,
                &node.border_top,
                &node.border_bottom,
            ]
            .iter()
            .any(|x| x.is_some())
    }

    fn record(&self, error: LayoutError) {
        let mut failure = self.failure.borrow_mut();
        if failure.is_none() {
            *failure = Some(error);
        }
    }

    fn check(&self) -> Result<(), LayoutError> {
        self.failure.borrow_mut().take().map_or(Ok(()), Err)
    }

    fn failed(&self) -> bool {
        self.failure.borrow().is_some()
    }
}

// Table tracks are solved in the shared passes, before text reflow and ancestor
// allocation. Paths (never IDs) identify cells, including duplicate-ID trees.
mod table_layout {
    use alloc::collections::BTreeSet;

    use super::{Container, FontMetrics, LayoutError, LayoutErrorKind, TableSpanAxis};
    use crate::{Element, Number};

    // Bound each axis at 1024, grid slots at 65536, and cumulative grid
    // slots at 262144 per checked calculation. Reject, never truncate spans.
    const MAX_TRACKS: usize = 1024;
    const MAX_SLOTS: usize = 65_536;
    const MAX_TOTAL_SLOTS: usize = 262_144;

    struct Cell {
        path: Vec<usize>,
        row: usize,
        column: usize,
        rows: usize,
        columns: usize,
    }

    struct Grid {
        rows: Vec<Vec<usize>>,
        cells: Vec<Cell>,
        columns: usize,
        slots: usize,
    }

    fn error(path: &[usize], kind: LayoutErrorKind) -> LayoutError {
        LayoutError {
            path: path.to_vec(),
            kind,
        }
    }

    /// Whether a span attribute is something other than a positive, finite,
    /// integral unitless count.
    fn invalid_span(value: Option<&Number>) -> bool {
        match value {
            None => false,
            Some(Number::Integer(value)) => *value <= 0,
            Some(Number::Real(value)) => {
                !(value.is_finite() && *value > 0.0 && value.fract() == 0.0)
            }
            Some(_) => true,
        }
    }

    // Browsers parse a malformed `rowspan`/`colspan` as 1 instead of dropping
    // the table, so an invalid span degrades to a single track. Spans beyond
    // the allocation budget are still rejected.
    fn span(
        value: Option<&Number>,
        _axis: TableSpanAxis,
        path: &[usize],
    ) -> Result<usize, LayoutError> {
        if invalid_span(value) {
            return Ok(1);
        }
        let value = match value {
            None => return Ok(1),
            Some(Number::Real(value))
                if value.is_finite() && *value > 0.0 && value.fract() == 0.0 =>
            {
                // Check the allocation bound before the conversion, including on
                // platforms where usize cannot represent every finite f32.
                if *value > track_count(MAX_TRACKS) {
                    return Err(error(path, LayoutErrorKind::TableBudgetExceeded));
                }
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                {
                    *value as usize
                }
            }
            Some(Number::Integer(value)) => usize::try_from(*value)
                .map_err(|_| error(path, LayoutErrorKind::TableBudgetExceeded))?,
            _ => 1,
        };
        if value > MAX_TRACKS {
            return Err(error(path, LayoutErrorKind::TableBudgetExceeded));
        }
        Ok(value)
    }

    fn at<'a>(mut root: &'a Container, path: &[usize]) -> &'a Container {
        for index in path {
            root = &root.children[*index];
        }
        root
    }

    fn at_mut<'a>(mut root: &'a mut Container, path: &[usize]) -> &'a mut Container {
        for index in path {
            root = &mut root.children[*index];
        }
        root
    }

    // Anything that is not a TH/TD where a cell belongs is laid out as an
    // anonymous single-track cell, like the CSS table model wraps it.
    fn cell_spans(cell: &Container, path: &[usize]) -> Result<(usize, usize), LayoutError> {
        match &cell.element {
            Element::TH { rows, columns } | Element::TD { rows, columns } => Ok((
                span(rows.as_ref(), TableSpanAxis::Row, path)?,
                span(columns.as_ref(), TableSpanAxis::Column, path)?,
            )),
            _ => Ok((1, 1)),
        }
    }

    /// A row-level child that is not a TR acts as an anonymous row holding a
    /// single anonymous cell: the child itself.
    fn anonymous_row(row: &Container) -> bool {
        row.element != Element::TR
    }

    /// Visible row paths (TRs and anonymous rows) and the row-group ends.
    fn row_paths(table: &Container) -> Result<(Vec<Vec<usize>>, Vec<usize>), LayoutError> {
        let mut rows = Vec::new();
        let mut group_ends = Vec::new();
        for (index, child) in table.children.iter().enumerate() {
            match child.element {
                Element::THead | Element::TBody => {
                    if group_ends.last().copied().unwrap_or_default() < rows.len() {
                        group_ends.push(rows.len());
                    }
                    for (row_index, row) in child.children.iter().enumerate() {
                        if !child.is_hidden() && !row.is_hidden() {
                            rows.push(vec![index, row_index]);
                        }
                        if rows.len() > MAX_TRACKS {
                            return Err(error(
                                &[index, row_index],
                                LayoutErrorKind::TableBudgetExceeded,
                            ));
                        }
                    }
                    group_ends.push(rows.len());
                }
                // TRs and anonymous rows directly inside the table.
                _ => {
                    if !child.is_hidden() {
                        rows.push(vec![index]);
                    }
                }
            }
            if rows.len() > MAX_TRACKS {
                return Err(error(&[index], LayoutErrorKind::TableBudgetExceeded));
            }
        }
        group_ends.push(rows.len());
        if rows.len() > MAX_TRACKS {
            return Err(error(&[], LayoutErrorKind::TableBudgetExceeded));
        }
        Ok((rows, group_ends))
    }

    fn grid(table: &Container) -> Result<Grid, LayoutError> {
        let (rows, group_ends) = row_paths(table)?;
        let mut cells = Vec::new();
        let mut occupied = BTreeSet::new();
        let mut columns = 0;
        for (row_index, path) in rows.iter().enumerate() {
            let row = at(table, path);
            let end = *group_ends
                .iter()
                .find(|end| **end > row_index)
                .unwrap_or(&rows.len());
            let mut column = 0;
            let anonymous = anonymous_row(row);
            let row_cells: Vec<(Vec<usize>, &Container)> = if anonymous {
                vec![(path.clone(), row)]
            } else {
                row.children
                    .iter()
                    .enumerate()
                    .map(|(index, cell)| {
                        let mut path = path.clone();
                        path.push(index);
                        (path, cell)
                    })
                    .collect()
            };
            for (path, cell) in row_cells {
                let (row_span, column_span) = if anonymous {
                    (1, 1)
                } else {
                    cell_spans(cell, &path)?
                };
                if cell.is_hidden() {
                    continue;
                }
                // A row span never reaches past its row group.
                let row_span = row_span.min(end - row_index);
                while column < MAX_TRACKS
                    && (column..column + column_span).any(|x| occupied.contains(&(row_index, x)))
                {
                    column += 1;
                }
                if column + column_span > MAX_TRACKS
                    || occupied.len() + row_span * column_span > MAX_SLOTS
                {
                    return Err(error(&path, LayoutErrorKind::TableBudgetExceeded));
                }
                for y in row_index..row_index + row_span {
                    for x in column..column + column_span {
                        occupied.insert((y, x));
                    }
                }
                cells.push(Cell {
                    path,
                    row: row_index,
                    column,
                    rows: row_span,
                    columns: column_span,
                });
                column += column_span;
                columns = columns.max(column);
            }
        }
        let slots = rows.len() * columns;
        if slots > MAX_SLOTS {
            return Err(error(&[], LayoutErrorKind::TableBudgetExceeded));
        }
        Ok(Grid {
            rows,
            cells,
            columns,
            slots,
        })
    }

    pub(super) fn preflight(root: &Container) -> Result<(), LayoutError> {
        let mut stack = vec![(root, Vec::new())];
        let mut slots = 0usize;
        while let Some((node, path)) = stack.pop() {
            if let Element::TH { rows, columns } | Element::TD { rows, columns } = &node.element {
                for (value, axis) in [(rows, TableSpanAxis::Row), (columns, TableSpanAxis::Column)]
                {
                    if invalid_span(value.as_ref()) {
                        log::warn!(
                            "table layout: invalid {axis:?} span {value:?} at {path:?}; using 1"
                        );
                    }
                    span(value.as_ref(), axis, &path)?;
                }
            }
            if node.element == Element::Table {
                let grid = grid(node).map_err(|mut diagnostic| {
                    let mut full_path = path.clone();
                    full_path.extend(diagnostic.path);
                    diagnostic.path = full_path;
                    diagnostic
                })?;
                slots += grid.slots;
                if slots > MAX_TOTAL_SLOTS {
                    return Err(error(&path, LayoutErrorKind::TableBudgetExceeded));
                }
            }
            for (index, child) in node.children.iter().enumerate().rev() {
                let misplaced = match node.element {
                    Element::TR => {
                        !matches!(child.element, Element::TH { .. } | Element::TD { .. })
                    }
                    Element::Table => {
                        !matches!(child.element, Element::TR | Element::THead | Element::TBody)
                    }
                    Element::THead | Element::TBody => child.element != Element::TR,
                    _ => false,
                };
                if misplaced {
                    log::warn!(
                        "table layout: unexpected {} inside {} at {path:?}/{index}; laying it out as an anonymous cell",
                        child.element.tag_display_str(),
                        node.element.tag_display_str(),
                    );
                }
                let mut path = path.clone();
                path.push(index);
                stack.push((child, path));
            }
        }
        Ok(())
    }

    pub(super) fn reset_table_measurements(root: &mut Container) {
        let mut stack = vec![(root, false)];
        while let Some((node, inside)) = stack.pop() {
            let inside = inside || node.element == Element::Table;
            if inside {
                node.calculated_preferred_width = None;
                node.calculated_preferred_height = None;
                node.calculated_child_min_width = None;
                node.calculated_child_min_height = None;
                node.calculated_min_width = None;
                node.calculated_max_width = None;
                node.calculated_min_height = None;
                node.calculated_max_height = None;
                node.calculated_margin_left = None;
                node.calculated_margin_right = None;
                node.calculated_margin_top = None;
                node.calculated_margin_bottom = None;
                node.calculated_padding_left = None;
                node.calculated_padding_right = None;
                node.calculated_padding_top = None;
                node.calculated_padding_bottom = None;
                node.calculated_font_size = None;
            }
            for child in &mut node.children {
                stack.push((child, inside));
            }
        }
    }

    pub(super) fn geometry(root: &Container) -> Vec<[Option<f32>; 4]> {
        let mut result = Vec::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            result.push([
                node.calculated_width,
                node.calculated_height,
                node.calculated_x,
                node.calculated_y,
            ]);
            stack.extend(node.children.iter());
        }
        result
    }

    fn invalid_geometry(node: &Container) -> bool {
        [node.calculated_width, node.calculated_height]
            .into_iter()
            .flatten()
            .any(|value| value < 0.0)
            || [
                node.calculated_width,
                node.calculated_height,
                node.calculated_x,
                node.calculated_y,
            ]
            .into_iter()
            .flatten()
            .any(|value| !value.is_finite())
    }

    pub(super) fn validate_geometry(root: &Container) -> Result<(), LayoutError> {
        // Paths are only built once an invalid node is known to exist.
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if invalid_geometry(node) {
                return Err(first_invalid_geometry(root));
            }
            stack.extend(node.children.iter());
        }
        Ok(())
    }

    fn first_invalid_geometry(root: &Container) -> LayoutError {
        let mut stack = vec![(root, Vec::new())];
        while let Some((node, path)) = stack.pop() {
            if invalid_geometry(node) {
                return error(&path, LayoutErrorKind::InvalidGeometry);
            }
            for (index, child) in node.children.iter().enumerate().rev() {
                let mut path = path.clone();
                path.push(index);
                stack.push((child, path));
            }
        }
        error(&[], LayoutErrorKind::InvalidGeometry)
    }

    // Non-flex column flow keeps tables at measured row height and gives the
    // remaining allocation to ordinary unsized siblings. Do not stretch table
    // rows, discard measured sibling content, or change authored dimensions.
    pub(super) fn allocate_sibling_heights(parent: &mut Container) {
        use hyperchad_transformer_models::LayoutDirection;
        if parent.direction != LayoutDirection::Column
            || parent.is_flex_container()
            || !parent
                .relative_positioned_elements()
                .any(|child| child.element == Element::Table)
        {
            return;
        }
        let eligible = |child: &Container| {
            child.element != Element::Table && child.height.is_none() && !child.is_span()
        };
        let count = parent
            .relative_positioned_elements()
            .filter(|child| eligible(child))
            .count();
        if count == 0 {
            return;
        }
        let used: f32 = parent
            .relative_positioned_elements()
            .map(|child| child.bounding_calculated_height().unwrap_or_default())
            .sum();
        let children = parent.relative_positioned_elements().count();
        #[allow(clippy::cast_precision_loss)]
        let gaps =
            parent.calculated_row_gap.unwrap_or_default() * children.saturating_sub(1) as f32;
        let surplus = (parent.calculated_height.unwrap_or_default() - used - gaps).max(0.0);
        if surplus == 0.0 {
            return;
        }
        #[allow(clippy::cast_precision_loss)]
        let increment = surplus / count as f32;
        for child in parent
            .relative_positioned_elements_mut()
            .filter(|child| eligible(child))
        {
            child.calculated_height = Some(child.calculated_height.unwrap_or_default() + increment);
        }
    }

    pub(super) const fn structural(node: &Container) -> bool {
        matches!(
            node.element,
            Element::Table | Element::THead | Element::TBody | Element::TR
        )
    }

    fn horizontal_box(node: &Container) -> f32 {
        node.padding_border_x().unwrap_or_default()
            + node.margin_x().unwrap_or_default()
            + node.scrollbar_right.unwrap_or_default()
    }

    fn vertical_box(node: &Container) -> f32 {
        node.padding_border_y().unwrap_or_default()
            + node.margin_y().unwrap_or_default()
            + node.scrollbar_bottom.unwrap_or_default()
    }

    fn track_count(count: usize) -> f32 {
        f32::from(u16::try_from(count).expect("bounded table track count"))
    }

    // Equal increments satisfy spanning constraints without depending on cell IDs.
    fn satisfy(tracks: &mut [f32], start: usize, count: usize, minimum: f32) {
        let tracks = &mut tracks[start..start + count];
        let deficit = minimum - tracks.iter().sum::<f32>();
        if deficit > 0.0 {
            let increment = deficit / track_count(count);
            for track in tracks {
                *track += increment;
            }
        }
    }

    /// The min-content outer width: the widest unbreakable content, or the
    /// node's own fixed width/min-width when larger, plus its box and margins.
    pub(super) fn minimum_width<F: FontMetrics>(
        node: &Container,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
    ) -> Result<f32, LayoutError> {
        minimum(node, measurements, vw, vh, true)
    }

    /// Like [`minimum_width`], but ignoring the node's own specified width
    /// and min-width: the content-size suggestion of a flex item.
    pub(super) fn content_minimum_width<F: FontMetrics>(
        node: &Container,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
    ) -> Result<f32, LayoutError> {
        minimum(node, measurements, vw, vh, false)
    }

    fn minimum<F: FontMetrics>(
        node: &Container,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
        own_constraints: bool,
    ) -> Result<f32, LayoutError> {
        if node.is_hidden() {
            return Ok(0.0);
        }
        let content = match &node.element {
            Element::Raw { value } | Element::Text { value } => {
                let mut width = 0.0_f32;
                let style = &measurements.styles[&core::ptr::from_ref(node).addr()];
                if style.whitespace == Some(hyperchad_transformer_models::WhiteSpace::Preserve) {
                    width = measurements.measure(node, value, f32::INFINITY)?.width();
                } else if style.overflow_wrap
                    == Some(hyperchad_transformer_models::OverflowWrap::Anywhere)
                {
                    // `anywhere` may break between any two characters, so
                    // its min-content size is the widest one. (`break-word`
                    // breaks only overflowing lines and keeps the words.)
                    let mut seen = alloc::collections::BTreeSet::new();
                    for character in value.chars().filter(|c| !c.is_whitespace()) {
                        if seen.insert(character) {
                            let mut buffer = [0; 4];
                            let character = character.encode_utf8(&mut buffer);
                            width = width.max(
                                measurements
                                    .measure(node, character, f32::INFINITY)?
                                    .width(),
                            );
                        }
                    }
                } else {
                    for word in value.split_whitespace() {
                        width = width.max(measurements.measure(node, word, f32::INFINITY)?.width());
                    }
                }
                width
            }
            Element::Table => node.calculated_child_min_width.unwrap_or_default(),
            _ => {
                let mut width = 0.0_f32;
                // A row's items sit side by side (with gaps between them)
                // unless it wraps, when the widest item is the minimum.
                let row = node.element == Element::TR
                    || (node.direction == hyperchad_transformer_models::LayoutDirection::Row
                        && !matches!(
                            node.overflow_x,
                            hyperchad_transformer_models::LayoutOverflow::Wrap { .. }
                        ));
                let mut count = 0_u16;
                for child in node.relative_positioned_elements() {
                    let child_width = minimum_width(child, measurements, vw, vh)?;
                    count = count.saturating_add(1);
                    if row {
                        width += child_width;
                    } else {
                        width = width.max(child_width);
                    }
                }
                if row && node.element != Element::TR {
                    width = node
                        .calculated_column_gap
                        .unwrap_or_default()
                        .mul_add(f32::from(count.saturating_sub(1)), width);
                }
                width
            }
        };
        if !own_constraints {
            return Ok(content + horizontal_box(node));
        }
        // Authored widths are border-box sizes.
        let fixed = node
            .width
            .as_ref()
            .and_then(Number::as_fixed)
            .map(|n| n.calc(0.0, vw, vh) - node.content_inset_x().unwrap_or_default());
        // A fixed-width box that clips what overflows it takes its width
        // whatever its content: what's wider is cut off, not pushed out.
        let clips = matches!(
            node.overflow_x,
            hyperchad_transformer_models::LayoutOverflow::Hidden
                | hyperchad_transformer_models::LayoutOverflow::Auto
                | hyperchad_transformer_models::LayoutOverflow::Scroll
        );
        let content = match fixed {
            Some(_) if clips => 0.0,
            _ => content,
        };
        Ok(content
            .max(fixed.unwrap_or_default())
            .max(node.calculated_min_width.unwrap_or_default())
            + horizontal_box(node))
    }

    // Generic preferred dimensions already include this container's box
    // additions; authored dimensions are border-box sizes, so only margins
    // are added to them.
    fn columns<F: FontMetrics>(
        table: &Container,
        grid: &Grid,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
    ) -> Result<(Vec<f32>, Vec<f32>), LayoutError> {
        let mut minima = vec![0.0; grid.columns];
        let mut preferred = vec![0.0; grid.columns];
        // Non-spanning constraints first makes the result independent of whether
        // a spanning heading precedes or follows an ordinary body row.
        for spanning in [false, true] {
            for cell in &grid.cells {
                if (cell.columns > 1) != spanning {
                    continue;
                }
                let node = at(table, &cell.path);
                let authored = node.width.as_ref().map_or(0.0, |n| {
                    n.calc(table.calculated_width.unwrap_or_default(), vw, vh)
                });
                let min_constraint = node.min_width.as_ref().map_or(0.0, |n| {
                    n.calc(table.calculated_width.unwrap_or_default(), vw, vh)
                });
                let margin = node.margin_x().unwrap_or_default();
                let min = minimum_width(node, measurements, vw, vh)?
                    .max(authored.max(min_constraint) + margin);
                let desired = node
                    .calculated_preferred_width
                    .unwrap_or_default()
                    .max(authored + margin);
                satisfy(&mut minima, cell.column, cell.columns, min);
                satisfy(&mut preferred, cell.column, cell.columns, desired.max(min));
            }
        }
        for (preferred, minimum) in preferred.iter_mut().zip(&minima) {
            *preferred = preferred.max(*minimum);
        }
        Ok((minima, preferred))
    }

    pub(super) fn intrinsic<F: FontMetrics>(
        table: &mut Container,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
    ) -> Result<(), LayoutError> {
        if table.element != Element::Table {
            return Ok(());
        }
        let grid = grid(table).expect("table preflight");
        let (minima, preferred) = columns(table, &grid, measurements, vw, vh)?;
        table.calculated_child_min_width = Some(minima.iter().sum());
        table.calculated_preferred_width = Some(preferred.iter().sum());
        Ok(())
    }

    pub(super) fn distribute(tracks: &mut [f32], minima: &[f32], available: f32) {
        if tracks.is_empty() {
            return;
        }
        let total = tracks.iter().sum::<f32>();
        if available >= total {
            let increment = (available - total) / track_count(tracks.len());
            for track in tracks {
                *track += increment;
            }
        } else {
            // Equal deficit with saturated minima. When minima exceed the box,
            // retain the larger track sum: the authored overflow mode handles it.
            let mut deficit = total - available;
            for _ in 0..tracks.len() {
                let count = tracks
                    .iter()
                    .zip(minima)
                    .filter(|(track, min)| **track > **min)
                    .count();
                if count == 0 || deficit <= 0.0 {
                    break;
                }
                let share = deficit / track_count(count);
                for (track, min) in tracks.iter_mut().zip(minima) {
                    let reduction = (*track - *min).max(0.0).min(share);
                    *track -= reduction;
                    deficit -= reduction;
                }
            }
        }
    }

    pub(super) fn widths<F: FontMetrics>(
        table: &mut Container,
        measurements: &super::TextMeasurements<'_, F>,
        vw: f32,
        vh: f32,
    ) -> Result<(), LayoutError> {
        let grid = grid(table).expect("table preflight");
        let (minima, mut tracks) = columns(table, &grid, measurements, vw, vh)?;
        distribute(
            &mut tracks,
            &minima,
            table.calculated_width.unwrap_or_default(),
        );
        let width = tracks.iter().sum::<f32>();
        for child in &mut table.children {
            if matches!(child.element, Element::THead | Element::TBody) {
                child.calculated_width = Some((width - horizontal_box(child)).max(0.0));
            }
        }
        for path in &grid.rows {
            let row = at_mut(table, path);
            row.calculated_width = Some((width - horizontal_box(row)).max(0.0));
        }
        for cell in &grid.cells {
            let outer = tracks[cell.column..cell.column + cell.columns]
                .iter()
                .sum::<f32>();
            let node = at_mut(table, &cell.path);
            node.calculated_width = Some((outer - horizontal_box(node)).max(0.0));
            node.calculated_x = Some(tracks[..cell.column].iter().sum());
        }
        Ok(())
    }

    pub(super) fn heights(table: &mut Container, vw: f32, vh: f32) {
        let grid = grid(table).expect("table preflight");
        let mut tracks = vec![0.0; grid.rows.len()];
        for (index, path) in grid.rows.iter().enumerate() {
            let row = at(table, path);
            tracks[index] = (row.height.as_ref().map_or(0.0, |n| {
                n.calc(table.calculated_height.unwrap_or_default(), vw, vh)
            }) - row.content_inset_y().unwrap_or_default())
            .max(row.calculated_min_height.unwrap_or_default())
                + vertical_box(row);
        }
        for spanning in [false, true] {
            for cell in &grid.cells {
                if (cell.rows > 1) != spanning {
                    continue;
                }
                let node = at(table, &cell.path);
                let authored = node.height.as_ref().map_or(0.0, |n| {
                    n.calc(table.calculated_height.unwrap_or_default(), vw, vh)
                });
                let height = node
                    .calculated_preferred_height
                    .unwrap_or_default()
                    .max(authored + node.margin_y().unwrap_or_default())
                    .max(node.calculated_min_height.unwrap_or_default() + vertical_box(node));
                satisfy(&mut tracks, cell.row, cell.rows, height);
            }
        }
        let mut section_offsets = vec![0.0; table.children.len()];
        for (index, path) in grid.rows.iter().enumerate() {
            let row = at_mut(table, path);
            row.calculated_height = Some((tracks[index] - vertical_box(row)).max(0.0));
            row.calculated_preferred_height = row.calculated_height;
            row.calculated_child_min_height = row.calculated_height;
            row.calculated_x = Some(0.0);
            row.calculated_y = Some(if path.len() == 1 {
                tracks[..index].iter().sum()
            } else {
                section_offsets[path[0]]
            });
            section_offsets[path[0]] += tracks[index];
        }
        let mut offset = 0.0;
        for (index, child) in table.children.iter_mut().enumerate() {
            if matches!(child.element, Element::THead | Element::TBody) {
                child.calculated_x = Some(0.0);
                child.calculated_y = Some(offset);
                child.calculated_height =
                    Some((section_offsets[index] - vertical_box(child)).max(0.0));
                child.calculated_preferred_height = child.calculated_height;
                child.calculated_child_min_height = child.calculated_height;
            }
            offset += section_offsets[index];
        }
        for cell in &grid.cells {
            let height = tracks[cell.row..cell.row + cell.rows].iter().sum::<f32>();
            let anonymous_row = grid.rows[cell.row] == cell.path;
            let node = at_mut(table, &cell.path);
            node.calculated_height = Some((height - vertical_box(node)).max(0.0));
            if !anonymous_row {
                node.calculated_y = Some(0.0);
            }
        }
        table.calculated_preferred_height = Some(tracks.iter().sum());
        table.calculated_child_min_height = table.calculated_preferred_height;
    }
}

// CSS flexbox "resolve flexible lengths" (css-flexbox-1 §9.7) for one line.
// Sizes are content sizes; `extra` holds the item's padding, borders,
// scrollbar gutter and margins on the main axis.
pub(super) mod flex_layout {
    #[derive(Clone, Copy, Debug)]
    pub struct Item {
        pub base: f32,
        pub min: f32,
        pub max: f32,
        pub grow: f32,
        pub shrink: f32,
        pub extra: f32,
        pub size: f32,
    }

    impl Item {
        const fn clamp(&self, size: f32) -> f32 {
            size.min(self.max).max(self.min)
        }
    }

    /// Collects a wrapping container's items into flex lines
    /// (css-flexbox-1 §9.3): each line takes items while their hypothetical
    /// outer sizes and the gaps between them fit, and always at least one.
    /// The wrap pass breaks the resolved sizes the same way.
    pub fn lines(items: &[Item], gap: f32, available: f32) -> Vec<core::ops::Range<usize>> {
        let mut lines = vec![];
        let mut start = 0;
        let mut used = 0.0;
        for (index, item) in items.iter().enumerate() {
            let size = item.clamp(item.base) + item.extra;
            if index > start && crate::float_gt!(used + size, available) {
                lines.push(start..index);
                start = index;
                used = 0.0;
            }
            used += size + gap;
        }
        if start < items.len() {
            lines.push(start..items.len());
        }
        lines
    }

    /// Whether resolving the line shrinks any of the `selected` items.
    pub fn shrinks(items: &[Item], selected: &[bool], available: f32) -> bool {
        if !selected
            .iter()
            .zip(items)
            .any(|(selected, x)| *selected && x.shrink > 0.0)
        {
            return false;
        }
        let hypothetical: f32 = items.iter().map(|x| x.clamp(x.base) + x.extra).sum();
        available - hypothetical < 0.0
    }

    pub fn resolve(items: &mut [Item], available: f32) {
        if items.is_empty() || !available.is_finite() {
            return;
        }
        let hypothetical: f32 = items.iter().map(|x| x.clamp(x.base) + x.extra).sum();
        let initial_free = available - hypothetical;
        let growing = initial_free > 0.0;
        let mut frozen = vec![false; items.len()];
        for (item, frozen) in items.iter_mut().zip(&mut frozen) {
            let hypothetical = item.clamp(item.base);
            let factor = if growing { item.grow } else { item.shrink };
            if factor <= 0.0
                || (growing && item.base > hypothetical)
                || (!growing && item.base < hypothetical)
                || crate::float_eq!(initial_free, 0.0)
            {
                *frozen = true;
                item.size = hypothetical;
            }
        }
        for _ in 0..=items.len() {
            if frozen.iter().all(|x| *x) {
                break;
            }
            let used: f32 = items
                .iter()
                .zip(&frozen)
                .map(|(x, frozen)| if *frozen { x.size } else { x.base } + x.extra)
                .sum();
            let mut free = available - used;
            let factors: f32 = items
                .iter()
                .zip(&frozen)
                .filter(|(_, frozen)| !**frozen)
                .map(|(x, _)| if growing { x.grow } else { x.shrink })
                .sum();
            if factors < 1.0 && (initial_free * factors).abs() < free.abs() {
                free = initial_free * factors;
            }
            let scaled: f32 = items
                .iter()
                .zip(&frozen)
                .filter(|(_, frozen)| !**frozen)
                .map(|(x, _)| x.shrink * x.base)
                .sum();
            let mut violation = 0.0;
            // Per item: the clamp adjustment (positive for a min violation).
            let mut adjustments = vec![0.0_f32; items.len()];
            for ((item, frozen), adjustment) in items.iter_mut().zip(&frozen).zip(&mut adjustments)
            {
                if *frozen {
                    continue;
                }
                let target = if growing {
                    item.base + free * item.grow / factors
                } else if scaled > 0.0 {
                    item.base + free * (item.shrink * item.base) / scaled
                } else {
                    item.base
                };
                item.size = item.clamp(target);
                *adjustment = item.size - target;
                violation += *adjustment;
            }
            for (frozen, adjustment) in frozen.iter_mut().zip(&adjustments) {
                if *frozen {
                    continue;
                }
                if crate::float_eq!(violation, 0.0)
                    || (violation > 0.0 && *adjustment > 0.0)
                    || (violation < 0.0 && *adjustment < 0.0)
                {
                    *frozen = true;
                }
            }
        }
    }
}

/// Default styling values for text elements.
#[derive(Debug, Clone, Copy)]
pub struct CalculatorDefaults {
    /// Default font size.
    pub font_size: f32,
    /// Default top margin for text.
    pub font_margin_top: f32,
    /// Default bottom margin for text.
    pub font_margin_bottom: f32,
    /// Font size for H1 heading elements.
    pub h1_font_size: f32,
    /// Top margin for H1 heading elements.
    pub h1_font_margin_top: f32,
    /// Bottom margin for H1 heading elements.
    pub h1_font_margin_bottom: f32,
    /// Font size for H2 heading elements.
    pub h2_font_size: f32,
    /// Top margin for H2 heading elements.
    pub h2_font_margin_top: f32,
    /// Bottom margin for H2 heading elements.
    pub h2_font_margin_bottom: f32,
    /// Font size for H3 heading elements.
    pub h3_font_size: f32,
    /// Top margin for H3 heading elements.
    pub h3_font_margin_top: f32,
    /// Bottom margin for H3 heading elements.
    pub h3_font_margin_bottom: f32,
    /// Font size for H4 heading elements.
    pub h4_font_size: f32,
    /// Top margin for H4 heading elements.
    pub h4_font_margin_top: f32,
    /// Bottom margin for H4 heading elements.
    pub h4_font_margin_bottom: f32,
    /// Font size for H5 heading elements.
    pub h5_font_size: f32,
    /// Top margin for H5 heading elements.
    pub h5_font_margin_top: f32,
    /// Bottom margin for H5 heading elements.
    pub h5_font_margin_bottom: f32,
    /// Font size for H6 heading elements.
    pub h6_font_size: f32,
    /// Top margin for H6 heading elements.
    pub h6_font_margin_top: f32,
    /// Bottom margin for H6 heading elements.
    pub h6_font_margin_bottom: f32,
    /// Headings get no native size or margins (see
    /// [`crate::element_defaults::ElementDefaults::plain`]).
    pub plain_headings: bool,
    /// Lists get no native indent or margins (see
    /// [`crate::element_defaults::ElementDefaults::plain`]).
    pub plain_lists: bool,
}

impl CalculatorDefaults {
    /// These defaults with the native chrome `element_defaults` drops removed.
    #[must_use]
    pub fn with_element_defaults(
        mut self,
        element_defaults: &crate::element_defaults::ElementDefaults,
    ) -> Self {
        use crate::element_defaults::ElementKind;

        self.plain_headings = element_defaults.is_plain(ElementKind::Heading);
        self.plain_lists = element_defaults.is_plain(ElementKind::List);
        self
    }
}

/// Layout calculator that computes container dimensions and positions.
pub struct Calculator<F: FontMetrics> {
    font_metrics: F,
    defaults: CalculatorDefaults,
    scrollbar_size: Option<f32>,
}

impl<F: FontMetrics> Calculator<F> {
    /// Creates a new calculator with the given font metrics and defaults.
    ///
    /// Scrollbar gutters use the global [`crate::layout::get_scrollbar_size`]
    /// (16 by default) unless [`Self::with_scrollbar_size`] overrides it.
    #[must_use]
    pub const fn new(font_metrics: F, defaults: CalculatorDefaults) -> Self {
        Self {
            font_metrics,
            defaults,
            scrollbar_size: None,
        }
    }

    /// Sets the width, in logical pixels, of the scrollbar gutter reserved
    /// inside `overflow: scroll` boxes and overflowing `overflow: auto` boxes.
    ///
    /// Use `0.0` for overlay scrollbars that take no layout space.
    #[must_use]
    pub const fn with_scrollbar_size(mut self, size: f32) -> Self {
        self.scrollbar_size = Some(size);
        self
    }

    /// The scrollbar gutter width this calculator reserves.
    #[must_use]
    pub fn scrollbar_size(&self) -> f32 {
        self.scrollbar_size
            .unwrap_or_else(|| f32::from(crate::layout::get_scrollbar_size()))
    }
}

// Scrollbar gutters, like a browser's classic scrollbars: `overflow: scroll`
// always reserves one and `overflow: auto` reserves one once its content
// overflows. The gutter sits inside the border box, so it narrows the content.
/// Replaced content (images) with a renderer-supplied natural size.
mod replaced {
    use crate::{Container, Number};

    /// The content size on one axis of an image whose size on that axis is
    /// not authored, like an HTML `<img>`: from the other axis's size through
    /// the natural aspect ratio when that is known (an authored height for
    /// the width, the laid-out width for the height), else its natural size.
    pub(super) fn natural_size(
        node: &Container,
        width_axis: bool,
        view_width: f32,
        view_height: f32,
    ) -> Option<f32> {
        if !matches!(node.element, crate::Element::Image { .. }) {
            return None;
        }
        let (width, height) = node.intrinsic_size?;
        if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
            return None;
        }
        if width_axis {
            let authored_height = node.height.as_ref().and_then(Number::as_fixed).map(|size| {
                (size.calc(0.0, view_width, view_height)
                    - node.content_inset_y().unwrap_or_default())
                .max(0.0)
            });
            Some(authored_height.map_or(width, |authored| authored * width / height))
        } else {
            Some(
                node.calculated_width
                    .map_or(height, |laid_out| laid_out * height / width),
            )
        }
    }

    /// Whether `node` keeps its natural width instead of stretching across
    /// a block (non-flex) column, as an inline `<img>` does.
    pub(super) const fn keeps_natural_width(node: &Container) -> bool {
        matches!(node.element, crate::Element::Image { .. })
            && node.width.is_none()
            && node.intrinsic_size.is_some()
    }
}

/// Wrapping columns (`overflow-y: wrap` in a column): a flex column with
/// `flex-wrap: wrap`, whose items fill one column (flex line) after another.
mod column_wrap {
    use hyperchad_transformer_models::{LayoutDirection, LayoutOverflow, LayoutPosition};

    use crate::Container;

    pub(super) fn is(node: &Container) -> bool {
        node.direction == LayoutDirection::Column
            && matches!(node.overflow_y, LayoutOverflow::Wrap { .. })
    }

    /// The column of every item of every wrapping column, in tree order.
    pub(super) fn columns(root: &Container) -> Vec<Option<u32>> {
        let mut columns = Vec::new();
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if is(node) {
                columns.extend(node.relative_positioned_elements().map(|child| {
                    match child.calculated_position {
                        Some(LayoutPosition::Wrap { col, .. }) => Some(col),
                        _ => None,
                    }
                }));
            }
            stack.extend(node.children.iter().rev());
        }
        columns
    }

    /// The width of each column: its widest item.
    pub(super) fn widths(
        parent: &Container,
        width: impl Fn(&Container) -> Option<f32>,
    ) -> Vec<f32> {
        let mut widths: Vec<f32> = Vec::new();
        for child in parent.relative_positioned_elements() {
            let Some(LayoutPosition::Wrap { col, .. }) = child.calculated_position else {
                continue;
            };
            let col = col as usize;
            if widths.len() <= col {
                widths.resize(col + 1, 0.0);
            }
            widths[col] = widths[col].max(width(child).unwrap_or_default());
        }
        widths
    }
}

mod scrollbar_gutter {
    use hyperchad_transformer_models::LayoutOverflow;

    use crate::Container;

    // Each pass can only add gutters, so layout settles; nested `auto` boxes
    // that start overflowing because an ancestor's gutter narrowed them need
    // another pass, bounded here.
    pub(super) const MAX_PASSES: usize = 4;

    pub(super) fn reset(root: &mut Container, size: f32) {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            node.scrollbar_right = (node.overflow_y == LayoutOverflow::Scroll).then_some(size);
            node.scrollbar_bottom = (node.overflow_x == LayoutOverflow::Scroll).then_some(size);
            stack.extend(node.children.iter_mut());
        }
    }

    fn overflows(node: &Container) -> (bool, bool) {
        let mut right = 0.0_f32;
        let mut bottom = 0.0_f32;
        for child in node.relative_positioned_elements() {
            right = right.max(
                child.calculated_x.unwrap_or_default()
                    + child.bounding_calculated_width().unwrap_or_default(),
            );
            bottom = bottom.max(
                child.calculated_y.unwrap_or_default()
                    + child.bounding_calculated_height().unwrap_or_default(),
            );
        }
        (
            crate::float_gt!(right, node.calculated_width.unwrap_or_default()),
            crate::float_gt!(bottom, node.calculated_height.unwrap_or_default()),
        )
    }

    /// Adds gutters to `auto` boxes whose content overflows. Returns whether
    /// any gutter was added.
    pub(super) fn add_overflowing(root: &mut Container, size: f32) -> bool {
        let mut added = false;
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if !node.is_hidden() {
                let (x, y) = overflows(node);
                if y && node.overflow_y == LayoutOverflow::Auto && node.scrollbar_right.is_none() {
                    node.scrollbar_right = Some(size);
                    added = true;
                }
                if x && node.overflow_x == LayoutOverflow::Auto && node.scrollbar_bottom.is_none() {
                    node.scrollbar_bottom = Some(size);
                    added = true;
                }
            }
            stack.extend(node.children.iter_mut());
        }
        added
    }
}

#[cfg(feature = "benchmark")]
macro_rules! time {
    ($label:tt, $expr:expr $(,)?) => {{
        let before = switchy_time::now();
        let ret = $expr;
        let duration = switchy_time::now().duration_since(before).unwrap();
        log::info!("{}: took {}µs", $label, duration.as_micros());
        ret
    }};
}

#[cfg(not(feature = "benchmark"))]
macro_rules! time {
    ($label:tt, $expr:expr $(,)?) => {
        $expr
    };
}

macro_rules! update_changed {
    ($changed:ident, $($reason:tt)+) => {{
        if core::option_env!("LOG_ON_CHANGED") == Some("1") {
            let reason = format!($($reason)*);
            log::info!("change triggered because {reason}");
        }
        $changed = true;
    }};
}

#[cfg_attr(feature = "profiling", profiling::all_functions)]
impl<F: FontMetrics> Calc for Calculator<F> {
    #[allow(clippy::let_and_return, clippy::cognitive_complexity)]
    fn calc(&self, container: &mut Container) -> bool {
        self.try_calc(container)
            .unwrap_or_else(|error| panic!("{error}"))
    }

    fn try_calc(&self, container: &mut Container) -> Result<bool, LayoutError> {
        table_layout::preflight(container)?;
        if container.calculated_width.is_none() || container.calculated_height.is_none() {
            return Err(LayoutError {
                path: Vec::new(),
                kind: LayoutErrorKind::InvalidGeometry,
            });
        }
        table_layout::validate_geometry(container)?;
        let before = table_layout::geometry(container);
        let measurements = TextMeasurements::new(&self.font_metrics, container, self.defaults)?;
        // The seeded root size is the viewport: the root's border box.
        let view_width = container.calculated_width.unwrap_or_default();
        let view_height = container.calculated_height.unwrap_or_default();
        let scrollbar_size = self.scrollbar_size();
        scrollbar_gutter::reset(container, scrollbar_size);
        inline_formatting::line_boxes(container);

        // Passes change sizes, never the tree, so they share one traversal.
        let bfs = container.bfs();
        let mut changed = false;
        for _ in 0..scrollbar_gutter::MAX_PASSES {
            container.calculated_width =
                Some((view_width - container.scrollbar_right.unwrap_or_default()).max(0.0));
            container.calculated_height =
                Some((view_height - container.scrollbar_bottom.unwrap_or_default()).max(0.0));
            let columns = column_wrap::columns(container);
            changed |= self.calc_pass(container, &bfs, &measurements)?;
            // Wrapping columns size their items from the previous pass's
            // columns, so a pass that changed them needs another one.
            let columns_changed = column_wrap::columns(container) != columns;
            if !scrollbar_gutter::add_overflowing(container, scrollbar_size) && !columns_changed {
                break;
            }
        }
        resolve_translations(container, view_width, view_height);
        table_layout::validate_geometry(container)?;
        Ok(changed || before != table_layout::geometry(container))
    }
}

// `translate` is a paint-time transform in CSS: it never moves layout, so it
// is resolved last, against each element's own border box.
fn resolve_translations(root: &mut Container, view_width: f32, view_height: f32) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        node.calculated_translate_x = node.translate_x.as_ref().map(|x| {
            x.calc(
                node.border_box_calculated_width().unwrap_or_default(),
                view_width,
                view_height,
            )
        });
        node.calculated_translate_y = node.translate_y.as_ref().map(|y| {
            y.calc(
                node.border_box_calculated_height().unwrap_or_default(),
                view_width,
                view_height,
            )
        });
        stack.extend(node.children.iter_mut());
    }
}

impl<F: FontMetrics> Calculator<F> {
    fn calc_pass(
        &self,
        container: &mut Container,
        bfs: &crate::BfsPaths,
        measurements: &TextMeasurements<'_, F>,
    ) -> Result<bool, LayoutError> {
        table_layout::reset_table_measurements(container);
        reset_text_wrap_metadata(container);
        log::trace!("calc: container={container}");

        let changed = time!("calc", {
            let arena = time!("arena", Bump::new());
            let context = arena.alloc(Container::default());
            time!(
                "calc_widths",
                self.calc_widths_measured(bfs, container, measurements)
            );
            measurements.check()?;
            time!(
                "calc_margin_and_padding",
                self.calc_margin_and_padding(bfs, container)
            );
            time!(
                "flex_width",
                Self::flex_width_measured(bfs, container, measurements)
            );
            measurements.check()?;
            time!(
                "wrap_horizontal",
                Self::wrap_horizontal_measured(bfs, container, measurements)
            );
            measurements.check()?;
            time!(
                "calc_heights",
                self.calc_heights_measured(bfs, container, measurements)
            );
            measurements.check()?;
            time!(
                "flex_height",
                Self::flex_height_measured(bfs, container, measurements)
            );
            measurements.check()?;
            time!(
                "position_elements",
                self.position_elements(&arena, bfs, container, context)
            )
        });
        Ok(changed)
    }
}

macro_rules! calc_size_on_axis {
    (
        $measurements:ident,
        $label:tt,
        $self:ident,
        $bfs:ident,
        $container:ident,
        $size:ident,
        $axis:ident,
        $cross_axis:ident,
        $x:ident,
        $y:ident,
        $unit:ident,
        $each_parent:expr,
        $each_child:expr
        $(,)?
    ) => {{
        use paste::paste;

        use crate::{LayoutDirection, LayoutOverflow, Position, float_eq};

        const LABEL: &str = $label;

        log::trace!("{LABEL}:\n{}", $container);

        // Traversal does not move containers; compare addresses, never authored
        // IDs (which may be zero or duplicated). No raw pointer is dereferenced.
        let root_ptr = core::ptr::from_ref::<Container>($container);
        let defaults = $self.defaults;
        let view_width = $container.calculated_width.expect("Missing view_width");
        let view_height = $container.calculated_height.expect("Missing view_height");

        $bfs.traverse_rev_with_parents_ref_mut(
            true,
            Container::default(),
            $container,
            |parent, mut context| {
                if core::ptr::eq(core::ptr::from_ref(parent), root_ptr) {
                    context.calculated_font_size = Some(defaults.font_size);
                    context.calculated_margin_top = Some(defaults.font_margin_top);
                    context.calculated_margin_bottom = Some(defaults.font_margin_bottom);
                }

                $each_parent(&mut *parent, view_width, view_height, &context, defaults);

                macro_rules! set_prop_to_context {
                    ($prop:ident) => {
                        if let Some(value) = paste!(parent.[<calculated_ $prop>]) {
                            paste!(context.[<calculated_ $prop>]) = Some(value);
                        }
                    };
                }

                set_prop_to_context!(font_size);
                set_prop_to_context!(margin_top);
                set_prop_to_context!(margin_bottom);

                context
            },
            |parent, context| {
                if $measurements.failed() { return; }
                let mut min_size = 0.0;
                let mut preferred_size = 0.0;

                if let Some(gap) = paste!(parent.[<$cross_axis:lower _gap>]).as_ref().and_then(crate::Number::as_fixed) {
                    let gap = gap.calc(0.0, view_width, view_height);
                    log::trace!("{LABEL}: setting gap={gap}");
                    paste!(parent.[<calculated_ $cross_axis:lower _gap>]) = Some(gap);
                }

                let direction = parent.direction;
                let overflow = paste!(parent.[<overflow_ $unit>]);

                for child in &mut parent.children {
                    log::trace!("{LABEL}: container:\n{child}");

                    $each_child(&mut *child, view_width, view_height, context, defaults);

                    // Authored sizes are border-box sizes (the HTML renderer
                    // emits `box-sizing: border-box`); calculated sizes are
                    // content sizes, so the fixed padding, borders and
                    // scrollbar gutter on this axis come off. Dynamic insets
                    // are handled in the flex pass.
                    let gutter = if stringify!($size) == "width" {
                        child.scrollbar_right
                    } else {
                        child.scrollbar_bottom
                    }
                    .unwrap_or_default();
                    let fixed_inset = [paste!(child.[<padding_ $x>]).as_ref(), paste!(child.[<padding_ $y>]).as_ref()]
                        .into_iter()
                        .chain([paste!(child.[<border_ $x>]).as_ref(), paste!(child.[<border_ $y>]).as_ref()].map(|border| border.map(|(_, size)| size)))
                        .flatten()
                        .filter_map(crate::Number::as_fixed)
                        .map(|size| size.calc(0.0, view_width, view_height))
                        .sum::<f32>()
                        + gutter;

                    if let Some(max) = paste!(child.[<max_ $size>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = (max.calc(0.0, view_width, view_height) - fixed_inset).max(0.0);
                        log::trace!("{LABEL}: calculated_max_size={size}");
                        paste!(child.[<calculated_max_ $size>]) = Some(size);
                    }
                    if let Some(min) = paste!(child.[<min_ $size>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = (min.calc(0.0, view_width, view_height) - fixed_inset).max(0.0);
                        log::trace!("{LABEL}: calculated_min_size={size}");
                        paste!(child.[<calculated_min_ $size>]) = Some(size);
                    }

                    let intrinsic_control = match $measurements.control_size(child) {
                        Ok(size) => size,
                        Err(error) => { $measurements.record(error); return; }
                    };
                    let (mut min, mut preferred) = if let Some(size) = child.$size.as_ref().and_then(Number::as_fixed) {
                        let new_size = (size.calc(0.0, view_width, view_height) - fixed_inset).max(0.0);

                        paste!(child.[<calculated_ $size>]) = Some(new_size);
                        (Some(new_size), new_size)
                    } else if let (LayoutDirection::Row, crate::Element::Raw { value } | crate::Element::Text { value }) = (LayoutDirection::$axis, &child.element) {
                        log::trace!("{LABEL}: measuring text={value}");
                        let bounds = match $measurements.measure(child, value, f32::INFINITY) {
                            Ok(bounds) => bounds,
                            Err(error) => { $measurements.record(error); return; }
                        };
                        log::trace!("{LABEL}: measured bounds={bounds:?}");
                        let width = bounds.width();
                        let height = bounds.height();

                        child.calculated_width = Some(width);
                        child.calculated_height = Some(height);
                        child.calculated_preferred_height = Some(height);
                        child.calculated_text_wrap_width = Some(f32::INFINITY);

                        (None, width)
                    } else if let Some(size) = $crate::layout::calc::replaced::natural_size(child, stringify!($size) == "width", view_width, view_height) {
                        paste!(child.[<calculated_ $size>]) = Some(size);
                        (None, size)
                    } else if child.$size.is_none() && intrinsic_control.is_some() {
                        let (width, height) = intrinsic_control.expect("checked control intrinsic size");
                        let size = if stringify!($size) == "width" { width } else { height };
                        paste!(child.[<calculated_ $size>]) = Some(size);
                        // Editor columns are a preferred width, not a hard
                        // minimum that would force narrow ancestors to overflow.
                        // A dropdown can't shrink below its widest option along
                        // a row (its main axis, as CSS's `min-width: auto`);
                        // across a column it fits the column, as when CSS
                        // stretches it, rather than widening every ancestor.
                        let dropdown = matches!(child.element, crate::Element::Select { multiple, .. } if multiple != Some(true))
                            && direction == LayoutDirection::Row;
                        (Some(if stringify!($size) == "width" && !dropdown { 0.0 } else { size }), size)
                    } else if let Some(size) = paste!(child.[<calculated_preferred_ $size>]) {
                        paste!(child.[<calculated_ $size>]) = Some(size);
                        // Laid-out text can't be shorter than its lines.
                        let text = matches!(child.element, crate::Element::Raw { .. } | crate::Element::Text { .. });
                        if text && stringify!($size) == "height" {
                            (Some(size), size)
                        } else {
                            (paste!(child.[<calculated_child_min_ $size>]), size)
                        }
                    } else if let Some(size) = paste!(child.[<calculated_child_min_ $size>]) {
                        paste!(child.[<calculated_ $size>]) = Some(size);
                        (Some(size), size)
                    } else {
                        paste!(child.[<calculated_ $size>]) = Some(0.0);
                        (None, 0.0)
                    };

                    if let Some(calculated_max) = paste!(child.[<calculated_max_ $size>]) {
                        if let Some(existing) = &mut paste!(child.[<calculated_ $size>]) {
                            if *existing > calculated_max {
                                *existing = calculated_max;
                                preferred = calculated_max;
                            }
                        } else {
                            paste!(child.[<calculated_ $size>]) = Some(calculated_max);
                            preferred = calculated_max;
                        }
                    }
                    if let Some(calculated_min) = paste!(child.[<calculated_min_ $size>]) {
                        if let Some(existing) = &mut paste!(child.[<calculated_ $size>]) {
                            if *existing < calculated_min {
                                *existing = calculated_min;
                                preferred = calculated_min;
                            }
                        } else {
                            paste!(child.[<calculated_ $size>]) = Some(calculated_min);
                            preferred = calculated_min;
                        }
                    }

                    if let Some(margin) = paste!(child.[<margin_ $x>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = margin.calc(0.0, view_width, view_height);
                        paste!(child.[<calculated_margin_ $x>]) = Some(size);
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    } else if let (None, Some(size)) = (paste!(child.[<margin_ $x>]).as_ref(), paste!(child.[<calculated_margin_ $x>])) {
                        // A browser default (see `calculate_font_size`)
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }
                    if let Some(margin) = paste!(child.[<margin_ $y>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = margin.calc(0.0, view_width, view_height);
                        paste!(child.[<calculated_margin_ $y>]) = Some(size);
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    } else if let (None, Some(size)) = (paste!(child.[<margin_ $y>]).as_ref(), paste!(child.[<calculated_margin_ $y>])) {
                        // A browser default (see `calculate_font_size`)
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }
                    if let Some(padding) = paste!(child.[<padding_ $x>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = padding.calc(0.0, view_width, view_height);
                        paste!(child.[<calculated_padding_ $x>]) = Some(size);
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    } else if let (None, Some(size)) = (paste!(child.[<padding_ $x>]).as_ref(), paste!(child.[<calculated_padding_ $x>])) {
                        // A browser default (see `calculate_font_size`)
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }
                    if let Some(padding) = paste!(child.[<padding_ $y>]).as_ref().and_then(crate::Number::as_fixed) {
                        let size = padding.calc(0.0, view_width, view_height);
                        paste!(child.[<calculated_padding_ $y>]) = Some(size);
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    } else if let (None, Some(size)) = (paste!(child.[<padding_ $y>]).as_ref(), paste!(child.[<calculated_padding_ $y>])) {
                        // A browser default (see `calculate_font_size`)
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }
                    if let Some((&color, size)) = paste!(child.[<border_ $x>])
                        .as_ref()
                        .and_then(|(color, size)| size.as_fixed().map(|size| (color, size)))
                    {
                        let size = size.calc(0.0, view_width, view_height);
                        if let Some(calculated) = &mut paste!(child.[<calculated_border_ $x>]) {
                            if calculated.0 != color {
                                calculated.0 = color;
                            }
                            if !float_eq!(calculated.1, size) {
                                calculated.1 = size;
                            }
                        } else {
                            paste!(child.[<calculated_border_ $x>]) = Some((color, size));
                        }
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }
                    if let Some((&color, size)) = paste!(child.[<border_ $y>])
                        .as_ref()
                        .and_then(|(color, size)| size.as_fixed().map(|size| (color, size)))
                    {
                        let size = size.calc(0.0, view_width, view_height);
                        if let Some(calculated) = &mut paste!(child.[<calculated_border_ $y>]) {
                            if calculated.0 != color {
                                calculated.0 = color;
                            }
                            if !float_eq!(calculated.1, size) {
                                calculated.1 = size;
                            }
                        } else {
                            paste!(child.[<calculated_border_ $y>]) = Some((color, size));
                        }
                        preferred += size;
                        crate::layout::increase_opt(&mut min, size);
                    }

                    preferred += gutter;
                    if gutter > 0.0 {
                        crate::layout::increase_opt(&mut min, gutter);
                    }

                    macro_rules! handle_auto_sizing {
                        ($value:ident, $output:ident) => {{
                            match child.position.unwrap_or_default() {
                                // Clipped (`hidden`) content still sizes its
                                // box like scrollable content: only a flex
                                // item's automatic minimum ignores it.
                                Position::Static | Position::Relative | Position::Sticky => match overflow {
                                    LayoutOverflow::Auto
                                    | LayoutOverflow::Scroll
                                    | LayoutOverflow::Hidden
                                    | LayoutOverflow::Expand
                                    | LayoutOverflow::Squash => {
                                        match direction {
                                            LayoutDirection::$axis => $output += $value,
                                            LayoutDirection::$cross_axis => if $value > $output {
                                                $output = $value;
                                            },
                                        }
                                    }
                                    LayoutOverflow::Wrap { .. } => {
                                        if $value > $output {
                                            $output = $value;
                                        }
                                    }
                                },
                                Position::Absolute | Position::Fixed => {}
                            }
                        }};
                    }

                    paste!(child.[<calculated_preferred_ $size>]) = Some(preferred);
                    if let Some(size) = min {
                        paste!(child.[<calculated_child_min_ $size>]) = Some(size);
                    }

                    // A hidden child (`display: none`) is sized for when it
                    // shows, but takes no room in its parent meanwhile
                    if child.is_hidden() {
                        continue;
                    }

                    handle_auto_sizing!(preferred, preferred_size);
                    if let Some(size) = min {
                        handle_auto_sizing!(size, min_size);
                    }
                }

                // Gaps between in-flow children are part of the content size
                // along the main axis. A column that may wrap but has no
                // definite height lays out as a single column, like a flex
                // column with an indefinite height.
                let in_flow = parent.relative_positioned_elements().count();
                #[allow(clippy::cast_precision_loss)]
                let gaps = paste!(parent.[<calculated_ $cross_axis:lower _gap>]).unwrap_or_default()
                    * in_flow.saturating_sub(1) as f32;
                if direction == LayoutDirection::$axis {
                    match overflow {
                        LayoutOverflow::Auto
                        | LayoutOverflow::Scroll
                        | LayoutOverflow::Hidden
                        | LayoutOverflow::Expand
                        | LayoutOverflow::Squash => {
                            preferred_size += gaps;
                            min_size += gaps;
                        }
                        // A wrapping container's max-content size is its
                        // single-line size; its min-content size stays the
                        // largest item.
                        LayoutOverflow::Wrap { .. } => {
                            preferred_size = parent
                                .relative_positioned_elements()
                                .filter_map(|child| paste!(child.[<calculated_preferred_ $size>]))
                                .sum::<f32>()
                                + gaps;
                        }
                    }
                }

                // A wrapping column puts its columns side by side, so its
                // content width is the sum of the column widths plus the
                // column gaps between them.
                if stringify!($size) == "width" && $crate::layout::calc::column_wrap::is(parent) {
                    let widths = $crate::layout::calc::column_wrap::widths(parent, |child| child.calculated_preferred_width);
                    if widths.len() > 1 {
                        #[allow(clippy::cast_precision_loss)]
                        let gaps = parent.calculated_column_gap.unwrap_or_default() * (widths.len() - 1) as f32;
                        preferred_size = widths.iter().sum::<f32>() + gaps;
                    }
                }

                // A wrapping row stacks its lines, so its content height is
                // the sum of the line heights plus the row gaps between them.
                if stringify!($size) == "height"
                    && direction == LayoutDirection::Row
                    && matches!(parent.overflow_x, LayoutOverflow::Wrap { .. })
                {
                    let mut lines = alloc::collections::BTreeMap::<u32, f32>::new();
                    for child in parent.relative_positioned_elements() {
                        if let Some(crate::models::LayoutPosition::Wrap { row, .. }) = child.calculated_position {
                            let height = child.calculated_preferred_height.unwrap_or_default();
                            let line = lines.entry(row).or_default();
                            *line = line.max(height);
                        }
                    }
                    if !lines.is_empty() {
                        #[allow(clippy::cast_precision_loss)]
                        let gaps = parent.calculated_row_gap.unwrap_or_default() * (lines.len() - 1) as f32;
                        preferred_size = lines.values().sum::<f32>() + gaps;
                    }
                }

                paste!(parent.[<calculated_child_min_ $size>]) = Some(min_size);
                paste!(parent.[<calculated_preferred_ $size>]) = Some(preferred_size);
                if parent.element == crate::Element::Table {
                    if stringify!($size) == "width" {
                        if let Err(error) = $crate::layout::calc::table_layout::intrinsic(parent, $measurements, view_width, view_height) { $measurements.record(error); }
                    } else {
                        $crate::layout::calc::table_layout::heights(parent, view_width, view_height);
                    }
                }
            });
    }};
}

macro_rules! flex_on_axis {
    (
        $measurements:ident,
        $label:tt,
        $bfs:ident,
        $container:ident,
        $size:ident,
        $axis:ident,
        $cross_axis:ident,
        $cell:ident,
        $x:ident,
        $y:ident,
        $unit:ident
        $(,)?
    ) => {{
        use paste::paste;

        use crate::{Element, LayoutOverflow, float_eq, float_gt};

        const LABEL: &str = $label;

        log::trace!("{LABEL}:\n{}", $container);

        let root_ptr = core::ptr::from_ref::<Container>($container);
        let view_width = $container.calculated_width.expect("Missing view_width");
        let view_height = $container.calculated_height.expect("Missing view_height");
        let mut rect = crate::layout::Rect::default();

        #[allow(clippy::cognitive_complexity)]
        $bfs.traverse_with_parents_ref_mut(
            true,
            &mut rect,
            $container,
            |parent, relative_container| {
                if core::ptr::eq(core::ptr::from_ref(parent), root_ptr) {
                    relative_container.x = 0.0;
                    relative_container.y = 0.0;
                    relative_container.width = view_width;
                    relative_container.height = view_height;
                } else if parent.position == Some(Position::Relative) {
                    relative_container.x = 0.0;
                    relative_container.y = 0.0;
                    relative_container.width = view_width;
                    relative_container.height = view_height;
                    paste!(relative_container.[<$size>] = parent.[<calculated_ $size>].expect("Missing parent calculated size"));
                }
            },
            |parent, relative_container| {
                if $measurements.failed() { return; }
                if $crate::layout::calc::table_layout::structural(parent) {
                    if parent.element == crate::Element::Table && stringify!($size) == "width" {
                        if let Err(error) = $crate::layout::calc::table_layout::widths(parent, $measurements, view_width, view_height) { $measurements.record(error); }
                    }
                    return;
                }
                if stringify!($size) == "height" {
                    $crate::layout::calc::table_layout::allocate_sibling_heights(parent);
                }
                let direction = parent.direction;
                let container_size = paste!(parent.[<calculated_ $size>]).expect("Missing container size");

                if let Some(gap) = paste!(parent.[<$cross_axis:lower _gap>]).as_ref().and_then(crate::Number::as_dynamic) {
                    paste!(parent.[<calculated_ $cross_axis:lower _gap>]) =
                        Some(gap.calc(container_size, view_width, view_height));
                }

                for child in &mut parent.children {
                    log::trace!("{LABEL}: processing child\n{child}");
                    // Authored sizes are border-box sizes; see calc_size_on_axis.
                    let inset = paste!(child.[<content_inset_ $unit>]()).unwrap_or_default();
                    let has_dynamic_inset = [paste!(child.[<padding_ $x>]).as_ref(), paste!(child.[<padding_ $y>]).as_ref()]
                        .into_iter()
                        .chain([paste!(child.[<border_ $x>]).as_ref(), paste!(child.[<border_ $y>]).as_ref()].map(|border| border.map(|(_, size)| size)))
                        .flatten()
                        .any(crate::Number::is_dynamic);
                    if has_dynamic_inset {
                        // Dynamic padding is only known now, so a fixed
                        // border-box size gets its content size here.
                        if let Some(size) = child.$size.as_ref().and_then(crate::Number::as_fixed) {
                            let size = (size.calc(container_size, view_width, view_height) - inset).max(0.0);
                            paste!(child.[<calculated_ $size>]) = Some(size);
                        }
                    }
                    let calculated_size = paste!(child.[<calculated_ $size>]).as_mut().expect("Missing calculated size");
                    if let Some(min) = paste!(child.[<min_ $size>]).as_ref().and_then(crate::Number::as_dynamic) {
                        let size = (min.calc(container_size, view_width, view_height) - inset).max(0.0);
                        log::trace!("{LABEL}: calculated_min_size={size}");
                        paste!(child.[<calculated_min_ $size>]) = Some(size);
                    }
                    if let Some(max) = paste!(child.[<max_ $size>]).as_ref().and_then(crate::Number::as_dynamic) {
                        let size = (max.calc(container_size, view_width, view_height) - inset).max(0.0);
                        log::trace!("{LABEL}: calculated_max_size={size}");
                        paste!(child.[<calculated_max_ $size>]) = Some(size);

                        if size < *calculated_size {
                            *calculated_size = size;
                        }
                    }
                    if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                        if min > *calculated_size {
                            log::trace!("{LABEL}: setting size from={calculated_size} to min_size={min}");
                            *calculated_size = min;
                        }
                    }

                    if matches!(paste!(child.[<overflow_ $unit>]), LayoutOverflow::Auto | LayoutOverflow::Scroll) {
                        if let Some(min) = &mut paste!(child.[<calculated_min_ $size>]).or(paste!(child.[<calculated_child_min_ $size>])) {
                            log::trace!("{LABEL}: checking if min={min} > container_size={container_size}");
                            if *min > container_size {
                                *min = container_size;
                                paste!(child.[<calculated_ $size>]) = Some((container_size - inset).max(0.0));
                            }
                        }
                    }

                    if let Some((&color, size)) = paste!(child.[<border_ $x>])
                        .as_ref()
                        .and_then(|(color, size)| size.as_dynamic().map(|size| (color, size)))
                    {
                        let size = size.calc(0.0, view_width, view_height);
                        if let Some(calculated) = &mut paste!(child.[<calculated_border_ $x>]) {
                            if calculated.0 != color {
                                calculated.0 = color;
                            }
                            if !float_eq!(calculated.1, size) {
                                calculated.1 = size;
                            }
                        } else {
                            paste!(child.[<calculated_border_ $x>]) = Some((color, size));
                        }
                    }
                    if let Some((&color, size)) = paste!(child.[<border_ $y>])
                        .as_ref()
                        .and_then(|(color, size)| size.as_dynamic().map(|size| (color, size)))
                    {
                        let size = size.calc(0.0, view_width, view_height);
                        if let Some(calculated) = &mut paste!(child.[<calculated_border_ $y>]) {
                            if calculated.0 != color {
                                calculated.0 = color;
                            }
                            if !float_eq!(calculated.1, size) {
                                calculated.1 = size;
                            }
                        } else {
                            paste!(child.[<calculated_border_ $y>]) = Some((color, size));
                        }
                    }
                }

                if parent.relative_positioned_elements().any(|x| x.$size.as_ref().is_none_or(crate::Number::is_dynamic)) {
                    let mut remaining_container_size = container_size;

                    // Remove margins & padding from remaining_container_size
                    for child in parent.relative_positioned_elements() {
                        match direction {
                            LayoutDirection::$axis => {
                                if let Some(size) = paste!(child.[<margin_ $unit>]()) {
                                    log::trace!(
                                        "{LABEL}: removing margin size={size} from remaining_container_size={remaining_container_size} ({})",
                                        remaining_container_size - size
                                    );
                                    remaining_container_size -= size;
                                }
                                if let Some(size) = paste!(child.[<content_inset_ $unit>]()) {
                                    log::trace!(
                                        "{LABEL}: removing padding size={size} from remaining_container_size={remaining_container_size} ({})",
                                        remaining_container_size - size
                                    );
                                    remaining_container_size -= size;
                                }
                            }
                            LayoutDirection::$cross_axis => {}
                        }
                    }

                    log::trace!("{LABEL}: container_size={container_size} remaining_container_size={remaining_container_size}");
                    let full_container_size = container_size;
                    let container_size = remaining_container_size;

                    // Calculate relative positioned children dynamic sizes.
                    // Percentages resolve against the parent's content box to a
                    // border-box size; on the cross axis the child's own
                    // margins are kept inside the parent.
                    for child in parent.relative_positioned_elements_mut() {
                        if let Some(size) = child.$size.as_ref().and_then(crate::Number::as_dynamic) {
                            let basis = match direction {
                                LayoutDirection::$axis => full_container_size,
                                LayoutDirection::$cross_axis => {
                                    full_container_size
                                        - paste!(child.[<margin_ $unit>]()).unwrap_or_default()
                                }
                            };
                            log::trace!("{LABEL}: calculating dynamic size={size:?}");
                            let mut size = (size.calc(basis, view_width, view_height)
                                - paste!(child.[<content_inset_ $unit>]()).unwrap_or_default())
                            .max(0.0);
                            // As in CSS, the max then the min bound it: a
                            // `width: 100%` with a larger `min-width` is the
                            // min, not the container's width.
                            if let Some(max) = paste!(child.[<calculated_max_ $size>]) {
                                size = size.min(max);
                            }
                            if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                                size = size.max(min);
                            }
                            log::trace!("{LABEL}: calculated dynamic size={size}");
                            paste!(child.[<calculated_ $size>]) = Some(size);
                        }
                    }

                    // Fit all unsized children
                    if parent.relative_positioned_elements().any(|x| x.$size.is_none()) {
                        let mut remaining_size = container_size;
                        let mut last_cell = 0;
                        let mut max_cell_size = 0.0;

                        // Remove sized children sizes from remaining_size
                        for child in parent.relative_positioned_elements() {
                            log::trace!("{LABEL}: calculating remaining size:\n{child}");

                            match direction {
                                LayoutDirection::$axis => {
                                    if let Some(size) = paste!(child.[<calculated_ $size>]) {
                                        log::trace!(
                                            "{LABEL}: removing size={size} from remaining_size={remaining_size} ({})",
                                            remaining_size - size
                                        );
                                        remaining_size -= size;
                                    }
                                }
                                LayoutDirection::$cross_axis => {
                                    if let Some(LayoutPosition::Wrap { $cell: cell, .. }) = child.calculated_position {
                                        if cell != last_cell {
                                            moosicbox_assert::assert!(cell > last_cell);
                                            remaining_size -= max_cell_size;
                                            max_cell_size = paste!(child.[<calculated_ $size>]).unwrap_or_default();
                                        }
                                        last_cell = cell;
                                    }
                                }
                            }
                        }

                        let cell_count = last_cell + 1;
                        remaining_size -= max_cell_size;

                        if remaining_size < 0.0 {
                            remaining_size = 0.0;
                        }

                        log::trace!("{LABEL}: remaining_size={remaining_size}\n{parent}");

                        // Fit all unsized children to remaining_size
                        match direction {
                            // Main-axis flex sizing runs below for every
                            // flex container, sized children or not.
                            LayoutDirection::$axis => {}
                            LayoutDirection::$cross_axis => {
                                log::trace!("{LABEL}: size_cross_axis\n{parent}");

                                let align_items = parent.align_items;
                                // The columns of a wrapping column share its
                                // width like `align-content: normal` shares a
                                // flex container's cross space between lines.
                                let column_gap = (stringify!($size) == "width"
                                    && $crate::layout::calc::column_wrap::is(parent))
                                .then(|| parent.calculated_column_gap.unwrap_or_default());

                                // Inline-level boxes are inline in a block
                                // column; flex items stretch.
                                let block = !parent.is_flex_container();

                                // A wrapping container's lines (css-flexbox-1
                                // §9.4): each line is as tall as its tallest
                                // item, lines share whatever room the container
                                // has left (`align-content: normal`), and items
                                // stretch to their line, never below it.
                                // (Wrapping columns share width above.)
                                let mut lines: Vec<f32> = Vec::new();
                                for child in parent.relative_positioned_elements().filter(|_| stringify!($size) == "height") {
                                    let Some(LayoutPosition::Wrap { $cell: line, .. }) = child.calculated_position else {
                                        continue;
                                    };
                                    let line = line as usize;
                                    // Parents are sized before their children
                                    // here, so this is still the content size.
                                    let outer = paste!(child.[<calculated_ $size>]).unwrap_or_default()
                                        + paste!(child.[<content_inset_ $unit>]()).unwrap_or_default()
                                        + paste!(child.[<margin_ $unit>]()).unwrap_or_default();
                                    if lines.len() <= line {
                                        lines.resize(line + 1, 0.0);
                                    }
                                    lines[line] = lines[line].max(outer);
                                }
                                if !lines.is_empty() {
                                    #[allow(clippy::cast_precision_loss)]
                                    let count = lines.len() as f32;
                                    let gaps = paste!(parent.[<calculated_ $cross_axis:lower _gap>]).unwrap_or_default() * (count - 1.0);
                                    let free = container_size - gaps - lines.iter().sum::<f32>();
                                    if free > 0.0 {
                                        for line in &mut lines {
                                            *line += free / count;
                                        }
                                    }
                                }

                                for child in parent.relative_positioned_elements_mut() {
                                    if matches!(child.element, Element::Raw { .. } | Element::Text { .. })
                                        || (block && stringify!($size) == "width"
                                            && $crate::layout::calc::replaced::keeps_natural_width(child))
                                    {
                                        continue;
                                    }

                                    if let Some(LayoutPosition::Wrap { $cell: line, .. }) = child.calculated_position.filter(|_| !lines.is_empty()) {
                                        if align_items.is_none() && child.$size.is_none() {
                                            let mut size = lines[line as usize]
                                                - paste!(child.[<content_inset_ $unit>]()).unwrap_or_default()
                                                - paste!(child.[<margin_ $unit>]()).unwrap_or_default();
                                            if let Some(max) = paste!(child.[<calculated_max_ $size>]) {
                                                size = size.min(max);
                                            }
                                            if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                                                size = size.max(min);
                                            }
                                            set_float(&mut paste!(child.[<calculated_ $size>]), size.max(0.0));
                                        }
                                        continue;
                                    }

                                    // An inline-level box (an anchor, a span, a
                                    // button, a form control or an image that
                                    // isn't a flex container itself) in a block
                                    // container shrinks to fit its content
                                    // instead of filling the line, as in CSS.
                                    if block
                                        && stringify!($size) == "width"
                                        && child.$size.is_none()
                                        && $crate::layout::calc::inline_level(child)
                                    {
                                        if let Some(preferred) = paste!(child.[<calculated_preferred_ $size>]) {
                                            let outside = paste!(child.[<content_inset_ $unit>]()).unwrap_or_default()
                                                + paste!(child.[<margin_ $unit>]()).unwrap_or_default();
                                            let mut size = (preferred - outside).min(container_size - outside);
                                            if let Some(max) = paste!(child.[<calculated_max_ $size>]) {
                                                size = size.min(max);
                                            }
                                            if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                                                size = size.max(min);
                                            }
                                            set_float(&mut paste!(child.[<calculated_ $size>]), size.max(0.0));
                                            continue;
                                        }
                                    }

                                    if float_gt!(paste!(child.[<calculated_ $size>]).expect("Missing calculated_size"), container_size) {
                                        set_float(
                                            &mut paste!(child.[<calculated_ $size>]),
                                            paste!(child.[<calculated_min_ $size>]).unwrap_or(container_size)
                                        );
                                    }

                                    if align_items.is_none() {
                                        log::trace!("{LABEL}: setting size to remaining_size={remaining_size}:\n{child}");
                                        let mut remaining_container_size = remaining_size;

                                        if let Some(size) = paste!(child.[<margin_ $unit>]()) {
                                            log::trace!(
                                                "{LABEL}: removing margin size={size} from remaining_container_size={remaining_container_size} ({})",
                                                remaining_container_size - size
                                            );
                                            remaining_container_size -= size;
                                        }
                                        if let Some(size) = paste!(child.[<content_inset_ $unit>]()) {
                                            log::trace!(
                                                "{LABEL}: removing padding size={size} from remaining_container_size={remaining_container_size} ({})",
                                                remaining_container_size - size
                                            );
                                            remaining_container_size -= size;
                                        }

                                        #[allow(clippy::cast_precision_loss)]
                                        let mut new_size = if let Some(gap) = column_gap {
                                            // The item's margins and padding.
                                            let inset = remaining_size - remaining_container_size;
                                            let lines = cell_count as f32;
                                            gap.mul_add(-(lines - 1.0), container_size) / lines - inset
                                        } else {
                                            remaining_container_size / (cell_count as f32)
                                        };

                                        if let Some(max) = paste!(child.[<calculated_max_ $size>]) {
                                            if new_size > max {
                                                log::trace!("{LABEL}: setting size to calculated_max={max}");
                                                new_size = max;
                                            }
                                        }
                                        if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                                            if new_size < min {
                                                log::trace!("{LABEL}: setting size to calculated_min={min}");
                                                new_size = min;
                                            }
                                        } else if let Some(min) = paste!(child.[<calculated_child_min_ $size>]) {
                                            // The minimum includes the item's own
                                            // margins and insets; the size doesn't.
                                            let min = (min - (remaining_size - remaining_container_size)).max(0.0);
                                            // A flex line along this axis shrinks its
                                            // items to fit instead of growing past
                                            // the space it is stretched to.
                                            let shrinks_items = child.direction == LayoutDirection::$axis
                                                && child.is_flex_container()
                                                && !matches!(paste!(child.[<overflow_ $unit>]), LayoutOverflow::Wrap { .. });
                                            // A scroll container's content
                                            // scrolls instead of growing it.
                                            let scrolls = matches!(
                                                paste!(child.[<overflow_ $unit>]),
                                                LayoutOverflow::Auto | LayoutOverflow::Scroll | LayoutOverflow::Hidden
                                            );
                                            if new_size < min
                                                && !shrinks_items
                                                && !scrolls
                                                && !(child.element == crate::Element::Table && stringify!($size) == "width")
                                                && paste!(child.[<calculated_max_ $size>]).is_none_or(|x| min < x)
                                                && paste!(child.[<calculated_min_ $size>]).is_none_or(|x| min > x)
                                            {
                                                log::trace!("{LABEL}: setting size to calculated_child_min={min}");
                                                new_size = min;
                                            }
                                        }

                                        if new_size < 0.0 {
                                            log::trace!("{LABEL}: clamping size to 0.0");
                                            new_size = 0.0;
                                        }

                                        if child.$size.is_none() {
                                            paste!(child.[<calculated_ $size>]) = Some(new_size);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if direction == LayoutDirection::$axis && parent.is_flex_container() {
                    // A wrapping container moves overflowing items to the
                    // next line instead of shrinking them.
                    let wraps = matches!(paste!(parent.[<overflow_ $unit>]), LayoutOverflow::Wrap { .. });
                    let grid = matches!(paste!(parent.[<overflow_ $unit>]), LayoutOverflow::Wrap { grid: true });
                    let in_flow = parent.relative_positioned_elements().count();
                    let gap = paste!(parent.[<calculated_ $cross_axis:lower _gap>]).unwrap_or_default();
                    let cell_size = parent
                        .grid_cell_size
                        .as_ref()
                        .filter(|_| grid && stringify!($size) == "width")
                        .map(|size| size.calc(container_size, view_width, view_height));
                    let mut items = Vec::with_capacity(in_flow);
                    // Items whose content minimum is measured only if the
                    // line shrinks them.
                    let mut deferred = Vec::with_capacity(in_flow);
                    let content_minimum = |child: &Container, text: bool, extra: f32, current: f32| {
                        $crate::layout::calc::table_layout::content_minimum_width(child, $measurements, view_width, view_height)
                            .map(|content| if text {
                                content.min(current)
                            } else {
                                // Only items with a specified size are deferred.
                                (content - extra).max(0.0).min(current)
                            })
                    };
                    for child in parent.relative_positioned_elements() {
                        let extra = paste!(child.[<content_inset_ $unit>]()).unwrap_or_default()
                            + paste!(child.[<margin_ $unit>]()).unwrap_or_default();
                        let current = paste!(child.[<calculated_ $size>]).unwrap_or_default();
                        let text = matches!(child.element, Element::Raw { .. } | Element::Text { .. });
                        let factor = |n: &crate::Number| n.calc(0.0, view_width, view_height).max(0.0);
                        let (grow, shrink, base) = child.flex.as_ref().map_or(
                            // `flex: 0 1 auto`: the main size, else the content size.
                            (0.0, 1.0, current),
                            |flex| (
                                factor(&flex.grow),
                                factor(&flex.shrink),
                                // The basis is a border-box size, like `width`;
                                // `auto` is the main size, else the content size.
                                flex.basis.as_ref().map_or(current, |basis| {
                                    (basis.calc(container_size, view_width, view_height)
                                        - paste!(child.[<content_inset_ $unit>]()).unwrap_or_default())
                                    .max(0.0)
                                }),
                            ),
                        );
                        // The automatic minimum size (css-flexbox-1 §4.5): none
                        // for scroll containers, otherwise the min-content size,
                        // capped by the specified size. A text item shrinks to
                        // its longest word; the wrap pass then wraps it at the
                        // width it got. Its height comes from that wrap.
                        let specified = child.$size.is_some().then_some(current);
                        let max = paste!(child.[<calculated_max_ $size>]).unwrap_or(f32::INFINITY);
                        let scroll_container = [child.overflow_x, child.overflow_y].iter().any(|overflow| matches!(
                            overflow,
                            LayoutOverflow::Auto | LayoutOverflow::Scroll | LayoutOverflow::Hidden
                        ));
                        // The minimum of an item sized by its text or its
                        // specified width is at most that size, its base, so
                        // it changes nothing unless the line shrinks it.
                        let defer = stringify!($size) == "width"
                            && child.flex.is_none()
                            && paste!(child.[<calculated_min_ $size>]).is_none()
                            && (text || (!scroll_container && specified.is_some()))
                            && max >= current;
                        deferred.push(defer);
                        let min = if defer {
                            0.0
                        } else if let Some(min) = paste!(child.[<calculated_min_ $size>]) {
                            min
                        } else if text && stringify!($size) == "width" {
                            match content_minimum(child, true, extra, current) {
                                Ok(min) => min,
                                Err(error) => { $measurements.record(error); return; }
                            }
                        } else if text {
                            current
                        } else if scroll_container {
                            0.0
                        } else if stringify!($size) == "width" {
                            let content = match $crate::layout::calc::table_layout::content_minimum_width(child, $measurements, view_width, view_height) {
                                Ok(min) => (min - extra).max(0.0),
                                Err(error) => { $measurements.record(error); return; }
                            };
                            specified.map_or(content, |specified| specified.min(content))
                        } else {
                            // A sized box's content height is not tracked
                            // separately, so its specified height is its minimum.
                            specified.unwrap_or_else(|| {
                                (paste!(child.[<calculated_child_min_ $size>]).unwrap_or_default() - extra).max(0.0)
                            })
                        };
                        // A grid item without a width fills its column
                        // (`justify-items: normal` stretches; the HTML
                        // renderer emits `repeat(auto-fill, <cell size>)`).
                        if let Some(cell) = cell_size.filter(|_| child.$size.is_none() && !text) {
                            let size = (cell - extra).max(0.0).min(max);
                            let size = paste!(child.[<calculated_min_ $size>]).map_or(size, |min| size.max(min));
                            if let Some(defer) = deferred.last_mut() {
                                *defer = false;
                            }
                            items.push($crate::layout::calc::flex_layout::Item {
                                base: size,
                                min: size,
                                max: size,
                                grow: 0.0,
                                shrink: 0.0,
                                extra,
                                size,
                            });
                            continue;
                        }
                        items.push($crate::layout::calc::flex_layout::Item {
                            base,
                            min,
                            max,
                            grow,
                            // A grid's cells keep their size.
                            shrink: if grid { 0.0 } else { shrink },
                            extra,
                            size: current,
                        });
                    }
                    // A wrapping container resolves each of its lines on its
                    // own (css-flexbox-1 §9.7), so an item alone on a line
                    // shrinks to it, as a long title in line boxes wraps.
                    let lines = if wraps {
                        $crate::layout::calc::flex_layout::lines(&items, gap, container_size)
                    } else {
                        vec![0..items.len()]
                    };
                    for line in lines {
                        #[allow(clippy::cast_precision_loss)]
                        let available = gap.mul_add(-(line.len().saturating_sub(1) as f32), container_size);
                        if $crate::layout::calc::flex_layout::shrinks(&items[line.clone()], &deferred[line.clone()], available) {
                            for (index, child) in parent.relative_positioned_elements().enumerate() {
                                if !line.contains(&index) || !deferred[index] {
                                    continue;
                                }
                                let item = &mut items[index];
                                let text = matches!(child.element, Element::Raw { .. } | Element::Text { .. });
                                match content_minimum(child, text, item.extra, item.base) {
                                    Ok(min) => item.min = min,
                                    Err(error) => { $measurements.record(error); return; }
                                }
                            }
                        }
                        $crate::layout::calc::flex_layout::resolve(&mut items[line], available);
                    }
                    for (child, item) in parent.relative_positioned_elements_mut().zip(&items) {
                        log::trace!("{LABEL}: flex item base={} size={}", item.base, item.size);
                        set_float(&mut paste!(child.[<calculated_ $size>]), item.size);
                    }
                }

                // absolute positioned

                let crate::layout::Rect { $size: relative_size, .. } = relative_container;

                for child in parent.absolute_positioned_elements_mut() {
                    let mut remaining_container_size = *relative_size;

                    if let Some(size) = paste!(child.[<margin_ $unit>]()) {
                        log::trace!(
                            "{LABEL}: absolute removing margin size={size} from remaining_container_size={remaining_container_size} ({})",
                            remaining_container_size - size
                        );
                        remaining_container_size -= size;
                    }
                    let inset = paste!(child.[<content_inset_ $unit>]()).unwrap_or_default();

                    if let Some(size) = &child.$size {
                        log::trace!("{LABEL}: calculating absolute child size={size:?}");
                        let size = (size.calc(remaining_container_size, view_width, view_height) - inset).max(0.0);
                        log::trace!("{LABEL}: calculated absolute child size={size}");
                        paste!(child.[<calculated_ $size>]) = Some(size);
                    } else if let (Some(start), Some(end)) = (&child.$x, &child.$y) {
                        // Both insets and no size: the box spans between them
                        let start = start.calc(*relative_size, view_width, view_height);
                        let end = end.calc(*relative_size, view_width, view_height);
                        paste!(child.[<calculated_ $size>]) = Some((remaining_container_size - start - end - inset).max(0.0));
                    } else if let Some(preferred) = paste!(child.[<calculated_preferred_ $size>]) {
                        // At most one inset and no size: shrink to fit the
                        // content, as in CSS, within the room the inset leaves.
                        let offset = child
                            .$x
                            .as_ref()
                            .or(child.$y.as_ref())
                            .map_or(0.0, |inset| inset.calc(*relative_size, view_width, view_height));
                        let margin = paste!(child.[<margin_ $unit>]()).unwrap_or_default();
                        let fit = (preferred - inset - margin).min(remaining_container_size - offset - inset);
                        paste!(child.[<calculated_ $size>]) = Some(fit.max(0.0));
                    } else {
                        paste!(child.[<calculated_ $size>]) = Some((remaining_container_size - inset).max(0.0));
                    }
                }

                for child in parent.fixed_positioned_elements_mut() {
                    let mut remaining_container_size = paste!([<view_ $size>]);

                    if let Some(size) = paste!(child.[<margin_ $unit>]()) {
                        log::trace!(
                            "{LABEL}: fixed removing margin size={size} from remaining_container_size={remaining_container_size} ({})",
                            remaining_container_size - size
                        );
                        remaining_container_size -= size;
                    }
                    let inset = paste!(child.[<content_inset_ $unit>]()).unwrap_or_default();

                    if let Some(size) = &child.$size {
                        log::trace!("{LABEL}: calculating fixed child size={size:?}");
                        let size = (size.calc(remaining_container_size, view_width, view_height) - inset).max(0.0);
                        log::trace!("{LABEL}: calculated fixed child size={size}");
                        paste!(child.[<calculated_ $size>]) = Some(size);
                    } else if let (Some(start), Some(end)) = (&child.$x, &child.$y) {
                        // Both insets and no size: the box spans between them
                        let view = paste!([<view_ $size>]);
                        let start = start.calc(view, view_width, view_height);
                        let end = end.calc(view, view_width, view_height);
                        paste!(child.[<calculated_ $size>]) = Some((remaining_container_size - start - end - inset).max(0.0));
                    }
                }
            });
    }};
}

macro_rules! wrap_on_axis {
    (
        $measurements:ident,
        $label:tt,
        $axis:ident,
        $bfs:ident,
        $container:ident,
        $size:ident,
        $overflow:ident,
        $gap:ident,
        $each_child:expr
        $(,)?
    ) => {{
        use paste::paste;

        use crate::models::{LayoutDirection, LayoutOverflow, LayoutPosition};

        paste! {
            const LABEL: &str = $label;

            log::trace!("{LABEL}:\n{}", $container);

            let view_width = $container.calculated_width.expect("Missing view_width");
            let view_height = $container.calculated_height.expect("Missing view_height");

            $bfs.traverse_mut($container, |parent| {
                if $measurements.failed() { return; }
                let container_width = parent.calculated_width.expect("Missing parent calculated_width");

                for child in &mut parent.children {
                    $each_child(child, container_width, view_width, view_height);
                    if $measurements.failed() { return; }
                }

                if !matches!(parent.$overflow, LayoutOverflow::Wrap { .. }) {
                    return;
                }

                let container_size = paste!(parent.[<calculated_ $size>]).expect("Missing parent container_size");

                let direction = parent.direction;
                let mut pos = 0.0;
                let mut row = 0;
                let mut col = 0;
                let gap = paste!(parent.[<calculated_ $gap>]);

                for child in parent.relative_positioned_elements_mut() {
                    let child_size = paste!(child.[<bounding_calculated_ $size>]()).expect("Missing child calculated bounding size");

                    let mut position = LayoutPosition::Wrap { row, col };

                    if direction == LayoutDirection::$axis {
                        pos += child_size;

                        // A line always takes its first item, as the flex
                        // pass's lines do.
                        if col > 0 && crate::float_gt!(pos, container_size) {
                            log::trace!("{LABEL}: wrapping to next row");
                            pos = child_size + gap.unwrap_or_default();
                            col = 0;
                            row += 1;
                            position = LayoutPosition::Wrap { row, col };
                        } else if let Some(gap) = gap {
                            pos += gap;
                        }

                        col += 1;
                    }

                    if let LayoutPosition::Wrap { row, col } = position {
                        log::trace!("{LABEL}: positioning child ({row}, {col}) pos={pos} container_size={container_size}:\n{child}");
                    }

                    set_value(&mut child.calculated_position, position);
                }
            });
        }
    }};
}

/// # Pass 1: Widths
///
/// This pass traverses the `Container` children in reverse BFS (Breadth-First Search)
/// and calculates the widths required for each of the `Container`s.
mod pass_widths {
    use paste::paste;

    use crate::{
        BfsPaths, Container, Element, HeaderSize, Number,
        layout::{
            calc::{Calculator, CalculatorDefaults},
            font::FontMetrics,
            set_float,
        },
    };

    /// A list's indent in the browser's default stylesheet.
    const LIST_PADDING_LEFT: f32 = 40.0;

    #[cfg_attr(feature = "profiling", profiling::all_functions)]
    impl Container {
        fn calculate_font_size(
            &mut self,
            view_width: f32,
            view_height: f32,
            context: &Self,
            defaults: CalculatorDefaults,
        ) {
            if self.calculated_font_size.is_some() {
                return;
            }

            macro_rules! default_heading_prop {
                ($size:expr, $prop:ident $(,)?) => {
                    match $size {
                        HeaderSize::H1 => paste!(defaults.[<h1_ $prop>]),
                        HeaderSize::H2 => paste!(defaults.[<h2_ $prop>]),
                        HeaderSize::H3 => paste!(defaults.[<h3_ $prop>]),
                        HeaderSize::H4 => paste!(defaults.[<h4_ $prop>]),
                        HeaderSize::H5 => paste!(defaults.[<h5_ $prop>]),
                        HeaderSize::H6 => paste!(defaults.[<h6_ $prop>]),
                    }
                };
            }

            self.calculated_font_size = self.font_size.as_ref().map_or_else(
                || {
                    match self.element {
                        Element::Heading { size } if !defaults.plain_headings => {
                            Some(default_heading_prop!(size, font_size))
                        }
                        _ => {
                            context.calculated_font_size
                        }
                    }
                },
                |font_size| {
                    let calculated_font_size = font_size.calc(
                        context
                            .calculated_font_size
                            .expect("Missing calculated_font_size"),
                        view_width,
                        view_height,
                    );
                    log::trace!("calculate_font_size: setting font_size={font_size} to calculated_font_size={calculated_font_size}");

                    Some(calculated_font_size)
                },
            );

            // The browser defaults the HTML renderer keeps (it only resets
            // `body`, buttons and tables). Heading margins are em-based
            // (`h1 { margin: 0.67em 0 }`), so the configured margins scale
            // with an authored font size; lists get `margin: 1em 0` and
            // `padding-left: 40px`.
            let font_size = self.calculated_font_size.unwrap_or_default();
            let (margin_top, margin_bottom) = match self.element {
                Element::Heading { size } if !defaults.plain_headings => {
                    let default_size = default_heading_prop!(size, font_size);
                    let scale = if default_size > 0.0 && self.font_size.is_some() {
                        font_size / default_size
                    } else {
                        1.0
                    };
                    (
                        Some(default_heading_prop!(size, font_margin_top) * scale),
                        Some(default_heading_prop!(size, font_margin_bottom) * scale),
                    )
                }
                Element::UnorderedList | Element::OrderedList if !defaults.plain_lists => {
                    if self.padding_left.is_none() {
                        self.calculated_padding_left = Some(LIST_PADDING_LEFT);
                    }
                    (Some(font_size), Some(font_size))
                }
                _ => (None, None),
            };
            if self.margin_top.is_none()
                && let Some(margin) = margin_top
            {
                self.calculated_margin_top = Some(margin);
            }
            if self.margin_bottom.is_none()
                && let Some(margin) = margin_bottom
            {
                self.calculated_margin_bottom = Some(margin);
            }
        }

        fn calc_fixed_properties(&mut self, view_width: f32, view_height: f32) -> bool {
            macro_rules! update_prop {
                ($value:expr, $prop:ident, $basis:expr $(,)?) => {{
                    let value = $value;
                    let size = value.calc($basis, view_width, view_height);
                    if set_float(&mut paste!(self.[<calculated_ $prop>]), size).is_some() {
                        log::trace!("calc_fixed_properties: updated from={value} to calculated_{}={size}", stringify!($prop));
                    }
                }};
            }

            macro_rules! update_fixed_prop {
                ($prop:ident, $basis:expr $(,)?) => {
                    if let Some(value) = self.$prop.as_ref().and_then(crate::Number::as_fixed) {
                        update_prop!(value, $prop, $basis);
                    }
                };
            }

            if let Some(value) = &self.opacity {
                update_prop!(value, opacity, 1.0);
            }
            update_fixed_prop!(border_top_left_radius, 0.0);
            update_fixed_prop!(border_top_right_radius, 0.0);
            update_fixed_prop!(border_bottom_left_radius, 0.0);
            update_fixed_prop!(border_bottom_right_radius, 0.0);

            false
        }
    }

    impl<F: FontMetrics> Calculator<F> {
        /// Calculates widths for all containers in the tree.
        ///
        /// Performs font size calculation and fixed property calculation for width-related properties.
        ///
        /// # Panics
        ///
        /// * Panics with a layout diagnostic if styled text measurement fails.
        /// * Panics if required calculated dimensions are missing.
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn calc_widths(&self, bfs: &BfsPaths, container: &mut Container) {
            let measurements = crate::layout::calc::TextMeasurements::new(
                &self.font_metrics,
                container,
                self.defaults,
            )
            .unwrap_or_else(|error| panic!("{error}"));
            self.calc_widths_measured(bfs, container, &measurements);
            measurements
                .check()
                .unwrap_or_else(|error| panic!("{error}"));
        }

        pub(super) fn calc_widths_measured(
            &self,
            bfs: &BfsPaths,
            container: &mut Container,
            measurements: &crate::layout::calc::TextMeasurements<'_, F>,
        ) {
            let each_parent = |container: &mut Container,
                               view_width,
                               view_height,
                               context: &Container,
                               defaults| {
                container.calculate_font_size(view_width, view_height, context, defaults);
            };
            let each_child = |container: &mut Container,
                              view_width,
                              view_height,
                              context: &Container,
                              defaults| {
                container.calculate_font_size(view_width, view_height, context, defaults);

                container.calc_fixed_properties(view_width, view_height);
            };

            calc_size_on_axis!(
                measurements,
                "calc_widths",
                self,
                bfs,
                container,
                width,
                Row,
                Column,
                left,
                right,
                x,
                each_parent,
                each_child,
            );
        }
    }
}

mod pass_margin_and_padding {
    use paste::paste;

    use crate::{
        BfsPaths, Container,
        layout::{calc::Calculator, font::FontMetrics, set_float},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Calculates margin and padding for all containers in the tree.
        ///
        /// Processes margin and padding values based on container dimensions and view size.
        ///
        /// # Panics
        ///
        /// * If any of the required container properties are missing
        #[cfg_attr(feature = "profiling", profiling::function)]
        #[allow(clippy::too_many_lines)]
        pub fn calc_margin_and_padding(&self, bfs: &BfsPaths, container: &mut Container) {
            log::trace!("calc_margin_and_padding:\n{container}");

            let view_width = container.calculated_width.expect("Missing view_width");
            let view_height = container.calculated_height.expect("Missing view_height");

            #[allow(clippy::cognitive_complexity)]
            bfs.traverse_mut(container, |parent| {
                let container_width = parent.calculated_width.expect("Missing container_width");

                if let Some(gap) = parent
                    .column_gap
                    .as_ref()
                    .and_then(crate::Number::as_dynamic)
                {
                    parent.calculated_column_gap =
                        Some(gap.calc(container_width, view_width, view_height));
                }

                for child in &mut parent.children {
                    macro_rules! update_dynamic_prop {
                        ($prop:ident $(,)?) => {
                            if let Some(value) =
                                child.$prop.as_ref().and_then(crate::Number::as_dynamic)
                            {
                                let size = value.calc(container_width, view_width, view_height);
                                if set_float(&mut paste!(child.[<calculated_ $prop>]), size).is_some() {
                                    log::trace!("calc_margin_and_padding: updated from={value} to calculated_{}={size}", stringify!($prop));
                                }
                            }
                        };
                    }

                    update_dynamic_prop!(border_top_left_radius);
                    update_dynamic_prop!(border_top_right_radius);
                    update_dynamic_prop!(border_bottom_left_radius);
                    update_dynamic_prop!(border_bottom_right_radius);

                    update_dynamic_prop!(margin_left);
                    update_dynamic_prop!(margin_right);
                    update_dynamic_prop!(margin_top);
                    update_dynamic_prop!(margin_bottom);

                    update_dynamic_prop!(padding_left);
                    update_dynamic_prop!(padding_right);
                    update_dynamic_prop!(padding_top);
                    update_dynamic_prop!(padding_bottom);
                }
            });
        }
    }
}

mod pass_flex_width {
    use hyperchad_transformer_models::{LayoutDirection, LayoutPosition, Position};

    use crate::{
        BfsPaths, Container,
        layout::{calc::Calculator, font::FontMetrics, set_float},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Applies flexbox layout calculations for width on the horizontal axis.
        ///
        /// Distributes available width among flex children based on their flex properties.
        ///
        /// # Panics
        ///
        /// * Panics with a layout diagnostic if styled text measurement fails.
        /// * Panics if required calculated dimensions are missing.
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn flex_width(&self, bfs: &BfsPaths, container: &mut Container) {
            let measurements = crate::layout::calc::TextMeasurements::new(
                &self.font_metrics,
                container,
                self.defaults,
            )
            .unwrap_or_else(|error| panic!("{error}"));
            Self::flex_width_measured(bfs, container, &measurements);
            measurements
                .check()
                .unwrap_or_else(|error| panic!("{error}"));
        }

        pub(super) fn flex_width_measured(
            bfs: &BfsPaths,
            container: &mut Container,
            measurements: &crate::layout::calc::TextMeasurements<'_, F>,
        ) {
            flex_on_axis!(
                measurements,
                "flex_width",
                bfs,
                container,
                width,
                Row,
                Column,
                col,
                left,
                right,
                x,
            );
        }
    }
}

mod pass_wrap_horizontal {
    use crate::{
        BfsPaths, Container, Element, float_gt, float_lte,
        layout::{calc::Calculator, font::FontMetrics, set_value},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Wraps text content horizontally based on available width.
        ///
        /// Measures and adjusts text dimensions when wrapping is needed.
        ///
        /// # Panics
        ///
        /// * If any of the required container properties are missing
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn wrap_horizontal(&self, bfs: &BfsPaths, container: &mut Container) {
            let measurements = crate::layout::calc::TextMeasurements::new(
                &self.font_metrics,
                container,
                self.defaults,
            )
            .unwrap_or_else(|error| panic!("{error}"));
            Self::wrap_horizontal_measured(bfs, container, &measurements);
            measurements
                .check()
                .unwrap_or_else(|error| panic!("{error}"));
        }

        pub(super) fn wrap_horizontal_measured(
            bfs: &BfsPaths,
            container: &mut Container,
            measurements: &crate::layout::calc::TextMeasurements<'_, F>,
        ) {
            let each_child =
                |container: &mut Container, container_width, _view_width, _view_height| {
                    let (Element::Raw { value } | Element::Text { value }) = &container.element
                    else {
                        return;
                    };
                    let width = container
                        .calculated_width
                        .expect("Missing calculated_width");
                    // A flex item shrunk below its single-line width wraps at
                    // the width it got and keeps that width.
                    let shrunk = container
                        .calculated_preferred_width
                        .is_some_and(|natural| float_gt!(natural, width));
                    if !shrunk && float_lte!(width, container_width) {
                        return;
                    }
                    let wrap_width = if shrunk {
                        width.min(container_width)
                    } else {
                        container_width
                    };

                    log::trace!("wrap_horizontal: measuring text={value} wrap_width={wrap_width}");
                    let bounds = match measurements.measure(container, value, wrap_width) {
                        Ok(bounds) => bounds,
                        Err(error) => {
                            measurements.record(error);
                            return;
                        }
                    };
                    log::trace!("wrap_horizontal: measured bounds={bounds:?}");
                    let new_width = bounds.width();
                    let new_height = bounds.height();
                    log::trace!("wrap_horizontal: measured width={new_width} height={new_height}");

                    if !shrunk {
                        container.calculated_preferred_width = Some(new_width);
                        container.calculated_width = Some(new_width);
                    }
                    container.calculated_preferred_height = Some(new_height);
                    container.calculated_height = Some(new_height);
                    container.calculated_text_wrap_width = Some(wrap_width);
                };

            wrap_on_axis!(
                measurements,
                "wrap",
                Row,
                bfs,
                container,
                width,
                overflow_x,
                column_gap,
                each_child,
            );
        }
    }
}

mod pass_heights {
    use crate::{
        BfsPaths, Container, Number,
        layout::{calc::Calculator, font::FontMetrics},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Calculates heights for all containers in the tree.
        ///
        /// Performs height calculations for all containers based on their content and layout properties.
        ///
        /// # Panics
        ///
        /// * Panics with a layout diagnostic if styled text measurement fails.
        /// * Panics if required calculated dimensions are missing.
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn calc_heights(&self, bfs: &BfsPaths, container: &mut Container) {
            let measurements = crate::layout::calc::TextMeasurements::new(
                &self.font_metrics,
                container,
                self.defaults,
            )
            .unwrap_or_else(|error| panic!("{error}"));
            self.calc_heights_measured(bfs, container, &measurements);
            measurements
                .check()
                .unwrap_or_else(|error| panic!("{error}"));
        }

        pub(super) fn calc_heights_measured(
            &self,
            bfs: &BfsPaths,
            container: &mut Container,
            measurements: &crate::layout::calc::TextMeasurements<'_, F>,
        ) {
            calc_size_on_axis!(
                measurements,
                "calc_heights",
                self,
                bfs,
                container,
                height,
                Column,
                Row,
                top,
                bottom,
                y,
                (|_, _, _, _, _| {}),
                (|_, _, _, _, _| {}),
            );
        }
    }
}

mod pass_flex_height {
    use hyperchad_transformer_models::{LayoutDirection, LayoutPosition, Position};

    use crate::{
        BfsPaths, Container,
        layout::{calc::Calculator, font::FontMetrics, set_float},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Applies flexbox layout calculations for height on the vertical axis.
        ///
        /// Distributes available height among flex children based on their flex properties.
        ///
        /// # Panics
        ///
        /// * Panics with a layout diagnostic if styled text measurement fails.
        /// * Panics if required calculated dimensions are missing.
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn flex_height(&self, bfs: &BfsPaths, container: &mut Container) {
            let measurements = crate::layout::calc::TextMeasurements::new(
                &self.font_metrics,
                container,
                self.defaults,
            )
            .unwrap_or_else(|error| panic!("{error}"));
            Self::flex_height_measured(bfs, container, &measurements);
            measurements
                .check()
                .unwrap_or_else(|error| panic!("{error}"));
        }

        pub(super) fn flex_height_measured(
            bfs: &BfsPaths,
            container: &mut Container,
            measurements: &crate::layout::calc::TextMeasurements<'_, F>,
        ) {
            flex_on_axis!(
                measurements,
                "flex_height",
                bfs,
                container,
                height,
                Column,
                Row,
                row,
                top,
                bottom,
                y,
            );
        }
    }
}

mod pass_positioning {
    use bumpalo::Bump;
    use hyperchad_transformer_models::{
        AlignItems, JustifyContent, LayoutDirection, LayoutOverflow, LayoutPosition, Position,
        TextAlign,
    };

    use crate::{
        BfsPaths, Container, float_lte,
        layout::{calc::Calculator, font::FontMetrics, set_float},
    };

    impl<F: FontMetrics> Calculator<F> {
        /// Positions all elements in the container tree based on layout rules.
        ///
        /// Calculates final x and y positions for all containers considering alignment,
        /// justification, text alignment, and positioning properties.
        ///
        /// Returns `true` if any positions changed, `false` otherwise.
        ///
        /// # Panics
        ///
        /// * If any of the required container properties are missing
        #[allow(clippy::too_many_lines)]
        #[cfg_attr(feature = "profiling", profiling::function)]
        pub fn position_elements(
            &self,
            arena: &Bump,
            bfs: &BfsPaths,
            container: &mut Container,
            context: &mut Container,
        ) -> bool {
            log::trace!("position_elements:\n{container}");

            let root_ptr = core::ptr::from_ref::<Container>(container);
            let root_text_align = container.text_align;
            let view_width = container.calculated_width.expect("Missing view_width");
            let view_height = container.calculated_height.expect("Missing view_height");

            let mut changed = false;

            #[allow(clippy::cognitive_complexity)]
            bfs.traverse_with_parents_ref_mut(
                true,
                context,
                container,
                |parent, relative_container| {
                    if core::ptr::eq(core::ptr::from_ref(parent), root_ptr) {
                        relative_container.calculated_x = Some(0.0);
                        relative_container.calculated_y = Some(0.0);
                        relative_container.calculated_width = Some(view_width);
                        relative_container.calculated_height = Some(view_height);
                        relative_container.text_align = root_text_align;
                    } else if parent.position == Some(Position::Relative) {
                        relative_container.calculated_x =
                            Some(parent.calculated_x.expect("Missing calculated_x"));
                        relative_container.calculated_y =
                            Some(parent.calculated_y.expect("Missing calculated_y"));
                        relative_container.calculated_width =
                            Some(parent.calculated_width.expect("Missing calculated_width"));
                        relative_container.calculated_height =
                            Some(parent.calculated_height.expect("Missing calculated_height"));
                    }

                    if let Some(align) = parent.text_align {
                        relative_container.text_align = Some(align);
                    }
                },
                |parent, relative_container| {
                    if crate::layout::calc::table_layout::structural(parent) { return; }
                    let is_top_level = core::ptr::eq(core::ptr::from_ref(parent), root_ptr);
                    let direction = parent.direction;
                    // A button that isn't a flex container centers its
                    // content both ways (the browser's button layout).
                    let button = matches!(parent.element, crate::Element::Button { .. })
                        && crate::layout::calc::authored_block_flow(parent);
                    // A table cell that isn't a flex container centers its
                    // content, blocks or lines, vertically (the browser's
                    // `vertical-align: middle`).
                    let middle_cell = matches!(
                        parent.element,
                        crate::Element::TD { .. } | crate::Element::TH { .. }
                    ) && crate::layout::calc::authored_block_flow(parent);
                    let table_cell = middle_cell && direction == LayoutDirection::Column;
                    let justify_content = parent.justify_content.unwrap_or_else(|| {
                        if button || table_cell {
                            JustifyContent::Center
                        } else {
                            JustifyContent::default()
                        }
                    });
                    let align_items = parent.align_items.unwrap_or_else(|| {
                        if button { AlignItems::Center } else { AlignItems::default() }
                    });
                    let container_width = parent
                        .calculated_width
                        .expect("Missing parent calculated_width");
                    let container_height = parent
                        .calculated_height
                        .expect("Missing parent calculated_height");

                    if let LayoutOverflow::Wrap { grid } = parent.overflow_x {
                        let mut last_row = 0;
                        let mut col_count = 0;
                        let mut max_col_count = 0;
                        let mut row_width = 0.0;
                        let gaps = &mut bumpalo::collections::Vec::new_in(arena);
                        let mut line_widths: Vec<f32> = Vec::new();
                        let grid_cell_size = parent
                            .grid_cell_size
                            .as_ref()
                            .map(|x| x.calc(container_width, view_width, view_height));
                        let row_gap = parent.calculated_row_gap.unwrap_or_default();
                        let column_gap = parent.calculated_column_gap.unwrap_or_default();

                        #[allow(clippy::cast_precision_loss)]
                        let mut add_gap = |row_width, col_count| {
                            let mut col_count = col_count;
                            let remainder = container_width - grid_cell_size.map_or(
                                row_width,
                                |cell_size| {
                                    col_count = 1;
                                    let mut size = cell_size + column_gap;

                                    while float_lte!(size + cell_size, container_width) {
                                        col_count += 1;
                                        size += cell_size + column_gap;
                                    }

                                    column_gap.mul_add(-(col_count as f32), size)
                                }
                            );

                            let gap = match justify_content {
                                JustifyContent::Start
                                | JustifyContent::Center
                                | JustifyContent::End => column_gap,
                                JustifyContent::SpaceBetween => {
                                    remainder / ((col_count - 1) as f32)
                                }
                                // The column gaps come off the free space
                                // first; the even spacing adds to them
                                // between items (css-align-3 §8.1).
                                JustifyContent::SpaceEvenly => {
                                    (column_gap.mul_add(-((col_count.max(1) - 1) as f32), remainder)
                                        / ((col_count + 1) as f32))
                                        .max(0.0)
                                        + column_gap
                                }
                            };

                            gaps.push(gap);

                            gap
                        };

                        for child in parent.relative_positioned_elements_mut() {
                            let Some(LayoutPosition::Wrap { row, col }) = child.calculated_position
                            else {
                                continue;
                            };
                            log::trace!("position_elements: wrap calculating gaps (r{row}, c{col})");

                            if row != last_row {
                                moosicbox_assert::assert!(row > last_row);

                                let gap = add_gap(row_width, col_count);
                                #[allow(clippy::cast_precision_loss)]
                                line_widths.push(column_gap.mul_add((col_count.max(1) - 1) as f32, row_width));
                                log::trace!("position_elements: (r{row}, c{col}) gap={gap}");

                                if grid && col_count > max_col_count {
                                    max_col_count = col_count;
                                }

                                row_width = 0.0;
                                col_count = 0;
                                last_row = row;
                            }

                            // Items take their margin box on the line, as
                            // they are placed below, padding and borders
                            // included.
                            row_width += grid_cell_size.unwrap_or_else(|| {
                                child
                                    .bounding_calculated_width()
                                    .expect("Child missing calculated_width")
                            });
                            col_count += 1;
                        }

                        add_gap(row_width, col_count);
                        #[allow(clippy::cast_precision_loss)]
                        line_widths.push(column_gap.mul_add((col_count.max(1) - 1) as f32, row_width));

                        // `text-align` places each line of inline content
                        // (see `inline_formatting`) inside the container.
                        // `justify-content: center`/`end` place each line of
                        // a wrapping row the same way.
                        let line_factor = match justify_content {
                            JustifyContent::Center if !grid => Some(0.5),
                            JustifyContent::End if !grid => Some(1.0),
                            _ => relative_container
                                .text_align
                                .and_then(|text_align| match text_align {
                                    TextAlign::Start | TextAlign::Justify => None,
                                    TextAlign::Center => Some(0.5),
                                    TextAlign::End => Some(1.0),
                                })
                                .filter(|_| {
                                    !grid
                                        && justify_content == JustifyContent::Start
                                        && parent.relative_positioned_elements().all(|x| {
                                            x.is_span() || crate::layout::calc::inline_level(x)
                                        })
                                }),
                        };
                        let line_offset = |row: u32| {
                            line_factor.map_or(0.0, |factor| {
                                let width = line_widths.get(row as usize).copied().unwrap_or_default();
                                ((container_width - width) * factor).max(0.0)
                            })
                        };

                        #[allow(unused_assignments)]
                        if col_count > max_col_count {
                            max_col_count = col_count;
                        }

                        let mut gap = gaps.first().copied().unwrap_or_default();

                        let first_gap = |gap| match justify_content {
                            JustifyContent::Start
                            | JustifyContent::Center
                            | JustifyContent::End
                            | JustifyContent::SpaceBetween => 0.0,
                            JustifyContent::SpaceEvenly => gap - column_gap,
                        };

                        // Each line is as tall as its tallest item. Items
                        // align inside their line (`align-items`) in a
                        // wrapping row of inline content.
                        let mut line_heights: Vec<f32> = Vec::new();
                        let align_factor = match align_items {
                            AlignItems::Center if !grid => Some(0.5),
                            AlignItems::End if !grid => Some(1.0),
                            _ => None,
                        };
                        for child in parent.relative_positioned_elements() {
                            if let Some(LayoutPosition::Wrap { row, .. }) = child.calculated_position {
                                let row = row as usize;
                                if line_heights.len() <= row {
                                    line_heights.resize(row + 1, 0.0);
                                }
                                line_heights[row] = line_heights[row].max(child.bounding_calculated_height().unwrap_or_default());
                            }
                        }
                        // The lines of a wrapping flex container share the
                        // free height (`align-content: normal` stretches,
                        // css-flexbox-1 §9.4), as the flex pass sized them.
                        // Line boxes and a button's lines don't stretch.
                        if !parent.calculated_line_boxes && !button && !line_heights.is_empty() {
                            #[allow(clippy::cast_precision_loss)]
                            let count = line_heights.len() as f32;
                            let free = row_gap.mul_add(-(count - 1.0), container_height)
                                - line_heights.iter().sum::<f32>();
                            if free > 0.0 {
                                for line in &mut line_heights {
                                    *line += free / count;
                                }
                            }
                        }

                        let mut x = first_gap(gap) + line_offset(0);
                        // A button, and a table cell, center their lines
                        // vertically too.
                        #[allow(clippy::cast_precision_loss)]
                        let mut y = if (button || middle_cell) && !line_heights.is_empty() {
                            let lines = row_gap.mul_add(
                                (line_heights.len() - 1) as f32,
                                line_heights.iter().sum::<f32>(),
                            );
                            ((container_height - lines) / 2.0).max(0.0)
                        } else {
                            0.0
                        };

                        last_row = 0;

                        for child in parent.relative_positioned_elements_mut() {
                            let Some(LayoutPosition::Wrap { row, col }) = child.calculated_position
                            else {
                                continue;
                            };
                            log::trace!("position_elements: (r{row}, c{col}) gap={gap} row_gap={row_gap} last_row={last_row} ({x}, {y})");

                            let child_width = child.bounding_calculated_width().unwrap();
                            let child_height = child.bounding_calculated_height().unwrap();

                            if row != last_row {
                                moosicbox_assert::assert!(row > last_row);

                                if !grid {
                                    gap = gaps.get(row as usize).copied().unwrap_or_default();
                                }

                                x = first_gap(gap) + line_offset(row);
                                y += line_heights.get(last_row as usize).copied().unwrap_or_default() + row_gap;
                                last_row = row;
                                #[cfg(feature = "layout-offset")]
                                {
                                    child.calculated_offset_x = Some(x);
                                }
                            }

                            #[cfg(feature = "layout-offset")]
                            {
                                child.calculated_offset_x = Some(if col > 0 { gap } else { x });
                                child.calculated_offset_y = Some(if row > 0 { row_gap } else { 0.0 });
                            }

                            let y = align_factor.map_or(y, |factor| {
                                let line = line_heights.get(row as usize).copied().unwrap_or_default();
                                (line - child_height).max(0.0).mul_add(factor, y)
                            });
                            log::trace!(
                                "position_elements: setting wrapped position ({x}, {y}):\n{child}"
                            );
                            if set_float(&mut child.calculated_x, x).is_some() && is_top_level {
                                update_changed!(changed, "wrapped calculated_x changed to {x}");
                            }
                            if set_float(&mut child.calculated_y, y).is_some() && is_top_level {
                                update_changed!(changed, "wrapped calculated_y changed to {y}");
                            }

                            x += child_width + gap;
                        }
                    } else if direction == LayoutDirection::Column
                        && matches!(parent.overflow_y, LayoutOverflow::Wrap { .. })
                    {
                        // A wrapping column fills each column top to bottom and
                        // starts the next one, a column gap to the right, once
                        // the next child would overflow the container height.
                        // The columns are flex lines: they share the free
                        // width equally (`align-content: normal`), and items
                        // align inside their column with `align-items`.
                        let row_gap = parent.calculated_row_gap.unwrap_or_default();
                        let column_gap = parent.calculated_column_gap.unwrap_or_default();
                        let mut y = 0.0;
                        let mut column = 0_u32;
                        let mut row = 0_u32;
                        let mut first_in_column = true;

                        for child in parent.relative_positioned_elements_mut() {
                            let child_height = child.bounding_calculated_height().unwrap_or_default();

                            if !first_in_column && crate::float_gt!(y + row_gap + child_height, container_height) {
                                y = 0.0;
                                column += 1;
                                row = 0;
                                first_in_column = true;
                            }
                            if !first_in_column {
                                y += row_gap;
                            }

                            #[cfg(feature = "layout-offset")]
                            {
                                child.calculated_offset_x = Some(if first_in_column && column > 0 { column_gap } else { 0.0 });
                                child.calculated_offset_y = Some(if first_in_column { 0.0 } else { row_gap });
                            }

                            crate::layout::set_value(&mut child.calculated_position, LayoutPosition::Wrap { row, col: column });
                            log::trace!("position_elements: column-wrapped position y={y} column={column}");
                            if set_float(&mut child.calculated_y, y).is_some() && is_top_level {
                                update_changed!(changed, "column-wrapped calculated_y changed to {y}");
                            }

                            y += child_height;
                            row += 1;
                            first_in_column = false;
                        }

                        let mut widths = crate::layout::calc::column_wrap::widths(parent, Container::bounding_calculated_width);
                        #[allow(clippy::cast_precision_loss)]
                        let lines = widths.len() as f32;
                        let free = column_gap.mul_add(-(lines - 1.0).max(0.0), container_width) - widths.iter().sum::<f32>();
                        if free > 0.0 {
                            for width in &mut widths {
                                *width += free / lines;
                            }
                        }
                        let mut starts = Vec::with_capacity(widths.len());
                        let mut x = 0.0;
                        for width in &widths {
                            starts.push(x);
                            x += width + column_gap;
                        }
                        let factor = match align_items {
                            AlignItems::Start => 0.0,
                            AlignItems::Center => 0.5,
                            AlignItems::End => 1.0,
                        };
                        for child in parent.relative_positioned_elements_mut() {
                            let Some(LayoutPosition::Wrap { col, .. }) = child.calculated_position else {
                                continue;
                            };
                            let col = col as usize;
                            let child_width = child.bounding_calculated_width().unwrap_or_default();
                            let x = (widths[col] - child_width).max(0.0).mul_add(factor, starts[col]);
                            log::trace!("position_elements: column-wrapped x={x} column={col}");
                            if set_float(&mut child.calculated_x, x).is_some() && is_top_level {
                                update_changed!(changed, "column-wrapped calculated_x changed to {x}");
                            }
                        }
                    } else {
                        let mut x = 0.0;
                        let mut y = 0.0;
                        let mut col_gap = parent.calculated_column_gap.unwrap_or_default();
                        let row_gap = parent.calculated_row_gap.unwrap_or_default();
                        let axis_gap = match direction {
                            LayoutDirection::Row => col_gap,
                            LayoutDirection::Column => row_gap,
                        };

                        macro_rules! visible_elements {
                            () => {{
                                parent.relative_positioned_elements()
                            }};
                        }

                        macro_rules! visible_elements_mut {
                            () => {{
                                parent.relative_positioned_elements_mut()
                            }};
                        }

                        macro_rules! sizes_on_axis {
                            ($direction:expr) => {{
                                visible_elements!().filter_map(|x| match $direction {
                                    LayoutDirection::Row => x.bounding_calculated_width(),
                                    LayoutDirection::Column => x.bounding_calculated_height(),
                                })
                            }};
                        }

                        match justify_content {
                            JustifyContent::Start => {}
                            JustifyContent::Center => {
                                let count = visible_elements!().count();
                                let size: f32 = sizes_on_axis!(direction).sum();
                                #[allow(clippy::cast_precision_loss)]
                                let gap_offset = count.saturating_sub(1) as f32 * axis_gap;

                                match direction {
                                    LayoutDirection::Row => x += (container_width - size - gap_offset) / 2.0,
                                    LayoutDirection::Column => y += (container_height - size - gap_offset) / 2.0,
                                }
                            }
                            JustifyContent::End => {
                                let count = visible_elements!().count();
                                let size: f32 = sizes_on_axis!(direction).sum();
                                #[allow(clippy::cast_precision_loss)]
                                let gap_offset = count.saturating_sub(1) as f32 * axis_gap;

                                match direction {
                                    LayoutDirection::Row => x += container_width - size - gap_offset,
                                    LayoutDirection::Column => y += container_height - size - gap_offset,
                                }
                            }
                            JustifyContent::SpaceBetween => {
                                let count = visible_elements!().count();
                                let size: f32 = sizes_on_axis!(direction).sum();

                                // With one element (or none: every child is
                                // positioned out of the flow) there's no gap
                                #[allow(clippy::cast_precision_loss)]
                                if count > 1 {
                                    match direction {
                                        LayoutDirection::Row => {
                                            col_gap = (container_width - size) / ((count - 1) as f32);
                                        }
                                        LayoutDirection::Column => {
                                            col_gap = (container_height - size) / ((count - 1) as f32);
                                        }
                                    }
                                }
                            }
                            JustifyContent::SpaceEvenly => {
                                let count = visible_elements!().count();
                                let size: f32 = sizes_on_axis!(direction).sum();

                                #[allow(clippy::cast_precision_loss)]
                                match direction {
                                    LayoutDirection::Row => {
                                        col_gap = (container_width - size) / ((count + 1) as f32);
                                    }
                                    LayoutDirection::Column => {
                                        col_gap = (container_height - size) / ((count + 1) as f32);
                                    }
                                }

                                x += col_gap;
                            }
                        }

                        // `text-align` positions inline-level boxes (text,
                        // spans, anchors, buttons, images, inputs) inside their
                        // line box, so only an inline formatting context
                        // aligns: in a column every inline child sits on its
                        // own line while block children keep their position.
                        // A row is a flex container (`display: flex`), whose
                        // items are blockified: `text-align` only aligns the
                        // text inside each item (a paint concern), never the
                        // items. A stretched column item is as wide as its
                        // line, so aligning the item aligns its text.
                        // Justification stretches word spacing inside wrapped
                        // text, which is a paint concern, and a browser never
                        // justifies the last (or only) line, so it positions
                        // boxes like start alignment.
                        let column_text_align_factor = relative_container
                            .text_align
                            .and_then(|text_align| match text_align {
                                TextAlign::Start | TextAlign::Justify => None,
                                TextAlign::Center => Some(0.5),
                                TextAlign::End => Some(1.0),
                            })
                            .filter(|_| {
                                direction == LayoutDirection::Column && parent.align_items.is_none()
                            });

                        for (i, child) in visible_elements_mut!().enumerate()
                        {
                            let start_x = x;
                            let start_y = y;

                            match align_items {
                                AlignItems::Start => {}
                                AlignItems::Center | AlignItems::End => {
                                    let size = match direction {
                                        LayoutDirection::Row => child.bounding_calculated_height(),
                                        LayoutDirection::Column => child.bounding_calculated_width(),
                                    }.unwrap_or_default();

                                    log::trace!("position_elements: AlignItems::{align_items:?} container_width={container_width} container_height={container_height} size={size}:\n{child}");

                                    match align_items {
                                        AlignItems::Start => unreachable!(),
                                        AlignItems::Center => match direction {
                                            LayoutDirection::Row => y += (container_height - size) / 2.0,
                                            LayoutDirection::Column => x += (container_width - size) / 2.0,
                                        },
                                        AlignItems::End => match direction {
                                            LayoutDirection::Row => y += container_height - size,
                                            LayoutDirection::Column => x += container_width - size,
                                        },
                                    }
                                }
                            }

                            if let Some(factor) = column_text_align_factor.filter(|_| child.is_span()) {
                                let size = child.bounding_calculated_width().unwrap_or_default();
                                x = (container_width - size).mul_add(factor, x);
                            }

                            log::trace!("position_elements: setting position ({x}, {y}) i={i}:\n{child}");
                            if set_float(&mut child.calculated_x, x).is_some() && is_top_level {
                                update_changed!(changed, "calculated_x changed to {x}");
                            }
                            if set_float(&mut child.calculated_y, y).is_some() && is_top_level {
                                update_changed!(changed, "calculated_y changed to {y}");
                            }

                            match direction {
                                LayoutDirection::Row => {
                                    #[cfg(feature = "layout-offset")]
                                    {
                                        child.calculated_offset_x = Some(if i == 0 { start_x } else { col_gap });
                                        child.calculated_offset_y = Some(y);
                                    }
                                    x += child.bounding_calculated_width().unwrap() + col_gap;
                                    y = start_y;
                                }
                                LayoutDirection::Column => {
                                    #[cfg(feature = "layout-offset")]
                                    {
                                        child.calculated_offset_x = Some(x);
                                        child.calculated_offset_y = Some(if i == 0 { start_y } else { row_gap });
                                    }
                                    x = start_x;
                                    y += child.bounding_calculated_height().unwrap() + row_gap;
                                }
                            }
                        }
                    }

                    // absolute positioned

                    let Container {
                        calculated_width: Some(width),
                        calculated_height: Some(height),
                        ..
                    } = relative_container
                    else {
                        panic!("Missing relative_container size");
                    };
                    let width = *width;
                    let height = *height;

                    macro_rules! position_absolute {
                        ($iter:expr, $width:expr, $height:expr) => {
                            let width = $width;
                            let height = $height;
                            for child in ($iter) {
                                let mut x = 0.0;
                                let mut y = 0.0;

                                // With both insets the start one wins, as
                                // CSS resolves an over-constrained box (ltr).
                                if let Some(left) = &child.left {
                                    let left = left.calc(width, view_width, view_height);
                                    x = left;
                                } else if let Some(right) = &child.right {
                                    let right = right.calc(width, view_width, view_height);
                                    let bounding_width = child.bounding_calculated_width().unwrap();
                                    let right = width - right - bounding_width;
                                    x = right;
                                }
                                if let Some(top) = &child.top {
                                    let top = top.calc(height, view_width, view_height);
                                    y = top;
                                } else if let Some(bottom) = &child.bottom {
                                    let bottom = bottom.calc(height, view_width, view_height);
                                    let bounding_height = child.bounding_calculated_height().unwrap();
                                    let bottom = height - bottom - bounding_height;
                                    y = bottom;
                                }

                                child.calculated_x = Some(x);
                                child.calculated_y = Some(y);
                            }
                        };
                    }

                    position_absolute!(parent.absolute_positioned_elements_mut(), width, height);
                    position_absolute!(parent.fixed_positioned_elements_mut(), view_width, view_height);
                },
            );

            changed
        }
    }
}

macro_rules! axis_sum_func {
    ($prop:ident, $unit:ident, $x:ident, $y:ident $(,)?) => {
        paste! {
            impl Container {
                #[doc = concat!("Returns the sum of calculated `", stringify!($prop), "` values on the ", stringify!($unit), " axis.\n\nReturns `None` if neither value is set.")]
                #[must_use]
                pub fn [<$prop _ $unit>](&self) -> Option<f32> {
                    let mut value = if let Some(x) = self.[<calculated_ $prop _ $x>] {
                        Some(x)
                    } else {
                        None
                    };
                    if let Some(y) = self.[<calculated_ $prop _ $y>] {
                        value.replace(value.map_or(y, |x| x + y));
                    }
                    value
                }
            }
        }
    };
}

axis_sum_func!(margin, x, left, right);
axis_sum_func!(margin, y, top, bottom);
axis_sum_func!(padding, x, left, right);
axis_sum_func!(padding, y, top, bottom);

impl Container {
    /// Returns the sum of left and right border widths.
    ///
    /// Returns `None` if neither border is set.
    #[must_use]
    pub fn border_x(&self) -> Option<f32> {
        let mut borders = if let Some((_, border_left)) = self.calculated_border_left {
            Some(border_left)
        } else {
            None
        };
        if let Some((_, border_right)) = self.calculated_border_right {
            borders.replace(borders.map_or(border_right, |x| x + border_right));
        }
        borders
    }

    /// Returns the sum of top and bottom border widths.
    ///
    /// Returns `None` if neither border is set.
    #[must_use]
    pub fn border_y(&self) -> Option<f32> {
        let mut borders = if let Some((_, border_top)) = self.calculated_border_top {
            Some(border_top)
        } else {
            None
        };
        if let Some((_, border_bottom)) = self.calculated_border_bottom {
            borders.replace(borders.map_or(border_bottom, |x| x + border_bottom));
        }
        borders
    }

    /// Returns the sum of the left and right padding and border widths.
    ///
    /// Returns `None` if none of them is set.
    #[must_use]
    pub fn padding_border_x(&self) -> Option<f32> {
        match (self.padding_x(), self.border_x()) {
            (None, None) => None,
            (padding, border) => Some(padding.unwrap_or(0.0) + border.unwrap_or(0.0)),
        }
    }

    /// Returns the sum of the top and bottom padding and border widths.
    ///
    /// Returns `None` if none of them is set.
    #[must_use]
    pub fn padding_border_y(&self) -> Option<f32> {
        match (self.padding_y(), self.border_y()) {
            (None, None) => None,
            (padding, border) => Some(padding.unwrap_or(0.0) + border.unwrap_or(0.0)),
        }
    }

    /// Returns everything between the content box and the border-box edge on
    /// the horizontal axis: padding, borders and the right scrollbar gutter.
    ///
    /// Returns `None` if none of them is set.
    #[must_use]
    pub fn content_inset_x(&self) -> Option<f32> {
        match (self.padding_border_x(), self.scrollbar_right) {
            (None, None) => None,
            (inset, gutter) => Some(inset.unwrap_or(0.0) + gutter.unwrap_or(0.0)),
        }
    }

    /// Returns everything between the content box and the border-box edge on
    /// the vertical axis: padding, borders and the bottom scrollbar gutter.
    ///
    /// Returns `None` if none of them is set.
    #[must_use]
    pub fn content_inset_y(&self) -> Option<f32> {
        match (self.padding_border_y(), self.scrollbar_bottom) {
            (None, None) => None,
            (inset, gutter) => Some(inset.unwrap_or(0.0) + gutter.unwrap_or(0.0)),
        }
    }

    /// Returns the calculated border-box width: content, padding, scrollbar
    /// gutter and borders.
    ///
    /// Returns `None` if calculated width is not set.
    #[must_use]
    pub fn border_box_calculated_width(&self) -> Option<f32> {
        self.calculated_width
            .map(|width| width + self.content_inset_x().unwrap_or(0.0))
    }

    /// Returns the calculated border-box height: content, padding, scrollbar
    /// gutter and borders.
    ///
    /// Returns `None` if calculated height is not set.
    #[must_use]
    pub fn border_box_calculated_height(&self) -> Option<f32> {
        self.calculated_height
            .map(|height| height + self.content_inset_y().unwrap_or(0.0))
    }

    /// Returns the total bounding width including content, padding, scrollbar,
    /// borders, and margin.
    ///
    /// Returns `None` if calculated width is not set.
    #[must_use]
    pub fn bounding_calculated_width(&self) -> Option<f32> {
        self.border_box_calculated_width()
            .map(|width| width + self.margin_x().unwrap_or(0.0))
    }

    /// Returns the total bounding height including content, padding, scrollbar,
    /// borders, and margin.
    ///
    /// Returns `None` if calculated height is not set.
    #[must_use]
    pub fn bounding_calculated_height(&self) -> Option<f32> {
        self.border_box_calculated_height()
            .map(|height| height + self.margin_y().unwrap_or(0.0))
    }
}

#[cfg(test)]
mod test {
    use hyperchad_transformer_models::AlignItems;
    use maud::html;
    use paste::paste;
    use pretty_assertions::assert_eq;

    use crate::{
        Calculation, Container, Element, HeaderSize, Number, Position,
        layout::{
            Calc as _,
            font::{FontMetrics, FontMetricsBounds, FontMetricsRow},
        },
        models::{JustifyContent, LayoutDirection, LayoutOverflow, LayoutPosition},
    };

    use super::{Calculator, CalculatorDefaults};

    fn compare_containers(a: &Container, b: &Container) {
        assert_eq!(
            a.display_to_string(
                true,
                true,
                #[cfg(feature = "format")]
                true,
                #[cfg(feature = "syntax-highlighting")]
                false
            )
            .unwrap(),
            b.display_to_string(
                true,
                true,
                #[cfg(feature = "format")]
                true,
                #[cfg(feature = "syntax-highlighting")]
                false
            )
            .unwrap()
        );
    }

    struct DefaultFontMetrics;

    #[cfg_attr(feature = "profiling", profiling::all_functions)]
    impl FontMetrics for DefaultFontMetrics {
        fn measure_text(
            &self,
            request: &crate::layout::font::TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, crate::layout::font::TextMeasureError> {
            let text = request.text;
            let size = request.size;
            let wrap_width =
                if request.whitespace == Some(hyperchad_transformer_models::WhiteSpace::Preserve) {
                    f32::INFINITY
                } else {
                    request.wrap_width
                };
            let mut rows = vec![];
            #[allow(clippy::cast_precision_loss)]
            let mut width = text.len() as f32 * size;

            #[allow(clippy::while_float)]
            while width > wrap_width {
                rows.push(FontMetricsRow {
                    width: wrap_width,
                    height: size,
                });
                width -= wrap_width;
            }

            if width > 0.0 {
                rows.push(FontMetricsRow {
                    width,
                    height: size,
                });
            }

            Ok(FontMetricsBounds { rows })
        }
    }

    #[allow(clippy::derivable_impls)]
    impl Default for CalculatorDefaults {
        fn default() -> Self {
            Self {
                font_size: Default::default(),
                font_margin_top: Default::default(),
                font_margin_bottom: Default::default(),
                h1_font_size: Default::default(),
                h1_font_margin_top: Default::default(),
                h1_font_margin_bottom: Default::default(),
                h2_font_size: Default::default(),
                h2_font_margin_top: Default::default(),
                h2_font_margin_bottom: Default::default(),
                h3_font_size: Default::default(),
                h3_font_margin_top: Default::default(),
                h3_font_margin_bottom: Default::default(),
                h4_font_size: Default::default(),
                h4_font_margin_top: Default::default(),
                h4_font_margin_bottom: Default::default(),
                h5_font_size: Default::default(),
                h5_font_margin_top: Default::default(),
                h5_font_margin_bottom: Default::default(),
                h6_font_size: Default::default(),
                h6_font_margin_top: Default::default(),
                h6_font_margin_bottom: Default::default(),
                plain_headings: false,
                plain_lists: false,
            }
        }
    }

    // Independent of the global default, which another test mutates.
    const SCROLLBAR_SIZE: f32 = 16.0;

    static CALCULATOR: Calculator<DefaultFontMetrics> = Calculator::new(
        DefaultFontMetrics,
        CalculatorDefaults {
            font_size: 14.0,
            font_margin_top: 0.0,
            font_margin_bottom: 0.0,
            h1_font_size: 32.0,
            h1_font_margin_top: 0.0,
            h1_font_margin_bottom: 0.0,
            h2_font_size: 24.0,
            h2_font_margin_top: 0.0,
            h2_font_margin_bottom: 0.0,
            h3_font_size: 18.72,
            h3_font_margin_top: 0.0,
            h3_font_margin_bottom: 0.0,
            h4_font_size: 16.0,
            h4_font_margin_top: 0.0,
            h4_font_margin_bottom: 0.0,
            h5_font_size: 13.28,
            h5_font_margin_top: 0.0,
            h5_font_margin_bottom: 0.0,
            h6_font_size: 10.72,
            h6_font_margin_top: 0.0,
            h6_font_margin_bottom: 0.0,
            plain_headings: false,
            plain_lists: false,
        },
    )
    .with_scrollbar_size(SCROLLBAR_SIZE);

    mod scrollbar {
        use super::*;

        #[test_log::test]
        fn calc_calculates_resized_wrapped_content_with_scrollbar_and_padding_correctly() {
            let mut container: Container = html! {
                div sx-width="100%" sx-height="100%" sx-position="relative" {
                    section sx-dir="row" sx-height=("calc(100% - 140px)") {
                        aside sx-width="calc(max(240, min(280, 15%)))" {}
                        // Without `flex: 1`, main would be sized from its single-line
                        // max-content width and shrink the aside with it.
                        main sx-overflow-y="auto" sx-flex=(1) {
                            div
                                sx-dir="row"
                                sx-overflow-x="wrap"
                                sx-justify-content="space-evenly"
                                sx-gap=(15)
                                sx-padding-left=(30)
                                sx-padding-right=(30)
                                sx-padding-top=(15)
                                sx-padding-bottom=(15)
                            {
                                @for _ in 0..19 {
                                    div sx-width=(200) sx-height=(200 + 30) {}
                                }
                            }
                        }
                    }
                    div
                        sx-width="calc(min(500, 30%))"
                        sx-height="calc(100% - 200)"
                        sx-padding=(20)
                        sx-position="absolute"
                        sx-bottom=(170)
                        sx-right=(0)
                    {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1600.0);
            container.calculated_height = Some(1000.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            let container = container.children[0].children[0].children[1].children[0].clone();

            compare_containers(
                &container.clone(),
                &Container {
                    calculated_width: Some(1360.0 - 30.0 - 30.0 - SCROLLBAR_SIZE),
                    // Four lines of 230 with three 15px row gaps between them.
                    calculated_height: Some(4.0f32.mul_add(230.0, 3.0 * 15.0)),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_padding_left: Some(30.0),
                    calculated_padding_right: Some(30.0),
                    calculated_padding_top: Some(15.0),
                    calculated_padding_bottom: Some(15.0),
                    ..container
                },
            );
        }

        fn scrolled(overflow_y: LayoutOverflow, child_height: i64, size: f32) -> Container {
            let mut container = Container {
                children: vec![Container {
                    width: Some(Number::Integer(200)),
                    height: Some(Number::Integer(100)),
                    padding_left: Some(Number::Integer(10)),
                    overflow_y,
                    children: vec![Container {
                        height: Some(Number::Integer(child_height)),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                calculated_width: Some(400.0),
                calculated_height: Some(400.0),
                ..Default::default()
            };
            Calculator::new(DefaultFontMetrics, CALCULATOR.defaults)
                .with_scrollbar_size(size)
                .calc(&mut container);
            container.children.remove(0)
        }

        #[test_log::test]
        fn overflow_scroll_always_reserves_a_gutter_inside_the_border_box() {
            let scroller = scrolled(LayoutOverflow::Scroll, 10, 12.0);
            pretty_assertions::assert_eq!(scroller.scrollbar_right, Some(12.0));
            pretty_assertions::assert_eq!(scroller.calculated_width, Some(178.0));
            pretty_assertions::assert_eq!(scroller.border_box_calculated_width(), Some(200.0));
            pretty_assertions::assert_eq!(scroller.children[0].calculated_width, Some(178.0));
        }

        #[test_log::test]
        fn overflow_auto_reserves_a_gutter_only_when_content_overflows() {
            let fits = scrolled(LayoutOverflow::Auto, 100, 12.0);
            pretty_assertions::assert_eq!(fits.scrollbar_right, None);
            pretty_assertions::assert_eq!(fits.calculated_width, Some(190.0));

            let overflows = scrolled(LayoutOverflow::Auto, 101, 12.0);
            pretty_assertions::assert_eq!(overflows.scrollbar_right, Some(12.0));
            pretty_assertions::assert_eq!(overflows.calculated_width, Some(178.0));
            pretty_assertions::assert_eq!(overflows.children[0].calculated_width, Some(178.0));
        }

        #[test_log::test]
        fn zero_width_scrollbars_take_no_layout_space() {
            let scroller = scrolled(LayoutOverflow::Scroll, 500, 0.0);
            pretty_assertions::assert_eq!(scroller.calculated_width, Some(190.0));
        }

        #[test_log::test]
        fn recalculating_a_reseeded_root_with_a_gutter_is_stable() {
            let mut container = Container {
                children: vec![Container {
                    height: Some(Number::Integer(500)),
                    ..Default::default()
                }],
                overflow_y: LayoutOverflow::Auto,
                ..Default::default()
            };
            for _ in 0..2 {
                container.calculated_width = Some(100.0);
                container.calculated_height = Some(50.0);
                CALCULATOR.calc(&mut container);
                pretty_assertions::assert_eq!(container.scrollbar_right, Some(SCROLLBAR_SIZE));
                pretty_assertions::assert_eq!(
                    container.calculated_width,
                    Some(100.0 - SCROLLBAR_SIZE)
                );
            }
        }

        #[test_log::test]
        fn calc_auto_y_wraps_nested_elements_properly_by_taking_into_account_scrollbar_size() {
            let mut container = Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            width: Some(Number::Integer(25)),
                            height: Some(Number::Integer(40)),
                            ..Default::default()
                        },
                        Container {
                            width: Some(Number::Integer(25)),
                            height: Some(Number::Integer(40)),
                            ..Default::default()
                        },
                        Container {
                            width: Some(Number::Integer(25)),
                            height: Some(Number::Integer(40)),
                            ..Default::default()
                        },
                        Container {
                            width: Some(Number::Integer(25)),
                            height: Some(Number::Integer(40)),
                            ..Default::default()
                        },
                        Container {
                            width: Some(Number::Integer(25)),
                            height: Some(Number::Integer(40)),
                            ..Default::default()
                        },
                    ],
                    calculated_width: Some(75.0),
                    calculated_height: Some(40.0),
                    direction: LayoutDirection::Row,
                    overflow_x: LayoutOverflow::Wrap { grid: true },
                    overflow_y: LayoutOverflow::Expand,
                    ..Default::default()
                }],

                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                overflow_y: LayoutOverflow::Auto,
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                                calculated_width: Some(25.0),
                                calculated_height: Some(40.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                                calculated_width: Some(25.0),
                                calculated_height: Some(40.0),
                                calculated_x: Some(25.0),
                                calculated_y: Some(0.0),
                                ..container.children[0].children[1].clone()
                            },
                            Container {
                                calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                                calculated_width: Some(25.0),
                                calculated_height: Some(40.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(40.0),
                                ..container.children[0].children[2].clone()
                            },
                            Container {
                                calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                                calculated_width: Some(25.0),
                                calculated_height: Some(40.0),
                                calculated_x: Some(25.0),
                                calculated_y: Some(40.0),
                                ..container.children[0].children[3].clone()
                            },
                            Container {
                                calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                                calculated_width: Some(25.0),
                                calculated_height: Some(40.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(80.0),
                                ..container.children[0].children[4].clone()
                            },
                        ],
                        ..container.children[0].clone()
                    }],

                    calculated_width: Some(75.0 - SCROLLBAR_SIZE),
                    calculated_height: Some(40.0),
                    ..container
                },
            );
        }
    }

    #[test_log::test]
    fn text_wrap_metadata_tracks_committed_constraint_and_resets() {
        let mut root: Container = html! { div { "aa aa aa" } }
            .into_string()
            .try_into()
            .unwrap();
        root.calculated_width = Some(200.0);
        root.calculated_height = Some(100.0);
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        pretty_assertions::assert_eq!(
            root.children[0].children[0].calculated_text_wrap_width,
            Some(f32::INFINITY)
        );
        root.calculated_width = Some(56.0);
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        pretty_assertions::assert_eq!(
            root.children[0].children[0].calculated_text_wrap_width,
            Some(56.0)
        );
        root.calculated_width = Some(200.0);
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        pretty_assertions::assert_eq!(
            root.children[0].children[0].calculated_text_wrap_width,
            Some(f32::INFINITY)
        );
        super::reset_text_wrap_metadata(&mut root);
        pretty_assertions::assert_eq!(
            root.children[0].children[0].calculated_text_wrap_width,
            None
        );
    }

    fn control_fixture() -> Container {
        Container {
            children: vec![Container {
                children: vec![Container {
                    element: Element::Input {
                        input: crate::Input::Text {
                            value: None,
                            placeholder: None,
                        },
                        name: Some("name".into()),
                        autofocus: None,
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            ..Default::default()
        }
    }

    #[test_log::test]
    fn empty_control_intrinsics_fit_narrow_parent_and_recalculate() {
        let mut root = control_fixture();
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        let input = &root.children[0].children[0];
        // One row plus the browser's default text-field padding and border
        pretty_assertions::assert_eq!(input.calculated_height, Some(14.0 + 2.0 + 4.0));
        assert!(
            input
                .calculated_width
                .is_some_and(|width| width > 0.0 && width <= 100.0)
        );
        let before = super::table_layout::geometry(&root);
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        pretty_assertions::assert_eq!(before, super::table_layout::geometry(&root));
        root.calculated_width = Some(50.0);
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        assert!(
            root.children[0].children[0]
                .calculated_width
                .is_some_and(|width| width > 0.0 && width <= 50.0)
        );
    }

    #[test_log::test]
    fn dropdown_fits_its_widest_option_and_arrow_in_one_line() {
        let option = |label: &str| Container {
            element: Element::Option {
                value: None,
                disabled: None,
            },
            // Where the options open in a popup, the page doesn't lay them out.
            hidden: Some(true),
            children: vec![Container {
                element: Element::Text {
                    value: label.into(),
                },
                ..Default::default()
            }],
            ..Default::default()
        };
        let dropdown = |labels: &[&str], multiple| {
            let mut root = control_fixture();
            root.calculated_width = Some(400.0);
            root.children[0].children[0] = Container {
                element: Element::Select {
                    name: Some("choice".into()),
                    selected: None,
                    multiple,
                    disabled: None,
                    autofocus: None,
                },
                children: labels.iter().map(|label| option(label)).collect(),
                ..Default::default()
            };
            crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
            let select = &root.children[0].children[0];
            (select.calculated_width, select.calculated_height)
        };
        let (short, height) = dropdown(&["a"], None);
        let (long, _) = dropdown(&["a", "a longer option"], None);
        // One line in a text field's chrome, as wide as the widest option
        // plus the chrome and the arrow.
        pretty_assertions::assert_eq!(height, Some(14.0 + 2.0 + 4.0));
        assert!(short.is_some_and(|short| short > 4.0 + 4.0 + 16.0) && long > short);
        // A list box keeps laying out its options.
        assert_ne!(dropdown(&["a"], Some(true)), (short, height));
    }

    #[test_log::test]
    fn control_intrinsics_preserve_explicit_zero_percent_and_padding() {
        let mut root = control_fixture();
        let input = &mut root.children[0].children[0];
        input.width = Some(Number::Integer(0));
        input.height = Some(Number::Integer(0));
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        pretty_assertions::assert_eq!(root.children[0].children[0].calculated_width, Some(0.0));
        pretty_assertions::assert_eq!(root.children[0].children[0].calculated_height, Some(0.0));
        let input = &mut root.children[0].children[0];
        input.width = Some(Number::IntegerPercent(50));
        input.height = None;
        input.padding_left = Some(Number::Integer(2));
        input.padding_right = Some(Number::Integer(2));
        crate::layout::Calc::try_calc(&CALCULATOR, &mut root).unwrap();
        assert!(
            root.children[0].children[0]
                .calculated_width
                .is_some_and(|width| width > 0.0 && width <= 50.0)
        );
        pretty_assertions::assert_eq!(root.children[0].children[0].calculated_height, Some(14.0));
    }

    struct RejectControlMetrics;
    impl FontMetrics for RejectControlMetrics {
        fn measure_text(
            &self,
            _: &crate::layout::font::TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, crate::layout::font::TextMeasureError> {
            Err(crate::layout::font::TextMeasureError::Backend {
                message: "control metrics failed".into(),
            })
        }
    }

    #[test_log::test]
    fn control_intrinsic_metrics_failure_keeps_structural_path() {
        let mut root = control_fixture();
        let calculator = Calculator::new(RejectControlMetrics, CALCULATOR.defaults);
        let error = crate::layout::Calc::try_calc(&calculator, &mut root).unwrap_err();
        pretty_assertions::assert_eq!(error.path, vec![0, 0]);
        assert!(matches!(
            error.kind,
            crate::layout::LayoutErrorKind::TextMeasurement(_)
        ));
    }

    struct RejectStyle;
    impl FontMetrics for RejectStyle {
        fn measure_text(
            &self,
            request: &crate::layout::font::TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, crate::layout::font::TextMeasureError> {
            use crate::layout::font::{TextFontFamily, TextFontWeight, TextMeasureError};
            assert!(
                matches!(request.family, TextFontFamily::Authored(names) if names == ["Explicit"])
            );
            assert!(matches!(request.weight, TextFontWeight::Absolute(700)));
            Err(TextMeasureError::UnsupportedStyle {
                message: "test authored style rejected".into(),
            })
        }
    }

    #[test_log::test]
    fn styled_measurement_inherits_explicit_provenance_and_reports_path() {
        let mut root = Container {
            font_family: Some(vec!["Explicit".into()]),
            font_weight: Some(hyperchad_transformer_models::FontWeight::Bold),
            children: vec![Container {
                children: vec![Container {
                    element: Element::Raw {
                        value: "text".into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(100.0),
            ..Default::default()
        };
        let calculator = Calculator::new(RejectStyle, CALCULATOR.defaults);
        let error = crate::layout::Calc::try_calc(&calculator, &mut root).unwrap_err();
        pretty_assertions::assert_eq!(error.path, vec![0, 0]);
        assert!(matches!(
            error.kind,
            crate::layout::LayoutErrorKind::TextMeasurement(
                crate::layout::font::TextMeasureError::UnsupportedStyle { .. }
            )
        ));
    }

    struct RejectWord;
    impl FontMetrics for RejectWord {
        fn measure_text(
            &self,
            request: &crate::layout::font::TextMeasureRequest<'_>,
        ) -> Result<FontMetricsBounds, crate::layout::font::TextMeasureError> {
            use crate::layout::font::TextMeasureError;
            if request.text == "two" {
                return Err(TextMeasureError::Backend {
                    message: "minimum measurement failed".into(),
                });
            }
            DefaultFontMetrics.measure_text(request)
        }
    }

    #[test_log::test]
    fn table_minimum_measurement_error_is_not_replaced_with_zero() {
        let mut root: Container = html! { table { tr { td { "one two" } } } }
            .into_string()
            .try_into()
            .unwrap();
        root.calculated_width = Some(100.0);
        root.calculated_height = Some(100.0);
        let calculator = Calculator::new(RejectWord, CALCULATOR.defaults);
        let error = crate::layout::Calc::try_calc(&calculator, &mut root).unwrap_err();
        pretty_assertions::assert_eq!(error.path, vec![0, 0, 0, 0]);
        assert!(matches!(
            error.kind,
            crate::layout::LayoutErrorKind::TextMeasurement(_)
        ));
    }

    mod table {
        use super::*;
        use crate::layout::Calc;

        fn fixture(markup: String, width: f32) -> Container {
            let mut root: Container = markup.try_into().unwrap();
            root.calculated_width = Some(width);
            root.calculated_height = Some(300.0);
            root
        }

        #[test_log::test]
        fn constrained_track_deficit_and_surplus_are_deterministic() {
            let mut tracks = vec![40.0, 30.0];
            crate::layout::calc::table_layout::distribute(&mut tracks, &[20.0, 10.0], 100.0);
            pretty_assertions::assert_eq!(tracks, vec![55.0, 45.0]);
            crate::layout::calc::table_layout::distribute(&mut tracks, &[40.0, 10.0], 55.0);
            pretty_assertions::assert_eq!(tracks, vec![40.0, 15.0]);
            crate::layout::calc::table_layout::distribute(&mut tracks, &[40.0, 10.0], 20.0);
            pretty_assertions::assert_eq!(tracks, vec![40.0, 10.0]);
        }

        #[test_log::test]
        fn cells_center_their_content_vertically_like_the_browser() {
            let mut root = fixture(
                html! { table {
                    tbody {
                        tr {
                            td sx-min-height=(50) { div sx-height=(10) {} }
                            td sx-min-height=(50) sx-justify-content="start" { div sx-height=(10) {} }
                        }
                    }
                } }
                .into_string(),
                100.0,
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            let row = &root.children[0].children[0].children[0];
            pretty_assertions::assert_eq!(row.children[0].calculated_height, Some(50.0));
            pretty_assertions::assert_eq!(
                row.children[0].children[0].calculated_y,
                Some(20.0),
                "centered in its row"
            );
            pretty_assertions::assert_eq!(
                row.children[1].children[0].calculated_y,
                Some(0.0),
                "an authored justify-content wins"
            );
        }

        #[test_log::test]
        fn cells_center_their_lines_of_inline_content_too() {
            let mut root = fixture(
                html! { table {
                    tbody {
                        tr {
                            td sx-min-height=(50) {
                                span sx-height=(10) sx-width=(10) {}
                                span sx-height=(10) sx-width=(10) {}
                            }
                        }
                    }
                } }
                .into_string(),
                100.0,
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            let cell = &root.children[0].children[0].children[0].children[0];
            pretty_assertions::assert_eq!(cell.calculated_line_boxes, true);
            pretty_assertions::assert_eq!(cell.children[0].calculated_y, Some(20.0));
            pretty_assertions::assert_eq!(cell.children[1].calculated_y, Some(20.0));
            pretty_assertions::assert_eq!(cell.children[1].calculated_x, Some(10.0));
        }

        #[test_log::test]
        fn row_spans_reserve_slots_and_measure_combined_height() {
            let mut root = fixture(
                html! { table {
                    tbody {
                        tr { td sx-height=(40) {} td sx-height=(10) {} }
                        tr { td sx-height=(10) {} }
                    }
                } }
                .into_string(),
                100.0,
            );
            root.children[0].children[0].children[0].children[0].element = Element::TD {
                rows: Some(Number::Integer(2)),
                columns: None,
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            let body = &root.children[0].children[0];
            pretty_assertions::assert_eq!(
                body.children[0].children[0].calculated_height,
                Some(40.0)
            );
            pretty_assertions::assert_eq!(body.children[1].children[0].calculated_x, Some(50.0));
            pretty_assertions::assert_eq!(body.children[1].calculated_y, Some(20.0));
            pretty_assertions::assert_eq!(body.calculated_height, Some(40.0));
        }

        #[test_log::test]
        fn row_span_is_clamped_to_its_body() {
            let mut root = fixture(
                html! { table {
                    tbody { tr { td {} } }
                    tbody { tr { td {} } }
                } }
                .into_string(),
                100.0,
            );
            root.children[0].children[0].children[0].children[0].element = Element::TD {
                rows: Some(Number::Integer(2)),
                columns: None,
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            let table = &root.children[0];
            pretty_assertions::assert_eq!(table.children[0].calculated_height, Some(0.0));
            pretty_assertions::assert_eq!(table.children[1].calculated_y, Some(0.0));
            pretty_assertions::assert_eq!(
                table.children[1].children[0].children[0].calculated_x,
                Some(0.0)
            );
        }

        #[test_log::test]
        fn repeated_empty_table_calculation_is_stable() {
            let mut root = fixture(html! { table {} }.into_string(), 100.0);
            CALCULATOR.try_calc(&mut root).unwrap();
            let before = crate::layout::calc::table_layout::geometry(&root);
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(
                before,
                crate::layout::calc::table_layout::geometry(&root)
            );
            pretty_assertions::assert_eq!(root.children[0].calculated_height, Some(0.0));
        }

        #[test_log::test]
        fn hidden_rows_do_not_advance_table_sections() {
            let mut root = fixture(
                html! { table {
                    tbody { tr { td { "a" } } tr { td sx-height=(100) {} } }
                    tbody { tr { td { "c" } } }
                } }
                .into_string(),
                100.0,
            );
            root.children[0].children[0].children[1].hidden = Some(true);
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[0].children[1].calculated_y, Some(14.0));
            pretty_assertions::assert_eq!(root.children[0].calculated_height, Some(28.0));
        }

        #[test_log::test]
        fn nested_table_measurement_propagates_to_following_sibling() {
            let mut root = fixture(
                html! {
                    table { tr { td { table { tr { td sx-height=(30) {} } } } } }
                    div sx-height=(10) {}
                }
                .into_string(),
                100.0,
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[1].calculated_y, Some(30.0));
            pretty_assertions::assert_eq!(
                root.children[0].children[0].children[0].calculated_height,
                Some(30.0)
            );
        }

        struct Legacy;
        impl Calc for Legacy {
            fn calc(&self, _: &mut Container) -> bool {
                panic!("unchecked entry must not run")
            }
        }

        #[test_log::test]
        fn checked_legacy_implementation_is_explicitly_unsupported() {
            let error = Legacy.try_calc(&mut Container::default()).unwrap_err();
            pretty_assertions::assert_eq!(
                error.kind,
                crate::layout::LayoutErrorKind::CheckedLayoutUnsupported
            );
        }

        #[test_log::test]
        fn invalid_spans_degrade_to_a_single_track() {
            for value in [
                Number::Integer(0),
                Number::Integer(-1),
                Number::Real(1.5),
                Number::Real(f32::NAN),
                Number::Real(f32::INFINITY),
                Number::IntegerPercent(2),
            ] {
                let mut root = fixture(html! { table { tr { td {} } } }.into_string(), 100.0);
                root.children[0].children[0].children[0].element = Element::TD {
                    rows: None,
                    columns: Some(value),
                };
                CALCULATOR.try_calc(&mut root).unwrap();
                let cell = &root.children[0].children[0].children[0];
                pretty_assertions::assert_eq!(cell.calculated_width, Some(100.0));
                pretty_assertions::assert_eq!(cell.calculated_x, Some(0.0));
            }
        }

        #[test_log::test]
        #[should_panic(expected = "TableBudgetExceeded")]
        fn legacy_calc_panics_with_checked_diagnostic() {
            let mut root = fixture(html! { table { tr { td {} } } }.into_string(), 100.0);
            root.children[0].children[0].children[0].element = Element::TD {
                rows: Some(Number::Integer(1025)),
                columns: None,
            };
            CALCULATOR.calc(&mut root);
        }

        #[test_log::test]
        fn misplaced_table_children_are_laid_out_as_anonymous_cells() {
            let mut root = fixture(
                html! { div { table {
                    tr { td { "a" } td { "b" } }
                    tr { td sx-height=(20) {} }
                    tbody { tr { td { "c" } } }
                } } }
                .into_string(),
                100.0,
            );
            let table = &mut root.children[0].children[0];
            // A non-cell inside a row, and a non-row inside the table.
            table.children[0].children[1].element = Element::Div;
            table.children[1] = Container {
                element: Element::Div,
                height: Some(Number::Integer(20)),
                ..Default::default()
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            let table = &root.children[0].children[0];
            let stray_cell = &table.children[0].children[1];
            pretty_assertions::assert_eq!(stray_cell.calculated_x, Some(50.0));
            pretty_assertions::assert_eq!(stray_cell.calculated_y, Some(0.0));
            pretty_assertions::assert_eq!(stray_cell.calculated_width, Some(50.0));
            pretty_assertions::assert_eq!(stray_cell.calculated_height, Some(14.0));
            let stray_row = &table.children[1];
            pretty_assertions::assert_eq!(stray_row.calculated_x, Some(0.0));
            pretty_assertions::assert_eq!(stray_row.calculated_y, Some(14.0));
            pretty_assertions::assert_eq!(stray_row.calculated_width, Some(50.0));
            pretty_assertions::assert_eq!(stray_row.calculated_height, Some(20.0));
            pretty_assertions::assert_eq!(table.children[2].calculated_y, Some(34.0));
            pretty_assertions::assert_eq!(table.calculated_height, Some(48.0));
        }

        #[test_log::test]
        fn hidden_misplaced_table_children_take_no_space() {
            let mut root = fixture(
                html! { table { tr { td { "a" } } tr { td { "b" } } } }.into_string(),
                100.0,
            );
            root.children[0].children[0] = Container {
                element: Element::Div,
                hidden: Some(true),
                height: Some(Number::Integer(20)),
                ..Default::default()
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[0].children[1].calculated_y, Some(0.0));
        }

        #[test_log::test]
        fn checked_span_budget_is_bounded() {
            let mut root = fixture(html! { table { tr { td {} } } }.into_string(), 100.0);
            root.children[0].children[0].children[0].element = Element::TD {
                rows: None,
                columns: Some(Number::Integer(1025)),
            };
            pretty_assertions::assert_eq!(
                CALCULATOR.try_calc(&mut root).unwrap_err().kind,
                crate::layout::LayoutErrorKind::TableBudgetExceeded
            );
        }

        #[test_log::test]
        fn multiple_bodies_and_direct_rows_survive_both_iterators() {
            let mut root = fixture(
                html! { table {
                    tbody { tr { td { "a" } } }
                    tr { td { "b" } }
                    tbody { tr { td { "c" } } }
                } }
                .into_string(),
                100.0,
            );
            let table = &mut root.children[0];
            pretty_assertions::assert_eq!(table.table_iter().rows.count(), 3);
            let mut observed = 0;
            for row in table
                .table_iter_mut_with_observer(Some(|_: &mut Container| observed += 1))
                .rows
            {
                for cell in row {
                    cell.calculated_width = Some(17.0);
                }
            }
            pretty_assertions::assert_eq!(observed, 3);
            assert!(
                table
                    .table_iter()
                    .rows
                    .flatten()
                    .all(|cell| cell.calculated_width == Some(17.0))
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            let table = &root.children[0];
            pretty_assertions::assert_eq!(table.table_iter().rows.count(), 3);
            pretty_assertions::assert_eq!(table.children[2].calculated_y, Some(28.0));
        }

        #[test_log::test]
        fn empty_padded_cell_has_zero_content_height() {
            let mut root = fixture(
                html! { table { thead { tr { th sx-padding-x=(10) sx-padding-y=(15) {} } } } }
                    .into_string(),
                100.0,
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            let cell = &root.children[0].children[0].children[0].children[0];
            pretty_assertions::assert_eq!(cell.calculated_width, Some(80.0));
            pretty_assertions::assert_eq!(cell.calculated_height, Some(0.0));
            pretty_assertions::assert_eq!(cell.bounding_calculated_height(), Some(30.0));
        }

        #[test_log::test]
        fn spans_share_tracks_and_duplicate_ids_are_not_identity() {
            let mut root = fixture(
                html! { table {
                    tr { td { "a" } td { "b" } }
                    tr { td { "c" } }
                } }
                .into_string(),
                100.0,
            );
            root.children[0].children[1].children[0].element = Element::TD {
                rows: None,
                columns: Some(Number::Real(2.0)),
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            let table = &root.children[0];
            pretty_assertions::assert_eq!(
                table.children[0].children[0].calculated_width,
                Some(50.0)
            );
            pretty_assertions::assert_eq!(table.children[0].children[1].calculated_x, Some(50.0));
            pretty_assertions::assert_eq!(
                table.children[1].children[0].calculated_width,
                Some(100.0)
            );
            pretty_assertions::assert_eq!(table.children[1].calculated_y, Some(14.0));
        }

        #[test_log::test]
        fn resize_and_content_changes_remeasure_table_and_following_sibling() {
            let mut root = fixture(
                html! {
                    table { tr { td { "aa aa aa" } } }
                    div sx-height=(10) {}
                }
                .into_string(),
                112.0,
            );
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[1].calculated_y, Some(14.0));
            root.calculated_width = Some(56.0);
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[1].calculated_y, Some(28.0));
            root.calculated_width = Some(112.0);
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[1].calculated_y, Some(14.0));
            root.children[0].children[0].children[0].children[0].element = Element::Raw {
                value: String::new(),
            };
            CALCULATOR.try_calc(&mut root).unwrap();
            pretty_assertions::assert_eq!(root.children[1].calculated_y, Some(0.0));
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes() {
            let mut container = Container {
                children: vec![Container {
                    element: Element::Table,
                    children: vec![
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        element: Element::Div,
                                        width: Some(Number::Integer(40)),
                                        height: Some(Number::Integer(10)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        element: Element::Div,
                                        width: Some(Number::Integer(30)),
                                        height: Some(Number::Integer(20)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        element: Element::Div,
                                        width: Some(Number::Integer(10)),
                                        height: Some(Number::Integer(40)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        element: Element::Div,
                                        width: Some(Number::Integer(20)),
                                        height: Some(Number::Integer(30)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                calculated_width: Some(70.0),
                calculated_height: Some(80.0),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(40.0),
                                            calculated_height: Some(10.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(40.0),
                                        calculated_height: Some(20.0),
                                        ..container.children[0].children[0].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(30.0),
                                            calculated_height: Some(20.0),
                                            ..container.children[0].children[0].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(30.0),
                                        calculated_height: Some(20.0),
                                        ..container.children[0].children[0].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(70.0),
                                calculated_height: Some(20.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(10.0),
                                            calculated_height: Some(40.0),
                                            ..container.children[0].children[1].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(40.0),
                                        calculated_height: Some(40.0),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(20.0),
                                            calculated_height: Some(30.0),
                                            ..container.children[0].children[1].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(30.0),
                                        calculated_height: Some(40.0),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(70.0),
                                calculated_height: Some(40.0),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(70.0),
                        calculated_height: Some(20.0 + 40.0),
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes_and_expand_to_fill_width() {
            // P4 policy correction: Equal surplus increments preserve the intrinsic column-width difference.
            let mut container = Container {
                children: vec![Container {
                    element: Element::Table,
                    children: vec![
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(40)),
                                        height: Some(Number::Integer(10)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(30)),
                                        height: Some(Number::Integer(20)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(10)),
                                        height: Some(Number::Integer(40)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(20)),
                                        height: Some(Number::Integer(30)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                calculated_width: Some(100.0),
                calculated_height: Some(80.0),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(40.0),
                                            calculated_height: Some(10.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(55.0),
                                        calculated_height: Some(20.0),
                                        ..container.children[0].children[0].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(30.0),
                                            calculated_height: Some(20.0),
                                            ..container.children[0].children[0].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(45.0),
                                        calculated_height: Some(20.0),
                                        ..container.children[0].children[0].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(20.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(10.0),
                                            calculated_height: Some(40.0),
                                            ..container.children[0].children[1].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(55.0),
                                        calculated_height: Some(40.0),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(20.0),
                                            calculated_height: Some(30.0),
                                            ..container.children[0].children[1].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(45.0),
                                        calculated_height: Some(40.0),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(40.0),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(20.0 + 40.0),
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes_and_auto_size_unsized_cells() {
            // P4 policy correction: Equal surplus increments preserve the intrinsic column-width difference.
            let mut container = Container {
                children: vec![Container {
                    element: Element::Table,
                    children: vec![
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(40)),
                                        height: Some(Number::Integer(10)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container {
                                        width: Some(Number::Integer(20)),
                                        height: Some(Number::Integer(30)),
                                        ..Default::default()
                                    }],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                calculated_width: Some(100.0),
                calculated_height: Some(80.0),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(40.0),
                                            calculated_height: Some(10.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(60.0),
                                        calculated_height: Some(10.0),
                                        ..container.children[0].children[0].children[0].clone()
                                    },
                                    Container {
                                        calculated_width: Some(40.0),
                                        calculated_height: Some(10.0),
                                        ..container.children[0].children[0].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(10.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![
                                    Container {
                                        calculated_width: Some(60.0),
                                        calculated_height: Some(30.0),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(20.0),
                                            calculated_height: Some(30.0),
                                            ..container.children[0].children[1].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(40.0),
                                        calculated_height: Some(30.0),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(30.0),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(10.0 + 30.0),
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes_and_auto_size_unsized_cells_when_all_are_unsized()
         {
            // P4 policy correction: Empty content has zero intrinsic height; there is no default 25px cell.
            let mut container = Container {
                children: vec![Container {
                    element: Element::Table,
                    children: vec![
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                        Container {
                            element: Element::TR,
                            direction: LayoutDirection::Row,
                            children: vec![
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                                Container {
                                    element: Element::TD {
                                        rows: None,
                                        columns: None,
                                    },
                                    children: vec![Container::default()],
                                    ..Container::default()
                                },
                            ],
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                calculated_width: Some(100.0),
                calculated_height: Some(80.0),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(50.0),
                                            calculated_height: Some(0.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(50.0),
                                        calculated_height: Some(0.0),
                                        ..container.children[0].children[0].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(50.0),
                                            calculated_height: Some(0.0),
                                            ..container.children[0].children[0].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(50.0),
                                        calculated_height: Some(0.0),
                                        ..container.children[0].children[0].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(0.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(50.0),
                                            calculated_height: Some(0.0),
                                            ..container.children[0].children[1].children[0].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(50.0),
                                        calculated_height: Some(0.0),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        children: vec![Container {
                                            calculated_width: Some(50.0),
                                            calculated_height: Some(0.0),
                                            ..container.children[0].children[1].children[1].children
                                                [0]
                                            .clone()
                                        }],
                                        calculated_width: Some(50.0),
                                        calculated_height: Some(0.0),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(100.0),
                                calculated_height: Some(0.0),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0 + 0.0),
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes_and_auto_size_raw_data() {
            // P4 policy correction: Test metrics measure "test" at 56x14. Unbreakable minima overflow the 100px allocation.
            let mut container: Container = html! {
                table {
                    tr {
                        td { "test" }
                        td { "test" }
                    }
                    tr {
                        td { "test" }
                        td { "test" }
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(80.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![
                                    Container {
                                        children: container.children[0].children[0].children[0]
                                            .children
                                            .clone(),
                                        calculated_width: Some(56.0),
                                        calculated_height: Some(14.0),
                                        ..container.children[0].children[0].children[0].clone()
                                    },
                                    Container {
                                        children: container.children[0].children[0].children[1]
                                            .children
                                            .clone(),
                                        calculated_width: Some(56.0),
                                        calculated_height: Some(14.0),
                                        ..container.children[0].children[0].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(112.0),
                                calculated_height: Some(14.0),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![
                                    Container {
                                        children: container.children[0].children[1].children[0]
                                            .children
                                            .clone(),
                                        calculated_width: Some(56.0),
                                        calculated_height: Some(14.0),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        children: container.children[0].children[1].children[1]
                                            .children
                                            .clone(),
                                        calculated_width: Some(56.0),
                                        calculated_height: Some(14.0),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                calculated_width: Some(112.0),
                                calculated_height: Some(14.0),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(14.0 + 14.0),
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        #[allow(clippy::too_many_lines)]
        fn calc_can_calc_table_column_and_row_sizes_with_tbody() {
            // P4 policy correction: Test metrics measure "test" at 56x14. Unbreakable minima overflow the 100px allocation.
            let mut container = Container {
                children: vec![Container {
                    element: Element::Table,
                    children: vec![Container {
                        element: Element::TBody,
                        children: vec![
                            Container {
                                element: Element::TR,
                                direction: LayoutDirection::Row,
                                children: vec![
                                    Container {
                                        element: Element::TD {
                                            rows: None,
                                            columns: None,
                                        },
                                        children: vec![Container {
                                            element: Element::Raw {
                                                value: "test".to_string(),
                                            },
                                            ..Container::default()
                                        }],
                                        ..Container::default()
                                    },
                                    Container {
                                        element: Element::TD {
                                            rows: None,
                                            columns: None,
                                        },
                                        children: vec![Container {
                                            element: Element::Raw {
                                                value: "test".to_string(),
                                            },
                                            ..Container::default()
                                        }],
                                        ..Container::default()
                                    },
                                ],
                                ..Default::default()
                            },
                            Container {
                                element: Element::TR,
                                direction: LayoutDirection::Row,
                                children: vec![
                                    Container {
                                        element: Element::TD {
                                            rows: None,
                                            columns: None,
                                        },
                                        children: vec![Container {
                                            element: Element::Raw {
                                                value: "test".to_string(),
                                            },
                                            ..Container::default()
                                        }],
                                        ..Container::default()
                                    },
                                    Container {
                                        element: Element::TD {
                                            rows: None,
                                            columns: None,
                                        },
                                        children: vec![Container {
                                            element: Element::Raw {
                                                value: "test".to_string(),
                                            },
                                            ..Container::default()
                                        }],
                                        ..Container::default()
                                    },
                                ],
                                ..Default::default()
                            },
                        ],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                calculated_width: Some(100.0),
                calculated_height: Some(80.0),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![
                                Container {
                                    children: vec![
                                        Container {
                                            children: container.children[0].children[0].children[0]
                                                .children[0]
                                                .children
                                                .clone(),
                                            calculated_width: Some(56.0),
                                            calculated_height: Some(14.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        },
                                        Container {
                                            children: container.children[0].children[0].children[0]
                                                .children[1]
                                                .children
                                                .clone(),
                                            calculated_width: Some(56.0),
                                            calculated_height: Some(14.0),
                                            ..container.children[0].children[0].children[0].children
                                                [1]
                                            .clone()
                                        },
                                    ],
                                    calculated_width: Some(112.0),
                                    calculated_height: Some(14.0),
                                    ..container.children[0].children[0].children[0].clone()
                                },
                                Container {
                                    children: vec![
                                        Container {
                                            children: container.children[0].children[0].children[1]
                                                .children[0]
                                                .children
                                                .clone(),
                                            calculated_width: Some(56.0),
                                            calculated_height: Some(14.0),
                                            ..container.children[0].children[0].children[1].children
                                                [0]
                                            .clone()
                                        },
                                        Container {
                                            children: container.children[0].children[0].children[1]
                                                .children[1]
                                                .children
                                                .clone(),
                                            calculated_width: Some(56.0),
                                            calculated_height: Some(14.0),
                                            ..container.children[0].children[0].children[1].children
                                                [1]
                                            .clone()
                                        },
                                    ],
                                    calculated_width: Some(112.0),
                                    calculated_height: Some(14.0),
                                    ..container.children[0].children[0].children[1].clone()
                                },
                            ],
                            // The body follows overflowing 56px columns, not
                            // the table's narrower 100px allocation box.
                            calculated_width: Some(112.0),
                            calculated_height: Some(14.0 + 14.0),
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_td_height_correctly() {
            let mut container: Container = html! {
                table {
                    tr {
                        td sx-height=(30) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(50.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            let td = container.children[0].children[0].children[0].clone();

            compare_containers(
                &td.clone(),
                &Container {
                    calculated_height: Some(30.0),
                    ..td
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_tr_height_correctly() {
            let mut container: Container = html! {
                table {
                    tr {
                        td sx-height=(30) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(50.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            let tr = container.children[0].children[0].clone();

            compare_containers(
                &tr.clone(),
                &Container {
                    calculated_height: Some(30.0),
                    ..tr
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_height_correctly() {
            let mut container: Container = html! {
                table {
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(50.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(90.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(100.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn calc_overflow_y_squash_calculates_table_sibling_element_height_correctly() {
            let mut container: Container = html! {
                div {}
                table {
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.overflow_y = LayoutOverflow::Squash;
            container.calculated_width = Some(50.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");
            pretty_assertions::assert_eq!(container.children[1].calculated_y, Some(10.0));
            let before = crate::layout::calc::table_layout::geometry(&container);
            CALCULATOR.try_calc(&mut container).unwrap();
            pretty_assertions::assert_eq!(
                before,
                crate::layout::calc::table_layout::geometry(&container)
            );

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_height: Some(10.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_height: Some(90.0),
                            ..container.children[1].clone()
                        },
                    ],
                    calculated_height: Some(100.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn calc_overflow_y_expand_calculates_table_sibling_element_height_correctly() {
            let mut container: Container = html! {
                div {}
                table {
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                    tr sx-height=(30) {
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                        td sx-height=(30) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(50.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");
            pretty_assertions::assert_eq!(container.children[1].calculated_y, Some(10.0));
            let before = crate::layout::calc::table_layout::geometry(&container);
            CALCULATOR.try_calc(&mut container).unwrap();
            pretty_assertions::assert_eq!(
                before,
                crate::layout::calc::table_layout::geometry(&container)
            );

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_height: Some(10.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_height: Some(90.0),
                            ..container.children[1].clone()
                        },
                    ],
                    calculated_height: Some(100.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_column_widths_the_same_across_headers_and_body() {
            // P4 policy correction: Intrinsic outer tracks 46/300 (the number and the
            // hidden play button share a line) receive equal 443px surplus; body
            // padding remains inside tracks.
            let mut container: Container = html! {
                table {
                    thead {
                      tr {
                        th { "#" }
                        th { "Time" }
                      }
                    }
                    tbody id="album-page-tracks" {
                        tr sx-border-radius=(5) {
                            td sx-padding-x=(10) sx-padding-y=(15) {
                                span class="track-number" { "1" }
                                button class="play-button" sx-visibility="hidden" {
                                    img sx-width=(12) sx-height=(12);
                                }
                            }
                            td sx-padding-x=(10) sx-padding-y=(15) {
                                "Even Still I Want To"
                            }
                        }
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1232.0);
            container.calculated_height = Some(500.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                children: vec![Container {
                                    children: vec![
                                        Container {
                                            calculated_width: Some(489.0),
                                            ..container.children[0].children[0].children[0].children
                                                [0]
                                            .clone()
                                        },
                                        Container {
                                            calculated_width: Some(743.0),
                                            ..container.children[0].children[0].children[0].children
                                                [1]
                                            .clone()
                                        },
                                    ],
                                    ..container.children[0].children[0].children[0].clone()
                                }],
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                children: vec![Container {
                                    children: vec![
                                        Container {
                                            calculated_width: Some(469.0),
                                            ..container.children[0].children[1].children[0].children
                                                [0]
                                            .clone()
                                        },
                                        Container {
                                            calculated_width: Some(723.0),
                                            ..container.children[0].children[1].children[0].children
                                                [1]
                                            .clone()
                                        },
                                    ],
                                    ..container.children[0].children[1].children[0].clone()
                                }],
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_th_sizes_with_padding_taken_into_account() {
            // P4 policy correction: Padding contributes 30px outer height, not fictitious 25px content.
            let mut container: Container = html! {
                table {
                    thead {
                        tr {
                            th sx-padding-x=(10) sx-padding-y=(15) {}
                        }
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1232.0);
            container.calculated_height = Some(500.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![Container {
                                children: vec![Container {
                                    calculated_width: Some(1212.0),
                                    calculated_height: Some(0.0),
                                    ..container.children[0].children[0].children[0].children[0]
                                        .clone()
                                }],
                                ..container.children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn calc_calculates_table_td_sizes_with_padding_taken_into_account() {
            // P4 policy correction: Padding contributes 30px outer height, not fictitious 25px content.
            let mut container: Container = html! {
                table {
                    tr {
                        td sx-padding-x=(10) sx-padding-y=(15) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1232.0);
            container.calculated_height = Some(500.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![Container {
                                calculated_width: Some(1212.0),
                                calculated_height: Some(0.0),
                                ..container.children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }
    }

    #[test_log::test]
    fn calc_can_calc_single_element_size() {
        let mut container = Container {
            children: vec![Container::default()],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(100.0),
                    calculated_height: Some(0.0),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Default),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_two_elements_with_size_split_evenly_row() {
        let mut container: Container = html! {
            div sx-dir=(LayoutDirection::Row) {
                div {} div {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(40.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    calculated_width: Some(100.0),
                    calculated_height: Some(0.0),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Default),
                    direction: LayoutDirection::Row,
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_horizontal_split_above_a_vertial_split() {
        let mut container: Container = html! {
            div sx-dir=(LayoutDirection::Row) sx-justify-content=(JustifyContent::Start) {
                div {} div {}
            }
            div {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(40.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        children: vec![
                            Container {
                                calculated_height: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                calculated_height: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        direction: LayoutDirection::Row,
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[1].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_calcs_contained_height_correctly() {
        let mut container: Container = html! {
            div {}
            div sx-dir=(LayoutDirection::Row) {
                div {}
                div {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(40.0);
        container.direction = LayoutDirection::Row;
        container.overflow_x = LayoutOverflow::Squash;
        container.overflow_y = LayoutOverflow::Squash;

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        children: vec![
                            Container {
                                calculated_height: Some(40.0),
                                ..container.children[1].children[0].clone()
                            },
                            Container {
                                calculated_height: Some(40.0),
                                ..container.children[1].children[1].clone()
                            },
                        ],
                        calculated_height: Some(40.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_between_and_wraps_elements_properly() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            justify_content: Some(JustifyContent::SpaceBetween),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[4].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_between_and_wraps_elements_properly_with_hidden_div() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                    ..Default::default()
                },
                Container {
                    hidden: Some(true),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            justify_content: Some(JustifyContent::SpaceBetween),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(0.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(0.0),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(20.0),
                        ..container.children[4].clone()
                    },
                    Container {
                        hidden: Some(true),
                        ..container.children[5].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn handle_overflow_y_squash_handles_justify_content_space_between_and_wraps_elements_properly_and_can_recalc_with_new_rows()
     {
        let row_height = 40.0 / 4.0;

        let div = Container {
            width: Some(Number::Integer(20)),
            calculated_width: Some(20.0),
            calculated_height: Some(20.0),
            ..Default::default()
        };

        let mut container = Container {
            children: vec![
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::SpaceBetween),
            ..Default::default()
        };

        log::debug!("First calc");
        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        container.children.extend(vec![
            div.clone(),
            div.clone(),
            div.clone(),
            div.clone(),
            div,
        ]);

        log::debug!("Second calc");
        CALCULATOR.calc(&mut container);
        log::trace!("second container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[4].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[5].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[6].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[7].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[8].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 3, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 3.0),
                        ..container.children[9].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn handle_overflow_y_expand_handles_justify_content_space_between_and_wraps_elements_properly_and_can_recalc_with_new_rows()
     {
        let row_height = 10.0;

        let div = Container {
            width: Some(Number::Integer(20)),
            ..Default::default()
        };

        let mut container = Container {
            children: vec![
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceBetween),
            ..Default::default()
        };

        log::debug!("First calc");
        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        container.children.extend(vec![
            div.clone(),
            div.clone(),
            div.clone(),
            div.clone(),
            div,
        ]);

        log::debug!("Second calc");
        CALCULATOR.calc(&mut container);
        log::trace!("second container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[4].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[5].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[6].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 7.5),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[7].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 7.5 + 7.5),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[8].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 3, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 3.0),
                        ..container.children[9].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container
            },
        );
    }

    #[test_log::test]
    fn a_stretched_scroll_container_keeps_its_line_height() {
        // Like the app's `main` beside the sidebar: tall content scrolls
        let mut container: Container = html! {
            section sx-dir="row" sx-height=(100) {
                aside sx-width=(50) {}
                main sx-overflow-y="auto" sx-flex-grow=(1) {
                    @for line in 0..20 {
                        div { "line " (line) }
                    }
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(300.0);

        CALCULATOR.calc(&mut container);

        let main = &container.children[0].children[1];
        pretty_assertions::assert_eq!(main.calculated_height, Some(100.0));
    }

    #[test_log::test]
    fn a_box_with_opposite_insets_spans_between_them() {
        // Like the search overlay: `position: fixed; inset: 0; padding: 20px`
        let mut container: Container = html! {
            div {
                div sx-position="fixed" sx-top=(0) sx-left=(0) sx-right=(0) sx-bottom=(0) sx-padding=(20) {
                    "search"
                }
                div sx-position="relative" sx-width=(100) sx-height=(100) {
                    div sx-position="absolute" sx-left=(10) sx-right=(30) sx-top=(5) sx-bottom=(15) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(300.0);

        CALCULATOR.calc(&mut container);

        let overlay = &container.children[0].children[0];
        pretty_assertions::assert_eq!(
            (overlay.calculated_x, overlay.calculated_y),
            (Some(0.0), Some(0.0))
        );
        pretty_assertions::assert_eq!(
            (overlay.calculated_width, overlay.calculated_height),
            (Some(400.0 - 40.0), Some(300.0 - 40.0))
        );
        let inner = &container.children[0].children[1].children[0];
        pretty_assertions::assert_eq!(
            (inner.calculated_x, inner.calculated_y),
            (Some(10.0), Some(5.0))
        );
        pretty_assertions::assert_eq!(
            (inner.calculated_width, inner.calculated_height),
            (Some(60.0), Some(80.0))
        );
    }

    #[test_log::test]
    fn clipped_content_still_sizes_its_box() {
        // Like the player bar's `#playing-on` label beside its icon
        let mut container: Container = html! {
            div sx-dir="row" sx-justify-content="end" {
                div sx-width=(20) sx-height=(20) {}
                div sx-overflow-x="hidden" sx-max-width=(200) { "abc" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let label = &container.children[0].children[1];
        pretty_assertions::assert_eq!(label.calculated_width, Some(42.0));
        // Stretched to the row, like its 20px sibling
        pretty_assertions::assert_eq!(label.calculated_height, Some(20.0));
    }

    #[test_log::test]
    fn a_button_centers_its_content() {
        let mut container: Container = html! {
            div sx-dir="row" {
                button sx-width=(100) sx-height=(40) { "ab" }
                h1 { "x" }
                button sx-width=(100) sx-height=(40) { img sx-width=(10) sx-height=(10); "ab" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let row = &container.children[0];
        let text = &row.children[0].children[0];
        pretty_assertions::assert_eq!(
            (text.calculated_x, text.calculated_y),
            (Some(36.0), Some(13.0))
        );
        // A line of inline content is centered the same way
        let line = &row.children[2].children;
        pretty_assertions::assert_eq!(
            (line[0].calculated_x, line[1].calculated_x),
            (Some(31.0), Some(41.0))
        );
        pretty_assertions::assert_eq!(line[1].calculated_y, Some(13.0));
    }

    #[test_log::test]
    fn stretched_row_items_keep_their_padding_outside_the_content() {
        // Like the settings page's padded buttons in a `justify-content` row
        let mut container: Container = html! {
            div sx-dir="row" sx-justify-content="center" sx-width=(200) {
                div sx-padding-x=(10) sx-padding-y=(5) { "ab" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let row = &container.children[0];
        pretty_assertions::assert_eq!(row.calculated_height, Some(24.0));
        pretty_assertions::assert_eq!(row.children[0].calculated_height, Some(14.0));
    }

    #[test_log::test]
    fn inline_content_of_a_block_container_shares_line_boxes() {
        // Like the settings page's `div { "Name: " input }`
        let mut container: Container = html! {
            div sx-width=(500) {
                div { "Name: " input type="text" name="name"; }
                div { "block" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(600.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let line = &container.children[0].children[0];
        let (label, input) = (&line.children[0], &line.children[1]);
        pretty_assertions::assert_eq!(label.calculated_x, Some(0.0));
        pretty_assertions::assert_eq!(input.calculated_x, label.calculated_width);
        pretty_assertions::assert_eq!(input.calculated_y, Some(0.0));
        // Centered in the line, as the input's baseline-aligned label is
        pretty_assertions::assert_eq!(label.calculated_y, Some(3.0));
        pretty_assertions::assert_eq!(line.calculated_height, input.calculated_height);
        pretty_assertions::assert_eq!(
            container.children[0].children[1].calculated_y,
            line.calculated_height
        );
    }

    #[test_log::test]
    fn inline_level_boxes_in_a_block_container_shrink_to_fit() {
        let mut container: Container = html! {
            div sx-width=(300) {
                a href="/" { "ab" }
                button { "abc" }
                a href="/" sx-dir="row" { "ab" }
                div { "ab" }
            }
            div sx-width=(300) sx-justify-content="start" {
                a href="/" { "ab" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let widths = |node: &Container| {
            node.children
                .iter()
                .map(|x| x.calculated_width)
                .collect::<Vec<_>>()
        };
        // A flex anchor and a div are block-level and fill the line
        pretty_assertions::assert_eq!(
            widths(&container.children[0]),
            vec![Some(28.0), Some(42.0), Some(300.0), Some(300.0)]
        );
        // In a flex container every item is stretched
        pretty_assertions::assert_eq!(widths(&container.children[1]), vec![Some(300.0)]);
    }

    #[test_log::test]
    fn flex_column_items_do_not_shrink_below_their_text_or_default_margins() {
        // `min-height: auto`: an item's content (its text, and the browser
        // default margins of a list) is its minimum; the column overflows.
        let mut container: Container = html! {
            div sx-height=(30) sx-gap=(2) {
                div { "a" }
                ul { li { "b" } }
                div { "c" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(100.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);

        let column = &container.children[0];
        let heights = column
            .children
            .iter()
            .map(|x| x.calculated_height)
            .collect::<Vec<_>>();
        pretty_assertions::assert_eq!(heights, vec![Some(14.0), Some(14.0), Some(14.0)]);
        pretty_assertions::assert_eq!(
            column.children[2].calculated_y,
            Some(14.0 + 2.0 + 14.0 + 14.0 + 14.0 + 2.0)
        );
    }

    #[test_log::test]
    fn wrapped_lines_are_as_tall_as_their_tallest_item() {
        // Like the app's album grid: flex-column cards (they have a gap) in an
        // auto-height wrapping grid inside a scroll container.
        let mut container: Container = html! {
            div sx-width=(120) sx-height=(60) sx-overflow-y="auto" {
                div sx-dir="row" sx-overflow-x="wrap-grid" sx-grid-cell-size=(40) sx-gap=(10) {
                    @for _ in 0..3 {
                        div sx-width=(40) sx-gap=(5) {
                            div sx-height=(30) {}
                            div sx-height=(10) {}
                        }
                    }
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(120.0);
        container.calculated_height = Some(60.0);

        CALCULATOR.calc(&mut container);

        let grid = &container.children[0].children[0];
        assert_eq!(grid.calculated_height, Some(45.0 + 10.0 + 45.0));
        for (card, y) in grid.children.iter().zip([0.0, 0.0, 55.0]) {
            assert_eq!(card.calculated_height, Some(45.0));
            assert_eq!(card.calculated_y, Some(y));
            assert_eq!(card.children[1].calculated_y, Some(35.0));
            assert_eq!(card.children[1].calculated_height, Some(10.0));
        }
    }

    #[test_log::test]
    fn handles_justify_content_space_between_with_gap_and_wraps_elements_properly() {
        // Three lines share what the two 10px row gaps leave of 40px.
        let row_height = (40.0 - 20.0) / 3.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceBetween),
            column_gap: Some(Number::Integer(10)),
            row_gap: Some(Number::Integer(10)),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(75.0 - 20.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height.mul_add(1.0, 10.0)),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(75.0 - 20.0),
                        calculated_y: Some(row_height.mul_add(1.0, 10.0)),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height.mul_add(2.0, 10.0 + 10.0)),
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        ..container.children[4].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_between_with_gap_and_wraps_elements_properly_and_can_recalc() {
        // Three lines share what the two 10px row gaps leave of 40px.
        let row_height = (40.0 - 20.0) / 3.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceBetween),
            column_gap: Some(Number::Integer(10)),
            row_gap: Some(Number::Integer(10)),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        let mut actual = container.clone();
        let expected = Container {
            children: vec![
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                    ..container.children[0].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(75.0 - 20.0),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                    ..container.children[1].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(0.0),
                    calculated_y: Some(row_height.mul_add(1.0, 10.0)),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                    ..container.children[2].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(75.0 - 20.0),
                    calculated_y: Some(row_height.mul_add(1.0, 10.0)),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                    ..container.children[3].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(0.0),
                    calculated_y: Some(row_height.mul_add(2.0, 10.0 + 10.0)),
                    calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                    ..container.children[4].clone()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            ..container
        };

        compare_containers(&actual, &expected);

        CALCULATOR.calc(&mut actual);
        log::trace!("second container:\n{actual}");

        compare_containers(&actual, &expected);
    }

    #[test_log::test]
    fn handles_justify_content_space_evenly_and_wraps_elements_properly() {
        let row_height = 40.0 / 2.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            justify_content: Some(JustifyContent::SpaceEvenly),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 1.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 1.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[4].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handle_overflow_y_squash_handles_justify_content_space_evenly_with_padding_and_wraps_elements_properly()
     {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            calculated_padding_left: Some(20.0),
            calculated_padding_right: Some(20.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::SpaceEvenly),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[4].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn handle_overflow_y_expand_handles_justify_content_space_evenly_with_padding_and_wraps_elements_properly()
     {
        let mut container: Container = html! {
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(75.0);
        container.calculated_height = Some(40.0);
        container.calculated_padding_left = Some(20.0);
        container.calculated_padding_right = Some(20.0);
        container.direction = LayoutDirection::Row;
        container.overflow_x = LayoutOverflow::Wrap { grid: true };
        container.overflow_y = LayoutOverflow::Expand;
        container.justify_content = Some(JustifyContent::SpaceEvenly);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[4].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_evenly_and_wraps_elements_properly_with_hidden_div() {
        let mut container: Container = html! {
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-width=(20) {}
            div sx-hidden=(true) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(75.0);
        container.calculated_height = Some(40.0);
        container.direction = LayoutDirection::Row;
        container.overflow_x = LayoutOverflow::Wrap { grid: true };
        container.justify_content = Some(JustifyContent::SpaceEvenly);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[4].clone()
                    },
                    Container {
                        hidden: Some(true),
                        ..container.children[5].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn handle_overflow_y_squash_handles_justify_content_space_evenly_and_wraps_elements_properly_and_can_recalc_with_new_rows()
     {
        let row_height = 40.0 / 4.0;

        let div = Container {
            width: Some(Number::Integer(20)),
            ..Default::default()
        };

        let mut container = Container {
            children: vec![
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::SpaceEvenly),
            ..Default::default()
        };

        log::debug!("First calc");
        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        container.children.extend(vec![
            div.clone(),
            div.clone(),
            div.clone(),
            div.clone(),
            div,
        ]);

        log::debug!("Second calc");
        CALCULATOR.calc(&mut container);
        log::trace!("second container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[4].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[5].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[6].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[7].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[8].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 3, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 3.0),
                        ..container.children[9].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn handle_overflow_y_expand_handles_justify_content_space_evenly_and_wraps_elements_properly_and_can_recalc_with_new_rows()
     {
        let row_height = 40.0 / 4.0;

        let div = Container {
            width: Some(Number::Integer(20)),
            ..Default::default()
        };

        let mut container = Container {
            children: vec![
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
                div.clone(),
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceEvenly),
            ..Default::default()
        };

        log::debug!("First calc");
        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        container.children.extend(vec![
            div.clone(),
            div.clone(),
            div.clone(),
            div.clone(),
            div,
        ]);

        log::debug!("Second calc");
        CALCULATOR.calc(&mut container);
        log::trace!("second container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 0.0),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[4].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 1.0),
                        ..container.children[5].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[6].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 1 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(20.0 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[7].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 2 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(40.0 + 3.75 + 3.75 + 3.75),
                        calculated_y: Some(row_height * 2.0),
                        ..container.children[8].clone()
                    },
                    Container {
                        calculated_position: Some(LayoutPosition::Wrap { row: 3, col: 0 }),
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(3.75),
                        calculated_y: Some(row_height * 3.0),
                        ..container.children[9].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_evenly_with_gap_and_wraps_elements_properly() {
        // Three lines share what the two 10px row gaps leave of 40px. Two
        // 20px items and their 10px gap leave 25 of 75: a third before,
        // between (on top of the gap) and after them.
        let row_height = (40.0 - 20.0) / 3.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceEvenly),
            column_gap: Some(Number::Integer(10)),
            row_gap: Some(Number::Integer(10)),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(8.333_332),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(46.666_664),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(8.333_332),
                        calculated_y: Some(row_height + 10.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(46.666_664),
                        calculated_y: Some(row_height + 10.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(8.333_332),
                        calculated_y: Some(row_height.mul_add(2.0, 10.0 + 10.0)),
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        ..container.children[4].clone()
                    },
                ],
                calculated_width: Some(75.0),
                calculated_height: Some(40.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handles_justify_content_space_evenly_with_gap_and_wraps_elements_properly_and_can_recalc() {
        // Three lines share what the two 10px row gaps leave of 40px.
        let row_height = (40.0 - 20.0) / 3.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    calculated_width: Some(20.0),
                    calculated_height: Some(20.0),
                    ..Default::default()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            justify_content: Some(JustifyContent::SpaceEvenly),
            column_gap: Some(Number::Integer(10)),
            row_gap: Some(Number::Integer(10)),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        let mut actual = container.clone();
        let expected = Container {
            children: vec![
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(8.333_332),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                    ..container.children[0].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(46.666_664),
                    calculated_y: Some(0.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                    ..container.children[1].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(8.333_332),
                    calculated_y: Some(row_height + 10.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                    ..container.children[2].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(46.666_664),
                    calculated_y: Some(row_height + 10.0),
                    calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                    ..container.children[3].clone()
                },
                Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(row_height),
                    calculated_x: Some(8.333_332),
                    calculated_y: Some(row_height.mul_add(2.0, 10.0 + 10.0)),
                    calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                    ..container.children[4].clone()
                },
            ],
            calculated_width: Some(75.0),
            calculated_height: Some(40.0),
            ..container
        };

        compare_containers(&actual, &expected);

        CALCULATOR.calc(&mut actual);
        log::trace!("second container:\n{actual}");

        compare_containers(&actual, &expected);
    }

    #[test_log::test]
    fn calc_child_minimum_height_is_propagated_upward() {
        let mut container = Container {
            children: vec![Container {
                children: vec![
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_child_min_width: Some(25.0),
                    calculated_width: Some(25.0),
                    calculated_height: Some(120.0),
                    ..container.children[0].clone()
                }],
                calculated_width: Some(50.0),
                calculated_height: Some(40.0),
                direction: LayoutDirection::Row,
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_child_minimum_height_is_propagated_upward_and_recalc() {
        let mut container = Container {
            children: vec![Container {
                children: vec![
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        height: Some(Number::Integer(40)),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Expand,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("first container:\n{container}");

        CALCULATOR.calc(&mut container);
        log::trace!("second container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_child_min_width: Some(25.0),
                    calculated_width: Some(25.0),
                    calculated_height: Some(120.0),
                    ..container.children[0].clone()
                }],
                calculated_width: Some(50.0),
                calculated_height: Some(40.0),
                direction: LayoutDirection::Row,
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_resizes_when_a_new_row_was_shifted_into_view() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[2].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_allows_expanding_height_for_overflow_y_scroll() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0 + SCROLLBAR_SIZE),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Scroll,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[2].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handle_overflow_wraps_single_row_overflow_content_correctly() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(40.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handle_overflow_wraps_multi_row_overflow_content_correctly() {
        let row_height = 40.0;

        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(25.0),
                        calculated_y: Some(row_height),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 1 }),
                        ..container.children[3].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(row_height),
                        calculated_x: Some(0.0),
                        calculated_y: Some(row_height * 2.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 2, col: 0 }),
                        ..container.children[4].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn handle_overflow_wraps_row_content_correctly_in_overflow_y_scroll() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    height: Some(Number::Integer(40)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0 + SCROLLBAR_SIZE),
            calculated_height: Some(80.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Scroll,
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(25.0),
                        calculated_height: Some(40.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(40.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_inner_wraps_row_content_correctly() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        width: Some(Number::Integer(25)),
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn calc_inner_children_overflow_squash_wraps_row_content_with_nested_width_correctly() {
        let mut container = Container {
            children: vec![
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        children: vec![Container {
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[1].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[2].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn calc_inner_children_overflow_expand_wraps_row_content_with_nested_width_correctly() {
        let mut container = Container {
            children: vec![
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[1].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[2].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn calc_inner_children_overflow_squash_wraps_row_content_with_nested_explicit_width_correctly()
    {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Squash,
                    overflow_y: LayoutOverflow::Squash,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[1].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[2].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    #[allow(clippy::too_many_lines)]
    fn calc_inner_children_overflow_expand_wraps_row_content_with_nested_explicit_width_correctly()
    {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(25)),
                    children: vec![Container {
                        width: Some(Number::Integer(25)),
                        ..Default::default()
                    }],
                    overflow_x: LayoutOverflow::Expand,
                    overflow_y: LayoutOverflow::Expand,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
            ],
            calculated_width: Some(50.0),
            calculated_height: Some(40.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            overflow_y: LayoutOverflow::Squash,
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 0 }),
                        ..container.children[0].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[1].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(25.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 0, col: 1 }),
                        ..container.children[1].clone()
                    },
                    Container {
                        width: Some(Number::Integer(25)),
                        children: vec![Container {
                            width: Some(Number::Integer(25)),
                            calculated_width: Some(25.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::default()),
                            ..container.children[2].children[0].clone()
                        }],
                        calculated_width: Some(25.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(20.0),
                        calculated_position: Some(LayoutPosition::Wrap { row: 1, col: 0 }),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_horizontal_split_with_row_content_in_right_pane_above_a_vertial_split() {
        let mut container = Container {
            children: vec![
                Container {
                    children: vec![
                        Container::default(),
                        Container {
                            children: vec![Container::default(), Container::default()],
                            direction: LayoutDirection::Row,
                            justify_content: Some(JustifyContent::Start),
                            ..Default::default()
                        },
                    ],
                    direction: LayoutDirection::Row,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container::default(),
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(40.0),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        children: vec![
                            Container {
                                calculated_width: Some(0.0),
                                calculated_height: Some(0.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                calculated_width: Some(0.0),
                                calculated_height: Some(0.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                direction: LayoutDirection::Row,
                                children: vec![
                                    Container {
                                        calculated_width: Some(0.0),
                                        calculated_height: Some(0.0),
                                        calculated_x: Some(0.0),
                                        calculated_y: Some(0.0),
                                        calculated_position: Some(LayoutPosition::Default),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        calculated_width: Some(0.0),
                                        calculated_height: Some(0.0),
                                        calculated_x: Some(0.0),
                                        calculated_y: Some(0.0),
                                        calculated_position: Some(LayoutPosition::Default),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        direction: LayoutDirection::Row,
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[1].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_horizontal_split_with_row_content_in_right_pane_above_a_vertial_split_with_a_specified_height()
     {
        let mut container = Container {
            children: vec![
                Container {
                    children: vec![
                        Container::default(),
                        Container {
                            children: vec![Container::default(), Container::default()],
                            direction: LayoutDirection::Row,
                            justify_content: Some(JustifyContent::Start),
                            ..Default::default()
                        },
                    ],
                    direction: LayoutDirection::Row,
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                },
                Container {
                    height: Some(Number::Integer(10)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(80.0),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        children: vec![
                            Container {
                                calculated_width: Some(0.0),
                                calculated_height: Some(0.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                calculated_width: Some(0.0),
                                calculated_height: Some(0.0),
                                calculated_x: Some(0.0),
                                calculated_y: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                direction: LayoutDirection::Row,
                                children: vec![
                                    Container {
                                        calculated_width: Some(0.0),
                                        calculated_height: Some(0.0),
                                        calculated_x: Some(0.0),
                                        calculated_y: Some(0.0),
                                        calculated_position: Some(LayoutPosition::Default),
                                        ..container.children[0].children[1].children[0].clone()
                                    },
                                    Container {
                                        calculated_width: Some(0.0),
                                        calculated_height: Some(0.0),
                                        calculated_x: Some(0.0),
                                        calculated_y: Some(0.0),
                                        calculated_position: Some(LayoutPosition::Default),
                                        ..container.children[0].children[1].children[1].clone()
                                    },
                                ],
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        calculated_width: Some(100.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        direction: LayoutDirection::Row,
                        ..container.children[0].clone()
                    },
                    Container {
                        height: Some(Number::Integer(10)),
                        calculated_width: Some(100.0),
                        calculated_height: Some(10.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_absolute_positioned_element_on_top_of_a_relative_element() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(100.0),
                        calculated_x: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        position: Some(Position::Absolute),
                        ..container.children[1].clone()
                    },
                ],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_absolute_positioned_element_nested_on_top_of_a_relative_element_with_left_offset()
     {
        let mut container = Container {
            children: vec![Container {
                children: vec![
                    Container::default(),
                    Container {
                        left: Some(Number::Integer(30)),
                        position: Some(Position::Absolute),
                        ..Default::default()
                    },
                ],
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            calculated_width: Some(100.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(30.0),
                            calculated_y: Some(0.0),
                            position: Some(Position::Absolute),
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_absolute_positioned_element_on_top_of_a_relative_element_with_left_offset() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    left: Some(Number::Integer(30)),
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(100.0),
                        calculated_x: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_height: Some(0.0),
                        calculated_x: Some(30.0),
                        calculated_y: Some(0.0),
                        position: Some(Position::Absolute),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_can_calc_absolute_positioned_element_with_explicit_sizes() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    width: Some(Number::Integer(30)),
                    height: Some(Number::Integer(20)),
                    left: Some(Number::Integer(30)),
                    position: Some(Position::Absolute),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(100.0),
                        calculated_x: Some(0.0),
                        calculated_position: Some(LayoutPosition::Default),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(30.0),
                        calculated_height: Some(20.0),
                        calculated_x: Some(30.0),
                        calculated_y: Some(0.0),
                        position: Some(Position::Absolute),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    /// An absolute box with no size and at most one inset per axis shrinks to fit
    /// its content, as in CSS, instead of filling its containing block: a pill
    /// anchored by `right` and `bottom` stays a pill.
    #[test_log::test]
    fn absolute_boxes_without_a_size_shrink_to_fit_their_content() {
        let mut container = Container {
            children: vec![Container {
                position: Some(Position::Absolute),
                right: Some(Number::Integer(8)),
                bottom: Some(Number::Integer(10)),
                padding_left: Some(Number::Integer(3)),
                padding_right: Some(Number::Integer(3)),
                padding_top: Some(Number::Integer(3)),
                padding_bottom: Some(Number::Integer(3)),
                children: vec![Container {
                    width: Some(Number::Integer(40)),
                    height: Some(Number::Integer(20)),
                    ..Default::default()
                }],
                ..Default::default()
            }],
            calculated_width: Some(400.0),
            calculated_height: Some(300.0),
            position: Some(Position::Relative),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        let pill = &container.children[0];
        assert_eq!(pill.calculated_width, Some(40.0));
        assert_eq!(pill.calculated_height, Some(20.0));
        // Anchored to the right and bottom edges by its insets.
        assert_eq!(pill.calculated_x, Some(400.0 - 8.0 - 46.0));
        assert_eq!(pill.calculated_y, Some(300.0 - 10.0 - 26.0));
    }

    #[test_log::test]
    fn calc_can_calc_justify_content_center_horizontally() {
        let mut container = Container {
            children: vec![Container {
                width: Some(Number::Integer(30)),
                ..Default::default()
            }],

            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            justify_content: Some(JustifyContent::Center),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_x: Some((100.0 - 30.0) / 2.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn justify_content_with_only_out_of_flow_children_lays_out() {
        for justify_content in [
            JustifyContent::Center,
            JustifyContent::End,
            JustifyContent::SpaceBetween,
        ] {
            for direction in [LayoutDirection::Row, LayoutDirection::Column] {
                let mut container = Container {
                    children: vec![Container {
                        width: Some(Number::Integer(30)),
                        height: Some(Number::Integer(10)),
                        position: Some(Position::Fixed),
                        ..Default::default()
                    }],
                    calculated_width: Some(100.0),
                    calculated_height: Some(50.0),
                    direction,
                    justify_content: Some(justify_content),
                    ..Default::default()
                };
                CALCULATOR.calc(&mut container);
                assert_eq!(
                    container.children[0].calculated_width,
                    Some(30.0),
                    "{justify_content:?} {direction:?}"
                );
            }
        }
    }

    #[test_log::test]
    fn calc_can_calc_justify_content_start() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(30)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(30)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_x: Some(30.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_includes_horizontal_margins_in_content_width() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(30)),
                    margin_left: Some(Number::Integer(35)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(30.0),
                        calculated_margin_left: Some(35.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_x: Some(65.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_includes_horizontal_padding_in_content_width() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::Integer(65)),
                    padding_right: Some(Number::Integer(35)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(30.0),
                        calculated_padding_right: Some(35.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(20.0),
                        calculated_x: Some(65.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_includes_horizontal_padding_in_auto_calculated_content_width() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    padding_right: Some(Number::Integer(30)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_padding_right: Some(30.0),
                        calculated_x: Some(0.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_includes_horizontal_margin_in_auto_calculated_content_width() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    margin_right: Some(Number::Integer(30)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_margin_right: Some(30.0),
                        calculated_x: Some(0.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_resolves_percentage_widths_as_border_box_sizes() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::IntegerPercent(50)),
                    padding_right: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container {
                    width: Some(Number::IntegerPercent(50)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(30.0),
                        calculated_padding_right: Some(20.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(50.0),
                        calculated_x: Some(50.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_unsized_widths_after_a_padded_border_box_percentage_sibling() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::IntegerPercent(50)),
                    padding_right: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container::default(),
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(30.0),
                        calculated_padding_right: Some(20.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(50.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_unsized_widths_after_a_border_box_percentage_sibling() {
        let mut container = Container {
            children: vec![
                Container {
                    width: Some(Number::IntegerPercent(50)),
                    ..Default::default()
                },
                Container {
                    padding_right: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(50.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_padding_right: Some(20.0),
                        calculated_x: Some(50.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_horizontal_padding_on_vertical_sibling_doesnt_affect_size_of_other_sibling() {
        let mut container = Container {
            children: vec![
                Container::default(),
                Container {
                    padding_right: Some(Number::Integer(20)),
                    ..Default::default()
                },
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(100.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(80.0),
                        calculated_padding_right: Some(20.0),
                        calculated_x: Some(0.0),
                        ..container.children[1].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_child_padding_does_not_add_to_parent_container() {
        let mut container = Container {
            children: vec![
                Container {
                    padding_right: Some(Number::Integer(20)),
                    ..Default::default()
                },
                Container::default(),
                Container::default(),
            ],
            calculated_width: Some(110.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            overflow_x: LayoutOverflow::Wrap { grid: true },
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(0.0),
                        calculated_padding_right: Some(20.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(20.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(20.0),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_nested_child_padding_does_not_offset_unsized_container_siblings() {
        let mut container = Container {
            children: vec![
                Container {
                    children: vec![Container {
                        padding_right: Some(Number::Integer(20)),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                Container::default(),
                Container::default(),
            ],
            calculated_width: Some(90.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![
                    Container {
                        children: vec![Container {
                            // Its 20px padding fills the parent; no content
                            calculated_width: Some(0.0),
                            calculated_padding_right: Some(20.0),
                            calculated_x: Some(0.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(20.0),
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(20.0),
                        ..container.children[1].clone()
                    },
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(20.0),
                        ..container.children[2].clone()
                    },
                ],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_horizontal_sibling_left_raw_still_divides_the_unsized_width() {
        let metrics = DefaultFontMetrics;
        let text_width = metrics
            .measure_text(&crate::layout::font::TextMeasureRequest {
                text: "test",
                family: crate::layout::font::TextFontFamily::CompatibilityDefault,
                weight: crate::layout::font::TextFontWeight::CompatibilityDefault,
                size: 14.0,
                wrap_width: f32::INFINITY,
                whitespace: None,
                overflow_wrap: None,
            })
            .unwrap()
            .width();

        let mut container = Container {
            children: vec![
                Container {
                    element: Element::Raw {
                        value: "test".to_string(),
                    },
                    ..Container::default()
                },
                Container::default(),
            ],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            direction: LayoutDirection::Row,
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    container.children[0].clone(),
                    Container {
                        calculated_width: Some(0.0),
                        calculated_x: Some(text_width),
                        ..container.children[1].clone()
                    },
                ],
                calculated_width: Some(100.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding() {
        let mut container = Container {
            children: vec![Container {
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(70.0),
                    calculated_x: Some(0.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_height_minus_the_vertical_padding() {
        let mut container = Container {
            children: vec![Container {
                padding_top: Some(Number::Integer(10)),
                padding_bottom: Some(Number::Integer(20)),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_height: Some(0.0),
                    calculated_y: Some(0.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding_with_percentage_width() {
        let mut container = Container {
            children: vec![Container {
                width: Some(Number::IntegerPercent(50)),
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                padding_top: Some(Number::Integer(15)),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            height: Some(Number::Integer(50)),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(20.0),
                    calculated_x: Some(0.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding_with_percentage_width_nested() {
        let mut container = Container {
            children: vec![Container {
                children: vec![Container {
                    width: Some(Number::IntegerPercent(50)),
                    padding_left: Some(Number::Integer(2)),
                    padding_right: Some(Number::Integer(3)),
                    padding_top: Some(Number::Integer(1)),
                    ..Default::default()
                }],
                width: Some(Number::IntegerPercent(100)),
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                padding_top: Some(Number::Integer(15)),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            height: Some(Number::Integer(50)),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    children: vec![Container {
                        calculated_width: Some(30.0),
                        calculated_x: Some(0.0),
                        calculated_padding_left: Some(2.0),
                        calculated_padding_right: Some(3.0),
                        calculated_padding_top: Some(1.0),
                        ..container.children[0].children[0].clone()
                    }],
                    calculated_width: Some(70.0),
                    calculated_x: Some(0.0),
                    calculated_padding_left: Some(10.0),
                    calculated_padding_right: Some(20.0),
                    calculated_padding_top: Some(15.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding_with_calc_width_nested() {
        let mut container = Container {
            children: vec![Container {
                children: vec![Container {
                    width: Some(Number::IntegerPercent(50)),
                    padding_left: Some(Number::Integer(2)),
                    padding_right: Some(Number::Integer(3)),
                    padding_top: Some(Number::Integer(1)),
                    ..Default::default()
                }],
                width: Some(Number::Calc(Calculation::Number(Box::new(
                    Number::IntegerPercent(100),
                )))),
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                padding_top: Some(Number::Integer(15)),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            height: Some(Number::Integer(50)),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    children: vec![Container {
                        calculated_width: Some(30.0),
                        calculated_x: Some(0.0),
                        calculated_padding_left: Some(2.0),
                        calculated_padding_right: Some(3.0),
                        calculated_padding_top: Some(1.0),
                        ..container.children[0].children[0].clone()
                    }],
                    calculated_width: Some(70.0),
                    calculated_x: Some(0.0),
                    calculated_padding_left: Some(10.0),
                    calculated_padding_right: Some(20.0),
                    calculated_padding_top: Some(15.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding_for_absolute_position_children() {
        let mut container = Container {
            children: vec![Container {
                width: Some(Number::Calc(Calculation::Number(Box::new(
                    Number::IntegerPercent(100),
                )))),
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                padding_top: Some(Number::Integer(15)),
                position: Some(Position::Absolute),
                ..Default::default()
            }],
            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            justify_content: Some(JustifyContent::Start),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(70.0),
                    calculated_height: Some(0.0),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    calculated_padding_left: Some(10.0),
                    calculated_padding_right: Some(20.0),
                    calculated_padding_top: Some(15.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_uses_bounding_width_for_absolute_position_children_with_right_offset() {
        let mut container = Container {
            children: vec![Container {
                width: Some(Number::Calc(Calculation::Number(Box::new(
                    Number::IntegerPercent(50),
                )))),
                padding_left: Some(Number::Integer(10)),
                padding_right: Some(Number::Integer(20)),
                right: Some(Number::Integer(5)),
                position: Some(Position::Absolute),
                ..Default::default()
            }],

            calculated_width: Some(100.0),
            calculated_height: Some(50.0),
            position: Some(Position::Relative),
            ..Default::default()
        };
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(20.0),
                    calculated_height: Some(0.0),
                    calculated_x: Some(100.0 - 20.0 - 10.0 - 20.0 - 5.0),
                    calculated_y: Some(0.0),
                    calculated_padding_left: Some(10.0),
                    calculated_padding_right: Some(20.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_flex_height_for_single_unsized_child_with_sized_child() {
        let mut container: Container = html! {
            div {
                div sx-dir="row" {
                    div sx-width=(50) sx-height=(36) { "Albums" }
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(160.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(50.0),
                            calculated_height: Some(36.0),
                            ..container.children[0].children[0].children[0].clone()
                        }],
                        ..container.children[0].children[0].clone()
                    }],
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_flex_height_for_two_unsized_children_with_sized_child() {
        let mut container: Container = html! {
            div {
                div sx-dir="row" {
                    div sx-width=(50) sx-height=(36) { "Albums" }
                }
                div sx-dir="row" {
                    div sx-width=(50) sx-height=(36) { "Albums2" }
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(160.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            children: vec![Container {
                                calculated_width: Some(50.0),
                                calculated_height: Some(36.0),
                                ..container.children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            children: vec![Container {
                                calculated_width: Some(50.0),
                                calculated_height: Some(36.0),
                                ..container.children[0].children[1].children[0].clone()
                            }],
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_width_minus_the_horizontal_padding_for_nested_children_with_calc_parent_sizes()
     {
        let mut container: Container = html! {
            div sx-width="100%" sx-height="100%" sx-position="relative" {
                section sx-dir="row" sx-height=("calc(100% - 140px)") {
                    aside sx-width="calc(max(240, min(280, 15%)))" {}
                    main sx-overflow-y="auto" sx-flex=(1) {
                        div sx-height=(76) sx-justify-content=(JustifyContent::Start) {
                            div
                                sx-padding-left=(30)
                                sx-padding-right=(30)
                                sx-padding-top=(15)
                            {
                                div sx-dir="row" {
                                    h1 sx-width=(50) sx-height=(36) { "Albums" }
                                }
                            }
                        }
                    }
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        let container = container.children[0].children[0].children[1].clone();

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![Container {
                                element: Element::Heading {
                                    size: HeaderSize::H1,
                                },
                                calculated_width: Some(50.0),
                                calculated_height: Some(36.0),
                                ..container.children[0].children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].children[0].clone()
                        }],
                        calculated_width: Some(1300.0),
                        calculated_height: Some(36.0),
                        calculated_padding_left: Some(30.0),
                        calculated_padding_right: Some(30.0),
                        calculated_padding_top: Some(15.0),
                        calculated_x: Some(0.0),
                        calculated_y: Some(0.0),
                        ..container.children[0].children[0].clone()
                    }],
                    calculated_width: Some(1360.0),
                    calculated_height: Some(76.0),
                    calculated_x: Some(0.0),
                    calculated_y: Some(0.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_horizontal_position_from_right_for_absolute_position_with_padding() {
        let mut container: Container = html! {
            div
                sx-width="calc(min(500, 30%))"
                sx-height="calc(100% - 200)"
                sx-padding-left=(20)
                sx-padding-right=(20)
                sx-position="absolute"
                sx-right=(0)
            {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);
        container.position = Some(Position::Relative);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(1600.0f32.mul_add(0.3, -40.0)),
                    calculated_height: Some(800.0),
                    calculated_x: Some(1120.0),
                    calculated_y: Some(0.0),
                    calculated_padding_left: Some(20.0),
                    calculated_padding_right: Some(20.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_vertical_position_from_right_for_absolute_position_with_padding() {
        let mut container: Container = html! {
            div
                sx-width="calc(min(500, 30%))"
                sx-height="calc(100% - 200)"
                sx-padding-top=(20)
                sx-padding-bottom=(20)
                sx-position="absolute"
                sx-bottom=(170)
            {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);
        container.position = Some(Position::Relative);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(1600.0 * 0.3),
                    calculated_height: Some(1000.0 - 200.0 - 40.0),
                    calculated_x: Some(0.0),
                    calculated_y: Some(30.0),
                    calculated_padding_top: Some(20.0),
                    calculated_padding_bottom: Some(20.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_horizontal_and_vertical_position_from_right_for_absolute_position_with_padding()
     {
        let mut container: Container = html! {
            div
                sx-width="calc(min(500, 30%))"
                sx-height="calc(100% - 200)"
                sx-padding=(20)
                sx-position="absolute"
                sx-bottom=(170)
                sx-right=(0)
            {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);
        container.position = Some(Position::Relative);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container.clone(),
            &Container {
                children: vec![Container {
                    calculated_width: Some(1600.0f32.mul_add(0.3, -40.0)),
                    calculated_height: Some(1000.0 - 200.0 - 40.0),
                    calculated_x: Some(1120.0),
                    calculated_y: Some(30.0),
                    calculated_padding_left: Some(20.0),
                    calculated_padding_right: Some(20.0),
                    calculated_padding_top: Some(20.0),
                    calculated_padding_bottom: Some(20.0),
                    ..container.children[0].clone()
                }],
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_horizontal_and_vertical_position_from_right_for_nested_absolute_position_with_padding()
     {
        let mut container: Container = html! {
            div sx-width="100%" sx-height="100%" sx-position="relative" {
                section sx-dir="row" sx-height=("calc(100% - 140px)") {
                    aside sx-width="calc(max(240, min(280, 15%)))" {}
                    main sx-overflow-y="auto" {}
                }
                div
                    sx-width="calc(min(500, 30%))"
                    sx-height="calc(100% - 200)"
                    sx-padding=(20)
                    sx-position="absolute"
                    sx-bottom=(170)
                    sx-right=(0)
                {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        let container = container.children[0].children[1].clone();

        compare_containers(
            &container.clone(),
            &Container {
                calculated_width: Some(1600.0f32.mul_add(0.3, -40.0)),
                calculated_height: Some(1000.0 - 200.0 - 40.0),
                calculated_x: Some(1120.0),
                calculated_y: Some(30.0),
                calculated_padding_left: Some(20.0),
                calculated_padding_right: Some(20.0),
                calculated_padding_top: Some(20.0),
                calculated_padding_bottom: Some(20.0),
                ..container
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_horizontal_padding_on_sized_element_correctly() {
        let mut container: Container = html! {
            div sx-width="100%" sx-height="100%" sx-position="relative" {
                section sx-dir="row" sx-height=("calc(100% - 140)") {
                    aside sx-width="calc(max(240, min(280, 15%)))" sx-padding=(20) {}
                    main sx-overflow-y="auto" sx-flex=(1) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        let main = container.children[0].children[0].children[1].clone();

        compare_containers(
            &main.clone(),
            &Container {
                calculated_width: Some(1360.0),
                calculated_height: Some(860.0),
                calculated_x: Some(240.00002),
                calculated_y: Some(0.0),
                ..main
            },
        );

        let aside = container.children[0].children[0].children[0].clone();

        compare_containers(
            &aside.clone(),
            &Container {
                calculated_width: Some(200.00002),
                calculated_x: Some(0.0),
                calculated_y: Some(0.0),
                calculated_padding_left: Some(20.0),
                calculated_padding_right: Some(20.0),
                ..aside
            },
        );
    }

    #[test_log::test]
    fn calc_calculates_vertical_padding_on_sized_element_correctly() {
        let mut container: Container = html! {
            div sx-width="100%" sx-height="100%" sx-position="relative" {
                section sx-dir="row" sx-height=("calc(100% - 140)") {
                    aside
                        sx-justify-content=(JustifyContent::Start)
                        sx-width="calc(max(240, min(280, 15%)))"
                        sx-padding=(20)
                    {
                        div sx-justify-content=(JustifyContent::Start) {
                            div {}
                            ul sx-justify-content=(JustifyContent::Start) { li {} li {} }
                        }
                    }
                    main sx-overflow-y="auto" sx-flex=(1) {}
                }
                footer sx-height=(140) {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(1600.0);
        container.calculated_height = Some(1000.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        let main = container.children[0].children[0].children[1].clone();

        compare_containers(
            &main.clone(),
            &Container {
                calculated_width: Some(1360.0),
                calculated_height: Some(860.0),
                calculated_x: Some(240.00002),
                calculated_y: Some(0.0),
                ..main
            },
        );

        let aside = container.children[0].children[0].children[0].clone();

        compare_containers(
            &aside.clone(),
            &Container {
                calculated_height: Some(820.0),
                calculated_x: Some(0.0),
                calculated_y: Some(0.0),
                calculated_padding_top: Some(20.0),
                calculated_padding_bottom: Some(20.0),
                ..aside
            },
        );
    }

    #[test_log::test]
    fn calc_overflow_y_squash_expands_height_of_largest_child_as_much_as_possible() {
        let mut container: Container = html! {
            div {
                div sx-height=(40) {}
            }
            div {
                div sx-height=(600) {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_height: Some(40.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_height: Some(600.0),
                        ..container.children[1].clone()
                    },
                ],
                calculated_height: Some(500.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_overflow_y_expand_expands_height_when_contained_height_is_greater_than_single_unsized_div()
     {
        let mut container: Container = html! {
            div {
                div {
                    div sx-height=(600) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_height: Some(600.0),
                            ..container.children[0].children[0].children[0].clone()
                        }],
                        calculated_height: Some(600.0),
                        ..container.children[0].children[0].clone()
                    }],
                    calculated_height: Some(600.0),
                    ..container.children[0].clone()
                }],
                calculated_height: Some(500.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_overflow_y_expand_expands_height_when_contained_height_is_greater_than_two_unsized_divs()
     {
        let mut container: Container = html! {
            div {
                div {
                    div sx-height=(40) {}
                }
                div {
                    div sx-height=(600) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            calculated_height: Some(40.0),
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            calculated_height: Some(600.0),
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    calculated_height: Some(640.0),
                    ..container.children[0].clone()
                }],
                calculated_height: Some(500.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_overflow_y_auto_justify_content_start_only_takes_up_sized_height() {
        let mut container: Container = html! {
            div sx-overflow-y="auto" sx-justify-content=(JustifyContent::Start) {
                div {
                    div sx-height=(40) {}
                }
                div {
                    div sx-height=(600) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            calculated_height: Some(40.0),
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            calculated_height: Some(600.0),
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    calculated_height: Some(500.0),
                    ..container.children[0].clone()
                }],
                calculated_height: Some(500.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_fixed_top_left_border_radius() {
        let mut container: Container = html! {
            div sx-border-top-left-radius=(5) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_top_left_radius: Some(5.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_fixed_top_right_border_radius() {
        let mut container: Container = html! {
            div sx-border-top-right-radius=(5) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_top_right_radius: Some(5.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_fixed_bottom_left_border_radius() {
        let mut container: Container = html! {
            div sx-border-bottom-left-radius=(5) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_bottom_left_radius: Some(5.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_fixed_bottom_right_border_radius() {
        let mut container: Container = html! {
            div sx-border-bottom-right-radius=(5) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_bottom_right_radius: Some(5.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_percentage_top_left_border_radius() {
        let mut container: Container = html! {
            div sx-border-top-left-radius="100%" {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_top_left_radius: Some(100.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_percentage_top_right_border_radius() {
        let mut container: Container = html! {
            div sx-border-top-right-radius="100%" {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_top_right_radius: Some(100.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_percentage_bottom_left_border_radius() {
        let mut container: Container = html! {
            div sx-border-bottom-left-radius="100%" {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_bottom_left_radius: Some(100.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_percentage_bottom_right_border_radius() {
        let mut container: Container = html! {
            div sx-border-bottom-right-radius="100%" {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_border_bottom_right_radius: Some(100.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_fixed_opacity() {
        let mut container: Container = html! {
            div sx-opacity=(0.5) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_opacity: Some(0.5),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_does_calculate_percentage_opacity() {
        let mut container: Container = html! {
            div sx-opacity="100%" {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_opacity: Some(1.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_left_margin_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-left=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(50.0),
                    calculated_child_min_width: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_right_margin_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-right=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(50.0),
                    calculated_child_min_width: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_top_margin_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-top=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(0.0),
                    calculated_child_min_height: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_bottom_margin_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-bottom=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(0.0),
                    calculated_child_min_height: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_left_margin_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-left=(50.0) sx-width=(25.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(25.0),
                    calculated_child_min_width: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_right_margin_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-right=(50.0) sx-width=(25.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(25.0),
                    calculated_child_min_width: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_top_margin_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-top=(50.0) sx-height=(25.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(25.0),
                    calculated_child_min_height: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_bottom_margin_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-margin-bottom=(50.0) sx-height=(25.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(25.0),
                    calculated_child_min_height: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_left_padding_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-left=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(50.0),
                    calculated_child_min_width: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_right_padding_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-right=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(50.0),
                    calculated_child_min_width: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_top_padding_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-top=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(0.0),
                    calculated_child_min_height: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_bottom_padding_in_min_size_with_no_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-bottom=(50.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(0.0),
                    calculated_child_min_height: Some(50.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_left_padding_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-left=(50.0) sx-width=(75.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(25.0),
                    calculated_child_min_width: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_right_padding_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-right=(50.0) sx-width=(75.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_width: Some(25.0),
                    calculated_child_min_width: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_top_padding_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-top=(50.0) sx-height=(75.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(25.0),
                    calculated_child_min_height: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_includes_fixed_bottom_padding_in_min_size_with_explicit_fixed_size() {
        let mut container: Container = html! {
            div sx-padding-bottom=(50.0) sx-height=(75.0) {}
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(100.0);
        container.calculated_height = Some(500.0);
        container.justify_content = Some(JustifyContent::Start);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    calculated_height: Some(25.0),
                    calculated_child_min_height: Some(75.0),
                    ..container.children[0].clone()
                }],
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_evenly_distributes_row_width_even_when_one_child_has_a_min_width() {
        let mut container: Container = html! {
            div sx-dir="row" {
                div {}
                div {
                    div sx-width=(50) {}
                }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);
        container.justify_content = Some(JustifyContent::Start);
        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![Container {
                    children: vec![
                        Container {
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            ..container.children[0].children[0].clone()
                        },
                        Container {
                            calculated_width: Some(50.0),
                            calculated_height: Some(0.0),
                            ..container.children[0].children[1].clone()
                        },
                    ],
                    calculated_width: Some(400.0),
                    calculated_height: Some(0.0),
                    ..container.children[0].clone()
                }],
                calculated_width: Some(400.0),
                calculated_height: Some(100.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_only_takes_height_necessary_for_non_flex_container_contents() {
        let mut container: Container = html! {
            div {
                div sx-height=(10) {}
            }
            div {
                div sx-height=(15) {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(400.0),
                        calculated_height: Some(10.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(400.0),
                        calculated_height: Some(15.0),
                        ..container.children[1].clone()
                    },
                ],
                calculated_width: Some(400.0),
                calculated_height: Some(100.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_only_takes_height_necessary_for_flex_cross_axis_column_container_contents_when_align_items_is_set()
     {
        let mut container: Container = html! {
            div sx-dir=(LayoutDirection::Row) sx-align-items=(AlignItems::Center) sx-height=(50) {
                div { div { "one" } div { "two" } }
                div { "three" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("full container:\n{container}");
        container = container.children[0].clone();
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_height: Some(14.0 * 2.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_height: Some(14.0),
                        ..container.children[1].clone()
                    },
                ],
                calculated_height: Some(50.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_only_takes_height_necessary_for_flex_cross_axis_row_container_contents_when_align_items_is_set()
     {
        let mut container: Container = html! {
            div sx-align-items=(AlignItems::Center) sx-width=(150) {
                div sx-dir=(LayoutDirection::Row) { div { "one" } div { "two" } }
                div sx-dir=(LayoutDirection::Row) { "three" }
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("full container:\n{container}");
        container = container.children[0].clone();
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(14.0 * 6.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(14.0 * 5.0),
                        ..container.children[1].clone()
                    },
                ],
                calculated_width: Some(150.0),
                ..container.clone()
            },
        );
    }

    #[test_log::test]
    fn calc_direction_row_doesnt_take_full_width() {
        let mut container: Container = html! {
            div sx-width=(200) sx-dir=(LayoutDirection::Row) {
                h1 { "test" }
                div sx-width=(10) {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();

        container.calculated_width = Some(400.0);
        container.calculated_height = Some(100.0);

        CALCULATOR.calc(&mut container);
        log::trace!("full container:\n{container}");
        container = container.children[0].clone();
        log::trace!("container:\n{container}");

        compare_containers(
            &container,
            &Container {
                children: vec![
                    Container {
                        calculated_width: Some(32.0 * 4.0),
                        ..container.children[0].clone()
                    },
                    Container {
                        calculated_width: Some(10.0),
                        ..container.children[1].clone()
                    },
                ],
                calculated_width: Some(200.0),
                ..container.clone()
            },
        );
    }

    mod text {
        use super::*;

        #[test_log::test]
        fn does_calculate_text_height_properly() {
            let mut container: Container = html! {
                div { "test" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(14.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_propagate_text_height_properly() {
            let mut container: Container = html! {
                div { "test" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(14.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(14.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_preferred_width_for_nested_text() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-align-items=(AlignItems::Start) {
                    "test" span { "two" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_width: Some(14.0 * 4.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_width: Some(14.0 * 3.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_preferred_width_for_nested_text_in_dynamically_sized_child() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-align-items=(AlignItems::Center) {
                    div sx-justify-content=(JustifyContent::Center) {
                        div sx-dir=(LayoutDirection::Row) {
                            "test" span { "two" }
                        }
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![
                                Container {
                                    calculated_width: Some(14.0 * 4.0),
                                    ..container.children[0].children[0].children[0].clone()
                                },
                                Container {
                                    calculated_width: Some(14.0 * 3.0),
                                    ..container.children[0].children[0].children[1].clone()
                                },
                            ],
                            calculated_width: Some(14.0 * (4.0 + 3.0)),
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_not_expand_past_preferred_width() {
            let mut container: Container = html! {
                div sx-width=(100) { "test" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(14.0 * 4.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(100.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_wrap_long_line_of_text_to_2_lines() {
            let mut container: Container = html! {
                div sx-width=(100) { "test test" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        calculated_height: Some(14.0 * 2.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(100.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_wrap_nested_text_longer_than_container_can_fit() {
            let mut container: Container = html! {
                div sx-width=(200) {
                    span { "aoeu aoeu aoeu aoeu aoeu" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        calculated_height: Some(14.0 * 2.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(200.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_wrap_nested_text_longer_than_container_can_fit_with_align_items_center() {
            let mut container: Container = html! {
                div sx-width=(200) sx-align-items=(AlignItems::Center) {
                    span { "aoeu aoeu aoeu aoeu aoeu" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        calculated_height: Some(14.0 * 2.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(200.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_wrap_text_longer_than_nested_div_container_can_fit_with_align_items_center() {
            let mut container: Container = html! {
                div sx-width=(200) sx-align-items=(AlignItems::Center) {
                    div { "aoeu aoeu aoeu aoeu aoeu" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        calculated_height: Some(14.0 * 2.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(200.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_default_font_size() {
            let mut container: Container = html! {
                "aoeu"
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_font_size = Some(20.0);
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(20.0 * 4.0),
                        calculated_height: Some(20.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_direct_parent_fixed_font_size() {
            let mut container: Container = html! {
                div sx-font-size=(10) {
                    "aoeu"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(10.0 * 4.0),
                            calculated_height: Some(10.0),
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_direct_parent_dynamic_font_size() {
            let mut container: Container = html! {
                div sx-font-size="80%" {
                    "aoeu"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(16.0 * 4.0),
                            calculated_height: Some(16.0),
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_ascestor_fixed_font_size() {
            let mut container: Container = html! {
                div sx-font-size=(10) {
                    div { "aoeu" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![Container {
                                calculated_width: Some(10.0 * 4.0),
                                calculated_height: Some(10.0),
                                ..container.children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_use_ascestor_dynamic_font_size() {
            let mut container: Container = html! {
                div sx-font-size="80%" {
                    div { "aoeu" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            children: vec![Container {
                                calculated_width: Some(16.0 * 4.0),
                                calculated_height: Some(16.0),
                                ..container.children[0].children[0].children[0].clone()
                            }],
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn doesnt_use_sibling_fixed_font_size() {
            let mut container: Container = html! {
                div sx-font-size=(10) {}
                div { "aoeu" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        container.children[0].clone(),
                        Container {
                            children: vec![Container {
                                calculated_width: Some(20.0 * 4.0),
                                calculated_height: Some(20.0),
                                ..container.children[1].children[0].clone()
                            }],
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn doesnt_use_sibling_dynamic_font_size() {
            let mut container: Container = html! {
                div sx-font-size="80%" {}
                div { "aoeu" }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            let calculator = Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    ..Default::default()
                },
            );
            calculator.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        container.children[0].clone(),
                        Container {
                            children: vec![Container {
                                calculated_width: Some(20.0 * 4.0),
                                calculated_height: Some(20.0),
                                ..container.children[1].children[0].clone()
                            }],
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        macro_rules! test_heading {
            ($heading:tt, $font_size:ident, $margin_top:ident, $margin_bottom:ident $(,)?) => {
                paste! {
                    #[test_log::test]
                    fn [<does_use_ $heading _font_size>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    calculated_font_size: Some(30.0),
                                    ..container.children[0].clone()
                                }],
                                calculated_font_size: Some(20.0),
                                ..container.clone()
                            },
                        );
                    }

                    #[test_log::test]
                    fn [<does_use_ $heading _font_size_for_raw_child>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    children: vec![Container {
                                        calculated_font_size: Some(30.0),
                                        ..container.children[0].children[0].clone()
                                    }],
                                    calculated_font_size: Some(30.0),
                                    ..container.children[0].clone()
                                }],
                                calculated_font_size: Some(20.0),
                                ..container.clone()
                            },
                        );
                    }

                    #[test_log::test]
                    fn [<does_use_ $heading _font_size_for_nested_raw_child>]() {
                        let mut container: Container = html! {
                            $heading {
                                div {
                                    "aoeu"
                                }
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    children: vec![Container {
                                        children: vec![Container {
                                            calculated_font_size: Some(30.0),
                                            ..container.children[0].children[0].children[0].clone()
                                        }],
                                        calculated_font_size: Some(30.0),
                                        ..container.children[0].children[0].clone()
                                    }],
                                    calculated_font_size: Some(30.0),
                                    ..container.children[0].clone()
                                }],
                                calculated_font_size: Some(20.0),
                                ..container.clone()
                            },
                        );
                    }

                    #[test_log::test]
                    fn [<does_use_ $margin_top>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                $margin_top: 6.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    calculated_margin_top: Some(6.0),
                                    ..container.children[0].clone()
                                }],
                                ..container.clone()
                            },
                        );
                    }
                    #[test_log::test]
                    fn [<does_use_ $margin_bottom>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                $margin_bottom: 6.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    calculated_margin_bottom: Some(6.0),
                                    ..container.children[0].clone()
                                }],
                                ..container.clone()
                            },
                        );
                    }

                    #[test_log::test]
                    fn [<doesnt_propagate_ $margin_top _to_children>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                $margin_top: 6.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    children: vec![Container {
                                        calculated_margin_bottom: None,
                                        ..container.children[0].children[0].clone()
                                    }],
                                    calculated_margin_top: Some(6.0),
                                    ..container.children[0].clone()
                                }],
                                ..container.clone()
                            },
                        );
                    }

                    #[test_log::test]
                    fn [<doesnt_propagate_ $margin_bottom _to_children>]() {
                        let mut container: Container = html! {
                            $heading {
                                "aoeu"
                            }
                        }
                        .into_string().try_into()
                        .unwrap();

                        container.calculated_font_size = Some(20.0);
                        container.calculated_width = Some(400.0);
                        container.calculated_height = Some(100.0);

                        let calculator = Calculator::new(
                            DefaultFontMetrics,
                            CalculatorDefaults {
                                font_size: 20.0,
                                $font_size: 30.0,
                                $margin_bottom: 6.0,
                                ..Default::default()
                            },
                        );
                        calculator.calc(&mut container);
                        log::trace!("container:\n{}", container);

                        compare_containers(
                            &container,
                            &Container {
                                children: vec![Container {
                                    children: vec![Container {
                                        calculated_margin_bottom: None,
                                        ..container.children[0].children[0].clone()
                                    }],
                                    calculated_margin_bottom: Some(6.0),
                                    ..container.children[0].clone()
                                }],
                                ..container.clone()
                            },
                        );
                    }
                }
            };
        }

        test_heading!(h1, h1_font_size, h1_font_margin_top, h1_font_margin_bottom);
        test_heading!(h2, h2_font_size, h2_font_margin_top, h2_font_margin_bottom);
        test_heading!(h3, h3_font_size, h3_font_margin_top, h3_font_margin_bottom);
        test_heading!(h4, h4_font_size, h4_font_margin_top, h4_font_margin_bottom);
        test_heading!(h5, h5_font_size, h5_font_margin_top, h5_font_margin_bottom);
        test_heading!(h6, h6_font_size, h6_font_margin_top, h6_font_margin_bottom);

        #[test_log::test]
        fn heading_margins_scale_with_an_authored_font_size() {
            let mut container: Container = html! {
                h1 sx-font-size=(15) { "aoeu" }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    h1_font_size: 30.0,
                    h1_font_margin_top: 20.0,
                    h1_font_margin_bottom: 10.0,
                    ..Default::default()
                },
            )
            .calc(&mut container);

            let heading = &container.children[0];
            pretty_assertions::assert_eq!(heading.calculated_margin_top, Some(10.0));
            pretty_assertions::assert_eq!(heading.calculated_margin_bottom, Some(5.0));
        }

        #[test_log::test]
        fn lists_get_the_browser_default_margins_and_indent() {
            let mut container: Container = html! {
                ul { li { "a" } li { "b" } }
                ul sx-padding-left=(5) sx-margin-top=(2) { li { "c" } }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);

            let list = &container.children[0];
            pretty_assertions::assert_eq!(list.calculated_padding_left, Some(40.0));
            pretty_assertions::assert_eq!(list.calculated_margin_top, Some(14.0));
            pretty_assertions::assert_eq!(list.calculated_margin_bottom, Some(14.0));
            pretty_assertions::assert_eq!(list.calculated_width, Some(400.0 - 40.0));
            pretty_assertions::assert_eq!(list.children[0].calculated_x, Some(0.0));
            let authored = &container.children[1];
            pretty_assertions::assert_eq!(authored.calculated_padding_left, Some(5.0));
            pretty_assertions::assert_eq!(authored.calculated_margin_top, Some(2.0));
            pretty_assertions::assert_eq!(authored.calculated_margin_bottom, Some(14.0));
            pretty_assertions::assert_eq!(authored.calculated_y, Some(14.0 + 28.0 + 14.0));
        }

        #[test_log::test]
        fn plain_lists_drop_the_native_margins_and_indent() {
            let mut container: Container = html! {
                ul { li { "a" } }
                ol sx-padding-left=(5) { li { "b" } }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 14.0,
                    plain_lists: true,
                    ..Default::default()
                },
            )
            .calc(&mut container);

            let list = &container.children[0];
            pretty_assertions::assert_eq!(list.calculated_padding_left, None);
            pretty_assertions::assert_eq!(list.calculated_margin_top, None);
            pretty_assertions::assert_eq!(list.calculated_margin_bottom, None);
            pretty_assertions::assert_eq!(list.calculated_width, Some(400.0));
            let authored = &container.children[1];
            pretty_assertions::assert_eq!(authored.calculated_padding_left, Some(5.0));
        }

        #[test_log::test]
        fn plain_headings_look_like_the_text_around_them() {
            let mut container: Container = html! {
                h1 { "aoeu" }
                h2 sx-font-size=(15) { "aoeu" }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            Calculator::new(
                DefaultFontMetrics,
                CalculatorDefaults {
                    font_size: 20.0,
                    h1_font_size: 30.0,
                    h1_font_margin_top: 20.0,
                    h1_font_margin_bottom: 10.0,
                    plain_headings: true,
                    ..Default::default()
                },
            )
            .calc(&mut container);

            let heading = &container.children[0];
            pretty_assertions::assert_eq!(heading.calculated_font_size, Some(20.0));
            pretty_assertions::assert_eq!(heading.calculated_margin_top, None);
            pretty_assertions::assert_eq!(heading.calculated_margin_bottom, None);
            pretty_assertions::assert_eq!(container.children[1].calculated_font_size, Some(15.0));
        }
    }

    mod sizing {
        use super::*;

        /// A fixed-width box that clips its overflow keeps a flex column
        /// to its share whatever it holds: a long title is cut off rather
        /// than pushing the next columns out. One that doesn't clip still
        /// widens its column to what it holds.
        #[test_log::test]
        fn a_hidden_child_takes_no_room_in_its_parent() {
            // A description's preview and its hidden full text: the box is
            // as tall as what shows, and what follows it comes right after
            let mut container: Container = html! {
                div sx-gap=(3) sx-padding=(15) {
                    div sx-gap=(3) {
                        div sx-height=(20) {}
                        div sx-height=(20) {}
                    }
                    div sx-gap=(3) sx-hidden=(true) {
                        div sx-height=(20) {}
                        div sx-height=(20) {}
                        div sx-height=(20) {}
                    }
                }
                div sx-height=(10) {}
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(500.0);
            container.calculated_height = Some(1000.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            let size = &container.children[0];
            pretty_assertions::assert_eq!(size.calculated_height, Some(20.0 + 3.0 + 20.0));
            pretty_assertions::assert_eq!(
                container.children[1].calculated_y,
                Some(15.0 + 43.0 + 15.0)
            );
            // It's still sized for when it shows: three rows and two gaps
            pretty_assertions::assert_eq!(size.children[1].calculated_preferred_height, Some(66.0));
        }

        #[test_log::test]
        fn a_clipping_fixed_width_box_contributes_only_its_width() {
            let column = |overflow: &str| {
                let mut container: Container = html! {
                    div sx-dir="row" {
                        div sx-flex=(1) {
                            div sx-width=(100) sx-overflow-x=(overflow) {
                                div sx-width=(300) {}
                            }
                        }
                        div sx-flex=(1) {}
                        div sx-flex=(1) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();
                container.calculated_width = Some(600.0);
                container.calculated_height = Some(100.0);
                CALCULATOR.calc(&mut container);
                container.children[0].children[0].calculated_width
            };

            pretty_assertions::assert_eq!(column("hidden"), Some(200.0));
            pretty_assertions::assert_eq!(column("auto"), Some(200.0));
            assert!(
                column("expand").is_some_and(|width| width >= 300.0),
                "{:?}",
                column("expand")
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_min_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_min_width_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_min_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_min_height_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn a_percent_size_is_bounded_by_its_min_and_max() {
            let mut container: Container = html! {
                div sx-width="100%" sx-height="100%" sx-min-width="760" sx-max-height="300" {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(800.0);

            CALCULATOR.calc(&mut container);
            let child = &container.children[0];
            std::assert_eq!(child.calculated_width, Some(760.0));
            std::assert_eq!(child.calculated_height, Some(300.0));
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_min_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_min_width_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_min_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_min_height_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_max_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-max-width=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_max_width_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-max-width=(100) {
                        div sx-width=(200) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_max_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-height="100%" {
                    div sx-max-height=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_fixed_max_height_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-height="100%" {
                    div sx-max-height=(100) {
                        div sx-height=(200) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_max_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-max-width="50%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_max_width_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-max-width="50%" {
                        div sx-width=(300) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_max_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-height="100%" {
                    div sx-max-height="50%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_explicit_dynamic_max_height_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-height="100%" {
                    div sx-max-height="50%" {
                        div sx-height=(300) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_width_and_max_fixed_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) sx-max-width=(90) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_width_and_max_fixed_width_with_fixed_child_content() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) sx-max-width=(90) {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_height_and_max_fixed_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) sx-max-height=(90) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_height_and_max_fixed_height_with_fixed_child_content()
        {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) sx-max-height=(90) {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_width_and_max_fixed_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" sx-max-width=(90) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_width_and_max_fixed_width_with_fixed_child_content()
        {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" sx-max-width=(90) {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_height_and_max_fixed_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" sx-max-height=(90) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_height_and_max_fixed_height_with_fixed_child_content()
         {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" sx-max-height=(90) {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_width_and_max_dynamic_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) sx-max-width="0%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_width_and_max_dynamic_width_with_fixed_child_content()
        {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width=(100) sx-max-width="0%" {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_height_and_max_dynamic_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) sx-max-height="0%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_fixed_min_height_and_max_dynamic_height_with_fixed_child_content()
         {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height=(100) sx-max-height="0%" {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_width_and_max_dynamic_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" sx-max-width="0%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_width_and_max_dynamic_width_with_fixed_child_content()
         {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-min-width="50%" sx-max-width="0%" {
                        div sx-width=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_height_and_max_dynamic_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" sx-max-height="0%" {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_prioritize_explicit_dynamic_min_height_and_max_dynamic_height_with_fixed_child_content()
         {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) sx-height="100%" {
                    div sx-min-height="50%" sx-max-height="0%" {
                        div sx-height=(10) {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(200.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_include_margin_top_in_parent_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-margin-top=(5) sx-height=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Column;
            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_height: Some(10.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_height: Some(15.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_include_margin_bottom_in_parent_height() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Column) {
                    div sx-margin-bottom=(5) sx-height=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Column;
            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_height: Some(10.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_height: Some(15.0),
                        ..container.children[0].clone()
                    }],
                    calculated_height: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_include_margin_left_in_parent_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-margin-left=(5) sx-width=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Row;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(10.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(15.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_include_margin_right_in_parent_width() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div sx-margin-right=(5) sx-width=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Row;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(10.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(15.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn flex_child_does_take_full_width_if_flex_is_specified() {
            let mut container: Container = html! {
                div sx-width="100%" sx-dir=(LayoutDirection::Row) {
                    div sx-flex=(1) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(400.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(400.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(400.0),
                    ..container.clone()
                },
            );
        }
    }

    mod position_sticky {
        use super::*;

        #[test_log::test]
        fn does_include_size_in_parent_width() {
            let mut container: Container = html! {
                div {
                    div sx-position=(Position::Sticky) sx-width=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Row;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(100.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_include_size_in_parent_height() {
            let mut container: Container = html! {
                div {
                    div sx-position=(Position::Sticky) sx-height=(100) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Column;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(200.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_height: Some(100.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }
    }

    mod position_fixed {
        use super::*;

        fn nested_positioned_tree() -> Container {
            let positioned = |position| Container {
                position: Some(position),
                width: Some(Number::IntegerPercent(50)),
                height: Some(Number::IntegerPercent(50)),
                right: Some(Number::IntegerPercent(10)),
                bottom: Some(Number::IntegerPercent(20)),
                ..Container::default()
            };
            Container {
                calculated_width: Some(400.0),
                calculated_height: Some(200.0),
                children: vec![Container {
                    position: Some(Position::Relative),
                    width: Some(Number::Integer(120)),
                    height: Some(Number::Integer(80)),
                    children: vec![Container {
                        position: Some(Position::Relative),
                        width: Some(Number::Integer(100)),
                        height: Some(Number::Integer(60)),
                        font_size: Some(Number::Integer(22)),
                        children: vec![positioned(Position::Fixed), positioned(Position::Absolute)],
                        ..Container::default()
                    }],
                    ..Container::default()
                }],
                ..Container::default()
            }
        }

        #[test_log::test]
        fn nested_fixed_percentages_use_viewport_absolute_uses_relative_container() {
            let mut tree = nested_positioned_tree();
            CALCULATOR.calc(&mut tree);
            let children = &tree.children[0].children[0].children;
            let fixed = &children[0];
            let absolute = &children[1];
            pretty_assertions::assert_eq!(fixed.calculated_width, Some(200.0));
            pretty_assertions::assert_eq!(fixed.calculated_height, Some(100.0));
            pretty_assertions::assert_eq!(fixed.calculated_x, Some(160.0));
            pretty_assertions::assert_eq!(fixed.calculated_y, Some(60.0));
            pretty_assertions::assert_eq!(absolute.calculated_width, Some(50.0));
            pretty_assertions::assert_eq!(absolute.calculated_height, Some(30.0));
            pretty_assertions::assert_eq!(absolute.calculated_x, Some(40.0));
            pretty_assertions::assert_eq!(absolute.calculated_y, Some(18.0));
        }

        fn assign_ids(tree: &mut Container, next: &mut usize, repeated: Option<usize>) {
            tree.id = repeated.unwrap_or(*next);
            *next += 1;
            for child in &mut tree.children {
                assign_ids(child, next, repeated);
            }
        }

        fn all_ids(tree: &Container, ids: &mut Vec<usize>) {
            ids.push(tree.id);
            for child in &tree.children {
                all_ids(child, ids);
            }
        }

        #[test_log::test]
        fn duplicate_and_zero_authored_ids_do_not_change_layout() {
            let mut unique = nested_positioned_tree();
            // A text descendant exercises inherited font context, not only
            // containing-block dimensions. No IDs are rewritten by Calculator.
            unique.children[0].children[0].children[1]
                .children
                .push(Container {
                    element: Element::Text {
                        value: "ab".to_owned(),
                    },
                    ..Container::default()
                });
            let mut next = 10;
            assign_ids(&mut unique, &mut next, None);
            for repeated_id in [0, 10] {
                let mut repeated = unique.clone();
                assign_ids(&mut repeated, &mut 0, Some(repeated_id));
                let mut before = Vec::new();
                all_ids(&repeated, &mut before);
                let mut expected = unique.clone();
                let expected_changed = CALCULATOR.calc(&mut expected);
                let actual_changed = CALCULATOR.calc(&mut repeated);
                pretty_assertions::assert_eq!(actual_changed, expected_changed);
                let mut after = Vec::new();
                all_ids(&repeated, &mut after);
                pretty_assertions::assert_eq!(after, before);
                // Compare all serializable calculated outputs after normalizing
                // identities on test-only copies; authored IDs remain intact.
                assign_ids(&mut expected, &mut 0, Some(repeated_id));
                compare_containers(&repeated, &expected);
            }
        }

        #[test_log::test]
        fn sticky_flow_position_is_not_overwritten_by_fixed_positioning() {
            let mut tree = Container {
                calculated_width: Some(200.0),
                calculated_height: Some(100.0),
                children: vec![
                    Container {
                        width: Some(Number::Integer(20)),
                        height: Some(Number::Integer(25)),
                        ..Container::default()
                    },
                    Container {
                        position: Some(Position::Sticky),
                        width: Some(Number::Integer(20)),
                        height: Some(Number::Integer(15)),
                        ..Container::default()
                    },
                ],
                ..Container::default()
            };
            CALCULATOR.calc(&mut tree);
            pretty_assertions::assert_eq!(tree.children[1].calculated_y, Some(25.0));
            pretty_assertions::assert_eq!(tree.children[1].calculated_height, Some(15.0));
        }

        #[test_log::test]
        fn does_size_dynamic_width_correctly() {
            let mut container: Container = html! {
                div sx-position=(Position::Fixed) sx-width="100%" {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_width: Some(400.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_size_dynamic_height_correctly() {
            let mut container: Container = html! {
                div sx-position=(Position::Fixed) sx-height="100%" {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_height: Some(100.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_place_child_element_with_horizontal_margins_correctly() {
            let mut container: Container = html! {
                div
                    sx-position=(Position::Fixed)
                    sx-width="100%"
                    sx-height="100%"
                    sx-justify-content=(JustifyContent::Center)
                {
                    div
                        sx-flex=(1)
                        sx-margin-x="calc(20vw)"
                        sx-min-height="calc(min(90vh, 300px))"
                        sx-max-height="90vh"
                        sx-overflow-y=(LayoutOverflow::Auto)
                    {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1000.0);
            container.calculated_height = Some(500.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_x: Some(0.0),
                            // The flex item grows to fill the column but stops at its
                            // 90vh max height, so it is centered.
                            calculated_y: Some(25.0),
                            calculated_width: Some(600.0),
                            calculated_height: Some(450.0),
                            ..container.children[0].children[0].clone()
                        }],
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_size_horizontally_child_element_correctly_with_flex_1_and_direction_row_parent() {
            let mut container: Container = html! {
                div
                    sx-dir=(LayoutDirection::Row)
                    sx-position=(Position::Fixed)
                    sx-width="100%"
                    sx-align-items=(AlignItems::Center)
                    sx-justify-content=(JustifyContent::Center)
                {
                    div
                        sx-flex=(1)
                        sx-margin-x="calc(20vw)"
                        sx-overflow-y=(LayoutOverflow::Auto)
                    { "test" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(1000.0);
            container.calculated_height = Some(500.0);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        children: vec![Container {
                            calculated_width: Some(600.0),
                            ..container.children[0].children[0].clone()
                        }],
                        calculated_width: Some(1000.0),
                        ..container.children[0].clone()
                    }],
                    calculated_width: Some(1000.0),
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn calc_can_calc_fixed_positioned_element_nested_on_top_of_a_relative_element_with_left_offset()
         {
            let mut container = Container {
                children: vec![Container {
                    children: vec![
                        Container::default(),
                        Container {
                            left: Some(Number::Integer(30)),
                            position: Some(Position::Fixed),
                            ..Default::default()
                        },
                    ],
                    justify_content: Some(JustifyContent::Start),
                    ..Default::default()
                }],
                calculated_width: Some(100.0),
                calculated_height: Some(50.0),
                position: Some(Position::Relative),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![Container {
                        children: vec![
                            Container {
                                calculated_width: Some(100.0),
                                calculated_x: Some(0.0),
                                calculated_position: Some(LayoutPosition::Default),
                                ..container.children[0].children[0].clone()
                            },
                            Container {
                                calculated_width: Some(0.0),
                                calculated_height: Some(0.0),
                                calculated_x: Some(30.0),
                                calculated_y: Some(0.0),
                                position: Some(Position::Fixed),
                                ..container.children[0].children[1].clone()
                            },
                        ],
                        ..container.children[0].clone()
                    }],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_can_calc_fixed_positioned_element_on_top_of_a_relative_element_with_left_offset() {
            let mut container = Container {
                children: vec![
                    Container::default(),
                    Container {
                        left: Some(Number::Integer(30)),
                        position: Some(Position::Fixed),
                        ..Default::default()
                    },
                ],
                calculated_width: Some(100.0),
                calculated_height: Some(50.0),
                position: Some(Position::Relative),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![
                        Container {
                            calculated_width: Some(100.0),
                            calculated_x: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].clone()
                        },
                        Container {
                            left: Some(Number::Integer(30)),
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(30.0),
                            calculated_y: Some(0.0),
                            position: Some(Position::Fixed),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_can_calc_fixed_positioned_element_with_explicit_sizes() {
            let mut container = Container {
                children: vec![
                    Container::default(),
                    Container {
                        width: Some(Number::Integer(30)),
                        height: Some(Number::Integer(20)),
                        left: Some(Number::Integer(30)),
                        position: Some(Position::Fixed),
                        ..Default::default()
                    },
                ],
                calculated_width: Some(100.0),
                calculated_height: Some(50.0),
                position: Some(Position::Relative),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![
                        Container {
                            calculated_width: Some(100.0),
                            calculated_x: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_width: Some(30.0),
                            calculated_height: Some(20.0),
                            calculated_x: Some(30.0),
                            calculated_y: Some(0.0),
                            position: Some(Position::Fixed),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_can_calc_fixed_positioned_element_on_top_of_a_relative_element_doesnt_affect_fixed_position_element_location()
         {
            let mut container = Container {
                children: vec![
                    Container::default(),
                    Container {
                        children: vec![Container {
                            position: Some(Position::Fixed),
                            ..Default::default()
                        }],
                        left: Some(Number::Integer(30)),
                        position: Some(Position::Relative),
                        ..Default::default()
                    },
                ],
                calculated_width: Some(100.0),
                calculated_height: Some(50.0),
                position: Some(Position::Relative),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            };

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![
                        Container {
                            calculated_width: Some(100.0),
                            calculated_x: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].clone()
                        },
                        Container {
                            children: vec![Container {
                                calculated_width: Some(0.0),
                                calculated_x: Some(0.0),
                                position: Some(Position::Fixed),
                                ..container.children[1].children[0].clone()
                            }],
                            calculated_width: Some(100.0),
                            calculated_x: Some(0.0),
                            position: Some(Position::Relative),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container
                },
            );
        }

        #[test_log::test]
        fn calc_can_calc_fixed_positioned_element_on_top_of_a_relative_element_and_have_it_not_inherit_position_or_size()
         {
            let mut container = Container {
                children: vec![
                    Container::default(),
                    Container {
                        position: Some(Position::Fixed),
                        ..Default::default()
                    },
                ],
                calculated_width: Some(100.0),
                calculated_height: Some(50.0),
                position: Some(Position::Relative),
                justify_content: Some(JustifyContent::Start),
                ..Default::default()
            };
            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container.clone(),
                &Container {
                    children: vec![
                        Container {
                            calculated_width: Some(100.0),
                            calculated_x: Some(0.0),
                            calculated_position: Some(LayoutPosition::Default),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_width: Some(0.0),
                            calculated_height: Some(0.0),
                            calculated_x: Some(0.0),
                            calculated_y: Some(0.0),
                            position: Some(Position::Fixed),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container
                },
            );
        }
    }

    #[test_log::test]
    fn gaps_are_part_of_the_content_size() {
        let mut container: Container = html! {
            div {
                div sx-gap=(10) { div sx-height=(50) {} div sx-height=(50) {} }
                div sx-height=(5) {}
            }
        }
        .into_string()
        .try_into()
        .unwrap();
        container.calculated_width = Some(400.0);
        container.calculated_height = Some(400.0);
        CALCULATOR.calc(&mut container);
        let parent = &container.children[0];
        pretty_assertions::assert_eq!(parent.children[0].calculated_height, Some(110.0));
        pretty_assertions::assert_eq!(parent.children[1].calculated_y, Some(110.0));
        pretty_assertions::assert_eq!(parent.calculated_height, Some(115.0));
    }

    mod flex {
        use super::*;

        fn widths(markup: String, width: f32) -> Vec<f32> {
            let mut container: Container = markup.try_into().unwrap();
            container.calculated_width = Some(width);
            container.calculated_height = Some(100.0);
            CALCULATOR.calc(&mut container);
            container.children[0]
                .children
                .iter()
                .map(|child| child.calculated_width.unwrap())
                .collect()
        }

        /// An album page: a scrolling column holding a wrapping row of
        /// cards, each a 160px cover over two text lines.
        fn album_grid(cards: usize) -> Container {
            let mut container: Container = html! {
                div sx-dir="col" sx-width=(1280) sx-height=(800) sx-overflow-y="auto" {
                    div sx-dir="row" sx-overflow-x="wrap" sx-gap=(16) sx-padding=(16) {
                        @for index in 0..cards {
                            div sx-dir="col" sx-width=(160) sx-gap=(4) {
                                div sx-width=(160) sx-height=(160) {}
                                div { "Album " (index) }
                                div { "Artist " (index) }
                            }
                        }
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(1280.0);
            container.calculated_height = Some(800.0);
            CALCULATOR.calc(&mut container);
            container
        }

        #[test_log::test]
        fn wrapped_column_items_keep_their_content_height() {
            let container = album_grid(40);
            let grid = &container.children[0].children[0];
            // 160 + 4 + 14 + 4 + 14.
            let card = 196.0;
            // Seven 160px cards and six 16px gaps fit in 1280 - 32 - 16.
            for (index, child) in grid.children.iter().enumerate() {
                #[allow(clippy::cast_precision_loss)]
                let (row, col) = ((index / 7) as f32, (index % 7) as f32);
                pretty_assertions::assert_eq!(
                    (
                        child.calculated_x,
                        child.calculated_y,
                        child.calculated_height,
                    ),
                    (Some(col * 176.0), Some(row * (card + 16.0)), Some(card),),
                    "card {index}"
                );
                let heights: Vec<_> = child
                    .children
                    .iter()
                    .map(|x| (x.calculated_y, x.calculated_height))
                    .collect();
                pretty_assertions::assert_eq!(
                    heights,
                    vec![
                        (Some(0.0), Some(160.0)),
                        (Some(164.0), Some(14.0)),
                        (Some(182.0), Some(14.0)),
                    ],
                    "card {index}"
                );
            }
            // Six lines and five row gaps; the grid does not shrink to the
            // scrolling column it overflows.
            pretty_assertions::assert_eq!(
                grid.calculated_height,
                Some(5.0f32.mul_add(16.0, 6.0 * card))
            );
        }

        #[test_log::test]
        fn text_items_do_not_shrink_below_their_lines() {
            let mut container: Container = html! {
                div sx-dir="col" sx-height=(100) {
                    div sx-height=(160) {}
                    div { "Title" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(200.0);
            container.calculated_height = Some(400.0);
            CALCULATOR.calc(&mut container);
            let text = &container.children[0].children[1];
            pretty_assertions::assert_eq!(text.calculated_height, Some(14.0));
        }

        #[test_log::test]
        fn grow_factors_split_free_space_by_ratio() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-flex=(1) {}
                        div sx-flex=(3) {}
                    }
                }
                .into_string(),
                400.0,
            );
            pretty_assertions::assert_eq!(widths, vec![100.0, 300.0]);
        }

        #[test_log::test]
        fn basis_is_the_starting_size_before_growing() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-flex="1 1 100" {}
                        div sx-flex="1 1 0" {}
                    }
                }
                .into_string(),
                400.0,
            );
            pretty_assertions::assert_eq!(widths, vec![250.0, 150.0]);
        }

        #[test_log::test]
        fn basis_is_a_border_box_size() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-flex="0 1 100" sx-padding-x=(10) {}
                        div sx-flex="1 1 0" {}
                    }
                }
                .into_string(),
                400.0,
            );
            pretty_assertions::assert_eq!(widths, vec![80.0, 300.0]);
        }

        #[test_log::test]
        fn growing_stops_at_max_size_and_the_rest_goes_to_siblings() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-flex=(1) sx-max-width=(50) {}
                        div sx-flex=(1) {}
                    }
                }
                .into_string(),
                400.0,
            );
            pretty_assertions::assert_eq!(widths, vec![50.0, 350.0]);
        }

        #[test_log::test]
        fn items_without_flex_keep_their_size_when_there_is_room() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-width=(100) {}
                        div sx-width=(50) {}
                    }
                }
                .into_string(),
                400.0,
            );
            pretty_assertions::assert_eq!(widths, vec![100.0, 50.0]);
        }

        #[test_log::test]
        fn overflowing_items_shrink_in_proportion_to_their_size() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-width=(200) {}
                        div sx-width=(400) {}
                    }
                }
                .into_string(),
                300.0,
            );
            pretty_assertions::assert_eq!(widths, vec![100.0, 200.0]);
        }

        #[test_log::test]
        fn shrinking_stops_at_the_min_content_width() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-width=(300) { "aaaa" }
                        div sx-width=(300) {}
                    }
                }
                .into_string(),
                100.0,
            );
            pretty_assertions::assert_eq!(widths, vec![56.0, 44.0]);
        }

        #[test_log::test]
        fn a_dropdown_too_wide_for_its_column_overflows_it_rather_than_widening_it() {
            // A dropdown whose widest option doesn't fit the window, as in a
            // music service's settings on a phone: the column, and the text
            // beside the dropdown, keep the window's width, as in CSS.
            let mut container: Container = html! {
                div sx-height=(600) sx-overflow-y="auto" {
                    div sx-padding=(20) {
                        div { "Some text that wraps across the column" }
                        div {}
                    }
                }
            }
            .into_string()
            .try_into()
            .unwrap();
            let option = Container {
                element: Element::Option {
                    value: Some("long".into()),
                    disabled: None,
                },
                hidden: Some(true),
                children: vec![Container {
                    element: Element::Text {
                        value: "An option far too long for a phone's window to show on one line"
                            .into(),
                    },
                    ..Default::default()
                }],
                ..Default::default()
            };
            container.children[0].children[0].children[1] = Container {
                element: Element::Select {
                    name: Some("choice".into()),
                    selected: None,
                    multiple: None,
                    disabled: None,
                    autofocus: None,
                },
                children: vec![option],
                ..Default::default()
            };
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(600.0);
            CALCULATOR.calc(&mut container);
            let column = &container.children[0].children[0];
            pretty_assertions::assert_eq!(
                (column.calculated_width, column.children[0].calculated_width),
                (Some(360.0), Some(360.0))
            );
        }

        #[test_log::test]
        fn a_child_too_wide_for_its_column_overflows_it_rather_than_widening_it() {
            // A dropdown whose widest option doesn't fit the window: as in CSS,
            // it overflows the page's column; the column (and the text beside
            // it) keeps the window's width.
            let widths = widths(
                html! {
                    div sx-height=(600) sx-overflow-y="auto" {
                        div sx-padding=(20) {
                            div { "Some text that wraps across the column" }
                            div sx-min-width=(500) {}
                        }
                    }
                }
                .into_string(),
                400.0,
            );
            // The text wraps in the column's content width.
            pretty_assertions::assert_eq!(widths[..1], [360.0]);
        }

        #[test_log::test]
        fn wrapping_text_shrinks_to_leave_room_for_its_siblings() {
            // A long label beside a button, as in a settings row: the label
            // wraps in what's left of the row, as in CSS, rather than taking
            // the whole row and pushing the button out of it.
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-gap=(10) {
                        div { "Show all of this computer's audio outputs, including aliases" }
                        button sx-padding-x=(10) { "Off" }
                    }
                }
                .into_string(),
                400.0,
            );
            // The button keeps its text and padding (its min-content width);
            // the label takes the rest of the row.
            let [label, button] = widths[..] else {
                panic!("two items: {widths:?}");
            };
            assert!(
                button >= 20.0,
                "the button shrank below its content: {widths:?}"
            );
            assert!(
                label + 10.0 + button <= 400.01,
                "the row doesn't fit: {widths:?}"
            );
        }

        /// The (width, height) of the image child of `markup`'s root, laid
        /// out with a 200×100 natural size.
        fn image_size(markup: String, natural: Option<(f32, f32)>) -> (f32, f32) {
            let mut container: Container = markup.try_into().unwrap();
            container.children[0].children[0].intrinsic_size = natural;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(400.0);
            CALCULATOR.calc(&mut container);
            let image = &container.children[0].children[0];
            (
                image.calculated_width.unwrap(),
                image.calculated_height.unwrap(),
            )
        }

        #[test_log::test]
        fn images_take_a_missing_dimension_from_their_aspect_ratio() {
            let natural = Some((200.0, 100.0));
            let size = |markup: maud::Markup| image_size(markup.into_string(), natural);
            // One authored dimension: the other keeps the aspect ratio.
            pretty_assertions::assert_eq!(
                size(html! { div { img src="/a.png" sx-width=(100); } }),
                (100.0, 50.0)
            );
            pretty_assertions::assert_eq!(
                size(html! { div { img src="/a.png" sx-height=(50); } }),
                (100.0, 50.0)
            );
            // None: the natural size, not stretched across a block column.
            pretty_assertions::assert_eq!(
                size(html! { div { img src="/a.png"; } }),
                (200.0, 100.0)
            );
            // A stretched flex item takes its height from the stretched width.
            pretty_assertions::assert_eq!(
                size(
                    html! { div sx-justify-content=(JustifyContent::Start) { img src="/a.png"; } }
                ),
                (400.0, 200.0)
            );
            // Both authored: the box is as authored (object-fit draws into it).
            pretty_assertions::assert_eq!(
                size(html! { div { img src="/a.png" sx-width=(30) sx-height=(30); } }),
                (30.0, 30.0)
            );
            // Until the image is decoded nothing is known.
            pretty_assertions::assert_eq!(
                image_size(
                    html! { div { img src="/a.png" sx-width=(100); } }.into_string(),
                    None
                ),
                (100.0, 0.0)
            );
        }

        #[test_log::test]
        fn wrapping_columns_share_the_width_like_flex_lines() {
            let wrap = row_text(
                html! {
                    div sx-height=(50) sx-overflow-y=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                        div sx-height=(50) {}
                        div sx-height=(50) {}
                    }
                }
                .into_string(),
            );
            let geometry: Vec<_> = wrap
                .children
                .iter()
                .map(|child| (child.calculated_x, child.calculated_width))
                .collect();
            pretty_assertions::assert_eq!(
                geometry,
                vec![(Some(0.0), Some(195.0)), (Some(205.0), Some(195.0))]
            );
        }

        #[test_log::test]
        fn wrapping_columns_align_sized_items_inside_their_column() {
            let wrap = row_text(
                html! {
                    div
                        sx-height=(50)
                        sx-overflow-y=(LayoutOverflow::Wrap { grid: false })
                        sx-gap=(10)
                        sx-align-items=(AlignItems::Center)
                    {
                        div sx-width=(40) sx-height=(50) {}
                        div sx-width=(40) sx-height=(50) {}
                    }
                }
                .into_string(),
            );
            let x: Vec<_> = wrap
                .children
                .iter()
                .map(|child| child.calculated_x)
                .collect();
            pretty_assertions::assert_eq!(x, vec![Some(77.5), Some(282.5)]);
        }

        #[test_log::test]
        fn wrapping_columns_widen_their_container_for_each_column() {
            let row = row_text(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-height=(50) sx-overflow-y=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                            div sx-width=(40) sx-height=(50) {}
                            div sx-width=(40) sx-height=(50) {}
                            div sx-width=(40) sx-height=(50) {}
                        }
                    }
                }
                .into_string(),
            );
            let wrap = &row.children[0];
            pretty_assertions::assert_eq!(wrap.calculated_width, Some(140.0));
            let x: Vec<_> = wrap
                .children
                .iter()
                .map(|child| child.calculated_x)
                .collect();
            pretty_assertions::assert_eq!(x, vec![Some(0.0), Some(50.0), Some(100.0)]);
        }

        fn row_text(markup: String) -> Container {
            let mut container: Container = markup.try_into().unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(400.0);
            CALCULATOR.calc(&mut container);
            container.children.remove(0)
        }

        #[test_log::test]
        fn text_items_shrink_with_their_siblings_and_wrap_at_their_width() {
            let row = row_text(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-width=(100) {
                        "aaaa bbbb cccc"
                        div sx-width=(60) {}
                    }
                }
                .into_string(),
            );
            let text = &row.children[0];
            // 256 into 100: each item gives up 156 in proportion to its size.
            pretty_assertions::assert_eq!(text.calculated_width, Some(76.5625));
            pretty_assertions::assert_eq!(text.calculated_text_wrap_width, Some(76.5625));
            pretty_assertions::assert_eq!(text.calculated_height, Some(42.0));
            pretty_assertions::assert_eq!(row.children[1].calculated_width, Some(23.4375));
            pretty_assertions::assert_eq!(row.children[1].calculated_x, Some(76.5625));
        }

        #[test_log::test]
        fn overflow_wrap_anywhere_lets_text_items_shrink_below_their_longest_word() {
            let widths = |overflow_wrap: Option<crate::models::OverflowWrap>| {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) sx-width=(100) {
                        "aaaa bbbb"
                        div sx-width=(126) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();
                container.children[0].overflow_wrap = overflow_wrap;
                container.calculated_width = Some(400.0);
                container.calculated_height = Some(400.0);
                CALCULATOR.calc(&mut container);
                let row = &container.children[0];
                (
                    row.children[0].calculated_width,
                    row.children[0].calculated_text_wrap_width,
                    row.children[1].calculated_width,
                )
            };
            // Normal and break-word keep the longest word (56) whole.
            for overflow_wrap in [
                None,
                Some(crate::models::OverflowWrap::Normal),
                Some(crate::models::OverflowWrap::BreakWord),
            ] {
                pretty_assertions::assert_eq!(
                    widths(overflow_wrap),
                    (Some(56.0), Some(56.0), Some(44.0))
                );
            }
            // Anywhere breaks between any two characters: its minimum is one
            // character, so both items shrink in proportion.
            pretty_assertions::assert_eq!(
                widths(Some(crate::models::OverflowWrap::Anywhere)),
                (Some(50.0), Some(50.0), Some(50.0))
            );
        }

        #[test_log::test]
        fn text_items_shrink_no_further_than_their_longest_word() {
            let row = row_text(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-width=(100) {
                        "aaaa bbbb"
                        div sx-width=(300) {}
                    }
                }
                .into_string(),
            );
            let text = &row.children[0];
            pretty_assertions::assert_eq!(text.calculated_width, Some(56.0));
            pretty_assertions::assert_eq!(text.calculated_text_wrap_width, Some(56.0));
            pretty_assertions::assert_eq!(text.calculated_height, Some(42.0));
            pretty_assertions::assert_eq!(row.children[1].calculated_width, Some(44.0));
        }

        #[test_log::test]
        fn text_in_a_growing_item_wraps_at_the_width_flex_gives_it() {
            // Like a play queue track: a cover, the title and artist in a
            // `flex: 1` column, and an icon, in a row narrower than the title.
            let row = row_text(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-width=(200) sx-gap=(10) {
                        div sx-width=(30) sx-height=(30) {}
                        div sx-flex=(1) {
                            a href="/" { "aaaa bbbb cccc dddd" }
                            a href="/" { "eeee" }
                        }
                        div sx-width=(20) sx-height=(20) {}
                    }
                }
                .into_string(),
            );
            let item = &row.children[1];
            // 200 - 30 - 20 - two 10px gaps
            pretty_assertions::assert_eq!(item.calculated_width, Some(130.0));
            pretty_assertions::assert_eq!(item.calculated_x, Some(40.0));
            pretty_assertions::assert_eq!(row.children[2].calculated_x, Some(180.0));
            let title = &item.children[0];
            pretty_assertions::assert_eq!(title.calculated_width, Some(130.0));
            let text = &title.children[0];
            assert!(
                text.calculated_width.is_some_and(|x| x <= 130.0),
                "{:?}",
                text.calculated_width
            );
            assert!(
                text.calculated_height.is_some_and(|x| x > 14.0),
                "{:?}",
                text.calculated_height
            );
            pretty_assertions::assert_eq!(item.children[1].calculated_y, title.calculated_height);
        }

        #[test_log::test]
        fn each_line_of_a_wrapping_row_resolves_on_its_own() {
            // The first item takes the first line alone and shrinks to it, no
            // further than its content; the next two share the second line.
            let row = row_text(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-width=(100) sx-overflow-x="wrap" sx-gap=(10) {
                        div sx-width=(150) sx-height=(10) {}
                        div sx-width=(40) sx-height=(10) {}
                        div sx-width=(40) sx-height=(10) {}
                        div sx-width=(150) sx-height=(10) { div sx-width=(120) {} }
                    }
                }
                .into_string(),
            );
            let boxes: Vec<_> = row
                .children
                .iter()
                .map(|x| (x.calculated_x, x.calculated_y, x.calculated_width))
                .collect();
            pretty_assertions::assert_eq!(
                boxes,
                vec![
                    (Some(0.0), Some(0.0), Some(100.0)),
                    (Some(0.0), Some(20.0), Some(40.0)),
                    (Some(50.0), Some(20.0), Some(40.0)),
                    (Some(0.0), Some(40.0), Some(120.0)),
                ]
            );
        }

        #[test_log::test]
        fn lines_of_a_wrapping_row_share_its_free_height() {
            // `align-content: normal` stretches the lines (css-flexbox-1
            // §9.4): two 20px lines and a 10px gap leave 50 of 100, so each
            // line is 45 tall. Fixed-height items stay at their line's start;
            // centered ones center in it.
            let positions = |align: Option<&str>| {
                let row = row_text(
                    html! {
                        div
                            sx-dir=(LayoutDirection::Row)
                            sx-width=(100)
                            sx-height=(100)
                            sx-overflow-x="wrap"
                            sx-gap=(10)
                            sx-align-items=[align]
                        {
                            @for _ in 0..3 {
                                div sx-width=(40) sx-height=(20) {}
                            }
                        }
                    }
                    .into_string(),
                );
                row.children
                    .iter()
                    .map(|x| (x.calculated_x, x.calculated_y))
                    .collect::<Vec<_>>()
            };
            pretty_assertions::assert_eq!(
                positions(None),
                vec![
                    (Some(0.0), Some(0.0)),
                    (Some(50.0), Some(0.0)),
                    (Some(0.0), Some(55.0)),
                ]
            );
            pretty_assertions::assert_eq!(
                positions(Some("center")),
                vec![
                    (Some(0.0), Some(12.5)),
                    (Some(50.0), Some(12.5)),
                    (Some(0.0), Some(67.5)),
                ]
            );
        }

        #[test_log::test]
        fn unsized_grid_items_fill_their_column() {
            // Like the home page's empty shelf message: a grid of 100px
            // columns stretches an item without a width to its column, and
            // its text wraps there. A sized item keeps its width.
            let row = row_text(
                html! {
                    div
                        sx-dir=(LayoutDirection::Row)
                        sx-width=(300)
                        sx-overflow-x="wrap-grid"
                        sx-grid-cell-size=(100)
                        sx-gap=(10)
                    {
                        div { "aaaa bbbb cccc" }
                        div sx-width=(60) sx-height=(10) {}
                    }
                }
                .into_string(),
            );
            let (message, sized) = (&row.children[0], &row.children[1]);
            pretty_assertions::assert_eq!(message.calculated_width, Some(100.0));
            let text = &message.children[0];
            assert!(text.calculated_width.is_some_and(|x| x <= 100.0));
            pretty_assertions::assert_eq!(message.calculated_height, text.calculated_height);
            assert!(text.calculated_height.is_some_and(|x| x > 14.0));
            pretty_assertions::assert_eq!(sized.calculated_width, Some(60.0));
            pretty_assertions::assert_eq!(sized.calculated_x, Some(110.0));
        }

        #[test_log::test]
        fn space_evenly_spreads_what_the_column_gaps_leave() {
            // Like the artists grid: three 200px columns and two 15px gaps
            // leave 70 of 700, a quarter of it at each edge and in each gap.
            let row = row_text(
                html! {
                    div
                        sx-dir=(LayoutDirection::Row)
                        sx-width=(700)
                        sx-overflow-x="wrap-grid"
                        sx-grid-cell-size=(200)
                        sx-justify-content="space-evenly"
                        sx-gap=(15)
                    {
                        @for _ in 0..3 {
                            div sx-width=(200) sx-height=(10) {}
                        }
                    }
                }
                .into_string(),
            );
            let x: Vec<_> = row.children.iter().map(|x| x.calculated_x).collect();
            pretty_assertions::assert_eq!(x, vec![Some(17.5), Some(250.0), Some(482.5)]);
        }

        #[test_log::test]
        fn a_clipped_line_that_never_wraps_keeps_its_inline_items_on_it() {
            // Like the browser: overflow doesn't change inline layout, and
            // `white-space: pre` keeps the text and the link on one line,
            // clipped where it's too long.
            let row = row_text(
                html! {
                    div sx-width=(60) sx-overflow-x="hidden" sx-white-space="preserve" {
                        "aa "
                        a href="/" { "bbbb cccc" }
                    }
                }
                .into_string(),
            );
            let (text, link) = (&row.children[0], &row.children[1]);
            pretty_assertions::assert_eq!(row.calculated_line_boxes, true);
            pretty_assertions::assert_eq!(link.calculated_y, text.calculated_y);
            assert!(
                link.calculated_x.unwrap() > 0.0,
                "beside the text: {:?}",
                link.calculated_x
            );
        }

        #[test_log::test]
        fn line_boxes_do_not_stretch() {
            // A block of inline content is not a flex container: its lines
            // keep their height however tall the block is.
            let row = row_text(
                html! {
                    div sx-width=(30) sx-height=(100) {
                        a href="/" { "aa" }
                        a href="/" { "bb" }
                    }
                }
                .into_string(),
            );
            pretty_assertions::assert_eq!(row.children[1].calculated_y, Some(14.0));
        }

        #[test_log::test]
        fn an_inline_box_wider_than_its_line_wraps_its_text() {
            // A block of two anchors lays them out in line boxes; the long one
            // takes a line of its own and its text wraps in it.
            let row = row_text(
                html! {
                    div sx-width=(100) {
                        a href="/" { "aaaa bbbb cccc" }
                        a href="/" { "dd" }
                    }
                }
                .into_string(),
            );
            let (long, short) = (&row.children[0], &row.children[1]);
            pretty_assertions::assert_eq!(
                (long.calculated_y, long.calculated_width),
                (Some(0.0), Some(100.0))
            );
            let text = &long.children[0];
            assert!(text.calculated_height.is_some_and(|x| x > 14.0));
            pretty_assertions::assert_eq!(long.calculated_height, text.calculated_height);
            pretty_assertions::assert_eq!(short.calculated_y, long.calculated_height);
        }

        #[test_log::test]
        fn zero_shrink_keeps_the_basis() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-flex="0 0 200" {}
                        div sx-width=(300) {}
                    }
                }
                .into_string(),
                300.0,
            );
            pretty_assertions::assert_eq!(widths, vec![200.0, 100.0]);
        }

        #[test_log::test]
        fn gaps_take_space_from_flexible_items() {
            let widths = widths(
                html! {
                    div sx-dir=(LayoutDirection::Row) sx-gap=(20) {
                        div sx-flex=(1) {}
                        div sx-flex=(1) {}
                    }
                }
                .into_string(),
                420.0,
            );
            pretty_assertions::assert_eq!(widths, vec![200.0, 200.0]);
        }

        #[test_log::test]
        fn column_flex_items_grow_by_ratio() {
            let mut container: Container = html! {
                div sx-height=(300) sx-justify-content=(JustifyContent::Start) {
                    div sx-flex=(2) {}
                    div sx-flex=(1) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);
            CALCULATOR.calc(&mut container);
            let parent = &container.children[0];
            pretty_assertions::assert_eq!(parent.children[0].calculated_height, Some(200.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_height, Some(100.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_y, Some(200.0));
        }
    }

    mod translate {
        use super::*;

        #[test_log::test]
        fn translation_is_resolved_against_the_border_box_without_moving_layout() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) {
                    div
                        sx-width=(100)
                        sx-height=(40)
                        sx-padding-x=(10)
                        sx-translate-x="50%"
                        sx-translate-y=(-5)
                    {}
                    div sx-width=(20) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);
            CALCULATOR.calc(&mut container);
            let row = &container.children[0];
            pretty_assertions::assert_eq!(row.children[0].calculated_translate_x, Some(50.0));
            pretty_assertions::assert_eq!(row.children[0].calculated_translate_y, Some(-5.0));
            pretty_assertions::assert_eq!(row.children[0].calculated_x, Some(0.0));
            pretty_assertions::assert_eq!(row.children[1].calculated_x, Some(100.0));
            pretty_assertions::assert_eq!(row.children[1].calculated_translate_x, None);
        }

        #[test_log::test]
        fn removing_a_translation_clears_it() {
            let mut container: Container = html! {
                div sx-translate-x=(10) {}
            }
            .into_string()
            .try_into()
            .unwrap();
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);
            CALCULATOR.calc(&mut container);
            pretty_assertions::assert_eq!(container.children[0].calculated_translate_x, Some(10.0));
            container.children[0].translate_x = None;
            CALCULATOR.calc(&mut container);
            pretty_assertions::assert_eq!(container.children[0].calculated_translate_x, None);
        }
    }

    mod borders {
        use super::*;

        fn calc(markup: String, width: f32, height: f32) -> Container {
            let mut container: Container = markup.try_into().unwrap();
            container.calculated_width = Some(width);
            container.calculated_height = Some(height);
            CALCULATOR.calc(&mut container);
            container
        }

        #[test_log::test]
        fn fixed_size_is_a_border_box_that_contains_padding_and_borders() {
            let container = calc(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div
                            sx-width=(100)
                            sx-height=(50)
                            sx-padding=(10)
                            sx-border-x="5, #000"
                            sx-border-y="3, #000"
                        {}
                        div sx-width=(20) {}
                    }
                }
                .into_string(),
                400.0,
                100.0,
            );
            let boxed = &container.children[0].children[0];
            pretty_assertions::assert_eq!(boxed.calculated_width, Some(70.0));
            pretty_assertions::assert_eq!(boxed.calculated_height, Some(24.0));
            pretty_assertions::assert_eq!(boxed.border_x(), Some(10.0));
            pretty_assertions::assert_eq!(boxed.border_y(), Some(6.0));
            pretty_assertions::assert_eq!(boxed.border_box_calculated_width(), Some(100.0));
            pretty_assertions::assert_eq!(boxed.border_box_calculated_height(), Some(50.0));
            pretty_assertions::assert_eq!(boxed.bounding_calculated_width(), Some(100.0));
            pretty_assertions::assert_eq!(
                container.children[0].children[1].calculated_x,
                Some(100.0)
            );
        }

        #[test_log::test]
        fn borders_grow_content_sized_boxes_and_push_siblings() {
            let container = calc(
                html! {
                    div {
                        div sx-border-y="2, #000" { div sx-height=(20) {} }
                        div sx-height=(10) {}
                    }
                }
                .into_string(),
                400.0,
                100.0,
            );
            let parent = &container.children[0];
            pretty_assertions::assert_eq!(parent.children[0].calculated_height, Some(20.0));
            pretty_assertions::assert_eq!(
                parent.children[0].bounding_calculated_height(),
                Some(24.0)
            );
            pretty_assertions::assert_eq!(parent.children[1].calculated_y, Some(24.0));
        }

        #[test_log::test]
        fn percentage_and_stretched_sizes_leave_room_for_borders() {
            let container = calc(
                html! {
                    div sx-width=(200) {
                        div sx-width="50%" sx-border-x="4, #000" {}
                        div sx-border-left="3, #000" {}
                    }
                }
                .into_string(),
                400.0,
                100.0,
            );
            let parent = &container.children[0];
            pretty_assertions::assert_eq!(parent.children[0].calculated_width, Some(92.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_width, Some(197.0));
        }

        #[test_log::test]
        fn min_and_max_sizes_are_border_box_sizes() {
            let container = calc(
                html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div sx-min-width=(50) sx-padding-x=(10) {}
                        div sx-width=(300) sx-max-width=(60) sx-border-x="5, #000" {}
                    }
                }
                .into_string(),
                400.0,
                100.0,
            );
            let parent = &container.children[0];
            pretty_assertions::assert_eq!(parent.children[0].calculated_width, Some(30.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_width, Some(50.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_x, Some(50.0));
        }

        #[test_log::test]
        fn table_cell_borders_sit_inside_the_column_track() {
            let container = calc(
                html! {
                    table sx-width=(200) {
                        tr {
                            td sx-border-x="2, #000" { "a" }
                            td { "b" }
                        }
                    }
                }
                .into_string(),
                400.0,
                100.0,
            );
            let row = &container.children[0].children[0];
            pretty_assertions::assert_eq!(row.children[0].calculated_width, Some(98.0));
            pretty_assertions::assert_eq!(row.children[1].calculated_x, Some(102.0));
        }
    }

    mod positioning {
        use hyperchad_transformer_models::{AlignItems, TextAlign, Visibility};

        use super::*;

        #[test_log::test]
        fn does_center_child_correctly() {
            let mut container: Container = html! {
                div
                    sx-width=(100)
                    sx-height=(50)
                    sx-justify-content=(JustifyContent::Center)
                    sx-align-items=(AlignItems::Center)
                {
                    div sx-width=(20) sx-height=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_x: Some(40.0),
                        calculated_y: Some(20.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_center_raw_content_vertically_correctly() {
            let mut container: Container = html! {
                div
                    sx-width=(100)
                    sx-height=(50)
                    sx-justify-content=(JustifyContent::Center)
                {
                    "test"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_y: Some(18.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn positions_visibility_hidden_children_like_visible_ones() {
            // `visibility: hidden` hides paint only; the box keeps its place in
            // the flow, as in CSS (and the HTML renderer).
            let mut container: Container = html! {
                div sx-width=(100) sx-height=(50) {
                    div sx-visibility=(Visibility::Hidden) sx-height=(20) {}
                    "test"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_y: Some(0.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_y: Some(20.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_center_child_correctly_with_dir_row_and_multiple_children() {
            let mut container: Container = html! {
                div
                    sx-dir=(LayoutDirection::Row)
                    sx-width=(100)
                    sx-height=(50)
                    sx-justify-content=(JustifyContent::Center)
                    sx-align-items=(AlignItems::Center)
                {
                    div sx-width=(20) sx-height=(10) {}
                    div sx-width=(20) sx-height=(10) {}
                    div sx-width=(20) sx-height=(10) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_x: Some(20.0),
                            calculated_y: Some(20.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_x: Some(40.0),
                            calculated_y: Some(20.0),
                            ..container.children[1].clone()
                        },
                        Container {
                            calculated_x: Some(60.0),
                            calculated_y: Some(20.0),
                            ..container.children[2].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_center_row_text_when_text_align_is_center() {
            let mut container: Container = html! {
                div
                    sx-width=(100)
                    sx-height=(50)
                    sx-text-align=(TextAlign::Center)
                {
                    "test"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_x: Some(22.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn text_align_does_not_move_the_text_item_of_a_flex_row() {
            let mut container: Container = html! {
                div
                    sx-dir=(LayoutDirection::Row)
                    sx-width=(100)
                    sx-height=(50)
                    sx-text-align=(TextAlign::Center)
                {
                    "test"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![Container {
                        calculated_x: Some(0.0),
                        ..container.children[0].clone()
                    }],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn text_align_justify_lays_out_text_at_the_start_without_panicking() {
            let mut container: Container = html! {
                div
                    sx-width=(100)
                    sx-height=(50)
                    sx-text-align=(TextAlign::Justify)
                {
                    "test test test"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            let text = &container.children[0].children[0];

            pretty_assertions::assert_eq!(text.calculated_x, Some(0.0));
            pretty_assertions::assert_eq!(text.calculated_width, Some(100.0));
            pretty_assertions::assert_eq!(text.calculated_text_wrap_width, Some(100.0));
        }

        #[test_log::test]
        fn text_align_center_does_not_move_mixed_flex_row_items() {
            let mut container: Container = html! {
                div
                    sx-dir=(LayoutDirection::Row)
                    sx-width=(100)
                    sx-height=(50)
                    sx-text-align=(TextAlign::Center)
                {
                    "ab"
                    a href="/" { "cd" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            let parent = &container.children[0];

            // `display: flex`: each item is blockified and keeps its place.
            pretty_assertions::assert_eq!(parent.children[0].calculated_x, Some(0.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_x, Some(28.0));
        }

        #[test_log::test]
        fn text_align_end_does_not_move_flex_row_items_with_gaps() {
            let mut container: Container = html! {
                div
                    sx-dir=(LayoutDirection::Row)
                    sx-width=(100)
                    sx-height=(50)
                    sx-gap=(10)
                    sx-text-align=(TextAlign::End)
                {
                    span { "ab" }
                    a href="/" { "cd" }
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            let parent = &container.children[0];

            pretty_assertions::assert_eq!(parent.children[0].calculated_x, Some(0.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_x, Some(38.0));
        }

        #[test_log::test]
        fn text_align_center_centers_each_line_of_mixed_inline_column_content() {
            let mut container: Container = html! {
                div sx-width=(100) sx-height=(50) sx-text-align=(TextAlign::Center) {
                    "ab"
                    span sx-width=(40) { "gh" }
                    "cdef"
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            let parent = &container.children[0];

            // Inline content shares line boxes: "ab" and the span fill the
            // first line (68 of 100), "cdef" wraps onto the second.
            pretty_assertions::assert_eq!(parent.children[0].calculated_x, Some(16.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_x, Some(44.0));
            pretty_assertions::assert_eq!(parent.children[2].calculated_x, Some(22.0));
            pretty_assertions::assert_eq!(parent.children[2].calculated_y, Some(14.0));
        }

        #[test_log::test]
        fn text_align_moves_inline_lines_but_not_block_children() {
            let mut container: Container = html! {
                div sx-width=(100) sx-height=(50) sx-text-align=(TextAlign::Center) {
                    "ab"
                    div sx-width=(40) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            let parent = &container.children[0];

            pretty_assertions::assert_eq!(parent.children[0].calculated_x, Some(36.0));
            pretty_assertions::assert_eq!(parent.children[1].calculated_x, Some(0.0));
        }

        #[test_log::test]
        fn does_center_vertical_row_children() {
            let mut container: Container = html! {
                div sx-dir=(LayoutDirection::Row) sx-width=(100) sx-height=(100) sx-align-items=(AlignItems::Center) {
                    div sx-height=(70) {}
                    div sx-height=(48) {}
                }
            }
            .into_string().try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_y: Some(15.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_y: Some(26.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_center_horizontal_column_children() {
            let mut container: Container = html! {
                div sx-width=(100) sx-height=(100) sx-align-items=(AlignItems::Center) {
                    div sx-width=(70) {}
                    div sx-width=(48) {}
                }
            }
            .into_string()
            .try_into()
            .unwrap();

            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);

            CALCULATOR.calc(&mut container);
            log::trace!("full container:\n{container}");
            container = container.children[0].clone();
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_x: Some(15.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_x: Some(26.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_column_gap_for_non_wrapping_div() {
            let mut container: Container = html! {
                div sx-width=(20) {}
                div sx-width=(30) {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Row;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);
            container.column_gap = Some(Number::Integer(5));

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_x: Some(0.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_x: Some(20.0 + 5.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_column_gap_for_non_wrapping_div_and_centers_properly() {
            let mut container: Container = html! {
                div sx-width=(20) {}
                div sx-width=(30) {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Row;
            container.calculated_width = Some(400.0);
            container.calculated_height = Some(100.0);
            container.column_gap = Some(Number::Integer(5));
            container.justify_content = Some(JustifyContent::Center);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_x: Some(400.0 / 2.0 - (20.0 + 30.0 + 5.0) / 2.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_x: Some(
                                400.0 / 2.0 - (20.0 + 30.0 + 5.0) / 2.0 + 20.0 + 5.0,
                            ),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_row_gap_for_non_wrapping_div() {
            let mut container: Container = html! {
                div sx-height=(20) {}
                div sx-height=(30) {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Column;
            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);
            container.row_gap = Some(Number::Integer(5));

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_y: Some(0.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_y: Some(20.0 + 5.0),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[test_log::test]
        fn does_take_into_account_row_gap_for_non_wrapping_div_and_centers_properly() {
            let mut container: Container = html! {
                div sx-height=(20) {}
                div sx-height=(30) {}
            }
            .into_string()
            .try_into()
            .unwrap();

            container.direction = LayoutDirection::Column;
            container.calculated_width = Some(100.0);
            container.calculated_height = Some(400.0);
            container.row_gap = Some(Number::Integer(5));
            container.justify_content = Some(JustifyContent::Center);

            CALCULATOR.calc(&mut container);
            log::trace!("container:\n{container}");

            compare_containers(
                &container,
                &Container {
                    children: vec![
                        Container {
                            calculated_y: Some(400.0 / 2.0 - (20.0 + 30.0 + 5.0) / 2.0),
                            ..container.children[0].clone()
                        },
                        Container {
                            calculated_y: Some(
                                400.0 / 2.0 - (20.0 + 30.0 + 5.0) / 2.0 + 20.0 + 5.0,
                            ),
                            ..container.children[1].clone()
                        },
                    ],
                    ..container.clone()
                },
            );
        }

        #[cfg(feature = "layout-offset")]
        mod offset {
            use super::*;

            #[test_log::test]
            fn does_set_offset_x_for_single_element() {
                let mut container: Container = html! {
                    div {}
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        calculated_offset_x: Some(0.0),
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_y_for_single_element() {
                let mut container: Container = html! {
                    div {}
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        calculated_offset_y: Some(0.0),
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_x_for_two_elements_col() {
                let mut container: Container = html! {
                    div {
                        div {}
                        div {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_x_for_justify_content_end_row() {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) sx-justify-content=(JustifyContent::End) {
                        div sx-width=(50) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![Container {
                            calculated_offset_x: Some(400.0 - 50.0),
                            ..container.children[0].clone()
                        }],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_y_for_justify_content_end_col() {
                let mut container: Container = html! {
                    div sx-height=(100) sx-justify-content=(JustifyContent::End) {
                        div sx-height=(20) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![Container {
                            calculated_offset_y: Some(100.0 - 20.0),
                            ..container.children[0].clone()
                        }],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_y_for_align_items_end_row() {
                let mut container: Container = html! {
                    div sx-height=(100) sx-dir=(LayoutDirection::Row) sx-align-items=(JustifyContent::End) {
                        div sx-height=(20) {}
                    }
                }
                .into_string().try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![Container {
                            calculated_offset_y: Some(100.0 - 20.0),
                            ..container.children[0].clone()
                        }],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_x_for_align_items_end_col() {
                let mut container: Container = html! {
                    div sx-align-items=(JustifyContent::End) {
                        div sx-width=(50) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![Container {
                            calculated_offset_x: Some(400.0 - 50.0),
                            ..container.children[0].clone()
                        }],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_x_for_two_elements_row() {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div {}
                        div {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_y_for_two_elements_col() {
                let mut container: Container = html! {
                    div {
                        div {}
                        div {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_set_offset_y_for_two_elements_row() {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) {
                        div {}
                        div {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            /// The last item of a wrapping `space-between` row ends at the row's
            /// right edge: its padding and border are part of the space it takes.
            #[test_log::test]
            fn space_between_wrap_row_keeps_padded_items_inside() {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) sx-overflow-x=(LayoutOverflow::Wrap { grid: false })
                        sx-justify-content=(JustifyContent::SpaceBetween) sx-align-items=(AlignItems::Center) sx-gap=(8) {
                        span { "Dashboard" }
                        span sx-padding-x=(10) sx-padding-y=(2) { "Open for players" }
                    }
                }
                .into_string().try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                let row = &container.children[0];
                let pill = &row.children[1];
                let right = pill.calculated_x.unwrap() + pill.bounding_calculated_width().unwrap();
                assert!(
                    (right - row.calculated_width.unwrap()).abs() < 0.01,
                    "pill ends at {right}, row is {:?} wide\n{row}",
                    row.calculated_width
                );
            }

            #[test_log::test]
            fn does_include_gap_in_offset_x_overflow_x_wrap() {
                let mut container: Container = html! {
                    div sx-dir=(LayoutDirection::Row) sx-overflow-x=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                        div sx-width=(50) {}
                        div sx-width=(50) {}
                    }
                }
                .into_string().try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_x: Some(10.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_include_gap_in_offset_y_overflow_y_wrap() {
                let mut container: Container = html! {
                    div sx-overflow-y=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                        div sx-height=(50) {}
                        div sx-height=(50) {}
                    }
                }
                .into_string()
                .try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_y: Some(10.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_include_gap_in_offset_y_overflow_x_wrap() {
                let mut container: Container = html! {
                    div sx-width=(50) sx-dir=(LayoutDirection::Row) sx-overflow-x=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                        div sx-width=(50) {}
                        div sx-width=(50) {}
                    }
                }
                .into_string().try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_y: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_y: Some(10.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }

            #[test_log::test]
            fn does_include_gap_in_offset_x_overflow_y_wrap() {
                let mut container: Container = html! {
                    div sx-height=(50) sx-overflow-y=(LayoutOverflow::Wrap { grid: false }) sx-gap=(10) {
                        div sx-height=(50) {}
                        div sx-height=(50) {}
                    }
                }
                .into_string().try_into()
                .unwrap();

                container.calculated_width = Some(400.0);
                container.calculated_height = Some(100.0);

                CALCULATOR.calc(&mut container);
                log::trace!("full container:\n{container}");
                container = container.children[0].clone();
                log::trace!("container:\n{container}");

                compare_containers(
                    &container,
                    &Container {
                        children: vec![
                            Container {
                                calculated_offset_x: Some(0.0),
                                ..container.children[0].clone()
                            },
                            Container {
                                calculated_offset_x: Some(10.0),
                                ..container.children[1].clone()
                            },
                        ],
                        ..container.clone()
                    },
                );
            }
        }
    }
}
