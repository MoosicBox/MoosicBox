//! Reading a file: its headers, its packets, and seeking.

use std::{
    collections::{BTreeSet, VecDeque},
    io::{Read, Seek},
    num::NonZeroU32,
    time::Duration,
};

use bytes::Bytes;
use moosicbox_video_pipeline_models::{Rational, Timestamp};

use crate::{
    block::{FLAG_DISCARDABLE, FLAG_INVISIBLE, FLAG_KEYFRAME, split_frames},
    ebml::{self, Element, Elements, Header, MAX_ID_LENGTH, MAX_SIZE_LENGTH, Stream},
    error::{Error, Result},
    ids,
    track::{Track, TrackKind},
};

/// The largest header element (Tracks, Cues, ...) read into memory.
const MAX_HEADER_SIZE: u64 = 16 * 1024 * 1024;
/// The largest block read into memory. Intra-coded 4K frames stay far below it.
const MAX_BLOCK_SIZE: u64 = 128 * 1024 * 1024;
/// The largest value of a number inside a cluster.
const MAX_NUMBER_SIZE: u64 = 8;

/// What a file's Info element says about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// The length of one timestamp tick in seconds (from `TimestampScale`), which all of the
    /// file's packet timestamps are in.
    pub time_base: Rational,
    /// The duration, when known.
    pub duration: Option<Duration>,
    /// The title.
    pub title: Option<String>,
    /// The library that wrote the file.
    pub muxing_app: Option<String>,
    /// The application that wrote the file.
    pub writing_app: Option<String>,
}

/// One entry of the file's seek index (Cues).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CuePoint {
    /// The timestamp of the indexed frame, a keyframe for video tracks.
    pub timestamp: Timestamp,
    /// The number of the track the frame belongs to.
    pub track: u64,
    /// Where in the file the frame's cluster starts, in bytes.
    pub cluster_offset: u64,
}

/// One frame of one track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The number of the track the frame belongs to.
    pub track: u64,
    /// When the frame is presented, in the file's time base.
    ///
    /// Packets come in decoding order, so timestamps of video with B-frames go back and
    /// forth. Frames after the first in a lace whose frame duration the file does not give
    /// repeat the timestamp of the first.
    pub timestamp: Timestamp,
    /// How long the frame lasts, in nanoseconds, when the file says.
    pub duration: Option<Timestamp>,
    /// Whether decoding can start here.
    pub keyframe: bool,
    /// Whether the frame is to be decoded but not presented.
    pub invisible: bool,
    /// Whether the frame may be dropped when decoding falls behind.
    pub discardable: bool,
    /// How much decoded sound to discard, in nanoseconds: from the end of the frame, or from
    /// its start when negative.
    pub discard_padding: Option<i64>,
    /// The frame.
    pub data: Bytes,
}

/// An open cluster.
#[derive(Debug, Clone, Copy)]
struct Cluster {
    offset: u64,
    /// Where it ends, `None` when its size is unknown.
    end: Option<u64>,
    /// Its timestamp in ticks, once read.
    timestamp: Option<u64>,
}

/// A block whose header has been read.
#[derive(Debug, Clone, Copy)]
struct Block {
    offset: u64,
    cluster_offset: u64,
    track: u64,
    ticks: i64,
    flags: u8,
    keyframe: bool,
    /// Its duration in ticks.
    duration: Option<u64>,
    discard_padding: Option<i64>,
    data_offset: u64,
    data_size: u64,
}

/// What a seek leaves out before the first packet of the track it was for.
#[derive(Debug, Clone, Copy)]
struct Skip {
    track: u64,
    until: Timestamp,
}

