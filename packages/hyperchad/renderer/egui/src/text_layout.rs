//! Native faces shared by measurement and paint.
//!
//! The default family is Inter (300–700, bundled behind the `bundled-fonts`
//! feature), with Hack as monospace. Faces are matched like CSS: the first
//! registered family in the authored list, then the nearest registered weight.
//! An unknown family falls back to the default family with a one-time warning,
//! so no family or weight is ever fatal.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{Arc, Mutex},
};

use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, text::LayoutJob};
use hyperchad_transformer::{
    Container, Element,
    layout::font::{TextFontFamily, TextFontWeight, TextMeasureError, TextMeasureRequest},
    models::{FontWeight, OverflowWrap, WhiteSpace},
};

/// CSS `font-weight: normal`, used when no weight is authored.
pub const NORMAL_WEIGHT: u16 = 400;

/// The bundled default family.
#[cfg(feature = "bundled-fonts")]
pub const DEFAULT_FAMILY: &str = "Inter";

/// The bundled default family.
#[cfg(not(feature = "bundled-fonts"))]
pub const DEFAULT_FAMILY: &str = "Ubuntu Light";

/// The bundled monospace family.
pub const MONOSPACE_FAMILY: &str = "Hack";

#[cfg(feature = "bundled-fonts")]
const INTER_FACES: [(u16, &[u8]); 5] = [
    (300, include_bytes!("../fonts/inter/Inter-Light.ttf")),
    (400, include_bytes!("../fonts/inter/Inter-Regular.ttf")),
    (500, include_bytes!("../fonts/inter/Inter-Medium.ttf")),
    (600, include_bytes!("../fonts/inter/Inter-SemiBold.ttf")),
    (700, include_bytes!("../fonts/inter/Inter-Bold.ttf")),
];

/// Generic CSS families served by the default family. There is no serif face,
/// so `serif` is served by it too, like a browser with no serif font installed.
const GENERIC_DEFAULT: [&str; 6] = [
    "sans-serif",
    "system-ui",
    "ui-sans-serif",
    "serif",
    "-apple-system",
    "blinkmacsystemfont",
];

/// Generic CSS families served by the monospace family.
const GENERIC_MONOSPACE: [&str; 2] = ["monospace", "ui-monospace"];

/// Invalid or conflicting caller-supplied face metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontRegistrationError(pub String);

impl fmt::Display for FontRegistrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for FontRegistrationError {}

/// Immutable faces shared by native measurement and paint.
///
/// Face weights are caller assertions about supplied bytes. Weights are never
/// synthesized: a request is served by the nearest registered weight, chosen
/// with the CSS font-matching rules ([`nearest_weight`]).
#[derive(Clone)]
pub struct FontRegistry {
    definitions: FontDefinitions,
    faces: BTreeMap<(String, u16), FontFamily>,
    /// Lowercase family name to registered family name.
    families: BTreeMap<String, String>,
    /// Lowercase alias to registered family name.
    aliases: BTreeMap<String, String>,
    default_family: Option<String>,
    warned: Arc<Mutex<BTreeSet<String>>>,
}

/// Mutable registration phase; install only the completed immutable registry.
pub struct FontRegistryBuilder {
    registry: FontRegistry,
    fallbacks: BTreeMap<(String, u16), Vec<(String, u16)>>,
}

/// The registered face selected for a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedFace {
    /// Registered family name.
    pub family: String,
    /// Registered weight of the face.
    pub weight: u16,
    /// Whether authored families were requested but none is registered.
    pub family_fallback: bool,
}

