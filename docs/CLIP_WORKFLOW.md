# Clip Extraction and Kdenlive Hand-Off Workflow

EditBay includes a native clip-extraction workflow designed for rapidly pulling
short clips out of multi-hour stream recordings and handing them off to
Kdenlive (or any MLT-compatible editor) without transcoding unaffected segments
or touching source files.

All state changes flow through EditBay's typed `DocumentEditor` and undo/redo
history (`DocumentCommand::{SetClipMark, RemoveClipMark}`), sharing the exact
same Rust model, native FFmpeg C11 adapters, and atomic staging layer across
the native desktop workspace, CLI, and automation interfaces.

## End-to-End Architecture

```text
Source video (MP4/MKV/MOV/WebM)
  ├─► Fast partial fingerprint (192 KiB) + persistent `.ebidx` seek index
  ├─► Isolated `--clip-worker` (keyframe preview + exact decode + 32-frame LRU)
  ├─► Native Clip Extract mode (`editbay VIDEO_FILE`, drag-and-drop, keyboard marks)
  ├─► Isolated `--clip-export-worker` (parallel `StreamCopy` / `FrameAccurate` + FD `+faststart`)
  └─► Kdenlive hand-off bundle (`clips/001_<slug>.mp4` + `<bundle>.kdenlive` + `<bundle>.kdenlive-markers.json` + `clip-manifest.json`)
```

### 1. Persistent `.ebidx` Seek Index (`editbay-media`)

- **Content-addressed identity:** Uses a fast 192 KiB partial SHA-256
  fingerprint (head + middle + tail + file length) so multi-hour recordings do
  not require reading gigabytes before opening or verifying a cached index.
- **Structure-of-Arrays (SoA) format:** 192-byte fixed header followed by
  compact keyframe arrays (`pts`, `dts`, `pos`, `frame_index`, `open_gop`) and
  a full-payload SHA-256 digest checked **before** any untrusted allocation.
- **Container fast path & cueless fallback:** Uses container sample/cue tables
  for non-B-frame MP4/MOV (`video_delay == 0`, no lazy fragmented `sidx`) and
  non-B-frame MKV/WebM with full-coverage Cues, and falls back automatically to
  an optimized video-only demux scan for B-frame streams (`video_delay > 0`),
  fragmented streams, and live/cueless MKV recordings.
- **Atomic cache publication:** Written through `PinnedDir::write_replace_cache`
  (private temp file, `fsync`, atomic `rename` over same-key cache entries) so
  readers never observe torn `.ebidx` files. Clip exports and Kdenlive bundles
  use `StagedFile::publish_no_overwrite` (`O_TMPFILE` with safe fallback) and
  never overwrite existing user files.

### 2. Fast Keyframe-Aware Scrubbing (`ClipScrubber` + `--clip-worker`)

- **Two seek modes:**
  - *Keyframe preview (Mode 0):* Seeks directly to the nearest preceding
    keyframe for interactive dragging across multi-hour recordings.
  - *Frame-accurate preview (Mode 1):* Decodes cleanly from the preceding
    keyframe to the exact requested timestamp (matched bit-for-bit against
    `ffmpeg` RGBA output in verification).
- **Bounded LRU cache & preemption:** Keeps up to 32 decoded frames (64 MiB
  ceiling) with `prev_pts` tracking so single-frame stepping backward hits the
  LRU in sub-millisecond time. In-flight decodes observe an atomic generation
  token and preempt cleanly when the playhead moves.
- **Process isolation:** The native UI runs decode work in a dedicated
  `editbay --clip-worker` child process over binary framed RGBA transport so
  malformed media or heavy seeks never block or crash the UI thread.

### 3. Keyboard-First Marking and Accessible Icon-First UI (`editbay-app`)

Opening any supported video file directly (`editbay VIDEO_FILE`), dragging and
dropping a video onto the window, or pressing `Ctrl+Shift+O` switches straight
into **Clip Extract** mode.

