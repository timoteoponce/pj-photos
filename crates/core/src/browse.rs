//! What the photo viewer shows: every present photo and video, newest first.

use crate::db::Db;
use anyhow::Result;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: i64,
    pub rel_path: String,
    pub hash: Option<String>,
    pub kind: String,
    pub size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub taken_at: Option<String>,
    /// `exif`, `filename` or `mtime` (a guess).
    pub taken_at_source: Option<String>,
    pub duration: Option<f64>,
    pub has_thumb: bool,
    /// For items in Recently Deleted: when they were deleted.
    pub deleted_at: Option<String>,
}

/// Every photo and video currently in the library (not moved to
/// `_duplicates` / `_cleanup`), newest first; undated ones last.
pub fn items(db: &Db) -> Result<Vec<Item>> {
    query(
        db,
        "SELECT id, rel_path, hash, kind, size, width, height, taken_at, taken_at_source, duration, has_thumb, NULL
         FROM photos WHERE missing=0 AND quarantine_run IS NULL
         ORDER BY taken_at IS NULL, taken_at DESC, rel_path",
    )
}

/// Recently Deleted: photos the user deleted and hasn't restored or emptied,
/// most recently deleted first.
pub fn deleted(db: &Db) -> Result<Vec<Item>> {
    query(
        db,
        "SELECT p.id, p.rel_path, p.hash, p.kind, p.size, p.width, p.height, p.taken_at, p.taken_at_source, p.duration,
                p.has_thumb, r.created_at
         FROM photos p JOIN dupe_runs r ON r.id = p.quarantine_run
         WHERE r.purpose='deleted' AND p.missing=0
         ORDER BY r.created_at DESC, p.taken_at DESC, p.rel_path",
    )
}

fn query(db: &Db, sql: &str) -> Result<Vec<Item>> {
    let mut s = db.conn.prepare(sql)?;
    let v = s
        .query_map([], |r| {
            Ok(Item {
                id: r.get(0)?,
                rel_path: r.get(1)?,
                hash: r.get(2)?,
                kind: r.get(3)?,
                size: r.get(4)?,
                width: r.get(5)?,
                height: r.get(6)?,
                taken_at: r.get(7)?,
                taken_at_source: r.get(8)?,
                duration: r.get(9)?,
                has_thumb: r.get::<_, i64>(10)? == 1,
                deleted_at: r.get(11)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}
