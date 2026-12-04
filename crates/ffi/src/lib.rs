//! The boundary between pj-photos-core and native UIs.
//!
//! Small, UI-shaped API: plain records, one `Library` object, callbacks for
//! progress. Every call opens its own SQLite connection (cheap; WAL mode), so
//! the object is freely shareable across threads. Long calls (`scan`, `merge`)
//! are blocking: the UI runs them off the main thread.

use pj_photos_core::actions;
use pj_photos_core::card::{self, CardScan};
use pj_photos_core::dupes::{self, DupKind, DupeOptions, Group};
use pj_photos_core::faces::{self, model::FaceModels, people};
use pj_photos_core::quality::{self, JunkKind};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{albums, browse, memories, places, snapshot, video, AppPaths, Config, Db, NoProgress, Progress};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum PjError {
    #[error("{message}")]
    Failed { message: String },
    #[error("the library folder is not available: {message}")]
    LibraryUnavailable { message: String },
}

impl From<anyhow::Error> for PjError {
    fn from(e: anyhow::Error) -> Self {
        let message = format!("{e:#}");
        if message.contains("not available") || message.contains("became unavailable") || message.contains("disappeared") {
            PjError::LibraryUnavailable { message }
        } else {
            PjError::Failed { message }
        }
    }
}

type R<T> = Result<T, PjError>;

// ---------- progress ----------

/// Implemented in Swift. Called from a background thread.
#[uniffi::export(with_foreign)]
pub trait ProgressListener: Send + Sync {
    fn on_phase(&self, name: String, total: Option<u64>);
    fn on_progress(&self, done: u64);
    fn on_message(&self, message: String);
}

/// Adapts the foreign listener to core's `Progress`, coalescing per-file
/// increments so we don't cross the FFI boundary 40k times.
struct Bridge {
    listener: Arc<dyn ProgressListener>,
    done: Mutex<(u64, std::time::Instant)>,
}

impl Bridge {
    fn new(listener: Arc<dyn ProgressListener>) -> Self {
        Self { listener, done: Mutex::new((0, std::time::Instant::now())) }
    }
}

impl Progress for Bridge {
    fn phase(&self, name: &str, total: Option<u64>) {
        *self.done.lock().unwrap() = (0, std::time::Instant::now());
        self.listener.on_phase(name.to_string(), total);
    }
    fn inc(&self, n: u64) {
        let mut d = self.done.lock().unwrap();
        d.0 += n;
        if d.1.elapsed().as_millis() >= 100 {
            d.1 = std::time::Instant::now();
            let v = d.0;
            drop(d);
            self.listener.on_progress(v);
        }
    }
    fn message(&self, msg: &str) {
        self.listener.on_message(msg.to_string());
    }
    fn finish(&self) {
        let v = self.done.lock().unwrap().0;
        self.listener.on_progress(v);
    }
}

// ---------- records ----------

#[derive(uniffi::Record)]
pub struct LibraryConfig {
    pub library_root: String,
    pub data_dir: String,
    pub read_threads: u32,
    pub library_available: bool,
}

#[derive(uniffi::Record)]
pub struct CountEntry {
    pub label: String,
    pub count: i64,
}

#[derive(uniffi::Record)]
pub struct LibraryStatus {
    pub total: i64,
    pub indexed: i64,
    pub pending: i64,
    pub errors: i64,
    pub missing: i64,
    pub bytes: i64,
    pub with_gps: i64,
    pub by_kind: Vec<CountEntry>,
    pub by_date_source: Vec<CountEntry>,
    pub last_job: Option<JobInfo>,
}

#[derive(uniffi::Record)]
pub struct JobInfo {
    pub id: i64,
    pub kind: String,
    pub state: String,
    pub done: i64,
    pub total: i64,
    pub errors: i64,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub message: Option<String>,
}

#[derive(uniffi::Record)]
pub struct ScanSummary {
    pub seen: u64,
    pub new_files: u64,
    pub changed: u64,
    pub vanished: u64,
    pub indexed: u64,
    pub errors: u64,
    pub cancelled: bool,
    pub snapshot_saved: bool,
    /// Photos whose quality was checked after indexing.
    pub quality_checked: u64,
    /// Videos that got a poster thumbnail.
    pub video_posters: u64,
}

