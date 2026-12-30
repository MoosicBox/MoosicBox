//! The three code books of the most significant part of samples.
//!
//! Every book has a few short codes for the values around zero that start with a one. The
//! other codes hold a run of zeros, whose length counts outward from there, below or above.

use crate::{TrueHdError, bits::BitReader};

/// Values and code lengths by the next nine bits. Nine bits without a code have length zero.
type Book = [(i8, u8); 512];

/// `first` is the lowest value of the codes that count upward, `width` the bits after the one
/// of a short code.
#[allow(clippy::cast_possible_truncation)] // small numbers
const fn book(first: i8, width: u32) -> Book {
    let mut book = [(0, 0); 512];
    let mut index = 0;
    while index < 512 {
        let code = index as u32;
        book[index] = if code & 0x100 != 0 {
            let value = (code & 0xff) >> (8 - width);
            (value as i8, 1 + width as u8)
        } else {
            // Zeros after the bit that tells the direction.
            let run = (code & 0x7f).leading_zeros() - 25;
            let length = if run < 7 { 3 + run as u8 } else { 0 };
            if code & 0x80 != 0 {
                (first + run as i8, length)
            } else {
                (-1 - run as i8, length)
            }
        };
        index += 1;
    }
    book
}

static BOOKS: [Book; 3] = [book(4, 2), book(2, 1), book(1, 0)];

/// Reads a code of book 1 to 3.
pub fn read(bits: &mut BitReader<'_>, number: usize) -> Result<i32, TrueHdError> {
    let (value, length) = BOOKS[number - 1][bits.peek9()];
    if length == 0 {
        return Err(TrueHdError::Invalid("sample code"));
    }
    bits.skip(length.into())?;
    Ok(value.into())
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn decode(number: usize, code: &str) -> (i32, usize) {
        let padded = format!("{code:0<16}");
        let word = u16::from_str_radix(&padded, 2).unwrap().to_be_bytes();
        let mut bits = BitReader::new(&word);
        let value = read(&mut bits, number).unwrap();
        (value, bits.position())
    }

    #[test]
    fn short_codes_are_around_zero_and_runs_go_outward() {
        for (number, short, first) in [
            (1, &["100", "101", "110", "111"][..], 4),
            (2, &["10", "11"], 2),
            (3, &["1"], 1),
        ] {
            for (value, code) in (0..).zip(short) {
                assert_eq!(decode(number, code), (value, code.len()));
            }
            for run in 0..=6 {
                let zeros = "0".repeat(run);
                let run = i32::try_from(run).unwrap();
                let length = 3 + zeros.len();
                assert_eq!(
                    decode(number, &format!("01{zeros}1")),
                    (first + run, length)
                );
                assert_eq!(decode(number, &format!("00{zeros}1")), (-1 - run, length));
            }
        }
    }

    #[test]
    fn a_code_cut_off_by_the_end_is_an_error() {
        let mut bits = BitReader::new(&[0b0000_0010]);
        bits.skip(6).unwrap();
        assert_eq!(read(&mut bits, 1), Err(TrueHdError::Truncated));
    }

    #[test]
    fn a_longer_run_is_an_error() {
        let mut bits = BitReader::new(&[0; 4]);
        assert!(matches!(read(&mut bits, 2), Err(TrueHdError::Invalid(_))));
    }
}
