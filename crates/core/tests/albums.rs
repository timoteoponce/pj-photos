//! Albums: membership by content follows photos through delete/restore and
//! duplicate merges; the readable copy lands in .pj-photos/albums.json.

use image::{DynamicImage, ImageBuffer, Rgb};
use pj_photos_core::actions::{self, Move, Purpose};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{albums, browse, Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn img(seed: u8) -> DynamicImage {
    DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 48, |x, y| Rgb([seed, (x * 3) as u8, (y * 4) as u8])))
}

fn scan(db: &Db, root: &Path, data: &Path) {
    let config = Config { library_root: root.to_path_buf(), ..Config::default() };
    Scanner { db, config: &config, thumbs: ThumbStore::new(data.join("thumbs"), 512), cancel: Arc::new(AtomicBool::new(false)) }
        .run(&ScanOptions::default(), &NoProgress)
        .unwrap();
}

#[test]
fn albums_follow_photos() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("lib");
    std::fs::create_dir_all(root.join("trip")).unwrap();
    img(1).save(root.join("trip/a.png")).unwrap();
    img(2).save(root.join("trip/b.png")).unwrap();
    img(3).save(root.join("trip/c.png")).unwrap();
    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();
    scan(&db, &root, tmp.path());
    let id = |name: &str| browse::items(&db).unwrap().into_iter().find(|i| i.rel_path.ends_with(name)).unwrap().id;
    let (a, b, c) = (id("a.png"), id("b.png"), id("c.png"));

    assert!(albums::create(&db, &root, "  ", &[]).is_err());
    let trip = albums::create(&db, &root, "Trip", &[a, b]).unwrap();
    assert_eq!(albums::add(&db, &root, trip, &[b, c]).unwrap(), 1, "b was already in");
    let ids = |db: &Db| albums::list(db).unwrap()[0].photo_ids.clone();
    assert_eq!(ids(&db).len(), 3);

    // Deleted photos drop out of the album, and come back on restore.
    let r = actions::apply_for(&db, &root, &actions::plan_delete(&db, &[a]).unwrap(), Purpose::Deleted, &NoProgress).unwrap();
    assert_eq!(r.moved, 1);
    assert!(!ids(&db).contains(&a));
    actions::restore(&db, &root, &[a], &NoProgress).unwrap();
    assert!(ids(&db).contains(&a));

    // Merging c into a keeper outside the album puts the keeper in the album.
    std::fs::create_dir_all(root.join("other")).unwrap();
    img(4).save(root.join("other/d.png")).unwrap();
    scan(&db, &root, tmp.path());
    let d = id("d.png");
    let moved = Move { photo_id: c, keeper_id: Some(d), kind: "reshare".into(), rel_path: "trip/c.png".into(), size: 0 };
    let moved = Move { size: std::fs::metadata(root.join("trip/c.png")).unwrap().len() as i64, ..moved };
    assert_eq!(actions::apply(&db, &root, &[moved], &NoProgress).unwrap().moved, 1);
    let now = ids(&db);
    assert!(now.contains(&d) && !now.contains(&c));

    assert_eq!(albums::remove(&db, &root, trip, &[b]).unwrap(), 1);
    albums::rename(&db, &root, trip, "Trip 2024").unwrap();
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(root.join(".pj-photos/albums.json")).unwrap()).unwrap();
    assert_eq!(json[0]["name"], "Trip 2024");
    let photos: Vec<&str> = json[0]["photos"].as_array().unwrap().iter().map(|p| p.as_str().unwrap()).collect();
    assert!(photos.contains(&"trip/a.png") && photos.contains(&"other/d.png") && !photos.contains(&"trip/b.png"));

    albums::delete(&db, &root, trip).unwrap();
    assert!(albums::list(&db).unwrap().is_empty());
    assert_eq!(browse::items(&db).unwrap().len(), 3, "deleting an album keeps its photos");
}