/// One photo or video in the viewer.
#[derive(uniffi::Record)]
pub struct MediaItem {
    pub id: i64,
    pub rel_path: String,
    pub abs_path: String,
    pub thumb_path: Option<String>,
    pub is_video: bool,
    pub size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Local time, `YYYY-MM-DDTHH:MM:SS`.
    pub taken_at: Option<String>,
    /// True when the date is only the file's modification time.
    pub date_is_guess: bool,
    pub duration: Option<f64>,
    /// In Recently Deleted: when it was deleted.
    pub deleted_at: Option<String>,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateKind {
    Exact,
    RawJpeg,
    Reshare,
    Burst,
}

impl From<DupKind> for DuplicateKind {
    fn from(k: DupKind) -> Self {
        match k {
            DupKind::Exact => Self::Exact,
            DupKind::RawJpeg => Self::RawJpeg,
            DupKind::Reshare => Self::Reshare,
            DupKind::Burst => Self::Burst,
        }
    }
}

#[derive(uniffi::Record, Clone)]
pub struct DuplicateMember {
    pub id: i64,
    pub rel_path: String,
    pub abs_path: String,
    /// Local thumbnail file, if one was generated.
    pub thumb_path: Option<String>,
    pub kind: String,
    pub size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub camera: Option<String>,
}

#[derive(uniffi::Record, Clone)]
pub struct DuplicateGroup {
    pub key: String,
    pub kind: DuplicateKind,
    pub reason: String,
    pub suggested_keeper: i64,
    /// Members, suggested keeper first.
    pub members: Vec<DuplicateMember>,
    /// Safe to merge without looking (everything except bursts).
    pub auto_applicable: bool,
    pub extra_bytes: i64,
}

/// What the user decided for one group.
#[derive(uniffi::Record)]
pub struct MergeDecision {
    pub group_key: String,
    pub keeper_id: i64,
    /// Members to move to `_duplicates/`. Members not listed stay put.
    pub remove_ids: Vec<i64>,
}

#[derive(uniffi::Record)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(uniffi::Record)]
pub struct MergeResult {
    pub run_id: String,
    pub moved: u64,
    pub bytes: i64,
    pub skipped: Vec<SkippedFile>,
}

#[derive(uniffi::Record)]
pub struct MergeRun {
    pub id: String,
    pub created_at: String,
    pub moved: i64,
    pub bytes: i64,
    pub undone_at: Option<String>,
    pub purpose: RunPurpose,
    /// Folder inside the library, e.g. `_cleanup/2026-12-01_101500`.
    pub folder: String,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunPurpose {
    /// Duplicate merge (`_duplicates/`).
    Duplicates,
    /// Cleanup suggestions (`_cleanup/`).
    Cleanup,
    /// Deleted from the viewer (`_deleted/`, "Recently Deleted").
    Deleted,
}

impl From<actions::Purpose> for RunPurpose {
    fn from(p: actions::Purpose) -> Self {
        match p {
            actions::Purpose::Duplicates => Self::Duplicates,
            actions::Purpose::Cleanup => Self::Cleanup,
            actions::Purpose::Deleted => Self::Deleted,
        }
    }
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CleanupKind {
    QrCode,
    Screenshot,
    Graphic,
    Accidental,
    Tiny,
    Blurry,
}

impl From<JunkKind> for CleanupKind {
    fn from(k: JunkKind) -> Self {
        match k {
            JunkKind::QrCode => Self::QrCode,
            JunkKind::Screenshot => Self::Screenshot,
            JunkKind::Graphic => Self::Graphic,
            JunkKind::Accidental => Self::Accidental,
            JunkKind::Tiny => Self::Tiny,
            JunkKind::Blurry => Self::Blurry,
        }
    }
}

/// A photo suggested for removal.
#[derive(uniffi::Record, Clone)]
pub struct CleanupItem {
    pub id: i64,
    pub category: CleanupKind,
    pub reason: String,
    /// 0..1; items are sorted most obvious first within a category.
    pub confidence: f64,
    pub rel_path: String,
    pub abs_path: String,
    pub thumb_path: Option<String>,
    pub kind: String,
    pub size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub camera: Option<String>,
}

#[derive(uniffi::Record)]
pub struct UndoResult {
    pub restored: u64,
    pub skipped: Vec<SkippedFile>,
}

#[derive(uniffi::Record)]
pub struct PurgeResult {
    pub runs: u64,
    pub files: u64,
    pub bytes: i64,
    pub failed: Vec<SkippedFile>,
}

/// A mounted camera card (a volume with a DCIM folder).
#[derive(uniffi::Record, Clone, PartialEq)]
pub struct CardInfo {
    pub path: String,
    pub name: String,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq)]
pub enum CardStatus {
    New,
    InLibrary,
    /// RAW whose same-named JPEG is imported instead.
    RawWithJpeg,
    Unreadable,
}

#[derive(uniffi::Record, Clone)]
pub struct CardEntry {
    pub id: u32,
    pub name: String,
    pub abs_path: String,
    pub is_video: bool,
    pub is_raw: bool,
    pub size: i64,
    pub taken_at: Option<String>,
    pub status: CardStatus,
    /// Where the library has it (InLibrary).
    pub library_path: Option<String>,
    pub error: Option<String>,
}

#[derive(uniffi::Record)]
pub struct CardContents {
    pub card: CardInfo,
    /// Files still on the card.
    pub files: Vec<CardEntry>,
    /// Capture months of files not in the library yet, oldest first (YYYY-MM).
    pub new_months: Vec<String>,
    /// Files that can leave the card: in the library, or a RAW whose JPEG is.
    pub removable: u64,
    pub removable_bytes: i64,
    /// Of those, RAW files that were not imported (their JPEG was).
    pub removable_raw: u64,
}

#[derive(uniffi::Record)]
pub struct ImportResult {
    pub imported: u64,
    pub bytes: i64,
    pub already: u64,
    pub folders: Vec<String>,
    pub failed: Vec<SkippedFile>,
    pub cancelled: bool,
    /// Imported files the library scan afterwards could not index.
    pub index_errors: u64,
}

#[derive(uniffi::Record)]
pub struct ClearResult {
    pub removed: u64,
    pub bytes: i64,
    pub failed: Vec<SkippedFile>,
}

#[derive(uniffi::Record)]
pub struct Album {
    pub id: i64,
    pub name: String,
    pub created_at: String,
    /// Present photos, newest first.
    pub photo_ids: Vec<i64>,
}

#[derive(uniffi::Record)]
pub struct Memory {
    pub key: String,
    pub title: String,
    pub subtitle: String,
    pub photo_ids: Vec<i64>,
}

#[derive(uniffi::Record)]
pub struct PlaceGroup {
    pub name: String,
    pub region: String,
    pub country: String,
    pub lat: f64,
    pub lon: f64,
    pub photo_ids: Vec<i64>,
    /// How many have an estimated place (no GPS of their own).
    pub estimated: u32,
}

#[derive(uniffi::Record, Clone)]
pub struct PlaceChoice {
    pub name: String,
    pub region: String,
    pub country: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(uniffi::Record)]
pub struct PlaceSuggestion {
    pub folder: String,
    /// Photos in the folder with no place yet.
    pub unplaced: u32,
    pub place: PlaceChoice,
    /// Why we think so, in words.
    pub reason: String,
}

#[derive(uniffi::Record)]
pub struct FolderPlaces {
    pub folder: String,
    pub unplaced: u32,
    pub total: u32,
}

#[derive(uniffi::Record)]
pub struct PlacesUpdate {
    /// Videos whose own recorded location was read.
    pub videos: u64,
    /// Photos placed because one with GPS was taken shortly before or after.
    pub nearby: u64,
    /// Photos placed by the place chosen for their folder.
    pub by_folder: u64,
}

fn choice(f: places::Found) -> PlaceChoice {
    PlaceChoice { name: f.place.name, region: f.place.region, country: f.place.country, lat: f.lat, lon: f.lon }
}

fn found(c: &PlaceChoice) -> places::Found {
    places::Found {
        place: places::Place { name: c.name.clone(), region: c.region.clone(), country: c.country.clone() },
        lat: c.lat,
        lon: c.lon,
    }
}

#[derive(uniffi::Record)]
pub struct PeopleStatus {
    pub models_found: bool,
    pub photos_scanned: u64,
    pub photos_pending: u64,
    pub faces: u64,
}

#[derive(uniffi::Record)]
pub struct Person {
    pub id: i64,
    /// None: a group not named yet.
    pub name: Option<String>,
    pub hidden: bool,
    pub faces: u64,
    /// Photos they're in, newest first.
    pub photo_ids: Vec<i64>,
    pub picture: Option<String>,
}

#[derive(uniffi::Enum, Clone, Copy, PartialEq)]
pub enum QuestionKind {
    /// Is person `unknown_person` the same as `known_person`?
    SamePerson,
    /// Is face `face_id` really `known_person`?
    IsPerson,
}

/// Left: the doubtful one (a group or a single face); right: who it may be.
#[derive(uniffi::Record)]
pub struct FaceQuestion {
    pub kind: QuestionKind,
    pub unknown_person: Option<i64>,
    pub face_id: Option<i64>,
    pub unknown_picture: String,
    /// Photo the left face comes from (IsPerson).
    pub photo_id: Option<i64>,
    pub known_person: i64,
    pub known_name: Option<String>,
    pub known_picture: String,
    pub similarity: f32,
}

#[derive(uniffi::Record)]
pub struct FindPeopleResult {
    pub photos: u64,
    pub faces: u64,
    pub joined: u64,
    pub new_people: u64,
    pub cancelled: bool,
}

// ---------- the library ----------

#[derive(uniffi::Object)]
pub struct Library {
    paths: AppPaths,
    config: Mutex<Config>,
    cancel: Arc<AtomicBool>,
    busy: AtomicBool,
    /// The card last read with `read_card`.
    card: Mutex<Option<CardScan>>,
}

impl Library {
    fn media(&self, items: Vec<browse::Item>) -> Vec<MediaItem> {
        let root = self.cfg().library_root;
        let thumbs = self.thumbs();
        items
            .into_iter()
            .map(|i| MediaItem {
                id: i.id,
                abs_path: root.join(&i.rel_path).to_string_lossy().into(),
                thumb_path: i.hash.as_deref().filter(|_| i.has_thumb).map(|h| thumbs.path_for(h).to_string_lossy().into()),
                is_video: i.kind == "video",
                rel_path: i.rel_path,
                size: i.size,
                width: i.width,
                height: i.height,
                taken_at: i.taken_at,
                date_is_guess: i.taken_at_source.as_deref() == Some("mtime"),
                duration: i.duration,
                deleted_at: i.deleted_at,
            })
            .collect()
    }

