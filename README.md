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

- **Photos:** the whole library as a grid, by month or by folder, newest first. Search by folder or file
  name, show photos and/or videos, resize the thumbnails. Double-click (or space) opens Quick Look:
  full size, plays videos, ←/→ to go through the rest.
  Select with click, ⌘-click, shift-click, a section's "Select" or ⌘A; ⌘⌫ (or right-click → Delete)
  moves the selection to **Recently Deleted**.
- **People:** faces found in every photo and grouped by who they are. Type a name under a face;
  "Review" asks one question at a time: "Who is this?", "Is this Ana?", "Are these the same
  person?" (Y / N / S keys). Answers are remembered, and new photos join named people
  automatically. Right-click photos of a person → "Not Ana" to fix mistakes; "Hide" groups of
  strangers. Runs on this Mac only (YuNet + SFace models from OpenCV's model zoo, via `tract`);
  about 20 minutes for 26k photos the first time, then only new photos during each scan.
- **Memories:** "N years ago" (this week in each earlier year) plus a daily pick of past events
  (dated folders like `2023-refugio-volcanes`) and busy months. Only real capture dates count.
- **Places:** photos with GPS on a map and as cards, grouped by nearest town. Place names come from
  a bundled GeoNames extract (towns of 1,000+ people, CC BY 4.0), so no coordinates are sent
  anywhere; the map tiles themselves are Apple Maps. Rebuild the data with `scripts/make-places.py`.
  Photos without GPS can get an *estimated* place, kept apart from their own GPS (never changed,
  nothing is written to files): one with GPS was taken within 3 hours and all such agree within
  25 km, or you set a place for their folder ("Were the photos in “2022-sucre” taken in Sucre?",
  or Set Place… with an offline town search). Video locations (`©xyz`, Apple's ISO 6709 key) are read too.
- **Albums:** right-click photos (or the toolbar) → Add to Album / New Album…. A photo can be in many
  albums; nothing is copied. Membership follows the photo's content, so it survives moves, restores
  and rescans, and merging duplicates moves it to the kept copy. Albums are also written to
  `.pj-photos/albums.json` in the library, readable without the app.
- **Import:** plug in a camera card (anything with a `DCIM` folder) and the app switches here and
  reads it: new photos are pre-selected, ones already in the library are hidden (or shown dimmed).
  For RAW+JPEG pairs only the JPEG is imported. Import into one `YYYY-MM` folder per month or one
  folder you name. Each copy is read back and hash-checked before it gets its name, then indexed.
  "Remove from Card…" deletes only files with a verified, indexed copy in the library (plus RAWs
  whose JPEG is); everything else stays. "Eject" when done.
- **Recently Deleted:** deleted photos wait in `_deleted/` in the library. Restore some or all, or
  "Empty…" to send them to the macOS Trash.
- **Library:** where the library is (and whether it's reachable), indexing progress, what's left to
  index, files that failed, and Scan / Retry / Stop with a live progress bar.
- **Duplicates:** groups filtered by kind, side-by-side cards with thumbnails, the suggested copy to
  keep, "Keep This" / "Move" per file, Quick Look (double-click), and Show in Finder.
  ⌘↩ merges the current group and moves on to the next one. "Not Duplicates" hides a group for good.
  "Merge All Safe…" handles every exact copy, RAW+JPEG pair and re-share at once; bursts always
  need your review.
- **Cleanup:** blurry photos and junk, by category, with Select All, Keep and Move to Cleanup.
- **History:** every merge and cleanup, with Undo, and "Delete Everything…" (to the Trash).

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

pj-photos card                           # what's new on a connected camera card (read-only)
pj-photos people [--limit 300]           # find faces and group them (needs scripts/fetch-models.sh)
pj-photos memories                       # today's look-back collections (read-only)
pj-photos places [--suggest]             # places by nearest town; refreshes estimates (index only)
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
3. **Videos** get a poster thumbnail, size, duration and (if the date was only a file-time guess) the
   recorded date. Metadata is read from the MP4/MOV container directly; the poster frame comes from
   ffmpeg when installed, otherwise macOS Quick Look.
4. **Quality check** for the Cleanup suggestions (local thumbnails only).

pCloud notes: the first scan downloads every file (~174 GB), so run it overnight. Read errors are retried.
If the drive disconnects mid-scan, the scanner waits up to 30 minutes for it to come back, then stops
with progress saved.
