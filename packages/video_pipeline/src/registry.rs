//! The codec registry: which backend decodes or encodes, and why not the others (V2).

use std::fmt;

use moosicbox_video_pipeline_models::{
    Capabilities, EncoderSettings, InvalidSettings, Unsupported, VideoCodec, VideoStreamSpec,
};
use switchy_thread::sync::Arc;

use crate::{
    codec::{DecoderFactory, EncoderFactory, VideoDecoder, VideoEncoder},
    error::{ErrorKind, PipelineError, Result},
};

/// The order backends are tried in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendPreference {
    names: Vec<String>,
    only: bool,
}

impl BackendPreference {
    /// The order they were registered in.
    #[must_use]
    pub fn any() -> Self {
        Self::default()
    }

    /// Those in `names` first, in that order, then the others as registered.
    #[must_use]
    pub fn first(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            names: names.into_iter().map(Into::into).collect(),
            only: false,
        }
    }

    /// Those in `names`, in that order, and no others.
    #[must_use]
    pub fn only(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            only: true,
            ..Self::first(names)
        }
    }
}

/// A backend passed over, and why.
pub type Rejection = (String, Unsupported);

/// The backend that was chosen.
pub struct Selected<F: ?Sized, C: ?Sized> {
    /// The backend's name.
    pub backend: String,
    /// The backend, for opening more codecs like this one.
    pub factory: Arc<F>,
    /// The codec it opened.
    pub codec: Box<C>,
    /// The backends preferred to it, and why they could not take the job.
    pub rejected: Vec<Rejection>,
}

impl<F: ?Sized, C: ?Sized> fmt::Debug for Selected<F, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Selected")
            .field("backend", &self.backend)
            .field("rejected", &self.rejected)
            .finish_non_exhaustive()
    }
}

/// A decoder and where it came from.
pub type SelectedDecoder = Selected<dyn DecoderFactory, dyn VideoDecoder>;
/// An encoder and where it came from.
pub type SelectedEncoder = Selected<dyn EncoderFactory, dyn VideoEncoder>;

/// Why no backend was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectError {
    /// The encoder settings contradict themselves, so no backend could take them.
    InvalidSettings(InvalidSettings),
    /// The stream's decoder configuration is for another codec than the stream.
    MismatchedConfig {
        /// The stream's codec.
        codec: VideoCodec,
        /// The configuration's codec.
        config: VideoCodec,
    },
    /// Every backend was tried in vain.
    NoBackend {
        /// The codec asked for.
        codec: VideoCodec,
        /// Each backend in the order tried, and why it could not take the job.
        rejected: Vec<Rejection>,
    },
}

impl fmt::Display for SelectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSettings(invalid) => write!(f, "invalid encoder settings: {invalid}"),
            Self::MismatchedConfig { codec, config } => {
                write!(f, "a {codec} stream with a {config} configuration")
            }
            Self::NoBackend { codec, rejected } => {
                write!(f, "no backend for {codec}")?;
                if rejected.is_empty() {
                    return f.write_str(": none to try");
                }
                for (index, (backend, reason)) in rejected.iter().enumerate() {
                    let separator = if index == 0 { ':' } else { ';' };
                    write!(f, "{separator} {backend} {reason}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SelectError {}

impl From<SelectError> for PipelineError {
    fn from(error: SelectError) -> Self {
        Self::from_source(ErrorKind::Unsupported, error)
    }
}

/// The codec backends a host has, each in its own crate behind a factory.
#[derive(Clone, Default)]
pub struct CodecRegistry {
    decoders: Vec<Arc<dyn DecoderFactory>>,
    encoders: Vec<Arc<dyn EncoderFactory>>,
}

impl fmt::Debug for CodecRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let decoders: Vec<_> = self.decoders.iter().map(|d| d.name()).collect();
        let encoders: Vec<_> = self.encoders.iter().map(|e| e.name()).collect();
        f.debug_struct("CodecRegistry")
            .field("decoders", &decoders)
            .field("encoders", &encoders)
            .finish()
    }
}

/// What the two kinds of factory have in common.
trait Backend {
    fn name(&self) -> &'static str;
    fn availability(&self) -> Result<(), Unsupported>;
}

impl Backend for dyn DecoderFactory {
    fn name(&self) -> &'static str {
        DecoderFactory::name(self)
    }

    fn availability(&self) -> Result<(), Unsupported> {
        DecoderFactory::availability(self)
    }
}

impl Backend for dyn EncoderFactory {
    fn name(&self) -> &'static str {
        EncoderFactory::name(self)
    }

    fn availability(&self) -> Result<(), Unsupported> {
        EncoderFactory::availability(self)
    }
}