    /// Scan + video posters + quality + index copy. The caller holds `exclusive()`.
    fn scan_locked(&self, retry_errors: bool, bridge: &Bridge) -> R<ScanSummary> {
        let cfg = self.cfg();
        if snapshot::can_restore(&self.paths, &cfg.library_root) {
            snapshot::restore(&self.paths, &cfg.library_root, bridge)?;
        }
        let db = self.db()?;
        let scanner = Scanner { db: &db, config: &cfg, thumbs: self.thumbs(), cancel: self.cancel.clone() };
        let r = scanner.run(&ScanOptions { retry_errors, ..Default::default() }, bridge)?;
        let mut quality_checked = 0;
        let mut video_posters = 0;
        if !r.cancelled {
            video_posters =
                video::backfill(&db, &cfg.library_root, &self.thumbs(), &video::SystemPosters, cfg.thumb_size, &self.cancel, bridge)?.done;
            quality_checked = quality::analyze(&db, &self.thumbs(), &self.cancel, bridge)?.analyzed;
            video::recover_locations(&db, &cfg.library_root, bridge)?;
            places::estimate(&db)?;
            if faces::model::locate(&self.paths.data_dir).is_some() && !self.cancel.load(Ordering::SeqCst) {
                if let Err(e) = self.find_people_locked(bridge) {
                    bridge.message(&format!("Finding people failed: {e}"));
                }
            }
        }
        let mut snapshot_saved = false;
        if !r.cancelled && (r.indexed > 0 || r.new > 0 || r.vanished > 0 || quality_checked > 0 || video_posters > 0) {
            match snapshot::save(&db, &self.paths, &cfg.library_root, bridge) {
                Ok(_) => snapshot_saved = true,
                Err(e) => bridge.message(&format!("Could not save the index copy: {e:#}")),
            }
        }
        Ok(ScanSummary {
            seen: r.seen,
            new_files: r.new,
            changed: r.changed,
            vanished: r.vanished,
            indexed: r.indexed,
            errors: r.errors,
            cancelled: r.cancelled,
            snapshot_saved,
            quality_checked,
            video_posters,
        })
    }

