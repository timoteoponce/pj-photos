//! Card import end to end: RAW+JPEG keeps the JPEG, known photos are not
//! copied again, copies are indexed by the next scan, and clearing the card
//! removes only what is verified in the library.

use image::{DynamicImage, ImageBuffer, ImageFormat, Rgb};
use pj_photos_core::card::{self, Folder, Status};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{Config, Db, NoProgress};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

fn jpeg(path: &Path, seed: u8, secs: u64) {
    let img = DynamicImage::ImageRgb8(ImageBuffer::from_fn(64, 48, |x, y| Rgb([seed, (x * 4) as u8, (y * 5) as u8])));
    img.save_with_format(path, ImageFormat::Jpeg).unwrap();
    set_mtime(path, secs);
}

fn set_mtime(path: &Path, secs: u64) {
    std::fs::File::options().write(true).open(path).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
}

fn scan(db: &Db, root: &Path, thumbs: &ThumbStore) {
    let config = Config { library_root: root.to_path_buf(), ..Config::default() };
    Scanner { db, config: &config, thumbs: thumbs.clone(), cancel: Arc::new(AtomicBool::new(false)) }
        .run(&ScanOptions::default(), &NoProgress)
        .unwrap();
}

const JAN: u64 = 1_705_000_000; // mid January 2024
const MAR: u64 = 1_710_000_000; // March 2024

#[test]
fn import_keeps_jpeg_and_clears_only_what_is_safe() {
    let tmp = tempfile::tempdir().unwrap();
    let lib = tmp.path().join("lib");
    let dcim = tmp.path().join("card/DCIM/100CANON");
    std::fs::create_dir_all(lib.join("2023-old")).unwrap();
    std::fs::create_dir_all(&dcim).unwrap();

    jpeg(&dcim.join("IMG_0001.JPG"), 10, JAN);
    std::fs::write(dcim.join("IMG_0001.CR2"), b"raw bytes of shot one").unwrap();
    std::fs::write(dcim.join("._IMG_0001.JPG"), b"apple double").unwrap();
    jpeg(&dcim.join("IMG_0002.JPG"), 20, MAR);
    std::fs::write(dcim.join("IMG_0003.CR2"), b"a raw with no jpeg").unwrap(); // can't be decoded
    set_mtime(&dcim.join("IMG_0003.CR2"), MAR);
    std::fs::write(dcim.join("MVI_0004.MP4"), b"not really a movie").unwrap();
    set_mtime(&dcim.join("MVI_0004.MP4"), MAR);
    std::fs::write(dcim.join("IMG_0001.CTG"), b"camera catalogue").unwrap();
    // IMG_0005 was imported long ago.
    jpeg(&dcim.join("IMG_0005.JPG"), 50, JAN);
    std::fs::copy(dcim.join("IMG_0005.JPG"), lib.join("2023-old/IMG_0005.JPG")).unwrap();

    let db = Db::open(&tmp.path().join("library.sqlite")).unwrap();
    let thumbs = ThumbStore::new(tmp.path().join("thumbs"), 512);
    scan(&db, &lib, &thumbs);

    let card_root = tmp.path().join("card");
    let mut c = card::read_card(&card_root, 2, &AtomicBool::new(false), &NoProgress).unwrap();
    let names: Vec<&str> = c.files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["IMG_0001.CR2", "IMG_0001.JPG", "IMG_0002.JPG", "IMG_0003.CR2", "IMG_0005.JPG", "MVI_0004.MP4"]);
    let order: Vec<String> = c.files.iter().map(|f| f.name.clone()).collect();
    let idx = |n: &str| order.iter().position(|f| f == n).unwrap();
    assert!(c.files[idx("IMG_0001.CR2")].hash.is_none(), "paired RAW is not read");

    let st = card::classify(&db, &lib, &c).unwrap();
    assert_eq!(st[idx("IMG_0001.CR2")], Status::RawWithJpeg);
    assert_eq!(st[idx("IMG_0001.JPG")], Status::New);
    assert_eq!(st[idx("IMG_0005.JPG")], Status::InLibrary("2023-old/IMG_0005.JPG".into()));
    assert_eq!(card::new_months(&c, &st), ["2024-01", "2024-03"]);
    // Before import only the old photo is safe to remove.
    assert_eq!(card::removable(&c, &st), [idx("IMG_0005.JPG")]);

    // Bad folder names are refused before anything is copied.
    let picks: Vec<usize> = (0..c.files.len()).filter(|&i| st[i] == Status::New).collect();
    for bad in ["", "../x", "_deleted", ".hidden"] {
        assert!(card::import(&db, &lib, &c, &picks, &Folder::One(bad.into()), &AtomicBool::new(false), &NoProgress).is_err());
    }

    let r = card::import(&db, &lib, &c, &picks, &Folder::ByMonth, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!((r.imported, r.already, r.failed.len()), (4, 0, 0));
    assert_eq!(r.folders, ["2024-01", "2024-03"]);
    assert!(lib.join("2024-01/IMG_0001.JPG").exists());
    assert!(lib.join("2024-03/MVI_0004.MP4").exists());
    assert!(!lib.join("2024-01/IMG_0001.CR2").exists(), "the RAW twin is not imported");
    let copied = std::fs::metadata(lib.join("2024-03/IMG_0002.JPG")).unwrap();
    assert_eq!(copied.modified().unwrap(), UNIX_EPOCH + Duration::from_secs(MAR), "card file time kept");
    assert!(std::fs::read_dir(lib.join("2024-01")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().starts_with('.')));

    // Importing again copies nothing.
    let again = card::import(&db, &lib, &c, &picks, &Folder::ByMonth, &AtomicBool::new(false), &NoProgress).unwrap();
    assert_eq!((again.imported, again.already), (0, 4));

    // Not removable until indexed.
    assert_eq!(card::removable(&c, &card::classify(&db, &lib, &c).unwrap()), [idx("IMG_0005.JPG")]);
    scan(&db, &lib, &thumbs);
    let st = card::classify(&db, &lib, &c).unwrap();
    assert_eq!(st[idx("IMG_0002.JPG")], Status::InLibrary("2024-03/IMG_0002.JPG".into()));
    assert_eq!(st[idx("IMG_0003.CR2")], Status::New, "copied but couldn't be indexed: not counted as safe");

    let cleared = card::clear(&db, &lib, &mut c, &NoProgress).unwrap();
    assert_eq!(cleared.removed, 5);
    let mut left: Vec<String> = std::fs::read_dir(&dcim).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
    left.sort();
    assert_eq!(left, ["IMG_0001.CTG", "IMG_0003.CR2"], "only the unsafe RAW and non-media stay");
    assert!(c.files[idx("IMG_0001.JPG")].removed);
}
