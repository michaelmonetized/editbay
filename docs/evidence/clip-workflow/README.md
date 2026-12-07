# Clip-Extraction and Kdenlive Hand-Off Evidence

This directory retains scrubbed machine provenance, benchmark receipts, live
MLT/Kdenlive verification outputs, and workspace check logs for the native
clip-extraction workflow documented in [`docs/CLIP_WORKFLOW.md`](../../CLIP_WORKFLOW.md).

All files in this directory are text/JSON receipts under 64 KiB; no video
fixtures, `.ebidx` caches, or rendered media outputs are committed.

## Summary of Measured Results (`--release`, Linux ARM64)

| Fixture / Check | Measured Result | Receipt |
| --- | --- | --- |
| 2h 658 MB MP4 (`-bf 2`, 3,600 keyframes) index | `1.69 ms` fingerprint, `391.0 ms` cold, `0.34 ms` warm (`102.2 KiB`, `VmHWM 91.7 MiB`) | [`index.json`](index.json) |
| 5m 592 MB 1080p MP4 (`-bf 2`, 150 keyframes) index | `154.6 ms` cold, `0.026 ms` warm (`4.5 KiB`) | [`index.json`](index.json) |
| 30s cueless/live MKV demux indexing fallback | `4.09 ms`, exact `30,000 ms`, `15/15` keyframes | [`index.json`](index.json) |
| 2h MP4 scrubbing (50 unique non-monotonic cold jumps) | Mode 0 p95 `1.15 ms`; Mode 1 p95 `13.42 ms` (fresh scrubber); **3/3 exact RGBA SHA-256** vs `ffmpeg`; step-prev LRU p95 `0.009 ms`; in-flight preempt `0.011 ms` | [`scrub-2h.json`](scrub-2h.json) |
| 1080p MP4 scrubbing (960×540 preview, 50 unique cold jumps) | Mode 0 p95 `7.79 ms`; Mode 1 p95 `189.48 ms` (fresh scrubber); **3/3 exact RGBA SHA-256** vs `ffmpeg` (BT.709); step-prev LRU p95 `0.093 ms`; in-flight preempt `0.87 ms` | [`scrub-1080p.json`](scrub-1080p.json) |
| 20-clip pure `StreamCopy` batch (`--jobs 4`) | `111.9 ms` wall, `20/20` `moov`-first + clean decode + audible audio + SHA-256, overwrite refused (hashes intact), source unchanged | [`batch-copy.json`](batch-copy.json) |
| 20-clip mixed `Auto` batch (10 copy + 10 re-encode, `112.7 MB`, `--jobs 4`) | `3.07 s` wall, `20/20` QC passed, max A/V delta `0.077 s`, overwrite refused (hashes intact), source unchanged | [`batch-mixed.json`](batch-mixed.json) |
| Relocated Kdenlive hand-off (`melt 7.42.0` + isolated headless `kdenlive 26.08.3`) | `melt` XML + `5.0 s` `1080p30` render passed (`4.35 s`); `kdenlive --render` exited `0` in `12.90 s` with `1920×1080 @ 30/1 fps`, `71.33 s` MP4 (`av_delta 0.005 s`, `moov` first, clean decode) | [`kdenlive-verify.json`](kdenlive-verify.json) |

## Workspace Checks

- Formatting (`fmt.log`): `cargo fmt --all -- --check` passed (`exit_code: 0`).
- Clippy (`clippy.log`): all 7 modified crates (`editbay-core`, `editbay-media`,
  `editbay-interchange`, `editbay-automation`, `editbay-cli`, `editbay-app`,
  `editbay-lab`) passed `--all-targets --locked -- -A deprecated -D warnings`;
  full workspace passed with `-A deprecated -A clippy::chunks_exact_to_as_chunks -D warnings`.
- Modified-crate tests (`touched-crates-tests.log`): **274 passed, 0 failed, 1 ignored** (`exit_code: 0`), including headless `egui` + AccessKit UI tests (`crates/editbay-app/tests/clip_ui.rs`), CLI + real `SIGINT` cancel tests (`crates/editbay-cli/tests/clip_workflow.rs`), C11 index/extract tests (`crates/editbay-media/tests/{clip_index,clip_extract}.rs`), and Kdenlive XML + `melt` tests (`crates/editbay-interchange/tests/kdenlive.rs`).
- Full workspace (`workspace-tests.log`): **380 passed** across all crates and doc tests. Twenty pre-existing failures occur solely in untouched baseline tests from `2edaaa3` (`editbay-delivery::{master_formats,workflow_delivery}` requiring external Vulkan/TMPDIR/build-receipt environment bindings, and two `editbay-render::graph` assertions expecting `OutputTransfer::Pq` to error).

## Reproducing Locally

```bash
mkdir -p artifacts/clip-workflow-bench
# 1) Synthesize the 3 deterministic test fixtures
ffmpeg -hide_banner -v error -y -f lavfi -i testsrc2=size=320x180:rate=30:duration=7200 \
  -f lavfi -i sine=frequency=440:sample_rate=48000:duration=7200 \
  -c:v libx264 -preset ultrafast -g 60 -keyint_min 60 -sc_threshold 0 -bf 2 -pix_fmt yuv420p \
  -c:a aac -b:a 128k -movflags +faststart artifacts/clip-workflow-bench/stream_2h_320x180.mp4
ffmpeg -hide_banner -v error -y -f lavfi -i testsrc2=size=1920x1080:rate=30:duration=300 \
  -f lavfi -i sine=frequency=523.25:sample_rate=48000:duration=300 \
  -c:v libx264 -preset ultrafast -g 60 -keyint_min 60 -sc_threshold 0 -bf 2 -pix_fmt yuv420p \
  -c:a aac -b:a 128k -movflags +faststart artifacts/clip-workflow-bench/stream_5m_1080p.mp4
ffmpeg -hide_banner -v error -y -f lavfi -i testsrc2=size=640x360:rate=30:duration=30 \
  -f lavfi -i sine=frequency=330:sample_rate=48000:duration=30 \
  -c:v libx264 -preset ultrafast -g 60 -keyint_min 60 -sc_threshold 0 -bf 0 -pix_fmt yuv420p \
  -c:a aac -b:a 128k -f matroska -live 1 artifacts/clip-workflow-bench/cueless_30s.mkv

# 2) Build and run the release benchmark + live melt/kdenlive verification harness
cargo build --release --locked -p editbay-cli -p editbay-lab
./target/release/editbay-lab clip-workflow \
  ./target/release/editbay \
  artifacts/clip-workflow-bench \
  docs/evidence/clip-workflow
```

## Proof Boundaries

- Benchmarks run on locally synthesized H.264/AAC MP4 and cueless MKV fixtures
  (hashes recorded in `source-hashes.txt`, file sizes in `artifacts.txt`).
- Native desktop UI tests exercise `egui` input, shortcuts, focus locks, and
  AccessKit nodes headlessly without testing physical Wayland display frame
  pacing or hardware audio devices.
- Kdenlive hand-off is verified live via relocated `melt 7.42.0` and isolated
  headless `kdenlive 26.08.3 --render`, not via interactive human GUI sessions.
- All committed receipt hashes are recorded in [`SHA256SUMS`](SHA256SUMS).
