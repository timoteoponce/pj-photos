use std::path::Path;

/// Broad file category, decided by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// JPEG, PNG, WebP, TIFF: decoded directly.
    Image,
    /// Camera RAW (CR2, CR3, NEF, ...): we use the JPEG preview embedded in the file.
    Raw,
    /// HEIC/HEIF: hashed and EXIF-read, no decoder yet.
    Heic,
    Video,
}

impl Kind {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" => Kind::Image,
            "cr2" | "cr3" | "nef" | "arw" | "dng" | "orf" | "rw2" | "raf" => Kind::Raw,
            "heic" | "heif" => Kind::Heic,
            "mp4" | "mov" | "m4v" | "avi" | "mts" | "3gp" => Kind::Video,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Raw => "raw",
            Kind::Heic => "heic",
            Kind::Video => "video",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "image" => Kind::Image,
            "raw" => Kind::Raw,
            "heic" => Kind::Heic,
            "video" => Kind::Video,
            _ => return None,
        })
    }
}