/// Reads the tracks and packets of a Matroska or `WebM` file.
#[derive(Debug)]
pub struct Demuxer<R> {
    stream: Stream<R>,
    /// Where the Segment's data starts, which positions in the file are relative to.
    segment_start: u64,
    /// Where the Segment ends, `None` when its size is unknown.
    segment_end: Option<u64>,
    info: Info,
    tracks: Vec<Track>,
    /// The seek index in time order, `None` until found.
    cues: Option<Vec<CuePoint>>,
    first_cluster: Option<u64>,
    selected: Option<BTreeSet<u64>>,
    cluster: Option<Cluster>,
    /// Where the element after the current block starts, when the stream is elsewhere.
    resume: Option<u64>,
    /// Frames of the last block not returned yet.
    pending: VecDeque<Packet>,
    skip: Option<Skip>,
    finished: bool,
}

impl<R: Read + Seek> Demuxer<R> {
    /// Opens the file in `input`, reading its headers. `input` is read from its first byte,
    /// wherever it is now; it does not need its own buffering.
    ///
    /// # Errors
    ///
    /// * If reading or seeking `input` fails
    /// * If `input` is not a Matroska or `WebM` file, or one that needs a newer reader
    /// * If the headers are malformed, truncated, or too large, or name no tracks
    pub fn open(input: R) -> Result<Self> {
        let mut stream = Stream::new(input)?;
        read_ebml_header(&mut stream)?;
        let segment = loop {
            let header = stream.read_header()?;
            if header.id == ids::SEGMENT {
                break header;
            }
            // Only Void elements belong here
            stream.seek_to(header.known_end()?)?;
        };
        let mut demuxer = Self {
            segment_start: segment.data_offset,
            segment_end: segment.end()?,
            stream,
            info: Info {
                time_base: Rational::MILLISECONDS,
                duration: None,
                title: None,
                muxing_app: None,
                writing_app: None,
            },
            tracks: vec![],
            cues: None,
            first_cluster: None,
            selected: None,
            cluster: None,
            resume: None,
            pending: VecDeque::new(),
            skip: None,
            finished: false,
        };
        demuxer.read_headers()?;
        demuxer.rewind()?;
        Ok(demuxer)
    }

    /// What the file says about itself.
    #[must_use]
    pub const fn info(&self) -> &Info {
        &self.info
    }

    /// The tracks, in the order the file lists them.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// The track with number `number`.
    #[must_use]
    pub fn track(&self, number: u64) -> Option<&Track> {
        self.tracks.iter().find(|x| x.number == number)
    }

    /// The seek index in time order. Empty when the file has none, or when its header does
    /// not say where it is and no seek has looked for it yet.
    #[must_use]
    pub fn cues(&self) -> &[CuePoint] {
        self.cues.as_deref().unwrap_or_default()
    }

