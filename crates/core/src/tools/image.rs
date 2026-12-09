//! Images that `read` gives the model (`core/tools.md`, "`read` of an
//! image"): the media type from the magic bytes, the dimensions from the
//! header bytes, and the caps.

use super::ToolError;

/// The largest image file `read` gives: 5 MiB as base64, the API's limit
/// per image. `3932160 * 4 / 3 = 5242880`.
pub const IMAGE_MAX_BYTES: u64 = 3_932_160;

/// The largest side, in pixels, that the API takes.
pub const IMAGE_MAX_SIDE: u32 = 8000;

/// The bytes [`media_type`] needs to tell every format.
pub(super) const SNIFF_BYTES: u64 = 12;

/// The media type of a file whose first bytes are `head`, if it is a PNG,
/// JPEG, GIF or WebP image. The name of the file plays no part.
#[must_use]
pub fn media_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else {
        None
    }
}

/// The width and height of an image of `media_type`, when its header bytes
/// hold them: PNG `IHDR`, the GIF screen, a WebP `VP8 `, `VP8L` or `VP8X`
/// chunk, or a JPEG `SOF` marker before the scan.
#[must_use]
pub fn dimensions(media_type: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    match media_type {
        "image/png" => {
            if bytes.get(12..16) != Some(b"IHDR".as_slice()) {
                return None;
            }
            Some((be32(bytes, 16)?, be32(bytes, 20)?))
        }
        "image/gif" => Some((le16(bytes, 6)?, le16(bytes, 8)?)),
        "image/webp" => webp(bytes),
        "image/jpeg" => jpeg(bytes),
        _ => None,
    }
}

/// The caps of `core/tools.md`: `size` bytes and the dimensions, for the
/// file at `shown`.
///
/// # Errors
///
/// The text that names the cap and the fix.
pub fn check(
    shown: &impl std::fmt::Display,
    size: u64,
    dims: Option<(u32, u32)>,
) -> Result<(), ToolError> {
    if size > IMAGE_MAX_BYTES {
        return Err(ToolError(format!(
            "{shown} is an image of {size} bytes. The limit is {IMAGE_MAX_BYTES} bytes (5 MiB as base64). Make a smaller copy, then read that."
        )));
    }
    if let Some((w, h)) = dims
        && (w > IMAGE_MAX_SIDE || h > IMAGE_MAX_SIDE)
    {
        return Err(ToolError(format!(
            "{shown} is an image of {w}x{h} pixels. The limit is {IMAGE_MAX_SIDE} on each side. Make a smaller copy, then read that."
        )));
    }
    Ok(())
}

/// The image line of the `read` output: `image <media_type>, <n> bytes[,
/// <w>x<h>]`.
#[must_use]
pub fn line(media_type: &str, size: u64, dims: Option<(u32, u32)>) -> String {
    match dims {
        Some((w, h)) => format!("image {media_type}, {size} bytes, {w}x{h}"),
        None => format!("image {media_type}, {size} bytes"),
    }
}

fn webp(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => {
            // Frame tag (3 bytes) at 20, start code at 23, then 14-bit sizes.
            if b.get(23..26) != Some([0x9D, 0x01, 0x2A].as_slice()) {
                return None;
            }
            Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF))
        }
        b"VP8L" => {
            if b.get(20) != Some(&0x2F) {
                return None;
            }
            let bits = le32(b, 21)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

/// The first `SOF` marker's dimensions, scanning segments from the start.
fn jpeg(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    loop {
        if *b.get(i)? != 0xFF {
            return None;
        }
        let marker = *b.get(i + 1)?;
        match marker {
            // Fill bytes.
            0xFF => i += 1,
            // Markers with no length.
            0x01 | 0xD0..=0xD8 => i += 2,
            // Start of scan, end of image: no SOF before them.
            0xDA | 0xD9 => return None,
            // SOF0-SOF15, but not DHT (C4), JPG (C8) or DAC (CC).
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                return Some((be16(b, i + 7)?, be16(b, i + 5)?));
            }
            _ => i += 2 + usize::try_from(be16(b, i + 2)?).ok()?,
        }
    }
}

fn be16(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?])))
}

fn be32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn le16(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes([*b.get(i)?, *b.get(i + 1)?])))
}

fn le24(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes([*b.get(i)?, *b.get(i + 1)?, *b.get(i + 2)?, 0]))
}

fn le32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
