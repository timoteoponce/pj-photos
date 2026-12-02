//! Video posters end to end: scan indexes a video (hash only), backfill adds a
//! poster, size, duration and the recorded date; failures are not retried.

use anyhow::{bail, Result};
use image::{DynamicImage, Rgb, RgbImage};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::video::{self, PosterSource};
use pj_photos_core::{browse, Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

/// A minimal MP4: 1920×1080 rotated to portrait, 12 s, recorded 2020-09-13 UTC.
fn movie() -> Vec<u8> {
    let created = (2_082_844_800i64 + 1_600_000_000) as u32;
    let mut mvhd = vec![0u8; 4];
    for v in [created, created, 600, 600 * 12] {
        mvhd.extend_from_slice(&v.to_be_bytes());
    }
    mvhd.extend_from_slice(&[0u8; 80]);
    let mut tkhd = vec![0u8; 40];
    for v in [0u32, 0x10000, 0, 0xFFFF_0000, 0, 0, 0, 0, 0x4000_0000, 1920 << 16, 1080 << 16] {
        tkhd.extend_from_slice(&v.to_be_bytes());
    }
    let moov = bx(b"moov", &[bx(b"mvhd", &mvhd), bx(b"trak", &bx(b"tkhd", &tkhd))].concat());
    [bx(b"ftyp", b"isom\0\0\0\0"), bx(b"mdat", &[7u8; 4096]), moov].concat()
}

struct Fake {
    calls: AtomicUsize,
    fail: bool,
}

impl PosterSource for Fake {
    fn poster(&self, _: &Path, _: u32) -> Result<DynamicImage> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            bail!("cannot decode");
        }
        Ok(DynamicImage::ImageRgb8(RgbImage::from_pixel(360, 640, Rgb([40, 120, 200]))))
    }
}

fn setup() -> (tempfile::TempDir, Db, std::path::PathBuf, ThumbStore) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("lib");
    std::fs::create_dir_all(root.join("2020-trip")).unwrap();
    std::fs::write(root.join("2020-trip/MVI_0001.MP4"), movie()).unwrap();
    let thumbs = ThumbStore::new(tmp.path().join("thumbs"), 512);
    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();
    let config = Config { library_root: root.clone(), ..Config::default() };
    Scanner { db: &db, config: &config, thumbs: thumbs.clone(), cancel: Arc::new(AtomicBool::new(false)) }
        .run(&ScanOptions::default(), &NoProgress)
        .unwrap();
    (tmp, db, root, thumbs)
}

#[test]
fn backfill_adds_poster_size_duration_and_date() {
    let (_tmp, db, root, thumbs) = setup();
    let before = &browse::items(&db).unwrap()[0];
    assert!(!before.has_thumb);
    assert_eq!(before.taken_at_source.as_deref(), Some("mtime"));

    let fake = Fake { calls: AtomicUsize::new(0), fail: false };
    let r = video::backfill(&db, &root, &thumbs, &fake, 512, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!((r.done, r.failed), (1, 0));

    let item = &browse::items(&db).unwrap()[0];
    assert!(item.has_thumb);
    assert!(thumbs.exists(item.hash.as_deref().unwrap()));
    assert_eq!((item.width, item.height, item.duration), (Some(1080), Some(1920), Some(12.0)));
    assert_eq!(item.taken_at_source.as_deref(), Some("exif"), "recorded date replaces the file-time guess");
    assert!(item.taken_at.as_deref().unwrap().starts_with("2020-09-1"));

    // Nothing left to do.
    let again = video::backfill(&db, &root, &thumbs, &fake, 512, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!(again.done + again.failed, 0);
    assert_eq!(fake.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn failed_posters_are_not_retried() {
    let (_tmp, db, root, thumbs) = setup();
    let bad = Fake { calls: AtomicUsize::new(0), fail: true };
    let r = video::backfill(&db, &root, &thumbs, &bad, 512, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!((r.done, r.failed), (0, 1));
    let item = &browse::items(&db).unwrap()[0];
    assert!(!item.has_thumb);
    assert_eq!(item.duration, Some(12.0), "metadata is still recorded");
    video::backfill(&db, &root, &thumbs, &bad, 512, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!(bad.calls.load(Ordering::SeqCst), 1);
}
