//! Whether a cover that's there is all there.

use std::path::Path;

/// Whether there is a file at `path` that isn't an image cut short.
///
/// A JPEG, PNG or `WebP` image says where it ends. One of another kind, or that can't be made
/// sense of, counts as whole: it's not for a download to replace.
pub async fn is_whole_image(path: &Path) -> bool {
    let Ok(image) = switchy_fs::unsync::read(path).await else {
        return false;
    };
    !image.is_empty() && !is_cut_short(&image)
}

fn is_cut_short(image: &[u8]) -> bool {
    if image.starts_with(&[0xFF, 0xD8, 0xFF]) {
        is_jpeg_cut_short(image)
    } else if let Some(chunks) = image.strip_prefix(b"\x89PNG\r\n\x1a\n") {
        is_png_cut_short(chunks)
    } else if let Some(rest) = image.strip_prefix(b"RIFF")
        && rest.get(4..8).is_none_or(|kind| kind == b"WEBP")
    {
        rest.first_chunk::<4>()
            .is_none_or(|len| rest.len() - 4 < u32::from_le_bytes(*len) as usize)
    } else {
        false
    }
}

/// Whether `image` ends before its end marker. What's embedded in it (a thumbnail) has its
/// own, so its segments are gone through.
fn is_jpeg_cut_short(image: &[u8]) -> bool {
    let mut at = 2;
    loop {
        let (Some(0xFF), Some(&marker)) = (image.get(at), image.get(at + 1)) else {
            // Something else than a marker isn't a JPEG as known here
            return image.get(at).is_none_or(|byte| *byte == 0xFF);
        };
        match marker {
            0xD9 => return false,
            // Padding, and markers without a segment
            0xFF => at += 1,
            0x01 | 0xD0..=0xD7 => at += 2,
            _ => {
                let Some(len) = image.get(at + 2..at + 4) else {
                    return true;
                };
                at += 2 + usize::from(u16::from_be_bytes([len[0], len[1]]));
                if marker == 0xDA {
                    // The picture itself, up to the next marker that isn't part of it
                    let data = image.get(at..).unwrap_or_default();
                    let Some(end) = data.windows(2).position(|bytes| {
                        bytes[0] == 0xFF && !matches!(bytes[1], 0x00 | 0xD0..=0xD7 | 0xFF)
                    }) else {
                        return true;
                    };
                    at += end;
                }
            }
        }
    }
}

/// Whether `chunks`, a PNG's, end before its end chunk does.
fn is_png_cut_short(mut chunks: &[u8]) -> bool {
    loop {
        let Some((head, rest)) = chunks.split_first_chunk::<8>() else {
            return true;
        };
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        // With its checksum
        let Some(next) = len.checked_add(4).and_then(|len| rest.get(len..)) else {
            return true;
        };
        if &head[4..] == b"IEND" {
            return false;
        }
        chunks = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every length `image` is cut to but its own is told from it.
    fn assert_told(image: &[u8], from: usize) {
        assert!(!is_cut_short(image));
        for len in from..image.len() {
            assert!(is_cut_short(&image[..len]), "{len} of {}", image.len());
        }
    }

    #[test_log::test]
    fn an_image_that_ends_partway_is_told_from_a_whole_one() {
        // A thumbnail with an end of its own, padding, and a picture with an escaped and a
        // restart marker
        let jpeg = [
            &[0xFF, 0xD8][..],
            &[0xFF, 0xE1, 0, 6, 0xFF, 0xD8, 0xFF, 0xD9],
            &[0xFF, 0xFF, 0xDA, 0, 3, 1],
            &[1, 2, 0xFF, 0x00, 3, 0xFF, 0xD0, 4],
            &[0xFF, 0xD9],
        ]
        .concat();
        assert_told(&jpeg, 3);

        let png = [
            &b"\x89PNG\r\n\x1a\n"[..],
            b"\0\0\0\x02IDATab1234",
            b"\0\0\0\0IEND1234",
        ]
        .concat();
        assert_told(&png, 8);

        assert_told(b"RIFF\x08\0\0\0WEBPabcd", 4);
    }

    #[test_log::test]
    fn what_is_no_known_image_counts_as_whole() {
        for image in [&b"GIF89a"[..], b"hello", &[0xFF, 0xD8, 0xFF, 0xE0, 0, 2, 7]] {
            assert!(!is_cut_short(image));
        }
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_missing_or_empty_cover_is_not_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cover.jpg");
        assert!(!is_whole_image(&path).await);
        std::fs::write(&path, b"").unwrap();
        assert!(!is_whole_image(&path).await);
        std::fs::write(&path, b"mine").unwrap();
        assert!(is_whole_image(&path).await);
    }
}
