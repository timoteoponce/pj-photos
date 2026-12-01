//! Turning file bytes into pixels.

use crate::media::Kind;
use anyhow::{anyhow, bail, Result};
use exif::{Exif, In, Tag};
use image::{metadata::Orientation, DynamicImage};

/// Decode a photo for hashing/thumbnails. EXIF orientation is applied, so a
/// camera original (rotated by tag) and a WhatsApp copy (rotated pixels) end
/// up looking — and hashing — the same.
pub fn decode(kind: Kind, bytes: &[u8], exif: Option<&Exif>, orientation: Option<u8>) -> Result<DynamicImage> {
    let mut img = match kind {
        Kind::Image => image::load_from_memory(bytes)?,
        Kind::Raw => {
            let preview = exif
                .and_then(|e| raw_preview(e, bytes))
                .or_else(|| largest_embedded_jpeg(bytes))
                .ok_or_else(|| anyhow!("no embedded JPEG preview found in RAW file"))?;
            image::load_from_memory_with_format(preview, image::ImageFormat::Jpeg)?
        }
        Kind::Heic | Kind::Video => bail!("no decoder for {}", kind.as_str()),
    };
    if let Some(o) = orientation.and_then(Orientation::from_exif) {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// CR2 (and other TIFF-based RAWs) keep a full-size JPEG in IFD0's strip.
fn raw_preview<'a>(exif: &Exif, bytes: &'a [u8]) -> Option<&'a [u8]> {
    let offset = exif.get_field(Tag::StripOffsets, In::PRIMARY)?.value.get_uint(0)? as usize;
    let len = exif.get_field(Tag::StripByteCounts, In::PRIMARY)?.value.get_uint(0)? as usize;
    let slice = bytes.get(offset..offset.checked_add(len)?)?;
    slice.starts_with(&[0xFF, 0xD8]).then_some(slice)
}

/// Fallback for RAW formats whose preview we don't locate structurally
/// (CR3, NEF, ...): the largest SOI..EOI span. Cheap and good enough for previews.
fn largest_embedded_jpeg(bytes: &[u8]) -> Option<&[u8]> {
    let mut best: Option<&[u8]> = None;
    let mut i = 0;
    while let Some(pos) = find(&bytes[i..], &[0xFF, 0xD8, 0xFF]) {
        let start = i + pos;
        // A JPEG's last EOI before the next SOI is a good-enough end marker.
        let search_from = start + 3;
        let next_soi = find(&bytes[search_from..], &[0xFF, 0xD8, 0xFF])
            .map(|p| search_from + p)
            .unwrap_or(bytes.len());
        if let Some(eoi) = rfind(&bytes[start..next_soi], &[0xFF, 0xD9]) {
            let cand = &bytes[start..start + eoi + 2];
            if best.is_none_or(|b| cand.len() > b.len()) {
                best = Some(cand);
            }
        }
        i = next_soi;
        if i >= bytes.len() {
            break;
        }
    }
    best.filter(|b| b.len() > 64 * 1024)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).rposition(|w| w == needle)
}