| Shortcut | Action |
| --- | --- |
| `Space` / `K` | Play / pause preview |
| `Left` / `Right` | Step one frame backward / forward |
| `Shift+Left` / `Shift+Right` | Jump to previous / next keyframe |
| `J` / `L` (or `Ctrl+Left` / `Ctrl+Right`) | Jump 10 seconds backward / forward |
| `Shift+J` / `Shift+L` (or `Alt+Left` / `Alt+Right`) | Jump 60 seconds backward / forward |
| `Home` / `End` | Jump to start / end of recording |
| `G` | Snap playhead to preceding keyframe |
| `I` / `Shift+I` | Set pending In point (exact / snapped to preceding keyframe) |
| `O` / `Shift+O` | Set pending Out point (auto-In on first clip / contiguous from previous Out) |
| `M` / `Enter` | Add clip mark from current In/Out range |
| `S` | Split the selected clip mark at the current playhead |
| `[` / `]` | Jump to previous / next clip mark edge |
| `Up` / `Down` | Select previous / next clip mark row |
| `F2` / `R` | Rename selected clip mark |
| `P` | Audition (play) selected clip mark |
| `X` / `Delete` | Remove selected clip mark |
| `Escape` | Release widget focus, cancel inline rename, or clear pending In/Out range |
| `Ctrl+E` | Open Batch Export modal (when indexed and marks exist) |
| `Ctrl+Shift+O` | Open video file in Clip Extract mode |
| `Ctrl+Z` / `Ctrl+Shift+Z` | Undo / redo mark edits (configurable in Settings) |

Accessibility and UI contracts:

- **Phosphor icon-first controls:** Action buttons render custom-painted
  `Phosphor-Light.ttf` glyphs with zero Private Use Area (PUA) characters in
  AccessKit labels; every icon button carries an explicit descriptive
  accessible name and tooltip.
- **Contrast and keyboard navigation:** Dark and light palettes enforce WCAG
  contrast `>= 4.5:1` across all interactive surfaces (`background`, `panel`,
  `widget`, `hover`, `canvas`, `active_fill`, `selected_fill`), visible
  keyboard focus rings, `set_focus_lock_filter` on the scrubber slider,
  AccessKit slider actions (`SetValue`, `Increment`, `Decrement`),
  `labelled_by` jump-time input, and color-blind-safe icon+text status pills
  distinguishing `KF · Copy` vs `Non-KF · Re-encode` playhead alignment and
  per-clip export states (`Pending`, `Exporting`, `Copied`, `Re-encoded`,
  `Cancelled`, `Failed`).
- **Shortcut safety:** All transport and marking shortcuts are suppressed
  automatically whenever a text input or inline rename has focus or a modal
  dialog/popup is open.

### 4. Fast Batch Split/Export (`editbay-media` + `--clip-export-worker`)

Each clip mark selects a cut mode (`Auto`, `StreamCopy`, or `FrameAccurate`):

- **Stream copy (`StreamCopy` / eligible `Auto`):** In `Auto`, activates when
  the clip start matches an exact closed-GOP keyframe tick (`open_gop == 0`,
  with automatic runtime fallback to frame-accurate re-encode if stream copy
  cannot mux cleanly) and codecs match the MP4 allowlist (H.264, HEVC, MPEG-4,
  or AV1 video plus AAC or MP3 audio; `avc3` preserved, conditional `hvc1` tag
  applied when needed). Uses `AVFMT_AVOID_NEG_TS_AUTO`, buffers pre-IDR audio
  packets, backfills missing B-frame DTS on MKV sources, and writes `+faststart`
  (`moov` before `mdat`) through an FD-only `io_open`/`io_close2` adapter on
  the private staged descriptor.
- **Frame-accurate re-encode (`FrameAccurate` / fallback `Auto`):** Clamped
  preroll decode with sample-exact adaptive audio resampling/trimming/silence/flush,
  odd-dimension YUV-black 1px padding (`expected_adjustment`), VFR-safe
  `enc_ctx->framerate`, 8-bit SDR H.264 (`libx264`) + AAC encoding, and FD-only
  `+faststart`.
- **Parallel pool & atomic cancellation:** Reuses per-worker `EBInput` handles
  across a bounded thread pool (`--jobs`), coordinates cooperative cancel vs
  atomic `publish_no_overwrite` with a lock-free `AtomicUsize` barrier, rolls
  back any clips published earlier in a failed/cancelled batch, and escalates
  unresponsive child workers to `SIGKILL` + reap after 2 seconds. Existing
  files at the destination are never overwritten, and cancelled or failed runs
  leave zero temporary files behind.