    /// Gives back the input, positioned anywhere.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.stream.into_inner()
    }

    /// Returns packets only of the tracks numbered `tracks` from now on. The data of other
    /// tracks is not read. A new demuxer returns the packets of all tracks.
    ///
    /// # Errors
    ///
    /// * If a number names no track; the selection then stays as it was
    pub fn select_tracks(&mut self, tracks: impl IntoIterator<Item = u64>) -> Result<()> {
        let tracks: BTreeSet<_> = tracks.into_iter().collect();
        if let Some(unknown) = tracks.iter().find(|x| self.track(**x).is_none()) {
            return Err(Error::NoSuchTrack(*unknown));
        }
        self.pending.retain(|x| tracks.contains(&x.track));
        self.selected = Some(tracks);
        Ok(())
    }

    /// The packets from here on, ending at the end of the file or of what can be read of it.
    pub const fn packets(&mut self) -> Packets<'_, R> {
        Packets { demuxer: self }
    }

    /// Reads the next packet, `None` at the end of the file.
    ///
    /// After an error inside one block (bad lacing or compression) the next call goes on
    /// with the block after it. After an error in the file's structure the position is lost,
    /// and the next call returns `None` until [`Self::seek`] or [`Self::rewind`].
    ///
    /// # Errors
    ///
    /// * If reading or seeking the input fails
    /// * If the file is truncated or malformed here
    /// * If the packet's track is encrypted or compressed in a way that is not supported (see
    ///   [`Track::is_readable`])
    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(packet) = self.pending.pop_front() {
                if self.skips(&packet) {
                    continue;
                }
                return Ok(Some(packet));
            }
            let Some(block) = self.next_block()? else {
                return Ok(None);
            };
            let selected = self
                .selected
                .as_ref()
                .is_none_or(|x| x.contains(&block.track));
            // A block of a track the file does not list cannot be interpreted.
            if selected && self.track(block.track).is_some() {
                self.read_frames(&block)?;
            }
        }
    }

    /// Goes back to the first packet of the file.
    ///
    /// # Errors
    ///
    /// * If seeking the input fails
    pub fn rewind(&mut self) -> Result<()> {
        // Without clusters that is the end, which knows whether something is missing
        self.go_to(self.first_cluster.unwrap_or_else(|| self.stream.length()))
    }

    /// Seeks for track `track`, or for the first video track (the first track when there is
    /// none), to its last keyframe at or before `to`.
    ///
    /// The next packet of that track is the keyframe, whose timestamp this returns. Packets of
    /// other tracks start with the cluster the keyframe is in. When there is no such keyframe
    /// the packets start from the beginning of the file, and this returns `None`.
    ///
    /// The file's index is used when it has one for the track; otherwise the file is scanned
    /// from the index's nearest entry, or from the start, reading only the headers of its
    /// blocks.
    ///
    /// # Errors
    ///
    /// * If `track` names no track
    /// * If reading or seeking the input fails
    pub fn seek(&mut self, to: Timestamp, track: Option<u64>) -> Result<Option<Timestamp>> {
        let track = match track {
            Some(number) => self.track(number).ok_or(Error::NoSuchTrack(number))?.number,
            None => self.default_track()?,
        };
        if self.cues.is_none() {
            self.cues = Some(self.find_cues()?);
        }
        let mut target = self
            .cues()
            .iter()
            .rfind(|x| x.track == track && x.timestamp <= to)
            .map(|x| (x.cluster_offset, x.timestamp));
        if let Some((offset, _)) = target
            && !self.is_element_at(offset, ids::CLUSTER)?
        {
            target = None;
        }
        if target.is_none() {
            // Any track's index entry is a shorter way to the time than the whole file is
            let near = self
                .cues()
                .iter()
                .rfind(|x| x.timestamp <= to)
                .map(|x| x.cluster_offset);
            for start in near.into_iter().chain(self.first_cluster) {
                target = self.scan_for_keyframe(start, track, to)?;
                if target.is_some() {
                    break;
                }
            }
        }
        let Some((offset, timestamp)) = target else {
            self.rewind()?;
            return Ok(None);
        };
        self.go_to(offset)?;
        self.skip = Some(Skip {
            track,
            until: timestamp,
        });
        Ok(Some(timestamp))
    }

    fn default_track(&self) -> Result<u64> {
        self.tracks
            .iter()
            .find(|x| x.kind == TrackKind::Video)
            .or_else(|| self.tracks.first())
            .map(|x| x.number)
            .ok_or(Error::NotMatroska("it has no tracks"))
    }

    /// Whether `packet` comes before where a seek went, updating what is left to skip.
    fn skips(&mut self, packet: &Packet) -> bool {
        let Some(skip) = self.skip.filter(|x| x.track == packet.track) else {
            return false;
        };
        // The index can be wrong about the time; then the next keyframe has to do.
        let reached =
            packet.timestamp == skip.until || (packet.keyframe && packet.timestamp > skip.until);
        if reached {
            self.skip = None;
        }
        !reached
    }

    /// Continues with the element at `offset`, directly in the Segment.
    fn go_to(&mut self, offset: u64) -> Result<()> {
        self.pending.clear();
        self.skip = None;
        self.cluster = None;
        self.resume = None;
        self.finished = false;
        self.stream.seek_to(offset)
    }

    /// Reads the frames of `block` into `pending`.
    fn read_frames(&mut self, block: &Block) -> Result<()> {
        // A block that cannot be read whole is left behind as one.
        self.stream.seek_to(block.data_offset)?;
        let data = self.stream.read_bytes(block.data_size, MAX_BLOCK_SIZE)?;
        let frames = split_frames(block.flags, &data, block.offset)?;
        let track = self
            .track(block.track)
            .ok_or(Error::NoSuchTrack(block.track))?;
        let base = self.info.time_base;
        let count = i64::try_from(frames.len()).unwrap_or(i64::MAX);
        let duration = block.duration.map_or_else(
            || {
                track
                    .default_duration
                    .and_then(|x| i64::try_from(x.as_nanos()).ok())
            },
            |ticks| {
                i64::try_from(ticks)
                    .ok()
                    .and_then(|x| Timestamp::new(x, base).rescale(Rational::NANOSECONDS))
                    .map(|x| x.ticks() / count)
            },
        );
        let mut packets = Vec::with_capacity(frames.len());
        for (index, data) in (0..).zip(frames) {
            let timestamp = duration
                .unwrap_or(0)
                .checked_mul(index)
                .map(|x| Timestamp::new(x, Rational::NANOSECONDS))
                .and_then(|x| Timestamp::new(block.ticks, base).checked_add(x))
                .ok_or_else(|| Error::invalid(block.offset, "a timestamp overflows"))?;
            packets.push(Packet {
                track: block.track,
                timestamp,
                duration: duration.map(|x| Timestamp::new(x, Rational::NANOSECONDS)),
                keyframe: block.keyframe,
                invisible: block.flags & FLAG_INVISIBLE != 0,
                discardable: block.flags & FLAG_DISCARDABLE != 0,
                discard_padding: block.discard_padding.filter(|_| index + 1 == count),
                data: track.decode_frame(data, block.offset)?,
            });
        }
        self.pending.extend(packets);
        Ok(())
    }

    /// Reads the header of the next block, `None` at the end of the file. After an error,
    /// there are no more.
    fn next_block(&mut self) -> Result<Option<Block>> {
        if self.finished {
            return Ok(None);
        }
        let block = self.find_block();
        self.finished = !matches!(block, Ok(Some(_)));
        block
    }

    fn find_block(&mut self) -> Result<Option<Block>> {
        if let Some(offset) = self.resume.take() {
            self.stream.seek_to(offset)?;
        }
        loop {
            let position = self.stream.position();
            if let Some(end) = self.cluster.and_then(|x| x.end)
                && position >= end
            {
                self.cluster = None;
            }
            if self.segment_end.is_some_and(|x| position >= x) {
                return Ok(None);
            }
            if position >= self.stream.length() {
                // Fine only if nothing says that there should be more
                let end = self.cluster.and_then(|x| x.end).or(self.segment_end);
                return end.map_or(Ok(None), |_| Err(Error::UnexpectedEof { offset: position }));
            }
            let header = self.stream.read_header()?;
            if let Some(cluster) = self.cluster {
                if cluster.end.is_none() && ids::ends_cluster(header.id) {
                    self.cluster = None;
                } else {
                    if let Some(block) = self.read_cluster_child(cluster, &header)? {
                        return Ok(Some(block));
                    }
                    continue;
                }
            }
            match header.id {
                ids::CLUSTER => {
                    let end = header.end()?;
                    if let (Some(end), Some(limit)) = (end, self.segment_end)
                        && end > limit
                    {
                        return Err(Error::invalid(
                            header.offset,
                            "a cluster is larger than its segment",
                        ));
                    }
                    self.cluster = Some(Cluster {
                        offset: header.offset,
                        end,
                        timestamp: None,
                    });
                }
                // Another file follows a segment of unknown size
                ids::EBML | ids::SEGMENT => return Ok(None),
                _ => self.stream.seek_to(header.known_end()?)?,
            }
        }
    }

    /// Reads the element at `header` in `cluster`, returning it when it is a block, and leaves
    /// the stream after it (or sets `resume` to there).
    fn read_cluster_child(&mut self, cluster: Cluster, header: &Header) -> Result<Option<Block>> {
        let end = header.known_end()?;
        if cluster.end.is_some_and(|x| end > x) {
            return Err(Error::invalid(
                header.offset,
                "an element is larger than its cluster",
            ));
        }
        if end > self.stream.length() {
            return Err(Error::UnexpectedEof {
                offset: header.offset,
            });
        }
        let block = match header.id {
            ids::TIMESTAMP => {
                let timestamp = self.read_unsigned(header)?;
                self.cluster = Some(Cluster {
                    timestamp: Some(timestamp),
                    ..cluster
                });
                None
            }
            ids::SIMPLE_BLOCK => Some(self.read_simple_block(cluster, header, end)?),
            ids::BLOCK_GROUP => self.read_block_group(cluster, header, end)?,
            _ => {
                self.stream.seek_to(end)?;
                None
            }
        };
        if block.is_some() {
            self.resume = Some(end);
        }
        Ok(block)
    }

    fn read_simple_block(&mut self, cluster: Cluster, header: &Header, end: u64) -> Result<Block> {
        let mut block = self.read_block_header(cluster, header, end)?;
        block.keyframe = block.flags & FLAG_KEYFRAME != 0;
        Ok(block)
    }

    fn read_block_group(
        &mut self,
        cluster: Cluster,
        group: &Header,
        end: u64,
    ) -> Result<Option<Block>> {
        let mut block = None;
        let mut duration = None;
        let mut discard_padding = None;
        let mut keyframe = true;
        while self.stream.position() < end {
            let header = self.stream.read_header()?;
            let child_end = header.known_end()?;
            if child_end > end {
                return Err(Error::invalid(
                    header.offset,
                    "an element is larger than its block group",
                ));
            }
            match header.id {
                ids::BLOCK => block = Some(self.read_block_header(cluster, &header, child_end)?),
                ids::BLOCK_DURATION => duration = Some(self.read_unsigned(&header)?),
                ids::REFERENCE_BLOCK => keyframe = false,
                ids::DISCARD_PADDING => {
                    let data = self.read_number(&header)?;
                    discard_padding = ebml::signed(&data);
                }
                _ => {}
            }
            self.stream.seek_to(child_end)?;
        }
        if self.stream.position() != end {
            return Err(Error::invalid(
                group.offset,
                "a block group ends inside an element",
            ));
        }
        Ok(block.map(|block| Block {
            offset: group.offset,
            keyframe,
            duration,
            discard_padding,
            // These two are only defined for a SimpleBlock
            flags: block.flags & !(FLAG_KEYFRAME | FLAG_DISCARDABLE),
            ..block
        }))
    }

    /// Reads what (Simple)Blocks start with: the track number, the timestamp relative to the
    /// cluster's, and flags.
    fn read_block_header(&mut self, cluster: Cluster, header: &Header, end: u64) -> Result<Block> {
        let (track, _) = self.stream.read_value()?;
        let [high, low, flags] = self.stream.read_array()?;
        let data_offset = self.stream.position();
        let data_size = end
            .checked_sub(data_offset)
            .ok_or_else(|| Error::invalid(header.offset, "a block is too small"))?;
        let ticks = cluster
            .timestamp
            .ok_or_else(|| Error::invalid(header.offset, "a block before its cluster's time"))?;
        let ticks = i64::try_from(ticks)
            .ok()
            .and_then(|x| x.checked_add(i64::from(i16::from_be_bytes([high, low]))))
            .ok_or_else(|| Error::invalid(header.offset, "a timestamp overflows"))?;
        Ok(Block {
            offset: header.offset,
            cluster_offset: cluster.offset,
            track,
            ticks,
            flags,
            keyframe: false,
            duration: None,
            discard_padding: None,
            data_offset,
            data_size,
        })
    }

    fn read_number(&mut self, header: &Header) -> Result<Bytes> {
        let size = header.known_end()? - header.data_offset;
        if size > MAX_NUMBER_SIZE {
            return Err(Error::invalid(
                header.offset,
                "an integer of more than 8 bytes",
            ));
        }
        self.stream.read_bytes(size, MAX_NUMBER_SIZE)
    }

    fn read_unsigned(&mut self, header: &Header) -> Result<u64> {
        let data = self.read_number(header)?;
        Ok(ebml::unsigned(&data, 0).unwrap_or(0))
    }

    /// The cluster and timestamp of the last keyframe of `track` at or before `to`, found by
    /// reading block headers from the cluster at `start`. What follows damage in the file is
    /// not found.
    fn scan_for_keyframe(
        &mut self,
        start: u64,
        track: u64,
        to: Timestamp,
    ) -> Result<Option<(u64, Timestamp)>> {
        if !self.is_element_at(start, ids::CLUSTER)? {
            return Ok(None);
        }
        self.go_to(start)?;
        let mut found = None;
        loop {
            let block = match self.next_block() {
                Ok(Some(block)) => block,
                Err(Error::Io(error)) => return Err(error.into()),
                Ok(None) | Err(_) => break,
            };
            if block.track != track || !block.keyframe {
                continue;
            }
            let timestamp = Timestamp::new(block.ticks, self.info.time_base);
            if timestamp > to {
                break;
            }
            found = Some((block.cluster_offset, timestamp));
        }
        Ok(found)
    }

    /// Whether an element with id `id` starts at `offset`.
    fn is_element_at(&mut self, offset: u64, id: u32) -> Result<bool> {
        if offset >= self.stream.length() {
            return Ok(false);
        }
        self.stream.seek_to(offset)?;
        match self.stream.read_header() {
            Ok(header) => Ok(header.id == id),
            Err(Error::Io(error)) => Err(error.into()),
            Err(_) => Ok(false),
        }
    }

    /// Reads the elements of the Segment up to the first cluster, and those the seek head
    /// says come later.
    fn read_headers(&mut self) -> Result<()> {
        let mut info = None;
        let mut tracks = None;
        let mut cues = None;
        let mut elsewhere = vec![];
        self.stream.seek_to(self.segment_start)?;
        while self.stream.position() < self.segment_end.unwrap_or(u64::MAX)
            && self.stream.position() < self.stream.length()
        {
            let header = self.stream.read_header()?;
            match header.id {
                ids::CLUSTER => {
                    self.first_cluster = Some(header.offset);
                    break;
                }
                ids::SEEK_HEAD => {
                    let data = self.read_element(&header)?;
                    self.read_seek_head(&data, header.data_offset, &mut elsewhere)?;
                }
                ids::INFO => info = Some((self.read_element(&header)?, header)),
                ids::TRACKS => tracks = Some((self.read_element(&header)?, header)),
                ids::CUES => cues = Some((self.read_element(&header)?, header)),
                ids::EBML | ids::SEGMENT => break,
                _ => self.stream.seek_to(header.known_end()?)?,
            }
        }
        // A seek head can point to a second one, which is then the whole index
        let more: Vec<_> = elsewhere
            .iter()
            .filter(|(id, _)| *id == ids::SEEK_HEAD)
            .map(|(_, offset)| *offset)
            .collect();
        for offset in more {
            if let Some((data, header)) = self.read_element_at(offset, ids::SEEK_HEAD)? {
                self.read_seek_head(&data, header.data_offset, &mut elsewhere)?;
            }
        }
        for (id, offset) in elsewhere {
            let slot = match id {
                ids::INFO => &mut info,
                ids::TRACKS => &mut tracks,
                ids::CUES => &mut cues,
                _ => continue,
            };
            if slot.is_none() {
                *slot = self.read_element_at(offset, id)?;
            }
        }
        if let Some((data, header)) = info {
            self.info = parse_info(&data, header.data_offset)?;
        }
        let (data, header) = tracks.ok_or(Error::NotMatroska("it has no tracks"))?;
        self.tracks = parse_tracks(&data, header.data_offset)?;
        // The file plays without its index, so a damaged one is like none
        self.cues = cues.and_then(|(data, header)| self.parse_cues(&data, header.data_offset).ok());
        Ok(())
    }

    fn read_element(&mut self, header: &Header) -> Result<Bytes> {
        let size = header.known_end()? - header.data_offset;
        self.stream.read_bytes(size, MAX_HEADER_SIZE)
    }

    /// The element with id `id` at `offset`, `None` when it is not there, or not whole.
    fn read_element_at(&mut self, offset: u64, id: u32) -> Result<Option<(Bytes, Header)>> {
        if !self.is_element_at(offset, id)? {
            return Ok(None);
        }
        self.stream.seek_to(offset)?;
        let header = self.stream.read_header()?;
        match self.read_element(&header) {
            Ok(data) => Ok(Some((data, header))),
            Err(Error::Io(error)) => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    /// Adds the ids and offsets in the file that a seek head lists to `entries`.
    fn read_seek_head(
        &self,
        data: &[u8],
        offset: u64,
        entries: &mut Vec<(u32, u64)>,
    ) -> Result<()> {
        for seek in Elements::new(data, offset) {
            let seek = seek?;
            if seek.id != ids::SEEK {
                continue;
            }
            let mut id = None;
            let mut position = None;
            for child in seek.children() {
                let child = child?;
                match child.id {
                    ids::SEEK_ID => id = u32::try_from(child.unsigned(0)?).ok(),
                    ids::SEEK_POSITION => {
                        position = self.segment_start.checked_add(child.unsigned(0)?);
                    }
                    _ => {}
                }
            }
            entries.extend(id.zip(position));
        }
        Ok(())
    }

    /// Looks for the Cues after the clusters, stepping over them, which takes clusters of
    /// known size. Without any the index is empty.
    fn find_cues(&mut self) -> Result<Vec<CuePoint>> {
        let Some(first) = self.first_cluster else {
            return Ok(vec![]);
        };
        self.stream.seek_to(first)?;
        let end = self
            .segment_end
            .unwrap_or(u64::MAX)
            .min(self.stream.length());
        while self.stream.position() < end {
            let step = self.stream.read_header().and_then(|header| {
                if header.id == ids::CUES {
                    let data = self.read_element(&header)?;
                    return self.parse_cues(&data, header.data_offset).map(Some);
                }
                self.stream.seek_to(header.known_end()?)?;
                Ok(None)
            });
            match step {
                Ok(Some(cues)) => return Ok(cues),
                Ok(None) => {}
                Err(Error::Io(error)) => return Err(error.into()),
                Err(_) => break,
            }
        }
        Ok(vec![])
    }

    fn parse_cues(&self, data: &[u8], offset: u64) -> Result<Vec<CuePoint>> {
        let mut cues = vec![];
        for point in Elements::new(data, offset) {
            let point = point?;
            if point.id != ids::CUE_POINT {
                continue;
            }
            let mut ticks = None;
            let mut positions = vec![];
            for child in point.children() {
                let child = child?;
                match child.id {
                    ids::CUE_TIME => ticks = i64::try_from(child.unsigned(0)?).ok(),
                    ids::CUE_TRACK_POSITIONS => {
                        positions.extend(self.parse_cue_position(&child)?);
                    }
                    _ => {}
                }
            }
            let Some(ticks) = ticks else { continue };
            cues.extend(
                positions
                    .into_iter()
                    .map(|(track, cluster_offset)| CuePoint {
                        timestamp: Timestamp::new(ticks, self.info.time_base),
                        track,
                        cluster_offset,
                    }),
            );
        }
        cues.sort_by_key(|x| x.timestamp.ticks());
        Ok(cues)
    }

    /// The track and the cluster's offset in the file.
    fn parse_cue_position(&self, element: &Element<'_>) -> Result<Option<(u64, u64)>> {
        let mut track = None;
        let mut position = None;
        for child in element.children() {
            let child = child?;
            match child.id {
                ids::CUE_TRACK => track = Some(child.unsigned(0)?),
                ids::CUE_CLUSTER_POSITION => {
                    position = self.segment_start.checked_add(child.unsigned(0)?);
                }
                _ => {}
            }
        }
        Ok(track.zip(position))
    }
}

/// The packets of a [`Demuxer`] from where it is, made by [`Demuxer::packets`].
#[derive(Debug)]
pub struct Packets<'a, R> {
    demuxer: &'a mut Demuxer<R>,
}

