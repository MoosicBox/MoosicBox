//! Huffman decoding with the books of clause D.5.

use std::sync::LazyLock;

use crate::{
    DtsError,
    bits::BitReader,
    huffman_books::{self as books, Code},
};

const FAST_BITS: u32 = 8;

/// A code book prepared for decoding: codes of up to eight bits resolve with one lookup, longer
/// ones with a binary search over the sorted, left-justified codes.
#[derive(Debug)]
pub struct Book {
    fast: Box<[(i8, u8); 1 << FAST_BITS]>,
    starts: Vec<u16>,
    symbols: Vec<(i8, u8)>,
}

impl Book {
    fn new(codes: &[Code]) -> Self {
        let mut sorted = codes
            .iter()
            .map(|&(level, length, code)| (code << (16 - u32::from(length)), (level, length)))
            .collect::<Vec<_>>();
        sorted.sort_unstable();
        let (starts, symbols): (Vec<_>, Vec<_>) = sorted.into_iter().unzip();
        let mut book = Self {
            fast: Box::new([(0, 0); 1 << FAST_BITS]),
            starts,
            symbols,
        };
        for prefix in 0..=u8::MAX {
            let symbol = book.search(u16::from(prefix) << 8);
            if u32::from(symbol.1) <= FAST_BITS {
                book.fast[usize::from(prefix)] = symbol;
            }
        }
        book
    }

    fn search(&self, bits: u16) -> (i8, u8) {
        // The first code is all zeros, so at least one start is not above `bits`.
        self.symbols[self.starts.partition_point(|&start| start <= bits) - 1]
    }

    pub fn read(&self, bits: &mut BitReader<'_>) -> Result<i32, DtsError> {
        let peeked = bits.peek16();
        let mut symbol = self.fast[usize::from(peeked >> 8)];
        if symbol.1 == 0 {
            symbol = self.search(peeked);
        }
        bits.skip(usize::from(symbol.1))?;
        Ok(i32::from(symbol.0))
    }
}

/// Every book the decoder uses, by purpose.
#[derive(Debug)]
pub struct Books {
    /// Bit allocation, by `BHUFF`.
    pub allocation: [Book; 5],
    /// Transient position, by `THUFF`.
    pub transition: [Book; 4],
    /// Scale factors, by `SHUFF`.
    pub scale: [Book; 5],
    /// Quantization indices, by bit allocation (from 1) and `SEL`.
    pub samples: [Vec<Book>; 10],
}

pub static BOOKS: LazyLock<Books> = LazyLock::new(|| {
    fn group<const N: usize>(books: [&[Code]; N]) -> Vec<Book> {
        books.into_iter().map(Book::new).collect()
    }
    Books {
        allocation: [
            &books::A12,
            &books::B12,
            &books::C12,
            &books::D12,
            &books::E12,
        ]
        .map(|codes| Book::new(codes)),
        transition: [&books::A4, &books::B4, &books::C4, &books::D4].map(|codes| Book::new(codes)),
        scale: [
            &books::SA129,
            &books::SB129,
            &books::SC129,
            &books::SD129,
            &books::SE129,
        ]
        .map(|codes| Book::new(codes)),
        samples: [
            group([&books::A3]),
            group([&books::A5, &books::B5, &books::C5]),
            group([&books::A7, &books::B7, &books::C7]),
            group([&books::A9, &books::B9, &books::C9]),
            group([&books::A13, &books::B13, &books::C13]),
            group([
                &books::A17,
                &books::B17,
                &books::C17,
                &books::D17,
                &books::E17,
                &books::F17,
                &books::G17,
            ]),
            group([
                &books::A25,
                &books::B25,
                &books::C25,
                &books::D25,
                &books::E25,
                &books::F25,
                &books::G25,
            ]),
            group([
                &books::A33,
                &books::B33,
                &books::C33,
                &books::D33,
                &books::E33,
                &books::F33,
                &books::G33,
            ]),
            group([
                &books::A65,
                &books::B65,
                &books::C65,
                &books::D65,
                &books::E65,
                &books::F65,
                &books::G65,
            ]),
            group([
                &books::A129,
                &books::B129,
                &books::C129,
                &books::D129,
                &books::E129,
                &books::F129,
                &books::G129,
            ]),
        ],
    }
});

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn every_book_is_complete_and_has_distinct_levels() {
        for codes in books::ALL {
            let space: u32 = codes
                .iter()
                .map(|&(_, length, _)| 1 << (16 - u32::from(length)))
                .sum();
            assert_eq!(space, 1 << 16);
            let levels = codes.iter().map(|code| code.0).collect::<BTreeSet<_>>();
            assert_eq!(levels.len(), codes.len());
        }
    }

    #[test]
    fn every_code_decodes_to_its_level() {
        for codes in books::ALL {
            let book = Book::new(codes);
            for &(level, length, code) in codes {
                let word = (code << (16 - u32::from(length))).to_be_bytes();
                let mut bits = BitReader::new(&word);
                assert_eq!(book.read(&mut bits).unwrap(), i32::from(level));
                assert_eq!(bits.position(), usize::from(length));
            }
        }
    }

    #[test]
    fn a_code_cut_off_by_the_end_is_an_error() {
        let book = Book::new(&books::A129);
        let mut bits = BitReader::new(&[]);
        assert!(book.read(&mut bits).is_err());
    }
}
