//! Importing from a camera card (anything mounted with a `DCIM/` folder).
//!
//! 1. [`find_cards`] lists mounted volumes that look like a camera card.
//! 2. [`read_card`] reads every file once: content hash and capture date.
//!    A RAW file next to a JPEG of the same name is not read at all: the JPEG
//!    is what gets imported.
//! 3. [`classify`] says, per file, whether the library already has it
//!    (same content, indexed, and the file is on disk).
//! 4. [`import`] copies the chosen files into the library. Each copy is
//!    written to a temporary name, read back and hash-checked, then renamed.
//!    A library scan afterwards indexes them.
//! 5. [`clear`] removes files from the card, but only those whose content is
//!    verified to be in the library (plus RAW files whose JPEG is).

use crate::db::Db;
use crate::hashing;
use crate::media::Kind;
use crate::metadata;
use crate::progress::Progress;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Local, NaiveDateTime};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use walkdir::WalkDir;

/// A mounted camera card or camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub root: PathBuf,
    pub name: String,
}

/// Mounted volumes that have a `DCIM` folder.
pub fn find_cards() -> Vec<Card> {
    volume_roots()
        .into_iter()
        .filter(|v| v.join("DCIM").is_dir())
        .map(|root| {
            let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string());
            Card { root, name }
        })
        .collect()
}

fn volume_roots() -> Vec<PathBuf> {
    fn children(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default()
    }
    let mut out = Vec::new();
    if cfg!(target_os = "macos") {
        out.extend(children(Path::new("/Volumes")));
    } else if cfg!(windows) {
        out.extend((b'D'..=b'Z').map(|c| PathBuf::from(format!("{}:\\", c as char))));
    } else {
        let user = std::env::var("USER").unwrap_or_default();
        for base in [format!("/media/{user}"), format!("/run/media/{user}"), "/media".into(), "/mnt".into()] {
            out.extend(children(Path::new(&base)));
        }
    }
    out
}

/// One file on the card.
#[derive(Debug, Clone)]
pub struct CardFile {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub mtime: i64,
    /// `None` when not read (RAW with a JPEG) or unreadable.
    pub hash: Option<String>,
    pub taken_at: Option<NaiveDateTime>,
    /// For a RAW file: index of the JPEG with the same name.
    pub jpeg: Option<usize>,
    pub error: Option<String>,
    /// Removed from the card by [`clear`].
    pub removed: bool,
}

#[derive(Debug, Clone)]
pub struct CardScan {
    pub root: PathBuf,
    pub files: Vec<CardFile>,
}

