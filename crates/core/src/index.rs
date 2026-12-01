//! Indexing one file: read once, then hash, EXIF, decode, thumbnail, pHash.

use crate::db::IndexedFields;
use crate::decode;
use crate::hashing;
use crate::media::Kind;
use crate::metadata::{self, DateSource, Metadata};
use crate::thumbs::ThumbStore;
use anyhow::{Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use std::path::Path;

/// Files above this are hashed as a stream and not decoded (huge TIFFs, videos).
const MAX_IN_MEMORY: u64 = 256 * 1024 * 1024;

pub fn index_file(abs: &Path, kind: Kind, mtime: i64, size: u64, thumbs: &ThumbStore) -> Result<IndexedFields> {
    if kind == Kind::Video || size > MAX_IN_MEMORY {
        let hash = with_retry(|| {
            let f = std::fs::File::open(abs)?;
            hashing::content_hash_reader(std::io::BufReader::new(f)).map_err(std::io::Error::other)
        })
        .with_context(|| format!("reading {}", abs.display()))?;
        let mut out = IndexedFields { hash, ..Default::default() };
        apply_dates(&mut out, &Metadata::default(), abs, mtime);
        return Ok(out);
    }

    // One sequential read: on pCloud this is the download, everything after is local.
    let bytes = with_retry(|| std::fs::read(abs)).with_context(|| format!("reading {}", abs.display()))?;
    let hash = hashing::content_hash(&bytes);
    let exif = metadata::read_exif(&bytes);
    let meta = exif.as_ref().map(metadata::from_exif).unwrap_or_default();

    let mut out = IndexedFields {
        hash,
        make: meta.make.clone(),
        model: meta.model.clone(),
        serial: meta.serial.clone(),
        lat: meta.lat,
        lon: meta.lon,
        ..Default::default()
    };
    apply_dates(&mut out, &meta, abs, mtime);

    if matches!(kind, Kind::Image | Kind::Raw) {
        let img = decode::decode(kind, &bytes, exif.as_ref(), meta.orientation)
            .with_context(|| format!("decoding {}", abs.display()))?;
        drop(bytes);
        out.width = Some(img.width());
        out.height = Some(img.height());
        let thumb = thumbs.write(&out.hash, &img)?;
        drop(img);
        let p = hashing::perceptual(&thumb);
        out.phash = Some(p.phash);
        out.dhash = Some(p.dhash);
        out.has_thumb = true;
    }
    Ok(out)
}

fn apply_dates(out: &mut IndexedFields, meta: &Metadata, abs: &Path, mtime: i64) {
    let name = abs.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let (taken, src) = if let Some(t) = meta.taken_at {
        (Some(t), DateSource::Exif)
    } else if let Some(t) = metadata::date_from_filename(name) {
        (Some(t), DateSource::Filename)
    } else {
        (mtime_local(mtime), DateSource::FileTime)
    };
    out.taken_at = taken;
    out.taken_at_source = taken.map(|_| src.as_str());
}

fn mtime_local(mtime: i64) -> Option<NaiveDateTime> {
    DateTime::from_timestamp(mtime, 0).map(|d| d.with_timezone(&Local).naive_local())
}

/// pCloud Drive answers EIO / timeouts while a file is still being fetched;
/// a short wait and retry usually succeeds. Missing/permission errors are not retried.
fn with_retry<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    use std::io::ErrorKind::*;
    const WAITS: [u64; 3] = [2, 5, 15];
    let mut attempt = 0;
    loop {
        match f() {
            Err(e) if attempt < WAITS.len() && !matches!(e.kind(), NotFound | PermissionDenied | InvalidData) => {
                std::thread::sleep(std::time::Duration::from_secs(WAITS[attempt]));
                attempt += 1;
            }
            r => return r,
        }
    }
}