### 5. Verified Kdenlive Hand-Off (`editbay-interchange`)

When `--kdenlive` (or the UI toggle) is enabled, batch export writes a
self-contained, directory-relocatable hand-off bundle:

- Exported `.mp4` clip files under `clips/` (`clips/001_<slug>.mp4`, ...).
- `<bundle>.kdenlive`: Kdenlive document version `1.1` / MLT `7.42.0` XML with
  omitted `root` attribute (relative `clips/...` paths only so moving the
  folder never breaks links), standard MLT profile names in
  `kdenlive:docproperties.profile` (for example `atsc_1080p_30`),
  `xml_retain="1"` on `main_bin`, separate V1/A1 `<chain>` clones,
  dual-playlist track `<tractor>`s, `internal_added="237"` mix/composition
  transitions, `kdenlive:sequenceproperties.guides`, guarded `AVSplit` groups
  (skipping video-only `<blank>` entries), and the final `projectTractor`
  wrapper.
- `<bundle>.kdenlive-markers.json`: Kdenlive marker JSON array of
  `{pos, duration, comment, type}` entries.
- `clip-manifest.json`: Portable provenance manifest with basename-only
  `source_path`, exact output SHA-256 digests, and actual cut mode
  (`stream_copy` vs `frame_accurate`).

`--markers-only` writes `<bundle>.kdenlive-markers.json` and
`clip-manifest.json` without extracting clip media or writing `.kdenlive` (and
cannot be combined with `--kdenlive`, `--mode`, or `--jobs`).

## CLI Reference

All clip subcommands write structured JSON to `stdout`.

```bash
# Launch desktop UI directly into Clip Extract mode on a recording
editbay recording.mp4

# Build or inspect the persistent .ebidx seek index
editbay clip-index recording.mp4 [--stream N] [--cache-dir DIR]

# Seek to a timestamp (ms) in keyframe or exact mode and emit frame metadata
editbay clip-seek recording.mp4 120000 [--stream N] [--exact] [--cache-dir DIR]

# Manage clip marks inside an EditBay project (shared DocumentEditor + undo log)
editbay clip-marks list   project.editbay [recording.mp4]
editbay clip-marks add    project.editbay recording.mp4 900000 2250000 1 90000 "Intro" [--mode auto|copy|accurate] [--stream N] [--color 0..8] [--notes TEXT]
editbay clip-marks split  project.editbay MARK_ID 1575000
editbay clip-marks remove project.editbay MARK_ID

# Batch-export clips and Kdenlive hand-off bundle (SIGINT/SIGTERM clean cancel)
editbay clip-export project.editbay ./clips [--source recording.mp4] [--mode auto|copy|accurate] [--jobs 4] [--cache-dir DIR] [--kdenlive] [--markers-only]
```

## Reference Comparison: EditBay vs Omacut

During design, `omacut` (a C++20 / Qt6 / QML / mpv / FFmpeg-subprocess trimmer)
was audited strictly as a workflow reference; **zero code is shared** between
the two projects. EditBay implements the workflow natively in Rust with a C11
FFmpeg adapter and addresses all four desktop usability issues identified in
the reference audit:

| Area | Omacut (reference) | EditBay (native Rust) |
| --- | --- | --- |
| Implementation stack | C++20, Qt6/QML, mpv, FFmpeg CLI subprocesses | Native Rust (`editbay-core`, `editbay-media`, `editbay-interchange`, `editbay-app`, `editbay-cli`), egui, C11 FFmpeg adapter |
| Dropped video files | Required explicit drag-and-drop handling fix | Unified `classify_and_open_paths` handles drag-and-drop (with live-theme overlay), `editbay VIDEO_FILE`, and `Ctrl+Shift+O` |
| Load error visibility | Required explicit surface for unreadable/unsupported media | Non-clobbered bounded `VecDeque<ErrorNotice>` banner above Welcome and Document views showing filename and exact error |
| Desktop MIME hygiene | Needed removal of default `video/*` MIME claims | Packaging and launcher (`bin/editbay`, `install.rs`) never hijack system-wide `video/*` MIME defaults on Omarchy |
| Export progress & cancel | Required visible progress bar and working cancel | Pinned opaque high-contrast `ProgressBar`, explicit clip count, Cancel button wired to isolated `--clip-export-worker` with cooperative cancel, 2s kill/reap escalation, and atomic rollback |