/// Read everything under `DCIM/` once: hash and capture date.
pub fn read_card(root: &Path, threads: usize, cancel: &AtomicBool, progress: &dyn Progress) -> Result<CardScan> {
    let dcim = root.join("DCIM");
    if !dcim.is_dir() {
        bail!("{} has no DCIM folder", root.display());
    }
    progress.phase("Listing card", None);
    let mut files = Vec::new();
    for entry in WalkDir::new(&dcim).follow_links(false).sort_by_file_name() {
        let entry = entry.with_context(|| format!("listing {}", dcim.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type().is_file() || name.starts_with('.') {
            continue; // includes macOS "._" resource forks
        }
        let Some(kind) = Kind::from_path(entry.path()) else { continue };
        let meta = entry.metadata()?;
        files.push(CardFile {
            path: entry.path().to_path_buf(),
            name,
            kind,
            size: meta.len(),
            mtime: mtime_secs(&meta),
            hash: None,
            taken_at: None,
            jpeg: None,
            error: None,
            removed: false,
        });
    }

    // RAW + JPEG of the same shot: keep the JPEG, don't even read the RAW.
    let key = |f: &CardFile| (f.path.parent().map(Path::to_path_buf), stem(&f.name));
    let jpegs: HashMap<_, usize> = files.iter().enumerate().filter(|(_, f)| f.kind == Kind::Image).map(|(i, f)| (key(f), i)).collect();
    for f in files.iter_mut().filter(|f| f.kind == Kind::Raw) {
        f.jpeg = jpegs.get(&key(f)).copied();
    }

    let todo: Vec<usize> = (0..files.len()).filter(|&i| files[i].jpeg.is_none()).collect();
    progress.phase("Reading card", Some(todo.len() as u64));
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build()?;
    let read: Vec<(usize, Result<HashAndDate>)> = pool.install(|| {
        todo.par_iter()
            .filter(|_| !cancel.load(Ordering::Relaxed))
            .map(|&i| {
                let r = read_one(&files[i]);
                progress.inc(1);
                (i, r)
            })
            .collect()
    });
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    for (i, r) in read {
        let f = &mut files[i];
        match r {
            Ok((hash, taken)) => {
                f.hash = Some(hash);
                f.taken_at = taken.or_else(|| metadata::date_from_filename(&f.name)).or_else(|| local_time(f.mtime));
            }
            Err(e) => f.error = Some(format!("{e:#}")),
        }
    }
    for i in 0..files.len() {
        if let Some(j) = files[i].jpeg {
            files[i].taken_at = files[j].taken_at;
        }
    }
    progress.finish();
    Ok(CardScan { root: root.to_path_buf(), files })
}

type HashAndDate = (String, Option<NaiveDateTime>);

fn read_one(f: &CardFile) -> Result<HashAndDate> {
    if f.kind == Kind::Video {
        let hash = hashing::content_hash_reader(std::io::BufReader::new(std::fs::File::open(&f.path)?))?;
        let taken = crate::video::read_meta(&f.path).ok().and_then(|m| m.created);
        return Ok((hash, taken));
    }
    let bytes = std::fs::read(&f.path).with_context(|| format!("reading {}", f.path.display()))?;
    let taken = metadata::read_exif(&bytes).and_then(|e| metadata::from_exif(&e).taken_at);
    Ok((hashing::content_hash(&bytes), taken))
}

fn stem(name: &str) -> String {
    Path::new(name).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn local_time(secs: i64) -> Option<NaiveDateTime> {
    DateTime::from_timestamp(secs, 0).map(|d| d.with_timezone(&Local).naive_local())
}

// ---------- what the library already has ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Not in the library yet.
    New,
    /// Same content is indexed and on disk at this library path.
    InLibrary(String),
    /// A RAW whose JPEG is imported instead.
    RawWithJpeg,
    /// Could not be read from the card.
    Unreadable,
}

/// Library path holding this exact content (indexed, present and on disk).
fn library_copy(db: &Db, root: &Path, hash: &str) -> Result<Option<String>> {
    let mut stmt = db.conn.prepare_cached("SELECT rel_path, size FROM photos WHERE hash=?1 AND missing=0 AND state='indexed'")?;
    let rows: Vec<(String, i64)> = stmt.query_map([hash], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows.into_iter().find(|(rel, size)| std::fs::metadata(root.join(rel)).is_ok_and(|m| m.len() as i64 == *size)).map(|(rel, _)| rel))
}

pub fn classify(db: &Db, root: &Path, scan: &CardScan) -> Result<Vec<Status>> {
    scan.files
        .iter()
        .map(|f| {
            Ok(if f.jpeg.is_some() {
                Status::RawWithJpeg
            } else if let Some(h) = &f.hash {
                library_copy(db, root, h)?.map(Status::InLibrary).unwrap_or(Status::New)
            } else {
                Status::Unreadable
            })
        })
        .collect()
}

/// Files that can safely leave the card: their content is in the library, or
/// they are a RAW whose JPEG is.
pub fn removable(scan: &CardScan, statuses: &[Status]) -> Vec<usize> {
    let safe = |i: usize| matches!(statuses[i], Status::InLibrary(_));
    (0..scan.files.len())
        .filter(|&i| !scan.files[i].removed)
        .filter(|&i| safe(i) || (statuses[i] == Status::RawWithJpeg && scan.files[i].jpeg.is_some_and(safe)))
        .collect()
}

// ---------- import ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Folder {
    /// Everything into this folder (created if needed), e.g. `2025-11 beach`.
    One(String),
    /// One `YYYY-MM` folder per capture month.
    ByMonth,
}

#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub imported: u64,
    pub bytes: u64,
    /// Already in the library (by content); not copied again.
    pub already: u64,
    /// Library folders that received files.
    pub folders: Vec<String>,
    pub failed: Vec<(String, String)>,
    pub cancelled: bool,
}

/// A folder name the user typed: one level, nothing hidden or managed.
pub fn check_folder_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        bail!("choose a folder name");
    }
    if name.contains(['/', '\\', ':']) || name.starts_with('.') || name == ".." {
        bail!("“{name}” can't be used as a folder name");
    }
    if crate::actions::MANAGED_DIRS.contains(&name) {
        bail!("“{name}” is reserved for pj-photos");
    }
    Ok(name.to_string())
}

