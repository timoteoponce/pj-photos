//! Which copy to keep when copies are otherwise equivalent.

use super::PhotoInfo;
use regex::Regex;
use std::sync::LazyLock;

/// Folders that hold copies rather than curated events.
const GENERIC_DIRS: &[&str] = &[
    "uploads",
    "upload",
    "import",
    "imports",
    "inbox",
    "unsorted",
    "misc",
    "downloads",
    "whatsapp",
    "whatsapp images",
    "camera roll",
    "dcim",
    "automatic upload",
    "backup",
    "backups",
    "copy",
];

static DATE_ONLY_DIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(19|20)\d{2}([-_ ]?(0[1-9]|1[0-2]|jan(uary)?|feb(ruary)?|mar(ch)?|apr(il)?|may|june?|july?|aug(ust)?|sep(tember)?|oct(ober)?|nov(ember)?|dec(ember)?|ene(ro)?|febrero|marzo|abril|mayo|junio|julio|agosto|sept?iembre|octubre|noviembre|diciembre))?$",
    ).unwrap()
});
static COPY_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)((\s\d+|\s?\(\d+\)|[-_ ]copy(\s?\d+)?)\.|\.\.)[a-z0-9]+$").unwrap());
static NUMBERED_DUP_DIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s\d+$").unwrap());

/// Higher is better. Used to pick the keeper among byte-identical copies and
/// as a tie-breaker elsewhere.
pub fn keeper_score(p: &PhotoInfo) -> i64 {
    let mut score = 0i64;
    let dirs: Vec<String> = p.folder().split('/').map(|d| d.to_lowercase()).collect();
    if dirs.iter().any(|d| GENERIC_DIRS.contains(&d.as_str())) {
        score -= 100;
    }
    if let Some(last) = dirs.last() {
        if last.is_empty() {
            score -= 50; // loose in the library root
        } else if DATE_ONLY_DIR.is_match(last) {
            score += 10; // "2021-03": dated but not a named event
        } else {
            score += 40; // "2021-boda-lino": a named event
        }
        if NUMBERED_DUP_DIR.is_match(last) {
            score -= 15; // "2021-wedding 2" looks like a second import
        }
    }
    if COPY_SUFFIX.is_match(p.file_name()) {
        score -= 20; // "IMG_1234 2.JPG", "IMG_1234 (1).JPG", "DSC_0001..jpg"
    }
    if p.taken_at_source.as_deref() == Some("exif") {
        score += 5;
    }
    score
}

/// Total order for picking keepers: score, then pixels, then file size, then
/// oldest in the index, then path (for determinism).
pub fn better(a: &PhotoInfo, b: &PhotoInfo) -> std::cmp::Ordering {
    keeper_score(a)
        .cmp(&keeper_score(b))
        .then(a.pixels().cmp(&b.pixels()))
        .then(a.size.cmp(&b.size))
        .then(b.first_seen.cmp(&a.first_seen))
        .then(b.rel_path.cmp(&a.rel_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(path: &str) -> PhotoInfo {
        PhotoInfo {
            id: 0,
            rel_path: path.into(),
            kind: "image".into(),
            size: 1,
            hash: String::new(),
            phash: None,
            dhash: None,
            width: None,
            height: None,
            taken_at: None,
            taken_at_source: None,
            camera_make: None,
            camera_model: None,
            camera_serial: None,
            first_seen: String::new(),
            sharpness: None,
        }
    }

    #[test]
    fn prefers_named_event_over_uploads_and_second_imports() {
        let named = keeper_score(&p("2021-wedding/IMG_1.JPG"));
        assert!(named > keeper_score(&p("uploads/abc/IMG_1.JPG")));
        assert!(named > keeper_score(&p("2021-wedding 2/IMG_1.JPG")));
        assert!(named > keeper_score(&p("2021-03/IMG_1.JPG")));
        assert!(named > keeper_score(&p("2020-august/IMG_1.JPG")));
        assert!(named > keeper_score(&p("IMG_1.JPG")));
        assert!(named > keeper_score(&p("2021-wedding/IMG_1 2.JPG")));
        assert!(named > keeper_score(&p("2021-wedding/IMG_1 (1).JPG")));
        assert!(named > keeper_score(&p("2021-wedding/DSC_0001..jpg")));
    }
}