impl FontRegistry {
    /// The bundled faces: Inter 300–700 as the default family (with the
    /// `bundled-fonts` feature, otherwise egui's Ubuntu Light 300), egui's
    /// Ubuntu Light 300, and Hack 400 as monospace. egui's own proportional
    /// family also starts with the default normal face, so native widgets match.
    ///
    /// # Panics
    /// * Bundled face metadata or the internally constructed registry is invalid.
    #[must_use]
    pub fn bundled() -> Self {
        let mut builder = Self::builder();
        let egui_fonts = builder.registry.definitions.font_data.clone();
        #[cfg(feature = "bundled-fonts")]
        for (weight, bytes) in INTER_FACES {
            builder
                .register_face(DEFAULT_FAMILY, weight, FontData::from_static(bytes))
                .expect("bundled Inter face");
        }
        for (family, weight, name) in [
            ("Ubuntu Light", 300, "Ubuntu-Light"),
            (MONOSPACE_FAMILY, 400, "Hack"),
        ] {
            if let Some(data) = egui_fonts.get(name) {
                // Known metadata for egui's bundled assets, not name inference.
                builder
                    .register_face(family, weight, data.as_ref().clone())
                    .expect("bundled face metadata");
            }
        }
        builder.set_default_family(DEFAULT_FAMILY);
        for generic in GENERIC_DEFAULT {
            builder.alias(generic, DEFAULT_FAMILY);
        }
        for generic in GENERIC_MONOSPACE {
            builder.alias(generic, MONOSPACE_FAMILY);
        }
        let mut registry = builder.build().expect("bundled registry");
        registry.use_default_for_egui_widgets();
        registry
    }

    /// Starts with egui's fonts and no authored faces.
    #[must_use]
    pub fn builder() -> FontRegistryBuilder {
        FontRegistryBuilder {
            fallbacks: BTreeMap::new(),
            registry: Self {
                definitions: FontDefinitions::default(),
                faces: BTreeMap::new(),
                families: BTreeMap::new(),
                aliases: BTreeMap::new(),
                default_family: None,
                warned: Arc::default(),
            },
        }
    }

    /// Puts the default normal face first in egui's proportional family.
    fn use_default_for_egui_widgets(&mut self) {
        let Ok(face) = self.resolve_face(None, None) else {
            return;
        };
        let Some(family) = self.faces.get(&(face.family, face.weight)) else {
            return;
        };
        let primary = self.definitions.families[family][0].clone();
        if let Some(chain) = self.definitions.families.get_mut(&FontFamily::Proportional) {
            chain.retain(|font| *font != primary);
            chain.insert(0, primary);
        }
    }

    /// Computed weight of text with no authored weight (CSS `normal`).
    ///
    /// Relative weights (`bolder`/`lighter`) resolve from this computed value,
    /// as in CSS, not from the weight of the face that renders it.
    #[must_use]
    pub const fn compatibility_weight(&self) -> Option<u16> {
        Some(NORMAL_WEIGHT)
    }

    /// Installs definitions and the registry.
    ///
    /// The fonts apply immediately when no text was laid out yet in this pass,
    /// otherwise at the next pass ([`Self::is_active`]). Install before the first
    /// layout, and do not replace fonts or this registry independently afterwards.
    pub fn install(self: &Arc<Self>, ctx: &egui::Context) {
        ctx.set_fonts(self.definitions.clone());
        ctx.data_mut(|data| data.insert_temp(registry_id(), Arc::clone(self)));
    }

    /// The installed registry. A context without one gets the bundled registry
    /// installed first.
    #[must_use]
    pub fn for_context(ctx: &egui::Context) -> Arc<Self> {
        if let Some(registry) = ctx.data(|data| data.get_temp::<Arc<Self>>(registry_id())) {
            return registry;
        }
        let registry = Arc::new(Self::bundled());
        registry.install(ctx);
        registry
    }

    /// Whether every registered face is loaded in the context's current fonts.
    #[must_use]
    pub fn is_active(&self, ctx: &egui::Context) -> bool {
        ctx.fonts(|fonts| {
            let families = &fonts.definitions().families;
            self.faces.values().all(|face| families.contains_key(face))
        })
    }

