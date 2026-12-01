//! Applying duplicate decisions: move the extra copies to
//! `<library>/_duplicates/<run>/<original path>` and record everything so the
//! run can be undone. Nothing is ever deleted by this module.
//!
//! On pCloud the move is a rename inside the drive, i.e. a server-side move:
//! no data is re-uploaded.

use crate::db::{now, Db};
use crate::dupes::Group;
use crate::progress::Progress;
use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const QUARANTINE_DIR: &str = "_duplicates";

/// One planned move: `photo_id` goes away, `keeper_id` stays.
#[derive(Debug, Clone, Serialize)]
pub struct Move {
    pub photo_id: i64,
    pub keeper_id: i64,
    pub kind: String,
    pub rel_path: String,
    pub size: i64,
}

/// Every non-keeper of every group. Callers decide which groups to pass in
/// (e.g. only auto-applicable kinds, or the ones the user ticked in the app).
pub fn plan(groups: &[Group]) -> Vec<Move> {
    groups
        .iter()
        .flat_map(|g| {
            g.members.iter().filter(|m| m.id != g.keeper).map(move |m| Move {
                photo_id: m.id,
                keeper_id: g.keeper,
                kind: g.kind.as_str().into(),
                rel_path: m.rel_path.clone(),
                size: m.size,
            })
        })
        .collect()
}

#[derive(Debug, Default, Serialize)]
pub struct ApplyReport {
    pub run_id: String,
    pub moved: u64,
    pub bytes: i64,
    /// (path, reason) for moves that were skipped as unsafe.
    pub skipped: Vec<(String, String)>,
}

#[derive(Serialize)]
struct ManifestLine<'a> {
    run: &'a str,
    kind: &'a str,
    from: &'a str,
    to: &'a str,
    keeper: &'a str,
    size: i64,
    at: String,
}

pub fn new_run_id() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string()
}

pub fn apply(db: &Db, root: &Path, moves: &[Move], progress: &dyn Progress) -> Result<ApplyReport> {
    let base = new_run_id();
    let mut run_id = base.clone();
    let mut n = 2;
    while db.conn.query_row("SELECT 1 FROM dupe_runs WHERE id=?1", [&run_id], |_| Ok(())).optional()?.is_some()
        || root.join(QUARANTINE_DIR).join(&run_id).exists()
    {
        run_id = format!("{base}-{n}");
        n += 1;
    }
    let run_dir = root.join(QUARANTINE_DIR).join(&run_id);
    std::fs::create_dir_all(&run_dir).with_context(|| format!("creating {}", run_dir.display()))?;
    db.conn.execute("INSERT INTO dupe_runs(id, created_at) VALUES (?1, ?2)", params![run_id, now()])?;

    // The manifest travels with the files, so the run can be understood (and
    // reversed by hand) even without this app.
    let mut manifest = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run_dir.join("manifest.jsonl"))?;

    let mut report = ApplyReport { run_id: run_id.clone(), ..Default::default() };
    progress.phase("Moving duplicates", Some(moves.len() as u64));
    for m in moves {
        progress.inc(1);
        match apply_one(db, root, &run_id, m) {
            Ok(Some((to, keeper_path))) => {
                let line = ManifestLine {
                    run: &run_id, kind: &m.kind, from: &m.rel_path, to: &to, keeper: &keeper_path, size: m.size, at: now(),
                };
                writeln!(manifest, "{}", serde_json::to_string(&line)?)?;
                report.moved += 1;
                report.bytes += m.size;
            }
            Ok(None) => {}
            Err(e) => report.skipped.push((m.rel_path.clone(), format!("{e:#}"))),
        }
    }
    db.conn.execute(
        "UPDATE dupe_runs SET moved=?2, bytes=?3 WHERE id=?1",
        params![run_id, report.moved as i64, report.bytes],
    )?;
    if report.moved == 0 {
        let _ = std::fs::remove_file(run_dir.join("manifest.jsonl"));
        let _ = std::fs::remove_dir(&run_dir);
    }
    Ok(report)
}

