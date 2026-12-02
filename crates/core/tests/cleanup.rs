//! Quality analysis end to end: scan → analyse → suggest → move to
//! `_cleanup/` → rescan ignores it → undo → "keep" hides it for good.

use image::{DynamicImage, Rgb, RgbImage};
use pj_photos_core::actions::{self, Purpose};
use pj_photos_core::quality::{self, JunkKind};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn save(img: &DynamicImage, path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    img.save(path).unwrap();
}

fn scan(db: &Db, root: &Path, data: &Path) {
    let config = Config { library_root: root.into(), ..Config::default() };
    let s = Scanner { db, config: &config, thumbs: thumbs(data), cancel: Arc::new(AtomicBool::new(false)) };
    s.run(&ScanOptions::default(), &NoProgress).unwrap();
}

fn thumbs(data: &Path) -> ThumbStore {
    ThumbStore::new(data.join("thumbs"), 512)
}

fn photo() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(1024, 768, |x, y| {
        let n = ((x * 7919 + y * 104729) ^ (x * y)) % 61;
        let base = if ((x as f64 / 140.0).sin() + (y as f64 / 90.0).cos()) > 0.3 { 170 } else { 60 };
        let v = (base + n) as u8;
        Rgb([v, v.saturating_sub(15), v.saturating_add(10)])
    }))
}

fn flyer() -> DynamicImage {
    DynamicImage::ImageRgb8(RgbImage::from_fn(1080, 1080, |x, y| {
        let text = (y % 80) < 28 && (x % 18) < 6 && x > 80 && x < 1000 && y > 540;
        if text {
            Rgb([15, 15, 15])
        } else if y < 500 {
            Rgb([200, 30, 50])
        } else {
            Rgb([250, 250, 250])
        }
    }))
}

#[test]
fn suggest_move_undo_keep() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, data) = (tmp.path().join("lib"), tmp.path().join("data"));
    save(&photo(), &root.join("2021-trip/IMG_0001.JPG"));
    save(&flyer(), &root.join("2021-trip/IMG-20210101-WA0007.jpg"));
    save(&DynamicImage::ImageRgb8(RgbImage::from_pixel(800, 600, Rgb([2, 2, 2]))), &root.join("2021-trip/IMG_0002.JPG"));

    let db = Db::open(&data.join("library.sqlite")).unwrap();
    scan(&db, &root, &data);
    let cancel = AtomicBool::new(false);
    let r = quality::analyze(&db, &thumbs(&data), &cancel, &NoProgress).unwrap();
    assert_eq!(r.analyzed, 3);
    // Incremental: nothing left to do.
    assert_eq!(quality::analyze(&db, &thumbs(&data), &cancel, &NoProgress).unwrap().analyzed, 0);

    let s = quality::suggestions(&db).unwrap();
    let got: Vec<(JunkKind, &str)> = s.iter().map(|s| (s.verdict.kind, s.rel_path.as_str())).collect();
    assert_eq!(
        got,
        vec![(JunkKind::Graphic, "2021-trip/IMG-20210101-WA0007.jpg"), (JunkKind::Accidental, "2021-trip/IMG_0002.JPG")],
        "{s:#?}"
    );

    // Move the flyer away.
    let flyer_s: Vec<_> = s.iter().filter(|s| s.verdict.kind == JunkKind::Graphic).collect();
    let rep = actions::apply_for(&db, &root, &quality::plan(&flyer_s), Purpose::Cleanup, &NoProgress).unwrap();
    assert_eq!(rep.moved, 1);
    let moved_to = root.join("_cleanup").join(&rep.run_id).join("2021-trip/IMG-20210101-WA0007.jpg");
    assert!(moved_to.is_file());
    assert!(!root.join("2021-trip/IMG-20210101-WA0007.jpg").exists());
    assert!(root.join("_cleanup").join(&rep.run_id).join("manifest.jsonl").is_file());

    // A rescan neither re-indexes _cleanup/ nor marks anything missing.
    scan(&db, &root, &data);
    assert_eq!(db.stats().unwrap().total, 2);
    assert_eq!(quality::suggestions(&db).unwrap().len(), 1);

    let runs = actions::runs(&db).unwrap();
    assert_eq!(runs[0].purpose, Purpose::Cleanup);
    assert_eq!(runs[0].folder, format!("_cleanup/{}", rep.run_id));

    // Undo puts it back and it is suggested again…
    let u = actions::undo(&db, &root, &rep.run_id, &NoProgress).unwrap();
    assert_eq!(u.restored, 1);
    assert!(root.join("2021-trip/IMG-20210101-WA0007.jpg").is_file());
    assert_eq!(quality::suggestions(&db).unwrap().len(), 2);

    // …until the user says "keep".
    let hashes: Vec<String> = quality::suggestions(&db).unwrap().into_iter().map(|s| s.hash).collect();
    quality::keep(&db, &hashes).unwrap();
    assert!(quality::suggestions(&db).unwrap().is_empty());
}

