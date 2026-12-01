use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// User settings, stored as TOML in the app's config directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Root folder of the photo library (e.g. the pCloud-mounted folder).
    pub library_root: PathBuf,
    /// Files read in parallel. Kept low by default: on a virtual drive like
    /// pCloud every read is a download, and too many at once just thrash the cache.
    pub read_threads: usize,
    /// Directory names that are never indexed (matched on the folder name).
    pub exclude_dirs: Vec<String>,
    /// Longest edge of generated thumbnails, in pixels.
    pub thumb_size: u32,
    /// If the drive disconnects mid-scan, wait this long for it before giving up.
    pub mount_wait_minutes: u64,
}

impl Default for Config {
    fn default() -> Self {
        let home = directories::BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_default();
        Self {
            library_root: home.join("pCloud Drive").join("My Pictures"),
            read_threads: 2,
            exclude_dirs: vec![
                "_duplicates".into(),
                ".pj-photos".into(),
                "@eaDir".into(),
                "#recycle".into(),
            ],
            thumb_size: 512,
            mount_wait_minutes: 30,
        }
    }
}

impl Config {
    pub fn load(paths: &AppPaths) -> Result<Self> {
        let file = paths.config_file();
        if !file.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("reading {}", file.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", file.display()))
    }

    pub fn save(&self, paths: &AppPaths) -> Result<()> {
        let file = paths.config_file();
        std::fs::create_dir_all(file.parent().unwrap())?;
        std::fs::write(&file, toml::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", file.display()))
    }

    pub fn is_excluded(&self, dir_name: &str) -> bool {
        dir_name.starts_with('.')
            || crate::actions::MANAGED_DIRS.contains(&dir_name)
            || self.exclude_dirs.iter().any(|d| d == dir_name)
    }
}

/// Local, per-machine locations. Never inside the library: SQLite on a
/// virtual/network drive is a corruption risk.
#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_dir: PathBuf,
}

impl AppPaths {
    /// Platform default (e.g. `~/Library/Application Support/pj-photos` on macOS),
    /// overridable with `PJ_PHOTOS_DATA_DIR` (both data and config go there).
    pub fn resolve(override_dir: Option<&Path>) -> Result<Self> {
        let env_dir = std::env::var_os("PJ_PHOTOS_DATA_DIR").map(PathBuf::from);
        if let Some(dir) = override_dir.map(Path::to_path_buf).or(env_dir) {
            return Ok(Self { data_dir: dir.clone(), config_dir: dir });
        }
        let dirs = directories::ProjectDirs::from("", "", "pj-photos")
            .context("could not determine a home directory")?;
        Ok(Self {
            data_dir: dirs.data_dir().to_path_buf(),
            config_dir: dirs.config_dir().to_path_buf(),
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub fn db_file(&self) -> PathBuf {
        self.data_dir.join("library.sqlite")
    }
    pub fn thumbs_dir(&self) -> PathBuf {
        self.data_dir.join("thumbs")
    }
}