    fn card_contents_of(&self, db: &Db, scan: &CardScan) -> R<CardContents> {
        let root = self.cfg().library_root;
        let statuses = card::classify(db, &root, scan)?;
        let removable = card::removable(scan, &statuses);
        let files = scan
            .files
            .iter()
            .zip(&statuses)
            .enumerate()
            .filter(|(_, (f, _))| !f.removed)
            .map(|(i, (f, st))| CardEntry {
                id: i as u32,
                name: f.name.clone(),
                abs_path: f.path.to_string_lossy().into(),
                is_video: f.kind == pj_photos_core::media::Kind::Video,
                is_raw: f.kind == pj_photos_core::media::Kind::Raw,
                size: f.size as i64,
                taken_at: f.taken_at.map(|t| t.format(pj_photos_core::db::DATE_FMT).to_string()),
                status: match st {
                    card::Status::New => CardStatus::New,
                    card::Status::InLibrary(_) => CardStatus::InLibrary,
                    card::Status::RawWithJpeg => CardStatus::RawWithJpeg,
                    card::Status::Unreadable => CardStatus::Unreadable,
                },
                library_path: match st {
                    card::Status::InLibrary(p) => Some(p.clone()),
                    _ => None,
                },
                error: f.error.clone(),
            })
            .collect();
        Ok(CardContents {
            card: card_info(&scan.root),
            files,
            new_months: card::new_months(scan, &statuses),
            removable_bytes: removable.iter().map(|&i| scan.files[i].size as i64).sum(),
            removable: removable.len() as u64,
            removable_raw: removable.iter().filter(|&&i| statuses[i] == card::Status::RawWithJpeg).count() as u64,
        })
    }

    fn crops(&self) -> PathBuf {
        faces::crops_dir(&self.paths.thumbs_dir())
    }

    /// Find faces in new photos and group them. The caller holds `exclusive()`.
    fn find_people_locked(&self, bridge: &Bridge) -> R<FindPeopleResult> {
        let Some(dir) = faces::model::locate(&self.paths.data_dir) else {
            return Err(PjError::Failed { message: "the face models are missing (run scripts/fetch-models.sh)".into() });
        };
        bridge.phase("Loading face models", None);
        let models = FaceModels::load(&dir)?;
        let db = self.db()?;
        let cfg = self.cfg();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(1).max(2);
        let r = faces::analyze(
            &db,
            &cfg.library_root,
            &models,
            &self.crops(),
            faces::AnalyzeOptions { threads, limit: None },
            &self.cancel,
            bridge,
        )?;
        let c = people::cluster(&db, bridge)?;
        Ok(FindPeopleResult { photos: r.photos, faces: r.faces, joined: c.joined, new_people: c.new_people, cancelled: r.cancelled })
    }

    fn db(&self) -> R<Db> {
        Ok(Db::open(&self.paths.db_file())?)
    }
    fn cfg(&self) -> Config {
        self.config.lock().unwrap().clone()
    }
    fn thumbs(&self) -> ThumbStore {
        ThumbStore::new(self.paths.thumbs_dir(), self.cfg().thumb_size)
    }
    /// One long-running operation at a time (scan/merge/undo).
    fn exclusive(&self) -> R<BusyGuard<'_>> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(PjError::Failed { message: "another operation is already running".into() });
        }
        self.cancel.store(false, Ordering::SeqCst);
        Ok(BusyGuard(&self.busy))
    }
    fn current_groups(&self, db: &Db) -> R<Vec<Group>> {
        let photos = db.photos_for_dupes()?;
        let ignored = db.ignored_dupe_keys()?;
        let thumbs = self.thumbs();
        let mut groups = dupes::find_groups(&photos, &DupeOptions::default(), Some(&thumbs));
        groups.retain(|g| !ignored.contains(&g.key));
        Ok(groups)
    }
}

fn card_info(root: &std::path::Path) -> CardInfo {
    CardInfo {
        path: root.to_string_lossy().into(),
        name: root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string()),
    }
}

fn skipped(v: Vec<(String, String)>) -> Vec<SkippedFile> {
    v.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect()
}

struct BusyGuard<'a>(&'a AtomicBool);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[uniffi::export]
impl Library {
    /// `data_dir`: override for the index location (tests, experiments).
    #[uniffi::constructor]
    pub fn open(data_dir: Option<String>) -> R<Arc<Self>> {
        let paths = AppPaths::resolve(data_dir.as_deref().map(std::path::Path::new))?;
        let config = Config::load(&paths)?;
        // Create/migrate the index up front so errors surface at launch.
        Db::open(&paths.db_file())?;
        Ok(Arc::new(Self {
            paths,
            config: Mutex::new(config),
            cancel: Arc::new(AtomicBool::new(false)),
            busy: AtomicBool::new(false),
            card: Mutex::new(None),
        }))
    }

    pub fn config(&self) -> LibraryConfig {
        let c = self.cfg();
        LibraryConfig {
            library_available: pj_photos_core::scan::library_available(&c.library_root),
            library_root: c.library_root.to_string_lossy().into(),
            data_dir: self.paths.data_dir.to_string_lossy().into(),
            read_threads: c.read_threads as u32,
        }
    }

