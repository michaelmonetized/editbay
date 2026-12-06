# EditBay Open PR and Issue Triage

Snapshot date: 2026-12-06 | Repository: `michaelmonetized/editbay` | Default branch: `master` (`61764c7` prior to adoption docs)

**No existing PRs were commented on, closed, rebased, or merged during this triage.**

All 55 open PRs (`#1`–`#88`, 0 merged/closed to date) and 33 open issues (`#8`–`#70`) were inspected against the repository DAG, PR receipts, and read-only `git merge-tree --write-tree` conflict checks.

---

## Executive Merge Runbook

### Repository State at a Glance

- **CI coverage across all 55 PRs**: Zero `.github/workflows` exist on any branch. The only automated status context is **CodeRabbit** (`54 SUCCESS`, `1 PENDING` on [#3](https://github.com/michaelmonetized/editbay/pull/3)). All build/test verification comes from local native receipts; run `cargo test --workspace --locked`, `cargo fmt --all -- --check`, and `cargo clippy --workspace --all-targets --locked -- -D warnings` on a build host before tagging `v0.1.0`.
- **Stack topology**:
  - **Wave 1 (37 PRs)**: Linear shipping-candidate chain [#1](https://github.com/michaelmonetized/editbay/pull/1) -> [#67](https://github.com/michaelmonetized/editbay/pull/67) (`stack/release-package`, `9df4186`, 157 commits) plus mandatory x86_64 memory-safety fix [#69](https://github.com/michaelmonetized/editbay/pull/69) (`fix/intelpro-picture-conversion`, `bf0c87a`, +1 commit). Ready to form `v0.1.0`.
  - **Wave 2 (14 non-draft post-RC9 PRs)**: Three parallel branches off [#67](https://github.com/michaelmonetized/editbay/pull/67):
    - Suite fixtures: [#78](https://github.com/michaelmonetized/editbay/pull/78) (1 PR, zero conflicts)
    - Shared UI + Keyboard: [#71](https://github.com/michaelmonetized/editbay/pull/71) -> [#72](https://github.com/michaelmonetized/editbay/pull/72) -> [#73](https://github.com/michaelmonetized/editbay/pull/73) -> [#79](https://github.com/michaelmonetized/editbay/pull/79) (4 PRs)
    - Video workflows + Color + Masters: [#74](https://github.com/michaelmonetized/editbay/pull/74) -> [#75](https://github.com/michaelmonetized/editbay/pull/75) -> [#76](https://github.com/michaelmonetized/editbay/pull/76) -> [#77](https://github.com/michaelmonetized/editbay/pull/77) -> [#80](https://github.com/michaelmonetized/editbay/pull/80) -> [#82](https://github.com/michaelmonetized/editbay/pull/82) -> [#84](https://github.com/michaelmonetized/editbay/pull/84) -> [#85](https://github.com/michaelmonetized/editbay/pull/85) -> [#86](https://github.com/michaelmonetized/editbay/pull/86) (9 PRs)
  - **Wave 3 (4 Draft PRs)**: [#81](https://github.com/michaelmonetized/editbay/pull/81) and [#83](https://github.com/michaelmonetized/editbay/pull/83) (keyboard + video integration), plus [#87](https://github.com/michaelmonetized/editbay/pull/87) (HEVC Main8/Main10) and [#88](https://github.com/michaelmonetized/editbay/pull/88) (VP9 WebM) awaiting completed native export receipts.

### Step 0: Pre-Wave 1 Unblock Actions

1. **Mark ancestor Draft PRs ready** (required only if merging sequentially through GitHub UI; all three have non-draft descendants through `#67`):
   ```sh
   for pr in 44 48 52; do gh pr ready "$pr" -R michaelmonetized/editbay; done
   ```
2. **Verify PR [#3](https://github.com/michaelmonetized/editbay/pull/3)** (`stack/r0-native-inference`): CodeRabbit has been stuck in `PENDING` (`UNSTABLE`) since 2026-10-03; all 34 descendant PRs through `#69` (`33` through `#67`) report `CodeRabbit: SUCCESS`. No code issue is indicated.
3. **1-file `README.md` conflict on `master`**: Updating `README.md` on `master` creates a single expected conflict on `README.md` when merging Wave 1 (`.gitignore` was intentionally omitted from code-less `master`, so there are **zero** `.gitignore`, `scripts/`, or `drafts/` conflicts under either sequential `#1`->`#69` or single-tip merges). Keep the new quickstart `README.md` from `release/v0.1.0-prep` (which preserves relative `docs/*` links).

### Step 1: Wave 1 — Ship `v0.1.0` (`#1`–`#67` + `#69`)

- **Recommended fast-path (avoids 37 manual UI merges and base-branch churn)**:
  - Merge `origin/fix/intelpro-picture-conversion` (`bf0c87a`, tip of `#1`->`#67`->`#69`) — or merge the prepared branch `release/v0.1.0-prep` (which layers only the runtime-verified `bin/editbay`, `bin/editbay-mcp`, `scripts/doctor.sh`, `scripts/desktop-setup.sh`, and codebase-matched `README.md` onto `bf0c87a`) — into `master` with a **normal merge commit** (**do NOT use Squash & Merge or Rebase & Merge**, which rewrites `9df4186`/`bf0c87a`, prevents `#1` auto-close, and drops `#71`/`#74`/`#78`'s merge-base back to `61764c7`), keeping `master`'s `drafts/` and `release/v0.1.0-prep`'s `README.md`.
  - Run `cargo test --workspace --locked`, `cargo fmt --all -- --check`, and `cargo clippy --workspace --all-targets --locked -- -D warnings` on a build host, apply the two deferred CLI flag fixes listed in [drafts/release-notes.md](release-notes.md), pack & verify ARM64 + x86_64 bundles, then tag `v0.1.0`.
  - Retarget the **three** Wave 2 stack roots (`#71`, `#74`, `#78`) to `master` **before** deleting `stack/release-package` (deleting a PR's base branch on GitHub auto-closes open PRs targeting it):
    ```sh
    for pr in 71 74 78; do gh pr edit "$pr" --base master -R michaelmonetized/editbay; done
    ```
    GitHub will auto-close `#1` once its commits land on `master`; remaining merged stack PRs `#2`–`#69` can be closed once `master` contains `bf0c87a`.
- **Sequential alternative**: Merge `#1` through `#67` in strict order, then `#69` (keep `README.md` on `#1`; `.gitignore` merges cleanly because `master` omits it).
- **Mandatory x86_64 gate**: Do **not** cut or ship x86_64 binaries from `#67` (`stack/release-package`) without `#69` (`fix/intelpro-picture-conversion`), which prevents a deterministic `libswscale` SIMD heap buffer overwrite on narrow frames (widths 8/18/258).

### Step 2: Wave 2 — Land Qualified Post-RC9 Work (`#78`, `#71`–`#73`+`#79`, `#74`–`#77`+`#80`+`#82`+`#84`–`#86`)

Land in this order after `v0.1.0` is tagged:

1. **[#78](https://github.com/michaelmonetized/editbay/pull/78) (`craft/suite-fixtures`)** — 3 files (`+108/-0`), zero conflicts against every open branch. External dependency: `michaelmonetized/omadesign#260` and `#268`.
2. **Video workflows + color + masters stack ([#74](https://github.com/michaelmonetized/editbay/pull/74) -> [#75](https://github.com/michaelmonetized/editbay/pull/75) -> [#76](https://github.com/michaelmonetized/editbay/pull/76) -> [#77](https://github.com/michaelmonetized/editbay/pull/77) -> [#80](https://github.com/michaelmonetized/editbay/pull/80) -> [#82](https://github.com/michaelmonetized/editbay/pull/82) -> [#84](https://github.com/michaelmonetized/editbay/pull/84) -> [#85](https://github.com/michaelmonetized/editbay/pull/85) -> [#86](https://github.com/michaelmonetized/editbay/pull/86))**:
   - **`#80` vs `#69` resolution**: PR `#80` (`craft/video-native-precision`) already cherry-picked the entire `#69` commit (`d7090a0`, all 4 files including `crates/editbay-media/src/tests.rs`) before generalizing `reader.c` to RGBA8/RGBA16F. **Rebasing `#80` onto `master` (containing `#69`) auto-drops `d7090a0` cleanly**, whereas a 3-way merge produces a 1-file content conflict in `crates/editbay-media/native/reader.c` (take `#80`'s generalized aligned frame path and keep `crates/editbay-media/src/tests.rs`).
   - **Verified CLI launcher drift hazard**: `#74` adds `exchange-import`, `exchange-export`, `relink`; `#75` adds `captions-import`, `captions-export`; `#84` adds `source-profile` to `crates/editbay-cli/src/main.rs` **without** updating `bin/editbay` or `crates/editbay-cli/src/install.rs` (only Draft `#87` updates both launchers with all 7 subcommands including `delivery-formats`). If Wave 2 lands before `#87`, add those 6 subcommands to `bin/editbay` and `install.rs` immediately — and add a CLI/launcher parity test under `crates/editbay-cli/tests/` so future PRs cannot drift.
   - **Verified schema rollback boundary**: RC9 (`#67`/`#69`) uses `PROJECT_SCHEMA = 2` / `RECOVERY_SCHEMA = 1` with `#[serde(deny_unknown_fields)]`. PRs `#74` (`transitions`), `#75` (`captions`), `#77` (`multicam`), `#82` (`color.hdr`), `#84` (`stream.icc_profile`), and `#85` (`stream.hdr_metadata`, `color.hdr.metadata`) stay on `PROJECT_SCHEMA = 2` using `#[serde(default, skip_serializing_if = ...)]`. Existing `v0.1.0` projects open cleanly in Wave 2, **but rolling back to `v0.1.0` via `editbay-install rollback` will fail with a serde `unknown field` error on any saved project or checkpoint that uses those new features**. Communicate this boundary or bump `PROJECT_SCHEMA` before shipping Wave 2.
3. **Shared UI + Keyboard stack ([#71](https://github.com/michaelmonetized/editbay/pull/71) -> [#72](https://github.com/michaelmonetized/editbay/pull/72) -> [#73](https://github.com/michaelmonetized/editbay/pull/73) -> [#79](https://github.com/michaelmonetized/editbay/pull/79))**:
   - **Verified conflict against Video stack**: `#79` (`craft/keyboard-access`) conflicts with `#77` (`craft/video-multicam`) in `crates/editbay-app/src/lib.rs` and `crates/editbay-app/src/preview.rs`, and against `#86` additionally in `crates/editbay-app/src/delivery_ui.rs`. Use Draft `#81`'s merge pattern (preserving both module declarations, `preview.rs` draft-owner guards, and `RenderOptions`/scope/caption pipelines) when rebasing `#71`–`#79` onto `#86`.
   - **Verified `Preferences` (`workspace.json`) rollback breakage**: `crates/editbay-app/src/preferences.rs` uses `Envelope { schema: 1, preferences: Preferences }` with `#[serde(deny_unknown_fields)]`. PR `#73` (`craft/shared-ui-workspaces`, inherited by `#79`/`#81`/`#83`) keeps `schema: 1` and adds `#[serde(default)] pub layouts` **without** `skip_serializing_if`, so every Wave 2C preferences save writes `"layouts"`. Rolling back to `v0.1.0` via `editbay-install rollback` then fails to load `~/.local/state/editbay/workspace.json` (`unknown field 'layouts'`) and blocks preference saves until manually cleared or migrated. Add `skip_serializing_if` or bump preferences schema before shipping Wave 2C.
   - **Accessibility verification limit (Issue #70 / UI-05)**: `#71`–`#73` and `#79` add compact scaled controls, timeline handles/nudges, `F6`/`Ctrl+F6`/`F8` panel focus, and AccessKit `labelled_by`/`set_invalid`/`set_error_message`/`push_described_by` metadata, verified via headless egui/AccessKit tree tests only — **no live screen-reader (Orca/AT-SPI) or native OS file-chooser accessibility proof exists yet**.

### Step 3: Wave 3 — Finish & Un-Draft Remaining Work (`#81`, `#83`, `#87`, `#88`)

1. **[#81](https://github.com/michaelmonetized/editbay/pull/81) & [#83](https://github.com/michaelmonetized/editbay/pull/83)** (`craft/keyboard-video-prerequisite`, `craft/keyboard-video-fields`): Rebase onto Wave 2 (`#86` + `#79`), resolve the verified `crates/editbay-app/src/delivery_ui.rs` conflict (`#83` vs `#80`–`#88`), extend keyboard/AccessKit coverage to HDR/ICC/DNxHR controls if desired, run one unified native-key test pass (currently split across two commits), and mark ready.
2. **[#87](https://github.com/michaelmonetized/editbay/pull/87)** (`craft/video-hevc-mp4`, Draft): Complete interrupted real HEVC Main8 mono/fractional-stereo native exports, numeric QC, and independent container inspection; reconcile `bin/editbay` with `release/v0.1.0-prep`'s launcher hardening.
3. **[#88](https://github.com/michaelmonetized/editbay/pull/88)** (`craft/video-vp9-webm`, Draft): Complete interrupted model/Clippy runs, genuine CLI build, native VP9 Profile2/Opus exports, and independent WebM container/clock checks.

### Backup Branches Cleanup (No Open PRs)

Five historical backup refs exist on `origin` with no associated PRs:
- `backup/m1pro16-20261125/craft/video-before-arabic-reference`
- `backup/m1pro16-20261125/craft/video-before-derived-scope-defaults`
- `backup/m1pro16-20261125/craft/video-before-scope-refresh`
- `backup/m1pro16-20261125/craft/video-captions`
- `backup/m1pro16-20261125/craft/video-combined-saved`

Once Wave 2 lands, archive as tags or remove them:
```sh
git push origin --delete \
  backup/m1pro16-20261125/craft/video-before-arabic-reference \
  backup/m1pro16-20261125/craft/video-before-derived-scope-defaults \
  backup/m1pro16-20261125/craft/video-before-scope-refresh \
  backup/m1pro16-20261125/craft/video-captions \
  backup/m1pro16-20261125/craft/video-combined-saved
```

---

## Verified Cross-Branch Conflict Matrix (`git merge-tree --write-tree`)

| Pair | Result | Conflicting Files & Notes |
| --- | --- | --- |
| `#69` + `#71` / `#79` / `#74` / `#78` | Clean | Zero conflicts |
| `#69` + `#80` / `#82` / `#84` / `#85` / `#86` / `#87` / `#88` | Conflict (1 file) | `crates/editbay-media/native/reader.c` — `#80` already cherry-picked `#69` (`d7090a0`); rebasing `#80` onto `#69` drops `d7090a0` cleanly |
| `#78` + `#71` / `#79` / `#74` / `#86` | Clean | Zero conflicts across all stacks |
| `#79` + `#74` | Clean | Zero conflicts |
| `#79` + `#77` | Conflict (2 files) | `crates/editbay-app/src/lib.rs`, `crates/editbay-app/src/preview.rs` (reconciled in Draft `#81`) |
| `#79` + `#86` | Conflict (3 files) | `crates/editbay-app/src/delivery_ui.rs`, `crates/editbay-app/src/lib.rs`, `crates/editbay-app/src/preview.rs` |
| `#83` + `#80` / `#86` / `#88` | Conflict (1 file) | `crates/editbay-app/src/delivery_ui.rs` |
| `master` (adoption docs) + `#1` | Conflict (1 file) | `README.md` only; zero `.gitignore`, `scripts/`, or `drafts/` conflicts |
| `release/v0.1.0-prep` + `#87` / `#88` | Conflict (2 files direct / 1 after rebase) | `bin/editbay` `case` dispatch line plus inherited `crates/editbay-media/native/reader.c` from `#69` vs `#80` (1 file `bin/editbay` once `#80` rebases onto `#69`) |

---

## Open Issues #61 to #70 Mapping

| Issue | Title | Mapped PR(s) | Status & Notes |
| --- | --- | --- | --- |
| [#61](https://github.com/michaelmonetized/editbay/issues/61) | Ship EditBay by closing playback, editing, delivery, installation and real-job acceptance | [#60](https://github.com/michaelmonetized/editbay/pull/60) -> [#63](https://github.com/michaelmonetized/editbay/pull/63) -> [#65](https://github.com/michaelmonetized/editbay/pull/65) -> [#67](https://github.com/michaelmonetized/editbay/pull/67) | Umbrella shipping tracker; ARM64 RC9 acceptance complete, awaiting Wave 1 merge + tag |
| [#62](https://github.com/michaelmonetized/editbay/issues/62) | Complete native editing, finishing, checked delivery and portable jobs | [#63](https://github.com/michaelmonetized/editbay/pull/63) | Implemented and locally qualified on ARM64; closes on `#63` merge |
| [#64](https://github.com/michaelmonetized/editbay/issues/64) | Qualify continuous native realtime playback for the release candidate | [#65](https://github.com/michaelmonetized/editbay/pull/65) | 2h ARM64 PipeWire runtime complete (4 recorder retries disclosed); closes on `#65` merge |
| [#66](https://github.com/michaelmonetized/editbay/issues/66) | Deliver checked native installation, update and rollback | [#67](https://github.com/michaelmonetized/editbay/pull/67) | ARM64 RC9 bundle + rollback verified; closes on `#67` merge |
| [#68](https://github.com/michaelmonetized/editbay/issues/68) | Prevent narrow-picture SIMD conversion from overwriting RGBA buffers | [#69](https://github.com/michaelmonetized/editbay/pull/69) | Mandatory x86_64 memory-safety fix; 274/274 tests passed; closes on `#69` merge |
| [#70](https://github.com/michaelmonetized/editbay/issues/70) | Close editing and workspace gaps found in the Craft comparison | [#71](https://github.com/michaelmonetized/editbay/pull/71)–[#88](https://github.com/michaelmonetized/editbay/pull/88) | Tracks UI-01/02/03/05, VIDEO-01..08, SUITE-01/02 across Waves 2–3 |

*(Older open issues `#8`–`#59` correspond 1:1 to Wave 1 stack layers `#7`–`#60` and close as Wave 1 lands.)*

---

## Complete Open PR Inventory (55 PRs, Grouped by Wave)

### Wave 1A: Core Shipping Candidate Stack (`#1` -> `#67`, 36 PRs)

*Note: All 36 PRs form one strictly linear fast-forward chain from `master` (`61764c7`) to `stack/release-package` (`9df4186`). CI is CodeRabbit only (no GitHub Actions). All report `MERGEABLE/CLEAN` against their stacked base except `#3` (`CodeRabbit: PENDING`, `UNSTABLE`).*

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Verification Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | [#1](https://github.com/michaelmonetized/editbay/pull/1) | `stack/r0-foundation` -> `master` | No | `+2597/-14` (21f) | CodeRabbit: SUCCESS (no GHA) | `README.md` vs adoption `master` | Low | R0 Rust project/recovery core, CLI foundation, roadmap, and release gates |
| 2 | [#2](https://github.com/michaelmonetized/editbay/pull/2) | `stack/r0-native-engine` -> `stack/r0-foundation` | No | `+4035/-89` (33f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | R0 native decode, FP16/FP32 wgpu composition, audio clock, and export feasibility |
| 3 | [#3](https://github.com/michaelmonetized/editbay/pull/3) | `stack/r0-native-inference` -> `stack/r0-native-engine` | No | `+3782/-83` (34f) | CodeRabbit: PENDING (UNSTABLE; no GHA) | None vs base | Medium | R0 native SAM 2.1 / RVM segmentation and matting probes (stale pending status check) |
| 4 | [#4](https://github.com/michaelmonetized/editbay/pull/4) | `stack/r0-reference-contract` -> `stack/r0-native-inference` | No | `+3258/-17` (29f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | R0 reference job inventory and scoped native MCP automation server (`editbay-automation`) |
| 5 | [#5](https://github.com/michaelmonetized/editbay/pull/5) | `stack/r1-native-workspace` -> `stack/r0-reference-contract` | No | `+29063/-209` (112f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | R1 native desktop workspace (`editbay-app`), welcome/catalog, recovery, settings, shared brands |
| 6 | [#6](https://github.com/michaelmonetized/editbay/pull/6) | `stack/r2-document-engine` -> `stack/r1-native-workspace` | No | `+6748/-148` (45f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | R2 typed media/composition document model (Schema 2) and safe Schema 1 migration |
| 7 | [#7](https://github.com/michaelmonetized/editbay/pull/7) | `stack/r2-media-engine` -> `stack/r2-document-engine` | No | `+7768/-218` (54f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Isolated native media ingest workers and exact rational source timing |
| 8 | [#10](https://github.com/michaelmonetized/editbay/pull/10) | `stack/r2-temporal-evaluation` -> `stack/r2-media-engine` | No | `+2832/-266` (31f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Compiled exact fractional/reverse composition frame-plan evaluation snapshot |
| 9 | [#12](https://github.com/michaelmonetized/editbay/pull/12) | `stack/r2-picture-cache` -> `stack/r2-temporal-evaluation` | No | `+2764/-4` (26f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Bounded source-owned decoded picture cache and retained native decoder seeks |
| 10 | [#14](https://github.com/michaelmonetized/editbay/pull/14) | `stack/r2-gpu-graph` -> `stack/r2-picture-cache` | No | `+4640/-26` (34f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Shared typed SDR picture graph rendered into bounded resident FP16/FP32 GPU textures |
| 11 | [#16](https://github.com/michaelmonetized/editbay/pull/16) | `stack/r2-picture-worker` -> `stack/r2-gpu-graph` | No | `+5617/-145` (36f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Supervised picture-decode worker process with sealed shared-memory RGBA plane handoff |
| 12 | [#19](https://github.com/michaelmonetized/editbay/pull/19) | `stack/r2-native-preview` -> `stack/r2-picture-worker` | No | `+11389/-151` (52f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Native GPU viewer presenting editable source sequences with cancel/retry supervision |
| 13 | [#20](https://github.com/michaelmonetized/editbay/pull/20) | `stack/r2-sound-engine` -> `stack/r2-native-preview` | No | `+6267/-7` (57f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Bounded native sound block evaluation from typed composition graphs |
| 14 | [#23](https://github.com/michaelmonetized/editbay/pull/23) | `stack/r2-sound-worker` -> `stack/r2-sound-engine` | No | `+6170/-206` (96f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Isolated PCM sound-decode worker with bounded original-channel sealed transport |
| 15 | [#25](https://github.com/michaelmonetized/editbay/pull/25) | `stack/r2-natural-sound` -> `stack/r2-sound-worker` | No | `+6944/-35` (40f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Preserves natural sound timing (delayed starts, partial-frame tails) in source sequences |
| 16 | [#27](https://github.com/michaelmonetized/editbay/pull/27) | `stack/r2-native-playback` -> `stack/r2-natural-sound` | No | `+18239/-38` (69f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Native viewer playback streaming sound through a bounded audio clock |
| 17 | [#28](https://github.com/michaelmonetized/editbay/pull/28) | `stack/r2-shared-delivery` -> `stack/r2-native-playback` | No | `+7786/-37` (102f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Supervised native master delivery sharing preview graph with full decoded QC |
| 18 | [#31](https://github.com/michaelmonetized/editbay/pull/31) | `stack/r3-timeline-authoring` -> `stack/r2-shared-delivery` | No | `+22121/-6` (94f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | R3 linked picture/sound timeline editing commands (append, insert, split, trim, move, ripple) |
| 19 | [#33](https://github.com/michaelmonetized/editbay/pull/33) | `stack/r2-sound-device` -> `stack/r3-timeline-authoring` | No | `+17555/-31` (143f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Isolates native audio device output behind supervised Rust workers |
| 20 | [#35](https://github.com/michaelmonetized/editbay/pull/35) | `stack/r2-sound-index` -> `stack/r2-sound-device` | No | `+20445/-115` (110f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Indexes active sound clips to bound audio planning in longer edits |
| 21 | [#37](https://github.com/michaelmonetized/editbay/pull/37) | `stack/r2-active-pictures` -> `stack/r2-sound-index` | No | `+5518/-2` (99f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Skips proven transparent GPU compositing inputs in longer cuts |
| 22 | [#39](https://github.com/michaelmonetized/editbay/pull/39) | `stack/r2-forward-pictures` -> `stack/r2-active-pictures` | No | `+5562/-23` (92f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Advances decoder across bounded forward picture gaps without cold seek restart |
| 23 | [#40](https://github.com/michaelmonetized/editbay/pull/40) | `stack/r2-picture-clock` -> `stack/r2-forward-pictures` | No | `+3274/-55` (120f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Prepares bounded pictures ahead of audio clock and verifies actual GPU draws |
| 24 | [#42](https://github.com/michaelmonetized/editbay/pull/42) | `stack/r2-dense-picture-cache` -> `stack/r2-picture-clock` | No | `+72072/-117` (144f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Bounded exact picture caching for dense 128-cut playback and delivery |
| 25 | [#44](https://github.com/michaelmonetized/editbay/pull/44) | `stack/r2-sustained-clock` -> `stack/r2-dense-picture-cache` | **Yes (Draft)** | `+35803/-36` (193f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Coherent callback timing receipts & sustained playback harness (superseded by `#65`; un-draft if merging sequentially) |
| 26 | [#46](https://github.com/michaelmonetized/editbay/pull/46) | `stack/r2-procedural-masks` -> `stack/r2-sustained-clock` | No | `+47569/-81` (84f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Bounded procedural polygon masks with animated feather/inversion in shared GPU graph |
| 27 | [#48](https://github.com/michaelmonetized/editbay/pull/48) | `stack/r2-sound-backend` -> `stack/r2-procedural-masks` | **Yes (Draft)** | `+135071/-453` (271f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Vendored `cpal` sound backend timing & callback bounds (superseded by `#60`/`#65`; un-draft if merging sequentially) |
| 28 | [#50](https://github.com/michaelmonetized/editbay/pull/50) | `stack/r3-range-delivery` -> `stack/r2-sound-backend` | No | `+59753/-114` (305f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Exact composition frame-range export through native UI and `editbay export-range` |
| 29 | [#52](https://github.com/michaelmonetized/editbay/pull/52) | `stack/r2-sound-kernels` -> `stack/r3-range-delivery` | **Yes (Draft)** | `+172861/-61` (334f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Bounded sinc interpolation coefficient cache and preparation timing telemetry (superseded by `#65`) |
| 30 | [#54](https://github.com/michaelmonetized/editbay/pull/54) | `stack/r2-canonical-pcm` -> `stack/r2-sound-kernels` | No | `+80776/-192` (198f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Canonical sequential source PCM preparation preserving exact samples across cold seeks/eviction |
| 31 | [#56](https://github.com/michaelmonetized/editbay/pull/56) | `stack/r2-source-preparation` -> `stack/r2-canonical-pcm` | No | `+304070/-60` (337f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Pre-prepares required source sound ahead of playback and range delivery |
| 32 | [#58](https://github.com/michaelmonetized/editbay/pull/58) | `stack/r2-recovery-publication` -> `stack/r2-source-preparation` | No | `+41348/-82` (2138f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Moves durable recovery checkpoint publication off native UI thread (100/100 trials passed) |
| 33 | [#60](https://github.com/michaelmonetized/editbay/pull/60) | `stack/r2-pipewire-clock` -> `stack/r2-recovery-publication` | No | `+726/-87` (16f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | PipeWire presentation accounting and strict ALSA dropped-write rejection |
| 34 | [#63](https://github.com/michaelmonetized/editbay/pull/63) | `stack/release-editing-delivery` -> `stack/r2-pipewire-clock` | No | `+4087/-274` (60f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Paired tracks, slip/roll/slide, conformance, titles/fades/color, portable archives, H.264/ProRes/lossless 8-job queue (fixes `#62`) |
| 35 | [#65](https://github.com/michaelmonetized/editbay/pull/65) | `stack/release-playback` -> `stack/release-editing-delivery` | No | `+1083/-101` (24f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | Native PipeWire 1.4+ RT ring callback & 2h ARM64 runtime pass (4 recorder retries & 4 post-rollback picture skips disclosed; fixes `#64`) |
| 36 | [#67](https://github.com/michaelmonetized/editbay/pull/67) | `stack/release-package` -> `stack/release-playback` | No | `+1181/-13` (9f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | `editbay-install` checksum-pinned bundle packing, atomic update, rollback, and ARM64 RC9 acceptance (fixes `#66`; **do not ship x86_64 without `#69`**) |

### Wave 1B: Mandatory x86_64 Memory-Safety Fix (`#69`, 1 PR)

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Verification Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 37 | [#69](https://github.com/michaelmonetized/editbay/pull/69) | `fix/intelpro-picture-conversion` -> `stack/release-package` | No | `+71/-7` (4f) | CodeRabbit: SUCCESS (no GHA) | `reader.c` vs `#80`–`#88` (if 3-way merged; rebase `#80` drops duplicate `d7090a0`) | Low (mandatory for x86_64) | Converts into 64-byte-aligned native RGBA frame before copying dense rows, preventing deterministic `libswscale` x86_64 heap overwrite on narrow frames (widths 8/18/258); 274/274 tests passed on x86_64 (closes `#68`) |

### Wave 2A: Suite Fixtures Adapter (`#78`, 1 PR)

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Verification Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 38 | [#78](https://github.com/michaelmonetized/editbay/pull/78) | `craft/suite-fixtures` -> `stack/release-package` | No | `+108/-0` (3f) | CodeRabbit: SUCCESS (no GHA) | None across all 55 PRs | Low | Thin SUITE-02 adapter feeding media, timeline, and movable-archive assertions into suite receipts; depends on `omadesign#260` & `#268` |

### Wave 2B: Video Workflows, Precision Color & Masters Stack (`#74`–`#77`, `#80`, `#82`, `#84`–`#86`, 9 PRs)

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Verification Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 39 | [#74](https://github.com/michaelmonetized/editbay/pull/74) | `craft/video-workflows` -> `stack/release-package` | No | `+30677/-15` (79f) | CodeRabbit: SUCCESS (no GHA) | None vs `#69`/`#78`/`#79` | Medium | EDL/FCP7 XML/FCPXML/OTIO/AAF/OMF interchange, transitions, and fingerprinted relinking (VIDEO-03). **Hazards**: adds `exchange-import/export`/`relink` to `main.rs` without updating `bin/editbay`/`install.rs`; adds `transitions` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). External NLE interop unproven. |
| 40 | [#75](https://github.com/michaelmonetized/editbay/pull/75) | `craft/video-authoring` -> `craft/video-workflows` | No | `+4215/-7` (28f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | Editable SRT/VTT caption tracks, Unicode/Arabic Pango-matched shaping, burn-in, and atomic sidecars (VIDEO-04). **Hazards**: adds `captions-import/export` to `main.rs` without updating launchers; adds `captions` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). Software tests only. |
| 41 | [#76](https://github.com/michaelmonetized/editbay/pull/76) | `craft/video-scopes` -> `craft/video-authoring` | No | `+2547/-8` (8f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | Waveform, RGB parade, and vectorscope over working-linear float program frame (VIDEO-05). Verified via 14 numeric tests + CPU lavapipe offscreen draws; no native window or HDR display proof. |
| 42 | [#77](https://github.com/michaelmonetized/editbay/pull/77) | `craft/video-multicam` -> `craft/video-scopes` | No | `+4067/-4` (12f) | CodeRabbit: SUCCESS (no GHA) | `lib.rs`, `preview.rs` vs `#79` | Medium | Retained multicam sync (marker/timecode/PCM), angle cutting, and fixed/follow/all audio policy (VIDEO-06). Adds `multicam` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). Software/CLI delivery receipts only. |
| 43 | [#80](https://github.com/michaelmonetized/editbay/pull/80) | `craft/video-native-precision` -> `craft/video-multicam` | No | `+1876/-229` (21f) | CodeRabbit: SUCCESS (no GHA) | `reader.c` vs `#69` (3-way); `delivery_ui.rs` vs `#83` | Medium | Retains native 16-bit/float pixels and adds lossless PNG16/float-PCM MOV masters. Already cherry-picked `#69` (`d7090a0`, all 4 files); rebase onto `#69` drops duplicate cleanly. Software + CPU Vulkan receipts only. |
| 44 | [#82](https://github.com/michaelmonetized/editbay/pull/82) | `craft/video-hdr-color` -> `craft/video-native-precision` | No | `+710/-161` (14f) | CodeRabbit: SUCCESS (no GHA) | `delivery_ui.rs` vs `#83` | Medium | PQ/HLG HDR processing and 16-bit MOV delivery with saved luminance scale. Adds `color.hdr` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). No physical HDR display proof. |
| 45 | [#84](https://github.com/michaelmonetized/editbay/pull/84) | `craft/video-icc-color` -> `craft/video-hdr-color` | No | `+2456/-153` (27f) | CodeRabbit: SUCCESS (no GHA) | `delivery_ui.rs` vs `#83` | Medium | Embedded/assigned RGB ICC profiles via LCMS2 into float pipeline (retains `LCMS2-MIT.txt` in `install.rs`). **Hazards**: adds `source-profile` to `main.rs` without updating launchers; adds `stream.icc_profile` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). No CMYK/LUT/physical color proof. |
| 46 | [#85](https://github.com/michaelmonetized/editbay/pull/85) | `craft/video-hdr-metadata` -> `craft/video-icc-color` | No | `+496/-20` (21f) | CodeRabbit: SUCCESS (no GHA) | `delivery_ui.rs` vs `#83` | Medium | Static HDR mastering-display (`mdcv`) and content-light (`clli`) metadata retention and MOV tag QC. Adds `hdr_metadata`/`color.hdr.metadata` under `PROJECT_SCHEMA=2` (breaks rollback to `v0.1.0`). |
| 47 | [#86](https://github.com/michaelmonetized/editbay/pull/86) | `craft/video-dnx-masters` -> `craft/video-hdr-metadata` | No | `+1257/-42` (13f) | CodeRabbit: SUCCESS (no GHA) | `delivery_ui.rs`, `lib.rs`, `preview.rs` vs `#79`; `delivery_ui.rs` vs `#83` | Medium | Native DNxHR HQX 10-bit 4:2:2 MOV and MXF OP1a masters with 48 kHz PCM24 QC. Software tests + independent PCM24 checks passed; no external NLE or full MXF conformance proof. |

### Wave 2C: Shared UI & Keyboard Authoring Stack (`#71`–`#73`, `#79`, 4 PRs)

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Verification Notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 48 | [#71](https://github.com/michaelmonetized/editbay/pull/71) | `craft/shared-ui` -> `stack/release-package` | No | `+1914/-57` (6f) | CodeRabbit: SUCCESS (no GHA) | None vs `#69`/`#78` | Low | Compact selection-aware clip property fields with units, mixed reset, 100/150/200% scale bounds, and transactional one-undo previews (UI-02/03). 8/8 focused tests passed. |
| 49 | [#72](https://github.com/michaelmonetized/editbay/pull/72) | `craft/shared-ui-timeline` -> `craft/shared-ui` | No | `+601/-0` (4f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Low | Direct timeline body/edge drag handles, snapping, and keyboard nudges for Move/Trim/Slip/Roll/Slide (VIDEO-02). Covered by descendant `#73`'s 25/25 focused tests (no separate middle-commit test run). |
| 50 | [#73](https://github.com/michaelmonetized/editbay/pull/73) | `craft/shared-ui-workspaces` -> `craft/shared-ui-timeline` | No | `+1100/-316` (10f) | CodeRabbit: SUCCESS (no GHA) | None vs base | Medium | Saved Edit/Color/Audio/Delivery workspaces with movable/tabbed/floating panels, protected program monitor, and `F6` focus cycling (UI-01/VIDEO-01). **Hazard**: adds `layouts` to `Preferences` (`schema=1`, `deny_unknown_fields`) without `skip_serializing_if`, breaking `workspace.json` load on rollback to `v0.1.0`. 25/25 focused tests passed; native monitor-change/playback untested. |
| 51 | [#79](https://github.com/michaelmonetized/editbay/pull/79) | `craft/keyboard-access` -> `craft/shared-ui-workspaces` | No | `+3724/-427` (19f) | CodeRabbit: SUCCESS (no GHA) | `lib.rs`, `preview.rs` vs `#77`; +`delivery_ui.rs` vs `#86` | Medium | Pointer-free keyboard timeline authoring (`F8`, `Ctrl+F6`, arrows, Page Up/Down) and AccessKit metadata (UI-05). Headless AccessKit unit tests only (no live Orca/AT-SPI or OS file-chooser accessibility proof). |

### Wave 3: Draft PRs Requiring Completion / Integration Before Merge (`#81`, `#83`, `#87`, `#88`, 4 PRs)

| Order | PR | Branch -> Base | Draft | Size | CI Status | Conflicts | Risk | What It Does & Blocking Verification Gaps |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 52 | [#81](https://github.com/michaelmonetized/editbay/pull/81) | `craft/keyboard-video-prerequisite` -> `craft/keyboard-access` | **Yes (Draft)** | `+41502/-29` (112f) | CodeRabbit: SUCCESS (no GHA) | Reconciles `#79` + `#77`; behind `#80`–`#86` | High | Integration merge combining `#77` (`video-multicam`) with `#79` (`keyboard-access`). **Blocker**: draft-only merge commit with zero runtime build/test execution; superseded if `#71`–`#79` rebase onto `#86`. |
| 53 | [#83](https://github.com/michaelmonetized/editbay/pull/83) | `craft/keyboard-video-fields` -> `craft/keyboard-video-prerequisite` | **Yes (Draft)** | `+2021/-224` (7f) | CodeRabbit: SUCCESS (no GHA) | `delivery_ui.rs` vs `#80`–`#88` | High | Adds keyboard names, focus, validation, and AccessKit numeric steps (`SetValue`/`Increment`/`Decrement`) to caption, multicam, scope, and delivery panels. **Blockers**: draft; conflicts in `delivery_ui.rs`; test evidence split across two commits (11 tests at `dcba363` + 1 at `25a79e4`, not one unified run); lacks HDR/ICC/DNxHR controls and live screen-reader proof. |
| 54 | [#87](https://github.com/michaelmonetized/editbay/pull/87) | `craft/video-hevc-mp4` -> `craft/video-dnx-masters` | **Yes (Draft)** | `+784/-72` (15f) | CodeRabbit: SUCCESS (no GHA) | `bin/editbay` vs `release/v0.1.0-prep`; `delivery_ui.rs` vs `#83`; `reader.c` vs `#69` | High | Explicit HEVC Main8 SDR MP4 delivery and pre-worker refusal of unavailable Main10; also catches `bin/editbay` and `install.rs` up with all 7 post-RC9 CLI subcommands. **Blockers**: draft; native Main8 export cohort was interrupted with zero terminal receipts or outputs; Main10 unavailable. |
| 55 | [#88](https://github.com/michaelmonetized/editbay/pull/88) | `craft/video-vp9-webm` -> `craft/video-hevc-mp4` | **Yes (Draft)** | `+288/-59` (9f) | CodeRabbit: SUCCESS (no GHA) | `bin/editbay` vs `release/v0.1.0-prep`; `delivery_ui.rs` vs `#83`; `reader.c` vs `#69` | High | VP9 Profile2 WebM with Opus audio and integral-millisecond picture clock policy. **Blockers**: draft; model, Clippy, CLI build, native VP9 exports, and independent WebM checks all interrupted/pending with no current terminal receipts. |