impl<R: Read + Seek> Iterator for Packets<'_, R> {
    type Item = Result<Packet>;

    fn next(&mut self) -> Option<Self::Item> {
        self.demuxer.next_packet().transpose()
    }
}

fn read_ebml_header<R: Read + Seek>(stream: &mut Stream<R>) -> Result<()> {
    const NOT_EBML: Error = Error::NotMatroska("it has no EBML header");
    let header = match stream.read_header() {
        Ok(header) if header.id == ids::EBML => header,
        Err(Error::Io(error)) => return Err(error.into()),
        _ => return Err(NOT_EBML),
    };
    let size = header.known_end()? - header.data_offset;
    let data = stream.read_bytes(size, MAX_HEADER_SIZE)?;
    let mut doc_type = String::new();
    for child in Elements::new(&data, header.data_offset) {
        let child = child?;
        match child.id {
            ids::DOC_TYPE => doc_type = child.string(),
            ids::EBML_READ_VERSION if child.unsigned(1)? > 1 => {
                return Err(Error::Unsupported("a newer version of EBML"));
            }
            ids::DOC_TYPE_READ_VERSION if child.unsigned(1)? > 4 => {
                return Err(Error::Unsupported("a newer version of Matroska"));
            }
            ids::EBML_MAX_ID_LENGTH if child.unsigned(4)? > MAX_ID_LENGTH as u64 => {
                return Err(Error::Unsupported("element ids of more than 4 bytes"));
            }
            ids::EBML_MAX_SIZE_LENGTH if child.unsigned(8)? > MAX_SIZE_LENGTH as u64 => {
                return Err(Error::Unsupported("element sizes of more than 8 bytes"));
            }
            _ => {}
        }
    }
    if matches!(doc_type.as_str(), "matroska" | "webm") {
        Ok(())
    } else {
        Err(Error::NotMatroska("it is another kind of EBML document"))
    }
}