    /// Selects a registered face like CSS font matching: the first registered
    /// family of `families` (generic names map to the bundled families), else
    /// the default family; then the nearest registered weight. Unspecified
    /// weight is CSS `normal` (400).
    ///
    /// # Errors
    /// * No face is registered at all.
    pub fn resolve_face(
        &self,
        families: Option<&[String]>,
        weight: Option<u16>,
    ) -> Result<ResolvedFace, String> {
        let weight = weight.unwrap_or(NORMAL_WEIGHT);
        let requested = families.unwrap_or_default();
        let family = requested.iter().find_map(|name| self.family(name));
        let family_fallback = family.is_none() && !requested.is_empty();
        if family_fallback {
            self.warn_once(requested);
        }
        let family = family
            .or(self.default_family.as_deref())
            .or_else(|| self.faces.keys().next().map(|(family, _)| family.as_str()))
            .ok_or_else(|| "no native font faces are registered".to_owned())?;
        let weights: Vec<u16> = self
            .faces
            .range((family.to_owned(), 0)..=(family.to_owned(), u16::MAX))
            .map(|((_, weight), _)| *weight)
            .collect();
        let weight = nearest_weight(&weights, weight)
            .ok_or_else(|| format!("native font family {family:?} has no faces"))?;
        Ok(ResolvedFace {
            family: family.to_owned(),
            weight,
            family_fallback,
        })
    }

    /// Resolves the font for a request; see [`Self::resolve_face`]. A registry
    /// with no faces uses egui's proportional family.
    ///
    /// # Errors
    /// * Size is nonpositive or nonfinite.
    pub fn resolve(
        &self,
        families: Option<&[String]>,
        weight: Option<u16>,
        size: f32,
    ) -> Result<FontId, String> {
        if !size.is_finite() || size <= 0.0 {
            return Err("native font size must be finite and positive".to_owned());
        }
        let Ok(face) = self.resolve_face(families, weight) else {
            return Ok(FontId::new(size, FontFamily::Proportional));
        };
        Ok(FontId::new(
            size,
            self.faces[&(face.family, face.weight)].clone(),
        ))
    }

    /// Registered family for an authored family name, alias or generic name.
    /// CSS family names compare case-insensitively; quotes are ignored.
    fn family(&self, name: &str) -> Option<&str> {
        let name = name.trim().trim_matches(['"', '\'']).trim();
        let key = name.to_ascii_lowercase();
        self.families
            .get(&key)
            .or_else(|| self.aliases.get(&key))
            .map(String::as_str)
    }

    fn warn_once(&self, requested: &[String]) {
        let key = requested.join(", ");
        let Ok(mut warned) = self.warned.lock() else {
            return;
        };
        if warned.insert(key.clone()) {
            log::warn!(
                "font-family {key:?} is not available natively; using {:?}",
                self.default_family.as_deref().unwrap_or("egui's default")
            );
        }
    }
}

/// CSS font-matching weight selection (CSS Fonts 4, §5.2, `font-weight`).
///
/// * 400–500: heavier weights up to 500, then lighter ones descending, then
///   heavier ones above 500 ascending.
/// * Below 400: lighter weights descending, then heavier ones ascending.
/// * Above 500: heavier weights ascending, then lighter ones descending.
///
/// `available` must be sorted ascending. Returns `None` only when it is empty.
#[must_use]
pub fn nearest_weight(available: &[u16], desired: u16) -> Option<u16> {
    if available.contains(&desired) {
        return Some(desired);
    }
    let lighter = || available.iter().rev().find(|&&w| w < desired).copied();
    let heavier = || available.iter().find(|&&w| w > desired).copied();
    if (400..=500).contains(&desired) {
        available
            .iter()
            .find(|&&w| w > desired && w <= 500)
            .copied()
            .or_else(lighter)
            .or_else(heavier)
    } else if desired < 400 {
        lighter().or_else(heavier)
    } else {
        heavier().or_else(lighter)
    }
}

