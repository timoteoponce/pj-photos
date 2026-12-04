//! Videos: poster thumbnails and basic metadata.
//!
//! Metadata (size, rotation, duration, recording date) comes from a small
//! reader for the MP4/QuickTime container (mp4, mov, m4v, 3gp): pure Rust, the
//! same on every platform. Poster frames need a video decoder, so they come
//! from a [`PosterSource`]: ffmpeg when it is installed and works, otherwise
//! macOS Quick Look (`qlmanage`), which ships with the system.

use crate::db::Db;
use crate::progress::Progress;
use crate::thumbs::ThumbStore;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use image::DynamicImage;
use rayon::prelude::*;
use rusqlite::{params, OptionalExtension};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

// ---------- metadata ----------

#[derive(Debug, Default, Clone, PartialEq)]
pub struct VideoMeta {
    /// Display size (rotation applied).
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration: Option<f64>,
    /// When the camera says it was recorded (local time).
    pub created: Option<NaiveDateTime>,
    /// Where it was recorded (ISO 6709 in `udta/©xyz` or Apple's location key).
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

/// Read size, duration and recording time from an MP4/QuickTime file.
/// Only box headers and the small `moov` box are read, never the video data.
pub fn read_meta(path: &Path) -> Result<VideoMeta> {
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    let moov = find_box(&mut f, 0, len, b"moov")?.context("no moov box (not an MP4/QuickTime file?)")?;
    if moov.1 > 64 * 1024 * 1024 {
        bail!("moov box too large");
    }
    let mut buf = vec![0u8; moov.1 as usize];
    f.seek(SeekFrom::Start(moov.0))?;
    f.read_exact(&mut buf)?;
    Ok(parse_moov(&buf))
}

/// Find a box of `kind` among the boxes in `[start, end)`; returns its body (offset, length).
fn find_box(f: &mut std::fs::File, start: u64, end: u64, kind: &[u8; 4]) -> Result<Option<(u64, u64)>> {
    let mut pos = start;
    while pos + 8 <= end {
        f.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 16];
        f.read_exact(&mut h[..8])?;
        let mut size = u32::from_be_bytes(h[..4].try_into().unwrap()) as u64;
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut h[8..16])?;
            size = u64::from_be_bytes(h[8..16].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = end - pos;
        }
        if size < header {
            bail!("corrupt box at {pos}");
        }
        if &h[4..8] == kind {
            return Ok(Some((pos + header, size - header)));
        }
        pos += size;
    }
    Ok(None)
}

/// Child boxes of a box body: (kind, body).
fn children(body: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut out = Vec::new();
    let mut p = 0;
    while p + 8 <= body.len() {
        let mut size = u32::from_be_bytes(body[p..p + 4].try_into().unwrap()) as usize;
        let mut header = 8;
        if size == 1 && p + 16 <= body.len() {
            size = u64::from_be_bytes(body[p + 8..p + 16].try_into().unwrap()) as usize;
            header = 16;
        } else if size == 0 {
            size = body.len() - p;
        }
        if size < header || p + size > body.len() {
            break;
        }
        out.push((&body[p + 4..p + 8], &body[p + header..p + size]));
        p += size;
    }
    out
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes(s.try_into().unwrap()))
}
fn be64(b: &[u8], at: usize) -> Option<u64> {
    b.get(at..at + 8).map(|s| u64::from_be_bytes(s.try_into().unwrap()))
}

/// Seconds between 1904-01-01 (QuickTime epoch) and 1970-01-01.
const QT_EPOCH_OFFSET: i64 = 2_082_844_800;

