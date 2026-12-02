//! "Is this photo worth keeping?" — blur and junk detection.
//!
//! Works on the local thumbnails only (never re-reads the library), so a full
//! pass over 40k photos takes minutes, not hours. Analysis stores raw
//! measurements; the rules in [`classify`] turn them into suggestions when
//! queried, so thresholds can be tuned without re-analysing anything.
//!
//! Everything here is a *suggestion for review*: nothing is moved unless the
//! user confirms, and moves go to `_cleanup/<run>/` and can be undone.

use crate::db::{now, Db};
use crate::progress::Progress;
use crate::thumbs::ThumbStore;
use anyhow::{Context, Result};
use image::GrayImage;
use rayon::prelude::*;
use regex::Regex;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

/// Bump when [`measure`] changes so old rows get re-measured.
pub const ANALYSIS_VERSION: i64 = 1;

/// Raw measurements of one thumbnail.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics {
    /// Variance of the Laplacian (classic focus measure; higher = sharper).
    pub lap_var: f64,
    /// 99.5th percentile of |Laplacian|: how strong the *sharpest* edges are.
    /// Robust to shallow depth of field (a sharp subject on a blurred
    /// background still has strong edges), unlike the plain variance.
    pub edge_p995: f64,
    /// Share of 8×8 blocks that are perfectly flat (std < 1.5). Photos have
    /// sensor noise and texture; graphics, screenshots and flyers don't.
    pub flat_ratio: f64,
    /// Distinct colours after quantising to 4 bits per channel (of 4096).
    pub colors: u32,
    /// Share of pixels that are near-white and colourless (paper, app/web
    /// backgrounds).
    pub white_ratio: f64,
    /// Share of pixels in the single most common colour (4-bit/channel):
    /// solid backgrounds of designs and screens.
    pub dominant_ratio: f64,
    /// Brightness (0–255) of that dominant colour. Near-black dominants are
    /// usually shadows/night in photos, not designed backgrounds.
    pub dominant_luma: f64,
    pub luma_mean: f64,
    pub luma_std: f64,
    /// QR codes found / decoded.
    pub qr_found: u32,
    pub qr_decoded: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum JunkKind {
    /// Payment/ticket/link QR codes.
    QrCode,
    Screenshot,
    /// Ads, flyers, "good morning" images, memes, stickers, app promos.
    Graphic,
    /// Pocket shots, black or blank frames.
    Accidental,
    /// Icons, stickers, link previews.
    Tiny,
    Blurry,
}

