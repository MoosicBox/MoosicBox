//! Master playlists: what a title can be played as.

use std::{collections::BTreeSet, fmt::Write as _};

use moosicbox_video_pipeline_models::Rational;

use crate::{
    VERSION,
    error::Error,
    text::{quoted, uri_line},
};

/// The renditions of a title, for a player to pick from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MasterPlaylist {
    /// The audio to go with the variants, in groups.
    pub audio: Vec<AudioRendition>,
    /// The video to pick from by bandwidth. Players start with the first.
    ///
    /// To offer a rung with each of several audio groups (such as one per codec), list it once
    /// for each of them.
    pub variants: Vec<Variant>,
}

/// Audio with a playlist of its own (`EXT-X-MEDIA`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioRendition {
    /// The group the rendition is in. Its members are the same choice in other languages or
    /// mixes, and are encoded alike.
    pub group: String,
    /// The name to show, different for each member of the group.
    pub name: String,
    /// The language as a BCP 47 tag, when known.
    pub language: Option<String>,
    /// The number of channels, when known.
    pub channels: Option<u8>,
    /// Whether to play this one of the group unless the user picks another.
    pub default: bool,
    /// Whether a player may pick it by the user's language.
    pub autoselect: bool,
    /// Its media playlist.
    pub uri: String,
}

/// One version of the title's video (`EXT-X-STREAM-INF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    /// Its media playlist.
    pub uri: String,
    /// The most bits per second any segment takes, with those of the largest audio.
    pub bandwidth: u64,
    /// The average bits per second, with those of the audio.
    pub average_bandwidth: Option<u64>,
    /// The width and height to show it at.
    pub resolution: Option<(u32, u32)>,
    /// Frames per second.
    pub frame_rate: Option<Rational>,
    /// The codec strings of the video and of every audio it goes with (see
    /// [`codecs`](crate::codecs)).
    pub codecs: Vec<String>,
    /// The group of [`MasterPlaylist::audio`] to play with it.
    pub audio_group: Option<String>,
}

impl AudioRendition {
    /// The rendition `name` of group `group`, with nothing else known, that players may pick
    /// but do not by default.
    #[must_use]
    pub fn new(group: impl Into<String>, name: impl Into<String>, uri: impl Into<String>) -> Self {
        Self {
            group: group.into(),
            name: name.into(),
            language: None,
            channels: None,
            default: false,
            autoselect: true,
            uri: uri.into(),
        }
    }

    fn render(&self, out: &mut String) -> Result<(), Error> {
        if self.default && !self.autoselect {
            return Err(Error::Invalid("a default rendition is always autoselected"));
        }
        let yes_no = |x| if x { "YES" } else { "NO" };
        let mut line = Attributes::new("#EXT-X-MEDIA:");
        line.add("TYPE", "AUDIO");
        line.add_quoted("GROUP-ID", quoted("audio group", &self.group)?);
        line.add_quoted("NAME", quoted("audio name", &self.name)?);
        if let Some(language) = &self.language {
            line.add_quoted("LANGUAGE", quoted("language", language)?);
        }
        line.add("DEFAULT", yes_no(self.default));
        line.add("AUTOSELECT", yes_no(self.autoselect));
        if let Some(channels) = self.channels {
            if channels == 0 {
                return Err(Error::Invalid("audio without channels"));
            }
            line.add_quoted("CHANNELS", &channels.to_string());
        }
        line.add_quoted("URI", quoted("audio URI", &self.uri)?);
        line.end(out);
        Ok(())
    }
}

impl Variant {
    /// The variant at `uri` that takes up to `bandwidth` bits per second, with nothing else
    /// known.
    #[must_use]
    pub fn new(uri: impl Into<String>, bandwidth: u64) -> Self {
        Self {
            uri: uri.into(),
            bandwidth,
            average_bandwidth: None,
            resolution: None,
            frame_rate: None,
            codecs: vec![],
            audio_group: None,
        }
    }

    fn render(&self, out: &mut String) -> Result<(), Error> {
        if self.bandwidth == 0 || self.average_bandwidth.is_some_and(|x| x > self.bandwidth) {
            return Err(Error::Invalid(
                "a bandwidth of zero, or below the average one",
            ));
        }
        let mut line = Attributes::new("#EXT-X-STREAM-INF:");
        line.add("BANDWIDTH", &self.bandwidth.to_string());
        if let Some(bandwidth) = self.average_bandwidth {
            line.add("AVERAGE-BANDWIDTH", &bandwidth.to_string());
        }
        if !self.codecs.is_empty() {
            for codec in &self.codecs {
                quoted("codec", codec)?;
            }
            line.add_quoted("CODECS", &self.codecs.join(","));
        }
        if let Some((width, height)) = self.resolution {
            line.add("RESOLUTION", &format!("{width}x{height}"));
        }
        if let Some(rate) = self.frame_rate {
            line.add("FRAME-RATE", &decimal(rate));
        }
        if let Some(group) = &self.audio_group {
            line.add_quoted("AUDIO", quoted("audio group", group)?);
        }
        line.end(out);
        out.push_str(uri_line("variant URI", &self.uri)?);
        out.push('\n');
        Ok(())
    }
}

impl MasterPlaylist {
    /// The text of the playlist.
    ///
    /// # Errors
    ///
    /// * If there are no variants, or one names an audio group that does not exist
    /// * If two renditions of a group have one name, or both are the default, or the default is
    ///   not autoselected
    /// * If a bandwidth or number of channels is zero, or an average bandwidth is above the peak
    /// * If a text is empty, or has characters a playlist cannot hold
    pub fn render(&self) -> Result<String, Error> {
        if self.variants.is_empty() {
            return Err(Error::Invalid("a title without variants"));
        }
        let mut names = BTreeSet::new();
        let mut defaults = BTreeSet::new();
        for audio in &self.audio {
            if !names.insert((&audio.group, &audio.name)) {
                return Err(Error::Invalid("two renditions of a group have one name"));
            }
            if audio.default && !defaults.insert(&audio.group) {
                return Err(Error::Invalid("a group has two default renditions"));
            }
        }
        let mut out = format!("#EXTM3U\n#EXT-X-VERSION:{VERSION}\n#EXT-X-INDEPENDENT-SEGMENTS\n");
        for audio in &self.audio {
            audio.render(&mut out)?;
        }
        for variant in &self.variants {
            if let Some(group) = &variant.audio_group
                && !self.audio.iter().any(|x| x.group == *group)
            {
                return Err(Error::Invalid("a variant's audio group does not exist"));
            }
            variant.render(&mut out)?;
        }
        Ok(out)
    }
}

/// The attribute list of a tag.
struct Attributes {
    line: String,
    first: bool,
}

impl Attributes {
    fn new(tag: &str) -> Self {
        Self {
            line: tag.to_string(),
            first: true,
        }
    }

    fn add(&mut self, name: &str, value: &str) {
        if !std::mem::take(&mut self.first) {
            self.line.push(',');
        }
        // Writing to a string does not fail
        let _ = write!(self.line, "{name}={value}");
    }

    /// Adds `value`, which has been checked, in quotes.
    fn add_quoted(&mut self, name: &str, value: &str) {
        self.add(name, &format!("\"{value}\""));
    }

    fn end(self, out: &mut String) {
        out.push_str(&self.line);
        out.push('\n');
    }
}

/// `rate` with three decimals, as the standard asks.
fn decimal(rate: Rational) -> String {
    let den = u64::from(rate.den());
    let thousandths = (u64::from(rate.num()) * 1_000 + den / 2) / den;
    format!("{}.{:03}", thousandths / 1_000, thousandths % 1_000)
}
