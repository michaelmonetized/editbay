#!/usr/bin/env bash
# Local CI verification suite for EditBay (michaelmonetized/editbay).
# Headless, OOM-safe (5.7 GB RAM / zram), fail-closed (zero GitHub Actions).
#
# Recommended invocation (handles /tmp/fleet-ci-heavy.lock, RAM/swap guard,
# cgroup v2 MemoryHigh=2560M / MemoryMax=3200M ceiling, and logging; pass
# --build-timeout 2400 [minimum 1800] on cold or temp-clone runs):
#   ~/Projects/fleet-ci/run-ci.sh --no-pull ~/Projects/editbay
#
# Standalone invocation should serialize heavy Rust builds externally (do NOT
# self-lock inside this script, or run-ci.sh would deadlock):
#   flock -o -w 600 /tmp/fleet-ci-heavy.lock nice -n 10 bash scripts/ci-local.sh
set -euo pipefail

unset CDPATH GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR \
  GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_PREFIX \
  DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS \
  HYPRLAND_INSTANCE_SIGNATURE SWAYSOCK \
  PYTHONPATH PYTHONSTARTUP PYTHONUSERBASE

# Scrub any ambient EDITBAY_* overrides so tests never write outside CI_WORK
# or inherit stale local receipt/runtime bindings.
for _eb_var in "${!EDITBAY_@}"; do
  unset "$_eb_var"
done
unset _eb_var

export PYTHONDONTWRITEBYTECODE=1

usage() {
  cat <<'USAGE'
Usage: scripts/ci-local.sh [options]

Run EditBay's headless, OOM-safe, fail-closed local CI verification suite:
  1. Shell syntax checks (bash -n) on scripts/*.sh and bin/*
  2. cargo fmt --all -- --check
  3. cargo clippy --locked --all-targets -- -D warnings (12 default workspace crates)
  4. Unified default-members cargo test (3-step OOM-safe build/link/run;
     external CPU-lavapipe receipt tests are #[ignore]; run manually under the
     receipt harness with `-- --ignored --skip hevc_main10`)
  5. cargo build --locked (12 default workspace crates)
  6. Fail-closed gitleaks override/pin check + secret scan (HEAD commit history, staged, working tree)

Options:
  --frozen        Pass --frozen (--locked --offline) to Cargo
  -h, --help      Show this help and exit

Environment overrides (pass through fleet-ci/run-ci.sh):
  FLEET_CI_REPO_DIR         Override target repository root (non-symlink)
  FLEET_CI_CARGO_OFFLINE=1  Equivalent to --frozen
  CARGO_BUILD_JOBS          Parallel Cargo jobs (default: 2 if >=2560MB avail, else 1;
                            capped to 1 on heavy test-link & build stages unless set)
  RUST_TEST_THREADS         Parallel test threads (default: 2)
  RAYON_NUM_THREADS         Rayon worker threads (default: 2)
  TOKIO_WORKER_THREADS      Tokio worker threads (default: 2)
USAGE
}

die() {
  printf 'ERROR [ci-local]: %s\n' "$*" >&2
  exit 1
}

die_usage() {
  printf 'ERROR [ci-local]: %s\n' "$*" >&2
  exit 2
}

require_pos_int() {
  local name="$1" val="$2"
  [[ "$val" =~ ^[1-9][0-9]*$ ]] || die "$name must be a positive integer (got '$val')"
}

bootstrap_path() {
  local new_path="" entry
  local -a preferred=(
    "$HOME/.local/bin"
    "$HOME/.vite-plus/bin"
    "$HOME/.bun/bin"
    "$HOME/.cargo/bin"
    "$HOME/.local/share/pnpm"
    "$HOME/.local/share/mise/shims"
  )
  for entry in "${preferred[@]}"; do
    if [[ -d "$entry" ]]; then
      case ":${new_path}:" in
        *":$entry:"*) ;;
        *) new_path="${new_path:+$new_path:}$entry" ;;
      esac
    fi
  done
  local -a old_entries=()
  IFS=':' read -r -a old_entries <<< "${PATH:-}"
  for entry in "${old_entries[@]}"; do
    [[ -n "$entry" ]] || continue
    case ":${new_path}:" in
      *":$entry:"*) ;;
      *) new_path="${new_path:+$new_path:}$entry" ;;
    esac
  done
  export PATH="$new_path"
}

mem_field_mb() {
  local key="$1"
  if [[ -r /proc/meminfo ]]; then
    awk -v k="${key}:" '$1 == k { printf "%d\n", int($2 / 1024); found=1; exit } END { if (!found) print 0 }' /proc/meminfo
  else
    printf '0\n'
  fi
}

CARGO_OFFLINE=0
case "${FLEET_CI_CARGO_OFFLINE:-0}" in
  0) CARGO_OFFLINE=0 ;;
  1) CARGO_OFFLINE=1 ;;
  *) die "FLEET_CI_CARGO_OFFLINE must be 0 or 1 (got '${FLEET_CI_CARGO_OFFLINE}')" ;;
esac

while (( $# > 0 )); do
  case "$1" in
    --frozen) CARGO_OFFLINE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die_usage "Unknown option: $1 (use --help for usage)" ;;
  esac
done

[[ -n "${HOME:-}" && -d "$HOME" ]] || die "HOME must be an existing directory"
CANON_HOME="$(realpath -e -- "$HOME")"

bootstrap_path

SCRIPT_SOURCE="${BASH_SOURCE[0]}"
[[ -f "$SCRIPT_SOURCE" && ! -L "$SCRIPT_SOURCE" ]] || die "Refusing missing or symlinked script path: $SCRIPT_SOURCE"
SCRIPT_PARENT="$(dirname -- "$SCRIPT_SOURCE")"
[[ -d "$SCRIPT_PARENT" && ! -L "$SCRIPT_PARENT" ]] || die "Refusing symlinked script directory: $SCRIPT_PARENT"
SCRIPT_DIR="$(CDPATH= cd -- "$SCRIPT_PARENT" && pwd -P)"

if [[ -n "${FLEET_CI_REPO_DIR:-}" ]]; then
  repo_arg="$FLEET_CI_REPO_DIR"
  while [[ "$repo_arg" != "/" && "$repo_arg" == */ ]]; do
    repo_arg="${repo_arg%/}"
  done
  [[ -d "$repo_arg" && ! -L "$repo_arg" ]] \
    || die "FLEET_CI_REPO_DIR must be an existing non-symlink directory: $FLEET_CI_REPO_DIR"
  REPO_DIR="$(realpath -e -- "$repo_arg")"
