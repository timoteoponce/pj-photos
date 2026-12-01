//! Content hashes (exact duplicates) and perceptual hashes (look-alikes).

use anyhow::Result;
use image::DynamicImage;
use image_hasher::{HashAlg, HasherConfig};
use std::io::Read;
use std::sync::LazyLock;

pub fn content_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Streamed hash for files we don't want in memory (videos).
pub fn content_hash_reader(mut r: impl Read) -> Result<String> {
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().to_hex().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerceptualHashes {
    /// DCT-based pHash (median threshold — a mean threshold is skewed by the DC
    /// term and leaves most bits 0): robust to resizing and recompression.
    pub phash: i64,
    /// Gradient dHash: sensitive to small changes, good for telling burst frames apart.
    pub dhash: i64,
}

static PHASHER: LazyLock<image_hasher::Hasher> = LazyLock::new(|| {
    HasherConfig::new().hash_size(8, 8).hash_alg(HashAlg::Median).preproc_dct().to_hasher()
});
static DHASHER: LazyLock<image_hasher::Hasher> =
    LazyLock::new(|| HasherConfig::new().hash_size(8, 8).hash_alg(HashAlg::Gradient).to_hasher());

pub fn perceptual(img: &DynamicImage) -> PerceptualHashes {
    PerceptualHashes { phash: to_i64(PHASHER.hash_image(img).as_bytes()), dhash: to_i64(DHASHER.hash_image(img).as_bytes()) }
}

fn to_i64(b: &[u8]) -> i64 {
    let mut a = [0u8; 8];
    let n = b.len().min(8);
    a[..n].copy_from_slice(&b[..n]);
    i64::from_be_bytes(a)
}

pub fn hamming(a: i64, b: i64) -> u32 {
    (a ^ b).count_ones()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{imageops::FilterType, ImageBuffer, Rgb};

    /// A few soft blobs at seed-dependent positions: structure a pHash can see.
    fn scene(w: u32, h: u32, seed: u32) -> DynamicImage {
        let blobs: Vec<(f32, f32, f32)> = (0..4)
            .map(|i| {
                let k = (seed * 7 + i * 13) as f32;
                ((k * 0.37).sin().abs() * w as f32, (k * 0.71).cos().abs() * h as f32, 80.0 + (k % 5.0) * 30.0)
            })
            .collect();
        DynamicImage::ImageRgb8(ImageBuffer::from_fn(w, h, |x, y| {
            let v: f32 = blobs
                .iter()
                .map(|(cx, cy, r)| (-(((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) / (2.0 * r * r))).exp())
                .sum();
            let v = (v.min(1.0) * 255.0) as u8;
            Rgb([v, v / 2, 255 - v])
        }))
    }

    #[test]
    fn resized_copy_is_close_different_image_is_far() {
        let a = scene(1200, 900, 0);
        let small = a.resize(400, 300, FilterType::Triangle);
        let other = scene(1200, 900, 1);
        let (ha, hs, ho) = (perceptual(&a), perceptual(&small), perceptual(&other));
        assert!(hamming(ha.phash, hs.phash) <= 6, "resized distance {}", hamming(ha.phash, hs.phash));
        assert!(hamming(ha.phash, ho.phash) > 10, "different distance {}", hamming(ha.phash, ho.phash));
    }
}
