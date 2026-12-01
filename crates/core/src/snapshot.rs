//! Portable copy of the index on the library drive (e.g. pCloud), so a new
//! machine or a reinstall doesn't re-download and re-index 170+ GB.
//!
//! The live database stays local: SQLite's locks/WAL on a FUSE mount that can
//! drop mid-write is a corruption risk. Instead we write a consistent copy
//! (`VACUUM INTO` a local temp file, then copy + rename onto the drive) and
//! mirror thumbnails, which are immutable and named by content hash.

use crate::config::AppPaths;
use crate::db::Db;
use crate::progress::Progress;
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

pub const DIR_NAME: &str = ".pj-photos";

pub fn snapshot_dir(library_root: &Path) -> PathBuf {
    library_root.join(DIR_NAME)
}

#[derive(Debug, Default)]
pub struct SnapshotReport {
    pub db_bytes: u64,
    pub thumbs_copied: u64,
}

/// Write the index snapshot and copy any thumbnails the drive doesn't have yet.
pub fn save(db: &Db, paths: &AppPaths, library_root: &Path, progress: &dyn Progress) -> Result<SnapshotReport> {
    let dir = snapshot_dir(library_root);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut report = SnapshotReport::default();

    progress.phase("Saving index copy", None);
    let local_tmp = paths.data_dir.join("snapshot.tmp.sqlite");
    let _ = std::fs::remove_file(&local_tmp);
    db.conn
        .execute("VACUUM INTO ?1", [local_tmp.to_string_lossy()])
        .context("writing index snapshot")?;
    report.db_bytes = std::fs::metadata(&local_tmp)?.len();
    copy_atomic(&local_tmp, &dir.join("index.sqlite"))?;
    std::fs::remove_file(&local_tmp)?;

    let local_thumbs = paths.thumbs_dir();
    if local_thumbs.is_dir() {
        let remote_thumbs = dir.join("thumbs");
        let todo: Vec<(PathBuf, PathBuf)> = walkdir::WalkDir::new(&local_thumbs)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "jpg"))
            .filter_map(|e| {
                let rel = e.path().strip_prefix(&local_thumbs).ok()?.to_path_buf();
                let dst = remote_thumbs.join(&rel);
                (!dst.exists()).then(|| (e.path().to_path_buf(), dst))
            })
            .collect();
        progress.phase("Copying thumbnails", Some(todo.len() as u64));
        for (src, dst) in todo {
            std::fs::create_dir_all(dst.parent().unwrap())?;
            copy_atomic(&src, &dst)?;
            report.thumbs_copied += 1;
            progress.inc(1);
        }
    }
    Ok(report)
}

/// True when this machine has no index yet but the drive has a snapshot.
pub fn can_restore(paths: &AppPaths, library_root: &Path) -> bool {
    !paths.db_file().exists() && snapshot_dir(library_root).join("index.sqlite").is_file()
}

/// Seed the local index (and thumbnails) from the drive's snapshot. The next
/// scan then only re-reads files that changed since the snapshot was taken.
pub fn restore(paths: &AppPaths, library_root: &Path, progress: &dyn Progress) -> Result<u64> {
    if paths.db_file().exists() {
        bail!("a local index already exists at {}; not overwriting it", paths.db_file().display());
    }
    let dir = snapshot_dir(library_root);
    let src = dir.join("index.sqlite");
    if !src.is_file() {
        bail!("no snapshot found at {}", src.display());
    }
    std::fs::create_dir_all(&paths.data_dir)?;
    progress.phase("Restoring index", None);
    copy_atomic(&src, &paths.db_file())?;
    // Make sure it opens and migrates cleanly before trusting it.
    Db::open(&paths.db_file()).context("snapshot is not a usable index")?;

    let remote_thumbs = dir.join("thumbs");
    let mut copied = 0;
    if remote_thumbs.is_dir() {
        let todo: Vec<(PathBuf, PathBuf)> = walkdir::WalkDir::new(&remote_thumbs)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "jpg"))
            .filter_map(|e| {
                let rel = e.path().strip_prefix(&remote_thumbs).ok()?.to_path_buf();
                let dst = paths.thumbs_dir().join(rel);
                (!dst.exists()).then(|| (e.path().to_path_buf(), dst))
            })
            .collect();
        progress.phase("Restoring thumbnails", Some(todo.len() as u64));
        for (src, dst) in todo {
            std::fs::create_dir_all(dst.parent().unwrap())?;
            copy_atomic(&src, &dst)?;
            copied += 1;
            progress.inc(1);
        }
    }
    Ok(copied)
}

/// Copy to `dst.partial` then rename, so a dropped mount never leaves a
/// half-written file under the real name.
fn copy_atomic(src: &Path, dst: &Path) -> Result<()> {
    let tmp = dst.with_extension(match dst.extension() {
        Some(e) => format!("{}.partial", e.to_string_lossy()),
        None => "partial".into(),
    });
    std::fs::copy(src, &tmp).with_context(|| format!("copying to {}", tmp.display()))?;
    std::fs::rename(&tmp, dst).with_context(|| format!("renaming to {}", dst.display()))?;
    Ok(())
}
