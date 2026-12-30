//! NAL units: Annex B start codes and the length-prefixed form MP4 samples use.

use crate::ConfigError;

/// The NAL units of an Annex B byte stream, without start codes or trailing zeros.
pub fn annex_b_units(stream: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = after_start_code(stream);
    std::iter::from_fn(move || {
        loop {
            let data = rest?;
            let end = data
                .windows(3)
                .position(|window| window == [0, 0, 1])
                .unwrap_or(data.len());
            rest = after_start_code(&data[end..]);
            let unit = &data[..end];
            let length = unit
                .iter()
                .rposition(|&byte| byte != 0)
                .map_or(0, |last| last + 1);
            if length > 0 {
                return Some(&unit[..length]);
            }
        }
    })
}

fn after_start_code(data: &[u8]) -> Option<&[u8]> {
    data.windows(3)
        .position(|window| window == [0, 0, 1])
        .map(|start| &data[start + 3..])
}

/// Appends `unit` to `sample` behind its length in four big-endian bytes.
///
/// # Errors
///
/// * [`ConfigError::Invalid`] if the unit is longer than 32 bits can say
pub fn push_length_prefixed(sample: &mut Vec<u8>, unit: &[u8]) -> Result<(), ConfigError> {
    let length =
        u32::try_from(unit.len()).map_err(|_| ConfigError::Invalid("NAL unit too long"))?;
    sample.extend_from_slice(&length.to_be_bytes());
    sample.extend_from_slice(unit);
    Ok(())
}

/// The NAL units of a sample whose units have four-byte lengths.
///
/// # Errors
///
/// * [`ConfigError::Truncated`] if a length runs past the end of the sample
pub fn length_prefixed_units(mut sample: &[u8]) -> Result<Vec<&[u8]>, ConfigError> {
    let mut units = Vec::new();
    while !sample.is_empty() {
        let (length, rest) = sample
            .split_first_chunk::<4>()
            .ok_or(ConfigError::Truncated)?;
        let length = usize::try_from(u32::from_be_bytes(*length))
            .map_err(|_| ConfigError::Invalid("NAL unit too long"))?;
        let (unit, rest) = rest
            .split_at_checked(length)
            .ok_or(ConfigError::Truncated)?;
        units.push(unit);
        sample = rest;
    }
    Ok(units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn annex_b_splits_at_both_start_codes() {
        let stream = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 4, 0, 0,
        ];
        let units: Vec<_> = annex_b_units(&stream).collect();
        assert_eq!(units, [&[0x67_u8, 1, 2][..], &[0x68, 3], &[0x65, 4]]);
        assert_eq!(annex_b_units(&[]).count(), 0);
        assert_eq!(annex_b_units(&[1, 2, 3, 4]).count(), 0);
        assert_eq!(annex_b_units(&[0, 0, 1, 0, 0, 1]).count(), 0);
    }

    #[test]
    fn length_prefixes_round_trip() {
        let mut sample = Vec::new();
        push_length_prefixed(&mut sample, &[0x65, 1, 2]).unwrap();
        push_length_prefixed(&mut sample, &[0x06]).unwrap();
        assert_eq!(sample, [0, 0, 0, 3, 0x65, 1, 2, 0, 0, 0, 1, 0x06]);
        assert_eq!(
            length_prefixed_units(&sample).unwrap(),
            [&[0x65_u8, 1, 2][..], &[0x06]]
        );
        assert_eq!(
            length_prefixed_units(&sample[..5]),
            Err(ConfigError::Truncated)
        );
        assert_eq!(
            length_prefixed_units(&sample[..2]),
            Err(ConfigError::Truncated)
        );
    }
}
