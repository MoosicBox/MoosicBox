//! Responsive image source sets built from a sized-image URL builder.
//!
//! A [`SourceSet`] is written as an `srcset` attribute value, such as
//! `/cover/200 1x, /cover/400 2x`, so a renderer can pick the resolution that
//! fits the screen instead of always loading one size.

use alloc::{
    string::{String, ToString},
    vec::Vec,
};
use core::fmt::Write as _;

/// What a [`SourceSet`] candidate is meant for.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SourceSetDescriptor {
    /// The candidate is this many pixels wide (`480w`). Renderers pick one
    /// with the image's `sizes` or its laid out width.
    Width(u32),
    /// The candidate is for screens with this pixel density (`2x`).
    Density(f32),
}

impl core::fmt::Display for SourceSetDescriptor {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Width(width) => write!(f, "{width}w"),
            Self::Density(density) => write!(f, "{density}x"),
        }
    }
}

/// A responsive image source set: URLs for one image at several resolutions.
///
/// Build one from a function that gives the image's URL at a pixel width, and
/// pass it to an image's `srcset`:
///
/// ```rust
/// use hyperchad_transformer_models::SourceSet;
///
/// let cover = |width: u32| format!("/covers/42/{width}x{width}");
///
/// // An image laid out 200 pixels wide, for 1x and 2x screens
/// let set = SourceSet::densities(200, [1.0, 2.0], cover);
/// assert_eq!(set.to_string(), "/covers/42/200x200 1x, /covers/42/400x400 2x");
///
/// // An image whose width depends on the layout
/// let set = SourceSet::widths([320, 640], cover);
/// assert_eq!(set.to_string(), "/covers/42/320x320 320w, /covers/42/640x640 640w");
/// ```
///
/// Spaces and commas in a URL are percent-encoded so they can't split a
/// candidate. Repeated descriptors keep their first URL, and zero widths or
/// densities that aren't positive are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SourceSet {
    candidates: Vec<(String, SourceSetDescriptor)>,
}

impl SourceSet {
    /// Builds a source set with a candidate for each of `widths`, asking `url`
    /// for the image's URL at that pixel width.
    #[must_use]
    pub fn widths(
        widths: impl IntoIterator<Item = u32>,
        mut url: impl FnMut(u32) -> String,
    ) -> Self {
        let mut set = Self::default();
        for width in widths.into_iter().filter(|width| *width > 0) {
            set.push(url(width), SourceSetDescriptor::Width(width));
        }
        set
    }

    /// Builds a source set for an image laid out `width` pixels wide, with a
    /// candidate for each of `densities`. `url` is asked for the image's URL at
    /// `width` times the density, rounded to whole pixels.
    #[must_use]
    pub fn densities(
        width: u32,
        densities: impl IntoIterator<Item = f32>,
        mut url: impl FnMut(u32) -> String,
    ) -> Self {
        let mut set = Self::default();
        for density in densities
            .into_iter()
            .filter(|density| density.is_finite() && *density > 0.0)
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let pixels = libm::round(f64::from(width) * f64::from(density))
                .clamp(1.0, f64::from(u32::MAX)) as u32;
            set.push(url(pixels), SourceSetDescriptor::Density(density));
        }
        set
    }

    /// Adds a candidate, unless one with the same descriptor is already in
    /// the set.
    pub fn push(&mut self, url: impl Into<String>, descriptor: SourceSetDescriptor) {
        if self
            .candidates
            .iter()
            .all(|(_, existing)| *existing != descriptor)
        {
            self.candidates.push((url.into(), descriptor));
        }
    }

    /// The candidates in the order they were added.
    #[must_use]
    pub fn candidates(&self) -> &[(String, SourceSetDescriptor)] {
        &self.candidates
    }

    /// Whether the set has no candidates.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.candidates.is_empty()
    }
}

impl core::fmt::Display for SourceSet {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (index, (url, descriptor)) in self.candidates.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            for c in url.chars() {
                match c {
                    ' ' => f.write_str("%20")?,
                    ',' => f.write_str("%2C")?,
                    c => f.write_char(c)?,
                }
            }
            write!(f, " {descriptor}")?;
        }
        Ok(())
    }
}

impl From<SourceSet> for String {
    fn from(value: SourceSet) -> Self {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(width: u32) -> String {
        format!("/img/{width}")
    }

    #[test]
    fn widths_list_each_width() {
        assert_eq!(
            SourceSet::widths([240, 480, 960], url).to_string(),
            "/img/240 240w, /img/480 480w, /img/960 960w"
        );
    }

    #[test]
    fn densities_scale_the_laid_out_width() {
        assert_eq!(
            SourceSet::densities(160, [1.0, 1.5, 2.0], url).to_string(),
            "/img/160 1x, /img/240 1.5x, /img/320 2x"
        );
    }

    #[test]
    fn densities_round_to_whole_pixels() {
        assert_eq!(
            SourceSet::densities(25, [1.5], url).to_string(),
            "/img/38 1.5x"
        );
    }

    #[test]
    fn invalid_and_repeated_candidates_are_left_out() {
        assert_eq!(
            SourceSet::widths([0, 100, 100], url).to_string(),
            "/img/100 100w"
        );
        assert_eq!(
            SourceSet::densities(100, [0.0, -1.0, f32::NAN, f32::INFINITY, 1.0, 1.0], url)
                .to_string(),
            "/img/100 1x"
        );
    }

    #[test]
    fn an_empty_set_writes_nothing() {
        let set = SourceSet::widths([], url);
        assert!(set.is_empty());
        assert_eq!(set.to_string(), "");
    }

    #[test]
    fn spaces_and_commas_in_urls_are_encoded() {
        let set = SourceSet::widths([100], |width| format!("/a b,c?w={width}"));
        assert_eq!(set.to_string(), "/a%20b%2Cc?w=100 100w");
    }

    #[test]
    fn push_adds_candidates_in_order() {
        let mut set = SourceSet::default();
        set.push("/small", SourceSetDescriptor::Density(1.0));
        set.push("/large", SourceSetDescriptor::Density(2.0));
        set.push("/other", SourceSetDescriptor::Density(2.0));
        assert_eq!(set.candidates().len(), 2);
        assert_eq!(String::from(set), "/small 1x, /large 2x");
    }
}
