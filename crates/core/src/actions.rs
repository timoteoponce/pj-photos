//! Moving photos out of the way, undoably: extra duplicate copies go to
//! `<library>/_duplicates/<run>/<original path>`, unwanted photos (blurry,
//! screenshots, ads…) to `<library>/_cleanup/<run>/<original path>`. Every
//! run is recorded so it can be undone. Nothing is deleted outright: `purge`
//! ("delete everything") sends the run folders to the system Trash.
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
pub const CLEANUP_DIR: &str = "_cleanup";
/// "Recently Deleted": photos the user deleted, until restored or emptied.
pub const DELETED_DIR: &str = "_deleted";
/// Folders this app moves files into; never indexed, whatever the config says.
pub const MANAGED_DIRS: [&str; 3] = [QUARANTINE_DIR, CLEANUP_DIR, DELETED_DIR];

/// Why files are being moved; decides the folder and wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Duplicates,
    Cleanup,
    /// Deleted by the user from the viewer.
    Deleted,
}

impl Purpose {
    pub fn dir(self) -> &'static str {
        match self {
            Self::Duplicates => QUARANTINE_DIR,
            Self::Cleanup => CLEANUP_DIR,
            Self::Deleted => DELETED_DIR,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplicates => "duplicates",
            Self::Cleanup => "cleanup",
            Self::Deleted => "deleted",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "cleanup" => Self::Cleanup,
            "deleted" => Self::Deleted,
            _ => Self::Duplicates,
        }
    }
}

/// One planned move: `photo_id` goes away; for duplicates, `keeper_id` stays.
#[derive(Debug, Clone, Serialize)]
pub struct Move {
    pub photo_id: i64,
    pub keeper_id: Option<i64>,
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
                keeper_id: Some(g.keeper),
                kind: g.kind.as_str().into(),
                rel_path: m.rel_path.clone(),
                size: m.size,
            })
        })
        .collect()
}

/// Moves for photos the user deleted (by id). Already-moved or missing ones are left out.
pub fn plan_delete(db: &Db, ids: &[i64]) -> Result<Vec<Move>> {
    let mut s = db.conn.prepare("SELECT kind, rel_path, size FROM photos WHERE id=?1 AND missing=0 AND quarantine_run IS NULL")?;
    let mut out = Vec::new();
    for &id in ids {
        if let Some((kind, rel_path, size)) = s.query_row([id], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))).optional()? {
            out.push(Move { photo_id: id, keeper_id: None, kind, rel_path, size });
        }
    }
    Ok(out)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    keeper: Option<&'a str>,
    size: i64,
    at: String,
}

pub fn new_run_id() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H%M%S").to_string()
}

/// Move duplicate copies to `_duplicates/<run>/`.
pub fn apply(db: &Db, root: &Path, moves: &[Move], progress: &dyn Progress) -> Result<ApplyReport> {
    apply_for(db, root, moves, Purpose::Duplicates, progress)
}

pub fn apply_for(db: &Db, root: &Path, moves: &[Move], purpose: Purpose, progress: &dyn Progress) -> Result<ApplyReport> {
    let base = new_run_id();
    let mut run_id = base.clone();
    let mut n = 2;
    while db.conn.query_row("SELECT 1 FROM dupe_runs WHERE id=?1", [&run_id], |_| Ok(())).optional()?.is_some()
        || MANAGED_DIRS.iter().any(|d| root.join(d).join(&run_id).exists())
    {
        run_id = format!("{base}-{n}");
        n += 1;
    }
    let run_dir = root.join(purpose.dir()).join(&run_id);
    std::fs::create_dir_all(&run_dir).with_context(|| format!("creating {}", run_dir.display()))?;
    db.conn.execute(
        "INSERT INTO dupe_runs(id, created_at, dir, purpose) VALUES (?1, ?2, ?3, ?4)",
        params![run_id, now(), purpose.dir(), purpose.as_str()],
    )?;

    // The manifest travels with the files, so the run can be understood (and
    // reversed by hand) even without this app.
    let mut manifest = std::fs::OpenOptions::new().create(true).append(true).open(run_dir.join("manifest.jsonl"))?;

    let mut report = ApplyReport { run_id: run_id.clone(), ..Default::default() };
    let phase = match purpose {
        Purpose::Duplicates => "Moving duplicates",
        Purpose::Cleanup => "Moving to cleanup",
        Purpose::Deleted => "Moving to Recently Deleted",
    };
    progress.phase(phase, Some(moves.len() as u64));
    for m in moves {
        progress.inc(1);
        match apply_one(db, root, purpose.dir(), &run_id, m) {
            Ok(Some((to, keeper_path))) => {
                let line = ManifestLine {
                    run: &run_id,
                    kind: &m.kind,
                    from: &m.rel_path,
                    to: &to,
                    keeper: keeper_path.as_deref(),
                    size: m.size,
                    at: now(),
                };
                writeln!(manifest, "{}", serde_json::to_string(&line)?)?;
                report.moved += 1;
                report.bytes += m.size;
            }
            Ok(None) => {}
            Err(e) => report.skipped.push((m.rel_path.clone(), format!("{e:#}"))),
        }
    }
    db.conn.execute("UPDATE dupe_runs SET moved=?2, bytes=?3 WHERE id=?1", params![run_id, report.moved as i64, report.bytes])?;
    if report.moved == 0 {
        let _ = std::fs::remove_file(run_dir.join("manifest.jsonl"));
        let _ = std::fs::remove_dir(&run_dir);
    }
    Ok(report)
}