fn parse_moov(moov: &[u8]) -> VideoMeta {
    let mut m = VideoMeta::default();
    for (kind, body) in children(moov) {
        match kind {
            b"mvhd" => {
                let v1 = body.first() == Some(&1);
                let (created, timescale, duration) = if v1 {
                    (be64(body, 4), be32(body, 20).map(u64::from), be64(body, 24))
                } else {
                    (be32(body, 4).map(u64::from), be32(body, 12).map(u64::from), be32(body, 16).map(u64::from))
                };
                if let (Some(ts), Some(d)) = (timescale, duration) {
                    if ts > 0 && d > 0 && d != u32::MAX as u64 {
                        m.duration = Some(d as f64 / ts as f64);
                    }
                }
                m.created = created.and_then(qt_time);
            }
            b"trak" => {
                if m.width.is_some() {
                    continue;
                }
                if let Some((_, tkhd)) = children(body).into_iter().find(|(k, _)| k == b"tkhd") {
                    // Width/height are the last two 16.16 fields, preceded by the 3×3 matrix.
                    let n = tkhd.len();
                    let (Some(w), Some(h)) = (be32(tkhd, n.wrapping_sub(8)), be32(tkhd, n.wrapping_sub(4))) else { continue };
                    let (w, h) = (w >> 16, h >> 16);
                    if w == 0 || h == 0 {
                        continue; // audio track
                    }
                    // Matrix a, b at the start of the 36-byte matrix: a == 0 means ±90°.
                    let a = be32(tkhd, n.wrapping_sub(8 + 36)).unwrap_or(0x10000);
                    let rotated = a == 0;
                    (m.width, m.height) = if rotated { (Some(h), Some(w)) } else { (Some(w), Some(h)) };
                }
            }
            b"udta" => {
                if let Some((_, xyz)) = children(body).into_iter().find(|(k, _)| *k == b"\xa9xyz") {
                    // u16 length, u16 language, then the text.
                    let n = be16(xyz, 0).unwrap_or(0) as usize;
                    if let Some(text) = xyz.get(4..4 + n) {
                        set_location(&mut m, text);
                    }
                }
            }
            b"meta" => apple_location(&mut m, body),
            _ => {}
        }
    }
    m
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    b.get(at..at + 2).map(|s| u16::from_be_bytes(s.try_into().unwrap()))
}

fn set_location(m: &mut VideoMeta, text: &[u8]) {
    if m.lat.is_some() {
        return;
    }
    if let Some((lat, lon)) = std::str::from_utf8(text).ok().and_then(parse_iso6709) {
        (m.lat, m.lon) = (Some(lat), Some(lon));
    }
}

/// QuickTime metadata (`moov/meta`): `keys` names the entries, `ilst` holds
/// their values by 1-based index; we want `com.apple.quicktime.location.ISO6709`.
fn apple_location(m: &mut VideoMeta, meta: &[u8]) {
    // In MP4 files `meta` is a full box (4 bytes of version/flags first).
    let mut kids = children(meta);
    if !kids.iter().any(|(k, _)| *k == b"keys") {
        kids = meta.get(4..).map(children).unwrap_or_default();
    }
    let Some((_, keys)) = kids.iter().find(|(k, _)| *k == b"keys") else { return };
    let Some((_, ilst)) = kids.iter().find(|(k, _)| *k == b"ilst") else { return };
    let count = be32(keys, 4).unwrap_or(0) as usize;
    let mut p = 8;
    let mut wanted = None;
    for i in 1..=count {
        let Some(size) = be32(keys, p).map(|s| s as usize) else { break };
        if size < 8 || p + size > keys.len() {
            break;
        }
        if &keys[p + 8..p + size] == b"com.apple.quicktime.location.ISO6709" {
            wanted = Some(i as u32);
            break;
        }
        p += size;
    }
    let Some(index) = wanted else { return };
    for (kind, item) in children(ilst) {
        if u32::from_be_bytes(kind.try_into().unwrap()) != index {
            continue;
        }
        if let Some((_, data)) = children(item).into_iter().find(|(k, _)| *k == b"data") {
            // type (4) + locale (4), then the value.
            if let Some(text) = data.get(8..) {
                set_location(m, text);
            }
        }
    }
}

/// `+48.8584+002.2945+035.000/` (decimal degrees, optional altitude) → (lat, lon).
/// Rejects 0,0 (a camera with no fix) and out-of-range values.
pub fn parse_iso6709(s: &str) -> Option<(f64, f64)> {
    let s = s.trim().trim_end_matches('\0').trim_end_matches('/');
    let b = s.as_bytes();
    let mut starts: Vec<usize> = (0..b.len()).filter(|&i| b[i] == b'+' || b[i] == b'-').collect();
    if starts.first() != Some(&0) || starts.len() < 2 {
        return None;
    }
    starts.push(b.len());
    let lat: f64 = s[starts[0]..starts[1]].parse().ok()?;
    let lon: f64 = s[starts[1]..starts[2]].parse().ok()?;
    let ok = lat.abs() <= 90.0 && lon.abs() <= 180.0 && !(lat.abs() < 0.001 && lon.abs() < 0.001);
    ok.then_some((lat, lon))
}