#[test]
fn purge_trashes_run_folders_and_clears_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, data, bin) = (tmp.path().join("lib"), tmp.path().join("data"), tmp.path().join("trash"));
    save(&photo(), &root.join("2021-trip/IMG_0001.JPG"));
    save(&flyer(), &root.join("2021-trip/IMG-20210101-WA0007.jpg"));
    save(&DynamicImage::ImageRgb8(RgbImage::from_pixel(800, 600, Rgb([2, 2, 2]))), &root.join("2021-trip/IMG_0002.JPG"));
    let db = Db::open(&data.join("library.sqlite")).unwrap();
    scan(&db, &root, &data);
    quality::analyze(&db, &thumbs(&data), &AtomicBool::new(false), &NoProgress).unwrap();
    let s = quality::suggestions(&db).unwrap();
    let pick = |k: JunkKind| s.iter().filter(|x| x.verdict.kind == k).collect::<Vec<_>>();

    // One run undone, one still holding the black frame.
    let undone = actions::apply_for(&db, &root, &quality::plan(&pick(JunkKind::Graphic)), Purpose::Cleanup, &NoProgress).unwrap();
    actions::undo(&db, &root, &undone.run_id, &NoProgress).unwrap();
    let kept = actions::apply_for(&db, &root, &quality::plan(&pick(JunkKind::Accidental)), Purpose::Cleanup, &NoProgress).unwrap();
    assert_eq!(actions::runs(&db).unwrap().len(), 2);

    std::fs::create_dir_all(&bin).unwrap();
    let dispose = |p: &std::path::Path| -> anyhow::Result<()> {
        std::fs::rename(p, bin.join(p.file_name().unwrap()))?;
        Ok(())
    };
    let r = actions::purge_with(&db, &root, None, &NoProgress, &dispose).unwrap();
    assert_eq!((r.runs, r.files), (2, 1), "{r:?}");
    assert!(r.failed.is_empty());

    assert!(actions::runs(&db).unwrap().is_empty());
    assert!(!root.join("_cleanup").exists(), "empty _cleanup folder removed");
    assert!(bin.join(&kept.run_id).join("2021-trip/IMG_0002.JPG").is_file(), "moved file is in the trash");
    assert!(root.join("2021-trip/IMG-20210101-WA0007.jpg").is_file(), "undone run's file untouched");
    assert!(root.join("2021-trip/IMG_0001.JPG").is_file());
    // The index forgets the trashed file; a rescan finds nothing new or missing.
    scan(&db, &root, &data);
    assert_eq!(db.stats().unwrap().total, 2);
    assert_eq!(db.stats().unwrap().missing, 0);
}

#[test]
fn delete_restore_and_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, data, bin) = (tmp.path().join("lib"), tmp.path().join("data"), tmp.path().join("trash"));
    save(&photo(), &root.join("2021-trip/IMG_0001.JPG"));
    save(&flyer(), &root.join("2021-trip/IMG_0002.JPG"));
    save(&DynamicImage::ImageRgb8(RgbImage::from_pixel(800, 600, Rgb([2, 2, 2]))), &root.join("2021-trip/IMG_0003.JPG"));
    let db = Db::open(&data.join("library.sqlite")).unwrap();
    scan(&db, &root, &data);
    let ids: Vec<i64> = pj_photos_core::browse::items(&db).unwrap().iter().map(|i| i.id).collect();
    assert_eq!(ids.len(), 3);

    // Delete two: they leave the library view and show up in Recently Deleted.
    let r = actions::apply_for(&db, &root, &actions::plan_delete(&db, &ids[..2]).unwrap(), Purpose::Deleted, &NoProgress).unwrap();
    assert_eq!(r.moved, 2);
    assert_eq!(pj_photos_core::browse::items(&db).unwrap().len(), 1);
    let deleted = pj_photos_core::browse::deleted(&db).unwrap();
    assert_eq!(deleted.len(), 2);
    assert!(deleted.iter().all(|d| d.deleted_at.is_some() && d.rel_path.starts_with("_deleted/")));
    // Deleting the same photo again is a no-op.
    assert!(actions::plan_delete(&db, &ids[..1]).unwrap().is_empty());
    // A rescan neither indexes _deleted/ nor loses track of anything.
    scan(&db, &root, &data);
    assert_eq!(db.stats().unwrap().total, 1);

    // Restore one; the run stays open while the other is still deleted.
    let back = actions::restore(&db, &root, &[deleted[0].id], &NoProgress).unwrap();
    assert_eq!(back.restored, 1);
    assert_eq!(pj_photos_core::browse::items(&db).unwrap().len(), 2);
    assert!(actions::runs(&db).unwrap()[0].undone_at.is_none());

    // Empty sends the rest to the trash; other history is untouched.
    std::fs::create_dir_all(&bin).unwrap();
    let dispose = |p: &std::path::Path| -> anyhow::Result<()> {
        std::fs::rename(p, bin.join(p.file_name().unwrap()))?;
        Ok(())
    };
    let e = actions::purge_with(&db, &root, Some(Purpose::Deleted), &NoProgress, &dispose).unwrap();
    assert_eq!(e.files, 1);
    assert!(pj_photos_core::browse::deleted(&db).unwrap().is_empty());
    assert!(!root.join("_deleted").exists());
    assert_eq!(pj_photos_core::browse::items(&db).unwrap().len(), 2);
    assert_eq!(std::fs::read_dir(&bin).unwrap().count(), 1);
}