/// Returns Some((new rel path, keeper rel path)) when moved.
fn apply_one(db: &Db, root: &Path, dir: &str, run_id: &str, m: &Move) -> Result<Option<(String, Option<String>)>> {
    // Re-check against the index: the plan may be stale.
    let row: Option<(String, i64, Option<String>)> = db
        .conn
        .query_row("SELECT rel_path, size, quarantine_run FROM photos WHERE id=?1 AND missing=0", [m.photo_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((rel, size, q)) = row else { anyhow::bail!("no longer in the index") };
    if q.is_some() {
        return Ok(None); // already moved in an earlier run
    }
    let keeper = match m.keeper_id {
        None => None,
        Some(keeper_id) => {
            let keeper: Option<String> = db
                .conn
                .query_row("SELECT rel_path FROM photos WHERE id=?1 AND missing=0 AND quarantine_run IS NULL", [keeper_id], |r| r.get(0))
                .optional()?;
            let Some(keeper) = keeper else { anyhow::bail!("the copy to keep is gone; leaving this one") };
            if !root.join(&keeper).is_file() {
                anyhow::bail!("the copy to keep ({keeper}) is not on disk; leaving this one");
            }
            Some(keeper)
        }
    };

    let src = root.join(&rel);
    let meta = std::fs::metadata(&src).with_context(|| format!("checking {}", src.display()))?;
    if meta.len() as i64 != size {
        anyhow::bail!("file changed since it was indexed; re-scan first");
    }
    let to = format!("{dir}/{run_id}/{rel}");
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
    if let Some(keeper_id) = m.keeper_id {
        crate::albums::copy_membership(db, m.photo_id, keeper_id)?;
    }
    Ok(Some((to, keeper)))
}

#[derive(Debug, Default, Serialize)]
pub struct UndoReport {
    pub restored: u64,
    pub skipped: Vec<(String, String)>,
}

/// Put every file of a run back where it was.
pub fn undo(db: &Db, root: &Path, run_id: &str, progress: &dyn Progress) -> Result<UndoReport> {
    let rows = moved_rows(db, "quarantine_run=?1", [run_id])?;
    let report = restore_rows(db, root, rows, progress)?;
    if report.skipped.is_empty() {
        close_run(db, root, run_id)?;
    }
    Ok(report)
}

/// Put back individual photos (e.g. from Recently Deleted). A run whose last
/// file comes back is marked undone.
pub fn restore(db: &Db, root: &Path, ids: &[i64], progress: &dyn Progress) -> Result<UndoReport> {
    let mut rows = Vec::new();
    for &id in ids {
        rows.extend(moved_rows(db, "id=?1", [id])?);
    }
    let runs: std::collections::BTreeSet<String> = rows.iter().map(|r| r.3.clone()).collect();
    let report = restore_rows(db, root, rows, progress)?;
    for run in runs {
        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM photos WHERE quarantine_run=?1", [&run], |r| r.get(0))?;
        if left == 0 {
            close_run(db, root, &run)?;
        }
    }
    Ok(report)
}

/// (id, current rel path, original rel path, run) of moved photos matching `filter`.
fn moved_rows<P: rusqlite::Params>(db: &Db, filter: &str, p: P) -> Result<Vec<(i64, String, String, String)>> {
    let mut s = db.conn.prepare(&format!(
        "SELECT id, rel_path, original_path, quarantine_run FROM photos
         WHERE {filter} AND quarantine_run IS NOT NULL AND original_path IS NOT NULL"
    ))?;
    let v = s.query_map(p, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

fn restore_rows(db: &Db, root: &Path, rows: Vec<(i64, String, String, String)>, progress: &dyn Progress) -> Result<UndoReport> {
    let mut report = UndoReport::default();
    progress.phase("Restoring", Some(rows.len() as u64));
    for (id, now_at, original, _run) in rows {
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
    Ok(report)
}

/// Mark a fully restored run as undone and tidy its folder.
fn close_run(db: &Db, root: &Path, run_id: &str) -> Result<()> {
    db.conn.execute("UPDATE dupe_runs SET undone_at=?2 WHERE id=?1", params![run_id, now()])?;
    let dir: String = db
        .conn
        .query_row("SELECT dir FROM dupe_runs WHERE id=?1", [run_id], |r| r.get(0))
        .optional()?
        .unwrap_or_else(|| QUARANTINE_DIR.into());
    let run_dir = root.join(dir).join(run_id);
    let _ = std::fs::rename(run_dir.join("manifest.jsonl"), run_dir.join("manifest.undone.jsonl"));
    remove_empty_dirs(&run_dir);
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct RunInfo {
    pub id: String,
    pub created_at: String,
    pub moved: i64,
    pub bytes: i64,
    pub undone_at: Option<String>,
    pub purpose: Purpose,
    /// Folder inside the library holding this run, e.g. `_cleanup/2026-12-01_101500`.
    pub folder: String,
}

pub fn runs(db: &Db) -> Result<Vec<RunInfo>> {
    let mut s = db.conn.prepare("SELECT id, created_at, moved, bytes, undone_at, purpose, dir FROM dupe_runs ORDER BY id DESC")?;
    let v = s
        .query_map([], |r| {
            let id: String = r.get(0)?;
            let dir: String = r.get(6)?;
            Ok(RunInfo {
                folder: format!("{dir}/{id}"),
                id,
                created_at: r.get(1)?,
                moved: r.get(2)?,
                bytes: r.get(3)?,
                undone_at: r.get(4)?,
                purpose: Purpose::parse(&r.get::<_, String>(5)?),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

#[derive(Debug, Default, Serialize)]
pub struct PurgeReport {
    /// History entries cleared.
    pub runs: u64,
    /// Moved files sent to the Trash with their run folders.
    pub files: u64,
    pub bytes: i64,
    /// (folder, reason) for run folders that could not be trashed; their
    /// history entries are kept so nothing is forgotten.
    pub failed: Vec<(String, String)>,
}

/// "Delete everything": send every run folder (`_duplicates/<run>`,
/// `_cleanup/<run>`) to the system Trash, forget the moved files, and clear the
/// history. Runs that were already undone just lose their history entry. The
/// files stay recoverable from the Trash until it's emptied, but these runs
/// can no longer be undone from the app.
pub fn purge(db: &Db, root: &Path, progress: &dyn Progress) -> Result<PurgeReport> {
    purge_with(db, root, None, progress, &trash_dir)
}

/// "Empty Recently Deleted": send the deleted photos to the system Trash.
pub fn empty_deleted(db: &Db, root: &Path, progress: &dyn Progress) -> Result<PurgeReport> {
    purge_with(db, root, Some(Purpose::Deleted), progress, &trash_dir)
}

/// `purge`, optionally limited to the still-active runs of one purpose, with a
/// custom way of disposing of a run folder (tests).
pub fn purge_with(
    db: &Db,
    root: &Path,
    only: Option<Purpose>,
    progress: &dyn Progress,
    dispose: &dyn Fn(&Path) -> Result<()>,
) -> Result<PurgeReport> {
    let mut all = runs(db)?;
    if let Some(p) = only {
        all.retain(|r| r.purpose == p && r.undone_at.is_none());
    }
    let mut report = PurgeReport::default();
    progress.phase("Moving to Trash", Some(all.len() as u64));
    for run in all {
        progress.inc(1);
        // Only ever touch our own folders inside the library.
        let dir = run.folder.split('/').next().unwrap_or("");
        if !MANAGED_DIRS.contains(&dir) || run.id.is_empty() || run.id.contains(['/', '\\']) || run.id.contains("..") {
            report.failed.push((run.folder.clone(), "not a folder this app manages".into()));
            continue;
        }
        let run_dir = root.join(dir).join(&run.id);
        if run_dir.exists() {
            if let Err(e) = dispose(&run_dir) {
                report.failed.push((run.folder.clone(), format!("{e:#}")));
                continue;
            }
        }
        let (files, bytes): (i64, i64) =
            db.conn.query_row("SELECT COUNT(*), COALESCE(SUM(size),0) FROM photos WHERE quarantine_run=?1", [&run.id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        let tx = db.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM photo_quality WHERE photo_id IN (SELECT id FROM photos WHERE quarantine_run=?1)", [&run.id])?;
        tx.execute("DELETE FROM photos WHERE quarantine_run=?1", [&run.id])?;
        tx.execute("DELETE FROM dupe_runs WHERE id=?1", [&run.id])?;
        tx.commit()?;
        report.runs += 1;
        report.files += files as u64;
        report.bytes += bytes;
    }
    // Drop the now-empty _duplicates / _cleanup folders themselves.
    for d in MANAGED_DIRS {
        let _ = std::fs::remove_dir(root.join(d));
    }
    Ok(report)
}

fn trash_dir(path: &Path) -> Result<()> {
    let ctx = {
        #[allow(unused_mut)]
        let mut ctx = trash::TrashContext::default();
        #[cfg(target_os = "macos")]
        {
            // Plain NSFileManager: no Finder automation permission prompt.
            use trash::macos::{DeleteMethod, TrashContextExtMacos};
            ctx.set_delete_method(DeleteMethod::NsFileManager);
        }
        ctx
    };
    ctx.delete(path).with_context(|| format!("moving {} to the Trash", path.display()))
}

fn remove_empty_dirs(dir: &Path) {
    let mut dirs: Vec<PathBuf> =
        walkdir::WalkDir::new(dir).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_dir()).map(|e| e.into_path()).collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for d in dirs {
        let _ = std::fs::remove_dir(d); // only succeeds when empty
    }
}
