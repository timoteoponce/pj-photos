//! Faces and people.
//!
//! 1. [`analyze`] finds faces in every photo (once per content), stores a
//!    faceprint and a small face picture for each.
//! 2. [`people::cluster`] puts faces with a known person when they clearly
//!    match, and groups the rest into new, unnamed people.
//! 3. The user names people and answers questions ([`people::questions`]):
//!    "Is this the same person?" and "Is this …?". Answers are remembered and
//!    steer later grouping.
//!
//! Everything runs locally; no photo or faceprint leaves the machine.

pub mod align;
pub mod model;
pub mod people;

use crate::db::{now, Db};
use crate::decode;
use crate::media::Kind;
use crate::metadata;
use crate::progress::Progress;
use anyhow::{Context, Result};
use image::{imageops::FilterType, DynamicImage, RgbImage};
use model::{Detection, FaceModels};
use rayon::prelude::*;
use rusqlite::params;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Bump to re-scan every photo (better models, different thresholds).
pub const VERSION: i64 = 1;
/// Photos are analysed at most this big (long edge): plenty for faces, much faster.
const WORK_SIZE: u32 = 1600;
/// Smaller faces (in the working image) make unreliable faceprints.
const MIN_FACE: f32 = 32.0;
/// Crowds: keep the most confident faces only.
const MAX_FACES: usize = 20;
const CROP_SIZE: u32 = 160;

/// Where face pictures live (inside the thumbnail cache).
pub fn crops_dir(thumbs_dir: &Path) -> PathBuf {
    thumbs_dir.join("faces")
}