/// Opens a codec with the first of `backends`, in the order of `preference`, for which
/// `open` succeeds.
fn select<F: Backend + ?Sized, C: ?Sized>(
    backends: &[Arc<F>],
    preference: &BackendPreference,
    codec: VideoCodec,
    mut open: impl FnMut(&F) -> Result<Box<C>, Unsupported>,
) -> Result<Selected<F, C>, SelectError> {
    let named = preference.names.iter().map(|name| {
        let factory = backends.iter().find(|backend| backend.name() == name);
        (name.as_str(), factory)
    });
    let rest = backends
        .iter()
        .filter(|backend| {
            !preference.only && !preference.names.iter().any(|name| name == backend.name())
        })
        .map(|backend| (backend.name(), Some(backend)));
    let mut rejected = vec![];
    for (name, factory) in named.chain(rest) {
        let opened = factory
            .ok_or_else(|| Unsupported::Unavailable("not registered".to_string()))
            .and_then(|factory| {
                factory.availability()?;
                Ok((factory, open(factory)?))
            });
        match opened {
            Ok((factory, codec)) => {
                return Ok(Selected {
                    backend: name.to_string(),
                    factory: Arc::clone(factory),
                    codec,
                    rejected,
                });
            }
            Err(reason) => rejected.push((name.to_string(), reason)),
        }
    }
    Err(SelectError::NoBackend { codec, rejected })
}

/// A backend that fails to open a codec it claimed to handle is out of order here.
#[allow(clippy::needless_pass_by_value)] // for `map_err`
fn failed_to_open(error: PipelineError) -> Unsupported {
    Unsupported::Unavailable(error.to_string())
}

impl CodecRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a decoder backend after those registered before, or in place of the one with
    /// the same name.
    pub fn register_decoder(&mut self, factory: impl DecoderFactory + 'static) {
        let factory: Arc<dyn DecoderFactory> = Arc::new(factory);
        match self
            .decoders
            .iter_mut()
            .find(|d| d.name() == factory.name())
        {
            Some(existing) => *existing = factory,
            None => self.decoders.push(factory),
        }
    }

    /// Adds an encoder backend after those registered before, or in place of the one with
    /// the same name.
    pub fn register_encoder(&mut self, factory: impl EncoderFactory + 'static) {
        let factory: Arc<dyn EncoderFactory> = Arc::new(factory);
        match self
            .encoders
            .iter_mut()
            .find(|e| e.name() == factory.name())
        {
            Some(existing) => *existing = factory,
            None => self.encoders.push(factory),
        }
    }

    /// What every decoder backend can do, in the order registered.
    #[must_use]
    pub fn decoder_capabilities(&self) -> Vec<Capabilities> {
        self.decoders.iter().map(|d| d.capabilities()).collect()
    }

    /// What every encoder backend can do, in the order registered.
    #[must_use]
    pub fn encoder_capabilities(&self) -> Vec<Capabilities> {
        self.encoders.iter().map(|e| e.capabilities()).collect()
    }

    /// Opens a decoder for `stream` with the first backend, in the order of `preference`,
    /// that can take it.
    ///
    /// # Errors
    ///
    /// * [`SelectError::MismatchedConfig`] if the stream's configuration is for another
    ///   codec
    /// * [`SelectError::NoBackend`], with every backend's reason, if none can
    pub fn open_decoder(
        &self,
        stream: &VideoStreamSpec,
        preference: &BackendPreference,
    ) -> Result<SelectedDecoder, SelectError> {
        if let Some(config) = &stream.config
            && !stream.config_matches_codec()
        {
            return Err(SelectError::MismatchedConfig {
                codec: stream.codec,
                config: config.codec(),
            });
        }
        select(&self.decoders, preference, stream.codec, |factory| {
            factory.capabilities().check_decode(stream)?;
            factory.open(stream).map_err(failed_to_open)
        })
    }

    /// Opens an encoder with `settings` with the first backend, in the order of
    /// `preference`, that can take them exactly.
    ///
    /// # Errors
    ///
    /// * [`SelectError::InvalidSettings`] if the settings contradict themselves
    /// * [`SelectError::NoBackend`], with every backend's reason, if none can
    pub fn open_encoder(
        &self,
        settings: &EncoderSettings,
        preference: &BackendPreference,
    ) -> Result<SelectedEncoder, SelectError> {
        settings.validate().map_err(SelectError::InvalidSettings)?;
        select(&self.encoders, preference, settings.codec, |factory| {
            factory.capabilities().check_encode(settings)?;
            factory.open(settings).map_err(failed_to_open)
        })
    }

    /// Like [`CodecRegistry::open_encoder`], but a backend may also take the same samples in
    /// another plane layout (NV12 for planar 4:2:0, P010 for its 10-bit form), which
    /// hardware encoders often insist on. Returns the settings it was opened with: their
    /// pixel format is the one to give it.
    ///
    /// # Errors
    ///
    /// * See [`CodecRegistry::open_encoder`]
    pub fn open_encoder_any_layout(
        &self,
        settings: &EncoderSettings,
        preference: &BackendPreference,
    ) -> Result<(SelectedEncoder, EncoderSettings), SelectError> {
        settings.validate().map_err(SelectError::InvalidSettings)?;
        let mut opened = *settings;
        let selected = select(&self.encoders, preference, settings.codec, |factory| {
            let capabilities = factory.capabilities();
            opened = *settings;
            let formats = &capabilities.pixel_formats;
            if !formats.contains(&settings.frame.format)
                && let Some(format) = formats
                    .iter()
                    .find(|format| format.planar() == settings.frame.format.planar())
            {
                opened.frame.format = *format;
            }
            capabilities.check_encode(&opened)?;
            factory.open(&opened).map_err(failed_to_open)
        })?;
        Ok((selected, opened))
    }
}
