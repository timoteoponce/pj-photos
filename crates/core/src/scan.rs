//! Library scan: walk folders, reconcile with the index, then index whatever
//! is new or changed. Safe to interrupt at any point and re-run.

use crate::config::Config;
use crate::db::{Db, FileRow};
use crate::index::index_file;
use crate::media::Kind;
use crate::progress::Progress;
use crate::thumbs::ThumbStore;
use anyhow::{bail, Context, Result};
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use walkdir::WalkDir;

#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub retry_errors: bool,
    /// Stop after indexing this many files (handy for trying things out).
    pub limit: Option<usize>,
    /// Only reconcile the folder listing; don't read file contents.
    pub walk_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub seen: u64,
    pub new: u64,
    pub changed: u64,
    pub vanished: u64,
    pub reappeared: u64,
    pub indexed: u64,
    pub errors: u64,
    pub cancelled: bool,
}

pub struct Scanner<'a> {
    pub db: &'a Db,
    pub config: &'a Config,
    pub thumbs: ThumbStore,
    pub cancel: Arc<AtomicBool>,
}

impl Scanner<'_> {
    pub fn run(&self, opts: &ScanOptions, progress: &dyn Progress) -> Result<ScanReport> {
        let root = &self.config.library_root;
        if !library_available(root) {
            bail!(
                "library folder {} is not available (is pCloud Drive running and mounted?)",
                root.display()
            );
        }
        self.db.mark_stale_jobs()?;
        let job = self.db.start_job("scan")?;
        let result = self.run_inner(job, root, opts, progress);
        match &result {
            Ok(r) if r.cancelled => self.db.finish_job(job, "interrupted", Some("cancelled; re-run to resume"))?,
            Ok(r) => self.db.finish_job(
                job,
                "done",
                Some(&format!("{} new, {} changed, {} indexed, {} errors", r.new, r.changed, r.indexed, r.errors)),
            )?,
            Err(e) => self.db.finish_job(job, "failed", Some(&format!("{e:#}")))?,
        }
        progress.finish();
        result
    }

    fn run_inner(&self, job: i64, root: &Path, opts: &ScanOptions, progress: &dyn Progress) -> Result<ScanReport> {
        let mut report = self.reconcile(root, progress)?;
        if opts.walk_only || self.cancelled() {
            report.cancelled = self.cancelled();
            return Ok(report);
        }
        self.index_pending(job, root, opts, progress, &mut report)?;
        Ok(report)
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Walk the library and sync the `photos` table with what's on disk.
    /// Only directory listings and file sizes/mtimes are touched — no downloads.
    fn reconcile(&self, root: &Path, progress: &dyn Progress) -> Result<ScanReport> {
        progress.phase("Listing folders", None);
        let known = self.db.known_files()?;
        let mut seen: HashSet<String> = HashSet::with_capacity(known.len());
        let mut report = ScanReport::default();
        let mut walk_errors = 0u64;
        let now = crate::db::now();

        let tx = self.db.conn.unchecked_transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO photos(rel_path, kind, size, mtime, first_seen) VALUES (?1,?2,?3,?4,?5)",
            )?;
            let mut changed = tx.prepare(
                "UPDATE photos SET kind=?2, size=?3, mtime=?4, state='pending', missing=0, error=NULL,
                   hash=NULL, phash=NULL, dhash=NULL, has_thumb=0 WHERE id=?1",
            )?;
            let mut back = tx.prepare("UPDATE photos SET missing=0 WHERE id=?1")?;

            let walker = WalkDir::new(root).follow_links(false).into_iter().filter_entry(|e| {
                e.depth() == 0 || !e.file_type().is_dir() || !self.config.is_excluded(&e.file_name().to_string_lossy())
            });
            for entry in walker {
                if self.cancelled() {
                    report.cancelled = true;
                    break;
                }
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) => {
                        walk_errors += 1;
                        progress.message(&format!("skipping unreadable entry: {e}"));
                        continue;
                    }
                };
                if !entry.file_type().is_file() {
                    continue;
                }
                let Some(kind) = Kind::from_path(entry.path()) else { continue };
                let name = entry.file_name().to_string_lossy();
                if name.starts_with("._") {
                    continue; // macOS resource-fork droppings
                }
                let meta = entry.metadata().with_context(|| format!("stat {}", entry.path().display()))?;
                let size = meta.len() as i64;
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                let rel = rel_path(root, entry.path());
                report.seen += 1;
                progress.inc(1);

                match known.get(&rel) {
                    None => {
                        insert.execute(rusqlite::params![rel, kind.as_str(), size, mtime, now])?;
                        report.new += 1;
                    }
                    Some(FileRow { id, size: s, mtime: m, missing }) => {
                        if *s != size || *m != mtime {
                            changed.execute(rusqlite::params![id, kind.as_str(), size, mtime])?;
                            report.changed += 1;
                        } else if *missing {
                            back.execute([id])?;
                            report.reappeared += 1;
                        }
                    }
                }
                seen.insert(rel);
            }
        }

        if !library_available(root) {
            bail!("library folder {} disappeared while listing (pCloud Drive disconnected?)", root.display());
        }
        if walk_errors > 0 {
            // An incomplete listing can't tell "deleted" from "couldn't read".
            progress.message(&format!(
                "{walk_errors} folders/files could not be listed; not marking anything as missing this run"
            ));
        } else if !report.cancelled {
            // Guard against a half-mounted or empty drive wiping the index.
            if report.seen == 0 && !known.is_empty() {
                bail!(
                    "found no photos in {} but the index has {}; refusing to mark everything missing \
                     (is pCloud Drive fully mounted?)",
                    root.display(),
                    known.len()
                );
            }
            let mut gone = tx.prepare("UPDATE photos SET missing=1 WHERE id=?1")?;
            for (rel, row) in &known {
                if !row.missing && !seen.contains(rel) {
                    gone.execute([row.id])?;
                    report.vanished += 1;
                }
            }
        }
        tx.commit()?;
        Ok(report)
    }

    fn index_pending(
        &self,
        job: i64,
        root: &Path,
        opts: &ScanOptions,
        progress: &dyn Progress,
        report: &mut ScanReport,
    ) -> Result<()> {
        let pending = self.db.pending(opts.retry_errors, opts.limit)?;
        let total = pending.len() as u64;
        progress.phase("Indexing", Some(total));
        if total == 0 {
            return Ok(());
        }

        let (tx, rx) = crossbeam_channel::bounded(256);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(self.config.read_threads.max(1))
            .thread_name(|i| format!("pj-index-{i}"))
            .build()?;
        let thumbs = self.thumbs.clone();
        let cancel = self.cancel.clone();
        let root_buf: PathBuf = root.to_path_buf();
        let mount_wait = Duration::from_secs(self.config.mount_wait_minutes * 60);
        let lost = Arc::new(AtomicBool::new(false));
        let lost_w = lost.clone();

        std::thread::scope(|s| -> Result<()> {
            let lost = lost_w;
            let root = root_buf;
            s.spawn(move || {
                pool.install(|| {
                    pending.par_iter().for_each_with(tx, |tx, row| {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let kind = Kind::parse(&row.kind).unwrap_or(Kind::Image);
                        let abs = root.join(&row.rel_path);
                        let mut res = index_file(&abs, kind, row.mtime, row.size as u64, &thumbs);
                        if res.is_err() && !library_available(&root) {
                            // The drive dropped, not the file. Wait for it instead of
                            // failing every remaining file; leave this one pending if it never returns.
                            if wait_for_library(&root, mount_wait, &cancel) {
                                res = index_file(&abs, kind, row.mtime, row.size as u64, &thumbs);
                            } else {
                                lost.store(true, Ordering::Relaxed);
                                cancel.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                        let _ = tx.send((row.id, res));
                    });
                });
            });

            // Single writer: batch results into transactions so a crash loses
            // at most a few seconds of work.
            let mut batch = self.db.conn.unchecked_transaction()?;
            let mut last_commit = Instant::now();
            let (mut done, mut errors) = (0u64, 0u64);
            for (id, res) in rx {
                match res {
                    Ok(fields) => {
                        self.db.save_indexed(id, &fields)?;
                        report.indexed += 1;
                    }
                    Err(e) => {
                        self.db.save_error(id, &format!("{e:#}"))?;
                        report.errors += 1;
                        errors += 1;
                    }
                }
                done += 1;
                progress.inc(1);
                if last_commit.elapsed() > Duration::from_secs(2) {
                    batch.commit()?;
                    self.db.update_job(job, total, done, errors, None)?;
                    batch = self.db.conn.unchecked_transaction()?;
                    last_commit = Instant::now();
                }
            }
            batch.commit()?;
            self.db.update_job(job, total, done, errors, None)?;
            Ok(())
        })?;

        if lost.load(Ordering::Relaxed) {
            bail!(
                "library folder {} became unavailable and did not come back; \
                 progress is saved — run the scan again once pCloud Drive is connected",
                root.display()
            );
        }
        report.cancelled = self.cancelled();
        Ok(())
    }
}

/// Listing the root is the cheapest reliable "is the drive mounted" check:
/// a dropped FUSE mount answers ENXIO/EIO here.
pub fn library_available(root: &Path) -> bool {
    std::fs::read_dir(root).map(|mut d| d.next().is_some()).unwrap_or(false)
}

fn wait_for_library(root: &Path, max: Duration, cancel: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < max {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_secs(10));
        if library_available(root) {
            return true;
        }
    }
    false
}

/// Library-relative path with '/' separators, so the index is portable
/// between macOS, Linux and Windows.
pub fn rel_path(root: &Path, abs: &Path) -> String {
    let rel = abs.strip_prefix(root).unwrap_or(abs);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}