fn parse_info(data: &[u8], offset: u64) -> Result<Info> {
    let mut scale = 1_000_000;
    let mut duration = None;
    let mut title = None;
    let mut muxing_app = None;
    let mut writing_app = None;
    for child in Elements::new(data, offset) {
        let child = child?;
        match child.id {
            ids::TIMESTAMP_SCALE => {
                scale = u32::try_from(child.unsigned(1_000_000)?).unwrap_or(0);
            }
            ids::DURATION => duration = Some(child.float()?),
            ids::TITLE => title = Some(child.string()),
            ids::MUXING_APP => muxing_app = Some(child.string()),
            ids::WRITING_APP => writing_app = Some(child.string()),
            _ => {}
        }
    }
    let scale = NonZeroU32::new(scale)
        .ok_or_else(|| Error::invalid(offset, "the timestamp scale is out of range"))?;
    Ok(Info {
        time_base: Rational::from_nonzero(scale, NonZeroU32::MIN.saturating_add(999_999_999)),
        duration: duration
            .filter(|x| *x > 0.0)
            .and_then(|x| Duration::try_from_secs_f64(x * f64::from(scale.get()) / 1e9).ok()),
        title,
        muxing_app,
        writing_app,
    })
}

fn parse_tracks(data: &[u8], offset: u64) -> Result<Vec<Track>> {
    let mut tracks: Vec<Track> = vec![];
    for child in Elements::new(data, offset) {
        let child = child?;
        if child.id != ids::TRACK_ENTRY {
            continue;
        }
        let track = Track::parse(&child)?;
        if tracks.iter().any(|x| x.number == track.number) {
            return Err(Error::invalid(child.offset, "two tracks have one number"));
        }
        tracks.push(track);
    }
    if tracks.is_empty() {
        return Err(Error::NotMatroska("it has no tracks"));
    }
    Ok(tracks)
}