    pub fn set_library_root(&self, path: String) -> R<()> {
        let mut c = self.config.lock().unwrap();
        c.library_root = PathBuf::from(path);
        c.save(&self.paths)?;
        Ok(())
    }

    pub fn status(&self) -> R<LibraryStatus> {
        let db = self.db()?;
        let s = db.stats()?;
        let pairs = |v: Vec<(String, i64)>| v.into_iter().map(|(label, count)| CountEntry { label, count }).collect();
        let last_job = db.jobs(1)?.into_iter().next().map(|j| JobInfo {
            id: j.id,
            kind: j.kind,
            state: j.state,
            done: j.done,
            total: j.total,
            errors: j.errors,
            started_at: j.started_at,
            finished_at: j.finished_at,
            message: j.message,
        });
        Ok(LibraryStatus {
            total: s.total,
            indexed: s.indexed,
            pending: s.pending,
            errors: s.errors,
            missing: s.missing,
            bytes: s.bytes,
            with_gps: s.with_gps,
            by_kind: pairs(s.by_kind),
            by_date_source: pairs(s.by_date_source),
            last_job,
        })
    }

    /// Index new/changed files, then save the index copy to the library drive.
    /// Blocking; call from a background task. Stop with `cancel()`.
    pub fn scan(&self, retry_errors: bool, listener: Arc<dyn ProgressListener>) -> R<ScanSummary> {
        let _busy = self.exclusive()?;
        self.scan_locked(retry_errors, &Bridge::new(listener))
    }

    /// Everything in the library for the viewer, newest first.
    pub fn library_items(&self) -> R<Vec<MediaItem>> {
        let db = self.db()?;
        Ok(self.media(browse::items(&db)?))
    }

    /// Recently Deleted, most recently deleted first.
    pub fn deleted_items(&self) -> R<Vec<MediaItem>> {
        let db = self.db()?;
        Ok(self.media(browse::deleted(&db)?))
    }

    /// Move these photos to Recently Deleted (`_deleted/<run>/`; restorable).
    pub fn delete_photos(&self, ids: Vec<i64>, listener: Arc<dyn ProgressListener>) -> R<MergeResult> {
        let _busy = self.exclusive()?;
        let db = self.db()?;
        let moves = actions::plan_delete(&db, &ids)?;
        let r = actions::apply_for(&db, &self.cfg().library_root, &moves, actions::Purpose::Deleted, &Bridge::new(listener))?;
        Ok(MergeResult {
            run_id: r.run_id,
            moved: r.moved,
            bytes: r.bytes,
            skipped: r.skipped.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect(),
        })
    }

    /// Put these moved photos back where they were.
    pub fn restore_photos(&self, ids: Vec<i64>, listener: Arc<dyn ProgressListener>) -> R<UndoResult> {
        let _busy = self.exclusive()?;
        let r = actions::restore(&self.db()?, &self.cfg().library_root, &ids, &Bridge::new(listener))?;
        Ok(UndoResult { restored: r.restored, skipped: r.skipped.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect() })
    }

    /// Empty Recently Deleted: its photos go to the system Trash.
    pub fn empty_deleted(&self, listener: Arc<dyn ProgressListener>) -> R<PurgeResult> {
        let _busy = self.exclusive()?;
        let r = actions::empty_deleted(&self.db()?, &self.cfg().library_root, &Bridge::new(listener))?;
        Ok(PurgeResult {
            runs: r.runs,
            files: r.files,
            bytes: r.bytes,
            failed: r.failed.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect(),
        })
    }

    // ----- albums, memories, places -----

    pub fn albums(&self) -> R<Vec<Album>> {
        Ok(albums::list(&self.db()?)?
            .into_iter()
            .map(|a| Album { id: a.id, name: a.name, created_at: a.created_at, photo_ids: a.photo_ids })
            .collect())
    }

    pub fn create_album(&self, name: String, photo_ids: Vec<i64>) -> R<i64> {
        Ok(albums::create(&self.db()?, &self.cfg().library_root, &name, &photo_ids)?)
    }

    pub fn rename_album(&self, id: i64, name: String) -> R<()> {
        Ok(albums::rename(&self.db()?, &self.cfg().library_root, id, &name)?)
    }

    /// The album only; its photos stay in the library.
    pub fn delete_album(&self, id: i64) -> R<()> {
        Ok(albums::delete(&self.db()?, &self.cfg().library_root, id)?)
    }

    pub fn add_to_album(&self, id: i64, photo_ids: Vec<i64>) -> R<u64> {
        Ok(albums::add(&self.db()?, &self.cfg().library_root, id, &photo_ids)?)
    }

    pub fn remove_from_album(&self, id: i64, photo_ids: Vec<i64>) -> R<u64> {
        Ok(albums::remove(&self.db()?, &self.cfg().library_root, id, &photo_ids)?)
    }

    /// Look-back collections for today.
    pub fn memories(&self) -> R<Vec<Memory>> {
        let today = chrono::Local::now().date_naive();
        Ok(memories::memories(&self.db()?, today)?
            .into_iter()
            .map(|m| Memory { key: m.key, title: m.title, subtitle: m.subtitle, photo_ids: m.photo_ids })
            .collect())
    }

    /// Photos with GPS grouped by nearest town (named offline).
    pub fn places(&self) -> R<Vec<PlaceGroup>> {
        Ok(places::groups(&self.db()?)?
            .into_iter()
            .map(|g| PlaceGroup {
                name: g.place.name,
                region: g.place.region,
                country: g.place.country,
                lat: g.lat,
                lon: g.lon,
                photo_ids: g.photo_ids,
                estimated: g.estimated as u32,
            })
            .collect())
    }