impl FontRegistryBuilder {
    /// Registers genuine bytes and asserted metadata, without parsing heuristics.
    ///
    /// # Errors
    /// * Family is empty, weight is outside 100–900, bytes are empty, or the face
    ///   is already registered (family names compare case-insensitively).
    pub fn register_face(
        &mut self,
        family: &str,
        weight: u16,
        data: FontData,
    ) -> Result<(), FontRegistrationError> {
        let lower = family.to_ascii_lowercase();
        let family = self
            .registry
            .families
            .get(&lower)
            .cloned()
            .unwrap_or_else(|| family.to_owned());
        let key = (family.clone(), weight);
        if family.trim().is_empty()
            || !(100..=900).contains(&weight)
            || data.font.as_ref().as_ref().is_empty()
            || self.registry.faces.contains_key(&key)
        {
            return Err(FontRegistrationError(format!(
                "invalid or duplicate face {family:?}/{weight}"
            )));
        }
        let name = format!("hyperchad-face-{}", self.registry.faces.len());
        self.registry
            .definitions
            .font_data
            .insert(name.clone(), Arc::new(data));
        let face = FontFamily::Name(name.clone().into());
        // Preserve egui's emoji fallback data/tweaks; never append a different
        // Latin weight behind an explicitly requested primary face.
        let mut chain = vec![name];
        for fallback in ["NotoEmoji-Regular", "emoji-icon-font"] {
            if self.registry.definitions.font_data.contains_key(fallback) {
                chain.push(fallback.to_owned());
            }
        }
        self.registry
            .definitions
            .families
            .insert(face.clone(), chain);
        self.registry.faces.insert(key, face);
        self.registry.families.insert(lower, family);
        Ok(())
    }

    /// Selects the family used when no family is authored or none of the
    /// authored families is registered; validated by `build`.
    pub fn set_default_family(&mut self, family: &str) {
        self.registry.default_family = Some(family.to_owned());
    }

    /// Declares a direct generic or authored alias; alias chains are unsupported.
    pub fn alias(&mut self, alias: &str, family: &str) {
        self.registry
            .aliases
            .insert(alias.to_ascii_lowercase(), family.to_owned());
    }

    /// Declares ordered glyph fallback faces with caller-asserted metadata.
    /// These are used only for missing glyphs, never to resolve a missing weight.
    pub fn set_fallback_faces(&mut self, family: &str, weight: u16, faces: Vec<(String, u16)>) {
        self.fallbacks.insert((family.to_owned(), weight), faces);
    }

    /// Freezes registration.
    ///
    /// # Errors
    /// * The default family, an alias target or a fallback face is not registered.
    /// * An alias shadows a registered family.
    ///
    /// # Panics
    /// * Internal registered-face and font-definition mappings are inconsistent.
    pub fn build(mut self) -> Result<FontRegistry, FontRegistrationError> {
        let registered = |registry: &FontRegistry, family: &str| {
            registry.families.get(&family.to_ascii_lowercase()).cloned()
        };
        if let Some(family) = self.registry.default_family.clone() {
            let canonical = registered(&self.registry, &family).ok_or_else(|| {
                FontRegistrationError(format!("missing default family {family:?}"))
            })?;
            self.registry.default_family = Some(canonical);
        }
        for (primary, fallbacks) in &self.fallbacks {
            let face = self
                .registry
                .faces
                .get(primary)
                .ok_or_else(|| {
                    FontRegistrationError(format!("missing fallback primary {primary:?}"))
                })?
                .clone();
            let mut names = Vec::new();
            for fallback in fallbacks {
                let fallback_face = self.registry.faces.get(fallback).ok_or_else(|| {
                    FontRegistrationError(format!("missing fallback face {fallback:?}"))
                })?;
                let name = self.registry.definitions.families[fallback_face][0].clone();
                names.push(name);
            }
            let chain = self
                .registry
                .definitions
                .families
                .get_mut(&face)
                .expect("registered family");
            chain.splice(1..1, names);
        }
        let aliases = std::mem::take(&mut self.registry.aliases);
        for (alias, target) in aliases {
            let Some(canonical) = registered(&self.registry, &target) else {
                return Err(FontRegistrationError(format!(
                    "invalid font alias {alias:?} -> {target:?}"
                )));
            };
            if alias.trim().is_empty() || self.registry.families.contains_key(&alias) {
                return Err(FontRegistrationError(format!(
                    "invalid font alias {alias:?} -> {target:?}"
                )));
            }
            self.registry.aliases.insert(alias, canonical);
        }
        Ok(self.registry)
    }
}