## Measured Benchmarks and Live Verification

Measured locally on Linux ARM64 in `--release` mode using synthetic fixtures
(`editbay-lab clip-workflow`). Full JSON receipts, scrubbed logs, and hashes
live in [`docs/evidence/clip-workflow/README.md`](evidence/clip-workflow/README.md).

| Check | Budget / Gate | Measured Result |
| --- | --- | --- |
| 2h 658 MB H.264+AAC MP4 (`-bf 2`, 3,600 keyframes) partial fingerprint | Fast open | `1.69 ms` |
| 2h 658 MB MP4 cold index / warm `.ebidx` hit (`102.2 KiB`) | Sub-second cold, `< 5 ms` warm | `391.0 ms` cold / `0.34 ms` warm (`VmHWM 91.7 MiB`) |
| 2h MP4 Mode 0 keyframe scrub (50 unique cold jumps) | `< 15 ms` p95 | `0.82 ms` p50 / `1.15 ms` p95 / `1.21 ms` max |
| 2h MP4 Mode 1 exact cold-GOP scrub (50 unique jumps, fresh scrubber) + pixel oracle | `<= 250 ms` p95, 3/3 exact RGBA | `8.22 ms` p50 / `13.42 ms` p95 / `17.54 ms` max; **3/3 exact SHA-256**; in-flight preempt `0.011 ms` |
| 5m 592 MB 1080p MP4 (`-bf 2`, 960×540 preview) Mode 0 / Mode 1 cold scrub | `< 15 ms` / `<= 250 ms` p95 | Mode 0: `7.79 ms` p95; Mode 1: `189.48 ms` p95; **3/3 exact SHA-256** (BT.709); in-flight preempt `0.87 ms` |
| 30s cueless/live MKV demux indexing fallback | Discover exact duration & all keyframes | `4.09 ms`, `30,000 ms`, `15/15` keyframes |
| 20-clip pure `StreamCopy` batch (2h MP4, `--jobs 4`) | Clean decode, `moov` first, no overwrite | `111.9 ms` wall (`20/20` QC, `20/20` SHA-256, overwrite refused, source unchanged) |
| 20-clip mixed `Auto` batch (1080p: 10 copy + 10 re-encode, `112.7 MB`, `--jobs 4`) | Clean decode, `moov` first, audible audio | `3.07 s` wall (`20/20` QC, max A/V delta `0.077 s`, overwrite refused, source unchanged) |
| Live relocated `melt 7.42.0` XML validation + render (unrelated CWD) | Exit 0, `1920×1080 @ 30/1 fps` clean render | XML valid; `5.00 s` `1080p30` MP4 rendered in `4.35 s` (`av_delta 0.013 s`) |
| Live isolated headless `kdenlive 26.08.3 --render` (relocated 1080p30 20-clip mixed project) | Exit 0, full timeline render QC | Exit `0` in `12.90 s`; `1920×1080 @ 30/1 fps`, `71.33 s` MP4 (`av_delta 0.005 s`, `moov` first, clean decode) |

## Explicit Current Limits and Proof Boundaries

- **Stream scope:** Export extracts the primary video stream and primary audio
  stream per clip. Multi-track audio routing, subtitle streams, and chapter
  tracks are not copied into clip exports yet.
- **Re-encode bit depth / color:** Frame-accurate re-encoding outputs 8-bit SDR
  H.264 (`yuv420p`) + AAC. 10-bit / HDR re-encode preservation remains open
  (stream copy preserves original bitstream metadata untouched when cuts align
  on closed-GOP keyframes).
- **Verification boundary:** Native UI controls, keyboard handling, focus
  locking, and AccessKit tree output are verified by headless `egui` +
  AccessKit integration tests (`crates/editbay-app/tests/clip_ui.rs`), and
  Kdenlive compatibility is verified live against `melt 7.42.0` and isolated
  headless `kdenlive 26.08.3`. Physical Wayland/display presentation timing,
  live audio hardware playback, and interactive user trials on real multi-hour
  recordings remain outside automated proof.