    /// Read locations of older videos (once) and recompute estimated places.
    /// Never changes a photo's own GPS.
    pub fn update_places(&self) -> R<PlacesUpdate> {
        let db = self.db()?;
        let videos = video::recover_locations(&db, &self.cfg().library_root, &NoProgress)?;
        let e = places::estimate(&db)?;
        Ok(PlacesUpdate { videos, nearby: e.nearby, by_folder: e.folder })
    }

    /// "Were the photos in this folder taken in …?"
    pub fn place_suggestions(&self) -> R<Vec<PlaceSuggestion>> {
        Ok(places::suggestions(&self.db()?)?
            .into_iter()
            .map(|s| PlaceSuggestion {
                reason: match s.reason {
                    places::Reason::FolderName => "The folder is named after it".to_string(),
                    places::Reason::MostPhotos(n) => format!("{n} photos in this folder were taken there"),
                },
                folder: s.folder,
                unplaced: s.unplaced as u32,
                place: PlaceChoice { name: s.place.name, region: s.place.region, country: s.place.country, lat: s.lat, lon: s.lon },
            })
            .collect())
    }

    /// The photos in `folder` were taken at `place` (or, with nil, don't ask again).
    pub fn set_folder_place(&self, folder: String, place: Option<PlaceChoice>) -> R<PlacesUpdate> {
        let e = places::set_folder_place(&self.db()?, &folder, place.as_ref().map(found).as_ref())?;
        Ok(PlacesUpdate { videos: 0, nearby: e.nearby, by_folder: e.folder })
    }

    pub fn clear_folder_place(&self, folder: String) -> R<()> {
        places::clear_folder_place(&self.db()?, &folder)?;
        Ok(())
    }

    pub fn folder_place(&self, folder: String) -> R<Option<PlaceChoice>> {
        Ok(places::folder_place(&self.db()?, &folder)?.map(choice))
    }

    /// Folders with photos that have no place, biggest first.
    pub fn unplaced_folders(&self) -> R<Vec<FolderPlaces>> {
        Ok(places::unplaced_folders(&self.db()?)?
            .into_iter()
            .map(|(folder, u, t)| FolderPlaces { folder, unplaced: u as u32, total: t as u32 })
            .collect())
    }

    /// Towns by name (offline), the library's countries first.
    pub fn search_places(&self, query: String) -> R<Vec<PlaceChoice>> {
        let prefer = places::home_countries(&self.db()?)?;
        Ok(places::search(&query, &prefer, 30).into_iter().map(choice).collect())
    }

    // ----- people -----

    pub fn people_status(&self) -> R<PeopleStatus> {
        let db = self.db()?;
        let (scanned, faces_n) = people::stats(&db)?;
        Ok(PeopleStatus {
            models_found: faces::model::locate(&self.paths.data_dir).is_some(),
            photos_scanned: scanned,
            photos_pending: faces::pending_count(&db)?,
            faces: faces_n,
        })
    }

    /// Find faces in photos not looked at yet, then group them. Long; resumable.
    pub fn find_people(&self, listener: Arc<dyn ProgressListener>) -> R<FindPeopleResult> {
        let _busy = self.exclusive()?;
        self.find_people_locked(&Bridge::new(listener))
    }

    /// Named people first, then unnamed groups (biggest first). Includes hidden ones.
    pub fn people(&self) -> R<Vec<Person>> {
        let crops = self.crops();
        Ok(people::list(&self.db()?)?
            .into_iter()
            .map(|p| Person {
                id: p.id,
                name: p.name,
                hidden: p.hidden,
                faces: p.faces,
                photo_ids: p.photo_ids,
                picture: p.cover.map(|c| crops.join(c).to_string_lossy().into()),
            })
            .collect())
    }

    pub fn face_questions(&self, limit: u32) -> R<Vec<FaceQuestion>> {
        let db = self.db()?;
        let crops = self.crops();
        let pic = |c: &str| crops.join(c).to_string_lossy().into_owned();
        let list = people::list(&db)?;
        let by_id: std::collections::HashMap<i64, &people::Person> = list.iter().map(|p| (p.id, p)).collect();
        let mut out = Vec::new();
        for q in people::questions(&db, limit as usize)? {
            match q {
                people::Question::Same { a, b, similarity } => {
                    let (Some(pa), Some(pb)) = (by_id.get(&a), by_id.get(&b)) else { continue };
                    let (Some(ca), Some(cb)) = (&pa.cover, &pb.cover) else { continue };
                    out.push(FaceQuestion {
                        kind: QuestionKind::SamePerson,
                        unknown_person: Some(a),
                        face_id: None,
                        unknown_picture: pic(ca),
                        photo_id: None,
                        known_person: b,
                        known_name: pb.name.clone(),
                        known_picture: pic(cb),
                        similarity,
                    });
                }
                people::Question::IsPerson { face, person, similarity } => {
                    let (Some(f), Some(p)) = (people::face(&db, face)?, by_id.get(&person)) else { continue };
                    let Some(cp) = &p.cover else { continue };
                    out.push(FaceQuestion {
                        kind: QuestionKind::IsPerson,
                        unknown_person: None,
                        face_id: Some(face),
                        unknown_picture: pic(&f.crop),
                        photo_id: Some(f.photo_id),
                        known_person: person,
                        known_name: p.name.clone(),
                        known_picture: pic(cp),
                        similarity,
                    });
                }
            }
        }
        Ok(out)
    }

    /// Returns the person that remains.
    pub fn answer_same_person(&self, a: i64, b: i64, same: bool) -> R<i64> {
        Ok(people::answer_same(&self.db()?, a, b, same)?)
    }

