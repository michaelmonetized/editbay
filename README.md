# EditBay

EditBay is a native Rust non-linear video editor (NLE) for Linux and Omarchy (`x86_64` and `ARM64`), built offline-first under the MIT license. It combines linked picture/sound timeline editing, Vulkan GPU compositing, PipeWire realtime audio, FFmpeg media processing, checked H.264/AAC MP4, ProRes 4444/PCM MOV, and lossless MOV delivery, crash-safe recovery, and scoped MCP automation.

[Quickstart](#quickstart) · [Current Scope](#current-scope) · [Architecture](#architecture) · [Prerequisites](#prerequisites) · [Installed Bundle](#installed-bundle) · [Keyboard Shortcuts](#keyboard-shortcuts) · [Data Safety Guarantees](#data-safety-guarantees) · [Troubleshooting](#troubleshooting) · [Documentation](#documentation)

> **Current Repository Status**: The Rust workspace and shipping-candidate source code live on branch `release/v0.1.0-prep` (built directly on [PR #69](https://github.com/michaelmonetized/editbay/pull/69), `fix/intelpro-picture-conversion` / `bf0c87a`, on top of the RC9 stack) while the initial PR stack is triaged for merge to `master`. Clone or switch to `release/v0.1.0-prep` to build and run EditBay today; see [drafts/pr-triage.md](drafts/pr-triage.md) and [drafts/release-notes.md](drafts/release-notes.md).

## Quickstart

### Track 1: 5-Minute Source Tryout

1. **Clone the runnable release branch** (or switch if you already cloned `master`):
   ```sh
   git clone -b release/v0.1.0-prep https://github.com/michaelmonetized/editbay.git
   cd editbay
   # If you already cloned master:
   # git fetch origin && git checkout release/v0.1.0-prep
   ```

2. **Check host prerequisites** (strictly read-only by default):
   ```sh
   ./scripts/doctor.sh --mode source
   ```

3. **Build the workspace with locked dependencies** (keep temp fixtures inside the checkout):
   ```sh
   mkdir -p artifacts/tmp
   export TMPDIR="$PWD/artifacts/tmp"
   cargo build --workspace --locked
   ```

4. **Run a zero-media CLI + crash-recovery smoke test** (works immediately with no video files):
   ```sh
   ./target/debug/editbay new ./artifacts/tmp/demo.editbay "First Cut"
   ./target/debug/editbay info ./artifacts/tmp/demo.editbay
   ./target/debug/editbay checkpoint ./artifacts/tmp/demo.editbay ./artifacts/tmp/recovery
   ./target/debug/editbay recoveries ./artifacts/tmp/recovery
   # Recover the newest checkpoint into a separate independent project file:
   CKPT="$(ls -t ./artifacts/tmp/recovery/*/*.checkpoint | head -n 1)"
   ./target/debug/editbay recover "$CKPT" ./artifacts/tmp/demo-recovered.editbay
   ```

5. **Launch the native desktop studio**:
   ```sh
   ./target/debug/editbay-studio ./artifacts/tmp/demo.editbay
   ```

6. **Ingest media and run checked CLI export** (`editbay new` and `editbay ingest` register sources without creating a composition; author and save a timeline cut in `editbay-studio` — or via `editbay timeline` / `editbay build-job` — before reading its composition UUID from `editbay info`):
   ```sh
   ./target/debug/editbay probe-media /path/to/camera.mp4
   ./target/debug/editbay ingest ./artifacts/tmp/demo.editbay /path/to/camera.mp4 0,1
   # After creating and saving a timeline composition, read its UUID from `editbay info`:
   ./target/debug/editbay export-profile ./artifacts/tmp/demo.editbay <COMPOSITION_UUID> ./artifacts/tmp/out.mp4 h264_mp4
   ```

> **Startup note**: `./bin/editbay` and `./bin/editbay-mcp` are Cargo development wrappers (`cargo run --quiet --locked`). For instant startup without Cargo overhead, invoke `./target/release/editbay`, `./target/release/editbay-studio`, or an installed bundle (`~/.local/opt/editbay/current/bin/editbay`).

### Track 2: Installed Bundle and Desktop Setup

See [Installed Bundle](#installed-bundle) below to pack a checksum-pinned bundle with `editbay-install`, install it atomically with rollback support, and wire `~/.local/bin/editbay`, `~/.local/bin/editbay-install`, the `.desktop` launcher, and `.editbay` MIME registration via [scripts/desktop-setup.sh](scripts/desktop-setup.sh).

### Track 3: Scoped Native MCP Agent Setup

`editbay-mcp` (`crates/editbay-automation`) is a **source-checkout binary** — it is **not** included in `editbay-install` bundles. Its startup arguments grant explicit file scope; RPC calls cannot access arbitrary paths outside the declared project and recovery directory.

```sh
# Fast prebuilt binary (recommended after `cargo build --release --locked -p editbay-automation`):
./target/release/editbay-mcp /path/to/project.editbay /path/to/recovery

# Or via the Cargo dev wrapper:
./bin/editbay-mcp /path/to/project.editbay /path/to/recovery
```

Current scoped MCP capabilities: document and frame-plan inspection, version-checked project rename/command groups, atomic undo/redo, and checkpoint/recovery inspection.

### First-Run Adoption Flow

```text
  git clone -b release/v0.1.0-prep
                |
                v
     ./scripts/doctor.sh  ------> reports missing pacman/Rust prereqs
                |
                v
   cargo build --workspace --locked   (or download verified v0.1.0 bundle)
                |
                v
   editbay-install pack / install ------> atomic ~/.local/opt/editbay/current
                |
                v
   ./scripts/desktop-setup.sh ----------> ~/.local/bin + .desktop + .editbay MIME
                |
                v
   Edit -> Auto-Checkpoint -> Checked H.264 / ProRes / Lossless Export
```

**Flow summary (plain text)**: Clone `release/v0.1.0-prep`, run `scripts/doctor.sh` to verify system packages and Rust >= 1.95, build with `cargo build --workspace --locked` (or verify a published bundle), install atomically under `~/.local/opt/editbay` with `editbay-install`, run `scripts/desktop-setup.sh` to create `~/.local/bin` symlinks and XDG desktop/MIME integration, then edit, checkpoint, and export.

## Current Scope

EditBay is local-first, offline, and MIT-licensed. Local opening, editing, recovery, and export never require an account, login, network connection, or subscription.

| Area | Works Today (`release/v0.1.0-prep` / RC9 + PR #69) | Roadmap / Staged Post-v0.1.0 PRs |
| --- | --- | --- |
| Editing | Linked A/V tracks, independent sound, append/insert/overwrite/split/trim/move/slip/roll/slide/ripple, rational conformance, one undo group per edit | Movable workspaces, direct timeline drag handles, multicam (`craft/*` PRs) |
| Finishing | Editable ASCII titles (`1`–`1024` chars), fades, placement, exposure/contrast/saturation, linear gain | Unicode/SRT/VTT captions, color scopes, HDR/ICC color (`craft/*` PRs) |
| Delivery | Checked H.264/AAC MP4, ProRes 4444/float-PCM MOV, lossless PNG RGBA8/float-PCM MOV (BT.709/sRGB SDR), exact range export, 8-job single-worker queue | DNxHR HQX MOV/MXF, HEVC MP4, VP9 WebM (`craft/*` PRs) |
| Playback | Native PipeWire 1.4+ RT ring callback + GPU preview (2h ARM64 receipt: `345,600,000` samples, `0` underruns, `0.194580 / 0.194913 ms` max drift, `145,344 KiB` / `~141.9 MiB` peak RSS) | Broader x86_64/GPU hardware matrix and physical display/audio timing qualification |
| Recovery & Portability | Atomic saves with writer locks, immutable checkpoints (`100/100` ARM64 kill/recover trials, input `p95 16.992 ms` / `max 23.458 ms`), portable `.editbay-media` archives | Cloud collaboration, role-based review links, team storage |
| Automation & Interchange | Scoped stdio MCP (`editbay-mcp`, source-only) + full JSON CLI | EDL/FCPXML/OTIO/AAF/OMF interchange & relink (`craft/video-workflows`) |
| Accessibility | Configurable workspace shortcuts (`Ctrl+N/O/S/Z`) and timeline hotkeys | Keyboard-only authoring & AccessKit controls (Issue #70 / UI-05 PRs; live screen-reader proof still open) |

**Measured limits & architecture note**:
- Full native qualification (2-hour audio, `100/100` recovery trials, GPU draw scheduling, and 3 owner-accepted real jobs) was recorded on **ARM64 Omarchy** (see [docs/SHIPPING_CANDIDATE.md](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/SHIPPING_CANDIDATE.md) and [gates.json](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/evidence/shipping-candidate/gates.json)). On **x86_64**, PR #69 passed `274/274` workspace tests, guarded narrow-picture Memcheck verification, and local install verification, but has not undergone full native hardware qualification.
- Disclosed ARM64 RC9 limits: the frozen 2-hour diagnostics recorder retried `4` disk-write errors (`strict_zero_retry_check_passed: false`; full `70,869`-observation trace independently audited); post-rollback GPU stream playback drew `896/900` frames with `4` catch-up skips (`p95 13.603 ms` vs initial `900/900` `p95 9.053 ms`); whole-source video indexing and workspace catalog scanning are each bounded to `500,000` entries.

## Architecture

```text
+-------------------+   +-------------------+   +-----------------------+
|  editbay-studio   |   |    editbay CLI    |   |  editbay-mcp (stdio)  |
|  (eframe / wgpu)  |   |  (JSON commands)  |   |  (scoped automation)  |
+---------+---------+   +---------+---------+   +-----------+-----------+
          |                       |                         |
          +-----------------------+-------------------------+
                                  |
                                  v
            +-------------------------------------------+
            |               editbay-core                |
            |  Typed Schema 2 Document, Rational Time,  |
            |  Revision-Checked Commands, Atomic Saves, |
            |  Immutable Checkpoints & Portable Archive |
            +---------------------+---------------------+
                                  |
       +--------------------------+--------------------------+
       |                          |                          |
       v                          v                          v
+--------------+        +-------------------+       +-----------------+
| editbay-media|        |  editbay-render   |       |  editbay-audio  |
| Isolated C11 |        |  Shared FP16/FP32 |       | Supervised RT   |
| FFmpeg Decode|        |  wgpu Compositor  |       | PipeWire 1.4+   |
| & QC Encode  |        |  (Preview=Export) |       | Sound Ring      |
+--------------+        +-------------------+       +-----------------+
```

**Architecture summary (plain text)**: Three frontends — the native desktop app (`editbay-studio`), the JSON CLI (`editbay`), and the source-only scoped MCP server (`editbay-mcp`) — all drive the same `editbay-core` typed Schema 2 document and revision-checked command engine, which owns atomic saves, immutable recovery checkpoints, and portable archives. Heavy media work runs off the UI thread across supervised native workers: `editbay-media` (C11 FFmpeg decode/encode and output QC), `editbay-render` (shared FP16/FP32 `wgpu` compositor used identically by preview and export), and `editbay-audio` (supervised realtime PipeWire 1.4+ output ring).

## Prerequisites

### Arch Linux and Omarchy

Install all verified build and runtime dependencies in one command:

```sh
sudo pacman -S --needed \
  rust pkgconf base-devel clang \
  ffmpeg pipewire dbus alsa-lib \
  ttf-liberation vulkan-icd-loader xdg-desktop-portal
```

Also install the matching Vulkan driver package for your GPU if not already present (for example `vulkan-intel`, `vulkan-radeon`, or `nvidia-utils`).

### Exact Verified Requirements

- **Rust toolchain**: `rustc >= 1.95` (Rust edition `2024`) and `cargo`.
- **C/C++ and bindgen toolchain**: C11 compiler (`cc` from `base-devel`), `pkg-config` (`pkgconf`), and `clang` / `libclang.so` (required by `bindgen`/`clang-sys` for `pipewire-sys` and `libspa-sys`).
- **Five FFmpeg development libraries**: `libavformat`, `libavcodec`, `libavutil`, `libswscale`, and `libswresample` plus the `ffmpeg` and `ffprobe` CLIs (all provided by Arch's standard `ffmpeg` package; no legacy FFmpeg 5 pin).
- **Audio libraries**: `libpipewire-0.3 >= 1.4.0`, `libspa-0.2` (`pipewire`), `dbus-1` (`dbus`, for realtime audio thread priority), and `alsa` (`alsa-lib`).
- **Runtime desktop & fonts**: Vulkan ICD + `/dev/dri/renderD*`, Wayland or X11 display session, `xdg-desktop-portal` (native file chooser), and `LiberationSans-Regular.ttf` (`ttf-liberation` or repo `assets/liberation/LiberationSans-Regular.ttf`).
- **Disk and compile expectations**: Plan for at least `5 GiB` free disk space before compiling from source (`[profile.dev]` sets `debug = 0` with `opt-level = 2/3` on core/audio/font crates and incremental compilation enabled locally; `[profile.release]` uses `lto = "thin"` and `codegen-units = 1`).
- **Optional bundle packing (`editbay-install pack`)**: Requires `pacman`, `ldd`, `/usr/share/pipewire/client.conf`, and `/usr/share/licenses/{spdx,common}`.

Verify your machine at any time with `./scripts/doctor.sh` (read-only O(1) checks by default).

## Installed Bundle

`editbay-install` packages `editbay-studio`, `editbay-cli`, `editbay-install`, their resolved native library closure, PipeWire/SPA modules, host audio config fragments, `LiberationSans-Regular.ttf`, and Rust/native license notices into a SHA-256-verified bundle with atomic `current`/`previous` rollback.

### Pack and Install Locally (From Source Checkout)

Run `editbay-install pack` from the **source repository root** with Cargo dependencies already cached (`cargo fetch --locked`) and a **non-existent destination directory**:

```sh
mkdir -p ./artifacts
cargo build --release --locked --bin editbay --bin editbay-studio --bin editbay-install
./target/release/editbay-install pack target/release ./artifacts/editbay-local 0.1.0-local
MANIFEST_SHA="$(sha256sum ./artifacts/editbay-local/manifest.json | awk '{print $1}')"
./target/release/editbay-install install ./artifacts/editbay-local "$HOME/.local/opt/editbay" "$MANIFEST_SHA"
```

*(For downloaded GitHub Release bundles, never self-attest `manifest.json` — verify the archive against `SHA256SUMS` and pass the published release manifest SHA-256 directly; see [drafts/release-notes.md](drafts/release-notes.md).)*

### Link onto `PATH` and Register Desktop / MIME Entry

```sh
./scripts/desktop-setup.sh --prefix "$HOME/.local/opt/editbay"
# Add ~/.local/bin to PATH if not already set, then verify:
"$HOME/.local/bin/editbay" --version
```

`scripts/desktop-setup.sh` runs strictly unprivileged (no `sudo`), verifies bundle confinement and integrity, links `~/.local/bin/editbay` and `~/.local/bin/editbay-install` through `<prefix>/current/bin/*` (so future updates and rollbacks take effect automatically), installs `~/.local/share/applications/editbay.desktop`, and registers `*.editbay` under `~/.local/share/mime/packages/editbay.xml`.

### Verify, Roll Back, or Remove Desktop Integration

```sh
# Verify installed bundle integrity:
editbay-install verify "$HOME/.local/opt/editbay"

# Roll back atomically to the previous version (projects and recovery stay untouched):
editbay-install rollback "$HOME/.local/opt/editbay"

# Remove ~/.local/bin symlinks and .desktop/MIME files (preserves ~/.local/opt/editbay and projects):
./scripts/desktop-setup.sh --prefix "$HOME/.local/opt/editbay" --uninstall
```

## Keyboard Shortcuts

Workspace shortcuts are customizable in Settings (`Ctrl+A`, `Ctrl+C`, `Ctrl+V`, and `Ctrl+X` remain reserved for text selection and the clipboard). History and single-key timeline shortcuts pause automatically while typing in text fields.

| Scope | Shortcut | Action |
| --- | --- | --- |
| Workspace | `Ctrl+N` | New project |
| Workspace | `Ctrl+O` | Open project |
| Workspace | `Ctrl+S` | Save project |
| Workspace | `Ctrl+Shift+S` | Save project as new file |
| Workspace | `Ctrl+Z` | Undo last edit group |
| Workspace | `Ctrl+Shift+Z` | Redo |
| Timeline | `I` | Mark source In |
| Timeline | `O` | Mark source Out |
| Timeline | `E` | Append marked range to timeline |
| Timeline | `W` | Insert marked range at record frame |
| Timeline | `S` | Split selected clip at record frame |
| Timeline | `Delete` | Remove selected clip |

## Data Safety Guarantees

- **Original media and existing outputs are never overwritten**: `new`, `recover`, `archive`, `migrate`, and all export commands refuse to clobber an existing destination path and never mutate source footage.
- **Atomic saves with writer locks**: Saves write atomically with file locks and reject stale concurrent edits instead of silently overwriting another writer.
- **Immutable crash recovery**: Checkpoints under `~/.local/state/editbay/recovery` are integrity-checked and immutable; recovering a checkpoint always creates a separate independent `.editbay` copy and keeps corrupt files visible alongside older valid checkpoints.
- **Non-destructive install and rollback**: `editbay-install install` and `rollback` stage and verify every file before atomically switching `current`; corrupt updates abort before switching, and user projects, preferences, and recovery checkpoints are never touched.
- **Offline and local-first**: Zero telemetry, zero login wall, zero subscription dependency.

## Troubleshooting

- **Cloned `master` and `Cargo.toml` is missing**: The Rust codebase is currently on `release/v0.1.0-prep` while Wave 1 is triaged. Run `git checkout release/v0.1.0-prep`.
- **`PipeWire 1.4.0 development libraries are required` during build**: Upgrade Arch package `pipewire` to `>= 1.4.0` and ensure `pkgconf` is installed. Run `./scripts/doctor.sh --mode source` to confirm `libpipewire-0.3 >= 1.4.0` and `libspa-0.2`.
- **`bindgen` / `libclang` or `dbus-1` or FFmpeg build failures**: Install `clang`, `dbus`, and `ffmpeg` (`sudo pacman -S --needed clang dbus ffmpeg alsa-lib pkgconf base-devel`). Confirm all five FFmpeg libraries (`libavformat`, `libavcodec`, `libavutil`, `libswscale`, `libswresample`) resolve via `pkg-config`.
- **x86_64 crash decoding narrow videos**: Do **not** build x86_64 from `stack/release-package` (`#67`); always build from `release/v0.1.0-prep` or a branch including [PR #69](https://github.com/michaelmonetized/editbay/pull/69) (`bf0c87a`).
- **Missing title font on source runs**: `./bin/editbay` on `release/v0.1.0-prep` automatically defaults `EDITBAY_TITLE_FONT` to `assets/liberation/LiberationSans-Regular.ttf` when unset or empty. If running `target/debug/editbay-studio` directly without system `ttf-liberation`, export `EDITBAY_TITLE_FONT="$PWD/assets/liberation/LiberationSans-Regular.ttf"`.
- **Window fails to open or no native file picker**: Confirm a Vulkan driver + `vulkan-icd-loader`, an active Wayland/X11 session (`WAYLAND_DISPLAY` or `DISPLAY`), and `xdg-desktop-portal` are running (`./scripts/doctor.sh`).
- **Audio playback fails or underruns**: Ensure PipeWire is active (`systemctl --user status pipewire`). For sustained low-latency speaker playback setup, see [docs/NATIVE_AUDIO_SETUP.md](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/NATIVE_AUDIO_SETUP.md).
- **`editbay: command not found` after `editbay-install install`**: Run `./scripts/desktop-setup.sh --prefix "$HOME/.local/opt/editbay"` and add `export PATH="$HOME/.local/bin:$PATH"` to your shell profile.
- **`editbay -V` exits with an error on RC9 and current `release/v0.1.0-prep` packed bundles**: Use `editbay --version` on packed bundles (source-tree `./bin/editbay -V` on `release/v0.1.0-prep` translates `-V` to `--version`, and the Rust `editbay-cli` fix is tracked for `v0.1.0` tagging).
- **Low `/tmp` or disk space during tests/builds**: Keep temporary files inside the checkout (`mkdir -p artifacts/tmp && export TMPDIR="$PWD/artifacts/tmp"`) and confirm `>= 5 GiB` free on `$HOME` via `./scripts/doctor.sh`.

## Documentation

### Adoption and Release Planning (On `master`)

- [Open PR and Issue Triage (55 PRs, Merge Runbook)](drafts/pr-triage.md)
- [v0.1.0 Release Notes Draft and Pre-Tag Checklist](drafts/release-notes.md)
- [Host Prerequisite Preflight Script](scripts/doctor.sh)
- [User Desktop and PATH Setup Script](scripts/desktop-setup.sh)
- [GitHub Releases](https://github.com/michaelmonetized/editbay/releases)

### Engineering and Qualification Docs (Pinned to Shipping Candidate `bf0c87a`)

- [Shipping Candidate Specification & Qualification](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/SHIPPING_CANDIDATE.md)
- [Complete Implementation Roadmap](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/ROADMAP.md)
- [Implementation Status and Validation](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/IMPLEMENTATION_STATUS.md)
- [Rust Architecture](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/ARCHITECTURE.md)
- [Your Local Workspace](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/LOCAL_WORKSPACE.md)
- [Native Audio Preparation](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/NATIVE_AUDIO_SETUP.md)
- [Native Automation (MCP)](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/AUTOMATION.md)
- [Release Criteria](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/RELEASE_CRITERIA.md)
- [Migration and Adoption](https://github.com/michaelmonetized/editbay/blob/bf0c87a/docs/MIGRATION_AND_GTM.md)