/// Applies the user-agent heading weight (`h1`–`h6 { font-weight: bold }`).
///
/// Run on fresh calculated clones before layout, so measurement and paint both
/// use the bold face. An authored weight on the heading wins; descendants inherit.
pub fn apply_user_agent_weights(roots: &mut [Container]) {
    let mut stack: Vec<&mut Container> = roots.iter_mut().collect();
    while let Some(node) = stack.pop() {
        if matches!(node.element, Element::Heading { .. }) && node.font_weight.is_none() {
            node.font_weight = Some(FontWeight::Bold);
        }
        stack.extend(node.children.iter_mut());
    }
}

fn registry_id() -> egui::Id {
    egui::Id::unique("hyperchad-native-font-registry")
}

/// Shared ASCII whitespace policy. NBSP and other Unicode spaces are retained.
#[must_use]
pub fn normalize_whitespace(text: &str, policy: WhiteSpace) -> String {
    match policy {
        WhiteSpace::Preserve | WhiteSpace::PreserveWrap => text.to_owned(),
        WhiteSpace::Normal => {
            let mut result = String::new();
            let mut previous_space = false;
            for character in text.chars() {
                let space = matches!(character, ' ' | '\t' | '\n' | '\r' | '\u{000c}');
                if !space || !previous_space {
                    result.push(if space { ' ' } else { character });
                }
                previous_space = space;
            }
            result
        }
    }
}

/// Constructs the same intrinsic shaping job for measurement and paint.
///
/// # Errors
/// * Wrap width is negative, NaN or negative infinity.
/// * Size is nonpositive or nonfinite.
pub fn layout_job(
    registry: &FontRegistry,
    text: &str,
    families: Option<&[String]>,
    weight: Option<u16>,
    size: f32,
    wrap_width: f32,
    white_space: WhiteSpace,
) -> Result<LayoutJob, String> {
    if wrap_width.is_nan() || wrap_width < 0.0 {
        return Err("native wrap width must be nonnegative or positive infinity".to_owned());
    }
    let font = registry.resolve(families, weight, size)?;
    let width = if white_space == WhiteSpace::Preserve {
        f32::INFINITY
    } else {
        wrap_width
    };
    let mut job = LayoutJob::simple(
        normalize_whitespace(text, white_space),
        font,
        Color32::WHITE,
        width,
    );
    job.round_output_to_gui = false;
    Ok(job)
}

/// Shapes `job` with CSS `overflow-wrap`, for measurement and paint alike.
///
/// egui wraps at word boundaries and, when a word is wider than its row,
/// breaks the word where it overflows: CSS `break-word` and `anywhere`.
/// With `normal` (the CSS default, `None`) a word is never broken; it
/// overflows its row instead. When egui broke a word, the text is shaped
/// again with its line breaks placed greedily at the spaces of the unwrapped
/// line, each as a newline in place of the space (so a copied selection of
/// such text has newlines there). Single-row (ellipsized) jobs keep egui's
/// wrapping.
#[must_use]
pub fn shape(
    ctx: &egui::Context,
    job: LayoutJob,
    overflow_wrap: Option<OverflowWrap>,
) -> Arc<egui::Galley> {
    let wrap_width = job.wrap.max_width;
    let galley = ctx.fonts_mut(|fonts| fonts.layout_job(job.clone()));
    if matches!(
        overflow_wrap,
        Some(OverflowWrap::BreakWord | OverflowWrap::Anywhere)
    ) || !wrap_width.is_finite()
        || job.wrap.max_rows != usize::MAX
        || !breaks_a_word(&galley)
    {
        return galley;
    }
    let mut unwrapped = job.clone();
    unwrapped.wrap.max_width = f32::INFINITY;
    let line = ctx.fonts_mut(|fonts| fonts.layout_job(unwrapped.clone()));
    let Some(breaks) = space_breaks(&job.text, &line, wrap_width) else {
        return galley;
    };
    let mut text = job.text.into_bytes();
    for index in breaks {
        text[index] = b'\n';
    }
    let Ok(text) = String::from_utf8(text) else {
        return galley;
    };
    unwrapped.text = text;
    ctx.fonts_mut(|fonts| fonts.layout_job(unwrapped))
}

