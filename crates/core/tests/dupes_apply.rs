use image::{imageops::FilterType, DynamicImage, ImageBuffer, Rgb};
use pj_photos_core::actions;
use pj_photos_core::dupes::{find_groups, DupKind, DupeOptions};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn scene(seed: u32) -> DynamicImage {
    let (w, h) = (1200u32, 900u32);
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

fn save(img: &DynamicImage, path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    img.save(path).unwrap();
}

fn scan(db: &Db, root: &Path, data: &Path) {
    let config = Config { library_root: root.into(), ..Config::default() };
    let s = Scanner { db, config: &config, thumbs: ThumbStore::new(data.join("thumbs"), 256), cancel: Arc::new(AtomicBool::new(false)) };
    s.run(&ScanOptions::default(), &NoProgress).unwrap();
}

#[test]
fn apply_then_undo_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let (root, data) = (tmp.path().join("lib"), tmp.path().join("data"));
    let a = scene(1);
    save(&a, &root.join("2021-wedding/IMG_0001.JPG"));
    std::fs::copy(root.join("2021-wedding/IMG_0001.JPG"), {
        std::fs::create_dir_all(root.join("uploads")).unwrap();
        root.join("uploads/IMG_0001.JPG")
    })
    .unwrap();
    save(&a.resize(400, 300, FilterType::Triangle), &root.join("2021-wedding/IMG-20210515-WA0001.jpg"));
    save(&scene(2), &root.join("2021-wedding/IMG_0002.JPG"));

    let db = Db::open(&data.join("library.sqlite")).unwrap();
    scan(&db, &root, &data);

    let groups = find_groups(&db.photos_for_dupes().unwrap(), &DupeOptions::default(), None);
    let kinds: Vec<DupKind> = groups.iter().map(|g| g.kind).collect();
    assert_eq!(kinds, vec![DupKind::Exact, DupKind::Reshare], "{groups:#?}");

    let moves = actions::plan(&groups);
    assert_eq!(moves.len(), 2);
    let r = actions::apply(&db, &root, &moves, &NoProgress).unwrap();
    assert_eq!(r.moved, 2, "{:?}", r.skipped);
    assert!(root.join("2021-wedding/IMG_0001.JPG").exists(), "keeper stays");
    assert!(!root.join("uploads/IMG_0001.JPG").exists());
    assert!(!root.join("2021-wedding/IMG-20210515-WA0001.jpg").exists());
    let qdir = root.join("_duplicates").join(&r.run_id);
    assert!(qdir.join("uploads/IMG_0001.JPG").exists());
    assert!(qdir.join("2021-wedding/IMG-20210515-WA0001.jpg").exists());
    assert_eq!(std::fs::read_to_string(qdir.join("manifest.jsonl")).unwrap().lines().count(), 2);

    // A re-scan doesn't see moved files as new or missing, and finds nothing left.
    scan(&db, &root, &data);
    let s = db.stats().unwrap();
    assert_eq!((s.total, s.missing), (2, 0));
    assert!(find_groups(&db.photos_for_dupes().unwrap(), &DupeOptions::default(), None).is_empty());

    // Applying the same (stale) plan again is a no-op.
    let again = actions::apply(&db, &root, &moves, &NoProgress).unwrap();
    assert_eq!(again.moved, 0);

    // Undo puts everything back.
    let u = actions::undo(&db, &root, &r.run_id, &NoProgress).unwrap();
    assert_eq!(u.restored, 2, "{:?}", u.skipped);
    assert!(root.join("uploads/IMG_0001.JPG").exists());
    assert!(root.join("2021-wedding/IMG-20210515-WA0001.jpg").exists());
    scan(&db, &root, &data);
    assert_eq!(db.stats().unwrap().total, 4);
    assert_eq!(find_groups(&db.photos_for_dupes().unwrap(), &DupeOptions::default(), None).len(), 2);
}

#[test]
fn ignored_groups_are_remembered() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("db.sqlite")).unwrap();
    db.ignore_dupe("burst:a,b").unwrap();
    db.ignore_dupe("burst:a,b").unwrap();
    assert!(db.ignored_dupe_keys().unwrap().contains("burst:a,b"));
}