/// QuickTime timestamps are UTC seconds since 1904; zero/garbage means unset.
fn qt_time(secs: u64) -> Option<NaiveDateTime> {
    let unix = secs as i64 - QT_EPOCH_OFFSET;
    let dt = DateTime::from_timestamp(unix, 0)?;
    use chrono::Datelike;
    (dt.year() >= 1995 && dt.timestamp() <= chrono::Utc::now().timestamp() + 86_400).then(|| dt.with_timezone(&Local).naive_local())
}

// ---------- posters ----------

/// Something that can render a frame of a video.
pub trait PosterSource: Sync {
    fn poster(&self, path: &Path, max_size: u32) -> Result<DynamicImage>;
}

/// ffmpeg if installed and working, else Quick Look on macOS.
pub struct SystemPosters;

impl SystemPosters {
    /// Whether any poster tool is usable on this machine.
    pub fn available() -> bool {
        ffmpeg().is_some() || qlmanage().is_some()
    }
}

impl PosterSource for SystemPosters {
    fn poster(&self, path: &Path, max_size: u32) -> Result<DynamicImage> {
        let mut errors = Vec::new();
        if let Some(ff) = ffmpeg() {
            // A second in avoids black fade-ins; very short clips fall back to the first frame.
            for at in ["1", "0"] {
                match ffmpeg_frame(ff, path, at, max_size) {
                    Ok(img) => return Ok(img),
                    Err(e) => errors.push(format!("ffmpeg: {e:#}")),
                }
            }
        }
        if let Some(ql) = qlmanage() {
            match quicklook_frame(ql, path, max_size) {
                Ok(img) => return Ok(img),
                Err(e) => errors.push(format!("Quick Look: {e:#}")),
            }
        }
        if errors.is_empty() {
            bail!("no video tool available (install ffmpeg)");
        }
        bail!("{}", errors.join("; "))
    }
}

fn ffmpeg_frame(ff: &Path, path: &Path, at: &str, max_size: u32) -> Result<DynamicImage> {
    let scale = format!("scale={max_size}:{max_size}:force_original_aspect_ratio=decrease");
    let out = Command::new(ff)
        .args(["-v", "error", "-nostdin", "-ss", at, "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-vf", &scale, "-f", "image2pipe", "-c:v", "png", "-"])
        .output()?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("no frame"));
    }
    Ok(image::load_from_memory(&out.stdout)?)
}

fn quicklook_frame(ql: &Path, path: &Path, max_size: u32) -> Result<DynamicImage> {
    let dir = tempdir()?;
    let out = Command::new(ql).args(["-t", "-s", &max_size.to_string(), "-o"]).arg(&dir).arg(path).output()?;
    let png = dir.join(format!("{}.png", path.file_name().unwrap_or_default().to_string_lossy()));
    let res = if png.is_file() {
        image::open(&png).map_err(Into::into)
    } else {
        Err(anyhow::anyhow!("no thumbnail ({})", String::from_utf8_lossy(&out.stderr).trim()))
    };
    let _ = std::fs::remove_dir_all(&dir);
    res
}

fn tempdir() -> Result<PathBuf> {
    use std::sync::atomic::AtomicU64;
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!("pj-photos-poster-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&d)?;
    Ok(d)
}

/// Look in PATH and the usual install folders (apps launched from Finder get a minimal PATH).
fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    dirs.into_iter().map(|d| d.join(&exe)).find(|p| p.is_file())
}

/// ffmpeg, only if it actually runs (a broken Homebrew install fails to load its libraries).
fn ffmpeg() -> Option<&'static Path> {
    static FF: OnceLock<Option<PathBuf>> = OnceLock::new();
    FF.get_or_init(|| {
        let p = find_tool("ffmpeg")?;
        let ok = Command::new(&p).arg("-version").output().map(|o| o.status.success()).unwrap_or(false);
        ok.then_some(p)
    })
    .as_deref()
}

fn qlmanage() -> Option<&'static Path> {
    static QL: OnceLock<Option<PathBuf>> = OnceLock::new();
    QL.get_or_init(|| if cfg!(target_os = "macos") { find_tool("qlmanage") } else { None }).as_deref()
}

// ---------- filling in the index ----------