/// Whether egui ended a wrapped row inside a word: not after a space, a
/// hyphen or an ideographic character, where CSS may break.
fn breaks_a_word(galley: &egui::Galley) -> bool {
    galley
        .rows
        .iter()
        .zip(galley.rows.iter().skip(1))
        .any(|(row, next)| {
            !row.ends_with_newline
                && !next.glyphs.is_empty()
                && row.glyphs.last().is_some_and(|glyph| {
                    !glyph.chr.is_whitespace() && glyph.chr != '-' && u32::from(glyph.chr) < 0x2E80
                })
        })
}

/// Byte offsets in `text` of the spaces to break at so that no line of the
/// unwrapped `line` galley is wider than `wrap_width`, where possible:
/// greedy, like a browser. A word wider than the line stays whole.
/// `None` when the glyphs do not match the text.
fn space_breaks(text: &str, line: &egui::Galley, wrap_width: f32) -> Option<Vec<usize>> {
    let mut chars = text.char_indices().filter(|(_, c)| *c != '\n');
    let mut breaks = Vec::new();
    for row in &line.rows {
        let mut start = row.glyphs.first().map_or(0.0, |glyph| glyph.pos.x);
        // The latest space on this line, and where the next line would start.
        let mut candidate: Option<(usize, f32)> = None;
        for glyph in &row.glyphs {
            let (index, character) = chars.next()?;
            if character != glyph.chr {
                return None;
            }
            if character == ' ' {
                candidate = Some((index, glyph.max_x()));
            } else if glyph.max_x() - start > wrap_width
                && let Some((index, next)) = candidate.take()
            {
                breaks.push(index);
                start = next;
            }
        }
    }
    Some(breaks)
}

