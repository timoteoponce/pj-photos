//! pj-photos core: indexing, metadata and (later) duplicates, albums, faces.
//!
//! Everything in here is UI-free so the CLI and the Tauri app share it.
//! The photo files on disk (pCloud) are the source of truth; this crate keeps
//! a local SQLite index plus a thumbnail cache that are never written to the
//! library itself.

pub mod actions;
pub mod albums;
pub mod browse;
pub mod card;
pub mod config;
pub mod db;
pub mod decode;
pub mod dupes;
pub mod faces;
pub mod hashing;
pub mod index;
pub mod media;
pub mod memories;
pub mod metadata;
pub mod places;
pub mod progress;
pub mod quality;
pub mod scan;
pub mod snapshot;
pub mod thumbs;
pub mod video;

pub use config::{AppPaths, Config};
pub use db::Db;
pub use progress::{NoProgress, Progress};
