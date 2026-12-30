//! Fields: the two sets of alternate rows an interlaced frame holds.

use moosicbox_video_pipeline_models::FieldOrder;

use crate::{
    error::Result,
    frame::{FrameMut, FrameRef, chroma_size, same_shape},
    rows::{Threads, for_each_run},
};

/// One of a frame's two fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    /// The even rows, from row 0.
    Top,
    /// The odd rows, from row 1.
    Bottom,
}

impl Field {
    /// The field shown first in a frame of `order` (the top one when it is progressive).
    #[must_use]
    pub const fn first(order: FieldOrder) -> Self {
        match order {
            FieldOrder::Progressive | FieldOrder::TopFirst => Self::Top,
            FieldOrder::BottomFirst => Self::Bottom,
        }
    }

    /// The other field.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    /// Whether row `y` belongs to the field.
    #[must_use]
    pub const fn has_row(self, y: usize) -> bool {
        (y % 2 == 0) == matches!(self, Self::Top)
    }

    /// The field's first row.
    #[cfg(test)]
    pub(crate) const fn first_row(self) -> usize {
        match self {
            Self::Top => 0,
            Self::Bottom => 1,
        }
    }
}

/// Builds `out` from field `field` of `kept` and the other field of `other`.
///
/// # Errors
///
/// * [`FilterError::Mismatch`](crate::FilterError::Mismatch) if the frames differ in size or
///   format
pub fn weave(
    field: Field,
    kept: &FrameRef<'_>,
    other: &FrameRef<'_>,
    out: &mut FrameMut<'_>,
    threads: Threads,
) -> Result<()> {
    same_shape(kept.spec(), other.spec())?;
    same_shape(kept.spec(), out.spec())?;
    let source = |y| if field.has_row(y) { kept } else { other };
    let chroma_width = chroma_size(kept.spec()).0;
    for_each_run(
        out,
        threads,
        |mut rows| {
            for y in rows.range() {
                rows.bytes(y).copy_from_slice(source(y).row(0, y));
            }
        },
        |mut rows| {
            let (mut u, mut v) = (vec![0; chroma_width], vec![0; chroma_width]);
            for y in rows.range() {
                source(y).load_chroma(y, &mut u, &mut v);
                rows.store(y, &u, &v);
            }
        },
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::{FrameSpec, PixelFormat};
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::frame::Frame;

    #[test]
    fn weaving_takes_alternate_rows_of_every_plane() {
        for format in [PixelFormat::Yuv420p, PixelFormat::P010] {
            let spec = FrameSpec::new(format, 6, 8).unwrap();
            let a = Frame::from_fn(spec, |_, _, _| 10);
            let b = Frame::from_fn(spec, |_, _, _| 20);
            for (field, first, second) in [(Field::Top, 10, 20), (Field::Bottom, 20, 10)] {
                let mut out = Frame::new(spec);
                weave(
                    field,
                    &a.as_frame(),
                    &b.as_frame(),
                    &mut out.as_frame_mut(),
                    Threads::ONE,
                )
                .unwrap();
                let expected =
                    Frame::from_fn(spec, |_, _, y| if y % 2 == 0 { first } else { second });
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn the_first_field_follows_the_order() {
        assert_eq!(Field::first(FieldOrder::TopFirst), Field::Top);
        assert_eq!(Field::first(FieldOrder::BottomFirst), Field::Bottom);
        assert_eq!(Field::first(FieldOrder::Progressive), Field::Top);
        assert_eq!(Field::Top.other(), Field::Bottom);
        assert!(Field::Bottom.has_row(Field::Bottom.first_row()));
    }

    #[test]
    fn weaving_refuses_frames_of_different_shapes() {
        let a = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 6, 8).unwrap());
        let b = Frame::new(FrameSpec::new(PixelFormat::Yuv420p, 6, 6).unwrap());
        let mut out = a.clone();
        assert!(
            weave(
                Field::Top,
                &a.as_frame(),
                &b.as_frame(),
                &mut out.as_frame_mut(),
                Threads::ONE
            )
            .is_err()
        );
    }
}
