# pj-photos

Personal photo library manager for a folder-based library, such as a pCloud folder.

Architecture (similar to Ghostty): one portable Rust core plus a native UI per platform.

```
crates/core   all logic: scan, index, duplicates, cleanup, merge/undo, snapshot   (macOS · Linux · Windows)
crates/cli    `pj-photos` command line
crates/ffi    UniFFI bridge → generated Swift bindings
apps/macos    SwiftUI app (Swift Package, no Xcode project needed)
              Linux (GTK4 via gtk-rs) and Windows UIs: later, on the same core
```

The files in the library are the source of truth. pj-photos keeps its index and
thumbnails in a local app-data folder and never writes a database to the library.

## Setup

```sh
mise install          # rust, node, pnpm (pinned in mise.toml)
mise run test
mise run install      # CLI → ~/.local/bin/pj-photos, then frees target/
mise run mac-run      # build the Rust core + Swift bindings + "PJ Photos.app", then launch it
mise run mac-install  # build, copy to ~/Applications, then free all build output
mise run clean        # remove all build output (Rust target/, SwiftPM .build/, app bundle)
```

The macOS app needs Swift 6 with the macOS 14+ SDK. The Command Line Tools are enough; Xcode is
optional and useful for debugging and previews. `-startSection duplicates` opens a section directly,
and `PJ_PHOTOS_DATA_DIR=<dir>` points the app or CLI at a separate index.

### macOS app

- **Library:** where the library is (and whether it's reachable), indexing progress, what's left to
  index, files that failed, and Scan / Retry / Stop with a live progress bar.
- **Duplicates:** groups filtered by kind, side-by-side cards with thumbnails, the suggested copy to
  keep, "Keep This" / "Move" per file, Quick Look (double-click), and Show in Finder.
  ⌘↩ merges the current group and moves on to the next one. "Not Duplicates" hides a group for good.
  "Merge All Safe…" handles every exact copy, RAW+JPEG pair and re-share at once; bursts always
  need your review.
- **Merge History:** every merge, with Undo.

## Usage

```sh
pj-photos config                         # show settings (library defaults to ~/pCloud Drive/My Pictures)
pj-photos config --set-library <dir>     # change library folder
pj-photos config --threads 6             # parallel reads (keep 4–8 for pCloud)

pj-photos scan --keep-awake              # index everything; Ctrl-C any time, re-run to resume
pj-photos scan --limit 200               # try it on a few files first
pj-photos scan --retry-errors            # re-try files that failed
pj-photos status [--errors]              # counts, date sources, recent jobs, failures

pj-photos dupes [--kind reshare] [--all]  # duplicate report (read-only)
pj-photos merge                          # dry run: what would move
pj-photos merge --yes                    # move extra copies to _duplicates/<run>/
pj-photos cleanup [--kind blurry] [--all]                # blurry photos & junk report (read-only)
pj-photos cleanup --kind qr_code,screenshot --move       # dry run
pj-photos cleanup --kind qr_code,screenshot --move --yes # move them to _cleanup/<run>/

pj-photos runs                           # past merges and cleanups
pj-photos undo <run-id>                  # put a merge or cleanup back
pj-photos purge [--yes]                  # send all _duplicates/_cleanup runs to the Trash, clear history

pj-photos snapshot | restore             # index copy on the library drive (.pj-photos/)
```

## Duplicates

| Kind | Rule | Kept |
|---|---|---|
| exact | identical bytes | copy in the best-named event folder (not `uploads/`, `… 2`, `IMG_1 (1).jpg`) |
| raw_jpeg | same folder + name + capture time | the JPEG |
| reshare | pHash ≤ 6 and one copy is resized or has no camera EXIF (WhatsApp), or a same-second re-save in another folder | the camera original / largest |
| burst | same camera, ≤ 3 s apart, pHash ≤ 12 | review only; the sharpest is suggested |

Merging never deletes anything. Files move to `_duplicates/<run>/<original path>` along with a
`manifest.jsonl`, so a run can be undone even by hand. On pCloud the move is a server-side rename.

## Cleanup: blurry photos and junk

After indexing, every photo's thumbnail is measured: focus, flat backgrounds, the dominant colour,
white "page" area, and QR codes. This reads only local thumbnails, so it takes minutes, not hours.
The rules run when suggestions are listed, so thresholds can change without measuring again.

| Kind | What it catches |
|---|---|
| qr_code | payment, ticket and link QR codes |
| screenshot | named `Screenshot…`, or phone-screen shaped with text on flat backgrounds |
| graphic | ads, flyers, memes, greeting images, chats, tables, documents (designed, not photographed: one dominant flat colour plus sharp text edges, no camera EXIF) |
| accidental | black, white or single-colour frames (pocket shots) |
| tiny | under 400 px with no camera EXIF (stickers, icons, link previews) |
| blurry | nothing in the frame is sharp (deliberately strict: soft scans of old prints score just above) |

Everything is a suggestion. In the app's **Cleanup** view you select photos and either **Keep** them
(never suggested again; remembered by content hash) or **Move to Cleanup** (`_cleanup/<run>/`, with a
manifest, undoable from **History**). Nothing is deleted.

## Index copy on the drive

The live SQLite index is never stored on pCloud, because a mount that drops mid-write corrupts it.
After each scan, a consistent copy (`VACUUM INTO`) plus thumbnails is saved to
`<library>/.pj-photos/`. On a machine without an index, `scan` restores from that copy first,
so only files changed since then are read again.

`--data-dir <dir>` (or `PJ_PHOTOS_DATA_DIR`) uses a separate index, e.g. for experiments;
`--library <dir>` scans another folder without saving it.

## What a scan does

1. **Lists folders** (no downloads), registering new or changed files and marking deleted ones as missing.
   If the listing is incomplete or the drive looks empty, nothing is marked missing.
2. **Indexes** each new or changed file by reading it once:
   - a BLAKE3 hash (finds exact copies)
   - EXIF: date, camera, serial number, GPS
   - a date from the file name for WhatsApp and phone images without EXIF, otherwise the file time
   - a thumbnail, using the JPEG embedded in CR2 files
   - pHash/dHash fingerprints (find look-alikes)

pCloud notes: the first scan downloads every file (~174 GB), so run it overnight. Read errors are retried.
If the drive disconnects mid-scan, the scanner waits up to 30 minutes for it to come back, then stops
with progress saved.