impl JunkKind {
    pub const ALL: [JunkKind; 6] = [Self::QrCode, Self::Screenshot, Self::Graphic, Self::Accidental, Self::Tiny, Self::Blurry];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::QrCode => "qr_code",
            Self::Screenshot => "screenshot",
            Self::Graphic => "graphic",
            Self::Accidental => "accidental",
            Self::Tiny => "tiny",
            Self::Blurry => "blurry",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// What the rules need to know besides pixels.
#[derive(Debug, Clone, Default)]
pub struct PhotoFacts {
    pub rel_path: String,
    pub kind: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Camera make or model present in EXIF (phones count; stripped re-shares don't).
    pub has_camera: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verdict {
    pub kind: JunkKind,
    pub reason: String,
    /// 0..1, for sorting the most obvious ones first.
    pub confidence: f64,
}

static SCREENSHOT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(screenshot|screen[ _-]?shot|captura|scrnshot|screen[ _-]?recording)").unwrap());

/// Thresholds, measured on 512 px thumbnails (see `thumbs.rs`) and
/// calibrated on real WhatsApp, phone and camera photos.
pub mod limits {
    /// Below both of these nothing in the frame is sharp. Kept tight: soft
    /// scans of old prints sit just above and are usually precious.
    pub const BLURRY_EDGE: f64 = 24.0;
    pub const BLURRY_LAPVAR: f64 = 45.0;
    /// Designed images (screens, flyers, memes) have one dominant flat
    /// colour *and* crisp edges (text). Heavily compressed photos have flat
    /// areas too, but never a single colour over ~25% of the frame.
    pub const DESIGN_DOMINANT: f64 = 0.35;
    pub const DESIGN_DOMINANT_EDGE: f64 = 120.0;
    pub const DESIGN_DOMINANT_MIN_LUMA: f64 = 45.0;
    pub const TEXT_DOMINANT: f64 = 0.25;
    pub const TEXT_EDGE: f64 = 300.0;
    pub const PAPER_WHITE: f64 = 0.5;
    pub const PAPER_WHITE_EDGE: f64 = 150.0;
    pub const TINY_EDGE_PX: u32 = 400;
    pub const DARK_MEAN: f64 = 18.0;
    pub const BRIGHT_MEAN: f64 = 240.0;
    pub const BLANK_STD: f64 = 9.0;
}

/// The single most relevant suggestion for a photo, if any.
pub fn classify(m: &Metrics, f: &PhotoFacts) -> Option<Verdict> {
    use limits::*;
    if f.kind == "video" || m.luma_std == 0.0 && m.luma_mean == 0.0 && m.edge_p995 == 0.0 {
        return None; // not measured
    }
    let v = |kind, reason: String, confidence: f64| Some(Verdict { kind, reason, confidence: confidence.clamp(0.0, 1.0) });
    let name = f.rel_path.rsplit('/').next().unwrap_or(&f.rel_path);
    let (w, h) = (f.width.unwrap_or(0), f.height.unwrap_or(0));

    if m.qr_found > 0 {
        let what = if m.qr_decoded > 0 { "a readable QR code" } else { "what looks like a QR code" };
        return v(JunkKind::QrCode, format!("Contains {what} (payment, ticket or link)"), if m.qr_decoded > 0 { 0.95 } else { 0.7 });
    }
    if m.luma_std < BLANK_STD && (m.luma_mean < DARK_MEAN || m.luma_mean > BRIGHT_MEAN || m.luma_std < 4.0) {
        let what = if m.luma_mean < DARK_MEAN {
            "almost entirely black"
        } else if m.luma_mean > BRIGHT_MEAN {
            "almost entirely white"
        } else {
            "a single flat colour"
        };
        return v(JunkKind::Accidental, format!("The frame is {what}"), 0.9);
    }

    let designed =
        (m.dominant_ratio >= DESIGN_DOMINANT && m.edge_p995 >= DESIGN_DOMINANT_EDGE && m.dominant_luma >= DESIGN_DOMINANT_MIN_LUMA)
            || (m.dominant_ratio >= TEXT_DOMINANT && m.edge_p995 >= TEXT_EDGE)
            || (m.white_ratio >= PAPER_WHITE && m.edge_p995 >= PAPER_WHITE_EDGE);
    let named_screenshot = SCREENSHOT_NAME.is_match(name);
    let tall = w > 0 && h > 0 && (h as f64 / w as f64) >= 1.7;
    let png = name.to_ascii_lowercase().ends_with(".png");
    if named_screenshot || (!f.has_camera && designed && (tall || png)) {
        let why =
            if named_screenshot { "File name says it's a screenshot" } else { "Phone-screen shaped image with text and flat backgrounds" };
        return v(JunkKind::Screenshot, why.into(), if named_screenshot { 0.95 } else { 0.8 });
    }
    if !f.has_camera && designed {
        let why = if m.white_ratio >= PAPER_WHITE {
            "Mostly white page with sharp text: a document, chat, table or web page"
        } else {
            "Flat background with sharp edges and no camera info: an ad, flyer, meme or other graphic"
        };
        return v(JunkKind::Graphic, why.into(), 0.5 + m.dominant_ratio.max(m.white_ratio) / 2.0);
    }
    if !f.has_camera && w > 0 && w.max(h) < TINY_EDGE_PX {
        return v(JunkKind::Tiny, format!("Only {w}×{h} pixels (icon, sticker or link preview)"), 0.7);
    }
    if m.edge_p995 < BLURRY_EDGE && m.lap_var < BLURRY_LAPVAR {
        return v(
            JunkKind::Blurry,
            format!("Nothing in the frame is sharp (sharpness {:.0}; clear photos score 40+)", m.edge_p995),
            0.5 + (BLURRY_EDGE - m.edge_p995) / BLURRY_EDGE / 2.0,
        );
    }
    None
}

/// Measure a thumbnail file.
pub fn measure_file(path: &Path) -> Result<Metrics> {
    let img = image::open(path).with_context(|| format!("reading thumbnail {}", path.display()))?;
    Ok(measure(&img))
}

pub fn measure(img: &image::DynamicImage) -> Metrics {
    let gray = img.to_luma8();
    let rgb = img.to_rgb8();
    let (w, h) = gray.dimensions();
    let mut m = Metrics::default();
    if w < 16 || h < 16 {
        return m;
    }

    // Luma stats.
    let n = (w * h) as f64;
    let mean = gray.pixels().map(|p| p[0] as f64).sum::<f64>() / n;
    let var = gray.pixels().map(|p| (p[0] as f64 - mean).powi(2)).sum::<f64>() / n;
    m.luma_mean = mean;
    m.luma_std = var.sqrt();

    // Laplacian: variance and the strength of the strongest edges.
    let px = |x: u32, y: u32| gray.get_pixel(x, y)[0] as f64;
    let mut abs = Vec::with_capacity(((w - 2) * (h - 2)) as usize);
    let (mut sum, mut sq) = (0.0, 0.0);
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = px(x - 1, y) + px(x + 1, y) + px(x, y - 1) + px(x, y + 1) - 4.0 * px(x, y);
            sum += l;
            sq += l * l;
            abs.push(l.abs() as f32);
        }
    }
    let cnt = abs.len() as f64;
    m.lap_var = sq / cnt - (sum / cnt).powi(2);
    let k = ((abs.len() as f64) * 0.995) as usize;
    let k = k.min(abs.len() - 1);
    m.edge_p995 = *abs.select_nth_unstable_by(k, |a, b| a.total_cmp(b)).1 as f64;

