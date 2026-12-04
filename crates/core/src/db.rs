//! Local SQLite index. One connection per thread; WAL lets the app read while
//! a scan writes.

use anyhow::{Context, Result};
use chrono::{NaiveDateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::time::Duration;

pub const DATE_FMT: &str = "%Y-%m-%dT%H:%M:%S";

const MIGRATIONS: &[&str] = &[
    // v1
    r#"
    CREATE TABLE photos (
        id              INTEGER PRIMARY KEY,
        rel_path        TEXT NOT NULL UNIQUE,   -- '/'-separated, relative to library root
        kind            TEXT NOT NULL,          -- image|raw|heic|video
        size            INTEGER NOT NULL,
        mtime           INTEGER NOT NULL,       -- unix seconds
        state           TEXT NOT NULL DEFAULT 'pending', -- pending|indexed|error
        missing         INTEGER NOT NULL DEFAULT 0,
        error           TEXT,
        hash            TEXT,                   -- blake3 of file bytes
        phash           INTEGER,
        dhash           INTEGER,
        width           INTEGER,
        height          INTEGER,
        taken_at        TEXT,                   -- local wall-clock time, DATE_FMT
        taken_at_source TEXT,                   -- exif|filename|mtime
        camera_make     TEXT,
        camera_model    TEXT,
        camera_serial   TEXT,
        lat             REAL,
        lon             REAL,
        has_thumb       INTEGER NOT NULL DEFAULT 0,
        first_seen      TEXT NOT NULL,
        indexed_at      TEXT
    );
    CREATE INDEX photos_state ON photos(state) WHERE missing = 0;
    CREATE INDEX photos_hash  ON photos(hash);
    CREATE INDEX photos_taken ON photos(taken_at);

    CREATE TABLE jobs (
        id          INTEGER PRIMARY KEY,
        kind        TEXT NOT NULL,
        state       TEXT NOT NULL,              -- running|done|interrupted|failed
        total       INTEGER NOT NULL DEFAULT 0,
        done        INTEGER NOT NULL DEFAULT 0,
        errors      INTEGER NOT NULL DEFAULT 0,
        message     TEXT,
        started_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL,
        finished_at TEXT
    );
    "#,
    // v2: duplicate handling
    r#"
    ALTER TABLE photos ADD COLUMN quarantine_run TEXT;   -- set while moved to _duplicates/<run>
    ALTER TABLE photos ADD COLUMN original_path TEXT;    -- rel_path before the move
    ALTER TABLE photos ADD COLUMN merged_into INTEGER;   -- keeper photo id
    CREATE INDEX photos_quarantine ON photos(quarantine_run) WHERE quarantine_run IS NOT NULL;

    CREATE TABLE dupe_ignores (
        key        TEXT PRIMARY KEY,                     -- Group::key
        created_at TEXT NOT NULL
    );

    CREATE TABLE dupe_runs (
        id         TEXT PRIMARY KEY,                     -- e.g. 2026-12-01_031500
        created_at TEXT NOT NULL,
        moved      INTEGER NOT NULL DEFAULT 0,
        bytes      INTEGER NOT NULL DEFAULT 0,
        undone_at  TEXT
    );
    "#,
    // v3: photo quality (blur / junk) and cleanup runs
    r#"
    CREATE TABLE photo_quality (
        photo_id    INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
        hash        TEXT NOT NULL,                       -- content measured (re-measure if it changes)
        version     INTEGER NOT NULL,                    -- quality::ANALYSIS_VERSION
        metrics     TEXT NOT NULL,                       -- JSON quality::Metrics
        analyzed_at TEXT NOT NULL
    );

    CREATE TABLE junk_ignores (
        hash       TEXT PRIMARY KEY,                     -- "keep this one": never suggest again
        created_at TEXT NOT NULL
    );

    ALTER TABLE dupe_runs ADD COLUMN dir TEXT NOT NULL DEFAULT '_duplicates';
    ALTER TABLE dupe_runs ADD COLUMN purpose TEXT NOT NULL DEFAULT 'duplicates';
    "#,
    // v4: video posters and duration (has_thumb = -1: poster failed, retried when the file changes)
    r#"
    ALTER TABLE photos ADD COLUMN duration REAL;
    "#,
    // v5: albums. Membership is by content hash, so it survives moves, rescans
    // and restores; merging duplicates copies it to the kept photo.
    r#"
    CREATE TABLE albums (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL,
        created_at TEXT NOT NULL
    );
    CREATE TABLE album_photos (
        album_id INTEGER NOT NULL REFERENCES albums(id) ON DELETE CASCADE,
        hash     TEXT NOT NULL,
        added_at TEXT NOT NULL,
        PRIMARY KEY (album_id, hash)
    );
    CREATE INDEX album_photos_hash ON album_photos(hash);
    "#,
    // v6: faces and people
    r#"
    CREATE TABLE face_scans (
        photo_id   INTEGER PRIMARY KEY REFERENCES photos(id) ON DELETE CASCADE,
        hash       TEXT NOT NULL,                        -- content scanned (re-scan if it changes)
        version    INTEGER NOT NULL,                     -- faces::VERSION
        faces      INTEGER NOT NULL,
        error      TEXT,
        scanned_at TEXT NOT NULL
    );
    CREATE TABLE people (
        id         INTEGER PRIMARY KEY,
        name       TEXT,                                 -- NULL: a group not named yet
        hidden     INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL
    );
    CREATE TABLE faces (
        id        INTEGER PRIMARY KEY,
        photo_id  INTEGER NOT NULL REFERENCES photos(id) ON DELETE CASCADE,
        x REAL NOT NULL, y REAL NOT NULL, w REAL NOT NULL, h REAL NOT NULL,  -- 0..1 of the photo
        score     REAL NOT NULL,
        embedding BLOB NOT NULL,                         -- 128 × f32 little-endian, unit length
        crop      TEXT NOT NULL,                         -- face picture, relative to the faces folder
        person_id INTEGER REFERENCES people(id) ON DELETE SET NULL,
        confirmed INTEGER NOT NULL DEFAULT 0             -- the user said yes
    );
    CREATE INDEX faces_photo ON faces(photo_id);
    CREATE INDEX faces_person ON faces(person_id);
    CREATE TABLE people_not_same (                       -- answered "not the same person"
        a INTEGER NOT NULL, b INTEGER NOT NULL, PRIMARY KEY (a, b)
    );
    CREATE TABLE face_not_person (                       -- answered "this isn't them"
        face_id INTEGER NOT NULL, person_id INTEGER NOT NULL, PRIMARY KEY (face_id, person_id)
    );
    "#,
    // v7: estimated places (kept apart from the photos' own GPS in lat/lon)
    r#"
    ALTER TABLE photos ADD COLUMN place_lat REAL;
    ALTER TABLE photos ADD COLUMN place_lon REAL;
    ALTER TABLE photos ADD COLUMN place_source TEXT;     -- nearby|folder; recomputed, never user data
    CREATE TABLE folder_places (                         -- the user's answer per folder
        folder     TEXT PRIMARY KEY,                     -- library-relative, no trailing '/'
        accepted   INTEGER NOT NULL,                     -- 1 = photos were taken here, 0 = don't suggest
        name       TEXT, region TEXT, country TEXT,
        lat        REAL, lon REAL,
        decided_at TEXT NOT NULL
    );
    CREATE TABLE once_tasks (name TEXT PRIMARY KEY, done_at TEXT NOT NULL);
    "#,
];

pub struct Db {
    pub conn: Connection,
}

/// A row as the scanner sees it.
#[derive(Debug, Clone)]
pub struct FileRow {
    pub id: i64,
    pub size: i64,
    pub mtime: i64,
    pub missing: bool,
}

#[derive(Debug, Clone)]
pub struct PendingRow {
    pub id: i64,
    pub rel_path: String,
    pub kind: String,
    pub size: i64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Default)]
