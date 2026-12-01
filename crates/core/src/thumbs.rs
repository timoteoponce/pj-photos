//! Thumbnail cache, keyed by content hash so identical copies share one file.

use anyhow::Result;
use image::{codecs::jpeg::JpegEncoder, DynamicImage};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone)]
pub struct ThumbStore {
    dir: PathBuf,
    size: u32,
}

impl ThumbStore {
    pub fn new(dir: impl Into<PathBuf>, size: u32) -> Self {
        Self { dir: dir.into(), size }
    }

    pub fn path_for(&self, hash: &str) -> PathBuf {
        self.dir.join(&hash[..2]).join(format!("{hash}.jpg"))
    }

    pub fn exists(&self, hash: &str) -> bool {
        self.path_for(hash).exists()
    }

    /// Downscale (never upscale) and write a JPEG; returns the thumbnail image
    /// so callers can reuse it (perceptual hashing works fine at this size).
    pub fn write(&self, hash: &str, img: &DynamicImage) -> Result<DynamicImage> {
        let thumb = if img.width() > self.size || img.height() > self.size {
            img.thumbnail(self.size, self.size)
        } else {
            img.clone()
        };
        let path = self.path_for(hash);
        if !path.exists() {
            std::fs::create_dir_all(path.parent().unwrap())?;
            write_atomic(&path, &thumb)?;
        }
        Ok(thumb)
    }
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_atomic(path: &Path, img: &DynamicImage) -> Result<()> {
    // Unique per write: identical copies of a photo share one thumbnail and
    // may be indexed by two threads at the same moment.
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp{}-{n}", std::process::id()));
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        JpegEncoder::new_with_quality(&mut f, 82).encode_image(&img.to_rgb8())?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        if !path.exists() {
            return Err(e.into());
        }
    }
    Ok(())
}
