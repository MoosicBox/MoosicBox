//! Text measured by the toolkit's own text engine (Core Text on iOS, Flutter's
//! paragraph layout, ...).
//!
//! Layout runs in Rust, but the toolkit draws text. Measuring with the same
//! engine, fonts and settings the toolkit draws with is the only way the lines
//! Rust lays out are the lines it draws. The toolkit passes a [`MeasureFn`] when
//! it creates the session.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::scene::normalize_whitespace;
use hyperchad_transformer::layout::font::{
    FontMetrics, FontMetricsBounds, FontMetricsRow, TextFontFamily, TextFontWeight,
    TextMeasureError, TextMeasureRequest,
};
use hyperchad_transformer::models::WhiteSpace;

/// The weight toolkits draw when the app sets none.
const DEFAULT_WEIGHT: u16 = 400;
/// Measurements remembered before the cache starts over.
const MAX_CACHED: usize = 8192;
/// Room for this many lines before asking again with more.
const INITIAL_LINES: usize = 64;

/// Measures text for the session, on whatever thread runs frames.
///
/// Writes each line's width and height in logical points to `rows` as
/// `[width0, height0, width1, height1, ...]`, up to `rows_capacity` floats, and
/// returns how many floats the whole text needs (twice its line count). `text`
/// and `families` (comma-separated, possibly empty) are UTF-8 of the given
/// lengths; `wrap_width` is infinite when lines never wrap, and `preserve` keeps
/// authored line breaks.
pub type MeasureFn = unsafe extern "C" fn(
    context: *mut std::ffi::c_void,
    text: *const u8,
    text_len: usize,
    families: *const u8,
    families_len: usize,
    weight: u16,
    size: f32,
    wrap_width: f32,
    preserve: bool,
    rows: *mut f32,
    rows_capacity: usize,
) -> usize;

/// What a measurement depends on: the text, families, weight, size, wrap width
/// (as bits, so it orders) and whether whitespace is preserved.
type MeasureKey = (String, String, u16, u32, u32, bool);

/// Measures text through the toolkit's [`MeasureFn`].
#[derive(Clone)]
pub struct CallbackFontMetrics {
    measure: MeasureFn,
    /// The toolkit's context pointer, passed back to `measure` untouched.
    context: usize,
    /// Pages repeat the same labels, and every measurement crosses into the
    /// toolkit: remember them.
    cache: Arc<Mutex<BTreeMap<MeasureKey, Vec<f32>>>>,
}

impl CallbackFontMetrics {
    /// Measures with `measure`, passing it `context`.
    ///
    /// # Safety
    ///
    /// `measure` must be callable from any thread with `context` for as long as
    /// the metrics live, and must honor `rows_capacity`.
    #[must_use]
    pub unsafe fn new(measure: MeasureFn, context: *mut std::ffi::c_void) -> Self {
        Self {
            measure,
            context: context as usize,
            cache: Arc::default(),
        }
    }

    fn cache(&self) -> MutexGuard<'_, BTreeMap<MeasureKey, Vec<f32>>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn rows(&self, request: &TextMeasureRequest<'_>) -> Vec<f32> {
        let policy = request.whitespace.unwrap_or_default();
        let text = normalize_whitespace(request.text, policy);
        let families = match request.family {
            TextFontFamily::Authored(names) => names.join(","),
            TextFontFamily::CompatibilityDefault => String::new(),
        };
        let weight = match request.weight {
            TextFontWeight::Absolute(weight) => weight,
            TextFontWeight::CompatibilityDefault => DEFAULT_WEIGHT,
        };
        let preserve = !matches!(policy, WhiteSpace::Normal);
        // `white-space: preserve` never wraps, whatever room the line has.
        let wrap_width = if policy == WhiteSpace::Preserve {
            f32::INFINITY
        } else {
            request.wrap_width
        };
        let key = (
            text,
            families,
            weight,
            request.size.to_bits(),
            wrap_width.to_bits(),
            preserve,
        );
        if let Some(rows) = self.cache().get(&key) {
            return rows.clone();
        }
        let (text, families, ..) = &key;
        let mut rows = vec![0.0; INITIAL_LINES * 2];
        loop {
            // SAFETY: `new`'s caller guarantees `measure` and `context`; the
            // strings and the buffer outlive the call, with the lengths given.
            let needed = unsafe {
                (self.measure)(
                    self.context as *mut std::ffi::c_void,
                    text.as_ptr(),
                    text.len(),
                    families.as_ptr(),
                    families.len(),
                    weight,
                    request.size,
                    wrap_width,
                    preserve,
                    rows.as_mut_ptr(),
                    rows.len(),
                )
            };
            if needed <= rows.len() {
                rows.truncate(needed);
                break;
            }
            rows = vec![0.0; needed];
        }
        let mut cache = self.cache();
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(key, rows.clone());
        drop(cache);
        rows
    }
}

