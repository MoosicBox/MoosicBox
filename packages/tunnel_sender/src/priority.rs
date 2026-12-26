//! Which outgoing tunnel messages go first.
//!
//! Everything the tunnel sends to the tunnel server shares one WebSocket
//! connection. While the connection is busy, waiting messages queue up, and a
//! [`PriorityPolicy`] decides which of them goes next. Each message belongs
//! to a [`TrafficClass`]; a class listed earlier in the policy goes before a
//! class listed later. Within a class smaller messages go first, except for
//! pings and WebSocket events: those keep their order, so an old event can't
//! arrive after a newer one that happens to be smaller.
//!
//! The default policy sends pings, then WebSocket events and replies, then
//! API responses, then pictures, then audio. A large file transfer then
//! doesn't hold up live updates, and a long track download doesn't hold up
//! the album covers on screen.
//!
//! HTTP responses are cut into numbered packets that the tunnel server puts
//! back in order, so sending packets out of order is safe.

use std::{fmt, str::FromStr};

use thiserror::Error;

/// A kind of message the tunnel sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrafficClass {
    /// Pings that keep the connection alive.
    Control,
    /// WebSocket events, such as playback updates, and replies to WebSocket
    /// requests.
    Ws,
    /// HTTP responses that aren't pictures or audio, such as album lists.
    Api,
    /// HTTP responses with pictures, such as album covers.
    Image,
    /// HTTP responses with audio, such as tracks being played or downloaded.
    Audio,
}

impl TrafficClass {
    /// Every class, in the default order.
    pub const ALL: [Self; 5] = [Self::Control, Self::Ws, Self::Api, Self::Image, Self::Audio];

    /// The name used for this class in a policy, such as `ws`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Control => "control",
            Self::Ws => "ws",
            Self::Api => "api",
            Self::Image => "image",
            Self::Audio => "audio",
        }
    }

    /// The class of the response to an HTTP request for `path`, such as
    /// `files/media` for audio.
    #[must_use]
    pub fn for_path(path: &str) -> Self {
        let path = path.trim_start_matches('/').to_ascii_lowercase();
        let segments = path.split('/').collect::<Vec<_>>();

        match segments.as_slice() {
            ["files", "media" | "silence"] | ["files", "media", "hls" | "dash", _] => Self::Audio,
            ["files", "albums" | "artists", _, _] => Self::Image,
            _ => Self::Api,
        }
    }
}

impl fmt::Display for TrafficClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A class name in a policy that isn't one of the [`TrafficClass`]es.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("Unknown traffic class '{0}'. Expected one of: control, ws, api, image, audio")]
pub struct ParseTrafficClassError(String);

impl FromStr for TrafficClass {
    type Err = ParseTrafficClassError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let name = s.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|class| class.name() == name)
            .ok_or_else(|| ParseTrafficClassError(s.trim().to_string()))
    }
}

/// Bits of a priority given to the message's size. The class goes in the
/// bits above, so any message of a class goes before every message of a
/// later class. 28 bits leaves room for the class in a 32-bit `usize`.
const SIZE_BITS: u32 = 28;
const MAX_SIZE: usize = (1 << SIZE_BITS) - 1;

/// Decides which waiting tunnel message goes next.
///
/// Read from a list of class names, highest first, such as
/// `control,ws,api,image,audio` (the default). Classes left out go after the
/// listed ones, in the default order. `size` gives every class the same
/// rank, so only size decides, which is how the tunnel used to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriorityPolicy {
    /// Each class's rank, by [`TrafficClass`] position in
    /// [`TrafficClass::ALL`]: higher goes first.
    ranks: [usize; TrafficClass::ALL.len()],
    /// Whether size decides between any two messages.
    size_only: bool,
}

impl Default for PriorityPolicy {
    fn default() -> Self {
        Self::ordered(&TrafficClass::ALL)
    }
}

impl PriorityPolicy {
    /// A policy that sends the `order`ed classes first, highest first, then
    /// any left out in the default order.
    #[must_use]
    pub fn ordered(order: &[TrafficClass]) -> Self {
        let mut full = Vec::with_capacity(TrafficClass::ALL.len());
        for class in order.iter().chain(TrafficClass::ALL.iter()) {
            if !full.contains(class) {
                full.push(*class);
            }
        }

        let mut ranks = [0; TrafficClass::ALL.len()];
        for (position, class) in full.iter().enumerate() {
            ranks[Self::index(*class)] = full.len() - position;
        }
        Self {
            ranks,
            size_only: false,
        }
    }

    /// A policy where only size decides: smaller messages go first,
    /// whatever their class.
    #[must_use]
    pub const fn size_only() -> Self {
        Self {
            ranks: [1; TrafficClass::ALL.len()],
            size_only: true,
        }
    }

    /// The classes from highest to lowest. Classes that share a rank are
    /// listed together in the default order.
    #[must_use]
    pub fn order(&self) -> Vec<TrafficClass> {
        let mut order = TrafficClass::ALL.to_vec();
        order.sort_by_key(|class| std::cmp::Reverse(self.ranks[Self::index(*class)]));
        order
    }

    fn index(class: TrafficClass) -> usize {
        TrafficClass::ALL
            .iter()
            .position(|x| *x == class)
            .unwrap_or_default()
    }