/// Read the recording location of videos indexed before locations were
/// read. Only fills videos that have none; runs once (`once_tasks`).
/// Returns how many got a location.
pub fn recover_locations(db: &Db, root: &Path, progress: &dyn Progress) -> Result<u64> {
    const TASK: &str = "video-locations-1";
    if db.conn.query_row("SELECT 1 FROM once_tasks WHERE name=?1", [TASK], |_| Ok(())).optional()?.is_some() {
        return Ok(0);
    }
    let todo: Vec<(i64, String)> = db
        .conn
        .prepare("SELECT id, rel_path FROM photos WHERE kind='video' AND state='indexed' AND missing=0 AND quarantine_run IS NULL AND lat IS NULL")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    progress.phase("Reading video locations", Some(todo.len() as u64));
    let found: Vec<(i64, f64, f64)> = todo
        .par_iter()
        .filter_map(|(id, rel)| {
            let m = read_meta(&root.join(rel)).ok();
            progress.inc(1);
            let m = m?;
            Some((*id, m.lat?, m.lon?))
        })
        .collect();
    let tx = db.conn.unchecked_transaction()?;
    for (id, lat, lon) in &found {
        tx.execute("UPDATE photos SET lat=?2, lon=?3 WHERE id=?1 AND lat IS NULL", params![id, lat, lon])?;
    }
    tx.execute("INSERT OR REPLACE INTO once_tasks(name, done_at) VALUES (?1, ?2)", params![TASK, crate::db::now()])?;
    tx.commit()?;
    Ok(found.len() as u64)
}

#[derive(Debug, Default)]
pub struct VideoReport {
    pub done: u64,
    pub failed: u64,
    pub cancelled: bool,
}

