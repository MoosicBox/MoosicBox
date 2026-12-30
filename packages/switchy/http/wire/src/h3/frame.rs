//! Frames (RFC 9114 section 7).

use super::{EXCESSIVE_LOAD, Error, FRAME_ERROR, FRAME_UNEXPECTED, put_varint, take_varint};

const DATA: u64 = 0x0;
const HEADERS: u64 = 0x1;
const CANCEL_PUSH: u64 = 0x3;
const SETTINGS: u64 = 0x4;
const PUSH_PROMISE: u64 = 0x5;
const GOAWAY: u64 = 0x7;
const MAX_PUSH_ID: u64 = 0xd;

/// A frame, or part of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Some of the content.
    Data(&'a [u8]),
    /// An encoded field section.
    Headers(Vec<u8>),
    /// Settings, by identifier.
    Settings(Vec<(u64, u64)>),
    /// The peer takes no more requests from this stream (or, of a client, pushes) on.
    GoAway(u64),
    /// A push is not wanted.
    CancelPush(u64),
    /// A push is promised, which only happens to who allowed it.
    PushPromise,
    /// How many pushes the client allows.
    MaxPushId(u64),
}

impl Frame<'_> {
    const fn kind(&self) -> u64 {
        match self {
            Self::Data(_) => DATA,
            Self::Headers(_) => HEADERS,
            Self::Settings(_) => SETTINGS,
            Self::GoAway(_) => GOAWAY,
            Self::CancelPush(_) => CANCEL_PUSH,
            Self::PushPromise => PUSH_PROMISE,
            Self::MaxPushId(_) => MAX_PUSH_ID,
        }
    }
}

/// Append the head of a [`Frame::Data`] whose content of `length` bytes follows.
pub fn encode_frame_head(length: usize, out: &mut Vec<u8>) {
    put_varint(DATA, out);
    put_varint(length as u64, out);
}

/// Append a frame.
pub fn encode_frame(frame: &Frame<'_>, out: &mut Vec<u8>) {
    let mut numbers = Vec::new();
    let payload = match frame {
        Frame::Data(bytes) => *bytes,
        Frame::Headers(bytes) => bytes,
        Frame::Settings(settings) => {
            for (identifier, value) in settings {
                put_varint(*identifier, &mut numbers);
                put_varint(*value, &mut numbers);
            }
            &numbers
        }
        Frame::GoAway(id) | Frame::CancelPush(id) | Frame::MaxPushId(id) => {
            put_varint(*id, &mut numbers);
            &numbers
        }
        Frame::PushPromise => &[],
    };
    put_varint(frame.kind(), out);
    put_varint(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

#[derive(Debug, Clone, Copy)]
struct Current {
    kind: u64,
    left: u64,
}

/// Takes the frames of one stream apart. Frames of unknown kinds are skipped.
#[derive(Debug)]
pub struct FrameReader {
    /// What came of a frame's head, or of a payload that is needed whole.
    buffer: Vec<u8>,
    current: Option<Current>,
    max_payload: usize,
}

impl FrameReader {
    /// A reader that takes no payload longer than `max_payload`, other than of data.
    #[must_use]
    pub const fn new(max_payload: usize) -> Self {
        Self {
            buffer: Vec::new(),
            current: None,
            max_payload,
        }
    }

    /// Take from the start of `input`, which moves on, until there is a frame. `None` if
    /// all was taken without one.
    ///
    /// # Errors
    ///
    /// * If the frames are malformed, of kinds that must not come, or too long
    pub fn next<'a>(&mut self, input: &mut &'a [u8]) -> Result<Option<Frame<'a>>, Error> {
        loop {
            let Some(current) = &mut self.current else {
                if !self.head(input)? {
                    return Ok(None);
                }
                continue;
            };
            let count = usize::try_from(current.left)
                .unwrap_or(usize::MAX)
                .min(input.len());
            let (bytes, rest) = input.split_at(count);
            *input = rest;
            current.left -= count as u64;
            let Current { kind, left } = *current;
            let is_whole = left == 0;
            if is_whole {
                self.current = None;
            }
            match kind {
                DATA if !bytes.is_empty() => return Ok(Some(Frame::Data(bytes))),
                HEADERS | SETTINGS | GOAWAY | CANCEL_PUSH | PUSH_PROMISE | MAX_PUSH_ID => {
                    self.buffer.extend_from_slice(bytes);
                    if is_whole {
                        return parse(kind, std::mem::take(&mut self.buffer)).map(Some);
                    }
                }
                _ => {}
            }
            if !is_whole {
                return Ok(None);
            }
        }
    }

    /// Take a frame's head. Returns whether it is there.
    fn head(&mut self, input: &mut &[u8]) -> Result<bool, Error> {
        while let Some((byte, rest)) = input.split_first() {
            self.buffer.push(*byte);
            *input = rest;
            let Some((kind, used)) = take_varint(&self.buffer) else {
                continue;
            };
            let Some((left, _)) = take_varint(&self.buffer[used..]) else {
                continue;
            };
            self.buffer.clear();
            // Those of HTTP/2 that have no counterpart (section 7.2.8).
            if matches!(kind, 0x2 | 0x6 | 0x8 | 0x9) {
                return Err(Error::new(FRAME_UNEXPECTED, "a frame of HTTP/2"));
            }
            let is_kept = matches!(
                kind,
                HEADERS | SETTINGS | GOAWAY | CANCEL_PUSH | PUSH_PROMISE | MAX_PUSH_ID
            );
            if is_kept && left > self.max_payload as u64 {
                return Err(Error::new(EXCESSIVE_LOAD, "a frame is too long"));
            }
            self.current = Some(Current { kind, left });
            return Ok(true);
        }
        Ok(false)
    }

    /// The stream ended.
    ///
    /// # Errors
    ///
    /// * If it ended within a frame
    pub const fn end(&self) -> Result<(), Error> {
        if self.current.is_some() || !self.buffer.is_empty() {
            return Err(Error::new(FRAME_ERROR, "a stream ends within a frame"));
        }
        Ok(())
    }
}