impl FontMetrics for CallbackFontMetrics {
    fn compatibility_weight(&self) -> Option<u16> {
        Some(DEFAULT_WEIGHT)
    }

    fn measure_text(
        &self,
        request: &TextMeasureRequest<'_>,
    ) -> Result<FontMetricsBounds, TextMeasureError> {
        Ok(FontMetricsBounds {
            rows: self
                .rows(request)
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[width, height]| FontMetricsRow { width, height })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A toolkit stand-in: 7-point-wide characters, wrapping into lines of at
    /// most `wrap_width`.
    unsafe extern "C" fn measure(
        _context: *mut std::ffi::c_void,
        text: *const u8,
        text_len: usize,
        _families: *const u8,
        _families_len: usize,
        _weight: u16,
        _size: f32,
        wrap_width: f32,
        _preserve: bool,
        rows: *mut f32,
        rows_capacity: usize,
    ) -> usize {
        // SAFETY: the host passes `text_len` bytes of UTF-8.
        let text = unsafe { std::slice::from_raw_parts(text, text_len) };
        #[allow(clippy::cast_precision_loss)]
        let width = text.len() as f32 * 7.0;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let lines = (width / wrap_width).ceil().max(1.0) as usize;
        for line in 0..lines {
            if line * 2 + 1 < rows_capacity {
                // SAFETY: within `rows_capacity`.
                unsafe {
                    *rows.add(line * 2) = width.min(wrap_width);
                    *rows.add(line * 2 + 1) = 10.0;
                }
            }
        }
        lines * 2
    }

    #[test]
    fn many_lines_are_measured_again_with_room_for_them() {
        // SAFETY: `measure` is a plain function that honors its capacity.
        let metrics = unsafe { CallbackFontMetrics::new(measure, std::ptr::null_mut()) };
        let text = "x".repeat(1000);
        let request = TextMeasureRequest {
            text: &text,
            family: TextFontFamily::CompatibilityDefault,
            weight: TextFontWeight::CompatibilityDefault,
            size: 14.0,
            wrap_width: 7.0,
            whitespace: None,
            overflow_wrap: None,
        };
        let rows = metrics.measure_text(&request).unwrap().rows;
        assert_eq!(rows.len(), 1000);
        assert_eq!(rows[999].height, 10.0);
        // A second measurement is remembered.
        assert_eq!(metrics.measure_text(&request).unwrap().rows.len(), 1000);
        assert_eq!(metrics.cache().len(), 1);
    }

    #[test]
    fn preserved_text_is_measured_on_one_line_whatever_its_room() {
        // SAFETY: `measure` is a plain function that honors its capacity.
        let metrics = unsafe { CallbackFontMetrics::new(measure, std::ptr::null_mut()) };
        let lines = |whitespace| {
            metrics
                .measure_text(&TextMeasureRequest {
                    text: "Play · 4",
                    family: TextFontFamily::CompatibilityDefault,
                    weight: TextFontWeight::CompatibilityDefault,
                    size: 20.0,
                    wrap_width: 30.0,
                    whitespace,
                    overflow_wrap: None,
                })
                .unwrap()
                .rows
                .len()
        };
        assert_eq!(lines(Some(WhiteSpace::Preserve)), 1);
        assert!(lines(Some(WhiteSpace::PreserveWrap)) > 1);
        assert!(lines(None) > 1);
    }
}
