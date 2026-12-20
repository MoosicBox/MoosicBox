//! Streaming normalization over `char` iterators.

use std::iter::FusedIterator;

use crate::Form;
use crate::normalize::{Mode, entry_cp, finish, push_mode};

/// An iterator adapter yielding the normalized form of the `char`s of `I`.
///
/// It reads ahead one segment at a time: up to (and including) the next character that
/// cannot interact with what precedes it, so memory is bounded by the longest run of
/// combining characters in the input.
#[derive(Debug, Clone)]
pub struct Normalizer<I> {
    iter: I,
    mode: Mode,
    /// The boundary character that starts the next segment.
    pending: Option<char>,
    /// The normalized current segment, as buffer entries.
    buf: Vec<u32>,
    pos: usize,
}

impl<I: Iterator<Item = char>> Normalizer<I> {
    /// Normalizes `iter` to `form`.
    #[must_use]
    pub const fn new(iter: I, form: Form) -> Self {
        Self::with_mode(iter, form.mode())
    }

    /// Applies `toNFKC_Casefold` to `iter`.
    #[must_use]
    pub const fn nfkc_casefold(iter: I) -> Self {
        Self::with_mode(iter, Mode::NfkcCasefold)
    }

    /// Applies `toNFKC_Simple_Casefold` to `iter`.
    #[must_use]
    pub const fn nfkc_simple_casefold(iter: I) -> Self {
        Self::with_mode(iter, Mode::NfkcSimpleCasefold)
    }

    const fn with_mode(iter: I, mode: Mode) -> Self {
        Self {
            iter,
            mode,
            pending: None,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl<I: Iterator<Item = char>> Iterator for Normalizer<I> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        if let Some(&e) = self.buf.get(self.pos) {
            self.pos += 1;
            return char::from_u32(entry_cp(e));
        }
        let first = self.pending.take().or_else(|| self.iter.next())?;
        let mode = self.mode;
        let next = self.iter.next();
        // A boundary followed by a boundary (or the end) is a segment of one character that
        // is already normalized.
        let first_boundary = mode.is_boundary(first as u32);
        match next {
            None if first_boundary => return Some(first),
            Some(c) if first_boundary && mode.is_boundary(c as u32) => {
                self.pending = Some(c);
                return Some(first);
            }
            _ => {}
        }
        self.buf.clear();
        self.pos = 0;
        push_mode(first as u32, mode, &mut self.buf);
        let mut next = next;
        while let Some(c) = next {
            if mode.is_boundary(c as u32) {
                self.pending = Some(c);
                break;
            }
            push_mode(c as u32, mode, &mut self.buf);
            next = self.iter.next();
        }
        finish(&mut self.buf, mode);
        match self.buf.first() {
            Some(&e) => {
                self.pos = 1;
                char::from_u32(entry_cp(e))
            }
            // Everything mapped to nothing (`NFKC_Casefold` of default ignorables). The next
            // segment starts with a boundary, which maps to itself, so this recurses once.
            None => self.next(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.buf.len() - self.pos, None)
    }
}

impl<I: FusedIterator<Item = char>> FusedIterator for Normalizer<I> {}

/// Normalization adapters for `char` iterators.
pub trait NormalizeExt: Iterator<Item = char> + Sized {
    /// The NFC form of these characters.
    fn nfc(self) -> Normalizer<Self> {
        Normalizer::new(self, Form::Nfc)
    }

    /// The NFD form of these characters.
    fn nfd(self) -> Normalizer<Self> {
        Normalizer::new(self, Form::Nfd)
    }

    /// The NFKC form of these characters.
    fn nfkc(self) -> Normalizer<Self> {
        Normalizer::new(self, Form::Nfkc)
    }

    /// The NFKD form of these characters.
    fn nfkd(self) -> Normalizer<Self> {
        Normalizer::new(self, Form::Nfkd)
    }

    /// These characters in normalization form `form`.
    fn normalized(self, form: Form) -> Normalizer<Self> {
        Normalizer::new(self, form)
    }

    /// `toNFKC_Casefold` of these characters.
    fn nfkc_casefold(self) -> Normalizer<Self> {
        Normalizer::nfkc_casefold(self)
    }

    /// `toNFKC_Simple_Casefold` of these characters.
    fn nfkc_simple_casefold(self) -> Normalizer<Self> {
        Normalizer::nfkc_simple_casefold(self)
    }
}

impl<I: Iterator<Item = char>> NormalizeExt for I {}
