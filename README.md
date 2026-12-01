# pj-photos

Personal photo library manager for a folder-based library (here: the pCloud Drive
folder `~/pCloud Drive/My Pictures`). Rust core + CLI now; the Tauri desktop app is next.
Runs on macOS, Linux and Windows.

The files in the library are the source of truth. pj-photos keeps its index and
thumbnails in a local app-data folder and never writes a database to the library.

## Setup

```sh
mise install          # rust, node, pnpm (pinned in mise.toml)
mise run build        # → target/release/pj-photos
mise run test
```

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
pj-photos runs                           # past merges
pj-photos undo <run-id>                  # put a merge back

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
