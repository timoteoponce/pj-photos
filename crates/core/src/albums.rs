//! Albums: named sets of photos. A photo can be in any number of albums
//! without being copied. Membership is stored by content hash, so it follows
//! a photo through renames, moves, rescans and restores.
//!
//! After every change the albums are also written to
//! `<library>/.pj-photos/albums.json` (names + library paths), so they are
//! readable without this app.

use crate::db::{now, Db};
use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize)]
pub struct Album {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    /// Photos currently in the library, newest first (one per content).
    pub photo_ids: Vec<i64>,
}

pub fn list(db: &Db) -> Result<Vec<Album>> {
    let mut albums: Vec<Album> = db
        .conn
        .prepare("SELECT id, name, created_at FROM albums ORDER BY name COLLATE NOCASE, id")?
        .query_map([], |r| Ok(Album { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, photo_ids: Vec::new() }))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stmt = db.conn.prepare(
        "SELECT ap.album_id, MIN(p.id) FROM album_photos ap
         JOIN photos p ON p.hash = ap.hash AND p.missing = 0 AND p.quarantine_run IS NULL
         GROUP BY ap.album_id, ap.hash
         ORDER BY MAX(p.taken_at) IS NULL, MAX(p.taken_at) DESC",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    let index: std::collections::HashMap<i64, usize> = albums.iter().enumerate().map(|(i, a)| (a.id, i)).collect();
    for row in rows {
        let (album, photo) = row?;
        if let Some(&i) = index.get(&album) {
            albums[i].photo_ids.push(photo);
        }
    }
    Ok(albums)
}

fn check_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("an album needs a name");
    }
    Ok(name.to_string())
}

/// New album, optionally with photos. Returns its id.
pub fn create(db: &Db, root: &Path, name: &str, photo_ids: &[i64]) -> Result<i64> {
    let name = check_name(name)?;
    db.conn.execute("INSERT INTO albums(name, created_at) VALUES (?1, ?2)", params![name, now()])?;
    let id = db.conn.last_insert_rowid();
    add_inner(db, id, photo_ids)?;
    export(db, root);
    Ok(id)
}

pub fn rename(db: &Db, root: &Path, id: i64, name: &str) -> Result<()> {
    let name = check_name(name)?;
    if db.conn.execute("UPDATE albums SET name=?2 WHERE id=?1", params![id, name])? == 0 {
        bail!("album not found");
    }
    export(db, root);
    Ok(())
}

/// Deletes the album only; its photos stay in the library.
pub fn delete(db: &Db, root: &Path, id: i64) -> Result<()> {
    db.conn.execute("DELETE FROM albums WHERE id=?1", [id])?;
    export(db, root);
    Ok(())
}

/// Returns how many photos were newly added.
pub fn add(db: &Db, root: &Path, id: i64, photo_ids: &[i64]) -> Result<u64> {
    let n = add_inner(db, id, photo_ids)?;
    export(db, root);
    Ok(n)
}

fn add_inner(db: &Db, id: i64, photo_ids: &[i64]) -> Result<u64> {
    if db.conn.query_row("SELECT 1 FROM albums WHERE id=?1", [id], |_| Ok(())).optional()?.is_none() {
        bail!("album not found");
    }
    let tx = db.conn.unchecked_transaction()?;
    let mut n = 0;
    {
        let mut ins = tx.prepare(
            "INSERT OR IGNORE INTO album_photos(album_id, hash, added_at)
             SELECT ?1, hash, ?3 FROM photos WHERE id=?2 AND hash IS NOT NULL",
        )?;
        let at = now();
        for p in photo_ids {
            n += ins.execute(params![id, p, at])? as u64;
        }
    }
    tx.commit()?;
    Ok(n)
}

/// Removes these photos (by content) from the album. Returns how many.
pub fn remove(db: &Db, root: &Path, id: i64, photo_ids: &[i64]) -> Result<u64> {
    let tx = db.conn.unchecked_transaction()?;
    let mut n = 0;
    {
        let mut del = tx.prepare("DELETE FROM album_photos WHERE album_id=?1 AND hash=(SELECT hash FROM photos WHERE id=?2)")?;
        for p in photo_ids {
            n += del.execute(params![id, p])? as u64;
        }
    }
    tx.commit()?;
    export(db, root);
    Ok(n)
}

/// A duplicate was merged into `keeper`: the keeper joins the moved copy's albums.
pub fn copy_membership(db: &Db, moved: i64, keeper: i64) -> Result<()> {
    db.conn.execute(
        "INSERT OR IGNORE INTO album_photos(album_id, hash, added_at)
         SELECT ap.album_id, k.hash, ap.added_at
         FROM album_photos ap, photos m, photos k
         WHERE m.id=?1 AND k.id=?2 AND ap.hash=m.hash AND k.hash IS NOT NULL",
        params![moved, keeper],
    )?;
    Ok(())
}

#[derive(Serialize)]
struct ExportAlbum {
    name: String,
    created_at: String,
    /// Library-relative paths of the photos.
    photos: Vec<String>,
    /// Content hashes (BLAKE3), in case files are renamed.
    hashes: Vec<String>,
}

/// Best effort: the database is the source; this file is a readable copy.
fn export(db: &Db, root: &Path) {
    let _ = export_inner(db, root);
}

fn export_inner(db: &Db, root: &Path) -> Result<()> {
    let dir = crate::snapshot::snapshot_dir(root);
    if !crate::scan::library_available(root) {
        return Ok(());
    }
    let mut out = Vec::new();
    let albums: Vec<(i64, String, String)> = db
        .conn
        .prepare("SELECT id, name, created_at FROM albums ORDER BY name COLLATE NOCASE, id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut members = db.conn.prepare(
        "SELECT ap.hash, (SELECT p.rel_path FROM photos p WHERE p.hash=ap.hash AND p.missing=0 AND p.quarantine_run IS NULL
                          ORDER BY p.id LIMIT 1)
         FROM album_photos ap WHERE ap.album_id=?1 ORDER BY ap.added_at, ap.hash",
    )?;
    for (id, name, created_at) in albums {
        let rows: Vec<(String, Option<String>)> =
            members.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        out.push(ExportAlbum {
            name,
            created_at,
            photos: rows.iter().filter_map(|(_, p)| p.clone()).collect(),
            hashes: rows.into_iter().map(|(h, _)| h).collect(),
        });
    }
    std::fs::create_dir_all(&dir)?;
    let tmp = dir.join(".albums.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&out)?)?;
    std::fs::rename(&tmp, dir.join("albums.json")).with_context(|| format!("writing {}", dir.display()))?;
    Ok(())
}
