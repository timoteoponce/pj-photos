//! Estimated places never touch a photo's own GPS, and folder answers stick.

use pj_photos_core::places;
use pj_photos_core::Db;
use rusqlite::params;

fn photo(db: &Db, rel: &str, taken: &str, source: &str, gps: Option<(f64, f64)>) -> i64 {
    db.conn
        .execute(
            "INSERT INTO photos(rel_path, kind, size, mtime, first_seen, state, hash, taken_at, taken_at_source, lat, lon)
             VALUES (?1, 'image', 1, 0, 'now', 'indexed', ?1, ?2, ?3, ?4, ?5)",
            params![rel, taken, source, gps.map(|g| g.0), gps.map(|g| g.1)],
        )
        .unwrap();
    db.conn.last_insert_rowid()
}

fn place(db: &Db, id: i64) -> (Option<f64>, Option<f64>, Option<f64>, Option<String>) {
    db.conn
        .query_row("SELECT lat, lon, place_lat, place_source FROM photos WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .unwrap()
}

#[test]
fn estimates_and_folder_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();
    let santa_cruz = (-17.7833, -63.1821);
    // A phone photo with GPS, a camera photo an hour later, one a day later,
    // and one whose date is only a file time.
    let gps = photo(&db, "2019-12/phone.jpg", "2019-12-20T10:00:00", "exif", Some(santa_cruz));
    let near = photo(&db, "2019-12/IMG_1.JPG", "2019-12-20T11:00:00", "exif", None);
    let later = photo(&db, "2019-12/IMG_2.JPG", "2019-12-21T11:00:00", "exif", None);
    let guess = photo(&db, "2019-12/IMG_3.JPG", "2019-12-20T10:30:00", "mtime", None);
    // A trip folder named after a town, with no GPS at all.
    let trip: Vec<i64> =
        (0..4).map(|i| photo(&db, &format!("2022-sucre/IMG_{i}.JPG"), &format!("2022-03-0{}T12:00:00", i + 1), "exif", None)).collect();

    let r = places::estimate(&db).unwrap();
    assert_eq!(r, places::EstimateReport { nearby: 1, folder: 0 });
    assert_eq!(place(&db, gps), (Some(santa_cruz.0), Some(santa_cruz.1), None, None), "own GPS untouched");
    assert_eq!(place(&db, near).3.as_deref(), Some("nearby"));
    assert_eq!(place(&db, later).2, None);
    assert_eq!(place(&db, guess).2, None, "file-time dates are not trusted");

    // "Were the photos in 2022-sucre taken in Sucre?"
    let s = places::suggestions(&db).unwrap();
    let sucre = s.iter().find(|s| s.folder == "2022-sucre").expect("suggested");
    assert_eq!(sucre.place.name, "Sucre");
    assert_eq!(sucre.reason, places::Reason::FolderName);
    let found = places::Found { place: sucre.place.clone(), lat: sucre.lat, lon: sucre.lon };
    let r = places::set_folder_place(&db, "2022-sucre", Some(&found)).unwrap();
    assert_eq!(r.folder, 4);
    assert!(trip.iter().all(|id| place(&db, *id).3.as_deref() == Some("folder")));
    assert!(places::suggestions(&db).unwrap().iter().all(|s| s.folder != "2022-sucre"), "answered");
    // Recomputing keeps the answer; the groups count estimates separately.
    places::estimate(&db).unwrap();
    let groups = places::groups(&db).unwrap();
    let g = groups.iter().find(|g| g.place.name == "Sucre").unwrap();
    assert_eq!((g.photo_ids.len(), g.estimated), (4, 4));

    // "No" and forgetting.
    places::set_folder_place(&db, "2022-sucre", None).unwrap();
    assert!(trip.iter().all(|id| place(&db, *id).2.is_none()));
    assert!(places::suggestions(&db).unwrap().iter().all(|s| s.folder != "2022-sucre"));
    places::clear_folder_place(&db, "2022-sucre").unwrap();
    assert!(places::suggestions(&db).unwrap().iter().any(|s| s.folder == "2022-sucre"));
}