pub fn import(
    db: &Db,
    root: &Path,
    scan: &CardScan,
    picks: &[usize],
    folder: &Folder,
    cancel: &AtomicBool,
    progress: &dyn Progress,
) -> Result<ImportReport> {
    let one = match folder {
        Folder::One(n) => Some(check_folder_name(n)?),
        Folder::ByMonth => None,
    };
    if !crate::scan::library_available(root) {
        bail!("library folder {} is not available", root.display());
    }
    let mut report = ImportReport::default();
    let mut seen = HashSet::new();
    let mut folders = std::collections::BTreeSet::new();
    progress.phase("Copying from card", Some(picks.len() as u64));
    for &i in picks {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        progress.inc(1);
        let Some(f) = scan.files.get(i).filter(|f| !f.removed) else { continue };
        let Some(hash) = &f.hash else {
            report.failed.push((f.name.clone(), f.error.clone().unwrap_or_else(|| "not read".into())));
            continue;
        };
        if !seen.insert(hash.clone()) || library_copy(db, root, hash)?.is_some() {
            report.already += 1;
            continue;
        }
        let dir = one.clone().unwrap_or_else(|| f.taken_at.map(|t| t.format("%Y-%m").to_string()).unwrap_or_else(|| "undated".into()));
        match copy_into(&f.path, &root.join(&dir), &f.name, hash, f.mtime) {
            Ok(Copied::New) => {
                report.imported += 1;
                report.bytes += f.size;
                folders.insert(dir);
            }
            Ok(Copied::AlreadyThere) => report.already += 1,
            Err(e) => {
                progress.message(&format!("{}: {e:#}", f.name));
                report.failed.push((f.name.clone(), format!("{e:#}")));
            }
        }
    }
    report.folders = folders.into_iter().collect();
    progress.finish();
    Ok(report)
}

enum Copied {
    New,
    AlreadyThere,
}

/// Copy `src` to `dir/name` (or `name-1`, ... if taken by other content),
/// checking the bytes written against `hash` before the file gets its name.
fn copy_into(src: &Path, dir: &Path, name: &str, hash: &str, mtime: i64) -> Result<Copied> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let p = Path::new(name);
    let (stem, ext) = (p.file_stem().unwrap_or_default().to_string_lossy(), p.extension().map(|e| e.to_string_lossy()));
    let dest = (0..1000)
        .map(|n| {
            let s = if n == 0 { stem.to_string() } else { format!("{stem}-{n}") };
            dir.join(ext.as_ref().map(|e| format!("{s}.{e}")).unwrap_or(s))
        })
        .find(|d| !d.exists() || file_hash(d).is_ok_and(|h| h == hash))
        .context("no free file name")?;
    if dest.exists() {
        return Ok(Copied::AlreadyThere);
    }

    let tmp = dir.join(format!(".{name}.pj-import"));
    let result = (|| -> Result<()> {
        let mut input = std::fs::File::open(src).with_context(|| format!("opening {}", src.display()))?;
        let mut out = std::fs::File::create(&tmp)?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
        }
        if hasher.finalize().to_hex().as_str() != hash {
            bail!("the file on the card changed since it was read");
        }
        out.sync_all()?;
        out.set_modified(UNIX_EPOCH + Duration::from_secs(mtime.max(0) as u64))?;
        drop(out);
        if file_hash(&tmp)? != hash {
            bail!("the copy doesn't match the card (write error?)");
        }
        if dest.exists() {
            bail!("{} appeared while copying", dest.display());
        }
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|_| Copied::New)
}

fn file_hash(path: &Path) -> Result<String> {
    hashing::content_hash_reader(std::io::BufReader::new(std::fs::File::open(path)?))
}

// ---------- clearing the card ----------

#[derive(Debug, Clone, Default)]
pub struct ClearReport {
    pub removed: u64,
    pub bytes: u64,
    pub failed: Vec<(String, String)>,
}

/// Delete from the card every file that is safely in the library
/// (re-checked here, not trusted from earlier). Other files stay.
pub fn clear(db: &Db, root: &Path, scan: &mut CardScan, progress: &dyn Progress) -> Result<ClearReport> {
    let statuses = classify(db, root, scan)?;
    let targets = removable(scan, &statuses);
    let mut report = ClearReport::default();
    progress.phase("Removing from card", Some(targets.len() as u64));
    for i in targets {
        progress.inc(1);
        let f = &mut scan.files[i];
        let unchanged = std::fs::metadata(&f.path).is_ok_and(|m| m.len() == f.size);
        if !unchanged {
            report.failed.push((f.name.clone(), "changed on the card since it was read".into()));
            continue;
        }
        match std::fs::remove_file(&f.path) {
            Ok(()) => {
                // The macOS "._" companion of a removed file is useless on its own.
                if let Some(dir) = f.path.parent() {
                    let _ = std::fs::remove_file(dir.join(format!("._{}", f.name)));
                }
                f.removed = true;
                report.removed += 1;
                report.bytes += f.size;
            }
            Err(e) => report.failed.push((f.name.clone(), e.to_string())),
        }
    }
    progress.finish();
    Ok(report)
}

/// Capture months of files not yet in the library, oldest first (`YYYY-MM`).
pub fn new_months(scan: &CardScan, statuses: &[Status]) -> Vec<String> {
    let months: std::collections::BTreeSet<String> = scan
        .files
        .iter()
        .zip(statuses)
        .filter(|(f, s)| **s == Status::New && !f.removed)
        .filter_map(|(f, _)| f.taken_at.map(|t| t.format("%Y-%m").to_string()))
        .collect();
    months.into_iter().collect()
}