else
  REPO_DIR="$(realpath -e -- "$SCRIPT_DIR/..")"
fi

cd -- "$REPO_DIR"
[[ -f Cargo.toml && ! -L Cargo.toml ]] || die "Cargo.toml missing or symlink in $REPO_DIR"

# Fail-fast required tools (all native build, test, and secret-scan tools fail closed)
for tool in bash sh cargo git python3 cc pkg-config ffmpeg ffprobe gitleaks sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || die "Required tool not found on PATH: $tool"
done
cargo fmt --version >/dev/null 2>&1 || die "rustfmt component not available (cargo fmt --version failed)"
cargo clippy --version >/dev/null 2>&1 || die "clippy component not available (cargo clippy --version failed)"

# Disk-backed TMPDIR strictly inside canonical $HOME (avoid RAM-backed /tmp tmpfs
# and satisfy EditBay tests asserting temp paths start under /home).
CI_TMPDIR=""
CI_WORK=""
CLEANUP_DONE=0
cleanup() {
  local rc=$?
  if (( CLEANUP_DONE == 1 )); then
    return "$rc"
  fi
  CLEANUP_DONE=1
  set +e
  if [[ -n "${CI_WORK:-}" && -d "$CI_WORK" ]]; then
    rm -rf -- "$CI_WORK"
  fi
  if [[ -n "${CI_TMPDIR:-}" && -d "$CI_TMPDIR" ]]; then
    rm -rf -- "$CI_TMPDIR"
  fi
  return "$rc"
}
on_signal() {
  local sig_rc="$1"
  trap - INT TERM HUP
  cleanup
  exit "$sig_rc"
}
trap cleanup EXIT
trap 'on_signal 130' INT
trap 'on_signal 143' TERM
trap 'on_signal 129' HUP

use_caller_tmp=0
if [[ -n "${TMPDIR:-}" ]]; then
  tmp_arg="$TMPDIR"
  while [[ "$tmp_arg" != "/" && "$tmp_arg" == */ ]]; do
    tmp_arg="${tmp_arg%/}"
  done
  if [[ -d "$tmp_arg" && ! -L "$tmp_arg" ]]; then
    canon_tmp="$(realpath -e -- "$tmp_arg")"
    if [[ "$canon_tmp" == "$CANON_HOME/"* ]]; then
      export TMPDIR="$canon_tmp"
      use_caller_tmp=1
    fi
  fi