    pub fn answer_is_person(&self, face_id: i64, person: i64, yes: bool) -> R<()> {
        Ok(people::answer_face(&self.db()?, face_id, person, yes)?)
    }

    /// Name someone. A name already in use means the same person: they're merged.
    /// Returns the person that has the name.
    pub fn name_person(&self, id: i64, name: String) -> R<i64> {
        Ok(people::set_name(&self.db()?, id, &name)?)
    }

    pub fn hide_person(&self, id: i64, hidden: bool) -> R<()> {
        Ok(people::set_hidden(&self.db()?, id, hidden)?)
    }

    /// "Not this person" in these photos.
    pub fn remove_from_person(&self, person: i64, photo_ids: Vec<i64>) -> R<u64> {
        Ok(people::remove_photos(&self.db()?, person, &photo_ids)?)
    }

    // ----- camera cards -----

    /// Mounted volumes with a DCIM folder. Cheap: poll it every few seconds.
    pub fn cards(&self) -> Vec<CardInfo> {
        card::find_cards().iter().map(|c| card_info(&c.root)).collect()
    }

    /// Read every file on the card (hash + date) and compare with the library.
    pub fn read_card(&self, path: String, listener: Arc<dyn ProgressListener>) -> R<CardContents> {
        let _busy = self.exclusive()?;
        let scan = card::read_card(std::path::Path::new(&path), 4, &self.cancel, &Bridge::new(listener))?;
        let contents = self.card_contents_of(&self.db()?, &scan)?;
        *self.card.lock().unwrap() = Some(scan);
        Ok(contents)
    }

    /// The card read last, re-compared with the library (no card reads).
    /// `None` when nothing was read or the card is gone.
    pub fn card_contents(&self) -> R<Option<CardContents>> {
        let scan = self.card.lock().unwrap().clone();
        match scan {
            Some(s) if s.root.join("DCIM").is_dir() => Ok(Some(self.card_contents_of(&self.db()?, &s)?)),
            _ => Ok(None),
        }
    }

    /// Copy these card files into the library, then index them.
    /// `folder`: a folder name, or empty for one `YYYY-MM` folder per month.
    pub fn import_card(&self, ids: Vec<u32>, folder: String, listener: Arc<dyn ProgressListener>) -> R<ImportResult> {
        let _busy = self.exclusive()?;
        let scan = self.card.lock().unwrap().clone().ok_or_else(|| PjError::Failed { message: "read the card first".into() })?;
        let bridge = Bridge::new(listener);
        let target = if folder.trim().is_empty() { card::Folder::ByMonth } else { card::Folder::One(folder) };
        let picks: Vec<usize> = ids.into_iter().map(|i| i as usize).collect();
        let r = card::import(&self.db()?, &self.cfg().library_root, &scan, &picks, &target, &self.cancel, &bridge)?;
        let mut index_errors = 0;
        if r.imported > 0 {
            // Index even if the copy was stopped part-way: what's copied is in the library.
            self.cancel.store(false, Ordering::SeqCst);
            index_errors = self.scan_locked(false, &bridge)?.errors;
        }
        Ok(ImportResult {
            imported: r.imported,
            bytes: r.bytes as i64,
            already: r.already,
            folders: r.folders,
            failed: skipped(r.failed),
            cancelled: r.cancelled,
            index_errors,
        })
    }

    /// Delete from the card every file whose content is verified in the
    /// library (and RAWs whose JPEG is). Everything else stays.
    pub fn clear_card(&self, listener: Arc<dyn ProgressListener>) -> R<ClearResult> {
        let _busy = self.exclusive()?;
        let mut guard = self.card.lock().unwrap();
        let scan = guard.as_mut().ok_or_else(|| PjError::Failed { message: "read the card first".into() })?;
        let r = card::clear(&self.db()?, &self.cfg().library_root, scan, &Bridge::new(listener))?;
        Ok(ClearResult { removed: r.removed, bytes: r.bytes as i64, failed: skipped(r.failed) })
    }