    // Flat 8×8 blocks.
    let (mut blocks, mut flat) = (0u32, 0u32);
    for by in (0..h - 7).step_by(8) {
        for bx in (0..w - 7).step_by(8) {
            let (mut s, mut s2) = (0.0, 0.0);
            for y in by..by + 8 {
                for x in bx..bx + 8 {
                    let v = px(x, y);
                    s += v;
                    s2 += v * v;
                }
            }
            let bm = s / 64.0;
            let bstd = (s2 / 64.0 - bm * bm).max(0.0).sqrt();
            blocks += 1;
            if bstd < 1.5 {
                flat += 1;
            }
        }
    }
    m.flat_ratio = if blocks > 0 { flat as f64 / blocks as f64 } else { 0.0 };

    // Palette size.
    let mut hist = vec![0u32; 4096];
    let mut white = 0u32;
    for p in rgb.pixels() {
        let idx = ((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4);
        hist[idx] += 1;
        let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
        if r.min(g).min(b) >= 232 && r.max(g).max(b) - r.min(g).min(b) <= 14 {
            white += 1;
        }
    }
    m.colors = hist.iter().filter(|c| **c > 0).count() as u32;
    let (top, count) = hist.iter().enumerate().max_by_key(|(_, c)| **c).unwrap();
    m.dominant_ratio = *count as f64 / n;
    let ch = |shift: usize| (((top >> shift) & 0xF) * 16 + 8) as f64;
    m.dominant_luma = 0.299 * ch(8) + 0.587 * ch(4) + 0.114 * ch(0);
    m.white_ratio = white as f64 / n;

    let (found, decoded) = detect_qr(&gray);
    m.qr_found = found;
    m.qr_decoded = decoded;
    m
}

fn detect_qr(gray: &GrayImage) -> (u32, u32) {
    let (w, h) = gray.dimensions();
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w as usize, h as usize, |x, y| gray.get_pixel(x as u32, y as u32)[0]);
    let grids = prepared.detect_grids();
    let decoded = grids.iter().filter(|g| g.decode().is_ok()).count();
    (grids.len() as u32, decoded as u32)
}

// ---------- analysis job + queries ----------

#[derive(Debug, Default, Clone, Serialize)]
pub struct AnalyzeReport {
    pub analyzed: u64,
    pub failed: u64,
    pub cancelled: bool,
}

/// Measure every indexed photo that has a thumbnail but no up-to-date
/// measurement. Incremental and resumable; reads only local thumbnails.
pub fn analyze(db: &Db, thumbs: &ThumbStore, cancel: &AtomicBool, progress: &dyn Progress) -> Result<AnalyzeReport> {
    let todo: Vec<(i64, String)> = {
        let mut s = db.conn.prepare(
            "SELECT p.id, p.hash FROM photos p
             LEFT JOIN photo_quality q ON q.photo_id = p.id AND q.hash = p.hash AND q.version = ?1
             WHERE p.missing=0 AND p.quarantine_run IS NULL AND p.state='indexed' AND p.has_thumb=1
               AND p.hash IS NOT NULL AND p.kind != 'video' AND q.photo_id IS NULL",
        )?;
        let v = s.query_map([ANALYSIS_VERSION], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    let mut report = AnalyzeReport::default();
    if todo.is_empty() {
        return Ok(report);
    }
    progress.phase("Checking photo quality", Some(todo.len() as u64));
    for chunk in todo.chunks(256) {
        if cancel.load(Ordering::SeqCst) {
            report.cancelled = true;
            break;
        }
        let measured: Vec<(i64, &str, Option<Metrics>)> =
            chunk.par_iter().map(|(id, hash)| (*id, hash.as_str(), measure_file(&thumbs.path_for(hash)).ok())).collect();
        let tx = db.conn.unchecked_transaction()?;
        for (id, hash, m) in measured {
            progress.inc(1);
            match m {
                Some(m) => {
                    tx.execute(
                        "INSERT OR REPLACE INTO photo_quality(photo_id, hash, version, metrics, analyzed_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![id, hash, ANALYSIS_VERSION, serde_json::to_string(&m)?, now()],
                    )?;
                    report.analyzed += 1;
                }
                None => report.failed += 1,
            }
        }
        tx.commit()?;
    }
    progress.finish();
    Ok(report)
}

/// A photo the rules suggest removing.
#[derive(Debug, Clone, Serialize)]
pub struct Suggestion {
    pub id: i64,
    pub rel_path: String,
    pub hash: String,
    pub kind: String,
    pub size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub camera: Option<String>,
    pub verdict: Verdict,
}

/// Current suggestions, most obvious first within each kind. Photos the
/// user chose to keep are left out.
pub fn suggestions(db: &Db) -> Result<Vec<Suggestion>> {
    let mut s = db.conn.prepare(
        "SELECT p.id, p.rel_path, p.hash, p.kind, p.size, p.width, p.height, p.taken_at,
                p.camera_make, p.camera_model, q.metrics
         FROM photos p JOIN photo_quality q ON q.photo_id = p.id AND q.hash = p.hash
         WHERE p.missing=0 AND p.quarantine_run IS NULL AND p.state='indexed'
           AND p.hash NOT IN (SELECT hash FROM junk_ignores)",
    )?;
    let rows = s.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, Option<u32>>(5)?,
            r.get::<_, Option<u32>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, Option<String>>(8)?,
            r.get::<_, Option<String>>(9)?,
            r.get::<_, String>(10)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, rel_path, hash, kind, size, width, height, taken_at, make, model, metrics) = row?;
        let Ok(m) = serde_json::from_str::<Metrics>(&metrics) else { continue };
        let facts =
            PhotoFacts { rel_path: rel_path.clone(), kind: kind.clone(), width, height, has_camera: make.is_some() || model.is_some() };
        if let Some(verdict) = classify(&m, &facts) {
            out.push(Suggestion { id, rel_path, hash, kind, size, width, height, taken_at, camera: model.or(make), verdict });
        }
    }
    out.sort_by(|a, b| {
        a.verdict.kind.cmp(&b.verdict.kind).then(b.verdict.confidence.total_cmp(&a.verdict.confidence)).then(a.rel_path.cmp(&b.rel_path))
    });
    Ok(out)
}

/// "Keep this one": never suggest this content again (survives re-indexing
/// and moves, since it's keyed by content hash).
pub fn keep(db: &Db, hashes: &[String]) -> Result<()> {
    let tx = db.conn.unchecked_transaction()?;
    for h in hashes {
        tx.execute("INSERT OR IGNORE INTO junk_ignores(hash, created_at) VALUES (?1, ?2)", params![h, now()])?;
    }
    tx.commit()?;
    Ok(())
}

/// Plan moving these suggestions to `_cleanup/`.
pub fn plan(items: &[&Suggestion]) -> Vec<crate::actions::Move> {
    items
        .iter()
        .map(|s| crate::actions::Move {
            photo_id: s.id,
            keeper_id: None,
            kind: s.verdict.kind.as_str().into(),
            rel_path: s.rel_path.clone(),
            size: s.size,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgb, RgbImage};

    fn noisy_photo(blur: bool) -> DynamicImage {
        // Deterministic scene: large light/dark shapes plus fine texture,
        // optionally defocused.
        let mut img = RgbImage::from_fn(512, 384, |x, y| {
            let n = ((x * 7919 + y * 104729) ^ (x * y)) % 61;
            let base = if ((x as f64 / 70.0).sin() + (y as f64 / 45.0).cos()) > 0.3 { 170 } else { 60 };
            let v = (base + n) as u8;
            Rgb([v, v.saturating_sub(15), v.saturating_add(10)])
        });
        if blur {
            img = image::imageops::blur(&img, 4.0);
        }
        DynamicImage::ImageRgb8(img)
    }

    fn facts(name: &str, cam: bool, w: u32, h: u32) -> PhotoFacts {
        PhotoFacts { rel_path: format!("x/{name}"), kind: "image".into(), width: Some(w), height: Some(h), has_camera: cam }
    }

    #[test]
    fn sharp_photo_is_fine_and_blurred_one_is_flagged() {
        let sharp = measure(&noisy_photo(false));
        assert!(classify(&sharp, &facts("IMG_1.JPG", true, 4000, 3000)).is_none(), "{sharp:?}");
        let soft = measure(&noisy_photo(true));
        assert_eq!(classify(&soft, &facts("IMG_2.JPG", true, 4000, 3000)).map(|v| v.kind), Some(JunkKind::Blurry), "{soft:?}");
    }

    #[test]
    fn qr_code_is_found() {
        let code = qrcode::QrCode::new(b"upi://pay?pa=someone@bank&am=100").unwrap();
        let w = code.width() as u32;
        let colors = code.to_colors();
        let (scale, quiet) = (9u32, 4u32);
        let side = (w + 2 * quiet) * scale;
        // A QR shown on a phone screen / printed on a slip, in a 512 px thumbnail.
        let img = RgbImage::from_fn(side, side, |x, y| {
            let (mx, my) = ((x / scale) as i64 - quiet as i64, (y / scale) as i64 - quiet as i64);
            let dark =
                mx >= 0 && my >= 0 && mx < w as i64 && my < w as i64 && colors[(my as u32 * w + mx as u32) as usize] == qrcode::Color::Dark;
            if dark {
                Rgb([10, 10, 10])
            } else {
                Rgb([245, 245, 245])
            }
        });
        let m = measure(&DynamicImage::ImageRgb8(img).thumbnail(512, 512));
        assert!(m.qr_found > 0 && m.qr_decoded > 0, "{m:?}");
        assert_eq!(classify(&m, &facts("IMG-20240101-WA0001.jpg", false, 1080, 1080)).unwrap().kind, JunkKind::QrCode);
    }

    #[test]
    fn black_frame_is_accidental() {
        let m = measure(&DynamicImage::ImageRgb8(RgbImage::from_pixel(512, 384, Rgb([3, 3, 3]))));
        assert_eq!(classify(&m, &facts("IMG_3.JPG", true, 4000, 3000)).unwrap().kind, JunkKind::Accidental);
    }

    #[test]
    fn flyer_without_camera_is_a_graphic_but_not_with_camera() {
        // Flat colour panels with crisp "text" strokes.
        let img = RgbImage::from_fn(512, 512, |x, y| {
            let text = (y % 40) < 14 && (x % 9) < 3 && x > 40 && x < 470 && y > 260;
            if text {
                Rgb([15, 15, 15])
            } else if y < 240 {
                Rgb([200, 30, 50])
            } else {
                Rgb([250, 250, 250])
            }
        });
        let m = measure(&DynamicImage::ImageRgb8(img));
        assert_eq!(classify(&m, &facts("IMG-20200101-WA0001.jpg", false, 1080, 1080)).unwrap().kind, JunkKind::Graphic, "{m:?}");
        assert_eq!(classify(&m, &facts("IMG-20200101-WA0001.jpg", false, 1080, 2340)).unwrap().kind, JunkKind::Screenshot);
        assert!(classify(&m, &facts("IMG_4.JPG", true, 4000, 4000)).is_none());
    }

    #[test]
    fn screenshot_by_name_and_tiny_images() {
        let m = measure(&noisy_photo(false));
        assert_eq!(classify(&m, &facts("Screenshot_20210101-101010.png", false, 1080, 2400)).unwrap().kind, JunkKind::Screenshot);
        assert_eq!(classify(&m, &facts("sticker.webp", false, 300, 300)).unwrap().kind, JunkKind::Tiny);
    }
}