/// Give every indexed video without one a poster thumbnail, its size and
/// duration, and (if its date was only a file-time guess) the recorded date.
/// Videos that fail are marked and not retried until they change.
pub fn backfill(
    db: &Db,
    root: &Path,
    thumbs: &ThumbStore,
    posters: &dyn PosterSource,
    max_size: u32,
    cancel: &AtomicBool,
    progress: &dyn Progress,
) -> Result<VideoReport> {
    let todo: Vec<(i64, String, String, Option<String>)> = {
        let mut s = db.conn.prepare(
            "SELECT id, rel_path, hash, taken_at_source FROM photos
             WHERE kind='video' AND state='indexed' AND missing=0 AND quarantine_run IS NULL
               AND has_thumb=0 AND hash IS NOT NULL ORDER BY rel_path",
        )?;
        let v = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    let mut report = VideoReport::default();
    if todo.is_empty() {
        return Ok(report);
    }
    progress.phase("Video thumbnails", Some(todo.len() as u64));
    // Each poster is an external process; a few at a time is plenty.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build()?;
    for chunk in todo.chunks(32) {
        if cancel.load(Ordering::SeqCst) {
            report.cancelled = true;
            break;
        }
        let results: Vec<_> = pool.install(|| {
            chunk
                .par_iter()
                .map(|(id, rel, hash, src)| {
                    let abs = root.join(rel);
                    let meta = read_meta(&abs).unwrap_or_default();
                    let poster = if thumbs.exists(hash) {
                        Ok(())
                    } else {
                        posters.poster(&abs, max_size).and_then(|img| thumbs.write(hash, &img).map(|_| ()))
                    };
                    progress.inc(1);
                    (*id, rel.clone(), src.clone(), meta, poster)
                })
                .collect()
        });
        let tx = db.conn.unchecked_transaction()?;
        for (id, rel, src, meta, poster) in results {
            let ok = poster.is_ok();
            if let Err(e) = &poster {
                progress.message(&format!("{rel}: {e:#}"));
                report.failed += 1;
            } else {
                report.done += 1;
            }
            let better_date = meta.created.filter(|_| src.as_deref() == Some("mtime"));
            tx.execute(
                "UPDATE photos SET has_thumb=?2, width=COALESCE(?3, width), height=COALESCE(?4, height), duration=?5,
                        taken_at=COALESCE(?6, taken_at), taken_at_source=CASE WHEN ?6 IS NULL THEN taken_at_source ELSE 'exif' END,
                        lat=CASE WHEN lat IS NULL THEN ?7 ELSE lat END, lon=CASE WHEN lat IS NULL THEN ?8 ELSE lon END
                 WHERE id=?1",
                params![
                    id,
                    if ok { 1 } else { -1 },
                    meta.width,
                    meta.height,
                    meta.duration,
                    better_date.map(|d| d.format(crate::db::DATE_FMT).to_string()),
                    meta.lat,
                    meta.lon,
                ],
            )?;
        }
        tx.commit()?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }

    fn tkhd(w: u32, h: u32, rotated: bool) -> Vec<u8> {
        let mut b = vec![0u8; 84 - 36 - 8]; // version/flags … volume/reserved (v0 layout)
        let (a, bb, c, d) = if rotated { (0u32, 0x10000u32, 0xFFFF_0000u32, 0u32) } else { (0x10000, 0, 0, 0x10000) };
        for v in [a, bb, 0, c, d, 0, 0, 0, 0x4000_0000] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend_from_slice(&(w << 16).to_be_bytes());
        b.extend_from_slice(&(h << 16).to_be_bytes());
        bx(b"tkhd", &b)
    }

    fn movie(rotated: bool) -> Vec<u8> {
        // mvhd v0: version/flags, created, modified, timescale, duration, …
        let created = (QT_EPOCH_OFFSET + 1_600_000_000) as u32; // 2020-09-13 UTC
        let mut mvhd = vec![0u8; 4];
        for v in [created, created, 600, 600 * 12] {
            mvhd.extend_from_slice(&v.to_be_bytes());
        }
        mvhd.extend_from_slice(&[0u8; 80]);
        let audio = bx(b"trak", &tkhd(0, 0, false));
        let video = bx(b"trak", &tkhd(1920, 1080, rotated));
        let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), audio, video].concat());
        [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", &[0u8; 100]), moov].concat()
    }

    #[test]
    fn reads_size_duration_date_and_rotation() {
        let dir = std::env::temp_dir().join(format!("pj-video-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (rotated, (w, h)) in [(false, (1920, 1080)), (true, (1080, 1920))] {
            let p = dir.join(format!("v{rotated}.mp4"));
            std::fs::write(&p, movie(rotated)).unwrap();
            let m = read_meta(&p).unwrap();
            assert_eq!((m.width, m.height), (Some(w), Some(h)));
            assert_eq!(m.duration, Some(12.0));
            let want = DateTime::from_timestamp(1_600_000_000, 0).unwrap().with_timezone(&Local).naive_local();
            assert_eq!(m.created, Some(want));
        }
        let junk = dir.join("junk.mp4");
        std::fs::write(&junk, b"not a movie at all").unwrap();
        assert!(read_meta(&junk).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unset_quicktime_dates_are_ignored() {
        assert_eq!(qt_time(0), None);
        assert!(qt_time((QT_EPOCH_OFFSET + 1_600_000_000) as u64).is_some());
    }

    #[test]
    fn parses_iso6709() {
        assert_eq!(parse_iso6709("-17.7975-063.1447/"), Some((-17.7975, -63.1447)));
        assert_eq!(parse_iso6709("+48.8584+002.2945+035.000/"), Some((48.8584, 2.2945)));
        assert_eq!(parse_iso6709("+00.0000+000.0000/"), None, "no fix");
        assert_eq!(parse_iso6709("garbage"), None);
        assert_eq!(parse_iso6709("+95.0+010.0/"), None);
    }

    #[test]
    fn reads_both_location_forms() {
        // Android / older cameras: moov/udta/©xyz.
        let text = b"-17.7975-063.1447/";
        let mut xyz = (text.len() as u16).to_be_bytes().to_vec();
        xyz.extend_from_slice(&[0x15, 0xc7]);
        xyz.extend_from_slice(text);
        let moov = bx(b"udta", &bx(b"\xa9xyz", &xyz));
        let m = parse_moov(&moov);
        assert_eq!((m.lat, m.lon), (Some(-17.7975), Some(-63.1447)));

        // iPhone: moov/meta with keys + ilst.
        let name = b"com.apple.quicktime.location.ISO6709";
        let mut keys = vec![0u8; 4];
        keys.extend_from_slice(&2u32.to_be_bytes());
        for k in [&b"com.apple.quicktime.make"[..], &name[..]] {
            keys.extend_from_slice(&((k.len() + 8) as u32).to_be_bytes());
            keys.extend_from_slice(b"mdta");
            keys.extend_from_slice(k);
        }
        let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
        data.extend_from_slice(b"+46.9480+007.4474+540.000/");
        let item = |i: u32, d: &[u8]| {
            let body = bx(b"data", d);
            let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(&i.to_be_bytes());
            v.extend_from_slice(&body);
            v
        };
        let ilst = bx(b"ilst", &[item(1, b"\0\0\0\x01\0\0\0\0Apple"), item(2, &data)].concat());
        let meta = bx(b"meta", &[bx(b"hdlr", &[0u8; 24]), bx(b"keys", &keys), ilst].concat());
        let m = parse_moov(&meta);
        assert_eq!((m.lat, m.lon), (Some(46.948), Some(7.4474)));
    }
}
