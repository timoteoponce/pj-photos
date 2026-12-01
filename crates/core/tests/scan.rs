use image::{DynamicImage, ImageBuffer, Rgb};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn write_jpeg(path: &Path, seed: u8) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let img = DynamicImage::ImageRgb8(ImageBuffer::from_fn(800, 600, |x, y| {
        Rgb([(x / 3) as u8 ^ seed, (y / 3) as u8, seed])
    }));
    img.save(path).unwrap();
}

struct Fixture {
    _tmp: tempfile::TempDir,
    root: std::path::PathBuf,
    data: std::path::PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("library");
    let data = tmp.path().join("data");
    write_jpeg(&root.join("2021-wedding/IMG_0001.JPG"), 1);
    write_jpeg(&root.join("2021-wedding/IMG_0002.JPG"), 2);
    write_jpeg(&root.join("2023-trip/IMG-20230105-WA0001.jpg"), 3);
    write_jpeg(&root.join("_duplicates/old/IMG_0009.JPG"), 9); // excluded
    write_jpeg(&root.join(".hidden/IMG_0010.JPG"), 10); // excluded
    std::fs::write(root.join("2021-wedding/notes.pdf"), b"not a photo").unwrap();
    std::fs::write(root.join("2021-wedding/broken.jpg"), b"not really a jpeg").unwrap();
    Fixture { _tmp: tmp, root, data }
}

fn scan(f: &Fixture, opts: ScanOptions) -> anyhow::Result<pj_photos_core::scan::ScanReport> {
    let db = Db::open(&f.data.join("library.sqlite"))?;
    let config = Config { library_root: f.root.clone(), ..Config::default() };
    let scanner = Scanner {
        db: &db,
        config: &config,
        thumbs: ThumbStore::new(f.data.join("thumbs"), 256),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    scanner.run(&opts, &NoProgress)
}

#[test]
fn first_scan_indexes_and_second_is_incremental() {
    let f = fixture();
    let r = scan(&f, ScanOptions::default()).unwrap();
    assert_eq!((r.seen, r.new, r.indexed, r.errors), (4, 4, 3, 1));

    let db = Db::open(&f.data.join("library.sqlite")).unwrap();
    let s = db.stats().unwrap();
    assert_eq!((s.total, s.indexed, s.errors), (4, 3, 1));

    let (state, hash, src) = db.photo_by_path("2023-trip/IMG-20230105-WA0001.jpg").unwrap().unwrap();
    assert_eq!(state, "indexed");
    assert_eq!(src.as_deref(), Some("filename"));
    let thumbs = ThumbStore::new(f.data.join("thumbs"), 256);
    assert!(thumbs.exists(&hash.unwrap()));

    // Nothing changed: nothing re-read.
    let r = scan(&f, ScanOptions::default()).unwrap();
    assert_eq!((r.new, r.changed, r.indexed), (0, 0, 0));

    // Errors are retried only on request.
    let r = scan(&f, ScanOptions { retry_errors: true, ..Default::default() }).unwrap();
    assert_eq!(r.errors, 1);
}

#[test]
fn changed_and_removed_files_are_tracked() {
    let f = fixture();
    scan(&f, ScanOptions::default()).unwrap();

    // Different size → re-indexed.
    let p = f.root.join("2021-wedding/IMG_0001.JPG");
    let img = DynamicImage::ImageRgb8(ImageBuffer::from_pixel(640, 480, Rgb([10, 20, 30])));
    img.save(&p).unwrap();
    std::fs::remove_file(f.root.join("2021-wedding/IMG_0002.JPG")).unwrap();

    let r = scan(&f, ScanOptions::default()).unwrap();
    assert_eq!((r.changed, r.vanished, r.indexed), (1, 1, 1));

    let db = Db::open(&f.data.join("library.sqlite")).unwrap();
    assert_eq!(db.stats().unwrap().missing, 1);
}

#[test]
fn empty_or_unmounted_library_does_not_wipe_index() {
    let f = fixture();
    scan(&f, ScanOptions::default()).unwrap();

    // Simulate pCloud mounted but showing nothing.
    std::fs::rename(&f.root, f.root.with_extension("away")).unwrap();
    std::fs::create_dir_all(&f.root).unwrap();
    std::fs::write(f.root.join("readme.txt"), b"no photos here").unwrap();
    let err = scan(&f, ScanOptions::default()).unwrap_err();
    assert!(err.to_string().contains("refusing"), "{err}");

    // Not mounted at all (or mounted but empty, which is how a dropped mount looks).
    std::fs::remove_dir_all(&f.root).unwrap();
    let err = scan(&f, ScanOptions::default()).unwrap_err();
    assert!(err.to_string().contains("not available"), "{err}");

    let db = Db::open(&f.data.join("library.sqlite")).unwrap();
    assert_eq!(db.stats().unwrap().missing, 0);
    let jobs = db.jobs(10).unwrap();
    assert_eq!(jobs[0].state, "failed");
}

#[test]
fn walk_only_does_not_read_contents() {
    let f = fixture();
    let r = scan(&f, ScanOptions { walk_only: true, ..Default::default() }).unwrap();
    assert_eq!((r.new, r.indexed), (4, 0));
    let db = Db::open(&f.data.join("library.sqlite")).unwrap();
    assert_eq!(db.stats().unwrap().pending, 4);
}

#[test]
fn snapshot_round_trip_skips_reindexing() {
    let f = fixture();
    scan(&f, ScanOptions::default()).unwrap();
    let paths = pj_photos_core::AppPaths { data_dir: f.data.clone(), config_dir: f.data.clone() };
    let db = Db::open(&paths.db_file()).unwrap();
    let r = pj_photos_core::snapshot::save(&db, &paths, &f.root, &NoProgress).unwrap();
    assert!(r.db_bytes > 0);
    assert_eq!(r.thumbs_copied, 3);
    drop(db);

    // A "new machine": empty data dir, same library.
    let fresh = f.data.with_file_name("data2");
    let paths2 = pj_photos_core::AppPaths { data_dir: fresh.clone(), config_dir: fresh.clone() };
    assert!(pj_photos_core::snapshot::can_restore(&paths2, &f.root));
    assert_eq!(pj_photos_core::snapshot::restore(&paths2, &f.root, &NoProgress).unwrap(), 3);
    assert!(pj_photos_core::snapshot::restore(&paths2, &f.root, &NoProgress).is_err(), "never overwrites");

    let f2 = Fixture { _tmp: tempfile::tempdir().unwrap(), root: f.root.clone(), data: fresh };
    let r = scan(&f2, ScanOptions::default()).unwrap();
    assert_eq!((r.new, r.changed, r.indexed), (0, 0, 0), "restored index needs no re-reading");
}
