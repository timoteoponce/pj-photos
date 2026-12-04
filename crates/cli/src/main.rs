use anyhow::Result;
use clap::{Parser, Subcommand};
use indicatif::{HumanBytes, ProgressBar, ProgressStyle};
use pj_photos_core::actions;
use pj_photos_core::card;
use pj_photos_core::dupes::{self, DupKind, DupeOptions, Group};
use pj_photos_core::quality::{self, JunkKind, Suggestion};
use pj_photos_core::scan::{ScanOptions, Scanner};
use pj_photos_core::thumbs::ThumbStore;
use pj_photos_core::{snapshot, video};
use pj_photos_core::{AppPaths, Config, Db, Progress};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Parser)]
#[command(name = "pj-photos", version, about = "Personal photo library manager")]
struct Cli {
    /// Where the index, thumbnails and config live (default: platform app-data dir;
    /// also settable via PJ_PHOTOS_DATA_DIR).
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Use this library folder instead of the configured one (not saved).
    #[arg(long, global = true)]
    library: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show or change settings.
    Config {
        /// Save this folder as the library root.
        #[arg(long)]
        set_library: Option<PathBuf>,
        /// Files read in parallel (keep small for pCloud; 4–8 is a good range).
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Index the library. Resumable: Ctrl-C any time and run again to continue.
    Scan {
        /// Re-try files that failed before.
        #[arg(long)]
        retry_errors: bool,
        /// Index at most N files this run.
        #[arg(long)]
        limit: Option<usize>,
        /// Only list folders and register files; don't read their contents.
        #[arg(long)]
        walk_only: bool,
        /// Keep the computer from sleeping while scanning (for overnight runs).
        #[arg(long)]
        keep_awake: bool,
        /// Don't save the index copy to the library drive afterwards.
        #[arg(long)]
        no_snapshot: bool,
    },
    /// Save a copy of the index + thumbnails to the library drive (`.pj-photos/`).
    Snapshot,
    /// Seed this machine's index from the copy on the library drive.
    Restore,
    /// Find duplicates (read-only report).
    Dupes {
        /// Only these kinds: exact, raw_jpeg, reshare, burst (comma-separated).
        #[arg(long, value_delimiter = ',')]
        kind: Vec<String>,
        /// List every group, not just the summary and a few examples.
        #[arg(long)]
        all: bool,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Move extra copies to `_duplicates/<run>/` (dry run unless --yes). Undoable.
    Merge {
        /// Kinds to merge (default: exact,raw_jpeg,reshare). Bursts need review in the app.
        #[arg(long, value_delimiter = ',')]
        kind: Vec<String>,
        /// Actually move files. Without it, only shows what would happen.
        #[arg(long)]
        yes: bool,
    },
    /// Find blurry photos and junk: QR codes, screenshots, ads/flyers/memes,
    /// accidental black frames, tiny images. A report unless --move is given.
    Cleanup {
        /// Only these kinds: qr_code, screenshot, graphic, accidental, tiny, blurry.
        #[arg(long, value_delimiter = ',')]
        kind: Vec<String>,
        /// List every photo, not just a few per kind.
        #[arg(long)]
        all: bool,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
        /// Move the matching photos to `_cleanup/<run>/` (requires --kind; dry run unless --yes). Undoable.
        #[arg(long = "move")]
        move_files: bool,
        #[arg(long)]
        yes: bool,
    },
    /// List past merge and cleanup runs.
    Runs,
    /// Put back every file moved by a merge run.
    Undo { run_id: String },
    /// Send every _duplicates/ and _cleanup/ run folder to the system Trash and
    /// clear the history. Those runs can no longer be undone.
    Purge {
        /// Actually do it (otherwise only show what would happen).
        #[arg(long)]
        yes: bool,
    },
    /// Read connected camera cards and show what's new (read-only; import
    /// from the app).
    Card,
    /// Find faces and group them into people.
    People {
        /// Only scan this many photos (newest first) this time.
        #[arg(long)]
        limit: Option<usize>,
        /// Folder with the face models (default: found automatically).
        #[arg(long)]
        models: Option<PathBuf>,
    },
    /// Look-back collections for today (read-only).
    Memories,
    /// Photos with a place, grouped by nearest town (offline). Also reads
    /// older videos' locations once and refreshes estimated places (database
    /// only; photo files and their own GPS are never changed).
    Places {
        /// Also list folder suggestions.
        #[arg(long)]
        suggest: bool,
    },
    /// Summary of the index and recent jobs.
    Status {
        /// Also list files that failed to index.
        #[arg(long)]
        errors: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = AppPaths::resolve(cli.data_dir.as_deref())?;
    let mut config = Config::load(&paths)?;
    if let Some(lib) = &cli.library {
        config.library_root = lib.clone();
    }

    match cli.cmd {
        Cmd::Config { set_library, threads } => {
            let mut saved = Config::load(&paths)?;
            let mut dirty = false;
            if let Some(l) = set_library {
                saved.library_root = l;
                dirty = true;
            }
            if let Some(t) = threads {
                saved.read_threads = t.max(1);
                dirty = true;
            }
            if dirty {
                saved.save(&paths)?;
                println!("Saved {}", paths.config_file().display());
            }
            println!("config file : {}", paths.config_file().display());
            println!("data dir    : {}", paths.data_dir.display());
            println!("library     : {}", saved.library_root.display());
            println!("threads     : {}", saved.read_threads);
            println!("excluded    : {}", saved.exclude_dirs.join(", "));
        }
        Cmd::Scan { retry_errors, limit, walk_only, keep_awake, no_snapshot } => {
            if snapshot::can_restore(&paths, &config.library_root) {
                println!("No local index yet, but the library has a saved copy — restoring it first.");
                let n = snapshot::restore(&paths, &config.library_root, &TermProgress::default())?;
                println!("Restored index and {n} thumbnails.");
            }
            let db = Db::open(&paths.db_file())?;
            let cancel = Arc::new(AtomicBool::new(false));
            {
                let cancel = cancel.clone();
                ctrlc::set_handler(move || {
                    if cancel.swap(true, Ordering::SeqCst) {
                        std::process::exit(130);
                    }
                    eprintln!("\nStopping after files in progress… (Ctrl-C again to quit now)");
                })?;
            }
            let _awake = if keep_awake {
                Some(
                    keepawake::Builder::default()
                        .idle(true)
                        .reason("Indexing photo library")
                        .app_name("pj-photos")
                        .app_reverse_domain("io.github.pj-photos")
                        .create()?,
                )
            } else {
                None
            };
            println!("Library: {}", config.library_root.display());
            let scanner = Scanner {
                db: &db,
                config: &config,
                thumbs: ThumbStore::new(paths.thumbs_dir(), config.thumb_size),
                cancel: cancel.clone(),
            };
            let bar = TermProgress::default();
            let r = scanner.run(&ScanOptions { retry_errors, limit, walk_only }, &bar)?;
            println!("{} files found · {} new · {} changed · {} gone · {} back", r.seen, r.new, r.changed, r.vanished, r.reappeared);
            println!("{} indexed · {} errors", r.indexed, r.errors);
            if r.cancelled {
                println!("Interrupted — run `pj-photos scan` again to continue where it stopped.");
            }
            if r.errors > 0 {
                println!("See failures with `pj-photos status --errors`.");
            }
            if !walk_only && !r.cancelled {
                let thumbs = ThumbStore::new(paths.thumbs_dir(), config.thumb_size);
                let v = video::backfill(
                    &db,
                    &config.library_root,
                    &thumbs,
                    &video::SystemPosters,
                    config.thumb_size,
                    &cancel,
                    &TermProgress::default(),
                )?;
                if v.done + v.failed > 0 {
                    println!("Video thumbnails: {} made, {} failed.", v.done, v.failed);
                }
                let q = quality::analyze(&db, &thumbs, &cancel, &TermProgress::default())?;
                if q.analyzed > 0 {
                    let n = quality::suggestions(&db)?.len();
                    println!("Quality checked for {} photos · {n} cleanup suggestions (see `pj-photos cleanup`).", q.analyzed);
                }
            }
            if !no_snapshot && !walk_only && !r.cancelled && (r.indexed > 0 || r.vanished > 0 || r.new > 0) {
                match snapshot::save(&db, &paths, &config.library_root, &TermProgress::default()) {
                    Ok(s) => println!("Index copy saved to the library ({}, {} new thumbnails).", HumanBytes(s.db_bytes), s.thumbs_copied),
                    Err(e) => println!("Could not save index copy to the library (will retry next scan): {e:#}"),
                }
            }
        }
        Cmd::Snapshot => {
            let db = Db::open(&paths.db_file())?;
            let s = snapshot::save(&db, &paths, &config.library_root, &TermProgress::default())?;
            println!(
                "Saved {} index + {} new thumbnails to {}",
                HumanBytes(s.db_bytes),
                s.thumbs_copied,
                snapshot::snapshot_dir(&config.library_root).display()
            );
        }
        Cmd::Restore => {
            let n = snapshot::restore(&paths, &config.library_root, &TermProgress::default())?;
            println!("Restored index and {n} thumbnails into {}", paths.data_dir.display());
        }
        Cmd::Dupes { kind, all, json } => {
            let db = Db::open(&paths.db_file())?;
            let kinds: Vec<DupKind> =
                kind.iter().map(|k| DupKind::parse(k).ok_or_else(|| anyhow::anyhow!("unknown kind {k:?}"))).collect::<Result<_>>()?;
            let photos = db.photos_for_dupes()?;
            let thumbs = ThumbStore::new(paths.thumbs_dir(), config.thumb_size);
            let ignored = db.ignored_dupe_keys()?;
            let mut groups = dupes::find_groups(&photos, &DupeOptions::default(), Some(&thumbs));
            groups.retain(|g| (kinds.is_empty() || kinds.contains(&g.kind)) && !ignored.contains(&g.key));
            if json {
                println!("{}", serde_json::to_string_pretty(&groups)?);
                return Ok(());
            }
            print_dupes(&groups, photos.len(), all);
        }
        Cmd::Merge { kind, yes } => {
            let db = Db::open(&paths.db_file())?;
            let kinds: Vec<DupKind> = if kind.is_empty() {
                vec![DupKind::Exact, DupKind::RawJpeg, DupKind::Reshare]
            } else {
                kind.iter().map(|k| DupKind::parse(k).ok_or_else(|| anyhow::anyhow!("unknown kind {k:?}"))).collect::<Result<_>>()?
            };
            if let Some(k) = kinds.iter().find(|k| !k.auto_applicable()) {
                anyhow::bail!("{} groups are different photos; pick which to keep in the review screen", k.as_str());
            }
            let ignored = db.ignored_dupe_keys()?;
            let photos = db.photos_for_dupes()?;
            let mut groups = dupes::find_groups(&photos, &DupeOptions::default(), None);
            groups.retain(|g| kinds.contains(&g.kind) && !ignored.contains(&g.key));
            let moves = actions::plan(&groups);
            let bytes: i64 = moves.iter().map(|m| m.size).sum();
            if !yes {
                print_dupes(&groups, photos.len(), true);
                println!(
                    "Dry run: would move {} files ({}) to {}/_duplicates/<run>/. Re-run with --yes to do it.",
                    moves.len(),
                    HumanBytes(bytes as u64),
                    config.library_root.display()
                );
                return Ok(());
            }
            let r = actions::apply(&db, &config.library_root, &moves, &TermProgress::default())?;
            println!("Run {}: moved {} files ({}).", r.run_id, r.moved, HumanBytes(r.bytes as u64));
            for (p, why) in &r.skipped {
                println!("  skipped {p}: {why}");
            }
            if r.moved > 0 {
                println!("Undo with: pj-photos undo {}", r.run_id);
            }
        }
        Cmd::Cleanup { kind, all, json, move_files, yes } => {
            let db = Db::open(&paths.db_file())?;
            let kinds: Vec<JunkKind> =
                kind.iter().map(|k| JunkKind::parse(k).ok_or_else(|| anyhow::anyhow!("unknown kind {k:?}"))).collect::<Result<_>>()?;
            let thumbs = ThumbStore::new(paths.thumbs_dir(), config.thumb_size);
            quality::analyze(&db, &thumbs, &AtomicBool::new(false), &TermProgress::default())?;
            let mut items = quality::suggestions(&db)?;
            items.retain(|s| kinds.is_empty() || kinds.contains(&s.verdict.kind));
            if json {
                println!("{}", serde_json::to_string_pretty(&items)?);
                return Ok(());
            }
            print_cleanup(&items, all || move_files);
            if move_files {
                if kinds.is_empty() {
                    anyhow::bail!("choose what to move with --kind (e.g. --kind qr_code,screenshot); review the rest in the app");
                }
                let refs: Vec<&Suggestion> = items.iter().collect();
                let moves = quality::plan(&refs);
                let bytes: i64 = moves.iter().map(|m| m.size).sum();
                if !yes {
                    println!(
                        "Dry run: would move {} photos ({}) to {}/_cleanup/<run>/. Re-run with --yes to do it.",
                        moves.len(),
                        HumanBytes(bytes as u64),
                        config.library_root.display()
                    );
                    return Ok(());
                }
                let r = actions::apply_for(&db, &config.library_root, &moves, actions::Purpose::Cleanup, &TermProgress::default())?;
                println!("Run {}: moved {} photos ({}) to _cleanup/{}.", r.run_id, r.moved, HumanBytes(r.bytes as u64), r.run_id);
                for (p, why) in &r.skipped {
                    println!("  skipped {p}: {why}");
                }
                if r.moved > 0 {
                    println!("Undo with: pj-photos undo {}", r.run_id);
                }
            }
        }
        Cmd::Runs => {
            let db = Db::open(&paths.db_file())?;
            for r in actions::runs(&db)? {
                let state = r.undone_at.map(|u| format!("undone {u}")).unwrap_or_else(|| format!("in {}", r.folder));
                println!("{}  {:<10} {} files  {}  {state}", r.id, r.purpose.as_str(), r.moved, HumanBytes(r.bytes as u64));
            }
        }
        Cmd::Undo { run_id } => {
            let db = Db::open(&paths.db_file())?;
            let r = actions::undo(&db, &config.library_root, &run_id, &TermProgress::default())?;
            println!("Restored {} files.", r.restored);
            for (p, why) in &r.skipped {
                println!("  could not restore {p}: {why}");
            }
        }
        Cmd::Purge { yes } => {
            let db = Db::open(&paths.db_file())?;
            let runs = actions::runs(&db)?;
            let live: Vec<_> = runs.iter().filter(|r| r.undone_at.is_none()).collect();
            let (files, bytes) = live.iter().fold((0, 0), |(f, b), r| (f + r.moved, b + r.bytes));
            if !yes {
                println!(
                    "{} runs in history; {} hold {files} moved files ({}) that would go to the Trash.",
                    runs.len(),
                    live.len(),
                    HumanBytes(bytes as u64)
                );
                println!("Run again with --yes to do it.");
                return Ok(());
            }
            let r = actions::purge(&db, &config.library_root, &TermProgress::default())?;
            println!("Cleared {} runs; {} files ({}) moved to the Trash.", r.runs, r.files, HumanBytes(r.bytes as u64));
            for (f, why) in &r.failed {
                println!("  kept {f}: {why}");
            }
        }
        Cmd::Card => {
            let cards = card::find_cards();
            if cards.is_empty() {
                println!("No camera card (a volume with a DCIM folder) is mounted.");
            }
            let db = Db::open(&paths.db_file())?;
            for c in cards {
                println!("{} ({})", c.name, c.root.display());
                let scan = card::read_card(&c.root, 4, &AtomicBool::new(false), &TermProgress::default())?;
                let st = card::classify(&db, &config.library_root, &scan)?;
                let count = |want: fn(&card::Status) -> bool| st.iter().filter(|s| want(s)).count();
                println!("  new             : {}", count(|s| *s == card::Status::New));
                println!("  in library      : {}", count(|s| matches!(s, card::Status::InLibrary(_))));
                println!("  RAW with a JPEG : {} (not imported)", count(|s| *s == card::Status::RawWithJpeg));
                println!("  unreadable      : {}", count(|s| *s == card::Status::Unreadable));
                println!("  new by month    : {}", card::new_months(&scan, &st).join(", "));
                let rem = card::removable(&scan, &st);
                let bytes: u64 = rem.iter().map(|&i| scan.files[i].size).sum();
                println!("  removable now   : {} files ({})", rem.len(), HumanBytes(bytes));
            }
        }
        Cmd::People { limit, models } => {
            use pj_photos_core::faces::{self, model, people};
            let dir = models
                .or_else(|| model::locate(&paths.data_dir))
                .ok_or_else(|| anyhow::anyhow!("face models not found; run scripts/fetch-models.sh and pass --models <dir>"))?;
            let m = model::FaceModels::load(&dir)?;
            let db = Db::open(&paths.db_file())?;
            let crops = faces::crops_dir(&paths.thumbs_dir());
            let cancel = AtomicBool::new(false);
            let t = std::time::Instant::now();
            let r = faces::analyze(
                &db,
                &config.library_root,
                &m,
                &crops,
                faces::AnalyzeOptions { threads: config.read_threads.max(4), limit },
                &cancel,
                &TermProgress::default(),
            )?;
            println!("{} photos scanned, {} faces, {} failed in {:.0?}", r.photos, r.faces, r.failed, t.elapsed());
            let c = people::cluster(&db, &TermProgress::default())?;
            println!("{} faces joined people, {} new groups", c.joined, c.new_people);
            for p in people::list(&db)?.iter().take(25) {
                println!("{:>5} faces {:>5} photos  {}", p.faces, p.photo_ids.len(), p.name.as_deref().unwrap_or("(unnamed)"));
            }
            println!("questions: {:?}", people::questions(&db, 10)?);
        }
        Cmd::Memories => {
            let db = Db::open(&paths.db_file())?;
            for m in pj_photos_core::memories::memories(&db, chrono::Local::now().date_naive())? {
                println!("{:<28} {}", m.title, m.subtitle);
            }
        }
        Cmd::Places { suggest } => {
            use pj_photos_core::places;
            let db = Db::open(&paths.db_file())?;
            let videos = pj_photos_core::video::recover_locations(&db, &config.library_root, &pj_photos_core::NoProgress)?;
            let e = places::estimate(&db)?;
            println!("videos located: {videos} · estimated: {} nearby in time, {} by folder\n", e.nearby, e.folder);
            for g in places::groups(&db)? {
                println!("{:>5} ({:>4} est.)  {}, {}, {}", g.photo_ids.len(), g.estimated, g.place.name, g.place.region, g.place.country);
            }
            if suggest {
                println!("\nsuggestions:");
                for s in places::suggestions(&db)? {
                    println!(
                        "{:>5}  {:<40} → {}, {}, {}  ({:?})",
                        s.unplaced, s.folder, s.place.name, s.place.region, s.place.country, s.reason
                    );
                }
            }
        }
        Cmd::Status { errors } => {
            let db = Db::open(&paths.db_file())?;
            let s = db.stats()?;
            let pct = if s.total > 0 { s.indexed as f64 * 100.0 / s.total as f64 } else { 0.0 };
            println!("Library : {}", config.library_root.display());
            println!("Files   : {} ({})", s.total, HumanBytes(s.bytes as u64));
            println!("Indexed : {} ({pct:.1}%) · pending {} · errors {} · missing {}", s.indexed, s.pending, s.errors, s.missing);
            println!("Kinds   : {}", fmt_pairs(&s.by_kind));
            println!("Dates   : {}", fmt_pairs(&s.by_date_source));
            println!("With GPS: {}", s.with_gps);
            println!("\nRecent jobs:");
            for j in db.jobs(5)? {
                println!(
                    "  #{:<4} {:<5} {:<11} {}/{} ({} err)  {}  {}",
                    j.id,
                    j.kind,
                    j.state,
                    j.done,
                    j.total,
                    j.errors,
                    j.started_at,
                    j.message.unwrap_or_default()
                );
            }
            if errors {
                println!("\nFailed files:");
                for (p, e) in db.recent_errors(50)? {
                    println!("  {p}\n      {e}");
                }
            }
        }
    }
    Ok(())
}

fn print_dupes(groups: &[Group], analysed: usize, all: bool) {
    println!("Analysed {analysed} indexed photos.\n");
    for kind in [DupKind::Exact, DupKind::RawJpeg, DupKind::Reshare, DupKind::Burst] {
        let gs: Vec<&Group> = groups.iter().filter(|g| g.kind == kind).collect();
        if gs.is_empty() {
            continue;
        }
        let extra: usize = gs.iter().map(|g| g.members.len() - 1).sum();
        let bytes: i64 = gs.iter().map(|g| g.extra_bytes()).sum();
        let note = if kind.auto_applicable() { "" } else { "  (review only)" };
        println!("== {:<9} {} groups · {} extra files · {}{note}", kind.as_str(), gs.len(), extra, HumanBytes(bytes as u64));
        let shown = if all { gs.len() } else { gs.len().min(5) };
        for g in &gs[..shown] {
            println!("   {}", g.reason);
            for m in &g.members {
                let mark = if m.id == g.keeper { "keep" } else { "  - " };
                let dims = match (m.width, m.height) {
                    (Some(w), Some(h)) => format!("{w}x{h}"),
                    _ => "?".into(),
                };
                println!("     {mark} {}  [{dims}, {}]", m.rel_path, HumanBytes(m.size as u64));
            }
        }
        if shown < gs.len() {
            println!("   … {} more (use --all)", gs.len() - shown);
        }
        println!();
    }
    if groups.is_empty() {
        println!("No duplicates found.");
    }
}

fn print_cleanup(items: &[Suggestion], all: bool) {
    if items.is_empty() {
        println!("No cleanup suggestions.");
        return;
    }
    for kind in JunkKind::ALL {
        let of: Vec<&Suggestion> = items.iter().filter(|s| s.verdict.kind == kind).collect();
        if of.is_empty() {
            continue;
        }
        let bytes: i64 = of.iter().map(|s| s.size).sum();
        println!("{:<11} {:>5} photos  {}", kind.as_str(), of.len(), HumanBytes(bytes as u64));
        for s in of.iter().take(if all { usize::MAX } else { 5 }) {
            println!("    {}  — {}", s.rel_path, s.verdict.reason);
        }
        if !all && of.len() > 5 {
            println!("    … {} more (--all to list)", of.len() - 5);
        }
    }
}

fn fmt_pairs(p: &[(String, i64)]) -> String {
    p.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(" · ")
}

/// indicatif-backed progress: spinner for unknown totals, bar with ETA otherwise.
#[derive(Default)]
struct TermProgress {
    bar: Mutex<Option<ProgressBar>>,
}

impl Progress for TermProgress {
    fn phase(&self, name: &str, total: Option<u64>) {
        let mut slot = self.bar.lock().unwrap();
        if let Some(old) = slot.take() {
            old.finish();
        }
        let pb = match total {
            Some(t) => {
                let pb = ProgressBar::new(t);
                pb.set_style(
                    ProgressStyle::with_template(
                        "{prefix:>12} [{bar:40.cyan/blue}] {pos}/{len} · {per_sec} · ETA {eta_precise} {wide_msg}",
                    )
                    .unwrap()
                    .progress_chars("=> "),
                );
                pb
            }
            None => {
                let pb = ProgressBar::new_spinner();
                pb.set_style(ProgressStyle::with_template("{prefix:>12} {spinner} {pos} files {wide_msg}").unwrap());
                pb
            }
        };
        pb.set_prefix(name.to_string());
        pb.enable_steady_tick(Duration::from_millis(200));
        *slot = Some(pb);
    }
    fn inc(&self, n: u64) {
        if let Some(pb) = &*self.bar.lock().unwrap() {
            pb.inc(n);
        }
    }
    fn message(&self, msg: &str) {
        if let Some(pb) = &*self.bar.lock().unwrap() {
            pb.println(msg);
        }
    }
    fn finish(&self) {
        if let Some(pb) = self.bar.lock().unwrap().take() {
            pb.finish();
        }
    }
}