/// Returns Some((new rel path, keeper rel path)) when moved.
fn apply_one(db: &Db, root: &Path, run_id: &str, m: &Move) -> Result<Option<(String, String)>> {
    // Re-check against the index: the plan may be stale.
    let row: Option<(String, i64, Option<String>)> = db
        .conn
        .query_row(
            "SELECT rel_path, size, quarantine_run FROM photos WHERE id=?1 AND missing=0",
            [m.photo_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((rel, size, q)) = row else { anyhow::bail!("no longer in the index") };
    if q.is_some() {
        return Ok(None); // already moved in an earlier run
    }
    let keeper: Option<String> = db
        .conn
        .query_row(
            "SELECT rel_path FROM photos WHERE id=?1 AND missing=0 AND quarantine_run IS NULL",
            [m.keeper_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(keeper) = keeper else { anyhow::bail!("the copy to keep is gone; leaving this one") };
    if !root.join(&keeper).is_file() {
        anyhow::bail!("the copy to keep ({keeper}) is not on disk; leaving this one");
    }

    let src = root.join(&rel);
    let meta = std::fs::metadata(&src).with_context(|| format!("checking {}", src.display()))?;
    if meta.len() as i64 != size {
        anyhow::bail!("file changed since it was indexed; re-scan first");
    }
    let to = format!("{QUARANTINE_DIR}/{run_id}/{rel}");
    let dst = root.join(&to);
    if dst.exists() {
        anyhow::bail!("{} already exists", dst.display());
    }
    std::fs::create_dir_all(dst.parent().unwrap())?;
    std::fs::rename(&src, &dst).with_context(|| format!("moving {} → {}", src.display(), dst.display()))?;
    db.conn.execute(
        "UPDATE photos SET original_path=rel_path, rel_path=?2, quarantine_run=?3, merged_into=?4 WHERE id=?1",
        params![m.photo_id, to, run_id, m.keeper_id],
    )?;
    Ok(Some((to, keeper)))
}

#[derive(Debug, Default, Serialize)]
pub struct UndoReport {
    pub restored: u64,
    pub skipped: Vec<(String, String)>,
}

/// Put every file of a run back where it was.
pub fn undo(db: &Db, root: &Path, run_id: &str, progress: &dyn Progress) -> Result<UndoReport> {
    let rows: Vec<(i64, String, String)> = {
        let mut s = db.conn.prepare(
            "SELECT id, rel_path, original_path FROM photos WHERE quarantine_run=?1 AND original_path IS NOT NULL",
        )?;
        let v = s.query_map([run_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        v
    };
    let mut report = UndoReport::default();
    progress.phase("Restoring", Some(rows.len() as u64));
    for (id, now_at, original) in rows {
        progress.inc(1);
        let (src, dst) = (root.join(&now_at), root.join(&original));
        let res = (|| -> Result<()> {
            if dst.exists() {
                anyhow::bail!("something already exists at the original path");
            }
            std::fs::create_dir_all(dst.parent().unwrap())?;
            std::fs::rename(&src, &dst).with_context(|| format!("moving back {}", src.display()))?;
            db.conn.execute(
                "UPDATE photos SET rel_path=original_path, original_path=NULL, quarantine_run=NULL, merged_into=NULL WHERE id=?1",
                [id],
            )?;
            Ok(())
        })();
        match res {
            Ok(()) => report.restored += 1,
            Err(e) => report.skipped.push((original, format!("{e:#}"))),
        }
    }
    if report.skipped.is_empty() {
        db.conn.execute("UPDATE dupe_runs SET undone_at=?2 WHERE id=?1", params![run_id, now()])?;
        let run_dir = root.join(QUARANTINE_DIR).join(run_id);
        let _ = std::fs::rename(run_dir.join("manifest.jsonl"), run_dir.join("manifest.undone.jsonl"));
        remove_empty_dirs(&run_dir);
    }
    Ok(report)
}

#[derive(Debug, Clone, Serialize)]
pub struct RunInfo {
    pub id: String,
    pub created_at: String,
    pub moved: i64,
    pub bytes: i64,
    pub undone_at: Option<String>,
}

pub fn runs(db: &Db) -> Result<Vec<RunInfo>> {
    let mut s = db.conn.prepare("SELECT id, created_at, moved, bytes, undone_at FROM dupe_runs ORDER BY id DESC")?;
    let v = s
        .query_map([], |r| Ok(RunInfo { id: r.get(0)?, created_at: r.get(1)?, moved: r.get(2)?, bytes: r.get(3)?, undone_at: r.get(4)? }))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn remove_empty_dirs(dir: &Path) {
    let mut dirs: Vec<PathBuf> = walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir())
        .map(|e| e.into_path())
        .collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only succeeds when empty
    }
}