/// Builds an intrinsic job from the shared checked measurement contract.
///
/// Family and weight never fail: they fall back as in [`FontRegistry::resolve_face`].
///
/// # Errors
/// * Invalid logical size or wrap width, or a weight outside 1–1000.
pub fn request_job(
    registry: &FontRegistry,
    request: &TextMeasureRequest<'_>,
) -> Result<LayoutJob, TextMeasureError> {
    if !request.size.is_finite()
        || request.size <= 0.0
        || request.wrap_width.is_nan()
        || request.wrap_width < 0.0
        || matches!(request.weight, TextFontWeight::Absolute(weight) if !(1..=1000).contains(&weight))
    {
        return Err(TextMeasureError::InvalidRequest {
            message: "invalid native text size, wrap width or weight".to_owned(),
        });
    }
    let families = match request.family {
        TextFontFamily::CompatibilityDefault => None,
        TextFontFamily::Authored(families) => Some(families),
    };
    let weight = match request.weight {
        TextFontWeight::CompatibilityDefault => None,
        TextFontWeight::Absolute(weight) => Some(weight),
    };
    layout_job(
        registry,
        request.text,
        families,
        weight,
        request.size,
        request.wrap_width,
        request.whitespace.unwrap_or_default(),
    )
    .map_err(|message| TextMeasureError::InvalidRequest { message })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(registry: &FontRegistry, families: &[&str], weight: Option<u16>) -> (String, u16) {
        let families: Vec<String> = families.iter().map(|name| (*name).to_owned()).collect();
        let face = registry
            .resolve_face((!families.is_empty()).then_some(&families[..]), weight)
            .unwrap();
        (face.family, face.weight)
    }

    #[test]
    fn nearest_weight_follows_css_font_matching() {
        let inter = [300, 400, 500, 600, 700];
        for (desired, expected) in [
            (100, 300),
            (300, 300),
            (350, 300),
            (400, 400),
            (450, 500),
            (500, 500),
            (550, 600),
            (800, 700),
            (900, 700),
        ] {
            assert_eq!(nearest_weight(&inter, desired), Some(expected), "{desired}");
        }
        // 400 prefers 500 before lighter faces, then lighter before heavier.
        assert_eq!(nearest_weight(&[300, 500, 700], 400), Some(500));
        assert_eq!(nearest_weight(&[300, 700], 400), Some(300));
        assert_eq!(nearest_weight(&[300, 700], 500), Some(300));
        assert_eq!(nearest_weight(&[600, 700], 400), Some(600));
        // Below 400 prefers lighter; above 500 prefers heavier.
        assert_eq!(nearest_weight(&[200, 400], 300), Some(200));
        assert_eq!(nearest_weight(&[400], 300), Some(400));
        assert_eq!(nearest_weight(&[400, 800], 600), Some(800));
        assert_eq!(nearest_weight(&[400], 900), Some(400));
        assert_eq!(nearest_weight(&[300], 700), Some(300));
        assert_eq!(nearest_weight(&[], 400), None);
    }

    #[cfg(feature = "bundled-fonts")]
    #[test]
    fn inter_is_the_default_family_with_real_weights() {
        let registry = FontRegistry::bundled();
        assert_eq!(face(&registry, &[], None), ("Inter".to_owned(), 400));
        for weight in [300, 400, 500, 600, 700] {
            assert_eq!(
                face(&registry, &[], Some(weight)),
                ("Inter".to_owned(), weight)
            );
        }
        assert_eq!(face(&registry, &[], Some(900)), ("Inter".to_owned(), 700));
        assert_eq!(face(&registry, &[], Some(100)), ("Inter".to_owned(), 300));
        for generic in ["sans-serif", "system-ui", "serif", "SANS-SERIF"] {
            assert_eq!(
                face(&registry, &[generic], Some(600)),
                ("Inter".to_owned(), 600)
            );
        }
        // Distinct weights are distinct faces, used for measurement and paint.
        assert_ne!(
            registry.resolve(None, Some(400), 14.0).unwrap(),
            registry.resolve(None, Some(700), 14.0).unwrap()
        );
        assert_eq!(
            registry.resolve(None, None, 14.0).unwrap(),
            registry.resolve(None, Some(400), 14.0).unwrap()
        );
    }

    #[test]
    fn monospace_and_named_bundled_families_resolve() {
        let registry = FontRegistry::bundled();
        assert_eq!(
            face(&registry, &["monospace"], Some(700)),
            ("Hack".to_owned(), 400)
        );
        assert_eq!(
            face(&registry, &["Fira Code", "monospace"], None),
            ("Hack".to_owned(), 400)
        );
        assert_eq!(
            face(&registry, &["\"ubuntu light\""], None),
            ("Ubuntu Light".to_owned(), 300)
        );
    }

    #[test]
    fn unknown_family_falls_back_to_the_default_family() {
        let registry = FontRegistry::bundled();
        let families = ["Missing Sans".to_owned()];
        let resolved = registry.resolve_face(Some(&families), Some(700)).unwrap();
        assert!(resolved.family_fallback);
        assert_eq!(resolved.family, DEFAULT_FAMILY);
        assert_eq!(
            registry.resolve(Some(&families), Some(700), 14.0).unwrap(),
            registry.resolve(None, Some(700), 14.0).unwrap()
        );
        // The warning is recorded once per family list.
        assert!(registry.resolve_face(Some(&families), None).is_ok());
        assert_eq!(registry.warned.lock().unwrap().len(), 1);
        assert!(
            !registry
                .resolve_face(Some(&["sans-serif".to_owned()]), None)
                .unwrap()
                .family_fallback
        );
    }

    #[test]
    fn custom_default_family_serves_unspecified_and_unknown_requests() {
        let bundled = FontDefinitions::default();
        let mut builder = FontRegistry::builder();
        builder
            .register_face(
                "Custom Mono",
                400,
                bundled.font_data["Hack"].as_ref().clone(),
            )
            .unwrap();
        builder.set_default_family("custom mono");
        let registry = builder.build().unwrap();
        assert_eq!(registry.compatibility_weight(), Some(400));
        let custom = registry
            .resolve(Some(&["Custom Mono".to_owned()]), Some(400), 14.0)
            .unwrap();
        assert_eq!(registry.resolve(None, None, 14.0).unwrap(), custom);
        assert_eq!(registry.resolve(None, Some(700), 14.0).unwrap(), custom);
        assert_eq!(
            registry
                .resolve(Some(&["Missing".to_owned()]), Some(300), 14.0)
                .unwrap(),
            custom
        );
    }

    #[test]
    fn registration_rejects_invalid_metadata() {
        let bundled = FontDefinitions::default();
        let hack = || bundled.font_data["Hack"].as_ref().clone();
        let mut builder = FontRegistry::builder();
        builder.register_face("A", 400, hack()).unwrap();
        assert!(builder.register_face("a", 400, hack()).is_err());
        assert!(builder.register_face("A", 950, hack()).is_err());
        assert!(builder.register_face(" ", 400, hack()).is_err());
        builder.set_default_family("missing");
        assert!(builder.build().is_err());
        let mut builder = FontRegistry::builder();
        builder.register_face("A", 400, hack()).unwrap();
        builder.alias("a", "A");
        assert!(builder.build().is_err(), "an alias cannot shadow a family");
    }

    #[test]
    fn empty_registry_uses_egui_proportional() {
        let registry = FontRegistry::builder().build().unwrap();
        assert_eq!(
            registry.resolve(None, Some(700), 14.0).unwrap().family,
            FontFamily::Proportional
        );
        assert!(registry.resolve(None, None, 0.0).is_err());
    }

    #[test]
    fn whitespace_policy_and_logical_rounding_are_shared() {
        let registry = FontRegistry::bundled();
        for policy in [
            WhiteSpace::Normal,
            WhiteSpace::Preserve,
            WhiteSpace::PreserveWrap,
        ] {
            let job =
                layout_job(&registry, " a\n b\u{a0}c ", None, None, 14.0, 20.0, policy).unwrap();
            assert!(!job.round_output_to_gui);
            if policy == WhiteSpace::Normal {
                assert_eq!(job.text, " a b\u{a0}c ");
            } else {
                assert_eq!(job.text, " a\n b\u{a0}c ");
            }
            assert_eq!(
                job.wrap.max_width.is_infinite(),
                policy == WhiteSpace::Preserve
            );
        }
    }

    #[test]
    fn headings_default_to_bold_unless_a_weight_is_authored() {
        use hyperchad_transformer::HeaderSize;
        let heading = |weight| Container {
            element: Element::Heading {
                size: HeaderSize::H2,
            },
            font_weight: weight,
            children: vec![Container::default()],
            ..Container::default()
        };
        let mut roots = vec![
            Container {
                children: vec![heading(None)],
                ..Container::default()
            },
            heading(Some(FontWeight::Light)),
        ];
        apply_user_agent_weights(&mut roots);
        assert_eq!(roots[0].font_weight, None);
        assert_eq!(roots[0].children[0].font_weight, Some(FontWeight::Bold));
        assert_eq!(roots[0].children[0].children[0].font_weight, None);
        assert_eq!(roots[1].font_weight, Some(FontWeight::Light));
    }

    #[test]
    fn for_context_installs_the_bundled_registry_before_first_layout() {
        let ctx = egui::Context::default();
        ctx.begin_pass(egui::RawInput::default());
        let registry = FontRegistry::for_context(&ctx);
        assert!(registry.is_active(&ctx));
        assert!(Arc::ptr_eq(&registry, &FontRegistry::for_context(&ctx)));
        ctx.end_pass().drop_without_applying_deltas();
    }
}