pub struct IndexedFields {
    pub hash: String,
    pub phash: Option<i64>,
    pub dhash: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<NaiveDateTime>,
    pub taken_at_source: Option<&'static str>,
    pub make: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub has_thumb: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub total: i64,
    pub indexed: i64,
    pub pending: i64,
    pub errors: i64,
    pub missing: i64,
    pub bytes: i64,
    pub by_kind: Vec<(String, i64)>,
    pub by_date_source: Vec<(String, i64)>,
    pub with_gps: i64,
}

#[derive(Debug, Clone)]
pub struct JobRow {
    pub id: i64,
    pub kind: String,
    pub state: String,
    pub total: i64,
    pub done: i64,
    pub errors: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub message: Option<String>,
}

/// (state, hash, taken_at_source)
pub type PhotoBrief = (String, Option<String>, Option<String>);

pub fn now() -> String {
    Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let version: usize = self.conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version) {
            let tx = self.conn.unchecked_transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", i + 1)?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn known_files(&self) -> Result<std::collections::HashMap<String, FileRow>> {
        let mut stmt = self.conn.prepare("SELECT id, rel_path, size, mtime, missing FROM photos WHERE quarantine_run IS NULL")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(1)?, FileRow { id: r.get(0)?, size: r.get(2)?, mtime: r.get(3)?, missing: r.get(4)? }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn pending(&self, include_errors: bool, limit: Option<usize>) -> Result<Vec<PendingRow>> {
        let states = if include_errors { "('pending','error')" } else { "('pending')" };
        let sql = format!(
            "SELECT id, rel_path, kind, size, mtime FROM photos
             WHERE missing = 0 AND quarantine_run IS NULL AND state IN {states} ORDER BY rel_path LIMIT ?1"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let limit = limit.map(|l| l as i64).unwrap_or(-1);
        let rows = stmt.query_map([limit], |r| {
            Ok(PendingRow { id: r.get(0)?, rel_path: r.get(1)?, kind: r.get(2)?, size: r.get(3)?, mtime: r.get(4)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_indexed(&self, id: i64, f: &IndexedFields) -> Result<()> {
        self.conn.execute(
            "UPDATE photos SET state='indexed', error=NULL, hash=?2, phash=?3, dhash=?4, width=?5, height=?6,
               taken_at=?7, taken_at_source=?8, camera_make=?9, camera_model=?10, camera_serial=?11,
               lat=?12, lon=?13, has_thumb=?14, indexed_at=?15
             WHERE id=?1",
            params![
                id,
                f.hash,
                f.phash,
                f.dhash,
                f.width,
                f.height,
                f.taken_at.map(|d| d.format(DATE_FMT).to_string()),
                f.taken_at_source,
                f.make,
                f.model,
                f.serial,
                f.lat,
                f.lon,
                f.has_thumb,
                now()
            ],
        )?;
        Ok(())
    }

    pub fn save_error(&self, id: i64, err: &str) -> Result<()> {
        self.conn.execute("UPDATE photos SET state='error', error=?2, indexed_at=?3 WHERE id=?1", params![id, err, now()])?;
        Ok(())
    }

    pub fn stats(&self) -> Result<Stats> {
        let c = &self.conn;
        let one = |sql: &str| -> Result<i64> { Ok(c.query_row(sql, [], |r| r.get(0))?) };
        let pairs = |sql: &str| -> Result<Vec<(String, i64)>> {
            let mut s = c.prepare(sql)?;
            let v = s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            Ok(v)
        };
        Ok(Stats {
            total: one("SELECT COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL")?,
            indexed: one("SELECT COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='indexed'")?,
            pending: one("SELECT COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='pending'")?,
            errors: one("SELECT COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='error'")?,
            missing: one("SELECT COUNT(*) FROM photos WHERE missing=1")?,
            bytes: one("SELECT COALESCE(SUM(size),0) FROM photos WHERE missing=0 AND quarantine_run IS NULL")?,
            by_kind: pairs("SELECT kind, COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL GROUP BY kind ORDER BY 2 DESC")?,
            by_date_source: pairs(
                "SELECT COALESCE(taken_at_source,'?'), COUNT(*) FROM photos
                 WHERE missing=0 AND quarantine_run IS NULL AND state='indexed' GROUP BY 1 ORDER BY 2 DESC",
            )?,
            with_gps: one("SELECT COUNT(*) FROM photos WHERE missing=0 AND quarantine_run IS NULL AND lat IS NOT NULL")?,
        })
    }

    pub fn recent_errors(&self, limit: usize) -> Result<Vec<(String, String)>> {
        let mut s = self.conn.prepare(
            "SELECT rel_path, COALESCE(error,'') FROM photos WHERE missing=0 AND quarantine_run IS NULL AND state='error' ORDER BY indexed_at DESC LIMIT ?1",
        )?;
        let v = s.query_map([limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    // ---- jobs ----

    /// Any job still marked running belongs to a process that died (crash,
    /// reboot, Ctrl-C before cleanup). Work is resumable, so just label it.
    pub fn mark_stale_jobs(&self) -> Result<()> {
        self.conn.execute("UPDATE jobs SET state='interrupted', finished_at=?1 WHERE state='running'", [now()])?;
        Ok(())
    }

    pub fn start_job(&self, kind: &str) -> Result<i64> {
        let t = now();
        self.conn.execute("INSERT INTO jobs(kind, state, started_at, updated_at) VALUES (?1,'running',?2,?2)", params![kind, t])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn update_job(&self, id: i64, total: u64, done: u64, errors: u64, message: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE jobs SET total=?2, done=?3, errors=?4, message=COALESCE(?5,message), updated_at=?6 WHERE id=?1",
            params![id, total as i64, done as i64, errors as i64, message, now()],
        )?;
        Ok(())
    }

    pub fn finish_job(&self, id: i64, state: &str, message: Option<&str>) -> Result<()> {
        let t = now();
        self.conn.execute(
            "UPDATE jobs SET state=?2, message=COALESCE(?3,message), updated_at=?4, finished_at=?4 WHERE id=?1",
            params![id, state, message, t],
        )?;
        Ok(())
    }

    pub fn jobs(&self, limit: usize) -> Result<Vec<JobRow>> {
        let mut s = self.conn.prepare(
            "SELECT id, kind, state, total, done, errors, started_at, finished_at, message
             FROM jobs ORDER BY id DESC LIMIT ?1",
        )?;
        let v = s
            .query_map([limit as i64], |r| {
                Ok(JobRow {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    state: r.get(2)?,
                    total: r.get(3)?,
                    done: r.get(4)?,
                    errors: r.get(5)?,
                    started_at: r.get(6)?,
                    finished_at: r.get(7)?,
                    message: r.get(8)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// (state, hash, taken_at_source) for one file.
    pub fn photo_by_path(&self, rel_path: &str) -> Result<Option<PhotoBrief>> {
        Ok(self
            .conn
            .query_row("SELECT state, hash, taken_at_source FROM photos WHERE rel_path=?1", [rel_path], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?)
    }
}

impl Db {
    /// Every indexed, present photo with what duplicate analysis needs.
    pub fn photos_for_dupes(&self) -> Result<Vec<crate::dupes::PhotoInfo>> {
        let mut s = self.conn.prepare(
            "SELECT p.id, p.rel_path, p.kind, p.size, p.hash, p.phash, p.dhash, p.width, p.height, p.taken_at,
                    p.taken_at_source, p.camera_make, p.camera_model, p.camera_serial, p.first_seen,
                    json_extract(q.metrics, '$.lap_var')
             FROM photos p LEFT JOIN photo_quality q ON q.photo_id = p.id AND q.hash = p.hash
             WHERE p.missing=0 AND p.quarantine_run IS NULL AND p.state='indexed' AND p.hash IS NOT NULL",
        )?;
        let v = s
            .query_map([], |r| {
                Ok(crate::dupes::PhotoInfo {
                    id: r.get(0)?,
                    rel_path: r.get(1)?,
                    kind: r.get(2)?,
                    size: r.get(3)?,
                    hash: r.get(4)?,
                    phash: r.get(5)?,
                    dhash: r.get(6)?,
                    width: r.get(7)?,
                    height: r.get(8)?,
                    taken_at: r.get(9)?,
                    taken_at_source: r.get(10)?,
                    camera_make: r.get(11)?,
                    camera_model: r.get(12)?,
                    camera_serial: r.get(13)?,
                    first_seen: r.get(14)?,
                    sharpness: r.get(15)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }
}

impl Db {
    pub fn ignored_dupe_keys(&self) -> Result<std::collections::HashSet<String>> {
        let mut s = self.conn.prepare("SELECT key FROM dupe_ignores")?;
        let v = s.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// "These are not duplicates" — the group won't be suggested again.
    pub fn ignore_dupe(&self, key: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO dupe_ignores(key, created_at) VALUES (?1, ?2)", params![key, now()])?;
        Ok(())
    }
}