    /// The priority of a message of `class` that is `size` bytes long:
    /// higher goes first, and of two that are equal the older one.
    #[must_use]
    pub fn priority(&self, class: TrafficClass, size: usize) -> usize {
        let rank = self.ranks[Self::index(class)];
        let keeps_order = matches!(class, TrafficClass::Control | TrafficClass::Ws);
        let size = if keeps_order && !self.size_only {
            0
        } else {
            size
        };
        (rank << SIZE_BITS) | (MAX_SIZE - size.min(MAX_SIZE))
    }
}

impl fmt::Display for PriorityPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if *self == Self::size_only() {
            return f.write_str("size");
        }
        let order = self.order();
        let names = order.iter().map(|class| class.name()).collect::<Vec<_>>();
        f.write_str(&names.join(","))
    }
}

impl FromStr for PriorityPolicy {
    type Err = ParseTrafficClassError;

    /// Reads a policy: `size`, or class names separated by commas, highest
    /// first. An empty value is the default policy.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("size") {
            return Ok(Self::size_only());
        }
        let order = s
            .split(',')
            .filter(|name| !name.trim().is_empty())
            .map(str::parse)
            .collect::<Result<Vec<TrafficClass>, _>>()?;
        Ok(Self::ordered(&order))
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn classes_by_path() {
        assert_eq!(TrafficClass::for_path("files/media"), TrafficClass::Audio);
        assert_eq!(TrafficClass::for_path("/FILES/Media"), TrafficClass::Audio);
        // The old track route is gone
        assert_eq!(TrafficClass::for_path("files/track"), TrafficClass::Api);
        assert_eq!(TrafficClass::for_path("files/silence"), TrafficClass::Audio);
        assert_eq!(
            TrafficClass::for_path("files/media/hls/3.m4s"),
            TrafficClass::Audio
        );
        assert_eq!(
            TrafficClass::for_path("files/media/dash/manifest.mpd"),
            TrafficClass::Audio
        );
        assert_eq!(
            TrafficClass::for_path("files/albums/12/300x300"),
            TrafficClass::Image
        );
        assert_eq!(
            TrafficClass::for_path("files/artists/12/source"),
            TrafficClass::Image
        );
        assert_eq!(
            TrafficClass::for_path("files/media/info"),
            TrafficClass::Api
        );
        assert_eq!(TrafficClass::for_path("menu/albums"), TrafficClass::Api);
        assert_eq!(TrafficClass::for_path(""), TrafficClass::Api);
    }

    #[test]
    fn the_default_sends_live_traffic_before_bulk_traffic() {
        let policy = PriorityPolicy::default();
        assert_eq!(policy.order(), TrafficClass::ALL.to_vec());

        let ping = policy.priority(TrafficClass::Control, 0);
        let event = policy.priority(TrafficClass::Ws, 4096);
        let api = policy.priority(TrafficClass::Api, 65536);
        let cover = policy.priority(TrafficClass::Image, 1024);
        let audio = policy.priority(TrafficClass::Audio, 10);
        assert!(ping > event, "{ping} > {event}");
        assert!(event > api, "{event} > {api}");
        assert!(api > cover, "{api} > {cover}");
        assert!(cover > audio, "{cover} > {audio}");
    }

    #[test]
    fn within_a_class_smaller_messages_go_first() {
        let policy = PriorityPolicy::default();
        assert!(policy.priority(TrafficClass::Api, 10) > policy.priority(TrafficClass::Api, 65536));
        // Sizes beyond what fits are treated as the largest
        assert_eq!(
            policy.priority(TrafficClass::Api, usize::MAX),
            policy.priority(TrafficClass::Api, MAX_SIZE)
        );
        assert!(
            policy.priority(TrafficClass::Api, usize::MAX)
                > policy.priority(TrafficClass::Image, 0)
        );
    }

    #[test]
    fn events_keep_their_order_whatever_their_size() {
        let policy = PriorityPolicy::default();
        assert_eq!(
            policy.priority(TrafficClass::Ws, 10),
            policy.priority(TrafficClass::Ws, 1_000_000)
        );
    }

    #[test]
    fn size_only_ignores_the_class() {
        let policy = PriorityPolicy::size_only();
        assert!(policy.priority(TrafficClass::Audio, 10) > policy.priority(TrafficClass::Ws, 4096));
        assert_eq!(
            policy.priority(TrafficClass::Audio, 10),
            policy.priority(TrafficClass::Control, 10)
        );
    }

    #[test]
    fn policies_are_read_from_class_names() {
        let policy: PriorityPolicy = "audio, ws".parse().unwrap();
        assert_eq!(
            policy.order(),
            vec![
                TrafficClass::Audio,
                TrafficClass::Ws,
                TrafficClass::Control,
                TrafficClass::Api,
                TrafficClass::Image,
            ]
        );
        assert_eq!(policy.to_string(), "audio,ws,control,api,image");

        assert_eq!(
            "SIZE".parse::<PriorityPolicy>().unwrap(),
            PriorityPolicy::size_only()
        );
        assert_eq!(PriorityPolicy::size_only().to_string(), "size");
        assert_eq!(
            "".parse::<PriorityPolicy>().unwrap(),
            PriorityPolicy::default()
        );
        assert_eq!(
            "ws,video".parse::<PriorityPolicy>(),
            Err(ParseTrafficClassError("video".to_string()))
        );
    }

    #[test]
    fn a_repeated_class_keeps_its_first_place() {
        let policy: PriorityPolicy = "image,ws,image".parse().unwrap();
        assert_eq!(policy.order()[..2], [TrafficClass::Image, TrafficClass::Ws]);
    }
}