    /// Ask the running operation to stop soon (work done so far is kept).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn duplicate_groups(&self) -> R<Vec<DuplicateGroup>> {
        let db = self.db()?;
        let root = self.cfg().library_root;
        let thumbs = self.thumbs();
        Ok(self
            .current_groups(&db)?
            .into_iter()
            .map(|g| DuplicateGroup {
                key: g.key.clone(),
                kind: g.kind.into(),
                reason: g.reason.clone(),
                suggested_keeper: g.keeper,
                auto_applicable: g.kind.auto_applicable(),
                extra_bytes: g.extra_bytes(),
                members: g
                    .members
                    .iter()
                    .map(|m| DuplicateMember {
                        id: m.id,
                        abs_path: root.join(&m.rel_path).to_string_lossy().into(),
                        thumb_path: thumbs.exists(&m.hash).then(|| thumbs.path_for(&m.hash).to_string_lossy().into()),
                        rel_path: m.rel_path.clone(),
                        kind: m.kind.clone(),
                        size: m.size,
                        width: m.width,
                        height: m.height,
                        taken_at: m.taken_at.clone(),
                        camera: m.camera_model.clone().or_else(|| m.camera_make.clone()),
                    })
                    .collect(),
            })
            .collect())
    }

    /// Apply the user's decisions in one run (one undo step).
    pub fn merge(&self, decisions: Vec<MergeDecision>, listener: Arc<dyn ProgressListener>) -> R<MergeResult> {
        let _busy = self.exclusive()?;
        let db = self.db()?;
        let groups = self.current_groups(&db)?;
        let mut moves = Vec::new();
        for d in &decisions {
            let Some(g) = groups.iter().find(|g| g.key == d.group_key) else {
                return Err(PjError::Failed { message: "a duplicate group changed since it was shown; refresh and try again".into() });
            };
            let ids: HashSet<i64> = g.members.iter().map(|m| m.id).collect();
            if !ids.contains(&d.keeper_id) || d.remove_ids.contains(&d.keeper_id) || !d.remove_ids.iter().all(|i| ids.contains(i)) {
                return Err(PjError::Failed { message: format!("invalid selection for group {}", d.group_key) });
            }
            for m in g.members.iter().filter(|m| d.remove_ids.contains(&m.id)) {
                moves.push(actions::Move {
                    photo_id: m.id,
                    keeper_id: Some(d.keeper_id),
                    kind: g.kind.as_str().into(),
                    rel_path: m.rel_path.clone(),
                    size: m.size,
                });
            }
        }
        let r = actions::apply(&db, &self.cfg().library_root, &moves, &Bridge::new(listener))?;
        Ok(MergeResult {
            run_id: r.run_id,
            moved: r.moved,
            bytes: r.bytes,
            skipped: r.skipped.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect(),
        })
    }

    /// "These are not duplicates": hide the group from now on.
    pub fn ignore_group(&self, key: String) -> R<()> {
        self.db()?.ignore_dupe(&key)?;
        Ok(())
    }

    pub fn merge_runs(&self) -> R<Vec<MergeRun>> {
        Ok(actions::runs(&self.db()?)?
            .into_iter()
            .map(|r| MergeRun {
                purpose: r.purpose.into(),
                folder: r.folder,
                id: r.id,
                created_at: r.created_at,
                moved: r.moved,
                bytes: r.bytes,
                undone_at: r.undone_at,
            })
            .collect())
    }

    pub fn undo_merge(&self, run_id: String, listener: Arc<dyn ProgressListener>) -> R<UndoResult> {
        let _busy = self.exclusive()?;
        let r = actions::undo(&self.db()?, &self.cfg().library_root, &run_id, &Bridge::new(listener))?;
        Ok(UndoResult { restored: r.restored, skipped: r.skipped.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect() })
    }

    /// "Delete everything": send all run folders to the system Trash and
    /// clear the history (no undo afterwards).
    pub fn purge_history(&self, listener: Arc<dyn ProgressListener>) -> R<PurgeResult> {
        let _busy = self.exclusive()?;
        let r = actions::purge(&self.db()?, &self.cfg().library_root, &Bridge::new(listener))?;
        Ok(PurgeResult {
            runs: r.runs,
            files: r.files,
            bytes: r.bytes,
            failed: r.failed.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect(),
        })
    }

    /// Check quality of photos not checked yet (normally done by `scan`).
    pub fn analyze_quality(&self, listener: Arc<dyn ProgressListener>) -> R<u64> {
        let _busy = self.exclusive()?;
        let db = self.db()?;
        Ok(quality::analyze(&db, &self.thumbs(), &self.cancel, &Bridge::new(listener))?.analyzed)
    }

    /// Photos suggested for cleanup (blurry, QR codes, screenshots, ads…).
    pub fn cleanup_items(&self) -> R<Vec<CleanupItem>> {
        let db = self.db()?;
        let root = self.cfg().library_root;
        let thumbs = self.thumbs();
        Ok(quality::suggestions(&db)?
            .into_iter()
            .map(|s| CleanupItem {
                id: s.id,
                category: s.verdict.kind.into(),
                reason: s.verdict.reason,
                confidence: s.verdict.confidence,
                abs_path: root.join(&s.rel_path).to_string_lossy().into(),
                thumb_path: thumbs.exists(&s.hash).then(|| thumbs.path_for(&s.hash).to_string_lossy().into()),
                rel_path: s.rel_path,
                kind: s.kind,
                size: s.size,
                width: s.width,
                height: s.height,
                taken_at: s.taken_at,
                camera: s.camera,
            })
            .collect())
    }

    /// Move these suggested photos to `_cleanup/<run>/` (one undo step).
    pub fn move_to_cleanup(&self, ids: Vec<i64>, listener: Arc<dyn ProgressListener>) -> R<MergeResult> {
        let _busy = self.exclusive()?;
        let db = self.db()?;
        let wanted: HashSet<i64> = ids.into_iter().collect();
        let all = quality::suggestions(&db)?;
        let chosen: Vec<&quality::Suggestion> = all.iter().filter(|s| wanted.contains(&s.id)).collect();
        if chosen.len() != wanted.len() {
            return Err(PjError::Failed { message: "some photos are no longer suggested; refresh and try again".into() });
        }
        let r =
            actions::apply_for(&db, &self.cfg().library_root, &quality::plan(&chosen), actions::Purpose::Cleanup, &Bridge::new(listener))?;
        Ok(MergeResult {
            run_id: r.run_id,
            moved: r.moved,
            bytes: r.bytes,
            skipped: r.skipped.into_iter().map(|(path, reason)| SkippedFile { path, reason }).collect(),
        })
    }

    /// "Keep these": never suggest them for cleanup again.
    pub fn keep_photos(&self, ids: Vec<i64>) -> R<()> {
        let db = self.db()?;
        let wanted: HashSet<i64> = ids.into_iter().collect();
        let hashes: Vec<String> = quality::suggestions(&db)?.into_iter().filter(|s| wanted.contains(&s.id)).map(|s| s.hash).collect();
        quality::keep(&db, &hashes)?;
        Ok(())
    }
}
