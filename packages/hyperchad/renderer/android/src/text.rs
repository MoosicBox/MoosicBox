//! Text measured by Android's own text engine.
//!
//! Layout runs in Rust, but the toolkit draws text with Android's `StaticLayout`.
//! Measuring with the same engine, fonts and settings the toolkit draws with is
//! the only way the lines Rust lays out are the lines Android draws.
//!
//! Measurement calls the static Kotlin method
//! `com.hyperchad.android.HyperChadText.measure(text, families, weight, size,
//! wrapWidth, preserve): FloatArray`, which returns each line's width and height
//! in logical points.

use std::sync::Arc;

use hyperchad_renderer_native::scene::normalize_whitespace;
use hyperchad_transformer::layout::font::{
    FontMetrics, FontMetricsBounds, FontMetricsRow, TextFontFamily, TextFontWeight,
    TextMeasureError, TextMeasureRequest,
};
use hyperchad_transformer::models::WhiteSpace;
use jni::objects::{JClass, JFloatArray, JValue};
use jni::refs::Global;
use jni::{JavaVM, jni_sig, jni_str};

/// The weight Android draws when the app sets none.
const DEFAULT_WEIGHT: u16 = 400;
/// Measurements remembered before the cache starts over.
const MAX_CACHED: usize = 8192;

/// What a measurement depends on: the text, families, weight, size, wrap width
/// (as bits, so it orders) and whether whitespace is preserved.
type MeasureKey = (String, String, u16, u32, u32, bool);

/// Measures text through the toolkit's `HyperChadText.measure`.
#[derive(Clone)]
pub struct AndroidFontMetrics {
    vm: JavaVM,
    class: Arc<Global<JClass<'static>>>,
    /// Pages repeat the same labels (board squares, tile letters, button text),
    /// and every measurement is a call into Java: remember them.
    cache: Arc<std::sync::Mutex<std::collections::BTreeMap<MeasureKey, Vec<f32>>>>,
}

impl AndroidFontMetrics {
    /// Measures with `class`, the toolkit's `HyperChadText` class, on `vm`.
    #[must_use]
    pub fn new(vm: JavaVM, class: Global<JClass<'static>>) -> Self {
        Self {
            vm,
            class: Arc::new(class),
            cache: Arc::default(),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeMap<MeasureKey, Vec<f32>>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rows(&self, request: &TextMeasureRequest<'_>) -> jni::errors::Result<Vec<f32>> {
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
            text.clone(),
            families.clone(),
            weight,
            request.size.to_bits(),
            wrap_width.to_bits(),
            preserve,
        );
        if let Some(rows) = self.cache().get(&key) {
            return Ok(rows.clone());
        }
        let rows = self.vm.attach_current_thread(|env| {
            let text = env.new_string(&text)?;
            let families = env.new_string(&families)?;
            let value = env.call_static_method(
                self.class.as_ref(),
                jni_str!("measure"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;IFFZ)[F"),
                &[
                    JValue::Object(&text),
                    JValue::Object(&families),
                    JValue::Int(i32::from(weight)),
                    JValue::Float(request.size),
                    JValue::Float(wrap_width),
                    JValue::Bool(preserve),
                ],
            )?;
            let array = env.cast_local::<JFloatArray>(value.l()?)?;
            let mut rows = vec![0.0; array.len(env)?];
            array.get_region(env, 0, &mut rows)?;
            Ok::<_, jni::errors::Error>(rows)
        })?;
        {
            let mut cache = self.cache();
            if cache.len() >= MAX_CACHED {
                cache.clear();
            }
            cache.insert(key, rows.clone());
        }
        Ok(rows)
    }
}

impl FontMetrics for AndroidFontMetrics {
    fn compatibility_weight(&self) -> Option<u16> {
        Some(DEFAULT_WEIGHT)
    }

    fn measure_text(
        &self,
        request: &TextMeasureRequest<'_>,
    ) -> Result<FontMetricsBounds, TextMeasureError> {
        let rows = self
            .rows(request)
            .map_err(|error| TextMeasureError::Backend {
                message: format!("Android text measurement failed: {error}"),
            })?;
        Ok(FontMetricsBounds {
            rows: rows
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&[width, height]| FontMetricsRow { width, height })
                .collect(),
        })
    }
}
