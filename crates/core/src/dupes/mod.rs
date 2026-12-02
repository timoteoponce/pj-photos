//! Duplicate detection. Pure analysis over the index: nothing here touches files
//! except reading local thumbnails for sharpness. Applying a decision lives in
//! `crate::actions`.
//!
//! Rules run in order and later rules see each exact-copy set as one photo:
//! 1. exact     – identical bytes
//! 2. raw_jpeg  – CR2 next to its JPEG (keep the JPEG, per user preference)
//! 3. reshare   – smaller/recompressed copy of the same image (WhatsApp etc.)
//! 4. burst     – near-identical frames shot seconds apart (review only)

mod hamming;
mod keeper;
mod rules;

pub use keeper::keeper_score;
pub use rules::find_groups;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DupKind {
    Exact,
    RawJpeg,
    Reshare,
    Burst,
}

impl DupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DupKind::Exact => "exact",
            DupKind::RawJpeg => "raw_jpeg",
            DupKind::Reshare => "reshare",
            DupKind::Burst => "burst",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "exact" => DupKind::Exact,
            "raw_jpeg" | "raw" => DupKind::RawJpeg,
            "reshare" => DupKind::Reshare,
            "burst" => DupKind::Burst,
            _ => return None,
        })
    }
    /// Kinds safe to apply without looking: the extra files carry nothing the
    /// keeper lacks. Bursts are different photos and always need a human.
    pub fn auto_applicable(self) -> bool {
        !matches!(self, DupKind::Burst)
    }
}

/// What the analysis needs to know about one indexed photo.
#[derive(Debug, Clone, Serialize)]
pub struct PhotoInfo {
    pub id: i64,
    pub rel_path: String,
    pub kind: String,
    pub size: i64,
    pub hash: String,
    pub phash: Option<i64>,
    pub dhash: Option<i64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken_at: Option<String>,
    pub taken_at_source: Option<String>,
    pub camera_make: Option<String>,
    pub camera_model: Option<String>,
    pub camera_serial: Option<String>,
    pub first_seen: String,
    /// Sharpness (variance of the Laplacian on the thumbnail) from the
    /// quality check, when it has run. Saves decoding thumbnails for bursts.
    #[serde(skip)]
    pub sharpness: Option<f64>,
}

impl PhotoInfo {
    pub fn pixels(&self) -> u64 {
        self.width.unwrap_or(0) as u64 * self.height.unwrap_or(0) as u64
    }
    pub fn has_camera(&self) -> bool {
        self.camera_model.is_some() || self.camera_make.is_some()
    }
    pub fn camera_key(&self) -> Option<String> {
        self.has_camera().then(|| {
            format!(
                "{}|{}|{}",
                self.camera_make.as_deref().unwrap_or(""),
                self.camera_model.as_deref().unwrap_or(""),
                self.camera_serial.as_deref().unwrap_or("")
            )
        })
    }
    pub fn folder(&self) -> &str {
        self.rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
    }
    pub fn file_name(&self) -> &str {
        self.rel_path.rsplit_once('/').map(|(_, f)| f).unwrap_or(&self.rel_path)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub kind: DupKind,
    /// Members, keeper first.
    pub members: Vec<PhotoInfo>,
    /// Id of the suggested keeper.
    pub keeper: i64,
    /// Human-readable why, for the report/UI.
    pub reason: String,
    /// Stable identity (sorted content hashes) so "not a duplicate" decisions stick.
    pub key: String,
}

impl Group {
    pub fn extra_bytes(&self) -> i64 {
        self.members.iter().filter(|m| m.id != self.keeper).map(|m| m.size).sum()
    }
}

#[derive(Debug, Clone)]
pub struct DupeOptions {
    /// Max pHash distance for a re-share (resized/recompressed copy).
    pub reshare_max_distance: u32,
    /// Max seconds between neighbouring frames of a burst.
    pub burst_max_gap_secs: i64,
    /// Max pHash distance between neighbouring burst frames.
    pub burst_max_distance: u32,
}

impl Default for DupeOptions {
    fn default() -> Self {
        Self { reshare_max_distance: 6, burst_max_gap_secs: 3, burst_max_distance: 12 }
    }
}