fi
if (( use_caller_tmp == 0 )); then
  [[ ! -L "$CANON_HOME/.cache" ]] || die "Refusing symlink cache directory: $CANON_HOME/.cache"
  mkdir -p "$CANON_HOME/.cache"
  old_umask="$(umask)"
  umask 077
  CI_TMPDIR="$(mktemp -d "$CANON_HOME/.cache/editbay-ci.XXXXXX")"
  umask "$old_umask"
  export TMPDIR="$CI_TMPDIR"
fi
export TMP="$TMPDIR"
export TEMP="$TMPDIR"

old_umask="$(umask)"
umask 077
CI_WORK="$(mktemp -d "$TMPDIR/editbay-work.XXXXXX")"
mkdir -p -m 700 -- \
  "$CI_WORK/tmp" \
  "$CI_WORK/wt-scan" \
  "$CI_WORK/xdg/cache" \
  "$CI_WORK/xdg/state" \
  "$CI_WORK/xdg/config" \
  "$CI_WORK/xdg/data" \
  "$CI_WORK/xdg/runtime"
EMPTY_IGNORE="$CI_WORK/empty.gitleaksignore"
: > "$EMPTY_IGNORE"
umask "$old_umask"

# Isolate XDG state/cache/runtime so CI never touches ~/.cache/editbay,
# ~/.local/state/editbay, or live /run/user/$UID sockets.
export XDG_CACHE_HOME="$CI_WORK/xdg/cache"
export XDG_STATE_HOME="$CI_WORK/xdg/state"
export XDG_CONFIG_HOME="$CI_WORK/xdg/config"
export XDG_DATA_HOME="$CI_WORK/xdg/data"
export XDG_RUNTIME_DIR="$CI_WORK/xdg/runtime"

# 5.7 GB RAM / zram-safe Cargo defaults. Never inject custom RUSTFLAGS so existing
# warm target/ caches stay valid.
export CARGO_TERM_COLOR="${CARGO_TERM_COLOR:-never}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-2}"
export RAYON_NUM_THREADS="${RAYON_NUM_THREADS:-2}"
export TOKIO_WORKER_THREADS="${TOKIO_WORKER_THREADS:-2}"
require_pos_int "RUST_TEST_THREADS" "$RUST_TEST_THREADS"
require_pos_int "RAYON_NUM_THREADS" "$RAYON_NUM_THREADS"
require_pos_int "TOKIO_WORKER_THREADS" "$TOKIO_WORKER_THREADS"

USER_SET_BUILD_JOBS=0
if [[ -n "${CARGO_BUILD_JOBS:-}" ]]; then
  require_pos_int "CARGO_BUILD_JOBS" "$CARGO_BUILD_JOBS"
  USER_SET_BUILD_JOBS=1
else
  avail_mb="$(mem_field_mb MemAvailable)"
  if [[ "$avail_mb" =~ ^[0-9]+$ ]] && (( avail_mb >= 2560 )); then
    CARGO_BUILD_JOBS=2
  else
    CARGO_BUILD_JOBS=1
  fi
fi
export CARGO_BUILD_JOBS

if [[ "${FLEET_CI_TEMP_CLONE:-0}" == "1" && -z "${CARGO_INCREMENTAL:-}" ]]; then
  export CARGO_INCREMENTAL=0
fi

declare -a cargo_lock_args=(--locked)
if (( CARGO_OFFLINE == 1 )); then
  cargo_lock_args=(--frozen)
fi

stages_run=0
run_stage() {
  local label="$1"
  shift
  local start_s="$SECONDS"
  printf '\n=== [ci-local] %s ===\n' "$label"
  "$@"
  local elapsed=$((SECONDS - start_s))
  stages_run=$((stages_run + 1))
  printf -- '--- [ci-local] %s OK (%ds) ---\n' "$label" "$elapsed"
}

run_heavy_link_cmd() {
  if (( USER_SET_BUILD_JOBS == 0 )); then
    CARGO_BUILD_JOBS=1 "$@"
  else
    "$@"
  fi
}

printf '[ci-local] repo=%s cargo=%s jobs=%s test_threads=%s lock=%s tmpdir=%s mem_avail=%sMB swap_free=%sMB\n' \
  "$REPO_DIR" "$(cargo --version)" "$CARGO_BUILD_JOBS" "$RUST_TEST_THREADS" \
  "${cargo_lock_args[*]}" "$TMPDIR" \
  "$(mem_field_mb MemAvailable)" "$(mem_field_mb SwapFree)"