fn parse(kind: u64, payload: Vec<u8>) -> Result<Frame<'static>, Error> {
    const MALFORMED: Error = Error::new(FRAME_ERROR, "a malformed frame");
    let number = || match take_varint(&payload) {
        Some((number, used)) if used == payload.len() => Ok(number),
        _ => Err(MALFORMED),
    };
    Ok(match kind {
        HEADERS => Frame::Headers(payload),
        GOAWAY => Frame::GoAway(number()?),
        CANCEL_PUSH => Frame::CancelPush(number()?),
        MAX_PUSH_ID => Frame::MaxPushId(number()?),
        PUSH_PROMISE => Frame::PushPromise,
        _ => {
            let mut settings = Vec::new();
            let mut rest = &payload[..];
            while !rest.is_empty() {
                let (identifier, used) = take_varint(rest).ok_or(MALFORMED)?;
                rest = &rest[used..];
                let (value, used) = take_varint(rest).ok_or(MALFORMED)?;
                rest = &rest[used..];
                settings.push((identifier, value));
            }
            Frame::Settings(settings)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(pieces: &[&[u8]]) -> Result<(Vec<Frame<'static>>, Vec<u8>), Error> {
        let mut reader = FrameReader::new(100);
        let (mut frames, mut data) = (Vec::new(), Vec::new());
        for mut piece in pieces.iter().copied() {
            while let Some(frame) = reader.next(&mut piece)? {
                match frame {
                    Frame::Data(bytes) => data.extend_from_slice(bytes),
                    Frame::Headers(x) => frames.push(Frame::Headers(x)),
                    Frame::Settings(x) => frames.push(Frame::Settings(x)),
                    Frame::GoAway(x) => frames.push(Frame::GoAway(x)),
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(piece, []);
        }
        reader.end()?;
        Ok((frames, data))
    }

    #[test]
    fn frames_come_back_however_they_are_cut() {
        let sent = [
            Frame::Settings(vec![(1, 4096), (0x21, 1 << 40)]),
            Frame::Headers(b"fields".to_vec()),
            Frame::GoAway(400),
        ];
        let mut bytes = Vec::new();
        encode_frame(&sent[0], &mut bytes);
        encode_frame(&sent[1], &mut bytes);
        encode_frame(&Frame::Data(b""), &mut bytes);
        encode_frame(&Frame::Data(&[7; 300]), &mut bytes);
        // One of a kind nobody knows, longer than what is kept.
        put_varint(0x21 + 0x1f * 5, &mut bytes);
        put_varint(200, &mut bytes);
        bytes.extend_from_slice(&[1; 200]);
        encode_frame(&sent[2], &mut bytes);
        for size in [1, 2, 3, 7, 100, bytes.len()] {
            let pieces: Vec<_> = bytes.chunks(size).collect();
            let (frames, data) = frames(&pieces).unwrap();
            assert_eq!(frames, sent);
            assert_eq!(data, [7; 300]);
        }
        let cut = frames(&[&bytes[..bytes.len() - 1]]);
        assert_eq!(cut.unwrap_err().code, FRAME_ERROR);
    }

    #[test]
    fn what_is_wrong_is_refused() {
        for (bytes, code) in [
            (&[0x2, 0][..], FRAME_UNEXPECTED),
            (&[0x7, 0], FRAME_ERROR),
            (&[0x7, 2, 1, 1], FRAME_ERROR),
            (&[0x4, 1, 1], FRAME_ERROR),
            (&[0x1, 0x40, 101], EXCESSIVE_LOAD),
            (&[0x1], FRAME_ERROR),
        ] {
            assert_eq!(frames(&[bytes]).unwrap_err().code, code, "{bytes:?}");
        }
    }
}
