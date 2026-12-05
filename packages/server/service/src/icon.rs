//! Decodes the tray icon from the server's `.ico` file.

use std::io::Cursor;

/// The `MoosicBox` icon, the same file the server serves as its favicon.
pub const ICON_ICO: &[u8] = include_bytes!("../assets/icon.ico");

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// A decoded image as 8-bit RGBA pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgba {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// The pixels, four bytes each, row by row.
    pub pixels: Vec<u8>,
}

/// Errors from decoding an icon.
#[derive(Debug, thiserror::Error)]
pub enum IconError {
    /// The file is not an `.ico` file or is cut short.
    #[error("Not a valid .ico file")]
    InvalidIco,
    /// The file has no PNG-encoded image.
    #[error("The .ico file has no PNG image")]
    NoPngImage,
    /// The PNG image could not be decoded.
    #[error(transparent)]
    Png(#[from] png::DecodingError),
}

/// Decodes the largest PNG image in an `.ico` file.
///
/// # Errors
///
/// * [`IconError::InvalidIco`] if the bytes are not an `.ico` file or an entry points past the
///   end of the file
/// * [`IconError::NoPngImage`] if no entry holds a PNG image (older bitmap entries are skipped)
/// * [`IconError::Png`] if the PNG image fails to decode
pub fn decode_ico(bytes: &[u8]) -> Result<Rgba, IconError> {
    let read_u16 = |at: usize| -> Option<u16> {
        Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
    };
    let read_u32 = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };

    if read_u16(0) != Some(0) || read_u16(2) != Some(1) {
        return Err(IconError::InvalidIco);
    }
    let count = usize::from(read_u16(4).ok_or(IconError::InvalidIco)?);

    let mut best: Option<(u32, &[u8])> = None;
    for index in 0..count {
        let entry = 6 + index * 16;
        let width = *bytes.get(entry).ok_or(IconError::InvalidIco)?;
        // A width of 0 means 256 pixels.
        let width = if width == 0 { 256 } else { u32::from(width) };
        let size = read_u32(entry + 8).ok_or(IconError::InvalidIco)? as usize;
        let offset = read_u32(entry + 12).ok_or(IconError::InvalidIco)? as usize;
        let data = offset
            .checked_add(size)
            .and_then(|end| bytes.get(offset..end))
            .ok_or(IconError::InvalidIco)?;

        if data.starts_with(PNG_SIGNATURE) && best.is_none_or(|(best, _)| width > best) {
            best = Some((width, data));
        }
    }

    let (_, data) = best.ok_or(IconError::NoPngImage)?;
    decode_png(data)
}

fn decode_png(data: &[u8]) -> Result<Rgba, IconError> {
    let mut decoder = png::Decoder::new(Cursor::new(data));
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0; reader.output_buffer_size().ok_or(IconError::InvalidIco)?];
    let info = reader.next_frame(&mut buffer)?;
    buffer.truncate(info.buffer_size());

    let pixels = match info.color_type {
        png::ColorType::GrayscaleAlpha => buffer
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|[gray, alpha]| [*gray, *gray, *gray, *alpha])
            .collect(),
        _ => buffer,
    };

    Ok(Rgba {
        width: info.width,
        height: info.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_the_largest_image_in_the_server_icon() {
        let icon = decode_ico(ICON_ICO).unwrap();
        assert!(icon.width >= 32, "width {}", icon.width);
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.pixels.len(), (icon.width * icon.height * 4) as usize);
        assert!(icon.pixels.as_chunks::<4>().0.iter().any(|x| x[3] > 0));
    }

    #[test]
    fn rejects_files_that_are_not_icons() {
        assert!(matches!(decode_ico(b"GIF89a"), Err(IconError::InvalidIco)));
        assert!(matches!(decode_ico(&[]), Err(IconError::InvalidIco)));
    }

    #[test]
    fn rejects_entries_past_the_end_of_the_file() {
        let mut ico = vec![0, 0, 1, 0, 1, 0];
        ico.extend([32, 32, 0, 0, 1, 0, 32, 0]);
        ico.extend(100u32.to_le_bytes());
        ico.extend(22u32.to_le_bytes());
        assert!(matches!(decode_ico(&ico), Err(IconError::InvalidIco)));
    }

    #[test]
    fn needs_a_png_entry() {
        let mut ico = vec![0, 0, 1, 0, 1, 0];
        ico.extend([32, 32, 0, 0, 1, 0, 32, 0]);
        ico.extend(4u32.to_le_bytes());
        ico.extend(22u32.to_le_bytes());
        ico.extend(b"BMP!");
        assert!(matches!(decode_ico(&ico), Err(IconError::NoPngImage)));
    }
}