# Stage 1: Shell syntax checks on required and discovered repo scripts and launchers
check_shell_syntax() {
  local -a required_sh=(
    scripts/ci-local.sh
    scripts/doctor.sh
    scripts/desktop-setup.sh
    bin/editbay
    bin/editbay-mcp
  )
  local -A checked=()
  local s
  for s in "${required_sh[@]}"; do
    [[ -f "$s" && ! -L "$s" ]] || die "Missing or symlinked script: $s"
    printf 'bash -n -- %s\n' "$s"
    bash -n -- "$s"
    checked["$s"]=1
  done
  shopt -s nullglob
  for s in scripts/*.sh; do
    [[ -z "${checked[$s]:-}" ]] || continue
    [[ -f "$s" && ! -L "$s" ]] || die "Refusing non-regular or symlinked script: $s"
    printf 'bash -n -- %s\n' "$s"
    bash -n -- "$s"
  done
  shopt -u nullglob
}
run_stage "shell syntax check (scripts/*.sh, bin/*)" check_shell_syntax

# Stage 2: Formatting check (matches AGENTS.md)
run_stage "cargo fmt --all -- --check" cargo fmt --all -- --check

# Stage 3: Strict Clippy on all 12 default workspace crates (vendored eframe/egui-winit
# are compiled as dependencies rather than lint-denied here).
run_stage "cargo clippy (${cargo_lock_args[*]} --all-targets -- -D warnings)" \
  cargo clippy "${cargo_lock_args[@]}" --all-targets -- -D warnings

# Stage 4: Unified default-members test build/link/run (avoids per-package Cargo
# feature-unification duplication while keeping heavy binary linking strictly 1-at-a-time
# inside fleet-ci MemoryMax=3200M).
# Note: External CPU-lavapipe receipt tests in editbay-delivery and editbay-app are
# #[ignore]; run manually under the receipt harness with `-- --ignored --skip hevc_main10`.
run_stage "cargo test compile libs (${cargo_lock_args[*]} --lib --no-run)" \
  cargo test "${cargo_lock_args[@]}" --lib --no-run

run_stage "cargo test link targets (${cargo_lock_args[*]} --no-run)" \
  run_heavy_link_cmd cargo test "${cargo_lock_args[@]}" --no-run

run_stage "cargo test (${cargo_lock_args[*]} -- --test-threads=$RUST_TEST_THREADS)" \
  cargo test "${cargo_lock_args[@]}" -- --test-threads="$RUST_TEST_THREADS"

# Stage 5: Debug workspace build (capped to 1 job unless caller overrode)
run_stage "cargo build (${cargo_lock_args[*]})" \
  run_heavy_link_cmd cargo build "${cargo_lock_args[@]}"

# Stage 6: Fail-closed gitleaks override/pin policy + secret scan
# Never walks target/ or artifacts/. Rejects all .gitleaks.toml files, rejects any
# nested .gitleaksignore, strictly pins root .gitleaksignore to the 6 pre-existing
# r2-temporal SHA-256 digest false positives, and pins both evidence files' SHA-256
# and git blob OIDs so commit-less fingerprints cannot mask injected secrets.
is_git_repo_root() {
  local git_top canon_top
  git_top="$(git rev-parse --show-toplevel 2>/dev/null || true)"
  if [[ -n "$git_top" && -d "$git_top" ]]; then
    canon_top="$(realpath -e -- "$git_top")"
    if [[ "$canon_top" == "$REPO_DIR" ]]; then
      return 0
    fi
  fi
  return 1
}

check_gitleaks_policy() {
  local bad_toml
  bad_toml="$(find . \( -path './.git' -o -path './target' -o -path './artifacts' \) -prune \
    -o -name '.gitleaks.toml' -print)"
  if [[ -n "$bad_toml" ]]; then
    printf 'Refusing forbidden .gitleaks.toml override file(s):\n%s\n' "$bad_toml" >&2
    return 1
  fi

  local nested_ignore
  nested_ignore="$(find . \( -path './.git' -o -path './target' -o -path './artifacts' \) -prune \
    -o \( -name '.gitleaksignore' ! -path './.gitleaksignore' \) -print)"
  if [[ -n "$nested_ignore" ]]; then
    printf 'Refusing unexpected nested .gitleaksignore file(s):\n%s\n' "$nested_ignore" >&2
    return 1
  fi

  [[ -f .gitleaksignore && ! -L .gitleaksignore ]] \
    || die "Expected regular non-symlink .gitleaksignore in repository root"

  python3 -I -B - <<'PY'
import hashlib, pathlib, sys

expected_ignores = [
    "docs/evidence/r2-temporal/camera.json:generic-api-key:8",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:19",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:61",
    "docs/evidence/r2-temporal/camera.json:generic-api-key:72",
    "docs/evidence/r2-temporal/recording.json:generic-api-key:8",
    "docs/evidence/r2-temporal/recording.json:generic-api-key:19",
]
raw = pathlib.Path(".gitleaksignore").read_bytes()
if b"\r" in raw:
    sys.stderr.write("Refusing CR byte in .gitleaksignore\n")
    sys.exit(1)
entries = []
for line in raw.decode("utf-8").splitlines():
    stripped = line.strip()
    if not stripped or stripped.startswith("#"):
        continue
    entries.append(stripped)
if len(entries) != len(set(entries)) or set(entries) != set(expected_ignores):
    sys.stderr.write(
        f"Unexpected .gitleaksignore entries.\nExpected: {expected_ignores}\nActual:   {entries}\n"
    )
    sys.exit(1)

pinned_sha256 = {
    "docs/evidence/r2-temporal/camera.json": "f0e2ce4ed27219b917bb62dfa25962eb10412cc16d786c57a14b968bd6c9ea4c",
    "docs/evidence/r2-temporal/recording.json": "15b629e3aa51b595f4b177e8bf9cd21c5ddc11ebd338f145469e3b93cedf415c",
}
for rel, expected_digest in pinned_sha256.items():
    p = pathlib.Path(rel)
    if p.is_symlink() or not p.is_file():
        sys.stderr.write(f"Pinned evidence file missing or symlink: {rel}\n")
        sys.exit(1)
    actual_digest = hashlib.sha256(p.read_bytes()).hexdigest()
    if actual_digest != expected_digest:
        sys.stderr.write(
            f"Pinned evidence file digest mismatch for {rel}: got {actual_digest}, expected {expected_digest}\n"
        )
        sys.exit(1)
PY

  if is_git_repo_root; then
    python3 -I -B - <<'PY'
import subprocess, sys

pinned_oids = {
    "docs/evidence/r2-temporal/camera.json": "5800c5cae3d4a2b4ba1acfa43025b867459f01bf",
    "docs/evidence/r2-temporal/recording.json": "bd53febb6cfd4fbcb8fc3744cead04df6ca9b868",
}
zero_oid = "0" * 40
paths = list(pinned_oids.keys())

ls_out = subprocess.check_output(
    ["git", "ls-files", "-s", "--", *paths], text=True
)
seen = {}
for line in ls_out.splitlines():
    meta, path = line.split("\t", 1)
    mode, oid, stage = meta.split()
    if stage != "0":
        sys.stderr.write(f"Unexpected index stage {stage} for pinned file {path}\n")
        sys.exit(1)
    if path in seen:
        sys.stderr.write(f"Duplicate index entry for pinned file {path}\n")
        sys.exit(1)
    if oid != pinned_oids.get(path):
        sys.stderr.write(
            f"Staged/index blob OID mismatch for {path}: got {oid}, expected {pinned_oids.get(path)}\n"
        )
        sys.exit(1)
    seen[path] = oid
if set(seen.keys()) != set(pinned_oids.keys()):
    sys.stderr.write(f"Missing pinned file(s) in git index: {set(pinned_oids) - set(seen)}\n")
    sys.exit(1)

if subprocess.run(["git", "rev-parse", "--verify", "HEAD"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL).returncode == 0:
    log_out = subprocess.check_output(
        ["git", "log", "-m", "--no-renames", "--format=", "--raw", "--no-abbrev", "HEAD", "--", *paths],
        text=True,
    )
    for line in log_out.splitlines():
        if not line.startswith(":"):
            continue
        meta, path = line.split("\t", 1)
        if path not in pinned_oids:
            sys.stderr.write(f"Unexpected git log --raw path entry: {path!r}\n")
            sys.exit(1)
        fields = meta.lstrip(":").split()
        old_oid, new_oid = fields[2], fields[3]
        allowed = {zero_oid, pinned_oids[path]}
        if old_oid not in allowed or new_oid not in allowed:
            sys.stderr.write(
                f"Unpinned git history blob OID for {path}: old={old_oid} new={new_oid} (expected in {sorted(allowed)})\n"
            )
            sys.exit(1)
PY
  fi

  printf 'Gitleaks policy verified: zero .gitleaks.toml, exact 6-entry .gitleaksignore, pinned evidence files intact.\n'
}
run_stage "gitleaks override & evidence pin check" check_gitleaks_policy

copy_for_scan() {
  local rel="$1"
  local canon parent
  canon="$(realpath -e -- "$rel")" || die "Failed to canonicalize file during secret scan: $rel"
  [[ "$canon" == "$REPO_DIR/"* ]] || die "Refusing file resolving outside repo during secret scan: $rel -> $canon"
  parent="$(dirname -- "$rel")" || die "Failed to resolve parent directory during secret scan: $rel"
  mkdir -p -- "$CI_WORK/wt-scan/$parent" || die "Failed to create scan directory for: $rel"
  cp -P -- "./$rel" "$CI_WORK/wt-scan/$rel" || die "Failed to stage file for secret scan: $rel"
}

run_gitleaks_scan() {
  if is_git_repo_root; then
    if git rev-parse --verify HEAD >/dev/null 2>&1; then
      printf 'Scanning HEAD commit history with gitleaks...\n'
      env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML TMPDIR="$CI_WORK/tmp" \
        gitleaks git --no-banner --no-color --redact --ignore-gitleaks-allow \
        --gitleaks-ignore-path "$REPO_DIR/.gitleaksignore" --log-opts="HEAD"
    fi

    local staged_rc=0
    git diff --cached --quiet -- || staged_rc=$?
    if (( staged_rc == 1 )); then
      printf 'Scanning staged changes with gitleaks...\n'
      env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML TMPDIR="$CI_WORK/tmp" \
        gitleaks git --staged --no-banner --no-color --redact --ignore-gitleaks-allow \
        --gitleaks-ignore-path "$REPO_DIR/.gitleaksignore"
    elif (( staged_rc > 1 )); then
      die "git diff --cached --quiet failed with exit code $staged_rc"
    fi

    local wt_files="$CI_WORK/wt-files.nul"
    : > "$wt_files"
    git diff -z --name-only --diff-filter=ACMRT >> "$wt_files"
    git ls-files -z --others --exclude-standard >> "$wt_files"

    local -A seen=()
    local copied=0 rel
    while IFS= read -r -d '' rel; do
      [[ -n "$rel" && -z "${seen[$rel]:-}" ]] || continue
      seen["$rel"]=1
      if [[ "$rel" == ".gitleaksignore" || -L "$rel" || ! -f "$rel" ]]; then
        continue
      fi
      copy_for_scan "$rel"
      copied=$((copied + 1))
    done < "$wt_files"

    if (( copied > 0 )); then
      printf 'Scanning %d unstaged/untracked working-tree file(s) with gitleaks dir...\n' "$copied"
      env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML TMPDIR="$CI_WORK/tmp" \
        gitleaks dir --max-archive-depth 2 --no-banner --no-color --redact \
        --ignore-gitleaks-allow --gitleaks-ignore-path "$EMPTY_IGNORE" \
        -- "$CI_WORK/wt-scan"
    fi
  else
    local nongit_files="$CI_WORK/nongit-files.nul"
    find . \( -path './.git' -o -path './target' -o -path './artifacts' \) -prune \
      -o -type f -print0 > "$nongit_files"

    local copied=0 rel
    while IFS= read -r -d '' rel; do
      rel="${rel#./}"
      [[ -n "$rel" ]] || continue
      if [[ "$rel" == ".gitleaksignore" || -L "$rel" || ! -f "$rel" ]]; then
        continue
      fi
      copy_for_scan "$rel"
      copied=$((copied + 1))
    done < "$nongit_files"
    (( copied > 0 )) || die "No files found to scan in non-git directory $REPO_DIR"
    printf 'Scanning %d non-git file(s) with gitleaks dir...\n' "$copied"
    (
      cd -- "$CI_WORK/wt-scan"
      env -u GITLEAKS_CONFIG -u GITLEAKS_CONFIG_TOML TMPDIR="$CI_WORK/tmp" \
        gitleaks dir --max-archive-depth 2 --no-banner --no-color --redact \
        --ignore-gitleaks-allow --gitleaks-ignore-path "$REPO_DIR/.gitleaksignore" \
        -- .
    )
  fi
}
run_stage "gitleaks secret scan" run_gitleaks_scan

printf '\n[ci-local] ALL STAGES PASSED (%d stages; mem_avail=%sMB swap_free=%sMB)\n' \
  "$stages_run" "$(mem_field_mb MemAvailable)" "$(mem_field_mb SwapFree)"