pub fn embedding_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn blob_to_embedding(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[derive(Debug, Clone)]
pub struct FoundFace {
    /// 0..1 of the (orientation-corrected) photo.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub score: f32,
    pub embedding: Vec<f32>,
    pub crop: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AnalyzeOptions {
    /// Photos analysed in parallel.
    pub threads: usize,
    /// Only this many photos this time (newest first).
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct AnalyzeReport {
    pub photos: u64,
    pub faces: u64,
    pub failed: u64,
    pub cancelled: bool,
}

/// How many photos still need a face scan.
pub fn pending_count(db: &Db) -> Result<u64> {
    Ok(db.conn.query_row(&format!("SELECT count(*) FROM ({})", PENDING_SQL), [VERSION], |r| r.get::<_, i64>(0))? as u64)
}

const PENDING_SQL: &str = "SELECT p.id, p.rel_path, p.kind, p.hash FROM photos p
     LEFT JOIN face_scans s ON s.photo_id = p.id AND s.hash = p.hash AND s.version = ?1
     WHERE p.missing=0 AND p.quarantine_run IS NULL AND p.state='indexed' AND p.hash IS NOT NULL
       AND p.kind IN ('image','raw') AND s.photo_id IS NULL";

/// Find faces in every photo not scanned yet (newest first). Resumable.
pub fn analyze(
    db: &Db,
    root: &Path,
    models: &FaceModels,
    crops: &Path,
    opts: AnalyzeOptions,
    cancel: &AtomicBool,
    progress: &dyn Progress,
) -> Result<AnalyzeReport> {
    let mut todo: Vec<(i64, String, String, String)> = db
        .conn
        .prepare(&format!("{PENDING_SQL} ORDER BY p.taken_at DESC"))?
        .query_map([VERSION], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let AnalyzeOptions { threads, limit } = opts;
    if let Some(n) = limit {
        todo.truncate(n);
    }
    let mut report = AnalyzeReport::default();
    if todo.is_empty() {
        return Ok(report);
    }
    progress.phase("Finding faces", Some(todo.len() as u64));
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).thread_name(|i| format!("pj-faces-{i}")).build()?;
    for chunk in todo.chunks(48) {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        let results: Vec<(i64, &str, Result<Vec<FoundFace>>)> = pool.install(|| {
            chunk
                .par_iter()
                .map(|(id, rel, kind, hash)| {
                    let kind = Kind::parse(kind).unwrap_or(Kind::Image);
                    let r = analyze_file(models, &root.join(rel), kind, hash, crops);
                    progress.inc(1);
                    (*id, hash.as_str(), r)
                })
                .collect()
        });
        let tx = db.conn.unchecked_transaction()?;
        for (id, hash, r) in results {
            tx.execute("DELETE FROM faces WHERE photo_id=?1", [id])?;
            let (n, err) = match r {
                Ok(faces) => {
                    for f in &faces {
                        tx.execute(
                            "INSERT INTO faces(photo_id, x, y, w, h, score, embedding, crop) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                            params![id, f.x, f.y, f.w, f.h, f.score, embedding_to_blob(&f.embedding), f.crop],
                        )?;
                    }
                    report.photos += 1;
                    report.faces += faces.len() as u64;
                    (faces.len() as i64, None)
                }
                Err(e) => {
                    report.failed += 1;
                    (0, Some(format!("{e:#}")))
                }
            };
            tx.execute(
                "INSERT OR REPLACE INTO face_scans(photo_id, hash, version, faces, error, scanned_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![id, hash, VERSION, n, err, now()],
            )?;
        }
        tx.commit()?;
    }
    progress.finish();
    Ok(report)
}

/// Decode one photo (orientation applied), find faces, faceprint them and
/// save a small picture of each.
pub fn analyze_file(models: &FaceModels, abs: &Path, kind: Kind, hash: &str, crops: &Path) -> Result<Vec<FoundFace>> {
    let bytes = std::fs::read(abs).with_context(|| format!("reading {}", abs.display()))?;
    let exif = metadata::read_exif(&bytes);
    let orientation = exif.as_ref().and_then(|e| metadata::from_exif(e).orientation);
    let img = decode::decode(kind, &bytes, exif.as_ref(), orientation)?;
    drop(bytes);
    let img: DynamicImage = if img.width().max(img.height()) > WORK_SIZE { img.thumbnail(WORK_SIZE, WORK_SIZE) } else { img };
    let rgb = img.to_rgb8();
    drop(img);
    faces_in(models, &rgb, hash, crops)
}

pub fn faces_in(models: &FaceModels, rgb: &RgbImage, hash: &str, crops: &Path) -> Result<Vec<FoundFace>> {
    let (w, h) = (rgb.width() as f32, rgb.height() as f32);
    let found: Vec<Detection> = models.detect(rgb)?.into_iter().filter(|d| d.w >= MIN_FACE && d.h >= MIN_FACE).take(MAX_FACES).collect();
    let mut out = Vec::with_capacity(found.len());
    for (i, d) in found.iter().enumerate() {
        let embedding = models.embed(rgb, d)?;
        let crop = format!("{}/{hash}_{i}.jpg", &hash[..2.min(hash.len())]);
        save_crop(rgb, d, &crops.join(&crop))?;
        out.push(FoundFace {
            x: (d.x / w).clamp(0.0, 1.0),
            y: (d.y / h).clamp(0.0, 1.0),
            w: (d.w / w).clamp(0.0, 1.0),
            h: (d.h / h).clamp(0.0, 1.0),
            score: d.score,
            embedding,
            crop,
        });
    }
    Ok(out)
}

/// A square around the face with some margin, as a small JPEG.
fn save_crop(img: &RgbImage, d: &Detection, path: &Path) -> Result<()> {
    let (iw, ih) = (img.width() as f32, img.height() as f32);
    let side = (d.w.max(d.h) * 1.6).min(iw).min(ih).max(1.0);
    let (cx, cy) = (d.x + d.w / 2.0, d.y + d.h / 2.0);
    let x0 = (cx - side / 2.0).clamp(0.0, iw - side);
    let y0 = (cy - side / 2.0).clamp(0.0, ih - side);
    let sub = image::imageops::crop_imm(img, x0 as u32, y0 as u32, side as u32, side as u32).to_image();
    let small = image::imageops::resize(&sub, CROP_SIZE, CROP_SIZE, FilterType::Triangle);
    std::fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 85).encode_image(&small)?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}
