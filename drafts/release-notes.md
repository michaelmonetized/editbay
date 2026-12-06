# EditBay v0.1.0 Release Notes Draft

This document contains two sections:
1. **Public GitHub Release Body** — copy-paste ready once the pre-tag checklist below is complete and placeholder SHA-256 digests are replaced with the published `v0.1.0` values.
2. **Maintainer Pre-Tag Checklist** — internal release-engineering steps (**remove before publishing**).

---

## Section 1: Public GitHub Release Body (Copy-Paste Ready After Filling Placeholders)

EditBay is a native Rust non-linear video editor (NLE) for Linux and Omarchy with linked picture and sound tracks, GPU-accelerated SDR compositing, realtime PipeWire playback, checked H.264/ProRes/lossless delivery, crash-safe atomic recovery, and checksum-pinned rollback installations. EditBay's source code is MIT-licensed (packed bundles include third-party native library notices under `licenses/`), and local editing, recovery, and export are offline with no login, account, or subscription required.

## Highlights and Measured Qualification

- **Multitrack editorial and finishing**: Linked picture/sound tracks, independent audio tracks, append/insert/overwrite/split/trim/move/slip/roll/slide/ripple edits, rational profile conformance, editable titles, fades, picture placement, exposure/contrast/saturation controls, and linear gain — all driven through typed document commands with one undo group per edit.
- **Checked delivery and bounded queue**: H.264/AAC MP4, ProRes 4444/float-PCM MOV, and lossless PNG RGBA8/float-PCM MOV sharing the preview graph in an 8-job, single-worker queue. Every output frame and audio sample is decoded and verified against the graph before atomic publication; existing destinations and original source media are never overwritten.
- **Sustained PipeWire 1.4+ playback (ARM64 `0.1.0-rc9` Omarchy receipt)**: Completed a 7,200-second (2-hour) native runtime at exactly `345,600,000` samples with `0` driver underrun ticks or dequeue misses, `0.194580 / 0.194913 ms` max backend/host clock drift (within the `20 ms` gate), and `145,344 KiB` (`~141.9 MiB`) peak combined RSS, with all worker processes reaped cleanly.
- **Crash-safe saves and recovery (ARM64 `0.1.0-rc9` Omarchy receipt)**: Passed `100/100` native kill/recover/reopen trials (`50` saved and `50` untitled trial originals alongside `4,000` catalog documents), `16.992 ms` input p95 (`23.458 ms` max, within the `50 ms` p95 limit), `0.556 ms` CPU frame p95, `0.002 ms` max UI checkpoint acknowledgement, `4.030 ms` p95 / `1,021.294 ms` max durable worker commit, `5.778 s` max startup, and `8.062 s` max durable completion wait. Checkpoints under `~/.local/state/editbay/recovery` are immutable; recovery always writes a new copy.
- **Portable media archives**: `File -> Archive with media` (or `editbay archive`) streams and verifies retained assets into `.editbay-media` with relative paths and publishes `Project.editbay` atomically last.
- **Mandatory x86_64 memory-safety fix included**: Incorporates [PR #69](https://github.com/michaelmonetized/editbay/pull/69) ([Issue #68](https://github.com/michaelmonetized/editbay/issues/68)), converting decoded frames into a 64-byte-aligned native RGBA buffer before copying dense rows so FFmpeg `libswscale` x86 SIMD paths cannot overwrite past narrow-frame output buffers (tested widths `8`, `18`, and `258`). **Do not build or ship x86_64 binaries from `stack/release-package` ([#67](https://github.com/michaelmonetized/editbay/pull/67)) without [#69](https://github.com/michaelmonetized/editbay/pull/69).**
- **Checksum-pinned installation and atomic rollback**: `editbay-install` verifies every staged file against a pinned manifest digest before atomically switching `current`, keeping `previous` available for instant rollback while preserving user projects, preferences, and recovery checkpoints.

## Verified Installation (Published Release Bundles)

Never self-attest an untrusted download by hashing its own `manifest.json`. Always verify the downloaded archive against the release `SHA256SUMS` file and pass the published per-architecture manifest digest directly to `editbay-install install`.

1. **Verify the downloaded archive checksum** (download `SHA256SUMS`, the tarball for your architecture, and optionally `doctor.sh` and `desktop-setup.sh` into the same directory):
   ```sh
   sha256sum -c SHA256SUMS --ignore-missing && tar -xf editbay-v0.1.0-<arch>-linux.tar.xz
   ```
2. **Install with the published manifest SHA-256**:
   - **ARM64 (`aarch64`)**:
     ```sh
     ./editbay-v0.1.0-aarch64-linux/bin/editbay-install install \
       ./editbay-v0.1.0-aarch64-linux \
       "$HOME/.local/opt/editbay" \
       <PLACEHOLDER_ARM64_MANIFEST_SHA256>
     ```
   - **x86_64**:
     ```sh
     ./editbay-v0.1.0-x86_64-linux/bin/editbay-install install \
       ./editbay-v0.1.0-x86_64-linux \
       "$HOME/.local/opt/editbay" \
       <PLACEHOLDER_X86_64_MANIFEST_SHA256>
     ```
3. **Run immediately or link onto `PATH` and register desktop & MIME entries**:
   ```sh
   # Run directly from the installed prefix:
   "$HOME/.local/opt/editbay/current/bin/editbay" --version

   # Or wire ~/.local/bin/editbay, ~/.local/bin/editbay-install, editbay.desktop, and *.editbay MIME
   # using the verified release asset desktop-setup.sh (or scripts/desktop-setup.sh from a repo checkout):
   chmod +x ./desktop-setup.sh
   ./desktop-setup.sh --prefix "$HOME/.local/opt/editbay"
   "$HOME/.local/bin/editbay" --version
   ```
4. **Verify or roll back at any time**:
   ```sh
   # Verify every installed file against the local manifest AND compare the manifest hash to the published digest:
   "$HOME/.local/opt/editbay/current/bin/editbay-install" verify "$HOME/.local/opt/editbay"
   sha256sum "$HOME/.local/opt/editbay/current/manifest.json"

   # Instant atomic rollback to the previous installed version (projects and recovery are untouched):
   "$HOME/.local/opt/editbay/current/bin/editbay-install" rollback "$HOME/.local/opt/editbay"
   ```

*(Historical reference: `0.1.0-rc9` ARM64 qualification receipts are recorded in [docs/evidence/shipping-candidate/README.md](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/evidence/shipping-candidate/README.md) and [gates.json](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/evidence/shipping-candidate/gates.json); `v0.1.0` includes PR [#69](https://github.com/michaelmonetized/editbay/pull/69) and produces distinct bundle digests.)*

## Platform Scope and Disclosed Qualification Limits

- **Architecture qualification split**: Full native qualification (2-hour PipeWire runtime, `100/100` kill/recover/reopen trials, GPU draw scheduling, RC9->RC8->RC9 rollback, and 3 owner-accepted real jobs) was executed on **ARM64 (`aarch64`) Omarchy**. On **x86_64**, [PR #69](https://github.com/michaelmonetized/editbay/pull/69) passed all `274/274` workspace tests, guarded narrow-picture Memcheck verification, and local bundle installation/verification, but full native 2-hour audio, recovery, and GPU scheduling qualification has not yet been run on x86_64 or additional GPU families.
- **Two-hour recorder retry disclosure**: During the qualified 2-hour ARM64 audio run, the frozen diagnostics recorder retried `4` disk-write errors, so its strict zero-retry check is `false`. An independent full-trace audit parsed all `70,869` expected records (`151,780,374` bytes) and matched trace SHA-256 `ae16ec33510ea3623c0e3e7f329d8bdd89b86177ed9efdd805f3f2de3c7d6e49`. The updated collector aborts on any write error.
- **Native picture scheduling after rollback**: The initial installed 30-second stream completed `900/900` GPU draws (`p95 9.053 ms`); the post-rollback run completed `896/900` draws with `4` catch-up skips (frames `24`, `41`, `80`, `377`; `p95 13.603 ms`) after slow UI frames. Exports retain every frame.
- **Delivery and format bounds**: Checked outputs declare BT.709 primaries and sRGB transfer (SDR only). Software QC thresholds are picture RMS `<= 0.035` (H.264), `<= 0.015` (ProRes), and audio `<= 0.02` (AAC). H.264 requires even dimensions and mono/stereo 44.1 or 48 kHz audio. Editable titles support ASCII (`1`–`1024` characters).
- **Indexing and catalog limits**: Whole-source video indexing is bounded to `500,000` pictures, and workspace catalog scanning is bounded to `500,000` entries.
- **Unqualified areas**: Physical display/speaker timing, broadcast station approval, independent external artist workflows, HEVC/VP9/DNxHR/HDR/ICC delivery, interchange (EDL/FCPXML/OTIO/AAF/OMF), captions, scopes, multicam, cloud collaboration, and production AI matting remain outside `v0.1.0`.
- **Accessibility scope**: `v0.1.0` predates the keyboard-authoring and AccessKit controls staged under [Issue #70](https://github.com/michaelmonetized/editbay/issues/70) (UI-05).
- **MCP automation packaging**: `editbay-mcp` (`crates/editbay-automation`) is source-checkout only in `v0.1.0` and is not included inside `editbay-install` bundles.
- **Future upgrade/rollback schema note**: `v0.1.0` uses `PROJECT_SCHEMA = 2`, `RECOVERY_SCHEMA = 1`, and preferences `schema = 1` (`~/.local/state/editbay/workspace.json`) with strict field validation (`deny_unknown_fields`). Future releases adding optional fields (such as interchange transitions, captions, multicam, HDR/ICC metadata, or workspace `layouts`) can open `v0.1.0` files, but rolling back to `v0.1.0` will reject projects, recovery checkpoints, or `workspace.json` files saved with those newer fields.
- **Full specification**: See [docs/SHIPPING_CANDIDATE.md](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/SHIPPING_CANDIDATE.md) and [docs/RELEASE_CRITERIA.md](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/RELEASE_CRITERIA.md).

## First 5 Minutes and Feedback

1. Run the host preflight checker (`./doctor.sh` from the release assets or `./scripts/doctor.sh` from a source checkout) before building or installing.
2. Follow the [README Quickstart](https://github.com/michaelmonetized/editbay/blob/master/README.md#quickstart) to create a project, test crash recovery, and export your first clip.
3. Report bugs, hardware results, or first-run friction at [github.com/michaelmonetized/editbay/issues](https://github.com/michaelmonetized/editbay/issues).

---

## Section 2: Internal Maintainer Pre-Tag Checklist (REMOVE BEFORE PUBLISHING)

Complete these steps on a full Rust build host before creating tag `v0.1.0` and publishing the GitHub Release:

- [ ] **1. Land Wave 1 on `master`**: Merge `release/v0.1.0-prep` (which builds directly on `bf0c87a`, PRs `#1`–`#67` + `#69`) into `master` with a normal merge commit (no squash/rebase), reconciling `README.md` to keep the codebase-matched quickstart while preserving `master`'s `drafts/` (zero `.gitignore` or `scripts/` conflicts). See `drafts/pr-triage.md` for full Wave 1/2/3 steps.
- [ ] **2. Apply and test the two deferred Rust CLI/installer fixes** (deferred to a full Rust build host so they are verified with `cargo test`):
  - **`crates/editbay-cli/src/main.rs` (around line 179)**: Accept `"-V"` alongside `"--version"` (`("--version" | "-V", 1) => println!("editbay {}", env!("CARGO_PKG_VERSION")),`) and list `-V` / `-h` in `HELP`. Add a regression check in `crates/editbay-cli/tests/workflow.rs`.
  - **`crates/editbay-cli/src/install.rs` (lines 621–669 and line 336)**:
    - Handle `--help` / `-h` and `--version` / `-V` in `main()` (exiting `ExitCode::SUCCESS` and printing clean usage/version to `stdout`) — do **not** return usage text through `run()`'s `Ok(String)`, because `install.rs:661` unconditionally formats `Ok(version)` as `println!("EditBay {version}")`.
    - Synchronize `install.rs:336`'s embedded POSIX `/bin/sh` launcher string with `bin/editbay`'s unknown-flag rejection (`exit 2`), exact 5-worker-flag allowlist, and `--` shift + `./` leading-dash prefixing. Extract and syntax-check the generated `bin/editbay` launcher with `sh -n` during verification.
- [ ] **3. Run full build-host verification suite**:
  ```sh
  mkdir -p artifacts/tmp
  export TMPDIR="$PWD/artifacts/tmp"
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  cargo test --workspace --locked
  cargo build --release --locked --bin editbay --bin editbay-studio --bin editbay-install
  ```
- [ ] **4. Pack and checksum ARM64 and x86_64 bundles + helper scripts** (run `editbay-install pack` from the repo root with cached Cargo dependencies and a non-existent destination directory, then generate `SHA256SUMS` from inside `./artifacts` so paths have no `./artifacts/` prefix):
  ```sh
  mkdir -p ./artifacts
  ./target/release/editbay-install pack target/release ./artifacts/editbay-v0.1.0-$(uname -m)-linux 0.1.0
  sha256sum ./artifacts/editbay-v0.1.0-$(uname -m)-linux/manifest.json
  tar -cJf ./artifacts/editbay-v0.1.0-$(uname -m)-linux.tar.xz -C ./artifacts editbay-v0.1.0-$(uname -m)-linux
  cp ./scripts/doctor.sh ./scripts/desktop-setup.sh ./artifacts/
  # After collecting both aarch64 and x86_64 tarballs into ./artifacts:
  (cd ./artifacts && sha256sum editbay-v0.1.0-aarch64-linux.tar.xz editbay-v0.1.0-x86_64-linux.tar.xz doctor.sh desktop-setup.sh > SHA256SUMS)
  ```
- [ ] **5. Finalize Section 1 copy**:
  - Replace `<PLACEHOLDER_ARM64_MANIFEST_SHA256>` and `<PLACEHOLDER_X86_64_MANIFEST_SHA256>` with the exact digests from Step 4.
  - Swap the four `blob/bf0c87a/` documentation URLs in Section 1 to `blob/v0.1.0/` and `blob/master/README.md` to `blob/v0.1.0/README.md`.
  - Delete this entire Section 2 checklist before pasting Section 1 into the GitHub Release body.
- [ ] **6. Tag and publish**:
  ```sh
  git tag -a v0.1.0 -m "EditBay v0.1.0"
  git push origin v0.1.0
  gh release create v0.1.0 \
    ./artifacts/editbay-v0.1.0-aarch64-linux.tar.xz \
    ./artifacts/editbay-v0.1.0-x86_64-linux.tar.xz \
    ./artifacts/doctor.sh \
    ./artifacts/desktop-setup.sh \
    ./artifacts/SHA256SUMS \
    --title "EditBay v0.1.0" \
    --notes-file <finalized-section-1.md>
  ```
- [ ] **7. Update GitHub repository About description and topics** (currently empty/null):
  ```sh
  gh repo edit michaelmonetized/editbay \
    --description "Native Rust non-linear video editor (NLE) for Linux and Omarchy with PipeWire audio, FFmpeg media, checked H.264/ProRes delivery, and MCP automation." \
    --add-topic video-editor --add-topic video-editing --add-topic nle \
    --add-topic rust --add-topic linux --add-topic omarchy --add-topic arch-linux \
    --add-topic pipewire --add-topic vulkan --add-topic ffmpeg \
    --add-topic prores --add-topic h264 --add-topic mcp \
    --add-topic arm64 --add-topic x86-64
  ```
